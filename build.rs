fn main() {
    println!("cargo:rerun-if-changed=vendor/mts-esp/libMTSClient.cpp");
    println!("cargo:rerun-if-changed=vendor/mts-esp/libMTSClient.h");
    cc::Build::new()
        .cpp(true)
        .file("vendor/mts-esp/libMTSClient.cpp")
        .flag_if_supported("-fvisibility=hidden")
        .compile("pvsynth_mts_client");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-lib=dl");
    }
}
