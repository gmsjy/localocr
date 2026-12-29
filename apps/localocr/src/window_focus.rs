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
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SW_RESTORE,
        SetForegroundWindow, ShowWindow,
    };

    if window == 0 {
        return false;
    }
    let hwnd = window as *mut core::ffi::c_void;
    unsafe {
        if GetForegroundWindow() == hwnd {
            return true;
        }
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        let current_thread = GetCurrentThreadId();
        let fg = GetForegroundWindow();
        let target_thread = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
        let fg_thread = if fg.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        };
        if fg_thread != 0 && fg_thread != current_thread {
            AttachThreadInput(current_thread, fg_thread, 1);
        }
        if target_thread != 0 && target_thread != current_thread && target_thread != fg_thread {
            AttachThreadInput(current_thread, target_thread, 1);
        }
        BringWindowToTop(hwnd);
        let result = SetForegroundWindow(hwnd);
        if fg_thread != 0 && fg_thread != current_thread {
            AttachThreadInput(current_thread, fg_thread, 0);
        }
        if target_thread != 0 && target_thread != current_thread && target_thread != fg_thread {
            AttachThreadInput(current_thread, target_thread, 0);
        }
        result != 0
    }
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

#[cfg(windows)]
pub fn install_repaint_guards(ui: &crate::AppWindow) {
    use slint::ComponentHandle;
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit};

    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_window, event| {
        match event {
            winit::event::WindowEvent::Occluded(false)
            | winit::event::WindowEvent::Focused(true) => {
                if let Some(ui) = weak.upgrade() {
                    force_full_repaint(&ui);
                }
            }
            winit::event::WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                if let Some(ui) = weak.upgrade() {
                    force_full_repaint(&ui);
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

#[cfg(not(windows))]
pub fn install_repaint_guards(_ui: &crate::AppWindow) {}

pub fn force_full_repaint(ui: &crate::AppWindow) {
    use slint::ComponentHandle;
    use std::sync::atomic::{AtomicBool, Ordering};

    static PULSE: AtomicBool = AtomicBool::new(false);

    #[cfg(windows)]
    {
        use slint::winit_030::{WinitWindowAccessor, winit};
        use winit::raw_window_handle::HasWindowHandle;

        ui.window().with_winit_window(|winit_window| {
            if let Ok(handle) = winit_window.window_handle() {
                let window_handle = handle.as_raw();
                if let winit::raw_window_handle::RawWindowHandle::Win32(win32) = window_handle {
                    unsafe {
                        windows_sys::Win32::Graphics::Gdi::InvalidateRect(
                            win32.hwnd.get() as *mut core::ffi::c_void,
                            std::ptr::null(),
                            0,
                        );
                    }
                }
            }
            winit_window.request_redraw();
        });
    }
    let base = slint::Color::from_rgb_u8(0xF4, 0xF6, 0xFA);
    let alternate = slint::Color::from_rgb_u8(0xF4, 0xF6, 0xFB);
    let next = if PULSE.fetch_xor(true, Ordering::Relaxed) {
        base
    } else {
        alternate
    };
    ui.set_window_bg(next);
    ui.window().request_redraw();
}

#[cfg(windows)]
pub fn native_main_window_handle(ui: &crate::AppWindow) -> Option<*mut core::ffi::c_void> {
    use slint::ComponentHandle;
    use slint::winit_030::{WinitWindowAccessor, winit};
    use winit::raw_window_handle::HasWindowHandle;

    ui.window().with_winit_window(|winit_window| {
        let handle = winit_window.window_handle().ok()?;
        match handle.as_raw() {
            winit::raw_window_handle::RawWindowHandle::Win32(win32) => {
                Some(win32.hwnd.get() as *mut core::ffi::c_void)
            }
            _ => None,
        }
    })?
}

#[cfg(not(windows))]
pub fn native_main_window_handle(_ui: &crate::AppWindow) -> Option<*mut core::ffi::c_void> {
    None
}
