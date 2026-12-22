fn main() {
    #[cfg(target_os = "windows")]
    build_windows_winfsp_bridge();
}

#[cfg(target_os = "windows")]
fn build_windows_winfsp_bridge() {
    use std::env;
    use std::path::PathBuf;

    println!("cargo:rerun-if-changed=csrc/winfsp_bridge.c");
    println!("cargo:rerun-if-changed=csrc/winfsp_bridge.h");
    println!("cargo:rerun-if-env-changed=WINFSP_DIR");

    let candidates = [
        env::var("WINFSP_DIR").ok().map(PathBuf::from),
        Some(PathBuf::from(r"C:\Program Files (x86)\WinFsp")),
        Some(PathBuf::from(r"C:\Program Files\WinFsp")),
    ];

    let winfsp_dir = candidates
        .into_iter()
        .flatten()
        .find(|p| p.join("inc").join("winfsp").join("winfsp.h").is_file())
        .expect(
            "WinFsp Developer SDK not found. Install WinFsp with Developer component \
             (https://winfsp.dev/rel/) or set WINFSP_DIR.",
        );

    let inc_dir = winfsp_dir.join("inc");
    let lib_dir = winfsp_dir.join("lib");

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "x86_64".into());
    let (lib_name, dll_name) = match target_arch.as_str() {
        "x86_64" => ("winfsp-x64", "winfsp-x64.dll"),
        "aarch64" => ("winfsp-a64", "winfsp-a64.dll"),
        "x86" => ("winfsp-x86", "winfsp-x86.dll"),
        other => panic!("Unsupported Windows architecture for WinFsp: {}", other),
    };

    cc::Build::new()
        .file("csrc/winfsp_bridge.c")
        .include(&inc_dir)
        .include("csrc")
        .define("UNICODE", None)
        .define("_UNICODE", None)
        .warnings(true)
        .compile("winfsp_bridge");

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=dylib={}", lib_name);
    println!("cargo:rustc-link-lib=dylib=advapi32");
    println!("cargo:rustc-link-lib=dylib=delayimp");
    println!("cargo:rustc-link-arg=/DELAYLOAD:{}", dll_name);
}
