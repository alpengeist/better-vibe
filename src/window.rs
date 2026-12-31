//! Active foreground window detection using Win32 APIs.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveWindow {
    /// Lowercase executable filename (e.g., `"windowsterminal.exe"`).
    pub process: String,
    /// Window title text.
    pub title: String,
}

pub fn get_active_window() -> ActiveWindow {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return ActiveWindow::default();
        }

        let title = read_window_title(hwnd);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let process = if pid != 0 {
            read_process_name(pid).unwrap_or_default()
        } else {
            String::new()
        };

        ActiveWindow { process, title }
    }
}

unsafe fn read_window_title(hwnd: windows_sys::Win32::Foundation::HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if copied <= 0 {
        return String::new();
    }
    OsString::from_wide(&buf[..copied as usize])
        .to_string_lossy()
        .into_owned()
}

unsafe fn read_process_name(pid: u32) -> Option<String> {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if handle.is_null() {
        return None;
    }

    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
    CloseHandle(handle);

    if ok == 0 || size == 0 {
        return None;
    }

    let full = OsString::from_wide(&buf[..size as usize]);
    let name = Path::new(&full)
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())?;
    Some(name)
}
