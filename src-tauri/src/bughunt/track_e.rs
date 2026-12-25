//! Track E (Recording / meeting lifecycle) coordinated bug-hunt proof tests.
//!
//! Every test asserts the CORRECT behaviour, so it FAILS on unfixed code and
//! PASSES once the underlying defect is fixed.
//!
//! Safety invariants:
//! - Never touches real app data/DB, microphones, ASR models, network, or
//!   external tools.
//! - Serializes process-global statics (`meeting_job`, `meeting_dictation`,
//!   `low_memory`) under `SERIAL` and restores clean state in `Drop` guards
//!   even when assertions panic.
//! - Uses unique files under `std::env::temp_dir()` cleaned up on `Drop`.
#![allow(unused_imports, dead_code)]

use std::path::PathBuf;
use std::sync::{atomic::Ordering, Mutex};
use std::time::Duration;

use crate::app::state::AudioState;
use crate::app::types::ASREngine;
use crate::audio::mic_stream::CaptureMode;
use crate::dictation::commands::recording::capture_plan::{final_model_choice, CapturePlan, KEEP_LIVE_TRANSCRIPT};
use crate::meetings::meeting_detector::MeetingDetectorManager;
use crate::meetings::meeting_job::{self, MeetingJob, QueuedMeetingJob, STOPPED};
use crate::speech::gguf_asr::GgufAsrManager;
use crate::speech::vad::VADManager;
use crate::speech::whisper::WhisperManager;

/// Serializes any tests in Track E that touch process-global statics.
static SERIAL: Mutex<()> = Mutex::new(());

fn lock_serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn new_audio_state() -> AudioState {
    AudioState::new(
        WhisperManager::new(),
        GgufAsrManager::granite(),
        VADManager::new(),
        GgufAsrManager::cohere(),
    )
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct DeferredResetGuard;

impl Drop for DeferredResetGuard {
    fn drop(&mut self) {
        crate::app::low_memory::clear_deferred_load();
    }
}

struct DictationResetGuard;

impl Drop for DictationResetGuard {
    fn drop(&mut self) {
        crate::meetings::meeting_dictation::cancel_meeting_dictation();
    }
}

fn slice_between<'a>(src: &'a str, start_marker: &str, end_marker: &str) -> &'a str {
    let from = src
        .find(start_marker)
        .unwrap_or_else(|| panic!("missing start marker: {start_marker}"));
    let tail = &src[from..];
    let len = tail
        .find(end_marker)
        .unwrap_or_else(|| panic!("missing end marker: {end_marker} after {start_marker}"));
    &tail[..len]
}

// ============================================================================
// E-01 (P0): spawn_background_model_load unloads other ASR engines mid-meeting/
// import/file job and lacks a Drop guard for engine_loading.
// ============================================================================
#[test]
fn e01_background_model_load_preserves_other_engines_during_active_jobs_and_guards_engine_loading() {
    // Runtime blast-radius check: a leaked engine_loading == true permanently
    // blocks manual and automatic model unloads on AudioState.
    let state = new_audio_state();
    state.engine_loading.store(true, Ordering::Release);
    assert!(!state.manual_model_unload_available());
    assert!(state.unload_all_loaded_asr().is_err());
    state.engine_loading.store(false, Ordering::Release);
    assert!(state.manual_model_unload_available());

    let src = super::RECORDING_SOURCE;
    let body = slice_between(src, "fn spawn_background_model_load(", "const START_CHUNK_WAIT");

    // 1. Unloading competing engines inside spawn_background_model_load MUST be
    //    gated when another final pass / meeting job / file job is active.
    let guards_other_engine_unload = body.contains("final_pass_active")
        || body.contains("meeting_job::idle")
        || body.contains("file_job_active")
        || body.contains("active_operations");
    assert!(
        guards_other_engine_unload,
        "E-01: spawn_background_model_load unconditionally unloads other ASR engines while a meeting final pass, import, or file job may be using them"
    );

    // 2. engine_loading MUST be cleared by an RAII Drop guard created right after
    //    the CAS so Builder::spawn failure or thread panic cannot wedge it true.
    let has_drop_guard = body.contains("impl Drop for") || body.contains("EngineLoadingGuard");
    assert!(
        has_drop_guard,
        "E-01: spawn_background_model_load has no RAII Drop guard for state.engine_loading"
    );
}

#[test]
fn e01_behaviour_background_load_guards_other_engines_and_resets_loading_on_unwind() {
    let _serial = lock_serial();
    let state = new_audio_state();

    // Idle or holding only the loader's own single shared ModelOperationGuard: allowed.
    assert!(crate::dictation::commands::recording::background_load_may_unload_other_engines(&state));
    let own_op = state.begin_model_operation().unwrap();
    assert!(crate::dictation::commands::recording::background_load_may_unload_other_engines(&state));

    // A second concurrent shared model operation (e.g. file job / meeting import) blocks unloading others.
    let second_op = state.begin_model_operation().unwrap();
    assert!(!crate::dictation::commands::recording::background_load_may_unload_other_engines(&state));
    drop(second_op);
    assert!(crate::dictation::commands::recording::background_load_may_unload_other_engines(&state));

    // Active final pass blocks unloading others.
    let trans = state.begin_recording_session_transition().unwrap();
    let final_pass = trans.into_final_pass(&state.final_passes);
    assert!(!crate::dictation::commands::recording::background_load_may_unload_other_engines(&state));
    drop(final_pass);

    // Queued meeting job blocks unloading others.
    let queued = QueuedMeetingJob::enqueue();
    assert!(!crate::dictation::commands::recording::background_load_may_unload_other_engines(&state));
    drop(queued);
    drop(own_op);

    // EngineLoadingGuard clears engine_loading even if the thread unwinds with a panic.
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = crate::app::state::EngineLoadingGuard::acquire(&state).unwrap();
        assert!(state.engine_loading.load(Ordering::Acquire));
        assert!(crate::app::state::EngineLoadingGuard::acquire(&state).is_err());
        panic!("simulated loader panic");
    }));
    assert!(res.is_err());
    assert!(!state.engine_loading.load(Ordering::Acquire));
}

// ============================================================================
// E-02 (P1): Same-engine meeting model upgrade destroys preview model before
// low-memory check, races dictations/queue, and drops restore on chained meetings.
// ============================================================================
#[test]
fn e02_same_engine_meeting_upgrade_ordering_fallback_and_chained_restore() {
    // Runtime confirmation that Cohere Nano -> Cohere 2.0 selects a same-engine upgrade.
    let installed = vec![
        "cohere-transcribe-2.0-nano".to_string(),
        "cohere-transcribe-2.0".to_string(),
    ];
    let upgrade = CapturePlan::meeting_model_for(
        ASREngine::Cohere,
        Some("cohere-transcribe-2.0-nano"),
        Some("cohere-transcribe-2.0"),
        &installed,
        &[],
    );
    assert_eq!(upgrade, Some((ASREngine::Cohere, "cohere-transcribe-2.0".to_string())));

    // 1. GgufAsrManager::load_family must validate model resolution and free memory
    //    BEFORE calling self.unload(), otherwise a refused/failed load leaves the
    //    preview model destroyed.
    let gguf_src = include_str!("../speech/gguf_asr.rs");
    let load_family = slice_between(gguf_src, "fn load_family(", "pub fn transcribe_audio_data(");
    let unload_pos = load_family
        .find("self.unload()")
        .expect("load_family should unload old model");
    // `ensure_room_for_model_freeing` is the same check, crediting the memory
    // the model about to be unloaded frees.
    let room_check_pos = load_family
        .find("ensure_room_for_model(")
        .or_else(|| load_family.find("ensure_room_for_model_freeing("))
        .expect("load_family should check ensure_room_for_model");
    assert!(
        room_check_pos < unload_pos,
        "E-02: GgufAsrManager::load_family calls self.unload() (offset {unload_pos}) before ensure_room_for_model (offset {room_check_pos})"
    );

    // 2. stop_recording_blocking must acquire MeetingJob (processing.start) BEFORE
    //    swapping/loading the meeting model via prepare_engine.
    let rec_src = super::RECORDING_SOURCE;
    let stop_blocking = slice_between(rec_src, "fn stop_recording_blocking(", "fn meeting_finished_payload(");
    let prepare_pos = stop_blocking
        .find("let prepared = prepare();")
        .or_else(|| stop_blocking.find("prepare_engine"))
        .expect("stop_recording_blocking should run prepare_engine");
    let start_job_pos = stop_blocking
        .find("processing.start(&app)")
        .expect("stop_recording_blocking should call processing.start(&app)");
    assert!(
        start_job_pos < prepare_pos,
        "E-02: stop_recording_blocking invokes prepare_engine (offset {prepare_pos}) before acquiring MeetingJob via processing.start (offset {start_job_pos})"
    );

    // 3. Same-engine upgrade failure fallback in stop_recording must reload
    //    preview_model rather than returning an unloaded engine, and chained
    //    meetings must track the pending dictation-model restore target in shared state.
    let stop_cmd = slice_between(rec_src, "pub async fn stop_recording(", "fn release_models_after_stop(");
    let err_branch = slice_between(stop_cmd, "Err(error) => {", "}) as PrepareEngine");
    assert!(
        err_branch.contains("load_import_engine("),
        "E-02: same-engine meeting upgrade Err fallback does not reload preview_model after load_family unloaded it"
    );
}

// ============================================================================
// E-03 (P1): meeting_live::catch_up leaks transcripts across meetings, emits
// after end(), ignores paused, lacks ModelOperationGuard, and uses wrong cancel flag.
// ============================================================================
#[test]
fn e03_meeting_live_add_piece_and_catch_up_lifecycle_safety() {
    let _serial = lock_serial();
    // Runtime confirmation that meeting_job::check_current() fails when an earlier
    // stopped meeting job is cancelled (which meeting_turn_transcriber checks).
    {
        let earlier = MeetingJob::begin(Some("e03-earlier-meeting".into())).unwrap();
        assert!(meeting_job::cancel(Some("e03-earlier-meeting")).unwrap());
        assert_eq!(meeting_job::check_current(), Err(STOPPED.to_string()));
        drop(earlier);
    }

    let src = include_str!("../meetings/meeting_live.rs");

    // 1. add_piece must NOT emit MEETING_LIVE_PIECE unconditionally when !active.
    let add_piece = slice_between(src, "pub fn add_piece(", "fn set_progress(");
    let unconditional_bug = add_piece.contains("if !s.status.active {\n            return;\n        }")
        && !add_piece.contains("let emitted")
        && !add_piece.contains("if accepted")
        && !add_piece.contains("if added")
        && !add_piece.contains("if with(|s|");
    assert!(
        !unconditional_bug,
        "E-03: meeting_live::add_piece returns only from the with() closure on !active and still emits MEETING_LIVE_PIECE"
    );

    // 2. catch_up must acquire ModelOperationGuard, respect paused, pass
    //    generation when adding pieces, and not bind to meeting_job::current_cancel().
    let catch_up = slice_between(src, "fn catch_up(", "pub fn set_paused(");
    assert!(
        catch_up.contains("begin_model_operation("),
        "E-03: meeting_live::catch_up runs ASR without acquiring state.begin_model_operation()"
    );
    assert!(
        catch_up.contains("s.status.paused"),
        "E-03: meeting_live::catch_up ignores s.status.paused while transcribing skipped audio"
    );
    assert!(
        !catch_up.contains("meeting_turn_transcriber("),
        "E-03: meeting_live::catch_up uses meeting_turn_transcriber, which binds cancellation to an earlier stopped meeting's MeetingJob"
    );
}

// ============================================================================
// E-04 (P1): meeting_dictation succeeds during in-person meetings (dropping
// 100% of audio) and runs ASR without ModelOperationGuard.
// ============================================================================
#[test]
fn e04_meeting_dictation_in_person_handling_and_model_operation_guard() {
    let _serial = lock_serial();
    let _switch = crate::meetings::meeting_dictation::tests::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _reset = DictationResetGuard;

    // Runtime check: with no meeting active, start_meeting_dictation returns Err
    // and feed_stereo only taps channel 0 when enabled.
    assert!(crate::meetings::meeting_dictation::start_meeting_dictation().is_err());
    assert!(!crate::meetings::meeting_dictation::is_on());

    let dict_src = include_str!("../meetings/meeting_dictation.rs");
    let rec_src = super::RECORDING_SOURCE;

    // 1. Either start_mic_stream feeds mono audio to meeting_dictation during
    //    in-person meetings OR meeting_dictation::start rejects non-Call meetings.
    let start_fn = slice_between(dict_src, "fn start(", "fn take(");
    let mic_feeds_dictation = rec_src.contains("meeting_dictation::feed");
    let start_checks_call_mode = start_fn.contains("dual_channel")
        || start_fn.contains("CaptureMode::Call")
        || start_fn.contains("is_call")
        || start_fn.contains("in_person");
    assert!(
        mic_feeds_dictation || start_checks_call_mode,
        "E-04: meeting_dictation::start() admits in-person meetings while start_mic_stream never feeds audio to meeting_dictation"
    );

    // 2. transcribe_and_save MUST hold state.begin_model_operation() during ASR.
    let transcribe_fn = slice_between(dict_src, "fn transcribe_and_save(", "#[cfg(test)]");
    assert!(
        transcribe_fn.contains("begin_model_operation("),
        "E-04: meeting_dictation::transcribe_and_save runs ASR without acquiring state.begin_model_operation()"
    );
}

// ============================================================================
// E-06 (P1): meeting_job::cancel(None) never cancels meetings waiting in
// RECORDED_QUEUE.
// ============================================================================
#[test]
fn e06_meeting_job_cancel_none_cancels_active_and_all_queued_meetings() {
    let _serial = lock_serial();
    assert!(meeting_job::idle(), "precondition: meeting_job must be idle");

    // Case A: 1 active job + 2 queued jobs, then cancel(None).
    let active = MeetingJob::begin(Some("e06-active".into())).unwrap();
    let q1 = QueuedMeetingJob::enqueue();
    let q2 = QueuedMeetingJob::enqueue();

    let (r1_tx, r1_rx) = std::sync::mpsc::channel();
    let (r2_tx, r2_rx) = std::sync::mpsc::channel();
    let t1 = std::thread::spawn(move || {
        let res = q1.wait().map(|job| {
            drop(job);
        });
        let _ = r1_tx.send(res);
    });
    let t2 = std::thread::spawn(move || {
        let res = q2.wait().map(|job| {
            drop(job);
        });
        let _ = r2_tx.send(res);
    });

    // Give both queued workers a brief moment to enter wait().
    std::thread::sleep(Duration::from_millis(20));

    let cancelled = meeting_job::cancel(None).unwrap();
    let active_cancelled = active.cancel.load(Ordering::Relaxed);
    drop(active);

    let res1 = r1_rx.recv_timeout(Duration::from_secs(2)).expect("q1 thread timed out");
    let res2 = r2_rx.recv_timeout(Duration::from_secs(2)).expect("q2 thread timed out");
    t1.join().unwrap();
    t2.join().unwrap();

    // Case B: no active job, 1 queued job in RECORDED_QUEUE, cancel(None).
    let q3 = QueuedMeetingJob::enqueue();
    let cancelled_queued_only = meeting_job::cancel(None).unwrap();
    let res3 = q3.wait().map(drop);

    assert!(meeting_job::idle(), "postcondition: meeting_job must be idle");

    assert!(cancelled && active_cancelled, "active job must be cancelled");
    assert_eq!(
        res1,
        Err(STOPPED.to_string()),
        "E-06: queued meeting #1 was not cancelled by meeting_job::cancel(None)"
    );
    assert_eq!(
        res2,
        Err(STOPPED.to_string()),
        "E-06: queued meeting #2 was not cancelled by meeting_job::cancel(None)"
    );
    assert!(
        cancelled_queued_only && res3 == Err(STOPPED.to_string()),
        "E-06: meeting_job::cancel(None) failed to cancel a queued job when ACTIVE was None"
    );
}

// ============================================================================
// E-07 (P1): Every recorded meeting is transcribed twice (whole-file pass
// discarded after per-turn diarization) and Whisper whole-file failure aborts saving.
// ============================================================================
#[test]
fn e07_recorded_meetings_skip_redundant_whole_file_pass() {
    let dictation = CapturePlan::resolve(CaptureMode::Dictation, None, None).finish();
    let call = CapturePlan::resolve(CaptureMode::Call, None, None).finish();
    let in_person = CapturePlan::resolve(CaptureMode::InPerson, None, Some(2)).finish();

    // Dictation still runs its whole-file GGUF pass.
    assert!(dictation.runs_whole_file_pass(ASREngine::Cohere));
    assert!(dictation.runs_whole_file_pass(ASREngine::Granite));
    assert!(!dictation.runs_whole_file_pass(ASREngine::Whisper));

    // Meetings run per-turn diarization transcription and discard the mono whole-file
    // transcript; runs_whole_file_pass MUST be false for Call and InPerson.
    assert!(
        !call.runs_whole_file_pass(ASREngine::Cohere),
        "E-07: Call meeting runs redundant whole-file Cohere pass before per-turn diarization"
    );
    assert!(
        !call.runs_whole_file_pass(ASREngine::Granite),
        "E-07: Call meeting runs redundant whole-file Granite pass before per-turn diarization"
    );
    assert!(
        !in_person.runs_whole_file_pass(ASREngine::Cohere),
        "E-07: InPerson meeting runs redundant whole-file Cohere pass before per-turn diarization"
    );
    assert!(
        !in_person.runs_whole_file_pass(ASREngine::Granite),
        "E-07: InPerson meeting runs redundant whole-file Granite pass before per-turn diarization"
    );
}

// ============================================================================
// E-05 (P2): switch_model / init_granite / init_cohere2 hold _model_operation
// outside spawn_blocking and lack a Drop guard for engine_loading.
// ============================================================================
#[test]
fn e05_model_loaders_move_operation_guard_and_engine_loading_drop_guard_into_spawn_blocking() {
    let src = include_str!("../speech/commands/models.rs");

    for (name, body) in [
        (
            "switch_model",
            slice_between(src, "pub async fn switch_model(", "pub async fn list_granite_models("),
        ),
        ("init_gguf", slice_between(src, "async fn init_gguf(", "#[cfg(test)]")),
    ] {
        let spawn_block = slice_between(body, "spawn_blocking(move || {", ")\n    .await");
        assert!(
            spawn_block.contains("_model_operation") || spawn_block.contains("model_operation"),
            "E-05: {name} keeps _model_operation outside spawn_blocking, releasing the exclusive gate if the command future is dropped mid-load"
        );
        let has_drop_guard = body.contains("impl Drop for") || body.contains("EngineLoadingGuard");
        assert!(
            has_drop_guard,
            "E-05: {name} lacks an RAII Drop guard for state.engine_loading"
        );
    }
}

// ============================================================================
// E-09 (P2): Sensitive foreground window titles, dynamic prompts, and
// browser/meeting titles are logged verbatim to taurscribe.log.
// ============================================================================
#[test]
fn e09_dynamic_prompts_and_meeting_titles_are_redacted_with_log_file_spoken() {
    let rec_src = super::RECORDING_SOURCE;
    let prompt_line = slice_between(rec_src, "Dynamic decoder prompt", ";");
    assert!(
        prompt_line.contains("log_file::spoken("),
        "E-09: dictation/commands/recording.rs logs dynamic decoder prompt verbatim without log_file::spoken(): {prompt_line}"
    );

    let det_src = include_str!("../meetings/meeting_detector.rs");
    let keep_id = slice_between(det_src, "fn keep_call_identity(", "fn is_idle_chat_audio(");
    assert!(
        keep_id.contains("log_file::spoken("),
        "E-09: meeting_detector.rs::keep_call_identity logs meeting titles verbatim without log_file::spoken()"
    );

    let scan_src = include_str!("../meetings/meeting_detector/scan.rs");
    let started_arm = slice_between(scan_src, "MeetingEvent::Started =>", "MeetingEvent::Updated =>");
    assert!(
        started_arm.contains("log_file::spoken("),
        "E-09: meeting_scan.rs logs raw browser/meeting title verbatim in MeetingEvent::Started without log_file::spoken()"
    );
}

// ============================================================================
// E-10 (P2): MeetingEvent::Updated transitioning to lobby/ignored omits
// note_ended, allowing an in-flight scan to resurrect the ended call.
// ============================================================================
#[test]
fn e10_meeting_updated_lobby_transition_records_note_ended_via_take_pid() {
    let scan_src = include_str!("../meetings/meeting_detector/scan.rs");
    let updated_arm = slice_between(scan_src, "MeetingEvent::Updated =>", "MeetingEvent::Ended =>");
    let lobby_branch = slice_between(updated_arm, "if lobby || ignored {", "} else if let Some(existing)");
    assert!(
        lobby_branch.contains("take_pid(") || lobby_branch.contains("note_ended("),
        "E-10: MeetingEvent::Updated lobby/ignored branch removes from cache without take_pid()/note_ended(), letting an in-flight scan resurrect the ended call"
    );
}

// ============================================================================
// E-11 (P2): Races in meeting_browser.rs between restore/quit and
// enable/escalate can blind macOS call detection or leak AXEnhancedUserInterface.
// ============================================================================
#[test]
fn e11_meeting_browser_restore_and_escalate_races() {
    let src = include_str!("../meetings/meeting_detector/browser_activity.rs");

    // 1. escalate_with must refresh entry.last_used so spawn_restore_thread cannot
    //    evict the entry mid-escalation, and escalate must re-check CLOSED after
    //    setting ENHANCED so quit cannot leak AXEnhancedUserInterface.
    let escalate_fn = slice_between(src, "fn escalate(", "fn restore_due(");
    assert!(
        escalate_fn.contains("last_used"),
        "E-11: meeting_browser::escalate_with never refreshes entry.last_used"
    );
    let escalate_wrapper = slice_between(src, "fn escalate(", "fn escalate_with(");
    let call_pos = escalate_wrapper.find("escalate_with(").unwrap();
    assert!(
        escalate_wrapper[call_pos..].contains("CLOSED.load"),
        "E-11: meeting_browser::escalate does not re-check CLOSED after set_flag(..., true)"
    );

    // 2. spawn_restore_thread must not remove pid from ENABLED before
    //    set_flag(&app, key, false) completes.
    let restore_fn = slice_between(src, "fn spawn_restore_thread(", "fn take_all(");
    let remove_pos = restore_fn.find("enabled.remove(&pid)");
    let clear_flag_pos = restore_fn.find("set_flag(&app, key, false)");
    if let (Some(rem), Some(clr)) = (remove_pos, clear_flag_pos) {
        assert!(
            rem > clr,
            "E-11: spawn_restore_thread removes pid from ENABLED (offset {rem}) before set_flag(false) completes (offset {clr})"
        );
    }
}

// ============================================================================
// E-12 (P2): Concurrent macOS tab_listing calls race on global LAST_TIMED_OUT,
// backing off the wrong browser.
// ============================================================================
#[test]
fn e12_macos_tab_listing_has_no_shared_global_last_timed_out_race() {
    let scan_src = include_str!("../meetings/meeting_detector/scan.rs");
    assert!(
        !scan_src.contains("static LAST_TIMED_OUT"),
        "E-12: meeting_scan.rs still uses a shared global static LAST_TIMED_OUT across concurrent tab_listing calls"
    );
}

// ============================================================================
// E-14 (P2): Synchronous pause_recording / resume_recording run CoreAudio
// stream calls on the macOS AppKit main thread.
// ============================================================================
#[test]
fn e14_pause_and_resume_recording_are_async_commands() {
    let rec_src = super::RECORDING_SOURCE;
    assert!(
        rec_src.contains("pub async fn pause_recording("),
        "E-14: pause_recording is a synchronous #[tauri::command] that blocks the macOS AppKit main thread on CoreAudio IPC"
    );
    assert!(
        rec_src.contains("pub async fn resume_recording("),
        "E-14: resume_recording is a synchronous #[tauri::command] that blocks the macOS AppKit main thread on CoreAudio IPC"
    );
}

// ============================================================================
// E-08† (P1, Linux): Linux fallback scanner runs in periodic reaper and reports
// idle Slack/Discord/Zoom/Teams/Webex processes as active should_record: true.
// ============================================================================
#[test]
fn e08_linux_unsupported_detector_short_circuits_and_never_sets_should_record() {
    let scan_src = include_str!("../meetings/meeting_detector/scan.rs");
    let linux_impl = scan_src
        .split("#[cfg(not(any(target_os = \"macos\", target_os = \"windows\")))]")
        .nth(1)
        .expect("Linux fallback platform_impl should exist");
    assert!(
        !linux_impl.contains("should_record: true"),
        "E-08: Linux process-name fallback sets should_record: true for idle chat/meeting processes"
    );
    assert!(
        !linux_impl.contains("is_using_mic: true"),
        "E-08: Linux process-name fallback fabricates is_using_mic: true"
    );

    let det_src = include_str!("../meetings/meeting_detector.rs");
    let start_watching = slice_between(det_src, "pub fn start_watching(", "pub fn end_ignored_calls(");
    assert!(
        start_watching.contains("target_os = \"macos\"") || start_watching.contains("supported"),
        "E-08: MeetingDetectorManager::start_watching does not short-circuit on unsupported Linux targets"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn e08_linux_runtime_status_is_unsupported() {
    let manager = MeetingDetectorManager::new();
    let status = manager.get_status();
    assert!(!status.supported);
    assert!(status.active_meetings.iter().all(|m| !m.should_record));
}

// ============================================================================
// E-13† (P2, Windows/Linux): low_memory deferred model retry clears DEFERRED
// without checking manual_model_unload_available(), discarding retry during
// non-recording jobs.
// ============================================================================
#[test]
fn e13_deferred_load_watchdog_checks_manual_model_unload_available() {
    // Runtime confirmation that a non-recording model operation keeps
    // model_loaded/engine_loading/recording_handle all false/None while
    // manual_model_unload_available() is false.
    let state = new_audio_state();
    let op = state.begin_model_operation().unwrap();
    assert!(!state.model_loaded.load(Ordering::Relaxed));
    assert!(!state.engine_loading.load(Ordering::Relaxed));
    assert!(state.recording_handle.lock().unwrap().is_none());
    assert!(!state.manual_model_unload_available());
    drop(op);

    let lib_src = include_str!("../lib.rs");
    let watchdog = slice_between(lib_src, "fn start_auto_unload_watchdog(", "fn handle_window_event(");
    let deferred_block = slice_between(watchdog, "if ticks.is_multiple_of(6)", "let timeout =");
    assert!(
        deferred_block.contains("manual_model_unload_available()"),
        "E-13: start_auto_unload_watchdog calls take_deferred_load_if_room() without checking state.manual_model_unload_available()"
    );
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
#[test]
fn e13_windows_linux_runtime_deferred_load_preserved_while_model_op_held() {
    let _serial = lock_serial();
    let _reset = DeferredResetGuard;
    let state = new_audio_state();
    let _op = state.begin_model_operation().unwrap();
    assert!(
        !state.manual_model_unload_available(),
        "non-recording model operation must mark model unload/load unavailable"
    );
    let lib_src = include_str!("../lib.rs");
    let watchdog = slice_between(lib_src, "fn start_auto_unload_watchdog(", "fn handle_window_event(");
    let deferred_block = slice_between(watchdog, "if ticks.is_multiple_of(6)", "let timeout =");
    assert!(deferred_block.contains("manual_model_unload_available()"));
}

// ============================================================================
// NEW BUG E-N1 (P1, state.rs): unload_all_loaded_asr and unload_engine_if_idle
// only check recording_session_transition_active(), NOT final_pass_active() /
// recording_transition_active() — contradicting manual_model_unload_available()
// and allowing models to be unloaded while a final pass is running.
// ============================================================================
#[test]
fn en1_unload_all_and_unload_engine_if_idle_must_refuse_during_active_final_pass() {
    let state = new_audio_state();
    *state.active_engine.lock().unwrap() = ASREngine::Granite;

    let stop_transition = state.begin_recording_session_transition().unwrap();
    let final_pass = stop_transition.into_final_pass(&state.final_passes);

    assert!(state.final_pass_active());
    assert!(state.recording_transition_active());
    assert!(!state.manual_model_unload_available());

    let unload_all = state.unload_all_loaded_asr();
    let unload_other = state.unload_engine_if_idle(ASREngine::Cohere);

    drop(final_pass);

    assert!(
        unload_all.is_err(),
        "E-N1: AudioState::unload_all_loaded_asr() succeeded while a stopped recording's final pass was active (manual_model_unload_available() was false)"
    );
    assert!(
        !unload_other,
        "E-N1: AudioState::unload_engine_if_idle() allowed unloading while a stopped recording's final pass was active"
    );
}

// ============================================================================
// NEW BUG E-N2 (P1, meeting_job.rs): MeetingJob::begin ignores RECORDED_QUEUE,
// allowing an import or other job to preempt queued recorded meetings even
// while meeting_job::idle() == false and recorded_jobs_waiting() == true.
// ============================================================================
#[test]
fn en2_meeting_job_begin_must_not_preempt_queued_recorded_meetings() {
    let _serial = lock_serial();
    assert!(meeting_job::idle(), "precondition: meeting_job must be idle");

    let queued = QueuedMeetingJob::enqueue();
    assert!(meeting_job::recorded_jobs_waiting());
    assert!(!meeting_job::idle());

    let begin_result = MeetingJob::begin(Some("en2-import-preempt".into()));
    let preempted = begin_result.is_ok();

    // Always clean up global state before asserting.
    drop(begin_result);
    drop(queued);
    assert!(meeting_job::idle(), "postcondition: meeting_job must be idle");

    assert!(
        !preempted,
        "E-N2: MeetingJob::begin() succeeded while a recorded meeting was already queued in RECORDED_QUEUE (meeting_job::idle() was false)"
    );
}

// ============================================================================
// NEW BUG E-N3 (P2, capture_plan.rs + dictation/commands/recording.rs): Selecting
// KEEP_LIVE_TRANSCRIPT ("live") collapses to None in final_model_choice(),
// causing CapturePlan::meeting_model_for() to fall through into
// meeting_model_upgrade() and still swap to Granite for small Whisper previews.
// ============================================================================
#[test]
fn en3_keep_live_transcript_setting_must_not_trigger_granite_upgrade() {
    let granite = vec!["granite-speech-5".to_string()];
    let chosen = final_model_choice(Some(KEEP_LIVE_TRANSCRIPT), &granite);
    let upgrade = CapturePlan::meeting_model_for(
        ASREngine::Whisper,
        Some("tiny.en-q5_1"),
        chosen.as_deref(),
        &granite,
        &granite,
    );

    let rec_src = super::RECORDING_SOURCE;
    let stop_cmd = slice_between(rec_src, "pub async fn stop_recording(", "fn release_models_after_stop(");
    let short_circuits_live = stop_cmd.contains("KEEP_LIVE_TRANSCRIPT");

    assert!(
        upgrade.is_none() || short_circuits_live,
        "E-N3: KEEP_LIVE_TRANSCRIPT ('live') collapsed to None and fell through to automatic Granite upgrade ({upgrade:?}) for Whisper tiny.en"
    );
}

// ============================================================================
// NEW BUG E-N4 (P2, recording_recovery.rs): repair_wav_header clamps oversized
// `aligned` data length to u32::MAX instead of (u32::MAX - pos), so
// `riff_size = pos + aligned` exceeds u32::MAX and deterministically fails on
// any >4 GiB crashed WAV instead of salvaging the first ~4 GiB.
// ============================================================================
#[test]
fn en4_repair_wav_header_salvages_oversized_4gib_recording() {
    let path = std::env::temp_dir().join(format!(
        "taurscribe-en4-4gib-{}-{:016x}.wav",
        std::process::id(),
        rand::random::<u64>()
    ));
    let _guard = TempFileGuard(path.clone());

    // Build a valid 44-byte stereo 16-bit 48 kHz WAV header with zeroed sizes
    // (simulating an unfinalized crash), then extend sparsely past 4 GiB.
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&0u32.to_le_bytes()); // unfinalized RIFF size
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    header.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    header.extend_from_slice(&2u16.to_le_bytes()); // 2 channels
    header.extend_from_slice(&48_000u32.to_le_bytes()); // sample rate
    header.extend_from_slice(&(48_000u32 * 4).to_le_bytes()); // byte rate
    header.extend_from_slice(&4u16.to_le_bytes()); // block_align = 4 bytes/frame
    header.extend_from_slice(&16u16.to_le_bytes()); // 16 bits/sample
    header.extend_from_slice(b"data");
    header.extend_from_slice(&0u32.to_le_bytes()); // unfinalized data size
    assert_eq!(header.len(), 44);

    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        f.write_all(&header).unwrap();
        // Sparse extend just past 4 GiB (0 physical data blocks on APFS/ext4/tmpfs).
        f.set_len(u32::MAX as u64 + 1024).unwrap();
    }

    let repaired = crate::library::recording_recovery::repair_wav_header(&path);
    assert_eq!(
        repaired,
        Ok(true),
        "E-N4: repair_wav_header failed to salvage a >4 GiB crashed WAV because it clamped aligned to u32::MAX instead of u32::MAX - pos"
    );
    let reader = hound::WavReader::open(&path).expect("repaired WAV must be readable by hound");
    assert!(reader.duration() > 0, "repaired WAV must expose salvaged frames");
}

/// E-02 behaviour: two chained meetings on the same engine. The first notes
/// the dictation model it replaces; the second (whose "preview" is already the
/// meeting model) must not overwrite that, and the model is handed back only
/// once no other stopped meeting waits, to the last job out, once.
#[test]
fn e02_behaviour_chained_meetings_restore_the_original_dictation_model_once() {
    use crate::dictation::commands::recording::{remember_dictation_model, take_dictation_model_to_restore};
    let _serial = lock_serial();
    // Start clean: another run of this test may have left nothing, or a value.
    while take_dictation_model_to_restore().is_some() {}
    while meeting_job::recorded_jobs_waiting() {
        std::thread::sleep(Duration::from_millis(10));
    }

    // Meeting 1 swaps Nano for 2.0; Meeting 2 stops while it processes.
    remember_dictation_model(ASREngine::Cohere, Some("cohere-transcribe-2.0-nano".into()), true);
    let second = QueuedMeetingJob::enqueue();
    remember_dictation_model(ASREngine::Cohere, Some("cohere-transcribe-2.0".into()), false);
    // Meeting 1 finishes first: Meeting 2 is waiting, so nothing is restored yet.
    assert_eq!(take_dictation_model_to_restore(), None);
    drop(second);
    // Meeting 2 is the last job out: it restores the original model, once.
    let mut restored = None;
    for _ in 0..200 {
        restored = take_dictation_model_to_restore();
        if restored.is_some() {
            break;
        }
        // Another test's queued job (meeting_job's own tests) can be in the queue.
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        restored,
        Some((ASREngine::Cohere, Some("cohere-transcribe-2.0-nano".to_string()), true))
    );
    assert_eq!(take_dictation_model_to_restore(), None);
}

/// E-09 (stricter than the three spots above): no `log::` call in the meeting
/// detector logs a meeting title, tab title or decoder prompt except through
/// `log_file::spoken(...)`, which keeps only its length in the file log.
#[test]
fn e09_no_meeting_title_or_prompt_reaches_a_log_call_unredacted() {
    fn log_calls(src: &str) -> Vec<&str> {
        let mut calls = Vec::new();
        let mut rest = src;
        while let Some(at) = rest.find("log::") {
            let tail = &rest[at..];
            let Some(open) = tail.find('(') else { break };
            // Only macro calls: `log::info!(`, `log::warn!(` …
            if !tail[..open].ends_with('!') {
                rest = &tail[open..];
                continue;
            }
            let mut depth = 0usize;
            let mut end = tail.len();
            for (i, c) in tail[open..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = open + i + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            calls.push(&tail[..end]);
            rest = &tail[end..];
        }
        calls
    }
    for (file, src) in [
        ("meeting_scan.rs", include_str!("../meetings/meeting_detector/scan.rs")),
        ("meeting_detector.rs", include_str!("../meetings/meeting_detector.rs")),
    ] {
        for call in log_calls(src) {
            let args = call.split_once("\",").map_or("", |(_, args)| args);
            for (at, _) in args.match_indices(".title") {
                let before = &args[..at];
                let wrapped = before.rfind("spoken(").is_some_and(|s| !before[s..].contains(')'));
                assert!(wrapped, "E-09: {file} logs a title without log_file::spoken(): {call}");
            }
        }
    }
    let rec_src = super::RECORDING_SOURCE;
    for call in log_calls(rec_src).into_iter().filter(|c| c.contains("prompt")) {
        let args = call.split_once("\",").map_or("", |(_, args)| args);
        let raw_prompt = args
            .split(',')
            .any(|a| matches!(a.trim().trim_end_matches(')').trim(), "p" | "prompt"));
        assert!(
            !raw_prompt,
            "E-09: dictation/commands/recording.rs logs a decoder prompt verbatim: {call}"
        );
    }
}

/// E-14 behaviour: the shared pause/resume body the async commands run on a
/// blocking worker. With nothing recording it refuses and leaves the paused
/// flag alone. (That the commands are async, so Tauri doesn't run them on the
/// macOS main thread, is checked above; driving a real stream needs a device.)
#[test]
fn e14_behaviour_pause_and_resume_without_a_recording_refuse_and_change_nothing() {
    let state = new_audio_state();
    for paused in [true, false] {
        let result = crate::dictation::commands::recording::set_recording_paused(&state, paused).unwrap();
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["error"]["code"], "not_recording", "{json}");
        assert!(!state.recording_paused.load(Ordering::Relaxed));
    }
}
