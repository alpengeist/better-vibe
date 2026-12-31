//! Active foreground window detection and window focusing using Win32 APIs.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindow,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, ASFW_ANY, GW_OWNER,
    HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveWindow {
    /// Lowercase executable filename (e.g., `"windowsterminal.exe"`).
    pub process: String,
    /// Window title text.
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct FocusResult {
    pub matched: ActiveWindow,
    pub focused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleDirection {
    ToTarget,
    ToPrevious,
}

#[derive(Debug, Clone)]
pub struct ToggleFocusResult {
    pub direction: ToggleDirection,
    pub target: ActiveWindow,
    pub focused: bool,
}

/// Returns `true` for shell helper windows that should never be recorded or restored
/// as the "previous app" when toggling focus.
pub fn is_ignorable_shell_window(win: &ActiveWindow) -> bool {
    win.title.eq_ignore_ascii_case("Program Manager")
        || win.process.eq_ignore_ascii_case("textinputhost.exe")
}

/// Returns `true` if `win` matches `process` and optional `title_contains` filters
/// (both case-insensitive substring checks, with exact match covered by substring).
/// Returns `false` if both filters are empty.
pub fn window_matches(win: &ActiveWindow, process: &str, title_contains: Option<&str>) -> bool {
    let want_proc = process.trim().to_ascii_lowercase();
    let want_title = title_contains
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    if want_proc.is_empty() && want_title.is_none() {
        return false;
    }

    let proc_ok = if want_proc.is_empty() {
        true
    } else {
        let p = win.process.to_ascii_lowercase();
        p == want_proc || p.contains(&want_proc)
    };
    let title_ok = match want_title {
        Some(want) => win.title.to_ascii_lowercase().contains(&want),
        None => true,
    };

    proc_ok && title_ok
}

pub fn get_active_window() -> ActiveWindow {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return ActiveWindow::default();
        }
        read_window_info(hwnd)
    }
}

struct EnumState<'a> {
    process: &'a str,
    title_contains: Option<&'a str>,
    matches: Vec<(HWND, bool, ActiveWindow)>,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam as *mut EnumState<'_>);
    if IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    let title = read_window_title(hwnd);
    if title.is_empty() {
        return 1;
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    let process = if pid != 0 {
        read_process_name(pid).unwrap_or_default()
    } else {
        String::new()
    };
    if process.is_empty() {
        return 1;
    }
    let win = ActiveWindow { process, title };
    if window_matches(&win, state.process, state.title_contains) {
        let is_owned = !GetWindow(hwnd, GW_OWNER).is_null();
        state.matches.push((hwnd, is_owned, win));
    }
    1
}

/// Finds the best matching visible top-level window and brings it to the foreground.
pub fn focus_window(process: &str, title_contains: Option<&str>) -> Option<FocusResult> {
    let mut state = EnumState {
        process,
        title_contains,
        matches: Vec::new(),
    };
    unsafe {
        EnumWindows(
            Some(enum_windows_cb),
            &mut state as *mut EnumState<'_> as LPARAM,
        );
    }
    if state.matches.is_empty() {
        return None;
    }

    let fg_hwnd = unsafe { GetForegroundWindow() };
    if let Some((_, _, matched)) = state.matches.iter().find(|(h, _, _)| *h == fg_hwnd) {
        return Some(FocusResult {
            matched: matched.clone(),
            focused: true,
        });
    }

    // Prefer the top-most unowned matching window; fall back to first owned match.
    let (target_hwnd, _, matched) = state
        .matches
        .iter()
        .find(|(_, is_owned, _)| !*is_owned)
        .unwrap_or(&state.matches[0])
        .clone();

    let focused = unsafe { activate_hwnd(target_hwnd, fg_hwnd) };
    Some(FocusResult { matched, focused })
}

struct ExcludeEnumState<'a> {
    exclude_hwnd: HWND,
    process: &'a str,
    title_contains: Option<&'a str>,
    matches: Vec<(HWND, bool, ActiveWindow)>,
}

unsafe extern "system" fn enum_previous_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam as *mut ExcludeEnumState<'_>);
    if hwnd == state.exclude_hwnd || IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    let title = read_window_title(hwnd);
    if title.is_empty() {
        return 1;
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    let process = if pid != 0 {
        read_process_name(pid).unwrap_or_default()
    } else {
        String::new()
    };
    if process.is_empty() {
        return 1;
    }
    let win = ActiveWindow { process, title };
    if window_matches(&win, state.process, state.title_contains) || is_ignorable_shell_window(&win)
    {
        return 1;
    }
    let is_owned = !GetWindow(hwnd, GW_OWNER).is_null();
    state.matches.push((hwnd, is_owned, win));
    1
}

/// Toggles focus between the window matching `(process, title_contains)` and the
/// previously active non-target window stored in `saved_prev_hwnd`.
pub fn toggle_focus_window(
    process: &str,
    title_contains: Option<&str>,
    saved_prev_hwnd: &mut Option<usize>,
) -> Option<ToggleFocusResult> {
    let fg_hwnd = unsafe { GetForegroundWindow() };
    let fg_win = if !fg_hwnd.is_null() {
        unsafe { read_window_info(fg_hwnd) }
    } else {
        ActiveWindow::default()
    };

    if !fg_hwnd.is_null() && window_matches(&fg_win, process, title_contains) {
        // Already focused on target -> jump back to saved previous window if still valid.
        if let Some(prev_raw) = *saved_prev_hwnd {
            let prev_hwnd = prev_raw as HWND;
            if prev_hwnd != fg_hwnd
                && unsafe { IsWindow(prev_hwnd) != 0 && IsWindowVisible(prev_hwnd) != 0 }
            {
                let prev_win = unsafe { read_window_info(prev_hwnd) };
                if !window_matches(&prev_win, process, title_contains)
                    && !is_ignorable_shell_window(&prev_win)
                {
                    let focused = unsafe { activate_hwnd(prev_hwnd, fg_hwnd) };
                    return Some(ToggleFocusResult {
                        direction: ToggleDirection::ToPrevious,
                        target: prev_win,
                        focused,
                    });
                }
            }
        }

        // Fallback: pick top-most visible non-target window in Z-order.
        let mut state = ExcludeEnumState {
            exclude_hwnd: fg_hwnd,
            process,
            title_contains,
            matches: Vec::new(),
        };
        unsafe {
            EnumWindows(
                Some(enum_previous_windows_cb),
                &mut state as *mut ExcludeEnumState<'_> as LPARAM,
            );
        }
        if state.matches.is_empty() {
            return None;
        }
        let (prev_hwnd, _, prev_win) = state
            .matches
            .iter()
            .find(|(_, is_owned, _)| !*is_owned)
            .unwrap_or(&state.matches[0])
            .clone();
        *saved_prev_hwnd = Some(prev_hwnd as usize);
        let focused = unsafe { activate_hwnd(prev_hwnd, fg_hwnd) };
        return Some(ToggleFocusResult {
            direction: ToggleDirection::ToPrevious,
            target: prev_win,
            focused,
        });
    }

    // Not on target -> remember current foreground window (if sensible) and focus target.
    if !fg_hwnd.is_null()
        && unsafe { IsWindowVisible(fg_hwnd) != 0 }
        && !fg_win.title.is_empty()
        && !is_ignorable_shell_window(&fg_win)
    {
        *saved_prev_hwnd = Some(fg_hwnd as usize);
    }

    focus_window(process, title_contains).map(|res| ToggleFocusResult {
        direction: ToggleDirection::ToTarget,
        target: res.matched,
        focused: res.focused,
    })
}

unsafe fn activate_hwnd(target_hwnd: HWND, fg_hwnd: HWND) -> bool {
    if IsIconic(target_hwnd) != 0 {
        ShowWindow(target_hwnd, SW_RESTORE);
    }

    AllowSetForegroundWindow(ASFW_ANY);

    let cur_tid = GetCurrentThreadId();
    let mut fg_pid: u32 = 0;
    let fg_tid = if !fg_hwnd.is_null() {
        GetWindowThreadProcessId(fg_hwnd, &mut fg_pid)
    } else {
        0
    };
    let mut target_pid: u32 = 0;
    let target_tid = GetWindowThreadProcessId(target_hwnd, &mut target_pid);

    let attached_fg = if fg_tid != 0 && fg_tid != cur_tid {
        AttachThreadInput(cur_tid, fg_tid, 1) != 0
    } else {
        false
    };
    let attached_target = if target_tid != 0 && target_tid != cur_tid && target_tid != fg_tid {
        AttachThreadInput(cur_tid, target_tid, 1) != 0
    } else {
        false
    };

    BringWindowToTop(target_hwnd);
    SetForegroundWindow(target_hwnd);

    if attached_target {
        AttachThreadInput(cur_tid, target_tid, 0);
    }
    if attached_fg {
        AttachThreadInput(cur_tid, fg_tid, 0);
    }

    let mut focused = GetForegroundWindow() == target_hwnd;
    if !focused {
        SetWindowPos(
            target_hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetWindowPos(
            target_hwnd,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(target_hwnd);
        focused = GetForegroundWindow() == target_hwnd;
    }
    focused
}

unsafe fn read_window_info(hwnd: HWND) -> ActiveWindow {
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

unsafe fn read_window_title(hwnd: HWND) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_matches_filters_properly() {
        let ag = ActiveWindow {
            process: "antigravity.exe".into(),
            title: "vibekey - Antigravity".into(),
        };
        assert!(window_matches(&ag, "antigravity.exe", None));
        assert!(window_matches(&ag, "Antigravity.EXE", None));
        assert!(window_matches(&ag, "antigravity", Some("vibekey")));
        assert!(!window_matches(&ag, "antigravity.exe", Some("other")));
        assert!(window_matches(&ag, "", Some("ANTIGRAVITY")));
        assert!(!window_matches(&ag, "", None));
        assert!(!window_matches(&ag, "  ", Some("   ")));
    }

    #[test]
    fn ignores_shell_helper_windows() {
        assert!(is_ignorable_shell_window(&ActiveWindow {
            process: "explorer.exe".into(),
            title: "Program Manager".into(),
        }));
        assert!(is_ignorable_shell_window(&ActiveWindow {
            process: "TextInputHost.exe".into(),
            title: "Windows Input Experience".into(),
        }));
        assert!(!is_ignorable_shell_window(&ActiveWindow {
            process: "chrome.exe".into(),
            title: "Docs - Google Chrome".into(),
        }));
    }
}
