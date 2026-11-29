//! Which installed app lives in a folder, from the Uninstall registry keys.

use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, PWSTR};

use crate::util::reg_value;

const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

#[derive(Clone)]
pub struct App {
    pub name: String,
    pub command: String,
}

/// None if no app or more than one matches.
pub fn find(dir: &str) -> Option<App> {
    let dir = dir.trim_end_matches('\\').to_lowercase();
    // a drive root or Program Files would match everything
    if dir.len() <= 3 {
        return None;
    }
    let mut found: Vec<App> = Vec::new();
    for (root, flags) in [
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, REG_SAM_FLAGS(0)),
    ] {
        for_each_app(root, flags, |key| {
            let (Some(name), Some(command)) = (reg_value(key, "DisplayName"), reg_value(key, "UninstallString")) else {
                return;
            };
            let mut dirs = Vec::new();
            if let Some(loc) = reg_value(key, "InstallLocation") {
                dirs.push(loc.trim_matches('"').trim_end_matches('\\').to_string());
            }
            for v in [Some(command.clone()), reg_value(key, "DisplayIcon")].into_iter().flatten() {
                let (exe, _) = split_command(&v);
                let exe = exe.split(',').next().unwrap_or("").to_string();
                let lower = exe.to_lowercase();
                // msiexec/rundll32 tell us nothing about the folder
                if lower.contains("\\windows\\") || !lower.contains('\\') {
                    continue;
                }
                if let Some(i) = exe.rfind('\\') {
                    dirs.push(exe[..i].to_string());
                }
            }
            let inside = dirs.iter().any(|d| {
                let d = d.to_lowercase();
                !d.is_empty() && (d == dir || d.starts_with(&format!("{dir}\\")))
            });
            if inside && !found.iter().any(|a| a.name == name) {
                found.push(App { name, command });
            }
        });
    }
    (found.len() == 1).then(|| found.remove(0))
}

fn for_each_app(root: HKEY, flags: REG_SAM_FLAGS, mut f: impl FnMut(HKEY)) {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(KEY), 0, KEY_READ | flags, &mut key).is_err() {
            return;
        }
        let mut name = [0u16; 256];
        for i in 0.. {
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, i, PWSTR(name.as_mut_ptr()), &mut len, None, PWSTR::null(), None, None).is_err() {
                break;
            }
            let mut sub = HKEY::default();
            let sub_name = PCWSTR(name.as_ptr());
            if RegOpenKeyExW(key, sub_name, 0, KEY_READ | flags, &mut sub).is_ok() {
                f(sub);
                let _ = RegCloseKey(sub);
            }
        }
        let _ = RegCloseKey(key);
    }
}

/// Splits `"C:\x\unins000.exe" /SILENT` or `C:\x\uninstall.exe --foo` into (exe, args).
pub fn split_command(cmd: &str) -> (String, String) {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return (rest[..end].to_string(), rest[end + 1..].trim().to_string());
    }
    if let Some(i) = cmd.to_lowercase().find(".exe") {
        return (cmd[..i + 4].to_string(), cmd[i + 4..].trim().to_string());
    }
    match cmd.split_once(' ') {
        Some((a, b)) => (a.to_string(), b.trim().to_string()),
        None => (cmd.to_string(), String::new()),
    }
}

/// ShellExecute handles the UAC prompt if needed.
pub fn launch(app: &App) -> bool {
    let (exe, args) = split_command(&app.command);
    let r = unsafe {
        ShellExecuteW(None, PCWSTR::null(), &HSTRING::from(exe), &HSTRING::from(args), PCWSTR::null(), SW_SHOWNORMAL)
    };
    r.0 as usize > 32
}

#[cfg(test)]
mod tests {
    use super::split_command;
    #[test]
    fn split() {
        assert_eq!(split_command(r#""C:\A B\unins000.exe" /S"#), (r"C:\A B\unins000.exe".into(), "/S".into()));
        assert_eq!(split_command(r"C:\Prog\Uninstall.exe --x"), (r"C:\Prog\Uninstall.exe".into(), "--x".into()));
        assert_eq!(split_command("MsiExec.exe /X{ABC}"), ("MsiExec.exe".into(), "/X{ABC}".into()));
    }
}
