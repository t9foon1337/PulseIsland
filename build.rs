use std::{env, fs, io, path::PathBuf, process::Command};

fn resource_compiler() -> PathBuf {
    if let Some(rc) = env::var_os("RC") {
        return rc.into();
    }
    // Outside a developer prompt the Windows SDK is usually absent from PATH.
    let host = match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => "x86",
    };
    env::var_os("ProgramFiles(x86)")
        .map(|dir| PathBuf::from(dir).join("Windows Kits/10/bin"))
        .and_then(|dir| fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|sdk| sdk.path().join(host).join("rc.exe"))
        .filter(|rc| rc.is_file())
        .max()
        .unwrap_or_else(|| "rc.exe".into())
}

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=assets/pulse-island.rc");
    println!("cargo:rerun-if-changed=assets/pulse-island.ico");
    println!("cargo:rerun-if-env-changed=RC");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return Ok(());
    }
    let res = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("pulse-island.res");
    match Command::new(resource_compiler())
        .current_dir("assets")
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg("pulse-island.rc")
        .status()
    {
        Ok(status) if status.success() => println!("cargo:rustc-link-arg-bins={}", res.display()),
        Ok(status) => return Err(io::Error::other(format!("rc.exe: {status}"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            println!("cargo:warning=rc.exe not found; using the tray icon only");
        }
        Err(e) => return Err(e),
    }
    Ok(())
}
