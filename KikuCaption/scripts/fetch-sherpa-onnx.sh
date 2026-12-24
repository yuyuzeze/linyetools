#!/usr/bin/env bash
# Downloads the prebuilt sherpa-onnx shared C API runtime that kiku-sherpa loads at run time
# (libloading, no build-time linking) into tools/sherpa-onnx/.
#   scripts/fetch-sherpa-onnx.sh            # platform of this machine (Windows x64 by default)
#   scripts/fetch-sherpa-onnx.sh linux-x64  # or osx-arm64 / osx-x64
#   SHERPA_ONNX_DEST=dir scripts/fetch-sherpa-onnx.sh osx-x64   # somewhere else
#
# The version must match kiku_sherpa::SHERPA_ONNX_VERSION: the C structs are declared by hand
# for exactly this version, and the crate refuses any other library at load time.
#
# Windows uses the "MT" (static CRT) build: its sherpa-onnx-c-api.dll depends only on
# onnxruntime.dll and system DLLs, so no Visual C++ redistributable is needed. The archive is
# verified against its SHA-256 and then deleted; only the runtime libraries are kept.
set -euo pipefail

version="2.0.4"
repo="$(cd "$(dirname "$0")/.." && pwd)"
dest="${SHERPA_ONNX_DEST:-$repo/tools/sherpa-onnx}"   # override: scripts/package-macos.sh (universal build)

platform="${1:-}"
if [[ -z "$platform" ]]; then
  case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) platform="win-x64" ;;
    Linux) platform="linux-x64" ;;
    Darwin) [[ "$(uname -m)" == "arm64" ]] && platform="osx-arm64" || platform="osx-x64" ;;
    *) echo "unsupported platform: $(uname -s)" >&2; exit 1 ;;
  esac
fi

# name|sha256|files to keep (globs relative to the archive's lib/ directory)
case "$platform" in
  win-x64)
    name="sherpa-onnx-v$version-win-x64-shared-MT-Release-no-tts-lib"
    sha="cb82aa455d4058ab68b64ba0db79f35aabc407c93b679608116555ea1b6a18ae"
    keep=("sherpa-onnx-c-api.dll" "onnxruntime.dll") ;;
  linux-x64)
    name="sherpa-onnx-v$version-linux-x64-shared-no-tts-lib"
    sha="dcf27991f0c4becbc631087df6bb7459ebd9a87cbf7d92d5fbd4c77a7ba61293"
    keep=("libsherpa-onnx-c-api.so" "libonnxruntime*.so*") ;;
  osx-arm64)
    name="sherpa-onnx-v$version-osx-arm64-shared-no-tts-lib"
    sha="2862e2cbd00c5a94e1a939b48f56b9d15f3a7361535e63deb92937d1928539b5"
    keep=("libsherpa-onnx-c-api.dylib" "libonnxruntime*.dylib") ;;
  osx-x64)
    name="sherpa-onnx-v$version-osx-x64-shared-no-tts-lib"
    sha="103ce1db60b4e30a4b2c52a9c852f8fb3c3376ebe808eff69f6063cd2bc377a4"
    keep=("libsherpa-onnx-c-api.dylib" "libonnxruntime*.dylib") ;;
  *) echo "unknown platform '$platform' (win-x64, linux-x64, osx-arm64, osx-x64)" >&2; exit 1 ;;
esac

url="https://github.com/k2-fsa/sherpa-onnx/releases/download/v$version/$name.tar.bz2"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

echo "downloading $url"
curl -fL --retry 3 -o "$work/archive.tar.bz2" "$url"

# macOS ships `shasum`, not `sha256sum`.
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$work/archive.tar.bz2" | cut -d' ' -f1)"
else
  actual="$(shasum -a 256 "$work/archive.tar.bz2" | cut -d' ' -f1)"
fi
if [[ "$actual" != "$sha" ]]; then
  echo "SHA-256 mismatch for $name.tar.bz2: expected $sha, got $actual" >&2
  exit 1
fi

mkdir -p "$work/x"
tar -xjf "$work/archive.tar.bz2" -C "$work/x"
rm -f "$work/archive.tar.bz2"

mkdir -p "$dest"
shopt -s nullglob
for pattern in "${keep[@]}"; do
  matches=("$work/x/$name/lib/"$pattern)
  if [[ ${#matches[@]} -eq 0 ]]; then
    echo "missing $pattern in $name" >&2
    exit 1
  fi
  for f in "${matches[@]}"; do
    cp -P "$f" "$dest/"
    echo "  $(basename "$f")"
  done
done
echo "sherpa-onnx $version ($platform) -> $dest"
