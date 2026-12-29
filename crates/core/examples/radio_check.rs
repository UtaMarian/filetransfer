//! Checks whether this PC's Bluetooth and (unless "bt" is given) Wi-Fi Direct work with the app.
#[cfg(windows)]
use std::time::Duration;

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    if std::env::args().nth(1).as_deref() != Some("bt") {
        match ft_core::wifi_direct::Host::start() {
            Ok(h) => println!("Wi-Fi Direct: network {} opened", h.ssid),
            Err(e) => println!("Wi-Fi Direct: {e}"),
        }
    }
    std::thread::spawn(|| println!("Bluetooth not available: {}", ft_core::bluetooth::serve(&|_| {})));
    std::thread::sleep(Duration::from_secs(3));
    println!("Computers paired in Windows Bluetooth: {:?}", ft_core::bluetooth::paired_computers());
}
