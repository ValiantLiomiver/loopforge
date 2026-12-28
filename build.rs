fn main() {
    println!("cargo:rerun-if-changed=packaging/macos/Info.plist");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let root = std::env::var("CARGO_MANIFEST_DIR").expect("Cargo project directory");
        println!(
            "cargo:rustc-link-arg-bin=loopforge=-Wl,-sectcreate,__TEXT,__info_plist,{root}/packaging/macos/Info.plist"
        );
    }
}
