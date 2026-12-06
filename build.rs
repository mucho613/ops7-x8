use std::{env, path::PathBuf};
fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let deps = root.join(".deps/sysroot/usr");
    if deps.exists() {
        env::set_var(
            "CPLUS_INCLUDE_PATH",
            format!(
                "{}:{}",
                deps.join("include").display(),
                deps.join("include/freetype2").display()
            ),
        );
        let pc = deps.join("lib/x86_64-linux-gnu/pkgconfig");
        env::set_var(
            "PKG_CONFIG_PATH",
            format!(
                "{}:{}",
                pc.display(),
                env::var("PKG_CONFIG_PATH").unwrap_or_default()
            ),
        );
        env::set_var("PKG_CONFIG_SYSROOT_DIR", root.join(".deps/sysroot"));
    }
    let mut cfg = cmake::Config::new("bridge");
    cfg.define(
        "JUCE_PATH",
        env::var("JUCE_PATH").unwrap_or(root.join(".deps/JUCE").display().to_string()),
    );
    cfg.define("CMAKE_BUILD_TYPE", "Release");
    if deps.exists() {
        cfg.define("CMAKE_PREFIX_PATH", deps.display().to_string());
    }
    let out = cfg.build();
    println!("cargo:rustc-link-search=native={}/lib", out.display());
    println!("cargo:rustc-link-lib=static=ops7_bridge");
    for lib in [
        "stdc++",
        "freetype",
        "fontconfig",
        "X11",
        "Xext",
        "dl",
        "pthread",
        "rt",
    ] {
        println!("cargo:rustc-link-lib={lib}");
    }
    if deps.exists() {
        println!(
            "cargo:rustc-link-search=native={}/lib/x86_64-linux-gnu",
            deps.display()
        );
    }
    println!("cargo:rerun-if-changed=bridge");
    println!("cargo:rerun-if-env-changed=JUCE_PATH");
}
