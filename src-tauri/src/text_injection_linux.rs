//! Linux paste tiers. The portal is reported by the selector and never sends a key.
use super::TextInjectionBackend;

struct Tier {
    backend: TextInjectionBackend,
    /// False for the remote-desktop portal: selection may report it, pasting never calls it.
    sends_key: bool,
}

const TIERS: &[Tier] = &[
    Tier { backend: TextInjectionBackend::UInput, sends_key: true },
    Tier { backend: TextInjectionBackend::Ydotool, sends_key: true },
    Tier { backend: TextInjectionBackend::Wtype, sends_key: true },
    Tier { backend: TextInjectionBackend::RemoteDesktopPortal, sends_key: false },
    Tier { backend: TextInjectionBackend::Enigo, sends_key: true },
];

/// Detects whether the current runtime environment is a Wayland session.
pub fn is_wayland_session() -> bool {
    if let Ok(disp) = std::env::var("WAYLAND_DISPLAY") {
        if !disp.trim().is_empty() {
            return true;
        }
    }
    if let Ok(sess) = std::env::var("XDG_SESSION_TYPE") {
        if sess.eq_ignore_ascii_case("wayland") {
            return true;
        }
    }
    false
}

pub fn select_text_injection_backend(
    session_type: Option<&str>,
    has_uinput: bool,
    has_ydotool: bool,
    has_wtype: bool,
    has_portal: bool,
) -> Result<TextInjectionBackend, String> {
    let is_wayland = session_type.map(|s| s.eq_ignore_ascii_case("wayland")).unwrap_or(false);
    if !is_wayland {
        return Ok(TextInjectionBackend::Enigo);
    }
    for tier in TIERS {
        if tier.backend == TextInjectionBackend::Enigo {
            continue;
        }
        let ready = match tier.backend {
            TextInjectionBackend::UInput => has_uinput,
            TextInjectionBackend::Ydotool => has_ydotool,
            TextInjectionBackend::Wtype => has_wtype,
            TextInjectionBackend::RemoteDesktopPortal => has_portal,
            TextInjectionBackend::Enigo => false,
        };
        if ready {
            return Ok(tier.backend);
        }
    }
    Err("No Wayland-compatible text injection backend available".into())
}

#[cfg(target_os = "linux")]
pub(super) fn insert(text: &str) -> Result<(), String> {
    if text.is_empty() {
        log::info!(
            "[INSERT] Linux text injection succeeded using backend {:?}",
            TextInjectionBackend::Enigo
        );
        return Ok(());
    }
    let backend = std::cell::Cell::new(TextInjectionBackend::Enigo);
    super::clipboard::paste_clipboard(
        text,
        super::clipboard::PasteTiming {
            settle_ms: 50,
            restore_ms: 800,
            modifier_chord: false,
            remote_client: false,
        },
        false,
        None,
        &|| {
            let chosen = paste_keystroke()?;
            backend.set(chosen);
            Ok(())
        },
    )?;
    log::info!("[INSERT] Linux text injection succeeded using backend {:?}", backend.get());
    Ok(())
}

#[cfg(target_os = "linux")]
fn paste_keystroke() -> Result<TextInjectionBackend, String> {
    if is_wayland_session() {
        for tier in TIERS.iter().filter(|tier| tier.sends_key && tier.backend != TextInjectionBackend::Enigo) {
            if try_tier(tier.backend).is_ok() {
                let via = match tier.backend {
                    TextInjectionBackend::UInput => "/dev/uinput",
                    TextInjectionBackend::Ydotool => "ydotool",
                    TextInjectionBackend::Wtype => "wtype",
                    _ => "tier",
                };
                log::info!("[INSERT] Wayland text injection via {via} succeeded");
                return Ok(tier.backend);
            }
        }
        log::warn!("[INSERT] Wayland injection tiers exhausted, attempting Enigo fallback");
        super::clipboard::simulate_enigo_ctrl_v()?;
        Ok(TextInjectionBackend::Enigo)
    } else {
        super::clipboard::simulate_enigo_ctrl_v()?;
        Ok(TextInjectionBackend::Enigo)
    }
}

#[cfg(target_os = "linux")]
fn try_tier(backend: TextInjectionBackend) -> Result<(), String> {
    match backend {
        TextInjectionBackend::UInput => try_uinput_ctrl_v(),
        TextInjectionBackend::Ydotool => try_ydotool_ctrl_v(),
        TextInjectionBackend::Wtype => try_wtype_ctrl_v(),
        TextInjectionBackend::RemoteDesktopPortal => Err("portal does not send a key".into()),
        TextInjectionBackend::Enigo => super::clipboard::simulate_enigo_ctrl_v(),
    }
}

#[cfg(target_os = "linux")]
fn try_uinput_ctrl_v() -> Result<(), String> {
    use std::fs::OpenOptions;
    use std::os::fd::AsRawFd;

    let file = OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .map_err(|e| format!("uinput open failed: {e}"))?;

    let fd = file.as_raw_fd();

    const UI_SET_EVBIT: std::ffi::c_ulong = 0x40045564;
    const UI_SET_KEYBIT: std::ffi::c_ulong = 0x40045565;
    const UI_DEV_SETUP: std::ffi::c_ulong = 0x405c5503;
    const UI_DEV_CREATE: std::ffi::c_ulong = 0x5501;
    const UI_DEV_DESTROY: std::ffi::c_ulong = 0x5502;

    const EV_SYN: u16 = 0x00;
    const SYN_REPORT: u16 = 0x00;
    const EV_KEY: u16 = 0x01;
    const KEY_LEFTCTRL: u16 = 29;
    const KEY_V: u16 = 47;
    const BUS_USB: u16 = 0x03;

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

    #[repr(C)]
    struct Timeval {
        tv_sec: i64,
        tv_usec: i64,
    }

    #[repr(C)]
    struct InputEvent {
        time: Timeval,
        type_: u16,
        code: u16,
        value: i32,
    }

    extern "C" {
        fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
        fn write(fd: std::ffi::c_int, buf: *const std::ffi::c_void, count: usize) -> isize;
    }

    unsafe {
        if ioctl(fd, UI_SET_EVBIT, EV_KEY as std::ffi::c_int) < 0 {
            return Err("ioctl UI_SET_EVBIT EV_KEY failed".into());
        }
        if ioctl(fd, UI_SET_EVBIT, EV_SYN as std::ffi::c_int) < 0 {
            return Err("ioctl UI_SET_EVBIT EV_SYN failed".into());
        }
        if ioctl(fd, UI_SET_KEYBIT, KEY_LEFTCTRL as std::ffi::c_int) < 0 {
            return Err("ioctl UI_SET_KEYBIT KEY_LEFTCTRL failed".into());
        }
        if ioctl(fd, UI_SET_KEYBIT, KEY_V as std::ffi::c_int) < 0 {
            return Err("ioctl UI_SET_KEYBIT KEY_V failed".into());
        }

        let mut usetup: UinputSetup = std::mem::zeroed();
        usetup.id.bustype = BUS_USB;
        usetup.id.vendor = 0x1234;
        usetup.id.product = 0x5678;
        let dev_name = b"Taurscribe Virtual Keyboard\0";
        for (i, &b) in dev_name.iter().enumerate() {
            if i < 80 {
                usetup.name[i] = b as std::ffi::c_char;
            }
        }

        if ioctl(fd, UI_DEV_SETUP, &usetup) < 0 {
            #[repr(C)]
            struct UinputUserDev {
                name: [std::ffi::c_char; 80],
                id: InputId,
                ff_effects_max: u32,
                effects_max: [i32; 64],
            }
            let mut udev: UinputUserDev = std::mem::zeroed();
            udev.id = usetup.id;
            for (i, &b) in dev_name.iter().enumerate() {
                if i < 80 {
                    udev.name[i] = b as std::ffi::c_char;
                }
            }
            let ptr = &udev as *const _ as *const std::ffi::c_void;
            let sz = std::mem::size_of::<UinputUserDev>();
            if write(fd, ptr, sz) <= 0 {
                return Err("uinput write user_dev failed".into());
            }
        }

        if ioctl(fd, UI_DEV_CREATE) < 0 {
            return Err("ioctl UI_DEV_CREATE failed".into());
        }

        let emit = |type_: u16, code: u16, value: i32| -> Result<(), String> {
            let mut ev: InputEvent = std::mem::zeroed();
            ev.type_ = type_;
            ev.code = code;
            ev.value = value;
            let ptr = &ev as *const _ as *const std::ffi::c_void;
            let sz = std::mem::size_of::<InputEvent>();
            let written = write(fd, ptr, sz);
            if written != sz as isize {
                return Err("uinput write event failed".into());
            }
            Ok(())
        };

        std::thread::sleep(std::time::Duration::from_millis(50));

        emit(EV_KEY, KEY_LEFTCTRL, 1)?;
        emit(EV_SYN, SYN_REPORT, 0)?;
        std::thread::sleep(std::time::Duration::from_millis(20));

        emit(EV_KEY, KEY_V, 1)?;
        emit(EV_SYN, SYN_REPORT, 0)?;
        std::thread::sleep(std::time::Duration::from_millis(20));

        emit(EV_KEY, KEY_V, 0)?;
        emit(EV_SYN, SYN_REPORT, 0)?;
        std::thread::sleep(std::time::Duration::from_millis(20));

        emit(EV_KEY, KEY_LEFTCTRL, 0)?;
        emit(EV_SYN, SYN_REPORT, 0)?;

        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = ioctl(fd, UI_DEV_DESTROY);
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn try_ydotool_ctrl_v() -> Result<(), String> {
    run_key_helper("ydotool", &["key", "29:1", "47:1", "47:0", "29:0"], KEY_HELPER_TIMEOUT)
}

#[cfg(target_os = "linux")]
fn try_wtype_ctrl_v() -> Result<(), String> {
    run_key_helper("wtype", &["-M", "ctrl", "-k", "v", "-m", "ctrl"], KEY_HELPER_TIMEOUT)
}

/// A key press takes milliseconds; a helper still running after this is hung.
#[cfg(target_os = "linux")]
const KEY_HELPER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Runs a key helper, killing it if it doesn't exit within `timeout`.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn run_key_helper(program: &str, args: &[&str], timeout: std::time::Duration) -> Result<(), String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .spawn()
        .map_err(|e| format!("{program} spawn error: {e}"))?;
    let began = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("{program} wait error: {e}"))? {
            break status;
        }
        if began.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} timed out after {} ms", timeout.as_millis()));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with code: {:?}", status.code()))
    }
}

#[cfg(all(test, unix))]
mod key_helper_tests {
    use super::run_key_helper;
    use std::time::{Duration, Instant};

    #[test]
    fn a_hung_key_helper_is_killed_at_the_timeout() {
        let began = Instant::now();
        let error = run_key_helper("sleep", &["30"], Duration::from_millis(200)).unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_key_helper_exit_status_is_reported() {
        assert!(run_key_helper("true", &[], Duration::from_secs(5)).is_ok());
        let error = run_key_helper("false", &[], Duration::from_secs(5)).unwrap_err();
        assert!(error.contains("exited with code"), "{error}");
    }
}

#[cfg(test)]
mod backend_selection_tests {
    use super::{select_text_injection_backend, TIERS};
    use super::super::TextInjectionBackend;

    #[test]
    fn wayland_tiers_are_uinput_ydotool_wtype_then_the_portal_and_x11_is_enigo() {
        assert_eq!(
            TIERS.iter().map(|tier| (tier.backend, tier.sends_key)).collect::<Vec<_>>(),
            vec![
                (TextInjectionBackend::UInput, true),
                (TextInjectionBackend::Ydotool, true),
                (TextInjectionBackend::Wtype, true),
                (TextInjectionBackend::RemoteDesktopPortal, false),
                (TextInjectionBackend::Enigo, true),
            ]
        );
        let paste: Vec<_> = TIERS.iter().filter(|tier| tier.sends_key).map(|tier| tier.backend).collect();
        assert_eq!(
            paste,
            vec![
                TextInjectionBackend::UInput,
                TextInjectionBackend::Ydotool,
                TextInjectionBackend::Wtype,
                TextInjectionBackend::Enigo,
            ]
        );
        assert!(TIERS.iter().any(|tier| tier.backend == TextInjectionBackend::RemoteDesktopPortal && !tier.sends_key));
        for (uinput, ydotool, wtype, portal) in [
            (true, true, true, true),
            (false, true, true, true),
            (false, false, true, true),
            (false, false, false, true),
            (false, false, false, false),
        ] {
            let chosen = select_text_injection_backend(Some("wayland"), uinput, ydotool, wtype, portal);
            let expected = TIERS.iter().find(|tier| {
                tier.backend != TextInjectionBackend::Enigo
                    && match tier.backend {
                        TextInjectionBackend::UInput => uinput,
                        TextInjectionBackend::Ydotool => ydotool,
                        TextInjectionBackend::Wtype => wtype,
                        TextInjectionBackend::RemoteDesktopPortal => portal,
                        TextInjectionBackend::Enigo => false,
                    }
            });
            assert_eq!(chosen.ok(), expected.map(|tier| tier.backend));
        }
        assert_eq!(
            select_text_injection_backend(Some("x11"), true, true, true, true),
            Ok(TextInjectionBackend::Enigo)
        );
        assert_eq!(
            select_text_injection_backend(None, true, true, true, true),
            Ok(TextInjectionBackend::Enigo)
        );
    }
}
