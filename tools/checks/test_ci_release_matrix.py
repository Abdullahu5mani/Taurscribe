#!/usr/bin/env python3
"""
CI/CD Release Matrix & Shared-Library Bundling Contract Tests.

Every assertion binds directly to `.github/workflows/release.yml` or the
platform bundling scripts so matrix, packaging, or artifact drift fails here.

Usage:
  python3 -m unittest tools/checks/test_ci_release_matrix.py -v
"""

import os
import stat
import re
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
RELEASE_YML = REPO_ROOT / ".github" / "workflows" / "release.yml"
BUILD_YML = REPO_ROOT / ".github" / "workflows" / "build.yml"
BUNDLE_MACOS_SCRIPT = REPO_ROOT / "scripts" / "bundle-macos-dylibs.sh"
BUNDLE_LINUX_SCRIPT = REPO_ROOT / "scripts" / "bundle-linux-solibs.sh"


def read_text_required(path: Path) -> str:
    if not path.is_file():
        raise FileNotFoundError(f"Required file not found: {path}")
    return path.read_text(encoding="utf-8")


def parse_matrix_include(raw_yaml: str) -> list[dict[str, str]]:
    """Parse `jobs.build.strategy.matrix.include` entries without PyYAML."""
    include_indent: int | None = None
    entries: list[dict[str, str]] = []
    current: dict[str, str] | None = None

    def parse_kv(text: str) -> tuple[str, str]:
        key, _, val = text.partition(":")
        val = val.strip()
        if len(val) >= 2 and val[0] == val[-1] and val[0] in ("'", '"'):
            val = val[1:-1]
        return key.strip(), val

    for line in raw_yaml.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(line) - len(line.lstrip(" "))

        if include_indent is None:
            if stripped == "include:":
                include_indent = indent
            continue

        if indent <= include_indent:
            break

        if stripped.startswith("- "):
            current = {}
            entries.append(current)
            key, val = parse_kv(stripped[2:])
            current[key] = val
        elif current is not None and ":" in stripped:
            key, val = parse_kv(stripped)
            current[key] = val

    return entries


class TestReleaseWorkflowMatrix(unittest.TestCase):
    """Validates parsed release matrix entries in `.github/workflows/release.yml`."""

    @classmethod
    def setUpClass(cls):
        cls.raw_release = read_text_required(RELEASE_YML)
        cls.matrix = parse_matrix_include(cls.raw_release)

    def test_release_triggers_concurrency_and_fail_fast(self):
        self.assertIn("tags: ['v*']", self.raw_release)
        self.assertIn("group: release-${{ github.ref }}", self.raw_release)
        self.assertIn("cancel-in-progress: true", self.raw_release)
        self.assertIn("fail-fast: false", self.raw_release)

    def test_matrix_entries_have_required_keys_and_unique_identities(self):
        self.assertGreaterEqual(len(self.matrix), 5)
        required_keys = {"platform", "name", "target", "flavor", "features", "os_name", "arch"}
        for entry in self.matrix:
            self.assertTrue(required_keys.issubset(entry.keys()), f"Missing keys in {entry}")

        names = [entry["name"] for entry in self.matrix]
        self.assertEqual(len(names), len(set(names)), "Duplicate matrix job names found")

        target_flavors = [(entry["target"], entry["flavor"]) for entry in self.matrix]
        self.assertEqual(
            len(target_flavors),
            len(set(target_flavors)),
            "Duplicate (target, flavor) entries found",
        )

    def test_matrix_covers_all_three_operating_systems(self):
        os_names = {entry["os_name"] for entry in self.matrix}
        self.assertEqual(os_names, {"macOS", "Windows", "Linux"})

    def test_macos_arm64_and_intel_targets(self):
        macos_entries = {
            entry["target"]: entry
            for entry in self.matrix
            if entry["os_name"] == "macOS"
        }
        self.assertIn("aarch64-apple-darwin", macos_entries)
        self.assertIn("x86_64-apple-darwin", macos_entries)

        self.assertEqual(macos_entries["aarch64-apple-darwin"]["arch"], "ARM64")
        self.assertEqual(macos_entries["x86_64-apple-darwin"]["arch"], "x86_64")

        for target, entry in macos_entries.items():
            self.assertTrue(
                entry["platform"].startswith("macos-"),
                f"Unexpected runner for {target}: {entry['platform']}",
            )
            self.assertEqual(entry["flavor"], "apple")
            self.assertNotIn("gpu-nvidia", entry["features"])

    def test_windows_x64_and_arm64_targets(self):
        win_entries = [entry for entry in self.matrix if entry["os_name"] == "Windows"]
        win_targets = {entry["target"] for entry in win_entries}
        self.assertIn("x86_64-pc-windows-msvc", win_targets)
        self.assertIn("aarch64-pc-windows-msvc", win_targets)
        for entry in win_entries:
            self.assertTrue(
                entry["platform"].startswith("windows-"),
                f"Unexpected runner for {entry['name']}: {entry['platform']}",
            )

    def test_windows_x64_is_one_installer_for_every_pc(self):
        x64 = [entry for entry in self.matrix if entry["target"] == "x86_64-pc-windows-msvc"]
        self.assertEqual(len(x64), 1)
        self.assertEqual(x64[0]["features"], "gpu-vulkan")
        # PCs with one of the earlier separate builds still find their update.
        self.assertIn('UPDATE_KEYS="none -nvidia -vulkan"', self.raw_release)
        # It must work with no graphics driver at all.
        self.assertNotIn("VulkanRT", self.raw_release)
        self.assertNotIn("continue-on-error: ${{ matrix.os_name", self.raw_release)

    def test_linux_is_one_vulkan_build(self):
        linux = [entry for entry in self.matrix if entry["os_name"] == "Linux"]
        self.assertEqual(len(linux), 1)
        self.assertEqual(linux[0]["target"], "x86_64-unknown-linux-gnu")
        self.assertTrue(linux[0]["platform"].startswith("ubuntu-"))
        self.assertEqual(linux[0]["features"], "gpu-vulkan")
        self.assertIn("libvulkan1", self.raw_release)

    def test_no_job_installs_a_vendor_toolkit(self):
        for path in (RELEASE_YML, BUILD_YML):
            text = read_text_required(path)
            for word in ("cuda-toolkit", "CUDA_PATH", "gpu-nvidia", "gpu-amd", "rocm", "matrix.cuda"):
                self.assertNotIn(word, text, f"{word} in {path.name}")

    def test_every_push_builds_what_is_released(self):
        released = {(e["target"], e["features"]) for e in self.matrix if e["flavor"] != "adreno"}
        pushed = {(e["target"], e["features"]) for e in parse_matrix_include(read_text_required(BUILD_YML))}
        self.assertEqual(pushed, released)


class TestReleaseWorkflowSteps(unittest.TestCase):
    """Validates build, bundling, staging, and publish steps in `release.yml`."""

    @classmethod
    def setUpClass(cls):
        cls.raw_release = read_text_required(RELEASE_YML)

    def test_longpaths_configured_before_checkout(self):
        longpaths_pos = self.raw_release.find("core.longpaths")
        checkout_pos = self.raw_release.find("actions/checkout@v4")
        self.assertGreater(longpaths_pos, -1)
        self.assertGreater(checkout_pos, -1)
        self.assertLess(longpaths_pos, checkout_pos, "core.longpaths must be set before checkout")

    def test_pinned_core_actions_and_draft_release(self):
        self.assertIn("actions/checkout@v4", self.raw_release)
        # One fixed Rust everywhere: a new release once broke every build overnight.
        workflows = Path(__file__).resolve().parents[2] / ".github" / "workflows"
        versions = {v for f in workflows.glob("*.yml") for v in re.findall(r"dtolnay/rust-toolchain@(\S+)", f.read_text())}
        self.assertEqual(len(versions), 1, versions)
        self.assertRegex(versions.pop(), r"^\d+\.\d+\.\d+$")
        self.assertIn("targets: ${{ matrix.target }}", self.raw_release)
        self.assertIn("oven-sh/setup-bun@v2", self.raw_release)
        self.assertIn("actions/upload-artifact@v4", self.raw_release)
        self.assertIn("actions/download-artifact@v4", self.raw_release)
        self.assertIn("softprops/action-gh-release@v2", self.raw_release)
        self.assertIn("draft: true", self.raw_release)
        self.assertIn("startsWith(github.ref, 'refs/tags/')", self.raw_release)

    def test_shared_ggml_stack_precedes_cargo_build(self):
        ggml_pos = self.raw_release.find("bun scripts/ggml-stack.ts")
        build_pos = self.raw_release.find("cargo build --release --target ${{ matrix.target }}")
        self.assertGreater(ggml_pos, -1)
        self.assertGreater(build_pos, -1)
        self.assertLess(ggml_pos, build_pos)

    def test_macos_dylib_bundling_and_dmg_staging(self):
        self.assertIn("brew install cmake dylibbundler", self.raw_release)
        self.assertIn("TAURI_BUILD_TARGET=${{ matrix.target }} bun scripts/bundle-macos-dylibs.ts", self.raw_release)
        self.assertIn("release-assets/taurscribe-${TAG}-macos-${ARCH_NAME}.dmg", self.raw_release)
        self.assertIn("release-assets/Taurscribe_x64.dmg", self.raw_release)
        self.assertIn("release-assets/Taurscribe_aarch64.dmg", self.raw_release)

    def test_windows_build_and_artifact_verification(self):
        self.assertIn(
            "bun scripts/build-windows.ts --target ${{ matrix.target }} --bundles nsis",
            self.raw_release,
        )
        self.assertIn("./scripts/verify-windows-artifacts.ps1", self.raw_release)
        self.assertIn('SETUP="taurscribe-${TAG}-windows-${ARCH}${SUFFIX}-setup.exe"', self.raw_release)
        self.assertIn('cp "$f" "release-assets/$SETUP"', self.raw_release)
        self.assertIn("release-assets/taurscribe-${TAG}-windows-${ARCH}${SUFFIX}-portable.zip", self.raw_release)

    def test_linux_linker_flags_and_deb_packaging(self):
        self.assertIn("-Wl,--allow-multiple-definition", self.raw_release)
        self.assertIn("scripts/bundle-linux-solibs.sh", self.raw_release)
        self.assertIn("bun run tauri build --target ${{ matrix.target }} --bundles deb", self.raw_release)
        self.assertIn("release-assets/taurscribe-${TAG}-linux-amd64${SUFFIX}.deb", self.raw_release)

    def test_release_assets_upload_and_publish_globs(self):
        self.assertIn("path: release-assets/*", self.raw_release)
        self.assertIn("files: all-assets/*", self.raw_release)


class TestMacosBundleScript(unittest.TestCase):
    """Validates `scripts/bundle-macos-dylibs.sh` contracts."""

    @classmethod
    def setUpClass(cls):
        cls.content = read_text_required(BUNDLE_MACOS_SCRIPT)

    def test_script_is_executable(self):
        st = os.stat(BUNDLE_MACOS_SCRIPT)
        self.assertTrue(bool(st.st_mode & stat.S_IXUSR), "bundle-macos-dylibs.sh is not executable")

    def test_non_darwin_safe_exit(self):
        self.assertIn('if [ "$(uname)" != "Darwin" ]; then', self.content)
        self.assertIn("exit 0", self.content)

    def test_target_triple_and_binary_resolution(self):
        self.assertIn("TAURI_BUILD_TARGET", self.content)
        self.assertIn("TARGET_TRIPLE", self.content)
        self.assertIn("${CARGO_TARGET_DIR:-", self.content)
        self.assertIn("BINARY_CROSS", self.content)
        self.assertIn("BINARY_HOST", self.content)
        self.assertIn("Binary not found at", self.content)

    def test_dylibbundler_requirement_and_flags(self):
        self.assertIn("dylibbundler not found", self.content)
        self.assertIn("brew install dylibbundler", self.content)
        self.assertIn("dylibbundler", self.content)
        for flag in ("-b", "-x", "-d", "-p"):
            self.assertIn(flag, self.content)
        self.assertIn("macos-dylibs", self.content)
        self.assertIn("@executable_path/../Frameworks", self.content)

    def test_quotes_key_path_variables(self):
        self.assertIn('"$TARGET_DIR"', self.content)
        self.assertIn('"$PROJECT_ROOT/src-tauri"', self.content)
        self.assertIn('"$BINARY"', self.content)

    def test_selects_newest_llama_build_and_checks_otool_deps(self):
        self.assertIn("ls -dt", self.content)
        self.assertIn("llama-cpp-sys-2-", self.content)
        self.assertIn('otool -L "$BINARY"', self.content)


class TestLinuxBundleScript(unittest.TestCase):
    """Validates `scripts/bundle-linux-solibs.sh` contracts."""

    @classmethod
    def setUpClass(cls):
        cls.content = read_text_required(BUNDLE_LINUX_SCRIPT)

    def test_script_is_executable(self):
        st = os.stat(BUNDLE_LINUX_SCRIPT)
        self.assertTrue(bool(st.st_mode & stat.S_IXUSR), "bundle-linux-solibs.sh is not executable")

    def test_non_linux_safe_exit(self):
        self.assertIn('if [ "$(uname -s)" != "Linux" ]; then', self.content)
        self.assertIn("exit 0", self.content)

    def test_patchelf_requirement_and_rpath_rewrite(self):
        self.assertIn("patchelf not found", self.content)
        self.assertIn("sudo apt install patchelf", self.content)
        self.assertIn("patchelf --set-rpath", self.content)

    def test_missing_binary_skips_gracefully(self):
        self.assertIn("Binary not found at", self.content)
        self.assertIn("skipping", self.content)

    def test_selects_newest_llama_build_matching_needed_sonames(self):
        self.assertIn('patchelf --print-needed "$BINARY"', self.content)
        self.assertIn("libllama.so*", self.content)
        self.assertIn("sort -t $'\\t' -k1,1nr", self.content)


if __name__ == "__main__":
    unittest.main(verbosity=2)
