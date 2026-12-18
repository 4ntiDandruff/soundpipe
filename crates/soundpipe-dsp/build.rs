fn main() {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=SOUNDPIPE_OPUS_LIB_DIR");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "android" {
        let lib_dir = std::env::var("SOUNDPIPE_OPUS_LIB_DIR")
            .expect("SOUNDPIPE_OPUS_LIB_DIR must point to directory containing static libopus.a");
        println!("cargo:rustc-link-search=native={lib_dir}");
        println!("cargo:rustc-link-lib=static=opus");
        return;
    }

    pkg_config::Config::new()
        .atleast_version("1.3")
        .probe("opus")
        .expect("libopus-dev (>= 1.3) must be installed");
}
