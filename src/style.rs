//! The Desktop+ look: its dark palette, its font and the accent color it shares.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};
use std::sync::atomic::{AtomicU32, Ordering};

pub const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

pub const BG: u32 = rgb(0x0e, 0x0e, 0x10);
pub const ROW: u32 = rgb(0x1c, 0x1c, 0x1f);
pub const HAIRLINE: u32 = rgb(0x2c, 0x2c, 0x31);
pub const SELECTED: u32 = rgb(0x3f, 0x3f, 0x46);
pub const TEXT: u32 = rgb(0xf2, 0xf2, 0xf4);
pub const DIM: u32 = rgb(0xa3, 0xa3, 0xab);

const DEFAULT_ACCENT: u32 = rgb(0x5c, 0xb8, 0xff);

/// The accent Desktop+ is using right now, read from the one line it keeps for companion apps.
pub fn accent() -> u32 {
    let path = std::env::var_os("APPDATA").map(|dir| std::path::Path::new(&dir).join("DesktopPlus").join("accent.txt"));
    let text = path.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let hex = text.trim().trim_start_matches('#');
    match u32::from_str_radix(hex, 16) {
        Ok(v) if hex.len() == 6 => rgb(v >> 16 & 0xff, v >> 8 & 0xff, v & 0xff),
        _ => DEFAULT_ACCENT,
    }
}

const FONT_FILES: [&[u8]; 2] =
    [include_bytes!("../assets/fonts/Poppins-Regular.ttf"), include_bytes!("../assets/fonts/Poppins-SemiBold.ttf")];

/// Loads Poppins for this process only. It goes away when the process ends.
pub fn load_fonts() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for f in FONT_FILES {
            let mut n = 0u32;
            unsafe { AddFontMemResourceEx(f.as_ptr() as *const _, f.len() as u32, None, &mut n) };
        }
    });
}

/// A Poppins font `px` pixels tall. The SemiBold file is its own family to GDI.
pub fn font(px: i32, semibold: bool) -> HFONT {
    load_fonts();
    let face = if semibold { w!("Poppins SemiBold") } else { w!("Poppins") };
    unsafe { CreateFontW(-px, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face) }
}

/// Dark title bar and rounded corners that match the window body.
pub fn frame(hwnd: HWND) {
    unsafe {
        let set = |attr: DWMWINDOWATTRIBUTE, value: u32| {
            let _ = DwmSetWindowAttribute(hwnd, attr, &value as *const _ as *const _, 4);
        };
        set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        set(DWMWA_CAPTION_COLOR, BG);
        set(DWMWA_TEXT_COLOR, TEXT);
        set(DWMWA_BORDER_COLOR, HAIRLINE);
        set(DWMWA_WINDOW_CORNER_PREFERENCE, 2);
    }
}

/// Dark scrollbars and header for a list or other common control.
pub fn dark_control(hwnd: HWND, theme: PCWSTR) {
    unsafe {
        let _ = SetWindowTheme(hwnd, theme, PCWSTR::null());
    }
}

pub fn fill(dc: HDC, r: &RECT, color: u32, radius: i32) {
    unsafe {
        let brush = CreateSolidBrush(COLORREF(color));
        let pen = CreatePen(PS_SOLID, 1, COLORREF(color));
        let (ob, op) = (SelectObject(dc, brush), SelectObject(dc, pen));
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        let _ = DeleteObject(brush);
        let _ = DeleteObject(pen);
    }
}

pub fn outline(dc: HDC, r: &RECT, color: u32, radius: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, COLORREF(color));
        let (ob, op) = (SelectObject(dc, GetStockObject(NULL_BRUSH)), SelectObject(dc, pen));
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        let _ = DeleteObject(pen);
    }
}

static ACCENT: AtomicU32 = AtomicU32::new(DEFAULT_ACCENT);

/// Reads the shared accent once for this window.
pub fn init() {
    ACCENT.store(accent(), Ordering::Relaxed);
}

/// Lets an owner-drawn button know when the mouse is over it.
pub fn hover_button(button: HWND) {
    unsafe extern "system" fn proc(hwnd: HWND, m: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
        unsafe {
            match m {
                WM_MOUSEMOVE if GetPropW(hwnd, w!("dp_hot")).0.is_null() => {
                    let _ = SetPropW(hwnd, w!("dp_hot"), HANDLE(1 as *mut _));
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut track);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                WM_MOUSELEAVE | WM_NCDESTROY => {
                    let _ = RemovePropW(hwnd, w!("dp_hot"));
                    let _ = InvalidateRect(hwnd, None, false);
                }
                _ => {}
            }
            DefSubclassProc(hwnd, m, wp, lp)
        }
    }
    unsafe {
        let _ = SetWindowSubclass(button, Some(proc), 1, 0);
    }
}

/// Draws a push button as a rounded dark pill that lights up under the mouse.
pub fn draw_button(dis: &DRAWITEMSTRUCT) {
    unsafe {
        let dc = dis.hDC;
        let r = dis.rcItem;
        let hot = !GetPropW(dis.hwndItem, w!("dp_hot")).0.is_null();
        let pressed = dis.itemState.0 & ODS_SELECTED.0 != 0;
        let disabled = dis.itemState.0 & ODS_DISABLED.0 != 0;
        let focus = dis.itemState.0 & ODS_FOCUS.0 != 0;
        let accent = ACCENT.load(Ordering::Relaxed);

        let back = CreateSolidBrush(COLORREF(BG));
        FillRect(dc, &r, back);
        let _ = DeleteObject(back);
        let pill = RECT { left: r.left + 1, top: r.top + 1, right: r.right - 1, bottom: r.bottom - 1 };
        let radius = (r.bottom - r.top) / 2;
        let face = if disabled {
            ROW
        } else if pressed {
            BG
        } else if hot {
            SELECTED
        } else {
            ROW
        };
        fill(dc, &pill, face, radius);
        outline(dc, &pill, if (hot || focus) && !disabled { accent } else { HAIRLINE }, radius);

        let mut text = [0u16; 64];
        let len = GetWindowTextW(dis.hwndItem, &mut text) as usize;
        let font = HFONT(SendMessageW(dis.hwndItem, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _);
        let old = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(if disabled { DIM } else { TEXT }));
        let mut area = pill;
        DrawTextW(dc, &mut text[..len], &mut area, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

/// Draws a list's column headers in the dark palette. The themed header keeps dim gray text no matter what colors are set.
pub fn dark_header(list: HWND) {
    unsafe extern "system" fn proc(hwnd: HWND, m: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
        unsafe {
            if m == WM_NOTIFY {
                let nm = &*(lp.0 as *const NMHDR);
                let header = HWND(SendMessageW(hwnd, LVM_GETHEADER, WPARAM(0), LPARAM(0)).0 as *mut _);
                if nm.hwndFrom == header && nm.code == NM_CUSTOMDRAW {
                    let draw = &*(lp.0 as *const NMCUSTOMDRAW);
                    return match draw.dwDrawStage {
                        CDDS_PREPAINT => LRESULT(CDRF_NOTIFYITEMDRAW as isize),
                        CDDS_ITEMPREPAINT => {
                            let mut text = [0u16; 64];
                            let mut item = HDITEMW { mask: HDI_TEXT, pszText: PWSTR(text.as_mut_ptr()), cchTextMax: 64, ..Default::default() };
                            SendMessageW(header, HDM_GETITEMW, WPARAM(draw.dwItemSpec), LPARAM(&mut item as *mut _ as isize));
                            let len = text.iter().position(|&c| c == 0).unwrap_or(0);
                            let dc = draw.hdc;
                            let mut r = draw.rc;
                            fill(dc, &RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }, ROW, 0);
                            let line = RECT { left: r.right - 1, top: r.top + 4, right: r.right, bottom: r.bottom - 4 };
                            fill(dc, &line, HAIRLINE, 0);
                            let old = SelectObject(dc, HFONT(SendMessageW(header, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _));
                            SetBkMode(dc, TRANSPARENT);
                            SetTextColor(dc, COLORREF(DIM));
                            r.left += 8;
                            DrawTextW(dc, &mut text[..len], &mut r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                            SelectObject(dc, old);
                            LRESULT(CDRF_SKIPDEFAULT as isize)
                        }
                        _ => LRESULT(CDRF_DODEFAULT as isize),
                    };
                }
            }
            DefSubclassProc(hwnd, m, wp, lp)
        }
    }
    unsafe {
        let _ = SetWindowSubclass(list, Some(proc), 2, 0);
    }
}

/// Turns this process's menus dark, like Desktop+. Uses the uxtheme entries Windows 10 and 11 keep at ordinals 135 and 136; if they are missing, the menus stay light.
pub fn dark_menus() {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{PCSTR, w};
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(set) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
            let set: extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            set(2); // ForceDark
        }
        if let Some(flush) = GetProcAddress(ux, PCSTR(136 as *const u8)) {
            let flush: extern "system" fn() = std::mem::transmute(flush);
            flush();
        }
    }
}
