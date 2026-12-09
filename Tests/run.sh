#!/bin/zsh
# Runs the tests: the QSO engine tests, then (with "all") the over-the-air loopback, which decodes
# synthesized band audio with WSJT-X's jt9 (needs WSJT-X or an installed QSO Studio).
#   Tests/run.sh          engine tests (seconds)
#   Tests/run.sh all      engine tests + loopback (a few minutes)
set -euo pipefail
cd "$(dirname "$0")/.."
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
ARCH="$(uname -m)"
mkdir -p "$WORK/obj" "$WORK/et" "$WORK/ota"
for f in Sources/FTX/qs_engine.c Sources/FTX/qs_ft8demod.c Sources/FTX/qs_ft4demod.c Sources/FTX/qs_osd.c Sources/FTX/ft8/{constants,crc,decode,encode,ldpc,message,text}.c \
         Sources/FTX/fft/kiss_fft.c Sources/FTX/fft/kiss_fftr.c Sources/FTX/common/monitor.c; do
    clang -O3 -ffast-math -target "$ARCH-apple-macos14.0" -I Sources/FTX -c "$f" -o "$WORK/obj/$(basename ${f%.c}).o"
done
build() {   # build <test file> <dir>
    cp "$1" "$2/main.swift"
    swiftc -O -swift-version 5 -target "$ARCH-apple-macos14.0" -import-objc-header Sources/FTX/qs_engine.h -Xcc -I -Xcc Sources/FTX \
        Sources/App/{FTX,Helpers,QSOEngine}.swift "$2/main.swift" "$WORK"/obj/*.o -o "$2/run"
}
echo "== Engine tests"
build Tests/sim/EngineTests.swift "$WORK/et"
"$WORK/et/run" | tail -3
mkdir -p "$WORK/seq"
build Tests/sim/SequencingTests.swift "$WORK/seq"
"$WORK/seq/run" | tail -3
if [[ "${1:-}" == "all" ]]; then
    echo "== Over-the-air loopback"
    build Tests/sim/OTALoopback.swift "$WORK/ota"
    (cd "$WORK/ota" && ./run 2>&1 | grep -E "^(PASS|FAIL)")
fi
