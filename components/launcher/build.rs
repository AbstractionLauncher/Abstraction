use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=ui/icon.png");
    let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)").expect("Windows SDK required"))
        .join("Windows Kits/10/bin");
    let rc = fs::read_dir(sdk)
        .expect("Windows SDK missing")
        .filter_map(Result::ok)
        .map(|dir| dir.path().join("x64/rc.exe"))
        .filter(|p| p.is_file())
        .max()
        .expect("Windows resource compiler missing");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let file = out.join("launcher.rc");
    let res = out.join("launcher.res");
    let png = fs::read("ui/icon.png").unwrap();
    let mut icon = vec![0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 1, 0, 32, 0];
    let capacity = 300 * 1024u32;
    icon.extend(capacity.to_le_bytes());
    icon.extend(22u32.to_le_bytes());
    icon.extend(png);
    assert!(icon.len() < 22 + capacity as usize);
    icon.resize(22 + capacity as usize, 0);
    fs::write(out.join("launcher.ico"), icon).unwrap();
    fs::write(&file, "1 ICON \"launcher.ico\"\n").unwrap();
    let status = Command::new(rc)
        .current_dir(&out)
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg(file)
        .status()
        .expect("cannot start Windows resource compiler");
    assert!(status.success(), "cannot compile launcher icon");
    println!("cargo:rustc-link-arg-bins={}", res.display());
}
