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

#[cfg(windows)]
pub fn remove_if_points_to_current_exe() -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;

    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_QUERY_VALUE, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW, RegOpenKeyExW,
    };

    const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const VALUE_NAME: &str = "LocalOCR";

    let sub_key: Vec<u16> = OsStr::new(RUN_KEY).encode_wide().chain(Some(0)).collect();
    let value_name: Vec<u16> = OsStr::new(VALUE_NAME)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut key: *mut core::ffi::c_void = std::ptr::null_mut();
    let open = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            sub_key.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if open == 2 {
        return Ok(());
    }
    if open != 0 {
        return Err(format!("无法读取开机启动项：{open}"));
    }

    let mut size: u32 = 0;
    let query = unsafe {
        RegGetValueW(
            key,
            std::ptr::null(),
            value_name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    let mut buffer = vec![0u16; (size as usize / 2).max(1)];
    let query = if query == 0 {
        unsafe {
            RegGetValueW(
                key,
                std::ptr::null(),
                value_name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr() as *mut core::ffi::c_void,
                &mut size,
            )
        }
    } else {
        query
    };
    unsafe { RegCloseKey(key) };
    if query != 0 {
        return Ok(());
    }

    let command = String::from_utf16_lossy(&buffer)
        .trim_matches(char::from(0))
        .to_string();
    let registered_path = executable_from_command(&command).map(PathBuf::from);
    let current_exe = std::env::current_exe().ok().map(|p| normalize_path(&p));
    if let (Some(registered), Some(current)) = (registered_path, current_exe)
        && normalize_path(&registered) == current
    {
        apply(false)?;
    }
    Ok(())
}

#[cfg(windows)]
fn executable_from_command(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        return rest
            .split('"')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    trimmed
        .split_whitespace()
        .next()
        .map(|token| token.trim_end_matches(".exe").to_string() + ".exe")
}

#[cfg(windows)]
fn normalize_path(path: &std::path::Path) -> std::path::PathBuf {
    path.components()
        .fold(std::path::PathBuf::new(), |mut acc, comp| {
            let lowered: std::ffi::OsString =
                comp.as_os_str().to_string_lossy().to_lowercase().into();
            acc.push(lowered);
            acc
        })
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn extracts_executable_from_quoted_and_bare_commands() {
        assert_eq!(
            super::executable_from_command("\"E:\\Apps\\LocalOCR\\LocalOCR.exe\" --autostart"),
            Some("E:\\Apps\\LocalOCR\\LocalOCR.exe".to_string())
        );
        assert_eq!(
            super::executable_from_command("C:\\LocalOCR.exe --autostart"),
            Some("C:\\LocalOCR.exe".to_string())
        );
    }
}
