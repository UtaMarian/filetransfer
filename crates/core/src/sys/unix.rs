//! Android (and Linux) implementation of what the standard library does not cover.
use std::ffi::{CStr, CString};
use std::fs::{File, OpenOptions};
use std::io;
use std::net::Ipv4Addr;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::net::Adapter;

/// Renames unless `to` exists, in which case it returns false.
pub fn rename_if_free(from: &Path, to: &Path) -> io::Result<bool> {
    // Shared storage has no "rename without replacing". Creating an empty file is
    // atomic, so it reserves the name; only that empty file is then replaced.
    match OpenOptions::new().write(true).create_new(true).open(to) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(e),
    }
    match std::fs::rename(from, to) {
        Ok(()) => Ok(true),
        Err(e) => {
            let _ = std::fs::remove_file(to);
            Err(e)
        }
    }
}

pub fn free_space(dir: &Path) -> io::Result<u64> {
    let path = CString::new(dir.as_os_str().as_bytes())?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut s) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)]
    Ok(s.f_bavail as u64 * s.f_frsize as u64)
}

/// There are no mandatory locks here, so the caller must check for changes afterwards.
pub fn open_source(path: &Path) -> io::Result<(File, bool)> {
    Ok((File::open(path)?, false))
}

/// The file was synced before, so its cached pages can be dropped and are read again.
pub fn open_uncached(path: &Path) -> io::Result<File> {
    let f = File::open(path)?;
    unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    Ok(f)
}

/// Connected local IPv4 networks. Mobile data is left out on purpose.
pub fn adapters() -> Vec<Adapter> {
    let mut out = Vec::new();
    unsafe {
        let mut head = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut p = head;
        while !p.is_null() {
            let a = &*p;
            p = a.ifa_next;
            if a.ifa_addr.is_null() || a.ifa_netmask.is_null() || (*a.ifa_addr).sa_family != libc::AF_INET as libc::sa_family_t {
                continue;
            }
            let name = CStr::from_ptr(a.ifa_name).to_string_lossy();
            let wifi = ["wlan", "swlan", "ap", "softap", "p2p"].iter().any(|n| name.starts_with(n));
            let wired = ["eth", "usb", "rndis", "ncm", "en"].iter().any(|n| name.starts_with(n));
            if !wifi && !wired {
                continue;
            }
            let ip = |s: *const libc::sockaddr| u32::from_be((*(s as *const libc::sockaddr_in)).sin_addr.s_addr);
            out.push(Adapter {
                ip: Ipv4Addr::from(ip(a.ifa_addr)),
                prefix: ip(a.ifa_netmask).count_ones() as u8,
                // Android does not tell; only the order matters.
                bits_per_sec: if wifi { 400_000_000 } else { 1_000_000_000 },
                wifi,
            });
        }
        libc::freeifaddrs(head);
    }
    out
}

/// On Android the app holds the wake lock, because only Java code can.
pub struct StayAwake;
impl StayAwake {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        StayAwake
    }
}
