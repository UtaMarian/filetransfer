//! Windows implementation of the few things the standard library does not cover.
use std::fs::{File, OpenOptions};
use std::io;
use std::net::Ipv4Addr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, MoveFileExW, MOVEFILE_WRITE_THROUGH};

use crate::net::Adapter;

const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
const FILE_SHARE_READ: u32 = 1;
const ERROR_SHARING_VIOLATION: i32 = 32;

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

/// Renames unless `to` exists, in which case it returns false.
pub fn rename_if_free(from: &Path, to: &Path) -> io::Result<bool> {
    let (src, dst) = (wide(from), wide(to));
    let mut busy = 0;
    loop {
        // Without MOVEFILE_REPLACE_EXISTING Windows refuses to overwrite, atomically.
        let res = unsafe { MoveFileExW(PCWSTR(src.as_ptr()), PCWSTR(dst.as_ptr()), MOVEFILE_WRITE_THROUGH) };
        if res.is_ok() {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if to.symlink_metadata().is_ok() {
            return Ok(false);
        }
        if busy == 20 || !matches!(err.raw_os_error(), Some(5 | 32 | 33)) {
            return Err(err);
        }
        // Virus scanners often hold a new file open for a moment.
        busy += 1;
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn free_space(dir: &Path) -> io::Result<u64> {
    let mut free = 0u64;
    let w = wide(dir);
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) }
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(free)
}

/// Opens a source file read-only. While it is open no other program can modify it,
/// unless one already has it open for writing (then `locked` is false).
pub fn open_source(path: &Path) -> io::Result<(File, bool)> {
    let locked = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path);
    match locked {
        Ok(f) => Ok((f, true)),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
            let f = OpenOptions::new().read(true).custom_flags(FILE_FLAG_SEQUENTIAL_SCAN).open(path)?;
            Ok((f, false))
        }
        Err(e) => Err(e),
    }
}

pub fn open_uncached(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN).open(path)
}

/// All connected IPv4 adapters, loopback excluded.
pub fn adapters() -> Vec<Adapter> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_SKIP_MULTICAST;
    let mut size = 32 << 10;
    let mut out = Vec::new();
    for _ in 0..4 {
        // u64 elements give the alignment the structure needs.
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let head = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let rc = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(head), &mut size) };
        if rc == 111 {
            continue; // buffer too small; `size` now holds the needed length
        }
        if rc != 0 {
            break;
        }
        unsafe {
            let mut a = head as *const IP_ADAPTER_ADDRESSES_LH;
            while !a.is_null() {
                let ad = &*a;
                if ad.OperStatus.0 == 1 && ad.IfType != 24 {
                    let mut u = ad.FirstUnicastAddress;
                    while !u.is_null() {
                        let sa = (*u).Address.lpSockaddr as *const SOCKADDR_IN;
                        if !sa.is_null() && (*sa).sin_family == AF_INET {
                            out.push(Adapter {
                                ip: Ipv4Addr::from(u32::from_be((*sa).sin_addr.S_un.S_addr)),
                                prefix: (*u).OnLinkPrefixLength,
                                bits_per_sec: match ad.TransmitLinkSpeed {
                                    u64::MAX => 0,
                                    s => s,
                                },
                                wifi: ad.IfType == 71,
                            });
                        }
                        u = (*u).Next;
                    }
                }
                a = ad.Next;
            }
        }
        break;
    }
    out
}

/// Stops Windows from going to sleep during a transfer.
pub struct StayAwake;
impl StayAwake {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        use windows::Win32::System::Power::*;
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        StayAwake
    }
}
impl Drop for StayAwake {
    fn drop(&mut self) {
        use windows::Win32::System::Power::*;
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}
