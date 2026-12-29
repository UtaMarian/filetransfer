//! Bluetooth RFCOMM. The sockets behave like TCP ones, so the rest of the app is unaware.
use std::io;
use std::net::{TcpStream, UdpSocket};
use std::os::windows::io::FromRawSocket;

use windows::core::{GUID, PWSTR};
use windows::Win32::Devices::Bluetooth::*;
use windows::Win32::Networking::WinSock::*;

const SERVICE: GUID = GUID::from_u128(0x6f1d9a52_3c0e_4b7a_9d58_f17e20c4a861);
const FAMILY: u16 = 32; // AF_BTH
const ANY_PORT: u32 = u32::MAX;
const ADDR_LEN: i32 = std::mem::size_of::<SOCKADDR_BTH>() as i32;

fn last() -> io::Error {
    io::Error::last_os_error()
}

fn socket() -> io::Result<SOCKET> {
    // The standard library starts Winsock when its first socket is created.
    drop(UdpSocket::bind("127.0.0.1:0"));
    unsafe { WSASocketW(FAMILY as i32, SOCK_STREAM.0, BTHPROTO_RFCOMM as i32, None, 0, WSA_FLAG_OVERLAPPED) }
        .map_err(|_| last())
}

/// Accepts connections until Bluetooth becomes unavailable.
/// Returns why it could not listen, or stopped listening.
pub fn serve(on_connect: &dyn Fn(TcpStream)) -> io::Error {
    let s = match socket() {
        Ok(s) => s,
        Err(e) => return e,
    };
    let mut result = announce(s);
    if result.is_ok() {
        while let Ok(c) = unsafe { accept(s, None, None) } {
            on_connect(unsafe { TcpStream::from_raw_socket(c.0 as u64) });
        }
        result = Err(last());
    }
    unsafe { closesocket(s) };
    result.err().unwrap_or_else(last)
}

fn announce(s: SOCKET) -> io::Result<()> {
    let mut addr = SOCKADDR_BTH { addressFamily: FAMILY, port: ANY_PORT, ..Default::default() };
    let mut len = ADDR_LEN;
    let p = &mut addr as *mut SOCKADDR_BTH as *mut SOCKADDR;
    unsafe {
        if bind(s, p, len) != 0 || listen(s, 4) != 0 || getsockname(s, p, &mut len) != 0 {
            return Err(last());
        }
        let mut info = CSADDR_INFO {
            LocalAddr: SOCKET_ADDRESS { lpSockaddr: p, iSockaddrLength: len },
            iSocketType: SOCK_STREAM.0,
            iProtocol: BTHPROTO_RFCOMM as i32,
            ..Default::default()
        };
        let mut class = SERVICE;
        let mut name: Vec<u16> = "FileTransfer\0".encode_utf16().collect();
        let q = WSAQUERYSETW {
            dwSize: std::mem::size_of::<WSAQUERYSETW>() as u32,
            lpszServiceInstanceName: PWSTR(name.as_mut_ptr()),
            lpServiceClassId: &mut class,
            dwNameSpace: 16, // NS_BTH
            dwNumberOfCsAddrs: 1,
            lpcsaBuffer: &mut info,
            ..Default::default()
        };
        // The entry disappears by itself when the socket is closed.
        if WSASetServiceW(&q, RNRSERVICE_REGISTER, 0) != 0 {
            return Err(last());
        }
    }
    Ok(())
}

pub fn connect(address: u64) -> io::Result<TcpStream> {
    let s = socket()?;
    let stream = unsafe { TcpStream::from_raw_socket(s.0 as u64) }; // closes it on errors
    let addr = SOCKADDR_BTH { addressFamily: FAMILY, btAddr: address, serviceClassId: SERVICE, port: 0 };
    if unsafe { windows::Win32::Networking::WinSock::connect(s, &addr as *const _ as *const SOCKADDR, ADDR_LEN) } != 0 {
        return Err(last());
    }
    Ok(stream)
}

/// Computers that were paired in the Windows Bluetooth settings.
pub fn paired_computers() -> Vec<(u64, String)> {
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: true.into(),
        fReturnRemembered: true.into(),
        ..Default::default()
    };
    let mut dev = BLUETOOTH_DEVICE_INFO { dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_INFO>() as u32, ..Default::default() };
    let mut out = vec![];
    unsafe {
        let Ok(find) = BluetoothFindFirstDevice(&params, &mut dev) else { return out };
        loop {
            // Major device class 1 = computer; skips headphones, phones and so on.
            if (dev.ulClassofDevice >> 8) & 0x1f == 1 {
                let len = dev.szName.iter().position(|c| *c == 0).unwrap_or(dev.szName.len());
                out.push((dev.Address.Anonymous.ullLong, String::from_utf16_lossy(&dev.szName[..len])));
            }
            if BluetoothFindNextDevice(find, &mut dev).is_err() {
                break;
            }
        }
        let _ = BluetoothFindDeviceClose(find);
    }
    out
}
