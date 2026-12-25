//! Which microphones are Bluetooth (macOS).
//!
//! Opening a Bluetooth headset's microphone switches it into call mode: about
//! a second passes before any audio arrives, and its playback drops to call
//! quality while the mic is open. So when nobody picked a microphone and the
//! system default is Bluetooth, a dictation uses the built-in one instead.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    BuiltIn,
    Bluetooth,
    /// Software: a loopback, a remote desktop, an aggregate of other devices.
    Virtual,
    /// An iPhone near the Mac.
    Phone,
    Other,
}

/// A microphone the system lists: its name (as cpal reports it) and how it connects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mic {
    pub(crate) name: String,
    pub(crate) transport: Transport,
}

/// The built-in microphone to use in place of a Bluetooth default, if any.
pub(crate) fn instead_of_bluetooth(default: Option<&Mic>, mics: &[Mic]) -> Option<String> {
    if default?.transport != Transport::Bluetooth {
        return None;
    }
    mics.iter()
        .find(|mic| mic.transport == Transport::BuiltIn)
        .map(|mic| mic.name.clone())
}

/// On macOS: the built-in microphone's name when the default input is a
/// Bluetooth device and the Mac has a built-in microphone. Elsewhere, None.
pub(crate) fn built_in_instead_of_bluetooth() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let (default, mics) = mac::list();
        instead_of_bluetooth(default.as_ref(), &mics)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// Every microphone the system lists. Elsewhere than macOS only the name says
/// how one connects; Linux lists the same hardware many times over, so none.
pub(crate) fn microphones() -> Vec<Mic> {
    #[cfg(target_os = "macos")]
    {
        mac::list().1
    }
    #[cfg(target_os = "windows")]
    {
        use cpal::traits::{DeviceTrait, HostTrait};
        let Ok(devices) = cpal::default_host().input_devices() else {
            return Vec::new();
        };
        devices
            .filter_map(|device| device.name().ok())
            .map(|name| Mic {
                transport: transport_by_name(&name),
                name,
            })
            .collect()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    Vec::new()
}

/// Windows names a Bluetooth headset's microphone "Headset (…)", usually with
/// "Hands-Free" in it.
#[cfg(any(target_os = "windows", test))]
fn transport_by_name(name: &str) -> Transport {
    let lower = name.to_lowercase();
    if lower.starts_with("headset (") || lower.contains("hands-free") || lower.contains("bluetooth") {
        Transport::Bluetooth
    } else {
        Transport::Other
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{Mic, Transport};
    use core_foundation::base::TCFType;
    use core_foundation::string::{CFString, CFStringRef};
    use std::ffi::c_void;

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyDataSize(
            id: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
        ) -> i32;
        fn AudioObjectGetPropertyData(
            id: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
    }

    const fn code(tag: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*tag)
    }
    const SYSTEM_OBJECT: u32 = 1;
    const GLOBAL: u32 = code(b"glob");
    const INPUT: u32 = code(b"inpt");
    const MAIN: u32 = 0;
    const DEVICES: u32 = code(b"dev#");
    const DEFAULT_INPUT: u32 = code(b"dIn ");
    const NAME: u32 = code(b"lnam");
    const TRANSPORT: u32 = code(b"tran");
    const STREAMS: u32 = code(b"stm#");
    const BUILT_IN: u32 = code(b"bltn");
    const BLUETOOTH: u32 = code(b"blue");
    const BLUETOOTH_LE: u32 = code(b"blea");
    const VIRTUAL: u32 = code(b"virt");
    const AGGREGATE: u32 = code(b"grup");
    const PHONE_WIRED: u32 = code(b"ccwd");
    const PHONE_WIRELESS: u32 = code(b"ccwl");

    fn address(selector: u32, scope: u32) -> Address {
        Address {
            selector,
            scope,
            element: MAIN,
        }
    }

    fn size(id: u32, selector: u32, scope: u32) -> Option<u32> {
        let mut size = 0u32;
        let status =
            unsafe { AudioObjectGetPropertyDataSize(id, &address(selector, scope), 0, std::ptr::null(), &mut size) };
        (status == 0).then_some(size)
    }

    fn u32_property(id: u32, selector: u32) -> Option<u32> {
        let mut value = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                id,
                &address(selector, GLOBAL),
                0,
                std::ptr::null(),
                &mut size,
                (&mut value as *mut u32).cast(),
            )
        };
        (status == 0).then_some(value)
    }

    fn name(id: u32) -> Option<String> {
        let mut value: CFStringRef = std::ptr::null();
        let mut size = std::mem::size_of::<CFStringRef>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                id,
                &address(NAME, GLOBAL),
                0,
                std::ptr::null(),
                &mut size,
                (&mut value as *mut CFStringRef).cast(),
            )
        };
        if status != 0 || value.is_null() {
            return None;
        }
        // The property hands over a retained string.
        Some(unsafe { CFString::wrap_under_create_rule(value) }.to_string())
    }

    fn mic(id: u32) -> Option<Mic> {
        let transport = match u32_property(id, TRANSPORT)? {
            BUILT_IN => Transport::BuiltIn,
            BLUETOOTH | BLUETOOTH_LE => Transport::Bluetooth,
            VIRTUAL | AGGREGATE => Transport::Virtual,
            PHONE_WIRED | PHONE_WIRELESS => Transport::Phone,
            _ => Transport::Other,
        };
        Some(Mic {
            name: name(id)?,
            transport,
        })
    }

    /// The default input and every device that has input streams.
    pub(super) fn list() -> (Option<Mic>, Vec<Mic>) {
        let default = u32_property(SYSTEM_OBJECT, DEFAULT_INPUT)
            .filter(|&id| id != 0)
            .and_then(mic);
        let Some(bytes) = size(SYSTEM_OBJECT, DEVICES, GLOBAL) else {
            return (default, Vec::new());
        };
        let mut ids = vec![0u32; bytes as usize / std::mem::size_of::<u32>()];
        let mut size = bytes;
        let status = unsafe {
            AudioObjectGetPropertyData(
                SYSTEM_OBJECT,
                &address(DEVICES, GLOBAL),
                0,
                std::ptr::null(),
                &mut size,
                ids.as_mut_ptr().cast(),
            )
        };
        if status != 0 {
            return (default, Vec::new());
        }
        ids.truncate(size as usize / std::mem::size_of::<u32>());
        let mics = ids
            .into_iter()
            .filter(|&id| self::size(id, STREAMS, INPUT).is_some_and(|n| n > 0))
            .filter_map(mic)
            .collect();
        (default, mics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(name: &str, transport: Transport) -> Mic {
        Mic {
            name: name.into(),
            transport,
        }
    }

    #[test]
    fn a_bluetooth_default_gives_way_to_the_built_in_mic() {
        let airpods = mic("AirPods Pro", Transport::Bluetooth);
        let mics = [airpods.clone(), mic("MacBook Air Microphone", Transport::BuiltIn)];
        assert_eq!(
            instead_of_bluetooth(Some(&airpods), &mics).as_deref(),
            Some("MacBook Air Microphone")
        );
    }

    #[test]
    fn windows_bluetooth_headsets_are_known_by_name() {
        assert_eq!(transport_by_name("Headset (AirPods Pro)"), Transport::Bluetooth);
        assert_eq!(
            transport_by_name("Headset Microphone (WH-1000XM4 Hands-Free AG Audio)"),
            Transport::Bluetooth
        );
        assert_eq!(
            transport_by_name("Microphone Array (Realtek(R) Audio)"),
            Transport::Other
        );
    }

    #[test]
    fn a_wired_or_built_in_default_is_kept() {
        let usb = mic("Blue Yeti", Transport::Other);
        let mics = [usb.clone(), mic("MacBook Air Microphone", Transport::BuiltIn)];
        assert_eq!(instead_of_bluetooth(Some(&usb), &mics), None);
        assert_eq!(instead_of_bluetooth(None, &mics), None);
    }

    #[test]
    fn a_mac_without_a_built_in_mic_keeps_the_bluetooth_one() {
        let airpods = mic("AirPods Pro", Transport::Bluetooth);
        assert_eq!(
            instead_of_bluetooth(Some(&airpods), std::slice::from_ref(&airpods)),
            None
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod hardware_tests {
    /// Run by hand: `cargo test --lib mic_transport -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn lists_this_macs_microphones() {
        let (default, mics) = super::mac::list();
        println!("default: {default:?}\nmics: {mics:?}");
        assert!(!mics.is_empty());
    }
}
