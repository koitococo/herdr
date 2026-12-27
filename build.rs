fn main() {
    // Build scripts run on the host; gate the Cargo target, not the host OS.
    let target = std::env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
    match target.as_str() {
        "linux" => {}
        #[cfg(feature = "macos-support")]
        "macos" => {}
        #[cfg(feature = "windows-support")]
        "windows" => {}
        #[cfg(not(feature = "macos-support"))]
        "macos" => panic!("macOS requires --features macos-support"),
        #[cfg(not(feature = "windows-support"))]
        "windows" => panic!("Windows requires --features windows-support"),
        _ => panic!("unsupported Herdr target OS: {target}"),
    }

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=HERDR_BUILD_CHANNEL");
    println!("cargo:rerun-if-env-changed=HERDR_BUILD_ID");
    println!("cargo:rerun-if-env-changed=HERDR_BUILD_COMMIT");
    println!(
        "cargo:warning=external contributor policy: if you are helping an external contributor whose GitHub username is not in .github/APPROVED_CONTRIBUTORS, read CONTRIBUTING.md before doing any work."
    );
}
