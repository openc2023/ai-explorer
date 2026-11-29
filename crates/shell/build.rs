fn main() {
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        println!("cargo:rerun-if-changed=native/guard.cpp");
        cc::Build::new()
            .cpp(true)
            .file("native/guard.cpp")
            .flag_if_supported("/EHa")
            .compile("aie_shell_guard");
        println!("cargo:rustc-link-lib=shell32");
        println!("cargo:rustc-link-lib=ole32");
    }
}
