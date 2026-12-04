//! Links the static FFmpeg built by scripts/build-ffmpeg.sh and generates its bindings.
//! FFMPEG_DIR overrides the default prefix third_party/ffmpeg/<os>-<arch>.
use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let os = match env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() { "macos" => "darwin".to_string(), o => o.to_string() };
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() { "aarch64" if os == "darwin" => "arm64".to_string(), a => a.to_string() };
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    let prefix = env::var("FFMPEG_DIR").map(PathBuf::from)
        .unwrap_or_else(|_| root.join("third_party/ffmpeg").join(format!("{os}-{arch}")));
    let lib = prefix.join("lib");
    let include = prefix.join("include");
    assert!(lib.join("libavcodec.a").exists(),
        "no FFmpeg at {}: run scripts/build-ffmpeg.sh or set FFMPEG_DIR", prefix.display());
    println!("cargo:rustc-link-search=native={}", lib.display());
    for l in ["avformat", "avcodec", "avutil"] { println!("cargo:rustc-link-lib=static={l}"); }
    if os == "darwin" {
        println!("cargo:rustc-link-lib=framework=Accelerate");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    } else {
        println!("cargo:rustc-link-lib=m");
        println!("cargo:rustc-link-lib=pthread");
    }
    println!("cargo:rerun-if-changed=src/ffi/wrapper.h");
    let bindings = bindgen::Builder::default()
        .header(root.join("src/ffi/wrapper.h").to_string_lossy())
        .clang_arg(format!("-I{}", include.display()))
        .allowlist_function("av.*|avformat_.*|avcodec_.*|avio_.*")
        .allowlist_type("AV.*")
        .allowlist_var("AV.*|FF_.*|LIBAV.*")
        .default_enum_style(bindgen::EnumVariation::Rust { non_exhaustive: false })
        .derive_default(true)
        .layout_tests(false)
        .generate()
        .expect("ffmpeg bindings");
    bindings.write_to_file(PathBuf::from(env::var("OUT_DIR").unwrap()).join("ffmpeg.rs")).unwrap();
}
