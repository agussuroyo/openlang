use std::{env, fs, process::Command};

fn run(command: &mut Command) -> String {
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("{command:?}: {e}"));
    assert!(
        out.status.success(),
        "{command:?}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn main() {
    println!("cargo:rerun-if-changed=swift");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    // Set by `.cargo/config.toml`, so Swift and Rust target the same macOS.
    let deployment = env::var("MACOSX_DEPLOYMENT_TARGET")
        .expect(".cargo/config.toml sets MACOSX_DEPLOYMENT_TARGET");
    let mut sources: Vec<String> = fs::read_dir("swift")
        .expect("the swift folder")
        .map(|entry| entry.expect("a swift source").path())
        .filter(|path| path.extension().is_some_and(|e| e == "swift"))
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    sources.sort();
    let out = env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        _ => "x86_64",
    };
    let sdk = run(Command::new("xcrun").args(["--sdk", "macosx", "--show-sdk-path"]));
    run(Command::new("xcrun")
        .args([
            "swiftc",
            "-O",
            "-parse-as-library",
            "-emit-library",
            "-static",
            "-swift-version",
            "5",
            "-target",
            &format!("{arch}-apple-macos{deployment}"),
            "-sdk",
            &sdk,
            "-module-name",
            "OpenLangApple",
            "-o",
            &format!("{out}/libopenlang_apple.a"),
        ])
        .args(&sources));
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    println!("cargo:rustc-link-lib=static=openlang_apple");
    for framework in [
        "Foundation",
        "AVFoundation",
        "CoreMedia",
        "Speech",
        "Translation",
        "AppKit",
        "SwiftUI",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
