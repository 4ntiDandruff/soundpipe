fn main() {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=SOUNDPIPE_OPUS_LIB_DIR");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "android" || target_os == "windows" {
        let lib_dir = std::env::var("SOUNDPIPE_OPUS_LIB_DIR").expect(
            "SOUNDPIPE_OPUS_LIB_DIR must point to directory containing static opus library",
        );
        println!("cargo:rustc-link-search=native={lib_dir}");
        println!("cargo:rustc-link-lib=static=opus");
        return;
    }

    if let Ok(lib_dir) = std::env::var("SOUNDPIPE_OPUS_LIB_DIR") {
        if !lib_dir.trim().is_empty() {
            println!("cargo:rustc-link-search=native={lib_dir}");
            println!("cargo:rustc-link-lib=static=opus");
            return;
        }
    }

    pkg_config::Config::new()
        .atleast_version("1.3")
        .probe("opus")
        .expect("libopus-dev (>= 1.3) must be installed");
}
