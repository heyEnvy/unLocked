#![windows_subsystem = "windows"]
//! unlocked                  tray icon, watches for "File In Use"
//! unlocked <path>           results window
//! unlocked --dialog <hwnd>  results window for an Explorer dialog
//! unlocked --eject <letter> eject, or show what's blocking it
//! unlocked --list <path>    print holders to stdout
//! unlocked --port [n]       results window for one port, or all ports in use
//! unlocked --list-ports [n] print port owners to stdout
//!
//! Scans run in their own process so the tray stays small and nothing
//! the scan opened can keep the file locked.

mod dialog;
mod eject;
mod ports;
mod scan;
mod style;
mod tray;
mod ui;
mod uninstall;
mod util;

use scan::{Kind, Target};
use ui::Options;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
use windows::core::PCWSTR;

fn main() {
    style::dark_menus();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if util::is_elevated() {
        util::enable_debug_privilege();
    }
    let arg = |i: usize| args.get(i).map(|s| clean(s)).unwrap_or_default();
    match args.first().map(String::as_str) {
        None => tray::run(),
        Some("--tray-after") => {
            // elevated restart: wait for the old tray to go away first
            if let Ok(pid) = arg(1).parse::<u32>() {
                unsafe {
                    if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                        WaitForSingleObject(h, 5000);
                        let _ = CloseHandle(h);
                    }
                }
            }
            tray::run();
        }
        Some("--list") => list(&arg(1)),
        Some("--list-ports") => print_hits(&scan::scan(&Target::Port(arg(1).parse().ok()))),
        Some("--port") => {
            let target = Target::Port(arg(1).parse().ok());
            ui::run(Options { target, near: None, note: None, eject: None, from_dialog: false });
        }
        Some("--dialog") => {
            let hwnd = HWND(arg(1).parse::<isize>().unwrap_or(0) as *mut _);
            // dialog may already be gone
            if let Some(item) = dialog::read(hwnd) {
                let target = Target::Name {
                    name: item.name.encode_utf16().collect(),
                    hint: item.hint.map(|h| h.encode_utf16().collect()),
                    folder: item.folder,
                };
                ui::run(Options { target, near: Some(hwnd), note: None, eject: None, from_dialog: true });
            }
        }
        Some("--eject") => {
            let Some(letter) = arg(1).chars().next().map(|c| c.to_ascii_uppercase()) else { return };
            match eject::eject(letter) {
                Ok(()) => unsafe {
                    match FindWindowW(tray::TRAY_CLASS, PCWSTR::null()) {
                        Ok(tray) => {
                            let _ = PostMessageW(tray, tray::WM_EJECTED, WPARAM(letter as usize), LPARAM(0));
                        }
                        Err(_) => util::info(None, &format!("Safe to remove {letter}:")),
                    }
                },
                Err(why) => open_path(&format!("{letter}:\\"), Some(format!("Couldn't eject {letter}: ({why})."))),
            }
        }
        Some("--delete-at-reboot") => ui::delete_at_reboot(None, &arg(1)),
        Some(_) => open_path(&arg(0), None),
    }
}

fn open_path(path: &str, note: Option<String>) {
    match Target::from_path(path) {
        Ok(target) => {
            let eject = drive_root(path).filter(|&c| eject::is_ejectable(c));
            ui::run(Options { target, near: None, note, eject, from_dialog: false });
        }
        Err(e) => util::error(None, &e),
    }
}

/// `E:\` or `E:` -> Some('E')
fn drive_root(path: &str) -> Option<char> {
    let p = path.trim_end_matches('\\');
    let mut c = p.chars();
    match (c.next(), c.next(), c.next()) {
        (Some(l), Some(':'), None) if l.is_ascii_alphabetic() => Some(l.to_ascii_uppercase()),
        _ => None,
    }
}

/// Explorer passes `"E:\"` which argv parsing turns into `E:"`, and a bare `E:`
/// means the current dir on E:, so put the backslash back.
fn clean(p: &str) -> String {
    let p = p.trim().trim_end_matches('"').trim_end();
    if drive_root(p).is_some() { format!("{}\\", p.trim_end_matches('\\')) } else { p.to_string() }
}

fn list(path: &str) {
    let t = match Target::from_path(path) {
        Ok(t) => t,
        Err(e) => return println!("error: {e}"),
    };
    print_hits(&scan::scan(&t));
}

fn print_hits(r: &scan::ScanResult) {
    for h in &r.hits {
        let kind = match &h.kind {
            Kind::Handle(v) => format!("handle x{}", v.len()),
            Kind::Image => "exe".into(),
            Kind::Module => "dll".into(),
            Kind::Port(p) => p.clone(),
        };
        println!("{}\t{}\t{}\t{}", h.process, h.pid, kind, h.path);
    }
    println!("# {} hits in {} ms (elevated: {})", r.hits.len(), r.elapsed.as_millis(), util::is_elevated());
}
