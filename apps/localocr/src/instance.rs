pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

pub fn acquire() -> Result<Option<SingleInstanceGuard>, std::io::Error> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FindWindowW, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow,
            ShowWindow,
        };

        let name = wide("Local\\LocalOCR.MainWindow");
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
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
            return Ok(None);
        }
        Ok(Some(SingleInstanceGuard { handle }))
    }

    #[cfg(not(windows))]
    {
        Ok(Some(SingleInstanceGuard))
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}
