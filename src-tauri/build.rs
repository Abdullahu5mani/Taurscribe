fn main() {
    tauri_build::build();

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_os == "macos" {
        // MLX 0.32 (mlx-rs) requires macOS 14+; this also covers ONNX Runtime
        // (13.4+) and whisper.cpp's C++17 std::filesystem (10.15+).
        println!("cargo:rustc-env=MACOSX_DEPLOYMENT_TARGET=14.0");
        std::env::set_var("MACOSX_DEPLOYMENT_TARGET", "14.0");
        std::env::set_var("CMAKE_OSX_DEPLOYMENT_TARGET", "14.0");

        // Link AVFoundation so the ObjC runtime can resolve AVCaptureDevice
        // (used by check_microphone_permission to query mic authorization status).
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        cc::Build::new()
            .file("native/microphone_permission.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("taurscribe_microphone_permission");
        println!("cargo:rerun-if-changed=native/microphone_permission.m");
    }

    if target_os == "windows" && target_arch == "aarch64" {
        // whisper.cpp requires Clang for ARM64 on Windows (MSVC not supported)
        println!("cargo:warning=Building for Windows ARM64 - Clang/LLVM required");
        std::env::set_var("CC", "clang-cl");
        std::env::set_var("CXX", "clang-cl");
        std::env::set_var("CMAKE_GENERATOR_TOOLSET", "ClangCL");
    }

    // CUDA is linked only in the NVIDIA flavor and Vulkan only in the Vulkan one.
    let gpu_nvidia = std::env::var_os("CARGO_FEATURE_GPU_NVIDIA").is_some();
    let gpu_vulkan = std::env::var_os("CARGO_FEATURE_GPU_VULKAN").is_some();
    if target_os == "windows" && gpu_nvidia {
        let mut found = false;

        if let Ok(cuda_path) = std::env::var("CUDA_PATH") {
            let cuda_path = std::path::PathBuf::from(cuda_path);
            let lib_path = cuda_path.join("lib").join("x64");

            if lib_path.exists() {
                println!("cargo:rustc-link-search=native={}", lib_path.display());
                println!("cargo:info=Found CUDA lib path via CUDA_PATH: {}", lib_path.display());
                found = true;
            }
        }

        if !found {
            let fallback_path =
                std::path::PathBuf::from(r"C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA\v12.9\lib\x64");
            if fallback_path.exists() {
                println!("cargo:rustc-link-search=native={}", fallback_path.display());
                println!(
                    "cargo:info=Found CUDA lib path via Fallback: {}",
                    fallback_path.display()
                );
                found = true;
            }
        }

        if !found {
            println!("cargo:warning=Could not find CUDA libraries in CUDA_PATH or standard locations.");
            println!("cargo:warning=GPU builds will fail with LNK1181 if the linker cannot find cublas.lib");
        }
    }

    // The oldest NVIDIA generation with code in this build (speech/gpu.rs hides
    // older cards from CUDA, where they would crash the app).
    println!("cargo:rerun-if-env-changed=CMAKE_CUDA_ARCHITECTURES");
    if gpu_nvidia {
        let architectures = std::env::var("CMAKE_CUDA_ARCHITECTURES").unwrap_or_default();
        let oldest = architectures
            .split([';', ','])
            .filter_map(|a| a.trim().split('-').next()?.parse::<u32>().ok())
            .min();
        if let Some(oldest) = oldest {
            println!("cargo:rustc-env=TAURSCRIBE_CUDA_FLOOR={oldest}");
        }
    }

    // The CUDA ggml linked into whisper.cpp and transcribe.cpp imports nvcuda.dll,
    // which only the NVIDIA driver installs. Delay-load it so the app starts on a
    // PC without the driver; with no CUDA device ggml never calls into it.
    if target_os == "windows" && gpu_nvidia {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:nvcuda.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }

    // The same for Vulkan on a PC with no graphics driver
    // (`gpu::skip_missing_vulkan` keeps ggml from calling it there).
    if target_os == "windows" && target_arch == "x86_64" && gpu_vulkan {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:vulkan-1.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }

    // transcribe.cpp's Vulkan backend links vulkan-1.lib (Windows x64 build),
    // which only the Vulkan SDK provides.
    println!("cargo:rerun-if-env-changed=VULKAN_SDK");
    if target_os == "windows" && target_arch == "x86_64" && gpu_vulkan {
        match std::env::var("VULKAN_SDK") {
            Ok(sdk) if std::path::Path::new(&sdk).join("Lib").exists() => {
                println!("cargo:rustc-link-search=native={}", std::path::Path::new(&sdk).join("Lib").display());
            }
            _ => println!(
                "cargo:warning=VULKAN_SDK not set: linking will fail with LNK1181 on vulkan-1.lib (install the Vulkan SDK)"
            ),
        }
    }

    // Include lib64/stubs so linking libcuda.so works on headless Linux builds without an NVIDIA driver.
    if target_os == "linux" && target_arch == "x86_64" {
        let mut candidates = Vec::new();
        if let Ok(p) = std::env::var("CUDA_PATH") {
            candidates.push(std::path::PathBuf::from(p));
        }
        candidates.push(std::path::PathBuf::from("/usr/local/cuda"));
        candidates.push(std::path::PathBuf::from("/usr/local/cuda-12.6"));
        candidates.push(std::path::PathBuf::from("/usr/local/cuda-12"));
        candidates.push(std::path::PathBuf::from("/opt/cuda"));

        if let Ok(entries) = std::fs::read_dir("/usr/local") {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && p.file_name()
                        .map(|n| n.to_string_lossy().starts_with("cuda"))
                        .unwrap_or(false)
                    && !candidates.contains(&p)
                {
                    candidates.push(p);
                }
            }
        }

        for base in candidates {
            let stubs = base.join("lib64").join("stubs");
            if stubs.join("libcuda.so").exists() || stubs.join("libcuda.so.1").exists() {
                println!("cargo:rustc-link-search=native={}", stubs.display());
            }
            let lib64 = base.join("lib64");
            if lib64.exists() {
                println!("cargo:rustc-link-search=native={}", lib64.display());
                break;
            }
        }
    }
}
