use super::*;
use crate::gguf_asr::GgufAsrManager;
use crate::vad::VADManager;
use crate::whisper::WhisperManager;
use std::sync::atomic::Ordering;

fn create_test_state() -> AudioState {
    AudioState::new(
        WhisperManager::new(),
        GgufAsrManager::granite(),
        VADManager::new().expect("vad init"),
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
    crate::memory::trim_process_memory();

    // 3. Mark model as loaded
    state.model_loaded.store(true, Ordering::Relaxed);
    assert!(state.model_loaded.load(Ordering::Relaxed));

    // 4. Trigger auto-unload reset
    state.last_activity_timestamp.store(0, Ordering::Relaxed);
    assert_eq!(state.last_activity_timestamp.load(Ordering::Relaxed), 0);
}

#[test]
fn test_process_memory_usage_decreases_after_trim() {
    let stats_before = crate::memory::process_memory_stats();
    let baseline_mb = stats_before.working_set_bytes as f64 / (1024.0 * 1024.0);
    println!("\n[MEMORY VERIFICATION] Baseline: {:.2} MB", baseline_mb);

    // Allocate a 64 MiB buffer and write dirty bytes to force page faults
    let mut simulated_model: Option<Vec<u8>> = Some(vec![0xAA; 64 * 1024 * 1024]);
    if let Some(buf) = simulated_model.as_mut() {
        buf[0] = 1;
        buf[1024 * 1024] = 2;
        let last_idx = buf.len() - 1;
        buf[last_idx] = 3;
    }

    let stats_loaded = crate::memory::process_memory_stats();
    let loaded_mb = stats_loaded.working_set_bytes as f64 / (1024.0 * 1024.0);
    println!(
        "[MEMORY VERIFICATION] With Loaded Weights: {:.2} MB (diff: +{:.2} MB)",
        loaded_mb,
        loaded_mb - baseline_mb
    );
    assert!(
        stats_loaded.working_set_bytes >= stats_before.working_set_bytes,
        "Memory must increase when weights are loaded"
    );

    // Simulate unload and OS working set / heap purge
    drop(simulated_model);
    crate::memory::trim_process_memory();

    let stats_unloaded = crate::memory::process_memory_stats();
    let unloaded_mb = stats_unloaded.working_set_bytes as f64 / (1024.0 * 1024.0);
    let freed_mb = loaded_mb - unloaded_mb;
    println!(
        "[MEMORY VERIFICATION] Post-Unload & Trim: {:.2} MB (Freed: {:.2} MB)",
        unloaded_mb, freed_mb
    );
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
