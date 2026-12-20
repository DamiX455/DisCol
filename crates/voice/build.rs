fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(dl_dev_profile)");
    // PROFILE distingue release de dev incluso con debug-assertions activadas.
    if std::env::var("PROFILE").as_deref() == Ok("debug") {
        println!("cargo::rustc-cfg=dl_dev_profile");
    }
}
