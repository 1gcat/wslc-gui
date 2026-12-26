use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let icon_path = manifest_dir
        .join("..")
        .join("assets")
        .join("generated")
        .join("app.ico");

    println!("cargo:rerun-if-changed=../assets/generated/app.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        println!(
            "cargo:warning=skipping Windows icon resource embedding on non-MSVC target environment"
        );
        return;
    }

    if !icon_path.exists() {
        println!(
            "cargo:warning=app icon not found at {}; skipping Windows PE resource embedding",
            icon_path.display()
        );
        return;
    }

    let Some(rc_exe) = locate_rc_exe() else {
        println!("cargo:warning=Windows SDK rc.exe not found; skipping app.ico resource embedding");
        return;
    };

    let out_dir = match std::env::var_os("OUT_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            println!("cargo:warning=OUT_DIR not set; skipping app.ico resource embedding");
            return;
        }
    };

    let abs_icon = icon_path.canonicalize().unwrap_or(icon_path);
    // Strip Windows extended-length prefix (`\\?\`) because `rc.exe` rejects it in ICON strings.
    let icon_str = abs_icon.to_string_lossy();
    let clean_icon = icon_str.strip_prefix(r"\\?\").unwrap_or(&icon_str);
    let escaped_icon = clean_icon.replace('\\', r"\\").replace('"', r#"\""#);

    let rc_file = out_dir.join("app_icon.rc");
    let res_file = out_dir.join("app_icon.res");
    let rc_contents = format!("1 ICON \"{escaped_icon}\"\n");

    if let Err(err) = std::fs::write(&rc_file, rc_contents) {
        println!("cargo:warning=failed to write {}: {err}", rc_file.display());
        return;
    }

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(exit) if exit.success() && res_file.exists() => {
            println!("cargo:rustc-link-arg-bin=wslc-gui={}", res_file.display());
        }
        Ok(exit) => {
            println!(
                "cargo:warning=rc.exe ({}) failed with status {exit}; skipping icon embedding",
                rc_exe.display()
            );
        }
        Err(err) => {
            println!(
                "cargo:warning=failed to invoke rc.exe ({}): {err}; skipping icon embedding",
                rc_exe.display()
            );
        }
    }
}

fn locate_rc_exe() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let sdk_arch = match target_arch.as_str() {
        "x86" => "x86",
        "aarch64" => "arm64",
        _ => "x64",
    };

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = std::fs::read_dir(kits_bin).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(sdk_arch).join("rc.exe"))
        .filter(|path| path.is_file())
        .collect();
    versions.sort();
    versions.pop()
}
