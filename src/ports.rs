//! Which processes have a TCP port open for listening or a UDP port bound,
//! the things that make "address already in use" happen.

use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, FALSE, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

use crate::scan::{Hit, Kind, ScanResult, process_names};

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;

pub fn scan(port: Option<u16>) -> ScanResult {
    let t0 = Instant::now();
    let mut found: Vec<(u16, &'static str, u32)> = Vec::new();
    for af in [AF_INET, AF_INET6] {
        let tcp =
            table(|buf, size| unsafe { GetExtendedTcpTable(buf, size, FALSE, af, TCP_TABLE_OWNER_PID_LISTENER, 0) });
        let udp = table(|buf, size| unsafe { GetExtendedUdpTable(buf, size, FALSE, af, UDP_TABLE_OWNER_PID, 0) });
        // every row type keeps the port in network byte order, and the pid last
        let (tcp_row, udp_row) = if af == AF_INET {
            (size_of::<MIB_TCPROW_OWNER_PID>(), size_of::<MIB_UDPROW_OWNER_PID>())
        } else {
            (size_of::<MIB_TCP6ROW_OWNER_PID>(), size_of::<MIB_UDP6ROW_OWNER_PID>())
        };
        // v4: state, addr, port.. / addr, port..   v6: 16-byte addr, scope id, port..
        let (tcp_port, udp_port) = if af == AF_INET { (2, 1) } else { (5, 5) };
        for (rows, row_len, port_at, proto) in [(tcp, tcp_row, tcp_port, "TCP"), (udp, udp_row, udp_port, "UDP")] {
            let Some((&n, rest)) = rows.split_first() else { continue };
            let words = row_len / 4;
            for row in rest.chunks_exact(words).take(n as usize) {
                found.push((u16::from_be(row[port_at] as u16), proto, row[words - 1]));
            }
        }
    }
    found.retain(|f| port.is_none_or(|p| f.0 == p));
    found.sort();
    // IPv4 and IPv6 on the same port show up once
    found.dedup();

    let names = process_names();
    let hits = found
        .into_iter()
        .map(|(port, proto, pid)| Hit {
            pid,
            process: names.get(&pid).cloned().unwrap_or_else(|| if pid == 4 { "System".into() } else { String::new() }),
            path: exe_path(pid),
            kind: Kind::Port(format!("{proto} port {port}")),
        })
        .collect();
    ScanResult { hits, elapsed: t0.elapsed() }
}

/// Calls an IP Helper "get table" function until the buffer is big enough.
/// u32 words so the rows inside are aligned.
fn table(get: impl Fn(Option<*mut core::ffi::c_void>, *mut u32) -> u32) -> Vec<u32> {
    let mut size = 0u32;
    let mut buf: Vec<u32> = Vec::new();
    for _ in 0..5 {
        let r = get(if buf.is_empty() { None } else { Some(buf.as_mut_ptr().cast()) }, &mut size);
        if r == NO_ERROR.0 {
            return buf;
        }
        if r != ERROR_INSUFFICIENT_BUFFER.0 {
            break;
        }
        // tables grow between calls
        buf = vec![0; (size as usize).div_ceil(4) + 64];
        size = (buf.len() * 4) as u32;
    }
    Vec::new()
}

fn exe_path(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if ok { String::from_utf16_lossy(&buf[..n as usize]) } else { String::new() }
    }
}
