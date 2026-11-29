use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=windows-thumb/orbiq.rc");
    println!("cargo:rerun-if-changed=windows-thumb/orbiq.manifest");
    println!("cargo:rerun-if-changed=windows-thumb/orbiq.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let res_obj = out_dir.join("orbiq_manifest_res.o");

    let windres = if Command::new("x86_64-w64-mingw32-windres")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        "x86_64-w64-mingw32-windres"
    } else {
        "windres"
    };

    let status = Command::new(windres)
        .args([
            "-I",
            "windows-thumb",
            "-i",
            "windows-thumb/orbiq.rc",
            "-o",
            res_obj.to_str().unwrap(),
            "-O",
            "coff",
        ])
        .status()
        .expect("Failed to run windres to embed Windows Common-Controls v6 manifest");

    assert!(status.success(), "windres failed with status: {status}");
    println!("cargo:rustc-link-arg={}", res_obj.display());
}
