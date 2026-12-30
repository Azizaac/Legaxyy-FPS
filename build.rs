fn main() {
    println!("cargo:rerun-if-changed=assets/app.manifest");
    let is_msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let is_release = std::env::var("PROFILE").as_deref() == Ok("release");
    if is_msvc && is_release {
        let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("assets")
            .join("app.manifest");
        println!("cargo:rustc-link-arg-bin=LegaxyyFPS=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=LegaxyyFPS=/MANIFESTINPUT:{}",
            manifest.display()
        );
        println!("cargo:rustc-link-arg-bin=LegaxyyFPS=/MANIFESTUAC:NO");
    }
}
