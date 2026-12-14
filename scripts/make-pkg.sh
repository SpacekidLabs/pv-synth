#!/usr/bin/env bash
# Builds a universal (Apple Silicon + Intel) macOS installer for PV Synth:
#   target/pkg/PV-Synth-<version>-universal.pkg
# It installs the plugins and the factory sounds' samples:
#   /Library/Audio/Plug-Ins/VST3/PV Synth.vst3
#   /Library/Audio/Plug-Ins/CLAP/PV Synth.clap
#   /Library/Audio/Plug-Ins/Components/PV Synth.component (AU, for Logic Pro)
#   /Library/Application Support/SpaceKidLabs/PV Synth/Sounds/*.flac
# The standalone app is left out on purpose (build it with
# `cargo run --release --features standalone --bin pvsynth_standalone`).
#
# Usage: scripts/make-pkg.sh [--skip-build]
#
# Signing (scripts/sign.sh): with the Developer ID certificates in the keychain, the plugins and the
# package are signed, and the package is notarized and stapled, so macOS opens it without warnings.
# SKL_NO_NOTARIZE=1 signs without notarizing (quick tests); SKL_UNSIGNED=1 is the old ad-hoc build.
# Files installed from a .pkg don't get the download quarantine flag either way.
set -euo pipefail

cd "$(dirname "$0")/.."
source scripts/sign.sh

NAME="PV Synth"
PKG_ID="com.spacekidlabs.pvsynth"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
OUT_DIR="target/pkg"
STAGE="$OUT_DIR/stage"
RES="$OUT_DIR/resources"
PKG_NAME="PV-Synth-$VERSION-universal.pkg"

if [[ "${1:-}" != "--skip-build" ]]; then
  cargo xtask bundle-universal pvsynth --release
fi
# the AU is the CLAP's own (universal) library in a .component
/usr/bin/python3 scripts/bundle-au.py

rm -rf "$OUT_DIR"
mkdir -p "$STAGE/Library/Audio/Plug-Ins/VST3" "$STAGE/Library/Audio/Plug-Ins/CLAP" "$STAGE/Library/Audio/Plug-Ins/Components" "$RES"
cp -R "target/bundled/$NAME.vst3" "$STAGE/Library/Audio/Plug-Ins/VST3/"
cp -R "target/bundled/$NAME.clap" "$STAGE/Library/Audio/Plug-Ins/CLAP/"
cp -R "target/bundled/$NAME.component" "$STAGE/Library/Audio/Plug-Ins/Components/"
SOUNDS="$STAGE/Library/Application Support/SpaceKidLabs/PV Synth/Sounds"
mkdir -p "$SOUNDS"
cp Sounds/*.flac "$SOUNDS/"
# Every factory sound's sample must be there.
python3 -c 'import json,sys,os; d=sys.argv[1]; missing=[s["sample"] for s in json.load(open("Sounds/factory.json")) if not os.path.isfile(os.path.join(d,s["sample"]))]; sys.exit("missing: "+", ".join(missing) if missing else 0)' "$SOUNDS"

for bundle in "$STAGE/Library/Audio/Plug-Ins/VST3/$NAME.vst3" "$STAGE/Library/Audio/Plug-Ins/CLAP/$NAME.clap" "$STAGE/Library/Audio/Plug-Ins/Components/$NAME.component"; do
  bin="$bundle/Contents/MacOS/$NAME"
  # Both architectures must be present, or Intel (or Apple Silicon) users get a plugin that won't load.
  archs="$(lipo -archs "$bin")"
  [[ "$archs" == *arm64* && "$archs" == *x86_64* ]] || { echo "error: $bin has only: $archs" >&2; exit 1; }

  # nih-plug's bundler writes 1.0.0 into Info.plist; use the crate version instead.
  plist="$bundle/Contents/Info.plist"
  /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$plist"
  /usr/libexec/PlistBuddy -c "Set :CFBundleVersion $VERSION" "$plist"

  # The licences travel with the plugin (before signing, so the signature covers them).
  mkdir -p "$bundle/Contents/Resources"
  cp LICENSE THIRD_PARTY_LICENSES.txt "$bundle/Contents/Resources/"
  xattr -cr "$bundle"
  skl_sign_bundle "$bundle"

  for text in LICENSE THIRD_PARTY_LICENSES.txt; do
    cmp -s "$text" "$bundle/Contents/Resources/$text" || { echo "error: $bundle has no current $text" >&2; exit 1; }
  done
  codesign --verify "$bundle"
done

# Without this, Installer may "relocate" the plugins to wherever an older copy
# with the same bundle ID lives (for example ~/Library or target/bundled).
pkgbuild --analyze --root "$STAGE" "$OUT_DIR/components.plist" >/dev/null
i=0
while /usr/libexec/PlistBuddy -c "Print :$i" "$OUT_DIR/components.plist" >/dev/null 2>&1; do
  plutil -replace "$i.BundleIsRelocatable" -bool NO "$OUT_DIR/components.plist"
  # Always overwrite, so reinstalling (or going back a version) replaces the old files.
  plutil -replace "$i.BundleIsVersionChecked" -bool NO "$OUT_DIR/components.plist"
  i=$((i + 1))
done

# Every installer replaces the old version (rule 3591c5abc88a): after installing into /Library,
# remove this plugin's own older bundles from the user's ~/Library/Audio/Plug-Ins (test builds,
# hand copies) so a DAW can't load the old one, then make macOS re-read its AU list. The names
# are the ones this package installs, so nothing else is touched.
SCRIPTS="$OUT_DIR/scripts"
rm -rf "$SCRIPTS"
mkdir -p "$SCRIPTS"
{
  echo '#!/bin/sh'
  echo 'user=$(stat -f %Su /dev/console 2>/dev/null)'
  echo 'if [ -n "$user" ] && [ "$user" != "root" ]; then'
  echo '  home=$(dscl . -read "/Users/$user" NFSHomeDirectory 2>/dev/null | awk '"'"'{print $2}'"'"')'
  echo '  if [ -n "$home" ] && [ -d "$home/Library/Audio/Plug-Ins" ]; then'
  (cd "$STAGE/Library/Audio/Plug-Ins" && find . -mindepth 2 -maxdepth 2 \( -name '*.vst3' -o -name '*.clap' -o -name '*.component' -o -name '*.vst' \)) |
    sed 's|^\./||' | while IFS= read -r rel; do
      printf '    rm -rf "$home/Library/Audio/Plug-Ins/%s"\n' "$rel"
    done
  echo '  fi'
  echo 'fi'
  echo 'killall -9 AudioComponentRegistrar >/dev/null 2>&1 || true'
  echo 'exit 0'
} > "$SCRIPTS/postinstall"
chmod +x "$SCRIPTS/postinstall"

pkgbuild \
  --root "$STAGE" \
  --component-plist "$OUT_DIR/components.plist" \
  --identifier "$PKG_ID.plugins" \
  --version "$VERSION" \
  --install-location / \
  --scripts "$SCRIPTS" \
  "$OUT_DIR/plugins.pkg" >/dev/null

sed "s/@VERSION@/$VERSION/g" scripts/pkg/welcome.html > "$RES/welcome.html"

cat > "$OUT_DIR/distribution.xml" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <title>$NAME $VERSION</title>
  <welcome file="welcome.html" mime-type="text/html"/>
  <options customize="never" require-scripts="false" hostArchitectures="arm64,x86_64"/>
  <domains enable_localSystem="true" enable_anywhere="false" enable_currentUserHome="false"/>
  <choices-outline>
    <line choice="plugins"/>
  </choices-outline>
  <choice id="plugins" title="$NAME (VST3 + CLAP + AU)">
    <pkg-ref id="$PKG_ID.plugins"/>
  </choice>
  <pkg-ref id="$PKG_ID.plugins" version="$VERSION" onConclusion="none">plugins.pkg</pkg-ref>
</installer-gui-script>
EOF

productbuild \
  ${SKL_PKG_SIGN[@]+"${SKL_PKG_SIGN[@]}"} \
  --distribution "$OUT_DIR/distribution.xml" \
  --resources "$RES" \
  --package-path "$OUT_DIR" \
  --identifier "$PKG_ID" \
  --version "$VERSION" \
  "$OUT_DIR/$PKG_NAME" >/dev/null

rm -rf "$STAGE" "$RES" "$OUT_DIR/plugins.pkg" "$OUT_DIR/components.plist" "$OUT_DIR/distribution.xml"
skl_notarize "$OUT_DIR/$PKG_NAME"
echo "Created $OUT_DIR/$PKG_NAME"
