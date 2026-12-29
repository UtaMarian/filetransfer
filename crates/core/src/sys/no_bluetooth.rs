//! Bluetooth is only implemented on Windows so far.
use std::io;
use std::net::TcpStream;

pub fn serve(_: &dyn Fn(TcpStream)) -> io::Error {
    io::ErrorKind::Unsupported.into()
}
pub fn connect(_: u64) -> io::Result<TcpStream> {
    Err(io::ErrorKind::Unsupported.into())
}
pub fn paired_computers() -> Vec<(u64, String)> {
    vec![]
}
