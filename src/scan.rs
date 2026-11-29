//! Finds the processes holding a path: open handles (including current dirs),
//! running exes and loaded DLLs. Everything is compared as NT paths.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Wdk::Foundation::{NtQueryObject, OBJECT_INFORMATION_CLASS};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::ProcessStatus::{EnumProcessModulesEx, GetMappedFileNameW, LIST_MODULES_ALL};
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, PWSTR};

use crate::util::{dos_device_map, eq_ic, nt_to_dos};

const SYSTEM_EXTENDED_HANDLE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(64);
const OBJECT_NAME_INFORMATION: OBJECT_INFORMATION_CLASS = OBJECT_INFORMATION_CLASS(1);
const STATUS_INFO_LENGTH_MISMATCH: NTSTATUS = NTSTATUS(0xC0000004u32 as i32);
/// Name queries can hang forever on some handles (sync ReadDirectoryChangesW),
/// so give up on the worker after this long.
const STUCK_AFTER: Duration = Duration::from_millis(250);

const BS: u16 = b'\\' as u16;

#[derive(Clone)]
pub enum Target {
    /// NT path, no trailing `\`
    Path { nt: Vec<u16>, dos: String, is_dir: bool },
    /// From Explorer's dialog: just the name, plus the source folder if shown.
    Name { name: Vec<u16>, hint: Option<Vec<u16>>, folder: bool },
    /// A TCP or UDP port, or every port in use
    Port(Option<u16>),
}

impl Target {
    pub fn from_path(path: &str) -> Result<Target, String> {
        unsafe {
            // access 0 + share all works even on exclusively locked files
            let h = CreateFileW(
                &HSTRING::from(path),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
            .map_err(|e| format!("Can't open \"{path}\": {}", e.message()))?;
            let mut buf = vec![0u16; 4096];
            let n = GetFinalPathNameByHandleW(
                h,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_NT.0),
            ) as usize;
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            let is_dir = GetFileInformationByHandle(h, &mut info).is_ok()
                && info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
            let _ = CloseHandle(h);
            if n == 0 || n > buf.len() {
                return Err(format!("Can't resolve \"{path}\"."));
            }
            buf.truncate(n);
            while buf.last() == Some(&BS) {
                buf.pop();
            }
            let dos = nt_to_dos(&buf, &dos_device_map());
            Ok(Target::Path { nt: buf, dos, is_dir })
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Target::Path { dos, .. } => dos.clone(),
            Target::Name { name, .. } => String::from_utf16_lossy(name),
            Target::Port(Some(p)) => format!("port {p}"),
            Target::Port(None) => "ports in use".into(),
        }
    }

    /// Some(hint matched) on a match
    fn matches(&self, p: &[u16]) -> Option<bool> {
        match self {
            Target::Path { nt, .. } => {
                let ok = p.len() >= nt.len() && eq_ic(&p[..nt.len()], nt) && (p.len() == nt.len() || p[nt.len()] == BS);
                ok.then_some(true)
            }
            Target::Name { name, hint, folder } => {
                let comps: Vec<&[u16]> = p.split(|&c| c == BS).collect();
                let last = comps.len() - 1;
                let hit = |i: usize| {
                    let c = comps[i];
                    eq_ic(c, name) || (i == last && !*folder && eq_ic(stem(c), name))
                };
                let idx = if *folder { (1..=last).find(|&i| hit(i)) } else { hit(last).then_some(last) }?;
                Some(match hint {
                    Some(h) => idx > 0 && eq_ic(comps[idx - 1], h),
                    None => true,
                })
            }
            Target::Port(_) => None,
        }
    }
}

fn stem(c: &[u16]) -> &[u16] {
    match c.iter().rposition(|&x| x == b'.' as u16) {
        Some(i) if i > 0 => &c[..i],
        _ => c,
    }
}

#[derive(Clone, PartialEq)]
pub enum Kind {
    /// handle values in the owning process
    Handle(Vec<usize>),
    Image,
    Module,
    /// like "TCP port 3000"
    Port(String),
}

#[derive(Clone)]
pub struct Hit {
    pub pid: u32,
    pub process: String,
    pub path: String,
    pub kind: Kind,
}

pub struct ScanResult {
    pub hits: Vec<Hit>,
    pub elapsed: Duration,
}

pub fn scan(target: &Target) -> ScanResult {
    if let Target::Port(p) = target {
        return crate::ports::scan(*p);
    }
    let t0 = Instant::now();
    let names = process_names();
    let self_pid = unsafe { GetCurrentProcessId() };

    let t2 = target.clone();
    let pids: Vec<u32> = names.keys().copied().filter(|&p| p > 4 && p != self_pid).collect();
    let images = std::thread::spawn(move || scan_images(&t2, &pids));
    let mut raw = scan_handles(target, self_pid);
    raw.extend(images.join().unwrap_or_default());

    // if some hits match the folder hint, drop the rest
    if raw.iter().any(|r| r.3) {
        raw.retain(|r| r.3);
    }

    let map = dos_device_map();
    let mut hits: Vec<Hit> = Vec::new();
    for (pid, nt, kind, _) in raw {
        let path = nt_to_dos(&nt, &map);
        if let Kind::Handle(h) = &kind {
            if let Some(existing) =
                hits.iter_mut().find(|x| x.pid == pid && x.path == path && matches!(x.kind, Kind::Handle(_)))
            {
                if let Kind::Handle(v) = &mut existing.kind {
                    v.extend(h);
                }
                continue;
            }
        } else if hits.iter().any(|x| x.pid == pid && x.path == path && x.kind == kind) {
            continue;
        }
        let process = names.get(&pid).cloned().unwrap_or_else(|| format!("pid {pid}"));
        hits.push(Hit { pid, process, path, kind });
    }
    hits.sort_by(|a, b| a.process.to_lowercase().cmp(&b.process.to_lowercase()).then(a.path.cmp(&b.path)));
    ScanResult { hits, elapsed: t0.elapsed() }
}

pub fn process_names() -> HashMap<u32, String> {
    let mut map = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return map };
        let mut pe = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut pe).is_ok();
        while ok {
            let end = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            map.insert(pe.th32ProcessID, String::from_utf16_lossy(&pe.szExeFile[..end]));
            ok = Process32NextW(snap, &mut pe).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    map
}

type RawHit = (u32, Vec<u16>, Kind, bool);

fn scan_images(target: &Target, pids: &[u32]) -> Vec<RawHit> {
    let mut out = Vec::new();
    let mut mods = vec![HMODULE::default(); 1024];
    let mut buf = vec![0u16; 2048];
    for &pid in pids {
        unsafe {
            let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, pid)
                .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
            else {
                continue;
            };
            let mut n = buf.len() as u32;
            if QueryFullProcessImageNameW(p, PROCESS_NAME_NATIVE, PWSTR(buf.as_mut_ptr()), &mut n).is_ok() {
                let path = &buf[..n as usize];
                if let Some(h) = target.matches(path) {
                    out.push((pid, path.to_vec(), Kind::Image, h));
                }
            }
            let mut needed = 0u32;
            if EnumProcessModulesEx(
                p,
                mods.as_mut_ptr(),
                (mods.len() * size_of::<HMODULE>()) as u32,
                &mut needed,
                LIST_MODULES_ALL,
            )
            .is_ok()
            {
                let count = (needed as usize / size_of::<HMODULE>()).min(mods.len());
                // module 0 is the exe
                for m in &mods[1.min(count)..count] {
                    let n = GetMappedFileNameW(p, m.0 as *const _, &mut buf) as usize;
                    if n == 0 {
                        continue;
                    }
                    let path = &buf[..n];
                    if let Some(h) = target.matches(path) {
                        out.push((pid, path.to_vec(), Kind::Module, h));
                    }
                }
            }
            let _ = CloseHandle(p);
        }
    }
    out
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HandleEntry {
    object: usize,
    pid: usize,
    handle: usize,
    access: u32,
    backtrace: u16,
    type_index: u16,
    attributes: u32,
    reserved: u32,
}

/// Every handle in the system.
fn handle_table() -> Vec<HandleEntry> {
    let mut size: usize = 4 << 20;
    loop {
        // usize buffer for alignment
        let mut buf = vec![0usize; size / size_of::<usize>()];
        let mut ret = 0u32;
        let st = unsafe {
            NtQuerySystemInformation(
                SYSTEM_EXTENDED_HANDLE_INFORMATION,
                buf.as_mut_ptr() as *mut _,
                size as u32,
                &mut ret,
            )
        };
        if st == STATUS_INFO_LENGTH_MISMATCH {
            size = (ret as usize).max(size) * 3 / 2;
            continue;
        }
        if st.is_err() {
            return Vec::new();
        }
        let count = buf[0];
        let entries = unsafe { std::slice::from_raw_parts(buf.as_ptr().add(2) as *const HandleEntry, count) };
        return entries.to_vec();
    }
}

/// Type index of File objects (changes between boots).
fn file_type_index(table_owner: impl Fn() -> Vec<HandleEntry>, self_pid: u32) -> Option<(u16, Vec<HandleEntry>)> {
    unsafe {
        let probe = CreateFileW(
            &HSTRING::from(crate::util::exe_path()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let table = table_owner();
        let idx =
            table.iter().find(|e| e.pid == self_pid as usize && e.handle == probe.0 as usize).map(|e| e.type_index);
        let _ = CloseHandle(probe);
        idx.map(|i| (i, table))
    }
}

struct Worker {
    next: AtomicUsize,
    done: AtomicBool,
    abandoned: AtomicBool,
}

fn scan_handles(target: &Target, self_pid: u32) -> Vec<RawHit> {
    let Some((file_type, table)) = file_type_index(handle_table, self_pid) else { return Vec::new() };

    let mut procs: HashMap<usize, usize> = HashMap::new();
    let mut cands: Vec<(usize, usize, u32)> = Vec::new();
    for e in table.iter().filter(|e| e.type_index == file_type && e.pid != self_pid as usize && e.pid > 4) {
        let ph = *procs.entry(e.pid).or_insert_with(|| unsafe {
            OpenProcess(PROCESS_DUP_HANDLE, false, e.pid as u32).map(|h| h.0 as usize).unwrap_or(0)
        });
        if ph != 0 {
            cands.push((ph, e.handle, e.pid as u32));
        }
    }
    drop(table);

    let cands = Arc::new(cands);
    let target = Arc::new(target.clone());
    let results: Arc<Mutex<Vec<RawHit>>> = Arc::default();
    let mut start = 0;
    while start < cands.len() {
        let w = Arc::new(Worker {
            next: AtomicUsize::new(start),
            done: AtomicBool::new(false),
            abandoned: AtomicBool::new(false),
        });
        {
            let (w, cands, target, results) = (w.clone(), cands.clone(), target.clone(), results.clone());
            std::thread::spawn(move || name_worker(&w, &cands, &target, &results));
        }
        // if a query hangs, skip that handle and carry on in a new thread
        let mut last = start;
        let mut since = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(5));
            if w.done.load(Ordering::Acquire) {
                start = cands.len();
                break;
            }
            let now = w.next.load(Ordering::Acquire);
            if now != last {
                last = now;
                since = Instant::now();
            } else if since.elapsed() > STUCK_AFTER {
                w.abandoned.store(true, Ordering::Release);
                start = now + 1;
                break;
            }
        }
    }
    for (_, ph) in procs {
        if ph != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(ph as *mut _));
            }
        }
    }
    std::mem::take(&mut *results.lock().unwrap())
}

fn name_worker(w: &Worker, cands: &[(usize, usize, u32)], target: &Target, results: &Mutex<Vec<RawHit>>) {
    // OBJECT_NAME_INFORMATION: UNICODE_STRING followed by the text
    let mut buf = vec![0usize; 4096 / size_of::<usize>()];
    let me = unsafe { GetCurrentProcess() };
    let mut i = w.next.load(Ordering::Acquire);
    while i < cands.len() {
        if w.abandoned.load(Ordering::Acquire) {
            return;
        }
        let (ph, remote, pid) = cands[i];
        unsafe {
            let mut dup = HANDLE::default();
            if DuplicateHandle(
                HANDLE(ph as *mut _),
                HANDLE(remote as *mut _),
                me,
                &mut dup,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
            .is_ok()
            {
                // GetFileType doesn't block, and filters out pipes and consoles
                if GetFileType(dup) == FILE_TYPE_DISK {
                    let mut ret = 0u32;
                    let st = NtQueryObject(
                        dup,
                        OBJECT_NAME_INFORMATION,
                        Some(buf.as_mut_ptr() as *mut _),
                        (buf.len() * size_of::<usize>()) as u32,
                        Some(&mut ret),
                    );
                    if st.is_ok() {
                        let us = &*(buf.as_ptr() as *const windows::Win32::Foundation::UNICODE_STRING);
                        if !us.Buffer.is_null() && us.Length > 0 {
                            let name = std::slice::from_raw_parts(us.Buffer.0, us.Length as usize / 2);
                            if let Some(h) = target.matches(name)
                                && !w.abandoned.load(Ordering::Acquire)
                            {
                                results.lock().unwrap().push((pid, name.to_vec(), Kind::Handle(vec![remote]), h));
                            }
                        }
                    }
                }
                let _ = CloseHandle(dup);
            }
        }
        i += 1;
        w.next.store(i, Ordering::Release);
    }
    w.done.store(true, Ordering::Release);
}

pub fn release_handles(pid: u32, handles: &[usize]) -> usize {
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_DUP_HANDLE, false, pid) else { return 0 };
        let mut n = 0;
        for &h in handles {
            if DuplicateHandle(
                p,
                HANDLE(h as *mut _),
                HANDLE::default(),
                std::ptr::null_mut(),
                0,
                false,
                DUPLICATE_CLOSE_SOURCE,
            )
            .is_ok()
            {
                n += 1;
            }
        }
        let _ = CloseHandle(p);
        n
    }
}

pub fn end_process(pid: u32) -> bool {
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) else { return false };
        let ok = TerminateProcess(p, 1).is_ok();
        let _ = CloseHandle(p);
        ok
    }
}
