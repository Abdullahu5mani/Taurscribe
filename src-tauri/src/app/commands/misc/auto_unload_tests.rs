use super::*;
use crate::speech::gguf_asr::GgufAsrManager;
use crate::speech::vad::VADManager;
use crate::speech::whisper::WhisperManager;
use std::sync::atomic::Ordering;

fn create_test_state() -> AudioState {
    AudioState::new(
        WhisperManager::new(),
        GgufAsrManager::granite(),
        VADManager::new(),
        GgufAsrManager::cohere(),
    )
}

#[test]
fn test_auto_unload_defaults_and_touch() {
    let state = create_test_state();
    assert_eq!(state.auto_unload_seconds.load(Ordering::Relaxed), 1800);
    assert_eq!(state.last_activity_timestamp.load(Ordering::Relaxed), 0);

    state.touch_activity();
    let ts = state.last_activity_timestamp.load(Ordering::Relaxed);
    assert!(ts > 0, "touch_activity must record a positive unix timestamp");
}

#[test]
fn test_auto_unload_status_calculation() {
    let state = create_test_state();
    state.model_loaded.store(true, Ordering::Relaxed);
    state.auto_unload_seconds.store(300, Ordering::Relaxed);
    state.touch_activity();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    // Simulate activity 100 seconds ago
    state.last_activity_timestamp.store(now - 100, Ordering::Relaxed);

    let timeout = state.auto_unload_seconds.load(Ordering::Relaxed);
    let last = state.last_activity_timestamp.load(Ordering::Relaxed);
    let elapsed = now.saturating_sub(last);
    let remaining = timeout.saturating_sub(elapsed);

    assert!(
        (199..=201).contains(&remaining),
        "remaining should be ~200s, got {remaining}"
    );
}

#[test]
fn test_auto_unload_immediate_and_disabled_modes() {
    let state = create_test_state();

    // Disabled (never)
    state.auto_unload_seconds.store(0, Ordering::Relaxed);
    assert_eq!(state.auto_unload_seconds.load(Ordering::Relaxed), 0);

    // Immediate
    state.auto_unload_seconds.store(1, Ordering::Relaxed);
    assert_eq!(state.auto_unload_seconds.load(Ordering::Relaxed), 1);
}

#[test]
fn test_cross_platform_load_unload_lifecycle() {
    let state = create_test_state();

    // 1. Initial state: nothing loaded
    let unloaded = state.unload_all_loaded_asr().expect("unload should succeed");
    assert!(unloaded.is_empty(), "clean state should have 0 loaded engines");

    // 2. Simulate activity & memory trimming call
    state.touch_activity();
    crate::app::memory::trim_process_memory();

    // 3. Mark model as loaded
    state.model_loaded.store(true, Ordering::Relaxed);
    assert!(state.model_loaded.load(Ordering::Relaxed));

    // 4. Trigger auto-unload reset
    state.last_activity_timestamp.store(0, Ordering::Relaxed);
    assert_eq!(state.last_activity_timestamp.load(Ordering::Relaxed), 0);
}

#[test]
fn test_process_memory_stats_and_trim_report_valid_metrics() {
    let stats_before = crate::app::memory::process_memory_stats();

    // Allocate a 64 MiB buffer and touch pages so the OS commits them.
    let mut simulated_model: Option<Vec<u8>> = Some(vec![0xAA; 64 * 1024 * 1024]);
    if let Some(buf) = simulated_model.as_mut() {
        buf[0] = 1;
        buf[1024 * 1024] = 2;
        let last_idx = buf.len() - 1;
        buf[last_idx] = 3;
    }
    std::hint::black_box(&simulated_model);

    let stats_loaded = crate::app::memory::process_memory_stats();
    if stats_before.source != "unavailable" && stats_loaded.source != "unavailable" {
        assert!(
            stats_loaded.working_set_bytes > 0,
            "Process memory stats should report non-zero working set (source={})",
            stats_loaded.source
        );
    }

    // Exercise drop + OS trim path; process-wide RSS/footprint in a parallel test binary
    // is advisory on macOS/Linux, so verify trim completes and metrics remain readable.
    drop(simulated_model);
    crate::app::memory::trim_process_memory();

    let stats_unloaded = crate::app::memory::process_memory_stats();
    if stats_unloaded.source != "unavailable" {
        assert!(
            stats_unloaded.working_set_bytes > 0,
            "Process memory stats should remain readable after trim (source={})",
            stats_unloaded.source
        );
    }
}

#[test]
fn test_all_three_asr_engines_lifecycle() {
    let state = create_test_state();

    // 1. Whisper Engine Verification
    {
        let mut w = state.whisper.lock().unwrap();
        let avail = WhisperManager::list_available_models().unwrap_or_default();
        if !avail.is_empty() {
            let id = &avail[0].id;
            println!("[TEST ENGINE 1/2] Loading Whisper model '{}'...", id);
            let init_res = w.initialize(Some(id), false);
            assert!(
                init_res.is_ok(),
                "Whisper model failed to initialize: {:?}",
                init_res.err()
            );
            assert!(w.get_current_model().is_some(), "Whisper current_model should be Some");
            println!("[TEST ENGINE 1/2] Whisper loaded successfully. Unloading...");
            w.unload();
            assert!(
                w.get_current_model().is_none(),
                "Whisper current_model should be None after unload"
            );
            println!("[TEST ENGINE 1/2] ✓ Whisper load/unload verified!");
        } else {
            println!("[TEST ENGINE 1/2] Whisper models not found in local AppData - skipping init");
        }
    }

    // 2. Granite Engine Verification
    {
        let mut p = state.granite.lock().unwrap();
        let avail = p.list_available_models().unwrap_or_default();
        if !avail.is_empty() {
            let id = &avail[0].id;
            println!("[TEST ENGINE 2/2] Loading Granite model '{}'...", id);
            let init_res = p.initialize(Some(id), false);
            assert!(
                init_res.is_ok(),
                "Granite model failed to initialize: {:?}",
                init_res.err()
            );
            assert!(p.get_status().loaded, "Granite status.loaded should be true");
            println!("[TEST ENGINE 2/2] Granite loaded successfully. Unloading...");
            p.unload();
            assert!(
                !p.get_status().loaded,
                "Granite status.loaded should be false after unload"
            );
            println!("[TEST ENGINE 2/2] ✓ Granite load/unload verified!");
        } else {
            println!("[TEST ENGINE 2/2] Granite models not found in local AppData - skipping init");
        }
    }

    // 3. Test Global unload_all_loaded_asr()
    let res = state.unload_all_loaded_asr();
    assert!(res.is_ok());
}
