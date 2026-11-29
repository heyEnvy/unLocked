//! Reads the locked item's name from Explorer's "File In Use" dialog.
//! The dialog is DirectUI, so the text is only reachable through UI Automation:
//!   eltItemName: the item's name
//!   eltTile1:    "Recycling 1 item from <folder> - Interrupted ..."

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Descendants};
use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

pub const DIALOG_CLASS: &str = "OperationStatusWindow";

pub fn is_in_use_title(title: &str) -> bool {
    title == "File In Use" || title == "Folder In Use"
}

pub fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

pub struct DialogItem {
    pub name: String,
    /// Parent folder name, when the dialog's progress line shows it.
    pub hint: Option<String>,
    pub folder: bool,
}

pub fn read(hwnd: HWND) -> Option<DialogItem> {
    let title = window_title(hwnd);
    if !is_in_use_title(&title) {
        return None;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = uia.ElementFromHandle(hwnd).ok()?;
        let all = root.FindAll(TreeScope_Descendants, &uia.CreateTrueCondition().ok()?).ok()?;
        let (mut name, mut tile) = (None, None);
        for i in 0..all.Length().ok()? {
            let Ok(e) = all.GetElement(i) else { continue };
            let id = e.CurrentAutomationId().map(|b| b.to_string()).unwrap_or_default();
            match id.as_str() {
                "eltItemName" => name = e.CurrentName().ok().map(|b| b.to_string()),
                "eltTile1" => tile = e.CurrentName().ok().map(|b| b.to_string()),
                _ => {}
            }
        }
        let name = name.filter(|n| !n.is_empty())?;
        Some(DialogItem { name, hint: tile.as_deref().and_then(parse_from), folder: title.starts_with("Folder") })
    }
}

/// "Moving 2 items from Downloads to Desktop - Interrupted" -> "Downloads"
fn parse_from(tile: &str) -> Option<String> {
    let rest = &tile[tile.find(" from ")? + 6..];
    let end = [rest.find(" to "), rest.find(" - ")].into_iter().flatten().min().unwrap_or(rest.len());
    let s = rest[..end].trim();
    (!s.is_empty()).then(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::parse_from;
    #[test]
    fn hint() {
        assert_eq!(parse_from("Recycling 1 item from lt - Interrupted - 0% complete").as_deref(), Some("lt"));
        assert_eq!(parse_from("Moving 2 items from Downloads to Desktop - Interrupted").as_deref(), Some("Downloads"));
        assert_eq!(parse_from("Deleting 1 item"), None);
    }
}
