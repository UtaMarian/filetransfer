//! Direct Wi-Fi between two PCs without a router. One PC opens a small private
//! network through Wi-Fi Direct; the other joins it like any Wi-Fi network.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Devices::WiFiDirect::*;
use windows::Foundation::TypedEventHandler;
use windows::Security::Credentials::PasswordCredential;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::*;

pub struct Host {
    pub ssid: String,
    pub password: String,
    publisher: WiFiDirectAdvertisementPublisher,
    _listener: WiFiDirectConnectionListener,
    _devices: Arc<Mutex<Vec<WiFiDirectDevice>>>,
}

fn random_text(len: usize) -> String {
    // 32 symbols without look-alikes, so every random byte maps evenly.
    const SET: &[u8; 32] = b"abcdefghjkmnpqrstuvwxyz234567893";
    let mut b = vec![0u8; len];
    getrandom::fill(&mut b).expect("system random generator");
    b.iter().map(|x| SET[(x % 32) as usize] as char).collect()
}

impl Host {
    pub fn start() -> Result<Host, String> {
        let ssid = format!("FileTransfer-{}", random_text(4));
        let password = random_text(12);
        Self::open(ssid, password).map_err(|e| format!("This PC cannot open a direct Wi-Fi network: {e}"))
    }

    fn open(ssid: String, password: String) -> Result<Host, String> {
        let text = |e: windows::core::Error| e.message().to_string();
        let publisher = WiFiDirectAdvertisementPublisher::new().map_err(text)?;
        let devices: Arc<Mutex<Vec<WiFiDirectDevice>>> = Arc::default();
        let listener = WiFiDirectConnectionListener::new().map_err(text)?;
        let keep = devices.clone();
        listener
            .ConnectionRequested(&TypedEventHandler::<
                WiFiDirectConnectionListener,
                WiFiDirectConnectionRequestedEventArgs,
            >::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let id = args.GetConnectionRequest()?.DeviceInformation()?.Id()?;
                    let keep = keep.clone();
                    std::thread::spawn(move || {
                        // The connection lives as long as this object does.
                        if let Ok(d) = WiFiDirectDevice::FromIdAsync(&id).and_then(|op| op.join()) {
                            keep.lock().unwrap().push(d);
                        }
                    });
                }
                Ok(())
            }))
            .map_err(text)?;
        (|| {
            let ad = publisher.Advertisement()?;
            ad.SetIsAutonomousGroupOwnerEnabled(true)?;
            let legacy = ad.LegacySettings()?;
            legacy.SetIsEnabled(true)?;
            legacy.SetSsid(&HSTRING::from(&ssid))?;
            let cred = PasswordCredential::new()?;
            cred.SetPassword(&HSTRING::from(&password))?;
            legacy.SetPassphrase(&cred)?;
            publisher.Start()
        })()
        .map_err(text)?;
        for _ in 0..100 {
            match publisher.Status().map_err(text)? {
                WiFiDirectAdvertisementPublisherStatus::Started => {
                    return Ok(Host { ssid, password, publisher, _listener: listener, _devices: devices })
                }
                WiFiDirectAdvertisementPublisherStatus::Aborted => {
                    return Err("Wi-Fi is off, or its driver does not support Wi-Fi Direct".into())
                }
                _ => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        let _ = publisher.Stop();
        Err("the Wi-Fi driver did not respond".into())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.publisher.Stop();
    }
}

/// A joined direct network. Dropping it forgets the network, and Windows goes
/// back to the usual Wi-Fi.
pub struct Joined {
    pub ssid: String,
    wlan: Wlan,
}

struct Wlan(HANDLE, GUID);
// A WLAN client handle is not tied to the thread that opened it.
unsafe impl Send for Wlan {}

impl Drop for Wlan {
    fn drop(&mut self) {
        unsafe { WlanCloseHandle(self.0, None) };
    }
}

fn check(rc: u32, what: &str) -> Result<(), String> {
    match rc {
        0 => Ok(()),
        _ => Err(format!("{what}: {}", std::io::Error::from_raw_os_error(rc as i32))),
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl Wlan {
    fn open() -> Result<Wlan, String> {
        let (mut version, mut h) = (0, HANDLE::default());
        unsafe {
            check(WlanOpenHandle(2, None, &mut version, &mut h), "Wi-Fi is not available")?;
            let mut wlan = Wlan(h, GUID::zeroed());
            let mut list = std::ptr::null_mut();
            check(WlanEnumInterfaces(h, None, &mut list), "Wi-Fi is not available")?;
            let found = (*list).dwNumberOfItems > 0;
            if found {
                wlan.1 = (*list).InterfaceInfo[0].InterfaceGuid;
            }
            WlanFreeMemory(list as *const _);
            if found { Ok(wlan) } else { Err("This PC has no Wi-Fi adapter".into()) }
        }
    }
}

impl Joined {
    pub fn join(ssid: &str, password: &str) -> Result<Joined, String> {
        let (ssid, password) = (ssid.trim(), password.trim());
        if ssid.is_empty() || ssid.len() > 32 || !(8..=63).contains(&password.len()) {
            return Err("Check the network name and password".into());
        }
        // Only our own networks: joining forgets the profile afterwards.
        if !ssid.starts_with("FileTransfer-") {
            return Err("The network name starts with \"FileTransfer-\"".into());
        }
        let wlan = Wlan::open()?;
        let profile = wide(&format!(
            r#"<?xml version="1.0"?><WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1"><name>{0}</name><SSIDConfig><SSID><name>{0}</name></SSID></SSIDConfig><connectionType>ESS</connectionType><connectionMode>manual</connectionMode><MSM><security><authEncryption><authentication>WPA2PSK</authentication><encryption>AES</encryption><useOneX>false</useOneX></authEncryption><sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{1}</keyMaterial></sharedKey></security></MSM></WLANProfile>"#,
            xml(ssid),
            xml(password)
        ));
        let name = wide(ssid);
        let mut reason = 0;
        unsafe {
            const USER_PROFILE: u32 = 2;
            check(
                WlanSetProfile(wlan.0, &wlan.1, USER_PROFILE, PCWSTR(profile.as_ptr()), PCWSTR::null(), true, None, &mut reason),
                "Windows refused the network",
            )?;
            // From here on dropping `joined` removes the profile again.
            let joined = Joined { ssid: ssid.into(), wlan };
            WlanScan(joined.wlan.0, &joined.wlan.1, None, None, None);
            std::thread::sleep(Duration::from_secs(4));
            let p = WLAN_CONNECTION_PARAMETERS {
                wlanConnectionMode: wlan_connection_mode_profile,
                strProfile: PCWSTR(name.as_ptr()),
                dot11BssType: dot11_BSS_type_infrastructure,
                ..Default::default()
            };
            check(WlanConnect(joined.wlan.0, &joined.wlan.1, &p, None), "Cannot join the network")?;
            Ok(joined)
        }
    }
}

impl Drop for Joined {
    fn drop(&mut self) {
        let name = wide(&self.ssid);
        unsafe { WlanDeleteProfile(self.wlan.0, &self.wlan.1, PCWSTR(name.as_ptr()), None) };
    }
}
