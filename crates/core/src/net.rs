//! Network adapters, link speeds and socket tuning.
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

pub use crate::sys::adapters;

#[derive(Clone, Debug)]
pub struct Adapter {
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub bits_per_sec: u64,
    pub wifi: bool,
}

impl Adapter {
    fn mask(&self) -> u32 {
        u32::MAX.checked_shl(32 - self.prefix.min(32) as u32).unwrap_or(0)
    }
    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.ip) | !self.mask())
    }
    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        (u32::from(ip) & self.mask()) == (u32::from(self.ip) & self.mask())
    }
    /// Expected throughput; Wi-Fi delivers roughly half of its advertised rate.
    pub fn score(&self) -> u64 {
        if self.wifi { self.bits_per_sec / 2 } else { self.bits_per_sec }
    }
    pub fn label(&self) -> &'static str {
        if self.wifi { "Wi-Fi" } else { "Network cable" }
    }
}

pub fn tune(s: &TcpStream) {
    let _ = s.set_nodelay(true);
    let sock = socket2::SockRef::from(s);
    // Linux and Android tune this better themselves; a fixed size would limit them.
    #[cfg(windows)]
    let _ = sock.set_send_buffer_size(2 << 20);
    // Notices a pulled cable or a sleeping PC in about 20 seconds, even when idle.
    let ka = socket2::TcpKeepalive::new().with_time(Duration::from_secs(8)).with_interval(Duration::from_secs(2));
    let _ = sock.set_tcp_keepalive(&ka);
}

pub fn connect(addr: SocketAddr) -> std::io::Result<TcpStream> {
    let s = TcpStream::connect_timeout(&addr, Duration::from_millis(2500))?;
    tune(&s);
    Ok(s)
}
