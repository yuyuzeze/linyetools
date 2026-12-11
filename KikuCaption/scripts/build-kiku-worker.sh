#!/usr/bin/env bash
# Builds the Rust speech worker (rust/crates/kiku-worker) and installs it into tools/kiku-worker,
# which publish.ps1 bundles and the app prefers over the Python worker.
#
# Run inside an MSYS2 **UCRT64** shell:
#   pacman -S --needed mingw-w64-ucrt-x86_64-rust mingw-w64-ucrt-x86_64-gcc mingw-w64-ucrt-x86_64-cmake \
#                      mingw-w64-ucrt-x86_64-ninja mingw-w64-ucrt-x86_64-clang
#   ./scripts/build-kiku-worker.sh [--test]
#
# whisper-rs-sys 0.15.0 adds the MSVC-only flag `/utf-8` for every Windows target, which breaks the
# GNU toolchain. Instead of vendoring 13 MB of sources, we copy the crate from the cargo cache, make
# that flag MSVC-only, and point cargo at the copy with --config (Cargo.toml stays untouched).
set -euo pipefail

if [[ "${MSYSTEM:-}" != "UCRT64" ]]; then
  echo "Run this from an MSYS2 UCRT64 shell (MSYSTEM=UCRT64)." >&2
  exit 1
fi

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/.." && pwd)"
ws="$repo/rust"
out="$repo/tools/kiku-worker"
sys_version="0.15.0"

export LIBCLANG_PATH="$(cygpath -w /ucrt64/bin)"
export CMAKE_GENERATOR=Ninja
# CMake reads the host CPU from PROCESSOR_ARCHITECTURE; a stripped login environment may lack it,
# and then ggml sees arch "UNKNOWN" and builds its scalar GGML_CPU_GENERIC backend (~4-5x slower).
export PROCESSOR_ARCHITECTURE="${PROCESSOR_ARCHITECTURE:-AMD64}"

cd "$ws"
cargo fetch --quiet

# Ask cargo where it unpacked the crate instead of guessing CARGO_HOME.
manifest="$(cargo metadata --format-version 1 \
  | grep -o "\"manifest_path\":\"[^\"]*whisper-rs-sys-$sys_version[^\"]*\"" | head -1 \
  | sed -e 's/^"manifest_path":"//' -e 's/"$//' -e 's|\\\\|/|g')"
[[ -n "$manifest" ]] || { echo "whisper-rs-sys $sys_version not found in cargo metadata." >&2; exit 1; }
src="$(dirname "$(cygpath -u "$manifest")")"
patched="$ws/target/patched/whisper-rs-sys"
marker="$patched/.kiku-patched-v4"
if [[ ! -f "$marker" ]]; then
  rm -rf "$patched"
  mkdir -p "$(dirname "$patched")"
  cp -r "$src" "$patched"
  # `cfg!` in a build script describes the HOST; the target env comes from CARGO_CFG_TARGET_ENV.
  sed -i 's|        config.cxxflag("/utf-8");|        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") { config.cxxflag("/utf-8"); }|' \
    "$patched/build.rs"
  grep -q 'CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")' "$patched/build.rs" \
    || { echo "Patching whisper-rs-sys build.rs failed (upstream changed?)." >&2; exit 1; }
  # ggml drops the `lib` prefix on every WIN32 build (meant for MinGW DLLs), so the static archives
  # come out as ggml.a and rustc's `-l static=ggml` (which wants libggml.a) cannot find them.
  sed -i 's|^if (WIN32)$|if (WIN32 AND NOT MINGW)|' "$patched/whisper.cpp/ggml/CMakeLists.txt"
  grep -q '^if (WIN32 AND NOT MINGW)$' "$patched/whisper.cpp/ggml/CMakeLists.txt" \
    || { echo "Patching ggml CMakeLists.txt failed (upstream changed?)." >&2; exit 1; }
  # Portable SIMD baseline (AVX2/FMA/F16C: Intel Haswell / AMD Excavator, 2013+) instead of
  # ggml's default -march=native, which would only run on the build machine's CPU.
  sed -i 's|        .define("BUILD_SHARED_LIBS", "OFF")|        .define("BUILD_SHARED_LIBS", "OFF")\n        .define("GGML_NATIVE", "OFF")\n        .define("GGML_AVX", "ON")\n        .define("GGML_AVX2", "ON")\n        .define("GGML_FMA", "ON")\n        .define("GGML_F16C", "ON")|' \
    "$patched/build.rs"
  grep -q 'define("GGML_AVX2", "ON")' "$patched/build.rs" \
    || { echo "Patching whisper-rs-sys CPU flags failed (upstream changed?)." >&2; exit 1; }
  touch "$marker"
fi
patch_cfg="patch.crates-io.whisper-rs-sys.path='$(cygpath -m "$patched")'"

if [[ "${1:-}" == "--test" ]]; then
  cargo test --release --config "$patch_cfg"
fi
cargo build --release --config "$patch_cfg" -p kiku-worker

mkdir -p "$out"
cp -f target/release/kiku-worker.exe "$out/"
# The GNU toolchain links libstdc++/libgcc/winpthread dynamically; ship the exact DLLs it needs.
for dll in $(ldd "$out/kiku-worker.exe" | awk '/\/ucrt64\/bin\// {print $3}'); do
  cp -f "$dll" "$out/"
done
ls -l "$out"
"$out/kiku-worker.exe" --version
