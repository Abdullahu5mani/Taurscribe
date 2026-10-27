#!/usr/bin/env bash
# =============================================================================
# macOS dylib bundling for Taurscribe .app distribution
# =============================================================================
#
# WHY THIS SCRIPT EXISTS:
# llama-cpp-2 uses dynamic-link, so the binary depends on libllama.dylib (and
# possibly libggml.dylib). Tauri only copies the main binary into the .app;
# it does not automatically bundle these dylibs. Without them, users get:
#   dyld: Library not loaded: @rpath/libllama.dylib
#
# HOW IT WORKS:
# 1. dylibbundler finds all dylibs the binary depends on
# 2. Copies them to macos-dylibs/ and rewrites paths to @executable_path/../Frameworks
# 3. tauri.conf.json bundle.macOS.frameworks lists these paths; Tauri copies them
#    into Contents/Frameworks/ when creating the .app
#
# WHY dylibbundler (not manual copy):
# - Handles transitive deps (dylibs that depend on other dylibs)
# - Fixes @rpath in the binary so it finds libs in the app bundle
# - Standard tool for macOS app distribution (e.g. brew install dylibbundler)
#
# CI: release.yml and build.yml install dylibbundler on macOS runners.
# Local: brew install dylibbundler before building for macOS.
#
set -e

# Only run on macOS; no-op on Windows/Linux (beforeBundleCommand runs on all platforms)
if [ "$(uname)" != "Darwin" ]; then
  exit 0
fi

# Resolve paths relative to project root (where tauri build runs from)
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC_TAURI="$PROJECT_ROOT/src-tauri"
TARGET_DIR="${CARGO_TARGET_DIR:-$SRC_TAURI/target}"
# Tauri passes the --target triple to beforeBundleCommand as TAURI_ENV_TARGET_TRIPLE;
# without it a cross build (x86_64 on an arm64 Mac) would bundle the host's libraries.
TARGET_TRIPLE="${TAURI_BUILD_TARGET:-${TAURI_ENV_TARGET_TRIPLE:-$(rustc -vV 2>/dev/null | grep 'host:' | cut -d' ' -f2)}}"

# Default to host target if not set (e.g. when building for current machine)
if [ -z "$TARGET_TRIPLE" ]; then
  TARGET_TRIPLE=$(rustc -vV 2>/dev/null | grep 'host:' | cut -d' ' -f2)
fi

# Cargo puts host builds at target/release/; cross-builds at target/$TRIPLE/release/
# IMPORTANT: Check the cross path first. CI uses `tauri build --target aarch64-apple-darwin`
# which always uses the triple-prefixed directory, even if it matches the host.
BINARY_HOST="$TARGET_DIR/release/taurscribe"
BINARY_CROSS="$TARGET_DIR/$TARGET_TRIPLE/release/taurscribe"
DYLIB_DIR="$SRC_TAURI/macos-dylibs"

# Only TAURI_BUILD_TARGET counts: tauri sets TAURI_ENV_TARGET_TRIPLE to the host
# triple even for a plain build. (A CI `--target` build has no host binary, so it
# falls through to the cross path below.)
EXPLICIT_TARGET="${TAURI_BUILD_TARGET:-}"
if [ -z "$EXPLICIT_TARGET" ] && [ -f "$BINARY_HOST" ]; then
  # A plain `tauri build` packages target/release/taurscribe. An old --target build
  # can still sit beside it (and bundling for that one leaves the app without the
  # libraries the packaged binary needs), so the host binary wins unless a target
  # triple was asked for.
  BINARY="$BINARY_HOST"
elif [ -f "$BINARY_CROSS" ]; then
  BINARY="$BINARY_CROSS"
elif [ -f "$BINARY_HOST" ]; then
  BINARY="$BINARY_HOST"
else
  # Auto-detect newest release binary among target triples (e.g. x86_64-apple-darwin on arm64 host)
  NEWEST_BIN=$(ls -t "$TARGET_DIR"/*/release/taurscribe 2>/dev/null | head -n 1 || true)
  if [ -n "$NEWEST_BIN" ] && [ -f "$NEWEST_BIN" ]; then
    BINARY="$NEWEST_BIN"
    TARGET_TRIPLE="$(basename "$(dirname "$(dirname "$BINARY")")")"
  else
    echo "bundle-macos-dylibs: Binary not found at $BINARY_CROSS or $BINARY_HOST, skipping"
    exit 0
  fi
fi

echo "bundle-macos-dylibs: Using binary at $BINARY"
BINARY_DIR="$(dirname "$BINARY")"

# dylibbundler looks for dylibs next to the binary (or in system paths). In CI and when
# using --target, llama-cpp-sys-2 builds libggml-base*.dylib and libllama.dylib into
# target/<triple>/release/build/llama-cpp-sys-2-*/out/lib/, so they are not beside the binary.
# Copy them into BINARY_DIR so dylibbundler can find them and avoid interactive "Please
# specify the directory" prompts (which break CI).
# Several llama-cpp-sys-2-<hash> build folders pile up (every dependency or flag
# change makes a new one). Pick the newest that holds libllama.0.dylib: the first
# one alphabetically can be a stale build from an older llama.cpp that lacks
# libraries added since (libllama-common), and the app then crashes at launch.
LLAMA_LIB_DIR=""
# One path per line (read -r, not $(...) word splitting): build paths can contain
# spaces, e.g. a checkout under "Code Projects".
while IFS= read -r candidate; do
  # (newest first; the first that has libllama and every library the binary needs wins)
  need_ok=1
  for need in $(otool -L "$BINARY" | awk '/@rpath\/libllama.*\.dylib/ {print $1}' | sed 's#@rpath/##'); do
    [ -e "$candidate/$need" ] || need_ok=0
  done
  [ "$need_ok" = "1" ] || continue
  if [ -d "$candidate" ] && ls "$candidate"/libllama.*dylib >/dev/null 2>&1; then
    LLAMA_LIB_DIR="$candidate"
    break
  fi
done < <(ls -dt "$TARGET_DIR/$TARGET_TRIPLE/release/build/llama-cpp-sys-2-"*/out/lib "$TARGET_DIR/release/build/llama-cpp-sys-2-"*/out/lib 2>/dev/null)
if [ -n "$LLAMA_LIB_DIR" ]; then
  echo "bundle-macos-dylibs: Copying llama-cpp dylibs from $LLAMA_LIB_DIR to $BINARY_DIR"
  cp -f "$LLAMA_LIB_DIR"/*.dylib "$BINARY_DIR/" 2>/dev/null || true
  ls -la "$BINARY_DIR"/lib{ggml,llama}*.dylib 2>/dev/null || true
fi

# dylibbundler required on macOS; without it the app crashes at launch (libggml-base, libllama)
if ! command -v dylibbundler &>/dev/null; then
  echo "bundle-macos-dylibs: ERROR - dylibbundler not found."
  echo "The app will crash at launch without bundled dylibs. Install with: brew install dylibbundler"
  exit 1
fi

mkdir -p "$DYLIB_DIR"
rm -f "$DYLIB_DIR"/*.dylib 2>/dev/null || true

# Build search-path flags for dylibbundler.
# We pass -s for both:
#   (a) the llama-cpp-sys-2 build output dir (canonical location of libggml-*, libllama)
#   (b) the BINARY_DIR (where we copied the dylibs above)
# This ensures dylibbundler can resolve both direct and transitive @rpath deps
# without prompting interactively (which hangs CI).
# Build search flags as an array so paths with spaces are handled correctly.
SEARCH_FLAGS=(-s "$BINARY_DIR")
if [ -n "$LLAMA_LIB_DIR" ]; then
  SEARCH_FLAGS+=(-s "$LLAMA_LIB_DIR")
fi
if [ -d "$BINARY_DIR/../Frameworks" ]; then
  SEARCH_FLAGS+=(-s "$BINARY_DIR/../Frameworks")
fi

echo "bundle-macos-dylibs: Running dylibbundler with search flags: ${SEARCH_FLAGS[*]}"

# -od: use @executable_path; -b: bundle (copy) deps; -x: binary; -d: output dir; -p: rpath prefix
# -s: additional search path for dylibs that aren't in standard locations
# dylibbundler asks interactively for any library it can't find and loops forever on
# empty input (a CI job once hung until its timeout). Answer "quit" so it stops; the
# fallback below then copies what it can and reports what is missing.
yes quit | dylibbundler -od -b -x "$BINARY" -d "$DYLIB_DIR" -p "@executable_path/../Frameworks" "${SEARCH_FLAGS[@]}" || true

# Fallback: if dylibbundler didn't copy (e.g. binary was already bundled on prior run), copy from LLAMA_LIB_DIR or Frameworks
if ! ls "$DYLIB_DIR"/*.dylib 1>/dev/null 2>&1; then
  if [ -n "$LLAMA_LIB_DIR" ] && ls "$LLAMA_LIB_DIR"/*.dylib 1>/dev/null 2>&1; then
    echo "bundle-macos-dylibs: Copying dylibs from $LLAMA_LIB_DIR to $DYLIB_DIR"
    cp -f "$LLAMA_LIB_DIR"/*.dylib "$DYLIB_DIR/"
  elif [ -d "$BINARY_DIR/../Frameworks" ] && ls "$BINARY_DIR/../Frameworks"/*.dylib 1>/dev/null 2>&1; then
    echo "bundle-macos-dylibs: Copying dylibs from $BINARY_DIR/../Frameworks to $DYLIB_DIR"
    cp -f "$BINARY_DIR/../Frameworks"/*.dylib "$DYLIB_DIR/"
  fi
fi

# Create major-version and unversioned symlinks for every versioned dylib
# (libggml-base.0.24.0.dylib -> libggml-base.0.dylib -> libggml-base.dylib) so
# @rpath resolution succeeds. Generic, so new libraries (libllama-common since
# llama-cpp-2 0.1.157) are picked up without editing this list.
for f in "$DYLIB_DIR"/*.dylib; do
  [ -f "$f" ] && [ ! -L "$f" ] || continue
  bn=$(basename "$f")
  if [[ "$bn" =~ ^(lib[A-Za-z0-9_-]+)\.([0-9]+)\.[0-9]+\.[0-9]+\.dylib$ ]]; then
    name="${BASH_REMATCH[1]}"; major="${BASH_REMATCH[2]}"
    (cd "$DYLIB_DIR" && ln -sf "$bn" "$name.$major.dylib" && ln -sf "$name.$major.dylib" "$name.dylib")
  fi
done

# Every @rpath library the binary asks for must now be in the bundle directory;
# a missing one is a launch-time crash (dyld "Library not loaded"), so stop here.
MISSING=0
for need in $(otool -L "$BINARY" | awk '/@rpath\/lib.*\.dylib/ {print $1}' | sed 's#@rpath/##'); do
  if [ ! -e "$DYLIB_DIR/$need" ]; then
    echo "bundle-macos-dylibs: ERROR - $need is required by the binary but was not bundled"
    MISSING=1
  fi
done
if [ "$MISSING" = "1" ]; then exit 1; fi

# Generate tauri.macos.conf.json with framework paths (Tauri validates these at build time;
# we create this file here so it only exists when dylibs exist, avoiding "Library not found").
if ls "$DYLIB_DIR"/*.dylib 1>/dev/null 2>&1; then
  echo "bundle-macos-dylibs: Bundled dylibs:"
  ls -la "$DYLIB_DIR"/*.dylib
  FRAMEWORKS_JSON="["
  # Ship the real, fully versioned files (libggml-base.0.24.0.dylib) and their
  # major-version names (libggml-base.0.dylib). Current dylibbundler rewrites
  # references to the versioned file; older builds kept @rpath/<name>.0.dylib.
  # Shipping both costs a few MB and loads with either (the unversioned
  # symlink is never referenced, so it stays out).
  for f in "$DYLIB_DIR"/*.dylib; do
    bn=$(basename "$f")
    if [ -f "$f" ] && [ ! -L "$f" ]; then
      FRAMEWORKS_JSON="$FRAMEWORKS_JSON\"./macos-dylibs/$bn\","
    elif [[ "$bn" =~ ^lib[A-Za-z0-9_-]+\.[0-9]+\.dylib$ ]]; then
      FRAMEWORKS_JSON="$FRAMEWORKS_JSON\"./macos-dylibs/$bn\","
    fi
  done
  FRAMEWORKS_JSON="${FRAMEWORKS_JSON%,}]"
  MACOS_CONF="$SRC_TAURI/tauri.macos.conf.json"
  # MLX links its GPU kernels separately from the executable. A developer's
  # cached metallib makes local runs succeed even when an installed app is
  # missing it. Ship the exact library path compiled into this binary next to
  # the executable, where MLX looks before trying that developer-only path.
  FILES_JSON='{}'
  if lipo -archs "$BINARY" | grep -q arm64; then
    MLX_METALLIB_SOURCE="$(strings "$BINARY" | sed -n '/^\/.*\/mlx\.metallib$/p' | sort -u)"
    if [ ! -f "$MLX_METALLIB_SOURCE" ]; then
      echo "bundle-macos-dylibs: ERROR - Cannot find the MLX Metal library used by $BINARY"
      echo "  Rebuild mlx-sys to regenerate its compiled kernel library."
      exit 1
    fi
    cp -f "$MLX_METALLIB_SOURCE" "$DYLIB_DIR/mlx.metallib"
    FILES_JSON='{"Resources/mlx.metallib":"./macos-dylibs/mlx.metallib"}'
    echo "bundle-macos-dylibs: Bundled MLX GPU kernels from $MLX_METALLIB_SOURCE"
  fi
  echo "{\"bundle\":{\"macOS\":{\"frameworks\":$FRAMEWORKS_JSON,\"files\":$FILES_JSON}}}" > "$MACOS_CONF"
  echo "bundle-macos-dylibs: Wrote $MACOS_CONF"
fi
