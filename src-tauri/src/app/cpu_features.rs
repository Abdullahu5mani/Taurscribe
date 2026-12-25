//! CPU feature detection for runtime SIMD dispatch.
//!
//! Provides runtime detection for x86/x86_64 vector extensions (AVX2, FMA,
//! AVX-512F, AVX-512VNNI, AVX-VNNI) used by quantized neural network inference kernels
//! (ONNX Runtime MLAS, whisper.cpp, llama.cpp).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SimdCapabilities {
    pub has_avx2: bool,
    pub has_fma: bool,
    pub has_avx512f: bool,
    pub has_avx512vnni: bool,
    pub has_avxvnni: bool,
}

impl SimdCapabilities {
    /// Detect SIMD capabilities of the running CPU at runtime.
    pub fn detect() -> Self {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            Self {
                has_avx2: is_x86_feature_detected!("avx2"),
                has_fma: is_x86_feature_detected!("fma"),
                has_avx512f: is_x86_feature_detected!("avx512f"),
                has_avx512vnni: is_x86_feature_detected!("avx512vnni"),
                has_avxvnni: is_x86_feature_detected!("avxvnni"),
            }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            // Non-x86 architectures (e.g. ARM64) do not have x86 SIMD extensions.
            Self {
                has_avx2: false,
                has_fma: false,
                has_avx512f: false,
                has_avx512vnni: false,
                has_avxvnni: false,
            }
        }
    }

    /// Returns true if hardware-accelerated INT8 vector dot-products are supported
    /// (either via 256-bit AVX-VNNI on Intel Alder/Raptor Lake or 512-bit AVX-512 VNNI on Xeon / Zen 4/5).
    pub fn has_int8_hardware_acceleration(&self) -> bool {
        self.has_avxvnni || self.has_avx512vnni
    }

    /// Returns true if any 512-bit AVX-512 vector extension is supported.
    pub fn has_any_avx512(&self) -> bool {
        self.has_avx512f || self.has_avx512vnni
    }

    /// Returns a human-readable list of detected SIMD instruction sets.
    pub fn summary(&self) -> String {
        let mut features = Vec::new();
        if self.has_avx2 {
            features.push("AVX2");
        }
        if self.has_fma {
            features.push("FMA");
        }
        if self.has_avx512f {
            features.push("AVX-512F");
        }
        if self.has_avx512vnni {
            features.push("AVX-512VNNI");
        }
        if self.has_avxvnni {
            features.push("AVX-VNNI");
        }
        if features.is_empty() {
            "None / Non-x86 (Baseline)".to_string()
        } else {
            features.join(", ")
        }
    }
}

/// What the release builds are compiled for (ggml's portable x86-64 baseline).
/// Without these the app dies with an illegal instruction before any window opens.
#[cfg(target_arch = "x86_64")]
fn required_features() -> [(&'static str, bool); 4] {
    [
        ("AVX2", is_x86_feature_detected!("avx2")),
        ("FMA", is_x86_feature_detected!("fma")),
        ("F16C", is_x86_feature_detected!("f16c")),
        ("BMI2", is_x86_feature_detected!("bmi2")),
    ]
}

/// What to tell someone whose processor lacks something the app needs.
#[cfg(any(target_arch = "x86_64", test))]
fn too_old_message(required: &[(&str, bool)]) -> Option<String> {
    let missing: Vec<&str> = required.iter().filter(|f| !f.1).map(|f| f.0).collect();
    (!missing.is_empty()).then(|| {
        format!(
            "This computer's processor is too old to run Taurscribe.\n\n\
             Taurscribe needs a processor with AVX2. Most Intel Core processors made since 2013 \
             and AMD processors made since 2015 have it.\n\n\
             Missing on this computer: {}.",
            missing.join(", ")
        )
    })
}

/// Only opening the app gets a pop-up. Commands and worker processes print instead.
#[cfg(any(all(windows, target_arch = "x86_64"), test))]
fn opens_the_app(first_arg: Option<&str>) -> bool {
    first_arg.is_none_or(|a| a.starts_with('-') && !a.starts_with("--_"))
}

/// Explains and ends the process if this processor can't run the app.
/// Uses nothing that is compiled for the newer processors.
#[cfg(target_arch = "x86_64")]
pub extern "C" fn stop_if_too_old() {
    let Some(message) = too_old_message(&required_features()) else {
        return;
    };
    eprintln!("{message}");
    #[cfg(windows)]
    unsafe {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_SETFOREGROUND};
        if opens_the_app(std::env::args().nth(1).as_deref()) {
            MessageBoxW(
                None,
                &HSTRING::from(message),
                w!("Taurscribe"),
                MB_ICONERROR | MB_SETFOREGROUND,
            );
        }
        // Not process::exit: this can run before the C runtime has finished starting.
        let _ = windows::Win32::System::Threading::TerminateProcess(
            windows::Win32::System::Threading::GetCurrentProcess(),
            1,
        );
    }
    std::process::exit(1);
}

/// Logs the detected SIMD capabilities at startup.
pub fn log_simd_capabilities() {
    let caps = SimdCapabilities::detect();
    log::info!(
        "[CPU] SIMD Feature Detection: {} (INT8 Acceleration: {})",
        caps.summary(),
        if caps.has_int8_hardware_acceleration() {
            "Hardware VPDPBUSD Active"
        } else {
            "Emulated / Baseline"
        }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_processor_gets_a_message_naming_what_is_missing() {
        let old = too_old_message(&[("AVX2", false), ("FMA", false), ("BMI2", true)]).unwrap();
        assert!(old.contains("too old"));
        assert!(old.ends_with("Missing on this computer: AVX2, FMA."));
        assert_eq!(too_old_message(&[("AVX2", true), ("FMA", true)]), None);
    }

    #[test]
    fn only_opening_the_app_shows_a_popup() {
        assert!(opens_the_app(None));
        assert!(opens_the_app(Some("--autostart")));
        assert!(!opens_the_app(Some("--_diarization-worker")));
        assert!(!opens_the_app(Some("mcp")));
    }

    #[test]
    fn test_simd_detection_does_not_panic() {
        let caps = SimdCapabilities::detect();
        let _ = caps.summary();
        let _ = caps.has_int8_hardware_acceleration();
        let _ = caps.has_any_avx512();
    }

    #[test]
    fn test_int8_acceleration_logic() {
        let none = SimdCapabilities::default();
        assert!(!none.has_int8_hardware_acceleration());

        let avx_vnni = SimdCapabilities {
            has_avxvnni: true,
            ..Default::default()
        };
        assert!(avx_vnni.has_int8_hardware_acceleration());

        let avx512_vnni = SimdCapabilities {
            has_avx512vnni: true,
            ..Default::default()
        };
        assert!(avx512_vnni.has_int8_hardware_acceleration());
    }

    #[test]
    fn test_any_avx512_logic() {
        let none = SimdCapabilities::default();
        assert!(!none.has_any_avx512());

        let avx512f = SimdCapabilities {
            has_avx512f: true,
            ..Default::default()
        };
        assert!(avx512f.has_any_avx512());

        let avx512vnni = SimdCapabilities {
            has_avx512vnni: true,
            ..Default::default()
        };
        assert!(avx512vnni.has_any_avx512());
    }

    #[test]
    fn test_simd_summary_formatting() {
        let caps = SimdCapabilities {
            has_avx2: true,
            has_fma: true,
            has_avx512f: false,
            has_avx512vnni: false,
            has_avxvnni: true,
        };
        assert_eq!(caps.summary(), "AVX2, FMA, AVX-VNNI");
        assert!(caps.has_int8_hardware_acceleration());
        assert!(!caps.has_any_avx512());
    }
}
