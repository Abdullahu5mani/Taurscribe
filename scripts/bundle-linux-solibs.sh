#!/usr/bin/env bash
# =============================================================================
# Linux shared library bundling for Taurscribe distribution
# =============================================================================
#
# WHY THIS SCRIPT EXISTS:
# llama-cpp-2 uses dynamic-link, producing libllama.so / libggml*.so files.
# ort with download-binaries produces libonnxruntime.so.
# Tauri does not auto-bundle these; without them, users get:
#   error while loading shared libraries: libllama.so: cannot open shared object file
#
# HOW IT WORKS:
# 1. Locate .so files built by Cargo (llama-cpp-sys-2 and ort-sys build outputs)
# 2. Copy them to src-tauri/linux-libs/
# 3. patchelf rewrites the binary's RPATH so it finds the libs at the installed path:
#      $ORIGIN/../share/taurscribe   →  /usr/share/taurscribe/ (.deb / .rpm)
#      $ORIGIN/../share/taurscribe   →  AppDir/usr/share/taurscribe/ (AppImage)
# 4. tauri.linux.conf.json lists linux-libs/* as resources; Tauri copies them
#    into usr/share/taurscribe/ when creating the package
#
# REQUIREMENTS:
#   patchelf — sudo apt install patchelf  OR  sudo dnf install patchelf
#
set -e

# Only run on Linux
if [ "$(uname -s)" != "Linux" ]; then
  exit 0
fi

# ---- Dependency check -------------------------------------------------------
if ! command -v patchelf &>/dev/null; then
  echo "bundle-linux-solibs: ERROR - patchelf not found."
  echo "Install with: sudo apt install patchelf   OR   sudo dnf install patchelf"
  exit 1
fi

# ---- Path setup -------------------------------------------------------------
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC_TAURI="$PROJECT_ROOT/src-tauri"
TARGET_DIR="${CARGO_TARGET_DIR:-$SRC_TAURI/target}"
TARGET_TRIPLE="${TAURI_BUILD_TARGET:-}"

if [ -z "$TARGET_TRIPLE" ]; then
  TARGET_TRIPLE=$(rustc -vV 2>/dev/null | grep 'host:' | cut -d' ' -f2)
fi

BINARY_CROSS="$TARGET_DIR/$TARGET_TRIPLE/release/taurscribe"
BINARY_HOST="$TARGET_DIR/release/taurscribe"
LIBS_DIR="$SRC_TAURI/linux-libs"

if [ -f "$BINARY_CROSS" ]; then
  BINARY="$BINARY_CROSS"
  BUILD_BASE="$TARGET_DIR/$TARGET_TRIPLE"
elif [ -f "$BINARY_HOST" ]; then
  BINARY="$BINARY_HOST"
  BUILD_BASE="$TARGET_DIR"
else
  echo "bundle-linux-solibs: Binary not found at $BINARY_CROSS or $BINARY_HOST, skipping"
  exit 0
fi

echo "bundle-linux-solibs: Using binary at $BINARY"
mkdir -p "$LIBS_DIR"
# Clean stale libs from a previous build
find "$LIBS_DIR" -name "*.so" -o -name "*.so.*" | xargs rm -f 2>/dev/null || true

# ---- Copy llama-cpp shared libs ---------------------------------------------
# llama-cpp-sys-2 builds libllama.so and libggml*.so into its build output dir.
# Multiple llama-cpp-sys-2-<hash> directories can remain after dependency or
# feature changes; sort candidates newest-first by libllama.so* mtime and pick
# the first that provides every llama/ggml soname the binary needs.
REQUIRED_LLAMA_SONAMES=()
while IFS= read -r need; do
  [ -n "$need" ] && REQUIRED_LLAMA_SONAMES+=("$need")
done < <(patchelf --print-needed "$BINARY" 2>/dev/null | grep -E '^lib(llama|ggml).*\.so' || true)

LLAMA_SEARCH_BASES=("$BUILD_BASE/release/build")
if [ "$TARGET_DIR" != "$BUILD_BASE" ]; then
  LLAMA_SEARCH_BASES+=("$TARGET_DIR/release/build")
fi

LLAMA_BUILD_DIR=""
while IFS=$'\t' read -r _mtime candidate; do
  [ -d "$candidate" ] || continue
  need_ok=1
  for need in "${REQUIRED_LLAMA_SONAMES[@]+"${REQUIRED_LLAMA_SONAMES[@]}"}"; do
    if [ ! -e "$candidate/$need" ]; then
      found_versioned=0
      for match in "$candidate/${need}".*; do
        if [ -e "$match" ]; then
          found_versioned=1
          break
        fi
      done
      if [ "$found_versioned" = "0" ]; then
        need_ok=0
        break
      fi
    fi
  done
  if [ "$need_ok" = "1" ]; then
    LLAMA_BUILD_DIR="$candidate"
    break
  fi
done < <(
  for build_base in "${LLAMA_SEARCH_BASES[@]}"; do
    for candidate in "$build_base/llama-cpp-sys-2-"*/out/lib; do
      [ -d "$candidate" ] || continue
      mtime=$(find -L "$candidate" -maxdepth 1 -name 'libllama.so*' -printf '%T@\n' 2>/dev/null | LC_ALL=C sort -rn | head -n 1 || true)
      [ -n "$mtime" ] && printf '%s\t%s\n' "$mtime" "$candidate"
    done
  done | LC_ALL=C sort -t $'\t' -k1,1nr
)

if [ -n "$LLAMA_BUILD_DIR" ]; then
  echo "bundle-linux-solibs: Copying llama-cpp libs from $LLAMA_BUILD_DIR"
  # Copy only real files (! -type l) to avoid duplicating the 490 MB libggml-cuda.so
  # three times via its versioned symlinks. Symlinks are recreated below.
  find "$LLAMA_BUILD_DIR" \( -name "*.so" -o -name "*.so.*" \) ! -type l \
    -exec cp -f {} "$LIBS_DIR/" \; 2>/dev/null || true
else
  echo "bundle-linux-solibs: WARNING - llama-cpp-sys-2 build output not found"
  echo "If grammar LLM is enabled, the app will fail to start."
fi

# ---- Copy libonnxruntime.so -------------------------------------------------
# ort with download-binaries places libonnxruntime.so in its build output dir.
ORT_SO=""
# Try several candidate paths (ort-sys crate name may vary with version)
while IFS= read -r candidate; do
  if [ -f "$candidate" ]; then
    ORT_SO="$candidate"
    break
  fi
done < <(find "$BUILD_BASE/release/build" "$TARGET_DIR/release/build" \
    \( -name "libonnxruntime.so" -o -name "libonnxruntime.so.*" \) 2>/dev/null | sort -u)

if [ -n "$ORT_SO" ]; then
  ORT_DIR="$(dirname "$ORT_SO")"
  echo "bundle-linux-solibs: Copying ORT libs from $ORT_DIR"
  # Copy only real files to avoid duplicating versioned symlinks.
  find "$ORT_DIR" \( -name "libonnxruntime.so" -o -name "libonnxruntime.so.*" \) ! -type l \
    -exec cp -f {} "$LIBS_DIR/" \; 2>/dev/null || true
else
  echo "bundle-linux-solibs: WARNING - libonnxruntime.so not found in build output"
  echo "Models that run on ONNX Runtime will fail to load on the target system."
fi

# ---- GPU flavor runtime -----------------------------------------------------
# GPU_FLAVOR=nvidia: ship the CUDA runtime and cuBLAS (redistributable per the
# CUDA EULA) so users only need the NVIDIA driver, not the CUDA Toolkit.
# GPU_FLAVOR=amd uses the system ROCm install (declared as package dependencies);
# GPU_FLAVOR=vulkan uses the system Vulkan loader (libvulkan1).
if [ "${GPU_FLAVOR:-}" = "nvidia" ]; then
  CUDA_LIB="${CUDA_PATH:-/usr/local/cuda}/lib64"
  for lib in libcudart.so.12 libcublas.so.12 libcublasLt.so.12; do
    real=$(readlink -f "$CUDA_LIB/$lib" 2>/dev/null || true)
    if [ -z "$real" ] || [ ! -f "$real" ]; then
      echo "bundle-linux-solibs: ERROR - $lib not found in $CUDA_LIB (GPU_FLAVOR=nvidia)"
      exit 1
    fi
    cp "$real" "$LIBS_DIR/"
    echo "bundle-linux-solibs: + $(basename "$real") (CUDA runtime)"
  done
fi

# ---- Recreate versioned symlinks --------------------------------------------
# After copying only real files above, restore the standard .so and .so.MAJOR
# symlinks so the runtime linker can find libraries by soname.
# Pattern: libfoo.so.MAJOR.MINOR.PATCH  →  libfoo.so.MAJOR  →  libfoo.so
(cd "$LIBS_DIR" && for f in *.so.*.*; do
  [ -f "$f" ] || continue
  major="${f%.*.*}"   # libfoo.so.0.9.5  →  libfoo.so.0
  base="${f%.*.*.*}"  # libfoo.so.0.9.5  →  libfoo.so
  [ -e "$major" ] || ln -sf "$f" "$major"
  [ -e "$base"  ] || ln -sf "$major" "$base"
done)

# ---- Report -----------------------------------------------------------------
SO_COUNT=$(find "$LIBS_DIR" \( -name "*.so" -o -name "*.so.*" \) | wc -l)
if [ "$SO_COUNT" -eq 0 ]; then
  echo "bundle-linux-solibs: WARNING - No .so files found to bundle."
  echo "The app may crash at launch if these libs are not present on the target system."
  exit 0
fi

echo "bundle-linux-solibs: Bundled $SO_COUNT shared lib(s):"
ls -lh "$LIBS_DIR"/*.so "$LIBS_DIR"/*.so.* 2>/dev/null || true

# ---- Patch binary RPATH -----------------------------------------------------
# After patchelf, the binary looks for bundled .so files at:
#   $ORIGIN/../share/taurscribe   → /usr/share/taurscribe/     (.deb / .rpm)
#                                 → AppDir/usr/share/taurscribe/ (AppImage)
# $ORIGIN is the directory containing the taurscribe binary at runtime.
# GPU_FLAVOR=amd links ROCm (libamdhip64, hipBLAS, rocBLAS) from the system
# install, which lives in /opt/rocm/lib and is not always on the linker path.
# Replacing RUNPATH below would otherwise drop it.
ROCM_RPATH=""
if [ "${GPU_FLAVOR:-}" = "amd" ]; then
  ROCM_RPATH=":/opt/rocm/lib"
fi

echo "bundle-linux-solibs: Patching RPATH on $BINARY ..."
patchelf --set-rpath "\$ORIGIN/../share/taurscribe:\$ORIGIN${ROCM_RPATH}" "$BINARY"

# RUNPATH is not inherited, so libggml-cuda.so etc. need their own to find
# the runtime libs bundled next to them.
for lib in "$LIBS_DIR"/*.so.*.* "$LIBS_DIR"/*.so; do
  [ -f "$lib" ] && [ ! -L "$lib" ] && patchelf --set-rpath "\$ORIGIN${ROCM_RPATH}" "$lib" 2>/dev/null || true
done

PATCHED_RPATH=$(patchelf --print-rpath "$BINARY")
echo "bundle-linux-solibs: Verified RPATH: $PATCHED_RPATH"
echo "bundle-linux-solibs: Done."
