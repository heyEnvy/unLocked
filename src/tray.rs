//! Tray icon and the watcher for Explorer's "File In Use" dialog.

use std::cell::RefCell;

use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::dialog::{self, DIALOG_CLASS};
use crate::eject;
use crate::util::{self, APP};

pub const TRAY_CLASS: PCWSTR = w!("UnlockedTray");
/// sent by `--eject` on success, wParam is the drive letter
pub const WM_EJECTED: u32 = WM_APP + 2;
const WM_TRAYICON: u32 = WM_APP + 1;
const TIMER_WATCH: usize = 1;

const ID_MENU: u32 = 2;
const ID_STARTUP: u32 = 3;
const ID_ADMIN: u32 = 4;
const ID_PORTS: u32 = 5;
const ID_EXIT: u32 = 9;
const ID_DRIVE: u32 = 100;

const MENU_KEYS: [&str; 2] =
    [r"Software\Classes\AllFilesystemObjects\shell\unLocked", r"Software\Classes\Drive\shell\unLocked"];
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

thread_local! {
    /// (hwnd, already reported)
    static WATCHED: RefCell<Vec<(isize, bool)>> = const { RefCell::new(Vec::new()) };
    static TRAY: RefCell<HWND> = RefCell::new(HWND::default());
}

pub fn run() {
    unsafe {
        let mutex = CreateMutexW(None, true, w!("Local\\unLocked.Tray"));
        if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc =
            WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: TRAY_CLASS, ..Default::default() };
        RegisterClassW(&wc);
        // not message-only, the menu needs a real window to take focus
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            TRAY_CLASS,
            w!("unLocked"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        ) else {
            return;
        };
        TRAY.with(|t| *t.borrow_mut() = hwnd);
        // UIPI drops these when we're elevated
        let taskbar_created = *TASKBAR_CREATED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated")));
        for m in [WM_TRAYICON, WM_EJECTED, taskbar_created] {
            let _ = ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None);
        }
        add_icon(hwnd);

        // exe may have moved
        if menu_enabled() {
            set_menu(true);
        }

        // listen for the window appearing, then poll its title while it exists
        // (name-change events fire way too often)
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(on_show),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let mut existing = HWND::default();
        while let Ok(h) = FindWindowExW(HWND::default(), existing, &HSTRING::from(DIALOG_CLASS), PCWSTR::null()) {
            watch(h);
            existing = h;
        }

        trim();
        let mut m = MSG::default();
        while GetMessageW(&mut m, HWND::default(), 0, 0).into() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        remove_icon(hwnd);
    }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

fn copy(dst: &mut [u16], s: &str) {
    let max = dst.len() - 1;
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().take(max)) {
        *d = c;
    }
}

fn add_icon(hwnd: HWND) {
    let mut nid = icon_data(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = util::padlock_icon(unsafe { GetSystemMetrics(SM_CXSMICON) } as u32);
    let tip = if util::is_elevated() { "unLocked (admin)" } else { "unLocked" };
    copy(&mut nid.szTip, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_icon(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
    }
}

fn notify(hwnd: HWND, title: &str, text: &str) {
    let mut nid = icon_data(hwnd);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    copy(&mut nid.szInfoTitle, title);
    copy(&mut nid.szInfo, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn trim() {
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

unsafe extern "system" fn on_show(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    let mut class = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    if String::from_utf16_lossy(&class[..n]) == DIALOG_CLASS {
        watch(hwnd);
    }
}

fn watch(hwnd: HWND) {
    let added = WATCHED.with(|w| {
        let mut w = w.borrow_mut();
        let id = hwnd.0 as isize;
        if w.iter().any(|x| x.0 == id) {
            false
        } else {
            w.push((id, false));
            true
        }
    });
    if added {
        let tray = TRAY.with(|t| *t.borrow());
        unsafe { SetTimer(tray, TIMER_WATCH, 300, None) };
        check_watched(tray);
    }
}

fn check_watched(tray: HWND) {
    let mut fire = Vec::new();
    let empty = WATCHED.with(|w| {
        let mut w = w.borrow_mut();
        w.retain_mut(|(id, reported)| {
            let h = HWND(*id as *mut _);
            if !unsafe { IsWindow(h) }.as_bool() {
                return false;
            }
            let in_use = unsafe { IsWindowVisible(h) }.as_bool() && dialog::is_in_use_title(&dialog::window_title(h));
            if in_use && !*reported {
                fire.push(*id);
            }
            // re-arm when it goes back to copying
            *reported = in_use;
            true
        });
        w.is_empty()
    });
    if empty {
        unsafe {
            let _ = KillTimer(tray, TIMER_WATCH);
        }
    }
    for id in fire {
        util::relaunch(&["--dialog".into(), id.to_string()], false);
    }
}

fn menu_enabled() -> bool {
    util::reg_get_str(HKEY_CURRENT_USER, &format!(r"{}\command", MENU_KEYS[0]), "", Default::default()).is_some()
}

fn set_menu(on: bool) {
    let exe = util::exe_path();
    for key in MENU_KEYS {
        if on {
            util::reg_set_str(key, None, "What's locking this?");
            util::reg_set_str(key, Some("Icon"), "shell32.dll,47");
            util::reg_set_str(&format!(r"{key}\command"), None, &format!("{} \"%1\"", util::quote(&exe)));
        } else {
            util::reg_delete_tree(key);
        }
    }
}

fn startup_enabled() -> bool {
    util::reg_get_str(HKEY_CURRENT_USER, RUN_KEY, APP, Default::default()).is_some()
}

fn set_startup(on: bool) {
    if on {
        util::reg_set_str(RUN_KEY, Some(APP), &util::quote(&util::exe_path()));
    } else {
        util::reg_delete_value(RUN_KEY, APP);
    }
}

use windows::Win32::System::Registry::HKEY_CURRENT_USER;

fn show_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        let drives_menu = CreatePopupMenu().unwrap_or_default();
        let drives = eject::drives();
        if drives.is_empty() {
            let _ = AppendMenuW(drives_menu, MF_GRAYED, 0, w!("No USB or removable drives"));
        }
        for (i, d) in drives.iter().enumerate() {
            let _ =
                AppendMenuW(drives_menu, MF_STRING, (ID_DRIVE + i as u32) as usize, &HSTRING::from(d.label.as_str()));
        }
        let _ = AppendMenuW(menu, MF_POPUP, drives_menu.0 as usize, w!("Eject drive"));
        let _ = AppendMenuW(menu, MF_STRING, ID_PORTS as usize, w!("Ports in use..."));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(
            menu,
            MF_STRING | check(menu_enabled()),
            ID_MENU as usize,
            w!("Add \"What's locking this?\" to right-click menu"),
        );
        let _ = AppendMenuW(menu, MF_STRING | check(startup_enabled()), ID_STARTUP as usize, w!("Start with Windows"));
        if !util::is_elevated() {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                ID_ADMIN as usize,
                w!("Restart as administrator (sees admin apps' locks)"),
            );
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_EXIT as usize, w!("Exit"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd =
            TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, None).0 as u32;
        let _ = DestroyMenu(menu);
        trim();
        match cmd {
            ID_MENU => set_menu(!menu_enabled()),
            ID_PORTS => {
                util::relaunch(&["--port".into()], false);
            }
            ID_STARTUP => set_startup(!startup_enabled()),
            ID_ADMIN => {
                // new copy waits for us to exit (single-instance mutex)
                remove_icon(hwnd);
                if util::relaunch(&["--tray-after".into(), std::process::id().to_string()], true) {
                    PostQuitMessage(0);
                } else {
                    add_icon(hwnd);
                }
            }
            ID_EXIT => PostQuitMessage(0),
            c if c >= ID_DRIVE => {
                if let Some(d) = drives.get((c - ID_DRIVE) as usize) {
                    util::relaunch(&["--eject".into(), d.letter.to_string()], false);
                }
            }
            _ => {}
        }
    }
}

static TASKBAR_CREATED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

unsafe extern "system" fn wndproc(hwnd: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let taskbar_created = *TASKBAR_CREATED.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    unsafe {
        match m {
            WM_TRAYICON => {
                let ev = (lp.0 & 0xFFFF) as u32;
                if ev == WM_LBUTTONUP || ev == WM_RBUTTONUP {
                    show_menu(hwnd);
                }
            }
            WM_TIMER if wp.0 == TIMER_WATCH => check_watched(hwnd),
            WM_EJECTED => {
                let letter = char::from_u32(wp.0 as u32).unwrap_or('?');
                notify(hwnd, "Safe to remove", &format!("{letter}: can be unplugged now."));
            }
            _ if m == taskbar_created => add_icon(hwnd),
            _ => return DefWindowProcW(hwnd, m, wp, lp),
        }
        LRESULT(0)
    }
}
