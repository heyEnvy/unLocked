use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LUID};
use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MESSAGEBOX_STYLE, MessageBoxW, SW_SHOWNORMAL,
};
use windows::core::{HSTRING, PCWSTR, w};

pub const APP: &str = "unLocked";

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Case-insensitive, like the file system compares.
pub fn eq_ic(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len() && unsafe { CompareStringOrdinal(a, b, true) } == CSTR_EQUAL
}

pub fn exe_path() -> String {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Quotes an argument, doubling trailing backslashes.
pub fn quote(arg: &str) -> String {
    let trailing = arg.len() - arg.trim_end_matches('\\').len();
    format!("\"{}{}\"", arg, "\\".repeat(trailing))
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut el = TOKEN_ELEVATION::default();
        let mut len = 0;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            Some(&mut el as *mut _ as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        ok && el.TokenIsElevated != 0
    }
}

pub fn enable_debug_privilege() {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut tok).is_err() {
            return;
        }
        let mut luid = LUID::default();
        if LookupPrivilegeValueW(None, w!("SeDebugPrivilege"), &mut luid).is_ok() {
            let mut tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
            tp.Privileges[0].Luid = luid;
            tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            let _ = AdjustTokenPrivileges(tok, false, Some(&tp), 0, None, None);
        }
        let _ = CloseHandle(tok);
    }
}

/// (\Device\HarddiskVolumeN, C:) for each drive letter
pub fn dos_device_map() -> Vec<(Vec<u16>, String)> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let drive = format!("{}:", (b'A' + i as u8) as char);
        let mut buf = [0u16; 512];
        let n = unsafe { QueryDosDeviceW(&HSTRING::from(drive.as_str()), Some(&mut buf)) } as usize;
        if n > 0 {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(n);
            out.push((buf[..len].to_vec(), drive));
        }
    }
    out
}

pub fn nt_to_dos(nt: &[u16], map: &[(Vec<u16>, String)]) -> String {
    for (dev, drive) in map {
        if nt.len() >= dev.len()
            && eq_ic(&nt[..dev.len()], dev)
            && (nt.len() == dev.len() || nt[dev.len()] == b'\\' as u16)
        {
            let rest = String::from_utf16_lossy(&nt[dev.len()..]);
            return if rest.is_empty() { format!("{drive}\\") } else { format!("{drive}{rest}") };
        }
    }
    let s = String::from_utf16_lossy(nt);
    match s.strip_prefix("\\Device\\Mup\\") {
        Some(unc) => format!("\\\\{unc}"),
        None => s,
    }
}

/// Padlock from shell32.dll.
pub fn padlock_icon(size: u32) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    let mut icon = Default::default();
    unsafe {
        let _ = windows::Win32::UI::Shell::SHDefExtractIconW(w!("shell32.dll"), 47, 0, Some(&mut icon), None, size);
    }
    icon
}

pub fn msg(hwnd: Option<HWND>, text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    unsafe { MessageBoxW(hwnd.unwrap_or_default(), &HSTRING::from(text), &HSTRING::from(APP), style).0 }
}
pub fn info(hwnd: Option<HWND>, text: &str) {
    msg(hwnd, text, MB_OK | MB_ICONINFORMATION);
}
pub fn error(hwnd: Option<HWND>, text: &str) {
    msg(hwnd, text, MB_OK | MB_ICONERROR);
}

pub fn relaunch(args: &[String], elevate: bool) -> bool {
    let params: Vec<String> = args.iter().map(|a| quote(a)).collect();
    let verb = if elevate { w!("runas") } else { PCWSTR::null() };
    let r = unsafe {
        ShellExecuteW(
            None,
            verb,
            &HSTRING::from(exe_path()),
            &HSTRING::from(params.join(" ")),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    r.0 as usize > 32
}

pub fn reg_get_str(root: HKEY, sub: &str, name: &str, flags: REG_SAM_FLAGS) -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(sub), 0, KEY_READ | flags, &mut key).is_err() {
            return None;
        }
        let r = reg_value(key, name);
        let _ = RegCloseKey(key);
        r
    }
}

pub fn reg_value(key: HKEY, name: &str) -> Option<String> {
    unsafe {
        let name = HSTRING::from(name);
        let mut len = 0u32;
        if RegGetValueW(key, None, &name, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, None, Some(&mut len)).is_err() {
            return None;
        }
        let mut buf = vec![0u16; len as usize / 2 + 1];
        len = (buf.len() * 2) as u32;
        RegGetValueW(
            key,
            None,
            &name,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
        .ok()
        .ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

pub fn reg_set_str(sub: &str, name: Option<&str>, value: &str) -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(sub),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .is_err()
        {
            return false;
        }
        let data = wide(value);
        let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
        let name = name.map(HSTRING::from).unwrap_or_default();
        let ok = RegSetValueExW(key, &name, 0, REG_SZ, Some(bytes)).is_ok();
        let _ = RegCloseKey(key);
        ok
    }
}

pub fn reg_delete_tree(sub: &str) {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(sub));
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(sub));
    }
}

pub fn reg_delete_value(sub: &str, name: &str) {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(sub), 0, KEY_SET_VALUE, &mut key).is_ok() {
            let _ = RegDeleteValueW(key, &HSTRING::from(name));
            let _ = RegCloseKey(key);
        }
    }
}
