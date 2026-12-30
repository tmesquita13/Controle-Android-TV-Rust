use std::process::{Command, Output};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x08000000;

pub fn adb_cmd(args: &[&str]) -> std::io::Result<Output> {
    let mut cmd = Command::new("adb");
    cmd.args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.output()
}

pub fn connect_target(ip: &str) -> String {
    let target = format!("{}:5555", ip);
    let _ = adb_cmd(&["connect", &target]);
    target
}

pub fn get_device_name(ip: &str) -> Option<String> {
    let target = connect_target(ip);
    if let Ok(out) = adb_cmd(&["-s", &target, "shell", "settings", "get", "global", "device_name"]) {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() && s != "null" {
            return Some(s);
        }
    }
    None
}

pub fn list_packages(ip: &str, filter_flag: Option<&str>) -> Result<Vec<String>, String> {
    let target = connect_target(ip);
    let mut args = vec!["-s", &target, "shell", "pm", "list", "packages"];
    if let Some(flag) = filter_flag {
        args.push(flag);
    }
    let out = adb_cmd(&args)
        .map_err(|_| "ADB nao encontrado ou porta 5555 indisponivel - ative a depuracao na TV".to_string())?;
    if !out.status.success() {
        return Err("ADB (5555) indisponivel - ative a depuracao por rede na TV".to_string());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let pkgs = stdout
        .lines()
        .filter_map(|l| l.trim().strip_prefix("package:"))
        .map(|s| s.to_string())
        .collect();
    Ok(pkgs)
}

pub fn uninstall_package(ip: &str, pkg: &str) -> Result<(), String> {
    let target = connect_target(ip);
    let out = adb_cmd(&["-s", &target, "uninstall", pkg]);
    if matches!(&out, Ok(o) if o.status.success()) {
        return Ok(());
    }
    let pm_out = adb_cmd(&["-s", &target, "shell", "pm", "uninstall", "--user", "0", pkg]);
    if let Ok(o) = pm_out {
        let txt = String::from_utf8_lossy(&o.stdout);
        if o.status.success() && txt.contains("Success") {
            return Ok(());
        }
    }
    Err(format!("Nao foi possivel desinstalar {} (verifique ADB 5555)", pkg))
}

pub fn launch_package(ip: &str, pkg: &str) -> Result<(), String> {
    let target = connect_target(ip);
    let res = adb_cmd(&[
        "-s",
        &target,
        "shell",
        "monkey",
        "-p",
        pkg,
        "-c",
        "android.intent.category.LEANBACK_LAUNCHER",
        "1",
    ]);
    let ok = matches!(&res, Ok(o) if o.status.success() && !String::from_utf8_lossy(&o.stdout).contains("No activities found"));
    if !ok {
        let fallback = adb_cmd(&[
            "-s",
            &target,
            "shell",
            "monkey",
            "-p",
            pkg,
            "-c",
            "android.intent.category.LAUNCHER",
            "1",
        ]);
        if !matches!(&fallback, Ok(o) if o.status.success()) {
            return Err(format!("Falha ao abrir {} (verifique ADB 5555)", pkg));
        }
    }
    Ok(())
}

pub fn reboot_device(ip: &str) -> Result<(), String> {
    let target = connect_target(ip);
    let res = adb_cmd(&["-s", &target, "reboot"]);
    if matches!(res, Ok(out) if out.status.success()) {
        Ok(())
    } else {
        Err("ADB (5555) indisponivel - ative a depuracao na TV".to_string())
    }
}
