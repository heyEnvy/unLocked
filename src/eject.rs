//! USB/removable drives, ejected the same way "Safely Remove Hardware" does it.

use std::time::Duration;

use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::*;
use windows::core::{GUID, HSTRING, PCWSTR};

// GetDriveTypeW results
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;

pub struct Drive {
    pub letter: char,
    pub label: String,
}

fn open(path: &str) -> Option<HANDLE> {
    unsafe {
        CreateFileW(
            &HSTRING::from(path),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()
    }
}

fn is_usb(letter: char) -> bool {
    let Some(h) = open(&format!(r"\\.\{letter}:")) else { return false };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut out = [0u8; 1024];
    let mut ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const _),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(out.as_mut_ptr() as *mut _),
            out.len() as u32,
            Some(&mut ret),
            None,
        )
        .is_ok()
    };
    unsafe {
        let _ = CloseHandle(h);
    }
    ok && unsafe { (*(out.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR)).BusType } == BusTypeUsb
}

pub fn is_ejectable(letter: char) -> bool {
    let root = HSTRING::from(format!("{letter}:\\"));
    match unsafe { GetDriveTypeW(&root) } {
        DRIVE_REMOVABLE | DRIVE_CDROM => true,
        DRIVE_FIXED => is_usb(letter),
        _ => false,
    }
}

pub fn drives() -> Vec<Drive> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i) as char)
        .filter(|&c| c != 'C' && is_ejectable(c))
        .map(|letter| {
            let mut name = [0u16; 128];
            let root = HSTRING::from(format!("{letter}:\\"));
            let _ = unsafe { GetVolumeInformationW(&root, Some(&mut name), None, None, None, None) };
            let end = name.iter().position(|&c| c == 0).unwrap_or(0);
            let vol = String::from_utf16_lossy(&name[..end]);
            let label = if vol.is_empty() { format!("{letter}:") } else { format!("{letter}:  {vol}") };
            Drive { letter, label }
        })
        .collect()
}

fn device_number(h: HANDLE) -> Option<STORAGE_DEVICE_NUMBER> {
    let mut n = STORAGE_DEVICE_NUMBER::default();
    let mut ret = 0u32;
    unsafe {
        DeviceIoControl(
            h,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some(&mut n as *mut _ as *mut _),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            Some(&mut ret),
            None,
        )
        .ok()?;
    }
    Some(n)
}

/// PnP device instance of the disk/CD device that holds `letter`.
fn disk_devinst(letter: char) -> Option<u32> {
    let h = open(&format!(r"\\.\{letter}:"))?;
    let want = device_number(h);
    unsafe {
        let _ = CloseHandle(h);
    }
    let want = want?;
    let class: &GUID = if unsafe { GetDriveTypeW(&HSTRING::from(format!("{letter}:\\"))) } == DRIVE_CDROM {
        &GUID_DEVINTERFACE_CDROM
    } else {
        &GUID_DEVINTERFACE_DISK
    };
    unsafe {
        let set =
            SetupDiGetClassDevsW(Some(class), PCWSTR::null(), HWND::default(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)
                .ok()?;
        let mut result = None;
        for i in 0.. {
            let mut iface =
                SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(set, None, class, i, &mut iface).is_err() {
                break;
            }
            // cbSize + variable-length path, needs 8-byte alignment
            let mut buf = vec![0u64; 512];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let mut dev = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiGetDeviceInterfaceDetailW(set, &iface, Some(detail), (buf.len() * 8) as u32, None, Some(&mut dev))
                .is_err()
            {
                continue;
            }
            let path = PCWSTR((*detail).DevicePath.as_ptr());
            let Ok(dh) = CreateFileW(
                path,
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) else {
                continue;
            };
            let n = device_number(dh);
            let _ = CloseHandle(dh);
            if let Some(n) = n
                && n.DeviceType == want.DeviceType
                && n.DeviceNumber == want.DeviceNumber
            {
                result = Some(dev.DevInst);
                break;
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        result
    }
}

#[allow(non_upper_case_globals)]
/// Retries a few times since Search or antivirus often hold the drive for a moment.
pub fn eject(letter: char) -> Result<(), String> {
    if !is_ejectable(letter) {
        return Err(format!("{letter}: isn't a USB or removable drive"));
    }
    let disk = disk_devinst(letter).ok_or_else(|| format!("{letter}: isn't an ejectable drive"))?;
    // walk up to the first removable devnode (card reader: the disk, USB stick: its parent)
    let mut node = disk;
    let target = loop {
        let (mut status, mut problem) = (CM_DEVNODE_STATUS_FLAGS(0), CM_PROB(0));
        if unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) } == CR_SUCCESS
            && status.0 & DN_REMOVABLE.0 != 0
        {
            break node;
        }
        let mut parent = 0u32;
        if unsafe { CM_Get_Parent(&mut parent, node, 0) } != CR_SUCCESS {
            return Err(format!("{letter}: isn't a removable device"));
        }
        node = parent;
    };
    let mut last = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(600));
        }
        let mut veto = PNP_VetoTypeUnknown;
        let mut name = [0u16; 260];
        let cr = unsafe { CM_Request_Device_EjectW(target, Some(&mut veto), Some(&mut name), 0) };
        if cr == CR_SUCCESS && veto == PNP_VetoTypeUnknown {
            return Ok(());
        }
        last = match veto {
            PNP_VetoOutstandingOpen => "files on it are open".into(),
            PNP_VetoDevice | PNP_VetoDriver | PNP_VetoLegacyDevice => "a program or driver is using it".into(),
            PNP_VetoPendingClose => "it's still closing".into(),
            PNP_VetoInsufficientRights => "this needs administrator rights".into(),
            _ => format!("Windows refused (code {})", if cr == CR_SUCCESS { veto.0 } else { cr.0 as i32 }),
        };
    }
    Err(last)
}
