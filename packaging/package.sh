#!/usr/bin/env bash
# Packages a release build of QSO Studio for the OS it runs on, into dist/:
#   macOS:   QSO Studio.app (ad hoc signed), zipped
#   Linux:   qso-studio-<version>-linux-<arch>.tar.gz (binary, .desktop file, icons, install.sh)
#   Windows: qso-studio-<version>-windows-<arch>.zip (run from Git Bash; the .exe has its icon)
# Usage: packaging/package.sh [cargo target triple]
# On Windows, set QSO_STUDIO_ISCC to the Inno Setup compiler to also build the x64 installer.
set -euo pipefail
cd "$(dirname "$0")/.."
TARGET="${1:-}"
VERSION="$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)"/\1/')"
if [[ -n "$TARGET" ]]; then
    cargo build --locked --release -p qso-studio --target "$TARGET"; BIN="target/$TARGET/release"
else
    cargo build --locked --release -p qso-studio; BIN="target/release"
fi
ARCH="$(uname -m)"; [[ -n "$TARGET" ]] && ARCH="${TARGET%%-*}"
rm -rf dist && mkdir -p dist
case "$(uname -s)" in
Darwin)
    APP="dist/QSO Studio.app"
    mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
    cp "$BIN/qso-studio" "$APP/Contents/MacOS/QSOStudio"
    sed "s/VERSION/$VERSION/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"
    cp Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
    cp LICENSE "$APP/Contents/Resources/LICENSE.txt"
    cp Resources/THIRD-PARTY-LICENSES.txt "$APP/Contents/Resources/"
    cp Sources/FTX/LICENSE-ft8_lib.txt Resources/web/vendor/LICENSE-leaflet.txt "$APP/Contents/Resources/"
    cp Resources/tqsl/LICENSE.txt "$APP/Contents/Resources/LICENSE-tqsl.txt"
    codesign --force --deep --sign - "$APP"
    (cd dist && ditto -c -k --keepParent "QSO Studio.app" "qso-studio-$VERSION-macos-$ARCH.zip")
    ;;
Linux)
    D="dist/qso-studio-$VERSION-linux-$ARCH"
    mkdir -p "$D"
    cp "$BIN/qso-studio" "$D/"
    cp packaging/linux/qso-studio.desktop packaging/linux/install.sh "$D/"
    mkdir -p "$D/icons" && cp Resources/icons/hicolor/*.png "$D/icons/"
    cp packaging/linux/INSTALL.txt Sources/FTX/LICENSE-ft8_lib.txt Resources/web/vendor/LICENSE-leaflet.txt "$D/"
    cp Resources/tqsl/LICENSE.txt "$D/LICENSE-tqsl.txt"
    cp LICENSE "$D/LICENSE.txt"
    cp Resources/THIRD-PARTY-LICENSES.txt "$D/"
    tar -C dist -czf "$D.tar.gz" "$(basename "$D")"
    ;;
MINGW*|MSYS*|CYGWIN*)
    D="dist/qso-studio-$VERSION-windows-$ARCH"
    mkdir -p "$D"
    cp "$BIN/qso-studio.exe" "$D/QSO Studio.exe"
    cp packaging/windows/README.txt Sources/FTX/LICENSE-ft8_lib.txt Resources/web/vendor/LICENSE-leaflet.txt "$D/"
    cp Resources/tqsl/LICENSE.txt "$D/LICENSE-tqsl.txt"
    cp LICENSE "$D/LICENSE.txt"
    cp Resources/THIRD-PARTY-LICENSES.txt "$D/"
    (cd dist && 7z a -tzip "$(basename "$D").zip" "$(basename "$D")" >/dev/null)
    if [[ -n "${QSO_STUDIO_ISCC:-}" ]]; then
        if [[ "$ARCH" != x86_64 ]]; then
            echo "The Windows installer requires an x86_64 build." >&2
            exit 1
        fi
        MSYS2_ARG_CONV_EXCL='*' "$QSO_STUDIO_ISCC" "/DAppVersion=$VERSION" \
            "/DPackageDir=$(cygpath -aw "$D")" "/O$(cygpath -aw dist)" \
            "$(cygpath -aw packaging/windows/setup.iss)"
    fi
    ;;
esac
ls -la dist
