//! `separates`: onnxruntime has prebuilt binaries here, so voice separation is built in.
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(separates)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    // Cargo.toml adds `ort` by the same rule.
    if os == "macos" && arch == "x86_64" {
        return;
    }
    println!("cargo::rustc-cfg=separates");
    if os == "macos" {
        link_clang_runtime();
    }
}

/// onnxruntime's macOS library checks the system version with clang's runtime, which Rust leaves
/// out when it links.
fn link_clang_runtime() {
    let out = std::process::Command::new("clang")
        .arg("--print-runtime-dir")
        .output()
        .expect("clang is needed to find its runtime, which onnxruntime links against");
    assert!(
        out.status.success(),
        "clang --print-runtime-dir failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let directory = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    println!("cargo::rustc-link-search=native={directory}");
    println!("cargo::rustc-link-lib=static=clang_rt.osx");
}
