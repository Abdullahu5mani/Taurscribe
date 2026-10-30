// Shared by several test binaries; each uses only some of these helpers.
#![allow(dead_code)]
//! Keep Foundation's main-bundle resource cache out of native memory measurements.
//!
//! Metal initializes NSBundle even for CPU inference. From Cargo's loose test
//! executable, CFBundle can index the entire build tree and retain its directory
//! entries. A minimal app bundle bounds that scan like the shipped application.

use std::{env, fs, path::PathBuf, process::Command};

struct TestBundle(PathBuf);

impl Drop for TestBundle {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Re-run the test executable inside a disposable bundle, preserving Cargo's
/// library paths, arguments and working directory. Returns true in the parent.
pub fn run_in_app_bundle() -> bool {
    run_in_app_bundle_for(None)
}

pub fn run_in_app_bundle_for(test: Option<&str>) -> bool {
    let executable = env::current_exe().expect("resolve memory test executable");
    if executable.parent().is_some_and(|path| path.ends_with("Contents/MacOS")) {
        return false;
    }

    let root = env::temp_dir().join(format!(
        "taurscribe-memory-{}-{:032x}",
        std::process::id(),
        rand::random::<u128>()
    ));
    fs::create_dir(&root).expect("create memory test directory");
    let bundle = TestBundle(root);
    let contents = bundle.0.join("MemoryTest.app/Contents");
    fs::create_dir_all(contents.join("MacOS")).expect("create test bundle executable directory");
    fs::create_dir(contents.join("Resources")).expect("create test bundle resource directory");
    fs::write(
        contents.join("Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>memory-test</string>
<key>CFBundleIdentifier</key><string>com.taurscribe.memory-test</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#,
    )
    .expect("write memory test bundle metadata");
    let bundled_executable = contents.join("MacOS/memory-test");
    fs::copy(&executable, &bundled_executable).expect("copy executable into memory test bundle");
    eprintln!("[memory-test] running in {}", contents.display());
    let mut command = Command::new(bundled_executable);
    if let Some(test) = test {
        // Running the entire suite here duplicates other tests in each child
        // and contaminates per-process memory measurements with parallel models.
        command.args([test, "--exact", "--ignored", "--nocapture", "--test-threads=1"]);
    } else {
        command.args(env::args_os().skip(1));
    }
    let status = command
        .status()
        .expect("run bundled memory test with Cargo's library paths");
    assert!(status.success(), "bundled memory regression test failed: {status}");
    true
}
