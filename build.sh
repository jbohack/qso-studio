#!/bin/zsh
# Builds "QSO Studio.app" and installs it to ~/Applications.
# (Built outside ~/Documents because iCloud Drive adds Finder metadata that breaks code signing.)
# Signed with the same local identity as QSO Pilot (created by QSO Pilot's build.sh), so macOS
# keeps the microphone permission across rebuilds. Only QSO Studio is restarted.
set -euo pipefail
cd "${0:A:h}"

NAME="QSO Studio"
WORK=~/Library/Caches/qso-studio-build
APP="$WORK/$NAME.app"
DEST=~/Applications
SIGN_ID="WSJT-X Auto CQ Local Signing"
KC=~/Library/Keychains/wsjtx-autocq-signing.keychain-db
KCPASS_FILE=~/Library/Application\ Support/wsjtx-autocq/signing-keychain-password

# --- build ----------------------------------------------------------------------------------
rm -rf "$APP" "$WORK/obj"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$WORK/obj" "$DEST"
[[ -f Resources/AppIcon.icns ]] || swift Tools/make-icon.swift Resources/AppIcon.icns
ARCH="$(uname -m)"
for f in Sources/FTX/qs_engine.c Sources/FTX/qs_ft8demod.c Sources/FTX/qs_ft4demod.c Sources/FTX/qs_osd.c Sources/FTX/ft8/{constants,crc,decode,encode,ldpc,message,text}.c \
         Sources/FTX/fft/kiss_fft.c Sources/FTX/fft/kiss_fftr.c Sources/FTX/common/monitor.c; do
    clang -O3 -ffast-math -target "$ARCH-apple-macos14.0" -I Sources/FTX -c "$f" -o "$WORK/obj/$(basename ${f%.c}).o"
done
swiftc -O -swift-version 5 -parse-as-library -target "$ARCH-apple-macos14.0" \
    -import-objc-header Sources/FTX/qs_engine.h -Xcc -I -Xcc Sources/FTX \
    Sources/App/*.swift "$WORK"/obj/*.o -o "$APP/Contents/MacOS/QSOStudio"
cp Info.plist "$APP/Contents/Info.plist"
cp Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
cp Sources/FTX/LICENSE-ft8_lib.txt "$APP/Contents/Resources/"
cp Resources/cty.dat "$APP/Contents/Resources/cty.dat"     # country prefixes (AD1C, country-files.com)
# The web page (phone / tablet), and its home-screen icon from the app icon.
cp -R Resources/web "$APP/Contents/Resources/web"
sips -s format png -z 180 180 Resources/AppIcon.icns --out "$APP/Contents/Resources/web/icon-180.png" >/dev/null
sips -s format png -z 512 512 Resources/AppIcon.icns --out "$APP/Contents/Resources/web/icon-512.png" >/dev/null
# WSJT-X's decoder (jt9, GPLv3) and its FFTW libraries, bundled so decoding is exactly WSJT-X's and
# doesn't need WSJT-X installed. From WSJT-X if it's here, else from the installed QSO Studio.
JT9_SRC=""
for d in "${WSJTX_APP:-/Applications/wsjtx.app}" "$DEST/$NAME.app"; do
    [[ -x "$d/Contents/MacOS/jt9" && -f "$d/Contents/Frameworks/libfftw3f.3.dylib" ]] && { JT9_SRC="$d"; break; }
done
if [[ -n "$JT9_SRC" ]]; then
    mkdir -p "$APP/Contents/Frameworks"
    cp "$JT9_SRC/Contents/MacOS/jt9" "$APP/Contents/MacOS/jt9"
    cp "$JT9_SRC/Contents/Frameworks/libfftw3f.3.dylib" "$JT9_SRC/Contents/Frameworks/libfftw3f_threads.3.dylib" "$APP/Contents/Frameworks/"
    cp Resources/JT9-NOTICE.txt "$APP/Contents/Resources/" 2>/dev/null || true
else
    echo "Note: jt9 not found (install WSJT-X once): QSO Studio will use its own decoder."
fi
xattr -cr "$APP"
sign() {
    if [[ -f "$KC" && -f "$KCPASS_FILE" ]]; then codesign --force --sign "$SIGN_ID" --keychain "$KC" "$1"
    else codesign --force --sign - "$1"; fi                 # ad hoc
}
[[ -f "$KC" && -f "$KCPASS_FILE" ]] && security unlock-keychain -p "$(cat "$KCPASS_FILE")" "$KC"
if [[ -n "$JT9_SRC" ]]; then                                 # nested code first, then the app
    sign "$APP/Contents/Frameworks/libfftw3f.3.dylib"
    sign "$APP/Contents/Frameworks/libfftw3f_threads.3.dylib"
    sign "$APP/Contents/MacOS/jt9"
fi
sign "$APP"

# Quit a running copy of QSO Studio (only) before replacing it.
# Optional: a command that waits until it's safe to restart the app (non-zero: don't install).
if [[ -n "${BEFORE_RESTART:-}" ]]; then
    "$BEFORE_RESTART" || { echo "Not installed: $BEFORE_RESTART said no"; exit 1; }
fi
# Never restart in the middle of operating: wait until it's stopped (FORCE_INSTALL=1 skips this).
busy() {
    curl -s --max-time 3 http://127.0.0.1:8075/api/state 2>/dev/null | /usr/bin/python3 -c \
        "import json,sys; s=json.load(sys.stdin); sys.exit(0 if s['running'] or s['radio']['transmitting'] or s['qsoCall'] else 1)" 2>/dev/null
}
if [[ -z "${FORCE_INSTALL:-}" ]] && pgrep -xq QSOStudio && busy; then
    echo "QSO Studio is operating: installing as soon as you press Stop…"
    while pgrep -xq QSOStudio && busy; do sleep 5; done
fi
WAS_RUNNING=$(pgrep -xq QSOStudio && echo 1 || echo 0)
pkill -x QSOStudio 2>/dev/null && sleep 1 || true
rm -rf "$DEST/$NAME.app"
ditto "$APP" "$DEST/$NAME.app"
[[ "$WAS_RUNNING" == 1 ]] && open -g "$DEST/$NAME.app"           # it was open: open the new one
echo "Installed: $DEST/$NAME.app"
