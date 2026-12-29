#[cfg(windows)]
const MUTEX_NAME: &str = "Local\\LocalOCR.MainWindow";
#[cfg(windows)]
const SHOW_EVENT_NAME: &str = "Local\\LocalOCR.ShowMainWindow";

pub struct SingleInstanceGuard {
    #[cfg(windows)]
    mutex_handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    event_handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

impl SingleInstanceGuard {
    #[cfg(windows)]
    pub fn event_handle_value(&self) -> isize {
        self.event_handle as isize
    }
}

pub fn acquire() -> Result<Option<SingleInstanceGuard>, std::io::Error> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW};

        let mutex_name = wide(MUTEX_NAME);
        let mutex_handle = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        if mutex_handle.is_null() || mutex_handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(mutex_handle);
            }
            notify_existing_instance();
            return Ok(None);
        }

        let event_name = wide(SHOW_EVENT_NAME);
        let event_handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, event_name.as_ptr()) };
        if event_handle.is_null() {
            let error = std::io::Error::last_os_error();
            unsafe {
                CloseHandle(mutex_handle);
            }
            return Err(error);
        }

        Ok(Some(SingleInstanceGuard {
            mutex_handle,
            event_handle,
        }))
    }

    #[cfg(not(windows))]
    {
        Ok(Some(SingleInstanceGuard))
    }
}

#[cfg(windows)]
pub fn spawn_show_listener(
    event_handle_value: isize,
    ui: slint::Weak<crate::AppWindow>,
    controller: crate::controller::AppController,
) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let stop = Arc::new(AtomicBool::new(false));
    let stop_for_thread = Arc::clone(&stop);
    let spawn_result = std::thread::Builder::new()
        .name("localocr-single-instance".to_string())
        .spawn(move || {
            use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0};
            use windows_sys::Win32::System::Threading::{ResetEvent, WaitForSingleObject};

            let handle = event_handle_value as *mut core::ffi::c_void;
            loop {
                if stop_for_thread.load(Ordering::Relaxed) {
                    break;
                }
                let status = unsafe { WaitForSingleObject(handle, 500) };
                if status == WAIT_OBJECT_0 {
                    unsafe {
                        ResetEvent(handle);
                    }
                    let controller = controller.clone();
                    if ui
                        .upgrade_in_event_loop(move |ui| {
                            crate::show_main_window(&ui, &controller);
                        })
                        .is_err()
                    {
                        break;
                    }
                } else if status == WAIT_FAILED {
                    break;
                }
            }
        });
    if spawn_result.is_err() {
        stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(windows)]
fn notify_existing_instance() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow,
        ShowWindow,
    };

    let event_name = wide(SHOW_EVENT_NAME);
    let event_handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, event_name.as_ptr()) };
    if !event_handle.is_null() && event_handle != INVALID_HANDLE_VALUE {
        unsafe {
            SetEvent(event_handle);
            CloseHandle(event_handle);
        }
        return;
    }

    let title = wide("LocalOCR");
    let existing = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if !existing.is_null() {
        unsafe {
            if IsWindowVisible(existing) == 0 {
                ShowWindow(existing, SW_SHOW);
            } else if IsIconic(existing) != 0 {
                ShowWindow(existing, SW_RESTORE);
            }
            SetForegroundWindow(existing);
        }
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.event_handle);
            windows_sys::Win32::Foundation::CloseHandle(self.mutex_handle);
        }
    }
}

#[cfg(windows)]
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
