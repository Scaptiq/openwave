fn main() {
    println!("cargo:rerun-if-changed=src/pipewire-filter.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let pipewire = pkg_config::Config::new()
        .atleast_version("0.3.65")
        .probe("libpipewire-0.3")
        .expect("PipeWire development headers are required for the live plugin worker");
    let mut build = cc::Build::new();
    build
        .file("src/pipewire-filter.c")
        .flag_if_supported("-std=gnu11");
    for include in pipewire.include_paths {
        build.include(include);
    }
    build.compile("openwave_plugin_filter");
    println!("cargo:rustc-link-lib=pthread");
}
