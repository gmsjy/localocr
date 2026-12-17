#[cfg(windows)]
pub fn foreground_window() -> Option<isize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let window = unsafe { GetForegroundWindow() };
    (!window.is_null()).then_some(window as isize)
}

#[cfg(not(windows))]
pub fn foreground_window() -> Option<isize> {
    None
}

#[cfg(windows)]
pub fn flush_composition() {
    use windows_sys::Win32::Graphics::Dwm::DwmFlush;

    if unsafe { DwmFlush() } < 0 {
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
}

#[cfg(not(windows))]
pub fn flush_composition() {
    std::thread::sleep(std::time::Duration::from_millis(80));
}

#[cfg(windows)]
pub fn wait_until_window_hidden(title: &str, timeout: std::time::Duration) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::time::Instant;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible};

    let title = OsStr::new(title)
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let deadline = Instant::now() + timeout;
    loop {
        let window = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if window.is_null() || unsafe { IsWindowVisible(window) } == 0 {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(not(windows))]
pub fn wait_until_window_hidden(_title: &str, _timeout: std::time::Duration) {}

#[cfg(windows)]
pub fn activate_window(window: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;

    if window == 0 {
        return false;
    }
    unsafe { SetForegroundWindow(window as *mut core::ffi::c_void) != 0 }
}

#[cfg(not(windows))]
pub fn activate_window(_window: isize) -> bool {
    false
}

#[cfg(windows)]
pub fn fit_window_to_work_area(title: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    };

    let title = OsStr::new(title)
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let window = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if window.is_null() {
        return;
    }

    let mut rect = RECT::default();
    if unsafe { GetWindowRect(window, &mut rect) } == 0 {
        return;
    }
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return;
    }

    let work = info.rcWork;
    let work_width = work.right - work.left;
    let work_height = work.bottom - work.top;
    let width = (rect.right - rect.left).min(work_width);
    let height = (rect.bottom - rect.top).min(work_height);
    let x = work.left + (work_width - width) / 2;
    let y = work.top + (work_height - height) / 2;

    unsafe {
        SetWindowPos(
            window,
            std::ptr::null_mut(),
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

#[cfg(not(windows))]
pub fn fit_window_to_work_area(_title: &str) {}
