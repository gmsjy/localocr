#[cfg(windows)]
pub fn apply(enabled: bool) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    };

    const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const VALUE_NAME: &str = "LocalOCR";

    let command = if enabled {
        let executable =
            std::env::current_exe().map_err(|error| format!("无法定位程序路径：{error}"))?;
        Some(format!("\"{}\" --autostart", executable.display()))
    } else {
        None
    };
    let sub_key: Vec<u16> = OsStr::new(RUN_KEY).encode_wide().chain(Some(0)).collect();
    let value_name: Vec<u16> = OsStr::new(VALUE_NAME)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut key: *mut core::ffi::c_void = std::ptr::null_mut();
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            sub_key.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut key,
        )
    };
    if result != 0 {
        return Err(format!("无法打开开机启动项：{result}"));
    }

    let outcome = if enabled {
        let command = command.as_deref().unwrap_or_default();
        let value: Vec<u16> = OsStr::new(&command).encode_wide().chain(Some(0)).collect();
        unsafe {
            RegSetValueExW(
                key,
                value_name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr() as *const u8,
                (value.len() * 2) as u32,
            )
        }
    } else {
        unsafe { RegDeleteValueW(key, value_name.as_ptr()) }
    };
    unsafe { windows_sys::Win32::System::Registry::RegCloseKey(key) };

    if outcome == 0 || (!enabled && outcome == 2) {
        Ok(())
    } else {
        Err(format!("更新开机启动项失败：{outcome}"))
    }
}

#[cfg(not(windows))]
pub fn apply(_enabled: bool) -> Result<(), String> {
    Ok(())
}
