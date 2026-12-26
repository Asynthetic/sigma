#!/bin/bash
# Builds the app bundle twice and checks it. Starts and installs nothing.
# Usage: check-bundle.sh [options of bundle-macos.sh]
set -euo pipefail

native="$(cd "$(dirname "$0")/.." && pwd -P)"
toolchain="${NATIVE_RUST:-1.100.1}"
bundle="$native/scripts/bundle-macos.sh"
app="$native/target/bundle/Visual Manager Native.app"
contents="$app/Contents"
plist="$contents/Info.plist"
program="$contents/MacOS/visual-manager-native"

failed=0
check() { # <what> <command...>
  local what="$1"
  shift
  if "$@" >/dev/null 2>&1; then echo "pass  $what"; else echo "FAIL  $what"; failed=1; fi
}
refuses() { ! "$@"; }
is() { [[ "$1" == "$2" ]]; }
value() { plutil -extract "$1" raw "$plist"; }
sum() { shasum -a 256 "$1" | cut -d' ' -f1; }
# What two builds have in common, unlike the signature, which can hold a time.
state() {
  echo "executable $(sum "$native/target/release/visual-manager-native")"
  echo "icon $(sum "$contents/Resources/AppIcon.icns")"
  echo "plist $(sum "$plist")"
  codesign --display --requirements - "$app" 2>/dev/null
}

check "template is a property list" plutil -lint "$native/bundle/Info.plist"
check "unknown options are refused" refuses "$bundle" --unknown
check "an identity that does not exist is refused" refuses "$bundle" --sign "No Such Identity"
if ! grep -q '"Developer ID Application: ' <<<"$(security find-identity -v -p codesigning)"; then
  check "distribution without a Developer ID is refused" refuses "$bundle" --developer-id
fi

log="$(mktemp)"
trap 'rm -f "$log"' EXIT
build() {
  "$bundle" "$@" >"$log" 2>&1 || { cat "$log"; echo "FAIL  the app cannot be built"; exit 1; }
}
build "$@"
first="$(state)"
cargo "+$toolchain" clean --quiet --release --locked --manifest-path "$native/Cargo.toml" \
  --target-dir "$native/target" -p visual-manager-native -p visual-manager-core \
  -p visual-manager-media -p visual-manager-video -p visual-manager-matroska
check "the second build starts over" refuses test -e "$native/target/release/visual-manager-native"
build "$@"
check "a second build is identical" is "$first" "$(state)"

check "Info.plist is a property list" plutil -lint "$plist"
check "identifier" is "$(value CFBundleIdentifier)" com.asynthetic.visual-manager.native
check "the Tauri app has an identifier" grep -q '"identifier"' "$native/../src-tauri/tauri.conf.json"
check "differs from the identifier of the Tauri app" \
  refuses grep -q "\"$(value CFBundleIdentifier)\"" "$native/../src-tauri/tauri.conf.json"
check "names its executable" is "$(value CFBundleExecutable)" "$(basename "$program")"
check "version of the package" \
  grep -qx "version = \"$(value CFBundleShortVersionString)\"" "$native/Cargo.toml"
check "build number" test "$(value CFBundleVersion)" -gt 0
check "commit" is "$(value VMGitCommit)" "$(git -C "$native" rev-parse HEAD)"
# Every type of every entry, so that the app never offers itself for more.
types() { # <key> <property>...
  plutil -extract "$1" json -o - "$plist" | python3 -c '
import json, sys
for entry in json.load(sys.stdin):
    for key in sys.argv[1:]:
        print(json.dumps(entry.get(key)), end=" ")' "${@:2}"
}
check "only the workspace type is owned, and folders are an alternative" is \
  "$(types CFBundleDocumentTypes LSItemContentTypes LSHandlerRank CFBundleTypeExtensions)" \
  '["com.asynthetic.visual-manager.workspace"] "Owner" null ["public.folder"] "Alternate" null '
check "only the workspace type is declared" is \
  "$(types UTExportedTypeDeclarations UTTypeIdentifier UTTypeTagSpecification)" \
  '"com.asynthetic.visual-manager.workspace" {"public.filename-extension": ["vmanager"]} '
check "no type of another app is declared" refuses plutil -extract UTImportedTypeDeclarations json -o - "$plist"
check "executable" test -x "$program"
check "arm64 only" is "$(lipo -archs "$program")" arm64
oldest="$(vtool -show-build "$program" | awk '$1 == "minos" {print $2}')"
check "runs on the oldest system it declares" \
  is "$(printf '%s\n' "$oldest" "$(value LSMinimumSystemVersion)" | sort -V | head -1)" "$oldest"
check "links only to macOS" \
  refuses grep -qvE '^[[:space:]]+/(System/Library|usr/lib)/' <(otool -L "$program" | tail -n +2)
# From a file: grep would close a pipe early, which counts as a failure here.
check "holds no path of the user" refuses grep -qaF "$HOME/" "$program"
check "icon" sh -c "file '$contents/Resources/AppIcon.icns' | grep -q 'Mac OS X icon'"
check "license" cmp -s "$native/../LICENSE" "$contents/Resources/LICENSE"
check "nothing else inside" is "$(cd "$contents" && find . -type f | LC_ALL=C sort | tr '\n' ' ')" \
  "./Info.plist ./MacOS/visual-manager-native ./PkgInfo ./Resources/AppIcon.icns ./Resources/LICENSE ./_CodeSignature/CodeResources "
check "signature" codesign --verify --strict "$app"
check "hardened runtime" \
  sh -c "codesign --display --verbose=2 '$app' 2>&1 | grep -q 'flags=.*runtime'"
check "no entitlements" is "$(codesign --display --entitlements - "$app" 2>/dev/null)" ""
exit "$failed"
