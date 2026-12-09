//! Results window.

use std::cell::RefCell;
use std::collections::BTreeSet;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForMultipleObjects};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::{IShellWindows, IWebBrowserApp, PathCompactPathW, PathCreateFromUrlW, ShellWindows};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, VARIANT, w};

use crate::scan::{self, Hit, Kind, ScanResult, Target};
use crate::style;
use crate::uninstall::{self, App};
use crate::util::{self, error, info, msg};

const SS_NOPREFIX: u32 = 0x80;
const SS_PATHELLIPSIS: u32 = 0x8000;
const WM_SCANNED: u32 = WM_APP + 1;
const TIMER_RESCAN: usize = 1;

const ID_CLOSE: i32 = 101;
const ID_END: i32 = 102;
const ID_RELEASE: i32 = 103;
const ID_REFRESH: i32 = 104;
const ID_ADMIN: i32 = 105;
const ID_REBOOT: i32 = 106;
const ID_UNINSTALL: i32 = 107;
const ID_EJECT: i32 = 108;

const BUTTONS: [(i32, &str); 8] = [
    (ID_CLOSE, "Close app"),
    (ID_END, "End process"),
    (ID_RELEASE, "Release handle"),
    (ID_UNINSTALL, "Uninstall…"),
    (ID_REBOOT, "Delete at reboot"),
    (ID_EJECT, "Eject"),
    (ID_ADMIN, "Run as admin"),
    (ID_REFRESH, "Refresh"),
];

pub struct Options {
    pub target: Target,
    /// Explorer's dialog, to sit next to
    pub near: Option<HWND>,
    /// shown above the summary (eject errors)
    pub note: Option<String>,
    pub eject: Option<char>,
    pub from_dialog: bool,
}

struct State {
    opts: Options,
    hits: Vec<Hit>,
    app: Option<App>,
    elevated: bool,
    header: HWND,
    list: HWND,
    status: HWND,
    buttons: Vec<(i32, HWND)>,
    font: HFONT,
    path_px: i32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Skips if already borrowed (re-entrant messages).
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

fn scale(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

pub fn run(opts: Options) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("UnlockedResults");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hIcon: util::padlock_icon(32),
            hIconSm: util::padlock_icon(16),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(COLORREF(style::BG)),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        // launched from the background we can't take focus, topmost keeps us above the dialog
        let ex = if opts.from_dialog { WS_EX_CONTROLPARENT | WS_EX_TOPMOST } else { WS_EX_CONTROLPARENT };
        let Ok(hwnd) = CreateWindowExW(
            ex,
            class,
            &HSTRING::from(match opts.target {
                Target::Port(Some(_)) => format!("{} - what's using this port?", util::APP),
                Target::Port(None) => format!("{} - ports in use", util::APP),
                _ => format!("{} - what's locking this?", util::APP),
            }),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            100,
            100,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        ) else {
            return;
        };
        style::init();
        style::frame(hwnd);
        let dpi = GetDpiForWindow(hwnd);

        let child = |class: PCWSTR, text: &str, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE, id: i32| {
            CreateWindowExW(
                ex,
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                10,
                10,
                hwnd,
                HMENU(id as isize as *mut _),
                hinst,
                None,
            )
            .unwrap_or_default()
        };
        let header = child(w!("STATIC"), "", WINDOW_STYLE(SS_PATHELLIPSIS | SS_NOPREFIX), WINDOW_EX_STYLE(0), 0);
        let list = child(
            WC_LISTVIEWW,
            "",
            WS_TABSTOP | WINDOW_STYLE(LVS_REPORT | LVS_SHOWSELALWAYS | LVS_OWNERDATA),
            WINDOW_EX_STYLE(0),
            100,
        );
        let status = child(w!("STATIC"), "", WINDOW_STYLE(SS_NOPREFIX), WINDOW_EX_STYLE(0), 0);
        let buttons: Vec<(i32, HWND)> = BUTTONS
            .iter()
            .map(|&(id, text)| {
                let button = child(w!("BUTTON"), text, WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32), WINDOW_EX_STYLE(0), id);
                style::hover_button(button);
                (id, button)
            })
            .collect();

        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            WPARAM(0),
            LPARAM((LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize),
        );
        style::dark_control(list, w!(""));
        let columns = HWND(SendMessageW(list, LVM_GETHEADER, WPARAM(0), LPARAM(0)).0 as *mut _);
        style::dark_control(columns, w!("DarkMode_ItemsView"));
        style::dark_header(list);
        for (message, color) in [(LVM_SETBKCOLOR, style::BG), (LVM_SETTEXTBKCOLOR, style::BG), (LVM_SETTEXTCOLOR, style::TEXT)] {
            SendMessageW(list, message, WPARAM(0), LPARAM(color as isize));
        }
        for (i, (name, width)) in
            [("Process", 150), ("PID", 60), ("Holds it as", 120), ("Path", 460)].iter().enumerate()
        {
            let text = util::wide(name);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: scale(*width, dpi),
                pszText: PWSTR(text.as_ptr() as *mut _),
                ..Default::default()
            };
            SendMessageW(list, LVM_INSERTCOLUMNW, WPARAM(i), LPARAM(&col as *const _ as isize));
        }
        let header_text = match &opts.target {
            Target::Path { dos, .. } => format!("What's locking:  {dos}"),
            Target::Name { .. } => {
                format!("What's locking:  {}   (name from Explorer's dialog)", opts.target.describe())
            }
            Target::Port(Some(p)) => format!("What's using port {p}"),
            Target::Port(None) => "Ports in use: TCP ports open for connections, and UDP ports".into(),
        };
        SetWindowTextW(header, &HSTRING::from(header_text)).ok();

        let near = opts.near;
        let font = make_font(dpi);
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                opts,
                hits: Vec::new(),
                app: None,
                elevated: util::is_elevated(),
                header,
                list,
                status,
                buttons,
                font,
                path_px: 400,
            })
        });
        apply_font(hwnd, font);
        place(hwnd, near, dpi);
        ShowWindow(hwnd, SW_SHOW).ok().ok();
        SetForegroundWindow(hwnd).ok().ok();
        SetFocus(list).ok();
        start_scan(hwnd);

        let mut m = MSG::default();
        while GetMessageW(&mut m, HWND::default(), 0, 0).into() {
            if !IsDialogMessageW(hwnd, &m).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}

fn make_font(dpi: u32) -> HFONT {
    style::font(scale(14, dpi), false)
}

fn apply_font(hwnd: HWND, font: HFONT) {
    unsafe extern "system" fn set(child: HWND, font: LPARAM) -> BOOL {
        unsafe { SendMessageW(child, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1)) };
        TRUE
    }
    unsafe {
        let _ = EnumChildWindows(hwnd, Some(set), LPARAM(font.0 as isize));
    }
}

/// Next to the dialog, or centered on the cursor's monitor.
fn place(hwnd: HWND, near: Option<HWND>, dpi: u32) {
    unsafe {
        let (w, h) = (scale(860, dpi), scale(380, dpi));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = match near {
            Some(n) => MonitorFromWindow(n, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST),
        };
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let (mut x, mut y) = (wa.left + (wa.right - wa.left - w) / 2, wa.top + (wa.bottom - wa.top - h) / 2);
        let mut r = RECT::default();
        if let Some(n) = near
            && GetWindowRect(n, &mut r).is_ok()
        {
            // right, else left
            x = if r.right + w <= wa.right {
                r.right
            } else if r.left - w >= wa.left {
                r.left - w
            } else {
                x
            };
            y = r.top;
        }
        x = x.clamp(wa.left, (wa.right - w).max(wa.left));
        y = y.clamp(wa.top, (wa.bottom - h).max(wa.top));
        let _ = SetWindowPos(hwnd, HWND::default(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn layout(hwnd: HWND) {
    let Some((header, list, status, buttons, font)) = with(|s| (s.header, s.list, s.status, s.buttons.clone(), s.font)) else {
        return;
    };
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (m, gap, bh, th) = (scale(12, dpi), scale(8, dpi), scale(28, dpi), scale(20, dpi));
        let width = rc.right - 2 * m;
        let by = rc.bottom - m - bh;
        let sy = by - gap - th;
        let _ = MoveWindow(header, m, m, width, th, true);
        let _ = MoveWindow(list, m, m + th + gap / 2, width, sy - gap - (m + th + gap / 2), true);
        let _ = MoveWindow(status, m, sy, width, th, true);
        let mut x = m;
        for (id, b) in buttons {
            if !IsWindowVisible(b).as_bool() {
                continue;
            }
            let label = BUTTONS.iter().find(|b| b.0 == id).map_or("", |b| b.1);
            let bw = text_width(hwnd, font, label) + scale(32, dpi);
            let bx = if id == ID_REFRESH { rc.right - m - bw } else { x };
            let _ = MoveWindow(b, bx, by, bw, bh, true);
            x += bw + gap;
        }
        let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
    }
    fit_paths();
}

/// Path column takes the leftover width.
/// Pixel width of a label in the window font, so buttons fit their text.
fn text_width(hwnd: HWND, font: HFONT, text: &str) -> i32 {
    unsafe {
        let dc = GetDC(hwnd);
        let old = SelectObject(dc, font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
        SelectObject(dc, old);
        ReleaseDC(hwnd, dc);
        size.cx
    }
}

fn fit_paths() {
    let Some(list) = with(|s| s.list) else { return };
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(list, &mut rc);
        let used: i32 = (0..3).map(|c| SendMessageW(list, LVM_GETCOLUMNWIDTH, WPARAM(c), LPARAM(0)).0 as i32).sum();
        let width = (rc.right - used).max(120);
        SendMessageW(list, LVM_SETCOLUMNWIDTH, WPARAM(3), LPARAM(width as isize));
        let _ = with(|s| s.path_px = width - 16);
        let _ = InvalidateRect(list, None, false);
    }
}

/// Paths get shortened in the middle so the file name stays visible.
fn cell_text(s: &State, row: usize, col: i32, out: &mut [u16]) {
    let Some(h) = s.hits.get(row) else { return };
    let text = match col {
        0 => h.process.clone(),
        1 => h.pid.to_string(),
        2 => match &h.kind {
            Kind::Handle(v) if v.len() > 1 => format!("open ×{}", v.len()),
            Kind::Handle(_) => "open".to_string(),
            Kind::Image => "running from here".to_string(),
            Kind::Module => "loaded DLL".to_string(),
            Kind::Port(p) => p.clone(),
        },
        _ => {
            let mut buf = [0u16; 260];
            for (d, c) in buf.iter_mut().zip(h.path.encode_utf16().take(259)) {
                *d = c;
            }
            unsafe {
                let hdc = GetDC(s.list);
                let old = SelectObject(hdc, s.font);
                let _ = PathCompactPathW(hdc, &mut buf, s.path_px.max(40) as u32);
                SelectObject(hdc, old);
                ReleaseDC(s.list, hdc);
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..end])
        }
    };
    if out.is_empty() {
        return;
    }
    let max = out.len() - 1;
    let mut n = 0;
    for (d, c) in out.iter_mut().zip(text.encode_utf16().take(max)) {
        *d = c;
        n += 1;
    }
    out[n] = 0;
}

fn start_scan(hwnd: HWND) {
    let Some(target) = with(|s| {
        unsafe {
            let _ = SetWindowTextW(s.status, w!("Scanning…"));
        }
        for &(id, b) in &s.buttons {
            if id != ID_REFRESH && id != ID_ADMIN {
                unsafe {
                    let _ = EnableWindow(b, false);
                }
            }
        }
        s.opts.target.clone()
    }) else {
        return;
    };
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = scan::scan(&target);
        let app = match &target {
            Target::Path { dos, is_dir: true, .. } => uninstall::find(dos),
            _ => None,
        };
        let payload = Box::into_raw(Box::new((result, app)));
        unsafe {
            if PostMessageW(HWND(hwnd_raw as *mut _), WM_SCANNED, WPARAM(0), LPARAM(payload as isize)).is_err() {
                drop(Box::from_raw(payload));
            }
        }
    });
}

fn show_results(hwnd: HWND, result: ScanResult, app: Option<App>) {
    let _ = with(|s| unsafe {
        s.hits = result.hits;
        s.app = app;
        // virtual list, rows come from LVN_GETDISPINFO
        SendMessageW(
            s.list,
            LVM_SETITEMSTATE,
            WPARAM(usize::MAX),
            LPARAM(&LVITEMW { stateMask: LVIS_SELECTED, ..Default::default() } as *const _ as isize),
        );
        SendMessageW(s.list, LVM_SETITEMCOUNT, WPARAM(s.hits.len()), LPARAM(0));

        let procs: BTreeSet<u32> = s.hits.iter().map(|h| h.pid).collect();
        let mut text = s.opts.note.clone().map(|n| format!("{n}  ")).unwrap_or_default();
        let port = matches!(s.opts.target, Target::Port(_));
        if port {
            let n = procs.len();
            text += &match (&s.opts.target, s.hits.is_empty()) {
                (Target::Port(Some(p)), true) => format!("Nothing is using port {p} right now."),
                (Target::Port(Some(_)), false) => {
                    format!("{n} {} using it.", if n == 1 { "app is" } else { "apps are" })
                }
                _ => format!("{} ports held by {n} apps. Select a row, then close the app or end it.", s.hits.len()),
            };
        } else if s.hits.is_empty() {
            text += "Nothing has it open right now.";
            if s.opts.from_dialog {
                text += " Click Try Again in the Windows dialog.";
            }
        } else {
            let n = procs.len();
            text += &format!(
                "{n} {} holding it · scanned in {} ms.",
                if n == 1 { "app is" } else { "apps are" },
                result.elapsed.as_millis()
            );
        }
        if let Some(a) = &s.app {
            text += &format!("  Installed here: {}.", a.name);
        }
        if !s.elevated && !port {
            text += "  Not admin: locks held by admin apps are hidden.";
        }
        let _ = SetWindowTextW(s.status, &HSTRING::from(text));

        let is_file = matches!(s.opts.target, Target::Path { is_dir: false, .. });
        let any = !s.hits.is_empty();
        let any_handle = s.hits.iter().any(|h| matches!(h.kind, Kind::Handle(_)));
        for &(id, b) in &s.buttons {
            let (visible, enabled) = match id {
                ID_CLOSE | ID_END => (true, any),
                ID_RELEASE => (!port, any_handle),
                // ports list every app without admin; ending an admin app still needs it
                ID_ADMIN => (!s.elevated, true),
                ID_REBOOT => (is_file, true),
                ID_UNINSTALL => (s.app.is_some(), true),
                ID_EJECT => (s.opts.eject.is_some(), true),
                _ => (true, true),
            };
            let _ = ShowWindow(b, if visible { SW_SHOW } else { SW_HIDE });
            let _ = EnableWindow(b, enabled);
        }
    });
    layout(hwnd);
}

/// Selected rows. With no selection, all rows if they're one process, otherwise nothing.
fn chosen() -> Vec<Hit> {
    with(|s| {
        let mut idx = Vec::new();
        let mut i = -1isize;
        loop {
            i = unsafe { SendMessageW(s.list, LVM_GETNEXTITEM, WPARAM(i as usize), LPARAM(LVNI_SELECTED as isize)) }.0;
            if i < 0 {
                break;
            }
            idx.push(i as usize);
        }
        let rows: Vec<&Hit> = if !idx.is_empty() {
            idx.iter().filter_map(|&i| s.hits.get(i)).collect()
        } else if s.hits.iter().all(|h| Some(h.pid) == s.hits.first().map(|f| f.pid)) {
            s.hits.iter().collect()
        } else {
            Vec::new()
        };
        rows.into_iter().cloned().collect()
    })
    .unwrap_or_default()
}

fn names(rows: &[Hit]) -> (Vec<u32>, String) {
    let mut pids: Vec<u32> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for h in rows {
        if !pids.contains(&h.pid) {
            pids.push(h.pid);
            names.push(format!("{} ({})", h.process, h.pid));
        }
    }
    (pids, names.join(", "))
}

/// WM_CLOSE on the desktop opens the shutdown dialog, so skip these.
const NEVER_CLOSE: [&str; 5] =
    ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd", "OperationStatusWindow"];

/// (hwnd, folder path) for each open Explorer window.
fn explorer_windows() -> Vec<(isize, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(sw) = CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL) else { return out };
        for i in 0..sw.Count().unwrap_or(0) {
            let Ok(app) = sw.Item(&VARIANT::from(i)).and_then(|d| d.cast::<IWebBrowserApp>()) else { continue };
            let (Ok(hwnd), Ok(url)) = (app.HWND(), app.LocationURL()) else { continue };
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            if PathCreateFromUrlW(&HSTRING::from(url.to_string()), PWSTR(buf.as_mut_ptr()), &mut len, 0).is_ok() {
                out.push((hwnd.0, String::from_utf16_lossy(&buf[..len as usize])));
            }
        }
    }
    out
}

/// Posts WM_CLOSE to each process's top-level windows. Returns pids that had none.
/// Explorer also owns the desktop and taskbar, so for it only the folder windows
/// showing the locked path get closed (and those can be in another explorer.exe).
fn close_windows(rows: &[Hit]) -> Vec<u32> {
    struct Ctx {
        pids: Vec<u32>,
        closed: Vec<u32>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let ctx = &mut *(lp.0 as *mut Ctx);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if !ctx.pids.contains(&pid)
                || !IsWindowVisible(hwnd).as_bool()
                || !GetWindow(hwnd, GW_OWNER).unwrap_or_default().is_invalid()
            {
                return TRUE;
            }
            let mut buf = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut buf) as usize;
            if !NEVER_CLOSE.contains(&String::from_utf16_lossy(&buf[..n]).as_str()) {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                ctx.closed.push(pid);
            }
        }
        TRUE
    }
    let is_explorer = |h: &Hit| h.process.eq_ignore_ascii_case("explorer.exe");
    let (all, _) = names(rows);
    let mut closed = Vec::new();

    let held: Vec<&str> = rows.iter().filter(|r| is_explorer(r)).map(|r| r.path.as_str()).collect();
    if !held.is_empty() {
        let windows: Vec<isize> = explorer_windows()
            .into_iter()
            .filter(|(_, p)| held.iter().any(|h| h.eq_ignore_ascii_case(p)))
            .map(|(h, _)| h)
            .collect();
        for &h in &windows {
            unsafe {
                let _ = PostMessageW(HWND(h as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if !windows.is_empty() {
            closed.extend(rows.iter().filter(|r| is_explorer(r)).map(|r| r.pid));
        }
    }

    let others: Vec<u32> = rows.iter().filter(|r| !is_explorer(r)).map(|r| r.pid).collect();
    if !others.is_empty() {
        let mut ctx = Ctx { pids: others, closed: Vec::new() };
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut ctx as *mut _ as isize));
        }
        closed.extend(ctx.closed);
    }
    all.into_iter().filter(|p| !closed.contains(p)).collect()
}

/// Returns the ones still running after `ms`.
fn wait_exit(pids: &[u32], ms: u32) -> Vec<u32> {
    let handles: Vec<(u32, HANDLE)> = pids
        .iter()
        .filter_map(|&p| unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, p) }.ok().map(|h| (p, h)))
        .take(64)
        .collect();
    let raw: Vec<HANDLE> = handles.iter().map(|h| h.1).collect();
    if !raw.is_empty() {
        unsafe { WaitForMultipleObjects(&raw, true, ms) };
    }
    let mut alive = Vec::new();
    for (p, h) in handles {
        if unsafe { WaitForMultipleObjects(&[h], true, 0) } == WAIT_TIMEOUT {
            alive.push(p);
        }
        unsafe {
            let _ = CloseHandle(h);
        }
    }
    alive
}

fn rescan_soon(hwnd: HWND, ms: u32) {
    unsafe { SetTimer(hwnd, TIMER_RESCAN, ms, None) };
}

fn on_command(hwnd: HWND, id: i32) {
    let hw = Some(hwnd);
    match id {
        ID_CLOSE | ID_END | ID_RELEASE if chosen().is_empty() => {
            info(hw, "Several apps are listed. Select the rows you want to act on first.");
        }
        ID_CLOSE => {
            let rows = chosen();
            let no_window = close_windows(&rows);
            if !no_window.is_empty() {
                let rows: Vec<_> = rows.into_iter().filter(|r| no_window.contains(&r.pid)).collect();
                info(hw, &format!("{} has no window to close.\n\nUse End process instead.", names(&rows).1));
            }
            rescan_soon(hwnd, 1500);
        }
        ID_END => {
            let (pids, list) = names(&chosen());
            if msg(
                hw,
                &format!("End {list}?\n\nAny unsaved work in it will be lost."),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) != IDYES.0
            {
                return;
            }
            let failed: Vec<u32> = pids.into_iter().filter(|&p| !scan::end_process(p)).collect();
            if !failed.is_empty() {
                error(
                    hw,
                    &format!("Couldn't end pid {failed:?}. It may need Run as admin, or be protected by Windows."),
                );
            }
            rescan_soon(hwnd, 300);
        }
        ID_RELEASE => {
            let rows: Vec<_> = chosen().into_iter().filter(|r| matches!(r.kind, Kind::Handle(_))).collect();
            let count: usize = rows.iter().map(|r| if let Kind::Handle(v) = &r.kind { v.len() } else { 0 }).sum();
            let text = format!(
                "Force-close {count} open handle(s) in {}?\n\nThe app isn't told its file was closed. It may crash or lose unsaved changes. Use Close app when you can.",
                names(&rows).1
            );
            if msg(hw, &text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES.0 {
                return;
            }
            let mut released = 0;
            for r in &rows {
                if let Kind::Handle(v) = &r.kind {
                    released += scan::release_handles(r.pid, v);
                }
            }
            if released < count {
                error(hw, &format!("Released {released} of {count}. The rest need Run as admin."));
            }
            rescan_soon(hwnd, 300);
        }
        ID_REFRESH => start_scan(hwnd),
        ID_ADMIN => {
            let args: Vec<String> = std::env::args().skip(1).collect();
            if util::relaunch(&args, true) {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
        ID_REBOOT => {
            let Some(path) = with(|s| s.opts.target.describe()) else { return };
            if msg(hw, &format!("Delete this file the next time Windows starts?\n\n{path}"), MB_YESNO | MB_ICONQUESTION)
                != IDYES.0
            {
                return;
            }
            if util::is_elevated() {
                delete_at_reboot(hw, &path);
            } else {
                util::relaunch(&["--delete-at-reboot".into(), path], true);
            }
        }
        ID_UNINSTALL => {
            let Some(app) = with(|s| s.app.clone()).flatten() else { return };
            let all: Vec<_> = with(|s| s.hits.clone()).unwrap_or_default();
            let (pids, list) = names(&all);
            let ask = if pids.is_empty() {
                format!("Run the uninstaller for {}?", app.name)
            } else {
                format!("Close {list}, then run the uninstaller for {}?", app.name)
            };
            if msg(hw, &ask, MB_YESNO | MB_ICONQUESTION) != IDYES.0 {
                return;
            }
            if !pids.is_empty() {
                close_windows(&all);
                let alive = wait_exit(&pids, 5000);
                if !alive.is_empty() {
                    let rows: Vec<_> = all.iter().filter(|r| alive.contains(&r.pid)).cloned().collect();
                    let text = format!("{} didn't close.\n\nEnd it? Unsaved work will be lost.", names(&rows).1);
                    if msg(hw, &text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES.0 {
                        alive.iter().for_each(|&p| {
                            scan::end_process(p);
                        });
                    }
                }
            }
            if uninstall::launch(&app) {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            } else {
                error(hw, &format!("Couldn't start the uninstaller:\n{}", app.command));
            }
        }
        ID_EJECT => {
            // eject from a fresh process so our own scan handles can't block it
            if let Some(Some(letter)) = with(|s| s.opts.eject) {
                util::relaunch(&["--eject".into(), letter.to_string()], false);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
        x if x == IDCANCEL.0 => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        _ => {}
    }
}

pub fn delete_at_reboot(hwnd: Option<HWND>, path: &str) {
    match unsafe { MoveFileExW(&HSTRING::from(path), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT) } {
        Ok(()) => info(hwnd, &format!("It will be deleted when Windows restarts:\n\n{path}")),
        Err(e) => error(hwnd, &format!("Couldn't schedule the delete: {}", e.message())),
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_SIZE => layout(hwnd),
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize = POINT { x: scale(640, dpi), y: scale(260, dpi) };
            }
            WM_DPICHANGED => {
                let font = make_font((wp.0 & 0xFFFF) as u32);
                if let Some(old) = with(|s| std::mem::replace(&mut s.font, font)) {
                    let _ = DeleteObject(old);
                }
                apply_font(hwnd, font);
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            WM_COMMAND => on_command(hwnd, (wp.0 & 0xFFFF) as i32),
            WM_NOTIFY if (*(lp.0 as *const NMHDR)).code == LVN_GETDISPINFOW => {
                let di = &mut *(lp.0 as *mut NMLVDISPINFOW);
                if di.item.mask.0 & LVIF_TEXT.0 != 0 && !di.item.pszText.is_null() && di.item.cchTextMax > 0 {
                    let out = std::slice::from_raw_parts_mut(di.item.pszText.0, di.item.cchTextMax as usize);
                    let (row, col) = (di.item.iItem as usize, di.item.iSubItem);
                    if with(|s| cell_text(s, row, col, out)).is_none() {
                        out[0] = 0;
                    }
                }
            }
            WM_SCANNED => {
                let payload = Box::from_raw(lp.0 as *mut (ScanResult, Option<App>));
                show_results(hwnd, payload.0, payload.1);
            }
            WM_TIMER if wp.0 == TIMER_RESCAN => {
                let _ = KillTimer(hwnd, TIMER_RESCAN);
                start_scan(hwnd);
            }
            WM_CTLCOLORSTATIC => {
                let dc = HDC(wp.0 as *mut _);
                let header = with(|s| s.header).is_some_and(|h| h.0 == lp.0 as *mut _);
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(if header { style::TEXT } else { style::DIM }));
                return LRESULT(GetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND) as isize);
            }
            WM_DRAWITEM => {
                style::draw_button(&*(lp.0 as *const DRAWITEMSTRUCT));
                return LRESULT(1);
            }
            WM_NOTIFY if (*(lp.0 as *const NMHDR)).code == NM_CUSTOMDRAW => {
                let draw = &mut *(lp.0 as *mut NMLVCUSTOMDRAW);
                if draw.nmcd.hdr.hwndFrom != with(|s| s.list).unwrap_or_default() {
                    return DefWindowProcW(hwnd, m, wp, lp);
                }
                return LRESULT(match draw.nmcd.dwDrawStage {
                    CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW,
                    CDDS_ITEMPREPAINT => {
                        // Drop the theme's selection color and paint ours.
                        let selected = SendMessageW(draw.nmcd.hdr.hwndFrom, LVM_GETITEMSTATE, WPARAM(draw.nmcd.dwItemSpec), LPARAM(LVIS_SELECTED.0 as isize)).0 as u32 & LVIS_SELECTED.0 != 0;
                        draw.nmcd.uItemState = NMCUSTOMDRAW_DRAW_STATE_FLAGS(draw.nmcd.uItemState.0 & !(CDIS_SELECTED.0 | CDIS_FOCUS.0));
                        draw.clrText = COLORREF(style::TEXT);
                        draw.clrTextBk = COLORREF(if selected { style::SELECTED } else { style::BG });
                        CDRF_NEWFONT
                    }
                    _ => CDRF_DODEFAULT,
                } as isize);
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(hwnd, m, wp, lp),
        }
        LRESULT(0)
    }
}
