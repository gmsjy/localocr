#[cfg(windows)]
use std::cell::RefCell;
#[cfg(windows)]
use std::sync::atomic::{AtomicIsize, Ordering};

#[cfg(windows)]
pub fn show(title: &str, message: &str) -> bool {
    use windows_sys::Win32::UI::Shell::{
        NIF_INFO, NIIF_INFO, NIIF_NOSOUND, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };

    const TRAY_UID: u32 = 1;
    let Some(tray_window) = find_tray_window() else {
        return false;
    };

    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = tray_window;
    data.uID = TRAY_UID;
    data.uFlags = NIF_INFO;
    data.Anonymous.uTimeout = 5000;
    data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
    write_wide(&mut data.szInfoTitle, title);
    write_wide(&mut data.szInfo, message);

    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
}

#[cfg(windows)]
pub fn set_click_handler<F>(handler: F) -> bool
where
    F: Fn() + 'static,
{
    BALLOON_CLICK_HANDLER.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(handler));
    });

    let Some(tray_window) = find_tray_window() else {
        return false;
    };
    if ORIGINAL_TRAY_WNDPROC.load(Ordering::Acquire) != 0 {
        return true;
    }

    use windows_sys::Win32::UI::WindowsAndMessaging::{GWLP_WNDPROC, SetWindowLongPtrW};

    let proc_address = tray_subclass_proc
        as unsafe extern "system" fn(
            windows_sys::Win32::Foundation::HWND,
            u32,
            windows_sys::Win32::Foundation::WPARAM,
            windows_sys::Win32::Foundation::LPARAM,
        ) -> windows_sys::Win32::Foundation::LRESULT as isize;
    let previous = unsafe { SetWindowLongPtrW(tray_window, GWLP_WNDPROC, proc_address) };
    if previous == 0 {
        return false;
    }
    ORIGINAL_TRAY_WNDPROC.store(previous, Ordering::Release);
    true
}

#[cfg(windows)]
thread_local! {
    static BALLOON_CLICK_HANDLER: RefCell<Option<Box<dyn Fn()>>> = RefCell::new(None);
}

#[cfg(windows)]
static ORIGINAL_TRAY_WNDPROC: AtomicIsize = AtomicIsize::new(0);

#[cfg(windows)]
unsafe extern "system" fn tray_subclass_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::Shell::NIN_BALLOONUSERCLICK;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, WM_APP, WNDPROC,
    };

    const TRAY_UID: usize = 1;
    const WM_TRAYICON: u32 = WM_APP + 1;

    if message == WM_TRAYICON
        && wparam == TRAY_UID
        && (lparam as u32 & 0xFFFF) == NIN_BALLOONUSERCLICK
    {
        BALLOON_CLICK_HANDLER.with(|slot| {
            if let Some(handler) = slot.borrow().as_ref() {
                handler();
            }
        });
        return 0;
    }

    let previous = ORIGINAL_TRAY_WNDPROC.load(Ordering::Acquire);
    if previous == 0 {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let original: WNDPROC = unsafe { std::mem::transmute(previous) };
    unsafe { CallWindowProcW(original, hwnd, message, wparam, lparam) }
}

#[cfg(windows)]
fn find_tray_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

    const WINDOW_CLASS: &str = "SlintSystemTrayWindow";

    let class_name: Vec<u16> = OsStr::new(WINDOW_CLASS)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let current_process = unsafe { GetCurrentProcessId() };
    let mut window: HWND = std::ptr::null_mut();
    loop {
        window = unsafe {
            FindWindowExW(
                std::ptr::null_mut(),
                window,
                class_name.as_ptr(),
                std::ptr::null(),
            )
        };
        if window.is_null() {
            return None;
        }
        let mut process_id = 0;
        unsafe { GetWindowThreadProcessId(window, &mut process_id) };
        if process_id == current_process {
            return Some(window);
        }
    }
}

#[cfg(windows)]
fn write_wide(buffer: &mut [u16], value: &str) {
    if buffer.is_empty() {
        return;
    }
    let limit = buffer.len() - 1;
    let mut encoded = value.encode_utf16();
    for slot in buffer.iter_mut().take(limit) {
        match encoded.next() {
            Some(code_unit) => *slot = code_unit,
            None => break,
        }
    }
    buffer[buffer.len() - 1] = 0;
}

#[cfg(not(windows))]
pub fn show(_title: &str, _message: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_click_handler<F>(_handler: F) -> bool
where
    F: Fn() + 'static,
{
    false
}
