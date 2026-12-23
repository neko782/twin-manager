//! Linux only: the small C bridge to FFmpeg's libraries, which decode on the graphics card.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=src/decode.c");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let out = Command::new("pkg-config").args(["--cflags", "--libs", "libavcodec", "libavutil", "libswscale"]).output();
    let out = out.ok().filter(|o| o.status.success()).expect("FFmpeg development files are needed (libavcodec, libavutil, libswscale)");
    let mut c = cc::Build::new();
    c.file("src/decode.c").warnings(true);
    let flags = String::from_utf8(out.stdout).unwrap();
    for f in flags.split_whitespace().filter(|f| f.starts_with("-I")) {
        c.flag(f);
    }
    c.compile("twindecode");
    for f in flags.split_whitespace() {
        if let Some(l) = f.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={l}");
        } else if let Some(l) = f.strip_prefix("-L") {
            println!("cargo:rustc-link-search={l}");
        }
    }
}
