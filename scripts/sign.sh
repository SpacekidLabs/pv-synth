# Developer ID signing and notarization for scripts/make-pkg.sh (sourced, not run).
# The same file is in every SpaceKidLabs plugin repo.
#
# With the "Developer ID Application" certificate in the keychain:
#   - every plugin bundle is signed with it (hardened runtime + secure timestamp),
#   - the .pkg is signed with "Developer ID Installer",
#   - the .pkg is sent to Apple for notarization, and the ticket is stapled to it,
# so macOS opens the installer without the "unidentified developer" warning.
# Without the certificate it falls back to the old ad-hoc signature and an unsigned .pkg, and says so.
#
# Notarization logs in with, in this order:
#   APPLE_API_KEY_PATH + APPLE_API_KEY_ID + APPLE_API_ISSUER   (CI: an App Store Connect API key)
#   the notarytool keychain profile "$SKL_NOTARY_PROFILE"       (this Mac: `xcrun notarytool store-credentials spacekidlabs ...`)
#
# Switches:
#   SKL_UNSIGNED=1     old ad-hoc build, no signing even when the certificate is there
#   SKL_NO_NOTARIZE=1  sign, but don't send to Apple (quick local test builds)

SKL_APP_ID="${SKL_APP_ID:-Developer ID Application: yohai carmel (86824VTUD6)}"
SKL_INSTALLER_ID="${SKL_INSTALLER_ID:-Developer ID Installer: yohai carmel (86824VTUD6)}"
SKL_NOTARY_PROFILE="${SKL_NOTARY_PROFILE:-spacekidlabs}"

SKL_SIGNED=0
SKL_PKG_SIGN=()
if [[ "${SKL_UNSIGNED:-}" == 1 ]]; then
  echo "note: SKL_UNSIGNED=1, building with ad-hoc signatures and an unsigned .pkg" >&2
elif security find-identity -v -p codesigning | grep -qF "\"$SKL_APP_ID\"" &&
     security find-identity -v | grep -qF "\"$SKL_INSTALLER_ID\""; then
  SKL_SIGNED=1
  SKL_PKG_SIGN=(--sign "$SKL_INSTALLER_ID" --timestamp)
else
  echo "warning: no Developer ID certificates in the keychain: the .pkg will be UNSIGNED" >&2
fi

# Signs one plugin bundle (.vst3 / .clap / .component), inside out, then checks it.
skl_sign_bundle() {
  local bundle="$1"
  if [[ "$SKL_SIGNED" != 1 ]]; then
    codesign --force --deep --sign - "$bundle" >/dev/null 2>&1
    codesign --verify --deep --strict "$bundle"
    return
  fi
  local main
  main="$bundle/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$bundle/Contents/Info.plist")"
  # Any other code inside the bundle (helpers, dylibs) is signed first, deepest first.
  while IFS= read -r f; do
    [[ "$f" == "$main" ]] && continue
    file -b "$f" | grep -q 'Mach-O' || continue
    codesign --force --options runtime --timestamp --sign "$SKL_APP_ID" "$f"
  done < <(find "$bundle/Contents" -type f | awk '{ print length, $0 }' | sort -rn | cut -d' ' -f2-)
  codesign --force --options runtime --timestamp --sign "$SKL_APP_ID" "$bundle"
  codesign --verify --deep --strict "$bundle"
}

# Notarizes and staples the finished .pkg (only when it is signed).
skl_notarize() {
  local pkg="$1"
  if [[ "$SKL_SIGNED" != 1 ]]; then
    echo "UNSIGNED: $pkg (macOS will warn when it is opened)" >&2
    return
  fi
  pkgutil --check-signature "$pkg" >/dev/null
  if [[ "${SKL_NO_NOTARIZE:-}" == 1 ]]; then
    echo "note: SKL_NO_NOTARIZE=1, $pkg is signed but NOT notarized: don't publish it" >&2
    return
  fi
  local auth=()
  if [[ -n "${APPLE_API_KEY_PATH:-}" ]]; then
    auth=(--key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER")
  else
    auth=(--keychain-profile "$SKL_NOTARY_PROFILE")
  fi
  echo "Notarizing $pkg (usually a few minutes)..."
  local out id status
  out="$(xcrun notarytool submit "$pkg" "${auth[@]}" --wait --timeout 2h --output-format json)"
  id="$(/usr/bin/python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("id",""))' "$out")"
  status="$(/usr/bin/python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("status",""))' "$out")"
  if [[ "$status" != "Accepted" ]]; then
    echo "error: notarization of $pkg ended as '$status' (submission $id). Apple's log:" >&2
    [[ -n "$id" ]] && xcrun notarytool log "$id" "${auth[@]}" >&2 || true
    exit 1
  fi
  xcrun stapler staple -q "$pkg"
  spctl --assess --type install "$pkg"
  echo "Signed, notarized and stapled: $pkg"
}
