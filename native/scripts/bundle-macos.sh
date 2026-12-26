#!/bin/bash
# Builds "Visual Manager Native.app" for Apple silicon in native/target/bundle.
# See docs/visual-manager/NATIVE-PACKAGING.md.
#
#   bundle-macos.sh                        ad-hoc signature, for this Mac
#   bundle-macos.sh --sign "<identity>"    signature of a development identity
#   bundle-macos.sh --developer-id         signature for distribution, with a timestamp
#
# --developer-id uses the only Developer ID identity, or the one named with --sign.
# Installs nothing, and never changes a keychain. VM_SIGN_TIMEOUT is the number of
# seconds after which a signature that waits for a password is given up.
set -euo pipefail

usage() { sed -n '2,/^set /{/^set /d;s/^# \{0,1\}//;p;}' "$0"; }
fail() { echo "bundle-macos.sh: $*" >&2; exit 1; }

native="$(cd "$(dirname "$0")/.." && pwd -P)"
repository="$(dirname "$native")"
toolchain="${NATIVE_RUST:-1.100.1}"
name="Visual Manager Native"
executable="visual-manager-native"
target="$native/target"
output="$target/bundle"

identity="-"
distribution=false
while (($#)); do
  case "$1" in
    --sign)
      (($# > 1)) && [[ -n "$2" ]] || fail "--sign needs the name of an identity"
      identity="$2"
      shift
      ;;
    --developer-id) distribution=true ;;
    -h | --help) usage; exit ;;
    *) usage >&2; fail "unknown option: $1" ;;
  esac
  shift
done

[[ "$(uname -sm)" == "Darwin arm64" ]] || fail "needs a Mac with Apple silicon"

# Before the build, so that a missing identity is reported at once.
identities="$(security find-identity -v -p codesigning)"
if $distribution; then
  kind="Developer ID Application"
  # The hash of each identity, because names need not be unique.
  hashes="$(awk -v kind="\"$kind: " 'index($0, kind) {print $2}' <<<"$identities")"
  [[ -n "$hashes" ]] ||
    fail "there is no valid \"$kind\" identity in the keychain. The app cannot be distributed without one. See NATIVE-PACKAGING.md."
  if [[ "$identity" == "-" ]]; then
    [[ "$(wc -l <<<"$hashes")" -eq 1 ]] || fail "there are several \"$kind\" identities. Name one with --sign."
    identity="$hashes"
  elif ! grep -qF "\"$kind: " <<<"$(grep -F -- "$identity" <<<"$identities")"; then
    fail "the identity given with --sign is no valid \"$kind\" identity"
  fi
elif [[ "$identity" != "-" ]] && ! grep -qF -- "$identity" <<<"$identities"; then
  fail "the identity given with --sign is not in the keychain, or not valid for signing"
fi

# The result must not depend on the settings of a shell or on where the sources are.
# Without the new names, the executable would contain the name of the user.
unset RUSTFLAGS MACOSX_DEPLOYMENT_TARGET CARGO_BUILD_TARGET
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
separator=$'\x1f'
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$cargo_home=/cargo"
CARGO_ENCODED_RUSTFLAGS+="$separator--remap-path-prefix=$repository=/visual-manager"
export CARGO_ENCODED_RUSTFLAGS
# A setting that makes Cargo build elsewhere must not leave an old one to be signed.
rm -f "$target/release/$executable"
cargo "+$toolchain" build --release --locked \
  --manifest-path "$native/Cargo.toml" --target-dir "$target"

# Everything is put together aside, so that a failure leaves the previous app.
mkdir -p "$output"
work="$(mktemp -d "$output/.new.XXXXXX")"
trap 'rm -rf "$work"' EXIT
app="$work/$name.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target/release/$executable" "$app/Contents/MacOS/$executable"
cp "$repository/LICENSE" "$app/Contents/Resources/LICENSE"
swift "$native/bundle/icon.swift" "$repository/public/logo.svg" "$work/AppIcon.iconset"
iconutil -c icns "$work/AppIcon.iconset" -o "$app/Contents/Resources/AppIcon.icns"
printf 'APPL????' >"$app/Contents/PkgInfo"

version="$(cargo "+$toolchain" pkgid --manifest-path "$native/Cargo.toml" | sed 's/.*[#@]//')"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "macOS does not accept the version $version"
in_git() { git -C "$repository" "$@"; }
# Counts up along main, so that of two copies macOS prefers the later one.
[[ "$(in_git rev-parse --is-shallow-repository)" == false ]] ||
  echo "Warning: the history is incomplete, so the build number is too low." >&2
build="$(in_git rev-list --count HEAD)"
commit="$(in_git rev-parse HEAD)"
modified=false
[[ -z "$(in_git status --porcelain -- native public/logo.svg LICENSE)" ]] || modified=true

plist="$app/Contents/Info.plist"
cp "$native/bundle/Info.plist" "$plist"
plutil -replace CFBundleShortVersionString -string "$version" "$plist"
plutil -replace CFBundleVersion -string "$build" "$plist"
plutil -replace VMGitCommit -string "$commit" "$plist"
plutil -replace VMGitModified -bool "$modified" "$plist"
plutil -lint -s "$plist"
identifier="$(plutil -extract CFBundleIdentifier raw "$plist")"

# The hardened runtime is on in every build, so that whatever it forbids fails here
# and not only in a release. The app needs no entitlement: Metal compiles shaders in
# a process of its own.
arguments=(--force --options runtime --identifier "$identifier" --sign "$identity")
if $distribution; then arguments+=(--timestamp); else arguments+=(--timestamp=none); fi
xattr -cr "$app" # codesign refuses the attributes that the Finder adds.
# macOS may ask for the password of the keychain, where nobody answers.
perl -e 'alarm shift; exec @ARGV or die' "${VM_SIGN_TIMEOUT:-60}" \
  codesign "${arguments[@]}" "$app" ||
  fail "codesign failed, or waited for the keychain for too long"
codesign --verify --strict --verbose=2 "$app"

rm -rf "${output:?}/$name.app"
mv "$app" "$output/$name.app"
app="$output/$name.app"

echo
echo "$app"
echo "Version $version ($build), commit ${commit:0:12}, modified: $modified"
echo "Executable before signing: $(shasum -a 256 "$target/release/$executable" | cut -d' ' -f1)"
# Only a notarized app passes. The others start where they were built.
echo "Gatekeeper: $(spctl --assess --type execute "$app" 2>&1 && echo accepted || true)"
