//! Compiles QSO Studio's FT8/FT4 engine (Sources/FTX) in place. The source list is build.sh's.

use std::env;
use std::path::PathBuf;

const SOURCES: &[&str] = &[
    "qs_engine.c",
    "qs_ft8demod.c",
    "qs_ft4demod.c",
    "qs_osd.c",
    "qs_track.c",
    "qs_diag.c",
    "qs_fft.c",
    "ft8/constants.c",
    "ft8/crc.c",
    "ft8/decode.c",
    "ft8/encode.c",
    "ft8/ldpc.c",
    "ft8/message.c",
    "ft8/text.c",
    "fft/kiss_fft.c",
    "fft/kiss_fftr.c",
    "common/monitor.c",
];

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ftx = manifest.join("../../Sources/FTX");
    println!("cargo:rerun-if-changed={}", ftx.display());
    println!("cargo:rerun-if-changed=build.rs");

    let mut b = cc::Build::new();
    b.include(&ftx).warnings(false).opt_level(3);
    for s in SOURCES {
        b.file(ftx.join(s));
    }
    if b.get_compiler().is_like_msvc() {
        b.flag("/fp:fast").define("_CRT_SECURE_NO_WARNINGS", None);
    } else {
        b.flag("-ffast-math");
    }
    b.compile("qs_ftx");

    if env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("unix") {
        println!("cargo:rustc-link-lib=m");
    }
}
