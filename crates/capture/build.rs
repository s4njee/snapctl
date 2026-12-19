fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=native/Capture.swift");
        println!("cargo:rerun-if-changed=native/Info.plist");
        let helper =
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("snapctl-sck");
        let status = std::process::Command::new("xcrun")
            .args([
                "swiftc",
                "-O",
                "-parse-as-library",
                "native/Capture.swift",
                "-Xlinker",
                "-sectcreate",
                "-Xlinker",
                "__TEXT",
                "-Xlinker",
                "__info_plist",
                "-Xlinker",
                "native/Info.plist",
                "-o",
            ])
            .arg(helper)
            .status()
            .expect("run the Xcode Swift compiler");
        assert!(
            status.success(),
            "ScreenCaptureKit bridge failed to compile"
        );
    }
}
