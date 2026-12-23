use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=waboocast.ico");
    println!("cargo:rerun-if-changed=waboocast.rc");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("waboocast.res");
    let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)").unwrap_or_default())
        .join(r"Windows Kits\10\bin");
    let rc = std::fs::read_dir(sdk)
        .into_iter()
        .flatten()
        .flatten()
        .map(|dir| dir.path().join(r"x64\rc.exe"))
        .filter(|file| file.is_file())
        .max()
        .unwrap_or_else(|| "rc.exe".into());
    let result = Command::new(rc)
        .args(["/nologo", "/fo"])
        .arg(&out)
        .arg("waboocast.rc")
        .status();
    if result.is_ok_and(|status| status.success()) {
        println!("cargo:rustc-link-arg-bin=waboocast={}", out.display());
    } else {
        println!("cargo:warning=Windows resource compiler unavailable, skipping application icon");
    }
}
