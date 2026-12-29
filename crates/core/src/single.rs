//! Makes sure only one window of the app runs per user.
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE};

/// Returns false, after bringing the running window to the front, if the app is already open.
pub fn first_instance(window_title: &str) -> bool {
    unsafe {
        // The handle is deliberately kept until the process ends.
        let mutex = CreateMutexW(None, false, w!("Local\\FileTransfer-single-instance"));
        if mutex.is_err() || GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        if let Ok(h) = FindWindowW(PCWSTR::null(), &HSTRING::from(window_title)) {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
        }
        false
    }
}
