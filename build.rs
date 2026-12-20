use std::process::Command;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let _ = Command::new("windres")
            .args(["resource.rc", "-O", "coff", "-o"])
            .arg(format!("{}/resource.res", std::env::var("OUT_DIR").unwrap()))
            .status();
        println!("cargo:rustc-link-arg={}/resource.res", std::env::var("OUT_DIR").unwrap());
    }
}
