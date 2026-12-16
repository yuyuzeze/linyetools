#!/usr/bin/env bash
# Puts the Azure AI Speech SDK native runtime (the C API library that kiku-voice loads at run
# time with libloading for Azure speech translation) into tools/azure-speech/.
#   scripts/fetch-azure-speech.sh
#
# Source: the official NuGet package Microsoft.CognitiveServices.Speech, pinned version, verified
# against its SHA-256. Only Microsoft.CognitiveServices.Speech.core.dll is kept (audio is pushed
# as PCM, so neither the microphone/codec nor the keyword-spotting extensions are needed), plus
# the package's LICENSE.txt and REDIST.txt. The core DLL is listed as distributable code in
# REDIST.txt; see THIRD_PARTY_NOTICES.md for the conditions.
#
# The DLL is an MSVC build: it needs the Visual C++ 2015–2022 x64 runtime (VCRUNTIME140.dll,
# MSVCP140.dll), which most Windows machines already have. The app reports a clear error when it
# is missing.
set -euo pipefail

version="1.53.1"
nupkg_sha="c0b34b8f3d798a35bfdc022865625abf51820fa7024c95dd4b4aeb4ae4de9430"
dll="Microsoft.CognitiveServices.Speech.core.dll"
dll_sha="878f307e1aad312180b3304f00bcaf0cd31e8a36ac58b2389472d6715c6f4ca4"

repo="$(cd "$(dirname "$0")/.." && pwd)"
dest="$repo/tools/azure-speech"
url="https://api.nuget.org/v3-flatcontainer/microsoft.cognitiveservices.speech/$version/microsoft.cognitiveservices.speech.$version.nupkg"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

echo "downloading $url"
curl -fL --retry 3 -o "$work/speech.nupkg" "$url"

actual="$(sha256sum "$work/speech.nupkg" | cut -d' ' -f1)"
if [[ "$actual" != "$nupkg_sha" ]]; then
  echo "SHA-256 mismatch for Microsoft.CognitiveServices.Speech $version: expected $nupkg_sha, got $actual" >&2
  exit 1
fi

mkdir -p "$work/x"
unzip -q -o "$work/speech.nupkg" "runtimes/win-x64/native/$dll" "LICENSE.txt" "build/REDIST.txt" -d "$work/x"

actual="$(sha256sum "$work/x/runtimes/win-x64/native/$dll" | cut -d' ' -f1)"
if [[ "$actual" != "$dll_sha" ]]; then
  echo "SHA-256 mismatch for $dll: expected $dll_sha, got $actual" >&2
  exit 1
fi

mkdir -p "$dest"
cp "$work/x/runtimes/win-x64/native/$dll" "$dest/"
cp "$work/x/LICENSE.txt" "$dest/LICENSE.txt"
cp "$work/x/build/REDIST.txt" "$dest/REDIST.txt"
echo "  $dll"
echo "  LICENSE.txt, REDIST.txt"
echo "Azure Speech SDK $version (win-x64) -> $dest"
