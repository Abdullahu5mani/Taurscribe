//! Bug-hunt proof tests for Track B (Native / unsafe / FFI).
//!
//! Each test asserts the CORRECT (fixed) behavior so it FAILS while the bug is
//! present and PASSES once fixed. Every test is crash-safe (no raw SIGSEGV or
//! fd mutation inside the `cargo test` runner process) and never touches real
//! user app data, microphones, clipboards, or OS keystrokes.

/// Extracts the body `{ ... }` of a Rust function starting at `signature`.
fn extract_fn_body<'a>(src: &'a str, signature: &str) -> &'a str {
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("signature not found: {signature}"));
    let tail = &src[start..];
    let open = tail
        .find('{')
        .unwrap_or_else(|| panic!("opening brace not found for: {signature}"));
    let mut depth = 0usize;
    for (idx, ch) in tail[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &tail[open..open + idx + 1];
                }
            }
            _ => {}
        }
    }
    panic!("unclosed brace for: {signature}");
}

// ============================================================================
// B-02 (P1, macOS): Unchecked CFType -> AXValueRef, missing null check, and
//                   missing AX timeouts on system/window in focused_window_bounds
// ============================================================================

#[cfg(target_os = "macos")]
#[test]
fn b02_focused_window_bounds_guards_null_timeouts_and_axvalue_type_id() {
    let src = include_str!("../dictation/context.rs");
    let body = extract_fn_body(src, "pub(crate) fn focused_window_bounds()");

    let passes_unchecked_system_wide = body.contains("wrap_under_create_rule(AXUIElementCreateSystemWide()");
    assert!(
        !passes_unchecked_system_wide,
        "B-02: focused_window_bounds passes AXUIElementCreateSystemWide() to wrap_under_create_rule without a null check"
    );

    // The type-ID check may live inline or in the `ax_value` helper, but then
    // both AXPosition and AXSize must go through that helper (and nothing may
    // call AXValueGetType/AXValueGetValue directly in this function).
    let helper = extract_fn_body(src, "pub(crate) fn ax_value<");
    let helper_checks = helper.contains("AXValueGetTypeID") && helper.contains("CFGetTypeID");
    let checks_ax_value_type_id = (body.contains("AXValueGetTypeID") && body.contains("CFGetTypeID"))
        || (helper_checks
            && body.contains("ax_value(&position")
            && body.contains("ax_value(&size")
            && !body.contains("AXValueGetValue(")
            && !body.contains("AXValueGetType("));
    assert!(
        checks_ax_value_type_id,
        "B-02: focused_window_bounds calls AXValueGetType/AXValueGetValue without verifying CFGetTypeID == AXValueGetTypeID"
    );

    // Must apply a short AX timeout on system, app, and window (either via ax_copy or per-element timeout).
    let uses_ax_copy_for_window = body.contains("ax_copy(&window") && body.contains("ax_copy(&system");
    let sets_timeout_count = body.matches("AXUIElementSetMessagingTimeout").count();
    assert!(
        uses_ax_copy_for_window || sets_timeout_count >= 3,
        "B-02: focused_window_bounds sets AXUIElementSetMessagingTimeout only {sets_timeout_count} time(s) \
         and does not use ax_copy for system/window, risking up to 12s main-thread stall on hung foreground apps"
    );
}

/// Behaviour: the AXValue reader used by focused_window_bounds returns None for
/// CF objects that aren't AXValues (CFString, CFNull) and for an AXValue of the
/// wrong kind, and reads a real CGPoint AXValue correctly.
#[cfg(target_os = "macos")]
#[test]
fn b02_behaviour_ax_value_rejects_non_axvalue_types() {
    use accessibility_sys::{kAXValueTypeCGPoint, kAXValueTypeCGSize, AXValueCreate};
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::string::CFString;
    use core_graphics::geometry::{CGPoint, CGSize};

    let string = CFString::new("not an AXValue").as_CFType();
    assert!(crate::dictation::context::ax_value::<CGPoint>(&string, kAXValueTypeCGPoint).is_none());

    let null =
        unsafe { CFType::wrap_under_get_rule(core_foundation::base::kCFNull as core_foundation::base::CFTypeRef) };
    assert!(crate::dictation::context::ax_value::<CGSize>(&null, kAXValueTypeCGSize).is_none());

    let p = CGPoint::new(12.5, -3.0);
    let raw = unsafe { AXValueCreate(kAXValueTypeCGPoint, &p as *const CGPoint as *const _) };
    assert!(!raw.is_null());
    let ax = unsafe { CFType::wrap_under_create_rule(raw as _) };
    let got = crate::dictation::context::ax_value::<CGPoint>(&ax, kAXValueTypeCGPoint).expect("CGPoint AXValue");
    assert_eq!((got.x, got.y), (12.5, -3.0));
    // Same AXValue read as the wrong kind is refused.
    assert!(crate::dictation::context::ax_value::<CGSize>(&ax, kAXValueTypeCGSize).is_none());
}

// ============================================================================
// B-03 (P1, Unix): log_file::redirect closes STDOUT_FILENO when fd 1 was closed
// ============================================================================

#[cfg(unix)]
#[test]
fn b03_log_file_start_must_not_close_stdout_when_launched_with_closed_fd1() {
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().expect("locate current test executable");
    let output = Command::new(exe)
        .args([
            "--exact",
            "bughunt::track_b::b03_subprocess_helper",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("TAURSCRIBE_BUGHUNT_B03", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn B-03 subprocess");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "B-03 subprocess failed (status={:?}):\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        output.status
    );
}

/// Isolated single-threaded subprocess helper for B-03 so the main `cargo test`
/// runner's own fd 1/2 are never mutated.
#[cfg(unix)]
#[test]
#[ignore = "subprocess helper invoked by b03_log_file_start_must_not_close_stdout_when_launched_with_closed_fd1"]
fn b03_subprocess_helper() {
    if std::env::var_os("TAURSCRIBE_BUGHUNT_B03").is_none() {
        return;
    }

    // Pre-initialize temp test data_dir before touching fds; verify it never touches real app data.
    let data_dir = crate::library::storage::app_data_root().expect("test data_dir");
    let tmp = std::env::temp_dir();
    assert!(
        data_dir.starts_with(&tmp),
        "safety guard: data_dir {:?} must be inside temp_dir {:?}",
        data_dir,
        tmp
    );

    // Save the test harness's piped stdout/stderr so we can restore them before asserting.
    let saved_stdout = unsafe { libc::dup(libc::STDOUT_FILENO) };
    let saved_stderr = unsafe { libc::dup(libc::STDERR_FILENO) };
    assert!(saved_stdout >= 3 && saved_stderr >= 3, "failed to dup std fds");

    // Simulate a launcher spawning Taurscribe with fd 1 (stdout) closed.
    assert_eq!(unsafe { libc::close(libc::STDOUT_FILENO) }, 0);

    // Production entry point: open_fresh() receives fd 1, then redirect() runs dup2 + close(fd).
    crate::app::log_file::start();

    let stdout_flags = unsafe { libc::fcntl(libc::STDOUT_FILENO, libc::F_GETFD) };
    let stdout_errno = std::io::Error::last_os_error().raw_os_error();
    let stderr_flags = unsafe { libc::fcntl(libc::STDERR_FILENO, libc::F_GETFD) };
    // Native libraries write straight to fd 1: that output must land in the log.
    let marker = b"b03-fd1-marker\n";
    let wrote = unsafe { libc::write(libc::STDOUT_FILENO, marker.as_ptr() as *const _, marker.len()) };

    // Restore original harness fds before running assertions and cleanup.
    unsafe {
        libc::dup2(saved_stdout, libc::STDOUT_FILENO);
        libc::dup2(saved_stderr, libc::STDERR_FILENO);
        libc::close(saved_stdout);
        libc::close(saved_stderr);
    }
    let log_text = crate::app::log_file::dir()
        .ok()
        .and_then(|d| std::fs::read_to_string(d.join("taurscribe.log")).ok())
        .unwrap_or_default();
    let _ = std::fs::remove_dir_all(&data_dir);
    assert_eq!(
        wrote,
        marker.len() as isize,
        "B-03: write to fd 1 after log_file::start() failed"
    );
    assert!(
        log_text.contains("b03-fd1-marker"),
        "B-03: output written to fd 1 did not reach taurscribe.log: {log_text:?}"
    );

    assert_ne!(
        stdout_flags, -1,
        "B-03: log_file::start() closed STDOUT_FILENO (fd 1) via unconditional libc::close(fd) (errno={stdout_errno:?})"
    );
    assert_ne!(
        stderr_flags, -1,
        "B-03: log_file::start() left STDERR_FILENO (fd 2) closed"
    );
}

// ============================================================================
// B-04† (P1, Linux): Ephemeral arboard::Clipboard drop on X11 + missing
//                    wayland-data-control feature in Cargo.toml
// ============================================================================

#[test]
fn b04_cargo_toml_enables_arboard_wayland_data_control() {
    let cargo_toml = include_str!("../../Cargo.toml");
    assert!(
        cargo_toml.contains("wayland-data-control"),
        "B-04: src-tauri/Cargo.toml omits arboard's `wayland-data-control` feature, causing Clipboard::new() \
         to fail unconditionally on pure Wayland sessions without XWayland"
    );
}

#[test]
fn b04_linux_clipboard_does_not_drop_ephemeral_arboard_handle_per_write() {
    let snapshot_src = include_str!("../dictation/text_injection/clipboard/snapshot.rs");
    // Locate the non-macOS/non-Windows (Linux) platform module's write_text and restore.
    let linux_marker = "#[cfg(not(any(target_os = \"macos\", target_os = \"windows\")))]";
    let linux_start = snapshot_src
        .find(linux_marker)
        .expect("Linux snapshot module not found");
    let linux_mod = &snapshot_src[linux_start..];
    let write_body = extract_fn_body(linux_mod, "pub(super) fn write_text(");
    let restore_body = extract_fn_body(linux_mod, "pub(super) fn restore(");

    assert!(
        !write_body.contains("Clipboard::new()"),
        "B-04: Linux snapshot::write_text creates and immediately drops a temporary arboard::Clipboard::new(), \
         destroying the X11 selection owner before settle/Ctrl+V"
    );
    assert!(
        !restore_body.contains("Clipboard::new()"),
        "B-04: Linux snapshot::restore creates and immediately drops a temporary arboard::Clipboard::new(), \
         losing the user's restored X11 clipboard immediately"
    );
    // Every other Linux clipboard path must share the persistent handle too.
    let linux_mod_end = linux_mod.find("#[cfg(test)]").unwrap_or(linux_mod.len());
    assert!(
        !linux_mod[..linux_mod_end].contains("Clipboard::new()"),
        "B-04: the Linux snapshot module still opens a throwaway arboard::Clipboard somewhere"
    );
    let ti_src = include_str!("../dictation/text_injection.rs");
    let copy_body = extract_fn_body(ti_src, "pub(crate) fn copy_text(");
    assert!(
        copy_body.contains("with_persistent_clipboard"),
        "B-04: copy_text on Linux drops its arboard handle right after writing"
    );
    assert!(
        extract_fn_body(ti_src, "pub async fn copy_text_to_clipboard(").contains("copy_text("),
        "B-04: copy_text_to_clipboard no longer goes through copy_text"
    );
}

/// Behaviour: the persistent handle slot is created once, reused afterwards,
/// and a failed creation is not cached (the next call tries again).
#[test]
fn b04_behaviour_persistent_clipboard_slot_inits_once_and_retries_after_failure() {
    use crate::dictation::text_injection::reuse_or_init;
    let mut inits = 0;
    let mut slot: Option<u32> = None;
    let failed: Result<&mut u32, &str> = reuse_or_init(&mut slot, || {
        inits += 1;
        Err("no display")
    });
    assert_eq!(failed, Err("no display"));
    assert!(slot.is_none(), "a failed init must not be cached");
    for _ in 0..3 {
        let v = reuse_or_init(&mut slot, || {
            inits += 1;
            Ok::<_, &str>(7)
        })
        .unwrap();
        *v += 1;
    }
    assert_eq!(inits, 2, "one failed + one successful init, then reuse");
    assert_eq!(slot, Some(10), "the same handle was reused by later calls");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "NEEDS-LINUX: run under Xvfb with no clipboard manager and xclip installed"]
fn b04_linux_x11_clipboard_handle_persists_for_external_reader() {
    // On X11 without a clipboard manager, copy_text_to_clipboard must keep the
    // selection owner alive so an independent X11 client can read it.
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(crate::dictation::text_injection::copy_text_to_clipboard(
        "taurscribe-b04-x11-check".into(),
    ))
    .expect("copy_text_to_clipboard");
    let out = std::process::Command::new("xclip")
        .args(["-o", "-selection", "clipboard"])
        .output()
        .expect("run xclip");
    assert!(out.status.success(), "xclip failed: {:?}", out.status);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "taurscribe-b04-x11-check",
        "B-04: clipboard text vanished on X11 after arboard::Clipboard was dropped"
    );
}

// ============================================================================
// B-05 (P2, macOS): Missing null check on CFArray element before
//                   CFType::wrap_under_get_rule (CFRetain(NULL)) in meeting_browser.rs
// ============================================================================

#[cfg(target_os = "macos")]
#[test]
fn b05_cfarray_get_can_yield_null_and_meeting_browser_must_null_check() {
    use core_foundation::array::CFArray;
    use core_foundation::base::TCFType;
    use std::ffi::c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFArrayCreate(
            allocator: *const c_void,
            values: *const *const c_void,
            num_values: isize,
            callbacks: *const c_void,
        ) -> *const c_void;
    }

    // 1. Live macOS CoreFoundation proof that CFArray::get(0) returns Some(null),
    //    i.e., `if let Some(child) = array.get(index)` does NOT protect against NULL.
    let values: [*const c_void; 1] = [std::ptr::null()];
    let raw = unsafe { CFArrayCreate(std::ptr::null(), values.as_ptr(), 1, std::ptr::null()) };
    assert!(!raw.is_null(), "CFArrayCreate failed");
    let array: CFArray<*const c_void> = unsafe { CFArray::wrap_under_create_rule(raw as _) };
    let first = array
        .get(0)
        .expect("CFArray::get(0) must return Some for length-1 array");
    assert!(
        (*first).is_null(),
        "CFArray with null callbacks holds a NULL element pointer inside Some(...)"
    );

    // 2. Assert both AXWindows/AXChildren loops in meeting_browser.rs null-check
    //    the element pointer before calling CFType::wrap_under_get_rule: inline,
    //    or by taking every child through `ax_child`, which checks before it retains.
    let src = include_str!("../meetings/meeting_detector/browser_activity.rs");
    let probe_body = extract_fn_body(src, "fn probe_web_area(");
    let observe_body = extract_fn_body(src, "fn observe(");
    let helper = src.find("fn ax_child(").map(|_| extract_fn_body(src, "fn ax_child("));
    let helper_checks = helper.is_some_and(|body| {
        let check = body.find("is_null()");
        let wrap = body.find("wrap_under_get_rule(");
        matches!((check, wrap), (Some(c), Some(w)) if c < w)
    });
    let null_checked = |body: &str| {
        body.contains("is_null()")
            || (helper_checks && body.contains("ax_child(") && !body.contains("wrap_under_get_rule("))
    };

    assert!(
        null_checked(probe_body),
        "B-05: meeting_browser::probe_web_area passes *child from CFArray::get directly to \
         CFType::wrap_under_get_rule without a null check (CFRetain(NULL) -> EXC_BAD_ACCESS)"
    );
    assert!(
        null_checked(observe_body),
        "B-05: meeting_browser::observe passes *child from CFArray::get directly to \
         CFType::wrap_under_get_rule without a null check (CFRetain(NULL) -> EXC_BAD_ACCESS)"
    );
}

// ============================================================================
// B-06† (P2, Linux): Legacy /dev/uinput UinputUserDev struct is 348 bytes
//                    instead of 1116 bytes (-EINVAL)
// ============================================================================

#[test]
fn b06_uinput_user_dev_matches_linux_1116_byte_abi() {
    // Verify the exact ABI size discrepancy: 80 + 8 + 4 + 1*256 = 348 vs 80 + 8 + 4 + 4*256 = 1116.
    #[repr(C)]
    struct InputId {
        bustype: u16,
        vendor: u16,
        product: u16,
        version: u16,
    }
    #[repr(C)]
    struct BuggyUinputUserDev {
        name: [std::ffi::c_char; 80],
        id: InputId,
        ff_effects_max: u32,
        effects_max: [i32; 64],
    }
    #[repr(C)]
    struct CorrectLinuxUinputUserDev {
        name: [std::ffi::c_char; 80],
        id: InputId,
        ff_effects_max: u32,
        absmax: [i32; 64],
        absmin: [i32; 64],
        absfuzz: [i32; 64],
        absflat: [i32; 64],
    }
    assert_eq!(std::mem::size_of::<BuggyUinputUserDev>(), 348);
    assert_eq!(std::mem::size_of::<CorrectLinuxUinputUserDev>(), 1116);

    let src = include_str!("../dictation/text_injection/linux.rs");
    let struct_body = extract_fn_body(src, "struct UinputUserDev");
    let has_all_four_abs_arrays = struct_body.contains("absmax")
        && struct_body.contains("absmin")
        && struct_body.contains("absfuzz")
        && struct_body.contains("absflat");
    assert!(
        has_all_four_abs_arrays,
        "B-06: text_injection_linux.rs defines UinputUserDev with only one [i32; 64] array (348 bytes) \
         instead of absmax/absmin/absfuzz/absflat (1116 bytes), causing write(/dev/uinput) to fail with -EINVAL"
    );
}

/// Behaviour: the structs production writes to /dev/uinput have the kernel's
/// exact sizes (repr(C), same on every target).
#[test]
fn b06_behaviour_production_uinput_structs_match_kernel_abi() {
    let (setup, user_dev) = crate::dictation::text_injection::uinput_abi_sizes();
    assert_eq!(setup, 92, "struct uinput_setup");
    assert_eq!(user_dev, 1116, "struct uinput_user_dev");
}

#[cfg(target_os = "linux")]
#[test]
fn b06_linux_uinput_setup_and_user_dev_sizes() {
    #[repr(C)]
    struct InputId {
        bustype: u16,
        vendor: u16,
        product: u16,
        version: u16,
    }
    #[repr(C)]
    struct UinputSetup {
        id: InputId,
        name: [std::ffi::c_char; 80],
        ff_effects_max: u32,
    }
    assert_eq!(std::mem::size_of::<UinputSetup>(), 92);

    let src = include_str!("../dictation/text_injection/linux.rs");
    let struct_body = extract_fn_body(src, "struct UinputUserDev");
    assert!(
        !struct_body.contains("effects_max: [i32; 64]"),
        "B-06: UinputUserDev still has truncated 348-byte layout on Linux"
    );
}

// ============================================================================
// B-07 (P2, NEEDS-MIRI): Stacked Borrows / Box noalias UB in self-referential
//                        ModelContext + unnecessary unsafe impl Sync in llm.rs
// ============================================================================

/// Self-referential model/context ownership, mirroring `llm.rs::ModelContext`
/// as fixed: the model is owned through a `NonNull` from `Box::into_raw`, the
/// context borrows it, and `Drop` frees the context before the model. Run
/// under Miri; it must report no Stacked Borrows violation:
/// `cargo +nightly miri test --lib bughunt::track_b::b07 -- --ignored`
///
/// (Before the fix, llm.rs moved a `Box<LlamaModel>` into the struct after
/// borrowing `&*model` into the context. Moving a `Box` is a Unique retag of
/// its allocation, which pops the context's SharedReadOnly tag; Miri reports
/// "trying to retag ... but that tag does not exist in the borrow stack" when
/// the context is next used. That pattern was this test's original body.)
#[test]
#[ignore = "run under miri"]
fn b07_miri_model_context_box_self_ref_stacked_borrows() {
    use std::sync::Mutex;

    struct FakeModel {
        weight: u64,
    }

    struct FakeContext<'m> {
        model: &'m FakeModel,
    }

    impl Drop for FakeContext<'_> {
        fn drop(&mut self) {
            // Mirrors llama.cpp's context destructor reading the model during drop.
            let _ = std::hint::black_box(self.model.weight);
        }
    }

    struct FakeModelContext {
        context: std::mem::ManuallyDrop<FakeContext<'static>>,
        model: std::ptr::NonNull<FakeModel>,
    }

    impl FakeModelContext {
        fn model(&self) -> &FakeModel {
            unsafe { self.model.as_ref() }
        }
    }

    impl Drop for FakeModelContext {
        fn drop(&mut self) {
            unsafe {
                std::mem::ManuallyDrop::drop(&mut self.context);
                drop(Box::from_raw(self.model.as_ptr()));
            }
        }
    }

    // Same steps as LLMEngine::new_on after the fix.
    let model = std::ptr::NonNull::from(Box::leak(Box::new(FakeModel { weight: 42 })));
    let model_ref: &'static FakeModel = unsafe { model.as_ref() };
    let context = FakeContext { model: model_ref };
    let mc = FakeModelContext {
        context: std::mem::ManuallyDrop::new(context),
        model,
    };
    let locked = Mutex::new(mc);
    {
        let guard = locked.lock().unwrap();
        assert_eq!(guard.context.model.weight, 42);
        assert_eq!(guard.model().weight, 42);
    }
    // The engine itself is moved around after construction.
    let moved = locked;
    drop(moved);
}

/// Runs in every `cargo test`: llm.rs keeps the shape the Miri test above
/// checks (no `Box<LlamaModel>` field moved after the borrow, no lifetime
/// transmute, context dropped before the model, no needless `Sync`, backend
/// dropped after the model and context).
#[test]
fn b07_llm_model_context_owns_model_by_raw_pointer_and_drops_in_order() {
    let src = include_str!("../dictation/llm.rs");
    let prod = &src[..src.find("#[cfg(test)]").unwrap_or(src.len())];
    let st = extract_fn_body(prod, "struct ModelContext");
    assert!(st.contains("NonNull<LlamaModel>") && !st.contains("Box<LlamaModel>"));
    assert!(st.contains("ManuallyDrop<"));
    let drop_body = extract_fn_body(prod, "impl Drop for ModelContext");
    let ctx = drop_body
        .find("ManuallyDrop::drop(&mut self.context)")
        .expect("context dropped in Drop");
    let model = drop_body.find("Box::from_raw(self.model").expect("model freed in Drop");
    assert!(ctx < model, "the context must be dropped before the model it borrows");
    assert!(!prod.contains("unsafe impl Sync for ModelContext"));
    assert!(!prod.contains("std::mem::transmute::<llama_cpp_2::context::LlamaContext"));
    let engine = extract_fn_body(prod, "pub struct LLMEngine");
    assert!(
        engine.find("model_context:").unwrap() < engine.find("backend:").unwrap(),
        "backend must be declared after model_context so it drops last"
    );
}

// ============================================================================
// B-08 (P2, macOS): Missing autoreleasepool in text_injection::frontmost_bundle_id
// ============================================================================

#[cfg(target_os = "macos")]
#[test]
fn b08_frontmost_bundle_id_uses_autoreleasepool_and_safe_msg_send() {
    let src = include_str!("../dictation/text_injection.rs");
    let body = extract_fn_body(src, "fn frontmost_bundle_id()");

    assert!(
        body.contains("autoreleasepool"),
        "B-08: text_injection::frontmost_bundle_id() invokes NSWorkspace/NSRunningApplication/NSString \
         on Tokio blocking workers without an autoreleasepool, leaking Objective-C objects on every paste"
    );
    assert!(
        !body.contains("extern \"C\""),
        "B-08: text_injection::frontmost_bundle_id() still uses raw extern objc_msgSend instead of objc2::msg_send!"
    );
}

/// Behaviour: frontmost_bundle_id runs repeatedly on a fresh non-main thread
/// (like a Tokio blocking worker, with no pool of its own) without crashing,
/// and gives the same well-formed answer each time. Read-only: nothing is
/// typed or focused.
#[cfg(target_os = "macos")]
#[test]
fn b08_behaviour_frontmost_bundle_id_on_poolless_worker_thread() {
    let answers = std::thread::spawn(|| {
        (0..200)
            .map(|_| crate::dictation::text_injection::frontmost_bundle_id())
            .collect::<Vec<_>>()
    })
    .join()
    .expect("frontmost_bundle_id panicked on a worker thread");
    for id in answers.iter().flatten() {
        assert!(!id.is_empty() && !id.contains('\0'), "malformed bundle id {id:?}");
    }
}

// ============================================================================
// B-09† (P2, Windows): TOCTOU race between 60ms background hide_window and
//                      subsequent show() in overlay_windows.rs
// ============================================================================

#[test]
fn b09_overlay_windows_serializes_hide_with_show_on_main_thread() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};

    // 1. Deterministic reproduction of the TOCTOU window in overlay_windows.rs:205-212:
    //    hide thread passes `now == shown`, is preempted while show() bumps SHOW_GEN
    //    and sets visible=true, then hide thread resumes and sets visible=false.
    let show_gen = Arc::new(AtomicU64::new(1));
    let visible = Arc::new(AtomicBool::new(true));
    let after_check = Arc::new(Barrier::new(2));
    let after_show = Arc::new(Barrier::new(2));

    let g = show_gen.clone();
    let v = visible.clone();
    let b1 = after_check.clone();
    let b2 = after_show.clone();
    let stale_hide = std::thread::spawn(move || {
        let shown = 1u64;
        if g.load(Ordering::SeqCst) == shown {
            b1.wait(); // preempted right after passing SHOW_GEN check
            b2.wait(); // resumes after new show() ran
            v.store(false, Ordering::SeqCst);
        }
    });
    after_check.wait();
    show_gen.fetch_add(1, Ordering::SeqCst);
    visible.store(true, Ordering::SeqCst);
    after_show.wait();
    stale_hide.join().unwrap();
    assert!(
        !visible.load(Ordering::SeqCst),
        "sanity check: unsynchronized check-then-act allows stale hide to clobber newer show"
    );

    // 2. Assert overlay_windows.rs::hide serializes hide_window on the UI thread
    //    via run_on_main_thread (re-checking SHOW_GEN inside the UI closure).
    let src = include_str!("../app/overlay/windows.rs");
    let hide_body = extract_fn_body(src, "pub fn hide(");
    assert!(
        hide_body.contains("run_on_main_thread"),
        "B-09: overlay_windows::webview::hide calls hide_window off-thread after checking SHOW_GEN, \
         creating a TOCTOU race with concurrent show()"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn b09_windows_show_and_hide_both_dispatch_to_main_thread() {
    let src = include_str!("../app/overlay/windows.rs");
    let show_body = extract_fn_body(src, "pub fn show(");
    let hide_body = extract_fn_body(src, "pub fn hide(");
    assert!(
        show_body.contains("run_on_main_thread") && hide_body.contains("run_on_main_thread"),
        "B-09: overlay_windows show/hide must both serialize ShowWindow on the UI thread"
    );
}

// ============================================================================
// B-10† (P2, Windows): Multi-group GroupMask[0] affinity corruption and
//                      missing record-size bound check in platform_tuning.rs
// ============================================================================

#[test]
fn b10_platform_tuning_checks_core_record_size_and_processor_groups() {
    let src = include_str!("../app/platform_tuning.rs");
    let query_body = extract_fn_body(src, "pub fn query_logical_processor_cores()");
    let apply_body = extract_fn_body(src, "pub fn apply_thread_performance_affinity()");

    // (1) Must validate `size` covers the Processor + GroupMask[0] fields before read_unaligned,
    //     not just `size < HEADER` (8 bytes).
    let checks_processor_record_size = query_body.contains("offset_of!")
        || query_body.contains("size_of::<PROCESSOR_RELATIONSHIP>")
        || query_body.contains("min_core")
        || query_body.contains("MIN_CORE")
        || query_body.contains("GroupMask")
            && (query_body.contains("size < ") && query_body.matches("size < ").count() >= 2);
    assert!(
        checks_processor_record_size,
        "B-10: query_logical_processor_cores only checks `size < HEADER` (8 bytes) before reading \
         EfficiencyClass/GroupCount/GroupMask[0] via read_unaligned"
    );

    // (2) Must read GroupMask[0].Group so >64-CPU multi-group systems do not OR masks across groups.
    let reads_group_index =
        query_body.contains("GroupMask[0].Group") || query_body.contains(".Group)") || query_body.contains(".Group;");
    assert!(
        reads_group_index,
        "B-10: query_logical_processor_cores ignores GroupMask[0].Group, causing multi-group P-core masks \
         to be ORed together into a single Group 0 affinity mask"
    );

    // (3) Must check SetThreadAffinityMask's 0 error return.
    assert!(
        apply_body.contains("prev_mask == 0") || apply_body.contains("== 0"),
        "B-10: apply_thread_performance_affinity ignores SetThreadAffinityMask returning 0 (error)"
    );
}

/// Behaviour (shared parser): cores spread over two processor groups give no
/// pinning mask; one group still works; a core record too short to hold
/// GroupMask[0] (header-sized) is skipped, never read past.
#[test]
fn b10_behaviour_multi_group_and_truncated_core_records_are_not_pinned() {
    use crate::app::platform_tuning::{
        build_synthetic_core_record_in_group, compute_hybrid_p_core_mask, parse_processor_info_bytes, MIN_CORE_RECORD,
    };

    let mut one_group = Vec::new();
    one_group.extend(build_synthetic_core_record_in_group(1, 0b0011, 0));
    one_group.extend(build_synthetic_core_record_in_group(0, 0b1100, 0));
    let cores = parse_processor_info_bytes(&one_group).expect("single-group cores parse");
    assert_eq!(compute_hybrid_p_core_mask(&cores), Some(0b0011));

    let mut two_groups = Vec::new();
    two_groups.extend(build_synthetic_core_record_in_group(1, 0b0011, 0));
    two_groups.extend(build_synthetic_core_record_in_group(1, 0b0011, 1));
    two_groups.extend(build_synthetic_core_record_in_group(0, 0b1100, 1));
    assert_eq!(
        parse_processor_info_bytes(&two_groups),
        None,
        "B-10: masks from different processor groups must not be ORed into one affinity mask"
    );

    // A core record whose Size is just the 8-byte header.
    let mut short = Vec::new();
    short.extend_from_slice(&0u32.to_ne_bytes());
    short.extend_from_slice(&8u32.to_ne_bytes());
    short.extend(build_synthetic_core_record_in_group(1, 0b0001, 0));
    assert_eq!(parse_processor_info_bytes(&short), Some(vec![(1, 0b0001)]));
    const { assert!(MIN_CORE_RECORD > 8) };
}

#[cfg(target_os = "windows")]
#[test]
fn b10_windows_processor_record_requires_more_than_header_bytes() {
    use windows::Win32::System::SystemInformation::SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;

    // Prove on Windows that a RelationProcessorCore record needs far more than 8 bytes.
    assert!(std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() >= 48);

    let src = include_str!("../app/platform_tuning.rs");
    let query_body = extract_fn_body(src, "pub fn query_logical_processor_cores()");
    assert!(
        query_body.contains("GroupMask[0].Group") || query_body.contains(".Group)"),
        "B-10: Windows query_logical_processor_cores must inspect GroupMask[0].Group"
    );
}

// ============================================================================
// B-11† (P2, Linux): Wayland RemoteDesktopPortal advertised as selectable stub
//                    and ephemeral /dev/uinput created per paste
// ============================================================================

#[test]
fn b11_select_text_injection_backend_must_not_return_unimplemented_portal_stub() {
    use crate::dictation::text_injection::{select_text_injection_backend, TextInjectionBackend};

    // Live runtime check (cross-platform!): when only xdg-desktop-portal is present
    // on Wayland, select_text_injection_backend MUST NOT claim Ok(RemoteDesktopPortal)
    // because RemoteDesktopPortal has sends_key == false and try_tier always errors.
    let result = select_text_injection_backend(Some("wayland"), false, false, false, true);
    assert!(
        result.is_err() || result != Ok(TextInjectionBackend::RemoteDesktopPortal),
        "B-11: select_text_injection_backend(Some(\"wayland\"), false, false, false, true) returned {:?}, \
         advertising RemoteDesktopPortal even though it never sends keystrokes",
        result
    );
}

#[test]
fn b11_uinput_virtual_keyboard_must_be_reused_not_destroyed_per_paste() {
    let src = include_str!("../dictation/text_injection/linux.rs");
    let uinput_body = extract_fn_body(src, "fn try_uinput_ctrl_v()");
    assert!(
        !uinput_body.contains("UI_DEV_DESTROY"),
        "B-11: try_uinput_ctrl_v creates and destroys a fresh /dev/uinput device with fixed 50ms/20ms \
         sleeps on every paste instead of keeping a persistent device behind a Mutex"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn b11_linux_wayland_portal_only_is_not_reported_ready() {
    let res =
        crate::dictation::text_injection::select_text_injection_backend(Some("wayland"), false, false, false, true);
    assert!(
        res.is_err(),
        "B-11: Wayland with only portal available must return Err until portal injection is implemented, got {res:?}"
    );
}

// ============================================================================
// NEW BUG B-N1 (P2, all platforms): platform_tuning::parse_processor_info_bytes
//   reads 4 bytes past a truncated 36-byte record into the next record on 64-bit,
//   and fails to reject malformed `size < 8` records (sliding offset mid-header)
// ============================================================================

#[test]
fn bn1_parse_processor_info_bytes_must_not_read_past_record_boundary_or_slide_sub_header() {
    use crate::app::platform_tuning::{build_synthetic_core_record, parse_processor_info_bytes};

    // Case 1 (64-bit cross-record read):
    // Build a truncated 36-byte RelationProcessorCore record (size=36, eff=1, group_count=1,
    // first 4 bytes of mask = 0x0000_0003) followed immediately by a second record whose
    // leading Relationship u32 is 0xDEAD_BEEF.
    // On 64-bit (size_of::<usize>() == 8), a valid mask needs bytes [32..40] (size >= 40).
    // Checking `size >= 36` + `offset + 40 <= buffer.len()` reads bytes 36..40 from record 2!
    if std::mem::size_of::<usize>() == 8 {
        let mut buf = Vec::new();
        buf.extend_from_slice(&0u32.to_ne_bytes()); // rel = RelationProcessorCore (0)
        buf.extend_from_slice(&36u32.to_ne_bytes()); // size = 36 (TRUNCATED on 64-bit!)
        buf.push(0u8); // flags
        buf.push(1u8); // efficiency_class = 1
        buf.extend_from_slice(&[0u8; 20]); // reserved
        buf.extend_from_slice(&1u16.to_ne_bytes()); // group_count = 1
        buf.extend_from_slice(&0x0000_0003u32.to_ne_bytes()); // only 4 bytes fit in size=36
        assert_eq!(buf.len(), 36);

        // Second record: non-core relationship (0xDEAD_BEEF), size = 16
        buf.extend_from_slice(&0xDEAD_BEEFu32.to_ne_bytes());
        buf.extend_from_slice(&16u32.to_ne_bytes());
        buf.extend_from_slice(&[0u8; 8]);

        let parsed = parse_processor_info_bytes(&buf);
        assert_eq!(
            parsed, None,
            "B-N1: parse_processor_info_bytes read 4 bytes past a 36-byte record boundary into the next \
             record's header, returning corrupted mask {parsed:?}"
        );
    }

    // Case 2 (malformed size < 8 header slide):
    // First record claims size = 4 (< 8-byte header). Parser must stop instead of
    // advancing offset by 4 into the middle of the header and parsing shifted bytes.
    let mut slide_buf = Vec::new();
    slide_buf.extend_from_slice(&99u32.to_ne_bytes()); // offset 0..4: rel = 99
    slide_buf.extend_from_slice(&4u32.to_ne_bytes()); // offset 4..8: size = 4 (< HEADER!)
    slide_buf.extend_from_slice(&8u32.to_ne_bytes()); // offset 8..12: read as size=8 when offset slides to 4!
    slide_buf.extend_from_slice(&build_synthetic_core_record(1, 0x3)); // offset 12..60
    let parsed_slide = parse_processor_info_bytes(&slide_buf);
    assert_eq!(
        parsed_slide, None,
        "B-N1: parse_processor_info_bytes accepted malformed record with size=4 (< 8-byte header) \
         and slid into shifted bytes, returning {parsed_slide:?}"
    );
}

// ============================================================================
// NEW BUG B-N2 (P2, macOS): Non-atomic SHOW_GEN fetch_add + load in
//   overlay_macos::show lets show() capture a concurrent hide()'s generation
//   and re-show a hidden panel 150ms later
// ============================================================================

#[cfg(target_os = "macos")]
#[test]
fn bn2_overlay_macos_show_captures_generation_atomically() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};

    // 1. Demonstrate with a deterministic barrier how separate fetch_add + load lets
    //    show() capture hide()'s generation, causing show's 150ms timer to pass
    //    `SHOW_GEN == gen` even though hide() ran after show().
    let show_gen = Arc::new(AtomicU64::new(0));
    let after_show_inc = Arc::new(Barrier::new(2));
    let after_hide_inc = Arc::new(Barrier::new(2));

    let g = show_gen.clone();
    let b1 = after_show_inc.clone();
    let b2 = after_hide_inc.clone();
    let show_thread = std::thread::spawn(move || {
        g.fetch_add(1, Ordering::SeqCst);
        b1.wait(); // hide() runs here!
        b2.wait();
        g.load(Ordering::SeqCst) // steals hide()'s generation!
    });

    after_show_inc.wait();
    let hide_gen = show_gen.fetch_add(1, Ordering::SeqCst) + 1;
    after_hide_inc.wait();
    let captured_show_gen = show_thread.join().unwrap();
    assert_eq!(
        captured_show_gen, hide_gen,
        "sanity check: non-atomic fetch_add + load lets show() steal hide()'s generation"
    );

    // 2. Assert overlay_macos::show captures `fetch_add(1, ...) + 1` atomically
    //    (matching overlay_macos::hide) instead of doing a separate SHOW_GEN.load().
    let src = include_str!("../app/overlay/mac.rs");
    let show_body = extract_fn_body(src, "pub fn show(");
    let first_closure = show_body.find("std::thread::spawn").unwrap_or(show_body.len());
    let preamble = &show_body[..first_closure];
    assert!(
        !preamble.contains("SHOW_GEN.load("),
        "B-N2: overlay_macos::show performs SHOW_GEN.fetch_add(1) followed by a separate SHOW_GEN.load(), \
         allowing a concurrent hide() to be hijacked and re-shown at alpha 1.0 by the 150ms fallback timer"
    );
}

/// Behaviour: the generation step show() and hide() now share hands every
/// concurrent caller a distinct generation (the old fetch_add + load let two
/// callers end up with the same one).
#[cfg(target_os = "macos")]
#[test]
fn bn2_behaviour_next_generation_is_unique_under_contention() {
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Barrier};
    let counter = Arc::new(AtomicU64::new(0));
    let start = Arc::new(Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let (counter, start) = (counter.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                (0..2000)
                    .map(|_| crate::app::overlay::next_generation(&counter))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut all: Vec<u64> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
    all.sort_unstable();
    let n = all.len();
    all.dedup();
    assert_eq!(all.len(), n, "two callers got the same generation");
    assert_eq!(all, (1..=n as u64).collect::<Vec<_>>());
}

// ============================================================================
// NEW BUG B-N3 (P2, macOS): Unchecked CFType -> AXUIElementRef cast in
//   text_injection::ax_insert + missing autoreleasepool on NSPasteboard calls
//   in text_injection_clipboard_snapshot.rs (including 100-iter echo thread)
// ============================================================================

#[cfg(target_os = "macos")]
#[test]
fn bn3_ax_insert_checks_cftype_and_clipboard_snapshot_drains_autoreleasepool() {
    // 1. text_injection::ax_insert casts AXFocusedUIElement directly to AXUIElementRef
    //    without checking CFGetTypeID(focused) == AXUIElementGetTypeID().
    let ti_src = include_str!("../dictation/text_injection.rs");
    let ax_insert_body = extract_fn_body(ti_src, "fn ax_insert(");
    // The check may be inline or in `is_ax_element`, but it must run on
    // `focused` before the cast to AXUIElementRef.
    let helper = extract_fn_body(ti_src, "pub(crate) fn is_ax_element(");
    let helper_checks = helper.contains("AXUIElementGetTypeID") && helper.contains("CFGetTypeID");
    let cast_at = ax_insert_body.find("as accessibility_sys::AXUIElementRef");
    let checked_before_cast = match (ax_insert_body.find("is_ax_element(focused)"), cast_at) {
        (Some(check), Some(cast)) => helper_checks && check < cast,
        _ => false,
    };
    assert!(
        (ax_insert_body.contains("AXUIElementGetTypeID") && ax_insert_body.contains("CFGetTypeID"))
            || checked_before_cast,
        "B-N3: text_injection::ax_insert casts AXFocusedUIElement CFTypeRef to AXUIElementRef \
         without verifying CFGetTypeID == AXUIElementGetTypeID"
    );

    // 2. text_injection_clipboard_snapshot.rs macOS platform::{token, unchanged_since, clear}
    //    call NSPasteboard::generalPasteboard() without autoreleasepool, leaking ObjC objects
    //    on Tokio blocking workers and up to 100x on the raw `clipboard-echo` OS thread.
    let snap_src = include_str!("../dictation/text_injection/clipboard/snapshot.rs");
    let mac_marker = "#[cfg(target_os = \"macos\")]\nmod platform";
    let mac_start = snap_src
        .find(mac_marker)
        .expect("macOS snapshot platform mod not found");
    let mac_mod = &snap_src[mac_start..];
    for sig in [
        "pub(super) fn token()",
        "pub(super) fn unchanged_since(",
        "pub(super) fn clear()",
    ] {
        let body = extract_fn_body(mac_mod, sig);
        assert!(
            body.contains("autoreleasepool"),
            "B-N3: macOS clipboard snapshot `{sig}` calls NSPasteboard::generalPasteboard() \
             without autoreleasepool (leaks on worker and clipboard-echo threads)"
        );
    }
}

/// Behaviour: the AXFocusedUIElement type check accepts a real AXUIElement
/// and refuses null and other CF types.
#[cfg(target_os = "macos")]
#[test]
fn bn3_behaviour_is_ax_element_rejects_non_elements() {
    use crate::dictation::text_injection::is_ax_element;
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::string::CFString;

    assert!(!is_ax_element(std::ptr::null()));
    let s = CFString::new("focused?");
    assert!(!is_ax_element(s.as_CFTypeRef()));
    assert!(!is_ax_element(
        unsafe { core_foundation::base::kCFNull } as core_foundation::base::CFTypeRef
    ));
    let system = unsafe { accessibility_sys::AXUIElementCreateSystemWide() };
    assert!(!system.is_null());
    let system = unsafe { CFType::wrap_under_create_rule(system as _) };
    assert!(is_ax_element(system.as_CFTypeRef()));
}

// ============================================================================
// NEW BUG B-N4 (P2, all platforms): Non-atomic std::fs::write in
//   system_audio::save_marker truncates mute marker on crash, defeating watchdog
// ============================================================================

#[test]
fn bn4_system_audio_save_marker_writes_atomically() {
    let src = include_str!("../audio/system_audio.rs");
    let body = extract_fn_body(src, "fn save_marker(");
    assert!(
        !body.contains("std::fs::write(&path"),
        "B-N4: system_audio::save_marker truncates audio-muted-by-taurscribe.json in place via std::fs::write; \
         a crash/SIGKILL mid-write leaves 0-byte JSON, causing load_marker() to return None and speakers to stay muted"
    );
}

/// Behaviour (Unix): save_marker replaces the record instead of truncating it
/// in place. A hard link to the old record keeps the old bytes (a new file was
/// renamed over the name), and the new record reads back.
#[cfg(unix)]
#[test]
fn bn4_behaviour_save_marker_replaces_the_file_instead_of_truncating_it() {
    let outcome = crate::audio::system_audio::with_marker_for_test(|path, save| {
        let data_root = crate::library::storage::app_data_root().expect("test data root");
        assert!(
            data_root.starts_with(std::env::temp_dir()),
            "must run on the test data dir"
        );
        let previous = std::fs::read(path).ok();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"{\"system\":false}").unwrap();
        let link = path.with_extension("bughunt-link");
        let _ = std::fs::remove_file(&link);
        std::fs::hard_link(path, &link).unwrap();

        save();
        let linked = std::fs::read(&link).unwrap();
        let reads_back = crate::audio::system_audio::marker_names_test_device();

        let _ = std::fs::remove_file(&link);
        match previous {
            Some(bytes) => std::fs::write(path, bytes).unwrap(),
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
        (linked, reads_back)
    });
    let (linked, reads_back) = outcome.expect("marker path");
    assert_eq!(
        linked, b"{\"system\":false}",
        "B-N4: save_marker wrote into the existing file in place (a crash mid-write leaves it truncated)"
    );
    assert!(reads_back, "the new mute record must read back");
}
