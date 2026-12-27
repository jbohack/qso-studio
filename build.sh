#!/bin/zsh
# Builds "QSO Studio.app" (the Rust app) and installs it to ~/Applications, replacing the copy
# there. macOS only; Windows and Linux use packaging/package.sh.
# (Built outside ~/Documents because iCloud Drive adds Finder metadata that breaks code signing.)
# Signed with the same local identity as before (created by QSO Pilot's build.sh), with the same
# bundle id and path, so macOS keeps the microphone and firewall permissions across rebuilds.
# Never restarts it in the middle of operating: waits until Stop (FORCE_INSTALL=1 skips this).
set -euo pipefail
cd "${0:A:h}"
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

NAME="QSO Studio"
EXE="QSOStudio"
WORK=~/Library/Caches/qso-studio-build
APP="$WORK/$NAME.app"
DEST=~/Applications
SIGN_ID="WSJT-X Auto CQ Local Signing"
KC=~/Library/Keychains/wsjtx-autocq-signing.keychain-db
KCPASS_FILE=~/Library/Application\ Support/wsjtx-autocq/signing-keychain-password
VERSION="$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)"/\1/')"

# --- build ----------------------------------------------------------------------------------
cargo build --release -p qso-studio
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$DEST"
cp target/release/qso-studio "$APP/Contents/MacOS/$EXE"
sed "s/VERSION/$VERSION/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"
cp Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
cp Sources/FTX/LICENSE-ft8_lib.txt Resources/web/vendor/LICENSE-leaflet.txt "$APP/Contents/Resources/"
cp Resources/tqsl/LICENSE.txt "$APP/Contents/Resources/LICENSE-tqsl.txt"
cp LICENSE "$APP/Contents/Resources/LICENSE.txt"
cp Resources/THIRD-PARTY-LICENSES.txt "$APP/Contents/Resources/"
# The page, the icons and cty.dat are built into the program.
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

# --- install --------------------------------------------------------------------------------
# Optional: a command that waits until it's safe to restart the app (non-zero: don't install).
if [[ -n "${BEFORE_RESTART:-}" ]]; then
    "$BEFORE_RESTART" || { echo "Not installed: $BEFORE_RESTART said no"; exit 1; }
fi
# The installed app, or one run from this folder's build (target/release/qso-studio).
running() { pgrep -xq "$EXE" || pgrep -fq 'target/release/qso-studio'; }
# The port the running app listens on: its own --port, else QSOSTUDIO_WEB_PORT, else 8075.
app_port() {
    local p
    p=$(ps -axo args= | grep -E "(/$EXE|target/release/qso-studio)( |\$)" | grep -v grep \
        | sed -nE 's/.*--port[ =]([0-9]+).*/\1/p' | head -1) || true
    echo "${p:-${QSOSTUDIO_WEB_PORT:-8075}}"
}
# Operating, transmitting, tuning or in a QSO: not a moment to restart it. If it's running but
# won't answer (or answers nonsense), assume it is busy: a restart mid-QSO is the worse mistake.
busy() {
    local state
    state=$(curl -sf --max-time 3 "http://127.0.0.1:$(app_port)/api/state" 2>/dev/null) || return 0
    printf '%s' "$state" | /usr/bin/python3 -c '
import json, sys
try:
    s = json.load(sys.stdin)
    sys.exit(0 if s.get("running") or s.get("transmitting") or s.get("tuning") or s.get("qsoCall") else 1)
except Exception:
    sys.exit(0)' 2>/dev/null
}
if [[ -z "${FORCE_INSTALL:-}" ]] && running && busy; then
    echo "QSO Studio is operating (or not answering): installing as soon as you press Stop… (FORCE_INSTALL=1 skips this)"
    while running && busy; do sleep 5; done
fi
WAS_RUNNING=$(running && echo 1 || echo 0)
# Ctrl-C's clean shutdown: stops, lets go of the radio, and exits.
pkill -INT -x "$EXE" 2>/dev/null || true
pkill -INT -f 'target/release/qso-studio' 2>/dev/null || true
for _ in {1..40}; do running || break; sleep 0.25; done
running && { pkill -TERM -x "$EXE" 2>/dev/null; pkill -TERM -f 'target/release/qso-studio' 2>/dev/null; sleep 1; } || true
rm -rf "$DEST/$NAME.app"
ditto "$APP" "$DEST/$NAME.app"
[[ "$WAS_RUNNING" == 1 ]] && open -g "$DEST/$NAME.app"           # it was open: open the new one
echo "Installed: $DEST/$NAME.app"
