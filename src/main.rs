mod ffi;

fn main() {
    println!("canopy-sar {} (FFmpeg {})", env!("CARGO_PKG_VERSION"), ffi::version_string());
}
