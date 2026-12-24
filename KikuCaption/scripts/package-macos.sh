#!/usr/bin/env bash
# Builds KikuCaption.app and KikuCaption-<version>-macos-<arch>.dmg (+ .app.zip) on a Mac.
#   bash scripts/package-macos.sh                          # this Mac's architecture
#   bash scripts/package-macos.sh universal-apple-darwin   # or aarch64-apple-darwin / x86_64-apple-darwin
#
# Steps: UI build -> `tauri build --bundles app` -> sherpa-onnx runtime copied into
# Contents/Frameworks (install names fixed so the C API library finds onnxruntime through
# @loader_path) -> inside-out code signing with the hardened runtime and
# crates/kiku-app/entitlements.plist -> checks (codesign --strict, no absolute build-machine paths in
# any Mach-O, `KikuCaption --self-check` loads the bundled runtime from a copy of the app) -> zip + dmg.
#
# Signing identity: KIKU_SIGN_IDENTITY (default "-", ad-hoc: launches on Apple silicon, but Gatekeeper
# treats the download as unidentified). With a "Developer ID Application: ..." identity in the
# keychain the same script produces a bundle ready for `xcrun notarytool submit` (see docs/macOS.md).
# APPLE_* variables are hidden from the Tauri step on purpose: Tauri would sign (and notarize) the
# bundle before the runtime is added, and the later changes would break that signature.
#
# Models are not bundled (downloaded in the app). No FFmpeg (recording is not available on macOS yet).
# Output: publish/macos/.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
rust="$repo/rust"
app_crate="$rust/crates/kiku-app"
out="$repo/publish/macos"
identity="${KIKU_SIGN_IDENTITY:--}"
entitlements="$app_crate/entitlements.plist"

[[ "$(uname -s)" == "Darwin" ]] || { echo "package-macos.sh runs on macOS only" >&2; exit 1; }

target="${1:-}"
if [[ -z "$target" ]]; then
  [[ "$(uname -m)" == "arm64" ]] && target="aarch64-apple-darwin" || target="x86_64-apple-darwin"
fi
case "$target" in
  aarch64-apple-darwin)   arch_tag="arm64";     platforms=(osx-arm64) ;;
  x86_64-apple-darwin)    arch_tag="x86_64";    platforms=(osx-x64) ;;
  universal-apple-darwin) arch_tag="universal"; platforms=(osx-arm64 osx-x64) ;;
  *) echo "unknown target '$target'" >&2; exit 1 ;;
esac

version="$(awk -F'"' '/^\[workspace.package\]/{p=1} p && /^version *=/{print $2; exit}' "$rust/Cargo.toml")"
[[ -n "$version" ]] || { echo "workspace version not found" >&2; exit 1; }
name="KikuCaption-$version-macos-$arch_tag"
echo "== $name ($target), signing identity: $identity"

# ---- 1. UI and app bundle ------------------------------------------------------------------------
if [[ "${KIKU_SKIP_UI:-0}" != "1" ]]; then
  (cd "$rust/ui" && npm ci && npm run build)
fi
(
  cd "$app_crate"
  env -u APPLE_SIGNING_IDENTITY -u APPLE_CERTIFICATE -u APPLE_CERTIFICATE_PASSWORD \
      -u APPLE_ID -u APPLE_PASSWORD -u APPLE_TEAM_ID -u APPLE_API_KEY -u APPLE_API_ISSUER \
      npx --yes @tauri-apps/cli@2 build --target "$target" --bundles app --ci
)
built="$rust/target/$target/release/bundle/macos/KikuCaption.app"
[[ -d "$built" ]] || { echo "missing $built" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"
app="$out/KikuCaption.app"
rm -rf "$app"
ditto "$built" "$app"

# ---- 2. sherpa-onnx runtime -> Contents/Frameworks -----------------------------------------------
# One directory per platform; the single-architecture build reuses tools/sherpa-onnx when it holds
# the right architecture.
runtime_for() { # platform -> directory with the official dylibs
  local platform="$1" dir
  if [[ ${#platforms[@]} -eq 1 && -f "$repo/tools/sherpa-onnx/libsherpa-onnx-c-api.dylib" ]] &&
     lipo -archs "$repo/tools/sherpa-onnx/libsherpa-onnx-c-api.dylib" | grep -qw "$( [[ $platform == osx-arm64 ]] && echo arm64 || echo x86_64 )"; then
    echo "$repo/tools/sherpa-onnx"; return
  fi
  dir="$work/sherpa-$platform"
  SHERPA_ONNX_DEST="$dir" bash "$repo/scripts/fetch-sherpa-onnx.sh" "$platform" >&2
  echo "$dir"
}
runtime_dirs=()
for p in "${platforms[@]}"; do runtime_dirs+=("$(runtime_for "$p")"); done

capi="libsherpa-onnx-c-api.dylib"
# The onnxruntime file the C API library links against (e.g. @rpath/libonnxruntime.1.23.2.dylib).
ort_ref="$(otool -L "${runtime_dirs[0]}/$capi" | awk '/libonnxruntime/ {print $1; exit}')"
[[ -n "$ort_ref" ]] || { echo "$capi does not link onnxruntime?" >&2; otool -L "${runtime_dirs[0]}/$capi" >&2; exit 1; }
ort="$(basename "$ort_ref")"
echo "C API links $ort_ref"

frameworks="$app/Contents/Frameworks"
mkdir -p "$frameworks"
for lib in "$capi" "$ort"; do
  inputs=()
  for d in "${runtime_dirs[@]}"; do
    [[ -e "$d/$lib" ]] || { echo "missing $d/$lib" >&2; exit 1; }
    inputs+=("$d/$lib")
  done
  if [[ ${#inputs[@]} -gt 1 ]]; then
    lipo -create "${inputs[@]}" -output "$frameworks/$lib"   # follows symlinks
  else
    cp -L "${inputs[0]}" "$frameworks/$lib"
  fi
  chmod 755 "$frameworks/$lib"
done

# Install names: both libraries identify as @rpath/<name>; the C API library finds onnxruntime
# through @loader_path (= Contents/Frameworks) and nowhere else. Done on the universal file, so
# every slice is changed.
install_name_tool -id "@rpath/$capi" "$frameworks/$capi"
install_name_tool -id "@rpath/$ort" "$frameworks/$ort"
[[ "$ort_ref" == "@rpath/$ort" ]] || install_name_tool -change "$ort_ref" "@rpath/$ort" "$frameworks/$capi"
for lib in "$capi" "$ort"; do
  otool -l "$frameworks/$lib" | awk '/cmd LC_RPATH/{r=1} r && /path /{print $2; r=0}' | sort -u |
    while read -r rp; do install_name_tool -delete_rpath "$rp" "$frameworks/$lib" || true; done
done
install_name_tool -add_rpath "@loader_path" "$frameworks/$capi"

cat > "$app/Contents/Resources/sherpa-onnx-NOTICE.txt" <<EOF
Contents/Frameworks holds the sherpa-onnx shared C API runtime ($capi) and the onnxruntime
library it links ($ort), from the official sherpa-onnx v2.0.4 release (${platforms[*]}), loaded at
run time. Speech models are downloaded in the app and are not part of this bundle.
sherpa-onnx: Apache License 2.0 - https://github.com/k2-fsa/sherpa-onnx
onnxruntime: MIT License - https://github.com/microsoft/onnxruntime
EOF

# ---- 3. Code signing (inside out) ----------------------------------------------------------------
ts="--timestamp"
[[ "$identity" == "-" ]] && ts="--timestamp=none"
for lib in "$frameworks"/*.dylib; do
  codesign --force --options runtime $ts --sign "$identity" "$lib"
done
codesign --force --options runtime $ts --entitlements "$entitlements" --sign "$identity" "$app"

# ---- 4. Checks -----------------------------------------------------------------------------------
codesign --verify --deep --strict --verbose=2 "$app"
codesign --display --verbose=2 "$app" 2>&1 | grep -E "Identifier|Format|flags|Signature|TeamIdentifier" || true
codesign --display --entitlements - --xml "$app" 2>/dev/null | plutil -p - || true

# No Mach-O may refer to a path on the build machine (only @rpath/@loader_path/@executable_path,
# /usr/lib and /System are allowed), in its dependencies or in its rpaths.
bad=0
while IFS= read -r -d '' f; do
  file -b "$f" | grep -q "Mach-O" || continue
  echo "-- ${f#"$app/"} [$(lipo -archs "$f")]"
  # Dependency lines are tab-indented (a universal file adds one "(architecture …)" header per slice).
  deps="$(otool -L "$f" | awk '/^\t/ {print $1}' | sort -u)"
  rpaths="$(otool -l "$f" | awk '/cmd LC_RPATH/{r=1} r && /path /{print $2; r=0}' | sort -u)"
  echo "$deps" | sed 's/^/   dep   /'
  [[ -n "$rpaths" ]] && echo "$rpaths" | sed 's/^/   rpath /'
  for ref in $deps $rpaths; do
    case "$ref" in
      @rpath/*|@loader_path*|@executable_path*|/usr/lib/*|/System/*) ;;
      *) echo "   ^ absolute path outside the system: $ref" >&2; bad=1 ;;
    esac
  done
done < <(find "$app/Contents" -type f -print0)
[[ $bad -eq 0 ]] || { echo "bundle refers to build-machine paths" >&2; exit 1; }

# The bundled runtime loads under the bundle's signature from wherever the app is (a copy elsewhere).
mkdir -p "$work/moved"
ditto "$app" "$work/moved/KikuCaption.app"
check="$("$work/moved/KikuCaption.app/Contents/MacOS/KikuCaption" --self-check)"
echo "$check"
[[ "$check" == *"/Contents/Frameworks"* ]] || { echo "self-check did not use the bundled runtime" >&2; exit 1; }
if [[ "$arch_tag" == "universal" ]]; then
  for a in arm64 x86_64; do
    if arch "-$a" /usr/bin/true 2>/dev/null; then
      echo "[$a] $(arch "-$a" "$work/moved/KikuCaption.app/Contents/MacOS/KikuCaption" --self-check)"
    else
      echo "[$a] cannot run here (no Rosetta?), slice not executed"
    fi
  done
fi
spctl --assess --type execute --verbose=2 "$app" 2>&1 || echo "(Gatekeeper rejects it: expected unless signed with a Developer ID and notarized)"

# ---- 5. zip + dmg --------------------------------------------------------------------------------
rm -f "$out/$name.app.zip" "$out/$name.dmg"
ditto -c -k --sequesterRsrc --keepParent "$app" "$out/$name.app.zip"

stage="$work/dmg"
mkdir -p "$stage"
ditto "$app" "$stage/KikuCaption.app"
ln -s /Applications "$stage/Applications"
# hdiutil sometimes fails with "Resource busy" on hosted runners: retry.
for attempt in 1 2 3; do
  hdiutil create -volname "KikuCaption $version" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$out/$name.dmg" && break
  [[ $attempt -eq 3 ]] && { echo "hdiutil create failed" >&2; exit 1; }
  sleep 5
done
[[ "$identity" == "-" ]] || codesign --force $ts --sign "$identity" "$out/$name.dmg"
hdiutil verify "$out/$name.dmg"
mnt="$work/mnt"
mkdir -p "$mnt"
hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$out/$name.dmg" >/dev/null
codesign --verify --deep --strict "$mnt/KikuCaption.app" && echo "dmg: app signature intact"
hdiutil detach "$mnt" >/dev/null

(cd "$out" && shasum -a 256 "$name.dmg" "$name.app.zip" | tee "$name.sha256")
echo "== $out/$name.dmg"
