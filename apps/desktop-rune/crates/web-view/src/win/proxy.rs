//! WebView2's SOCKS client has no password support. Verify the process at the other end of
//! this exact TCP connection against the dedicated browser environment before accepting it.

use std::net::TcpStream;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_ALL};
use windows::Win32::Networking::WinSock::AF_INET;
use windows::core::Interface;

pub fn client_pid(stream: &TcpStream) -> Option<u32> {
    let local = stream.peer_addr().ok()?;
    let remote = stream.local_addr().ok()?;
    // MIB_TCPTABLE_OWNER_PID has a DWORD count and six DWORDs for each IPv4 connection.
    let mut size = 0;
    // SAFETY: the first call queries the byte count. The second writes no more than that
    // many bytes into DWORD-aligned storage. A growing table fails closed.
    unsafe {
        let family = u32::from(AF_INET.0);
        GetExtendedTcpTable(None, &mut size, false, family, TCP_TABLE_OWNER_PID_ALL, 0);
        let mut table = vec![0u32; (size as usize).div_ceil(4)];
        if table.is_empty()
            || GetExtendedTcpTable(
                Some(table.as_mut_ptr().cast()),
                &mut size,
                false,
                family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            ) != 0
        {
            return None;
        }
        let here = u32::from_ne_bytes([127, 0, 0, 1]);
        let row = table[1..].chunks_exact(6).take(table[0] as usize).find(|row| {
            row[1] == here
                && row[3] == here
                && u16::from_be(row[2] as u16) == local.port()
                && u16::from_be(row[4] as u16) == remote.port()
        })?;
        Some(row[5])
    }
}

pub fn owns(port: u16, id: String, pid: u32) -> bool {
    let environment = super::RUNNING.with_borrow(|running| {
        running.iter().find_map(|(which, environment)| match which {
            super::Partition::Remote(proxy) if proxy.port == port && proxy.password == id => {
                Some(environment.clone())
            }
            _ => None,
        })
    });
    let Some(environment) = environment else { return false };
    let Ok(environment) = environment.cast::<ICoreWebView2Environment8>() else { return false };
    // SAFETY: WebView2 objects are queried on the UI thread and the out parameters live
    // through their calls. Never accept a renderer or another machine's network process.
    unsafe {
        let Ok(processes) = environment.GetProcessInfos() else { return false };
        let mut count = 0;
        if processes.Count(&mut count).is_err() {
            return false;
        }
        (0..count).any(|index| {
            let Ok(info) = processes.GetValueAtIndex(index) else { return false };
            let mut id = 0;
            let mut kind = COREWEBVIEW2_PROCESS_KIND_BROWSER;
            info.ProcessId(&mut id).is_ok()
                && id > 0
                && id as u32 == pid
                && info.Kind(&mut kind).is_ok()
                && matches!(
                    kind,
                    COREWEBVIEW2_PROCESS_KIND_BROWSER | COREWEBVIEW2_PROCESS_KIND_UTILITY
                )
        })
    }
}
