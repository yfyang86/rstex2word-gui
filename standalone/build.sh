#!/usr/bin/env bash
# Build the standalone desktop app (macOS: .app + .dmg).
#
# Usage:
#   ./standalone/build.sh [--target aarch64|x86_64|universal] [--skip-dmg]
#
# Output lands in ./standalone/dist/:
#   Tex Word Studio.app              - the bundled macOS app
#   Tex Word Studio_<ver>_<arch>.dmg - the disk image for distribution
#
# The app is fully self-contained: the SPA is embedded in the binary by
# tauri-build, the converter (tex2word 2.0.1) is compiled in, and data lives
# in ~/Library/Application Support/com.yfyang.rstex2word-gui/. No Python,
# Node or server process is needed at runtime.
#
# The DMG is created with hdiutil directly: Tauri's own dmg bundler drives
# Finder via AppleScript to lay out the window, which fails in non-GUI
# sessions; a plain compressed image works everywhere and mounts the same.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/standalone/dist"
APP_NAME="Tex Word Studio"
VERSION="$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$ROOT/src-tauri/tauri.conf.json" | head -1)"
TARGET_ARGS=()
MAKE_DMG=1

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      TARGET_ARGS=(--target "$2"); shift 2 ;;
    --skip-dmg)
      MAKE_DMG=0; shift ;;
    *)
      echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

cd "$ROOT"
mkdir -p "$DIST"
rm -rf "$DIST/Tex Word Studio.app" "$DIST"/*.dmg

echo "-- TikZ editor"
"$ROOT/scripts/build_tikz_editor.sh"
test -f "$ROOT/ui/vendor/tikz-editor/index.html" || {
  echo "error: TikZ editor bundle missing after build" >&2
  exit 1
}

echo "-- release build (LTO; several minutes on a cold cache)"
cargo tauri build ${TARGET_ARGS[@]+"${TARGET_ARGS[@]}"} --bundles app

echo "-- collecting bundle"
APP_SRC="$(find "$ROOT/target" -type d -path "*bundle/macos/Tex Word Studio.app" | head -1)"
if [[ -z "$APP_SRC" ]]; then
  echo "error: bundle .app not found" >&2; exit 1
fi
ditto "$APP_SRC" "$DIST/Tex Word Studio.app"   # ditto preserves the code signature

# Copy the SPA into Resources so the vendor/TikZ-editor probe (and any
# runtime file read) sees it; the SPA itself is also embedded in the binary.
mkdir -p "$DIST/Tex Word Studio.app/Contents/Resources/ui"
ditto "$ROOT/ui" "$DIST/Tex Word Studio.app/Contents/Resources/ui" --nobar 2>/dev/null || ditto "$ROOT/ui" "$DIST/Tex Word Studio.app/Contents/Resources/ui"
echo "-- bundled ui/ (incl. TikZ editor: $(ls "$DIST/Tex Word Studio.app/Contents/Resources/ui/vendor" 2>/dev/null | head -1))"

echo "-- verifying"
BIN="$DIST/Tex Word Studio.app/Contents/MacOS/rstex2word-gui"
test -x "$BIN" || { echo "error: main binary missing"; exit 1; }
# arm64 binaries arrive linker-signed (adhoc) which cannot seal bundle
# resources; re-sign the bundle ad-hoc so --verify passes and Gatekeeper
# sees a coherent signature. A Developer ID replaces this via
# CODESIGN_IDENTITY below.
if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
  codesign --force --deep --sign "$CODESIGN_IDENTITY" "$DIST/Tex Word Studio.app"
  echo "codesign: signed with $CODESIGN_IDENTITY"
else
  codesign --force --deep --sign - "$DIST/Tex Word Studio.app"
  echo "codesign: ad-hoc"
fi
codesign --verify --deep "$DIST/Tex Word Studio.app" && echo "codesign: verify OK"

if [[ $MAKE_DMG -eq 1 ]]; then
  ARCH="$(lipo -info "$BIN" | sed -n 's/.*: //p' | tr ' ' '-')"
  DMG="$DIST/Tex Word Studio_${VERSION}_${ARCH}.dmg"
  echo "-- dmg: $DMG"
  STAGING_PARENT="$(mktemp -d)"
  STAGING="$STAGING_PARENT/staging"
  mkdir -p "$STAGING"
  ditto "$DIST/Tex Word Studio.app" "$STAGING/Tex Word Studio.app"
  ln -s /Applications "$STAGING/Applications"
  hdiutil create -volname "$APP_NAME" \
    -srcfolder "$STAGING" \
    -ov -format UDZO \
    "$DMG" >/dev/null
  rm -rf "$STAGING_PARENT"
  hdiutil verify "$DMG" >/dev/null && echo "dmg verified ($(du -h "$DMG" | cut -f1))"
fi

echo
echo "Done -> $DIST"
ls -lh "$DIST" | tail -n +2
