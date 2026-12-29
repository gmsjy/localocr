use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("无法访问剪贴板：{e}"))?;
    clipboard
        .set_text(text.to_string())
        .map_err(|e| format!("写入剪贴板失败：{e}"))?;
    record_self_write(text);
    Ok(())
}

pub fn set_clipboard_table(html: &str, tsv_text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        for attempt in 0..4 {
            match set_html_clipboard_win32(html, tsv_text) {
                Ok(()) => {
                    record_self_write(tsv_text);
                    return Ok(());
                }
                Err(error) => {
                    if attempt == 3 {
                        return Err(format!("写入表格剪贴板失败：{error}"));
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
        }
        Err("写入表格剪贴板失败".into())
    }
    #[cfg(not(windows))]
    {
        set_clipboard_text(tsv_text)
    }
}

#[cfg(windows)]
fn set_html_clipboard_win32(html: &str, plain_text: &str) -> Result<(), String> {
    use std::ptr::copy_nonoverlapping;
    use windows_sys::Win32::Foundation::{GetLastError, GlobalFree, HANDLE};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }

    unsafe fn put_bytes(format: u32, bytes: &[u8]) -> Result<(), String> {
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if handle.is_null() {
                return Err("GlobalAlloc 失败".into());
            }
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                GlobalFree(handle);
                return Err("GlobalLock 失败".into());
            }
            copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            GlobalUnlock(handle);
            if SetClipboardData(format, handle as HANDLE).is_null() {
                GlobalFree(handle);
                return Err(format!("SetClipboardData 失败（格式 {format}）"));
            }
        }
        Ok(())
    }

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(format!("无法打开剪贴板（错误码 {}）", GetLastError()));
        }
        let _guard = ClipboardGuard;
        if EmptyClipboard() == 0 {
            return Err("清空剪贴板失败".into());
        }

        let format_name: Vec<u16> = "HTML Format\0".encode_utf16().collect();
        let html_format = RegisterClipboardFormatW(format_name.as_ptr());
        if html_format != 0 {
            let html_bytes = build_cf_html(html).into_bytes();
            put_bytes(html_format, &html_bytes)?;
        }

        let wide: Vec<u16> = plain_text.encode_utf16().chain(Some(0)).collect();
        let wide_bytes: &[u8] =
            std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
        put_bytes(CF_UNICODETEXT as u32, wide_bytes)?;
    }
    let _ = &html[..];
    Ok(())
}

#[cfg(windows)]
fn build_cf_html(fragment_html: &str) -> String {
    let full = format!(
        "<html><body style=\"margin:0;font-family:Calibri,'Microsoft YaHei',sans-serif;\"><!--StartFragment-->{fragment_html}<!--EndFragment--></body></html>"
    );
    let header_placeholder = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";
    let start_html = header_placeholder.len();
    let start_fragment =
        full.find("<!--StartFragment-->").unwrap_or(0) + "<!--StartFragment-->".len();
    let end_fragment = full.find("<!--EndFragment-->").unwrap_or(full.len());
    let start_fragment_abs = start_html + start_fragment;
    let end_fragment_abs = start_html + end_fragment;
    let end_html = start_html + full.len();
    let header = format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment_abs:010}\r\nEndFragment:{end_fragment_abs:010}\r\n"
    );
    format!("{header}{full}\0")
}

fn self_writes() -> &'static Mutex<VecDeque<(String, Instant)>> {
    static SLOT: OnceLock<Mutex<VecDeque<(String, Instant)>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn record_self_write(text: &str) {
    let now = Instant::now();
    if let Ok(mut list) = self_writes().lock() {
        list.retain(|(_, at)| now.duration_since(*at) < Duration::from_secs(30));
        list.push_back((text.to_string(), now));
        while list.len() > 32 {
            list.pop_front();
        }
    }
}

pub fn is_recent_self_write(text: &str) -> bool {
    let now = Instant::now();
    if let Ok(mut list) = self_writes().lock() {
        list.retain(|(_, at)| now.duration_since(*at) < Duration::from_secs(30));
        if let Some(pos) = list.iter().position(|(entry, _)| entry == text) {
            list.remove(pos);
            return true;
        }
    }
    false
}

pub fn read_clipboard_text() -> Option<String> {
    for attempt in 0..4 {
        if let Ok(mut clipboard) = arboard::Clipboard::new() {
            if let Ok(text) = clipboard.get_text() {
                return Some(text);
            }
        }
        if attempt < 3 {
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    None
}

#[cfg(windows)]
pub fn clipboard_sequence_number() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
pub fn clipboard_sequence_number() -> u32 {
    0
}

#[cfg(windows)]
pub fn is_window_alive(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd as *mut core::ffi::c_void) != 0
    }
}

#[cfg(not(windows))]
pub fn is_window_alive(hwnd: isize) -> bool {
    hwnd != 0
}

#[cfg(windows)]
pub fn is_own_process_window(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if !is_window_alive(hwnd) {
        return false;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd as *mut core::ffi::c_void, &mut pid);
    }
    pid == std::process::id()
}

#[cfg(not(windows))]
pub fn is_own_process_window(_hwnd: isize) -> bool {
    false
}

pub fn external_foreground_window() -> Option<isize> {
    let fg = crate::window_focus::foreground_window()?;
    if is_own_process_window(fg) {
        None
    } else {
        Some(fg)
    }
}

#[cfg(windows)]
pub fn modifiers_released() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
        VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    };
    let keys = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ];
    for vk in keys {
        let state = unsafe { GetAsyncKeyState(vk as i32) };
        if (state as u16 & 0x8000) != 0 {
            return false;
        }
    }
    true
}

#[cfg(not(windows))]
pub fn modifiers_released() -> bool {
    true
}

pub fn wait_for_modifiers_released(max_wait: Duration) {
    let start = Instant::now();
    while !modifiers_released() && start.elapsed() < max_wait {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
pub fn send_ctrl_v() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_CONTROL,
    };

    let make = |vk: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let mut inputs = [
        make(VK_CONTROL, 0),
        make(b'V' as u16, 0),
        make(b'V' as u16, KEYEVENTF_KEYUP),
        make(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_mut_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

#[cfg(not(windows))]
pub fn send_ctrl_v() {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteAttempt {
    Sent,
    NoTargetWindow,
    TargetNotForeground,
}

pub fn paste_into_target(target: Option<isize>) -> PasteAttempt {
    let Some(target) = target.filter(|hwnd| is_window_alive(*hwnd)) else {
        return PasteAttempt::NoTargetWindow;
    };
    if is_own_process_window(target) {
        return PasteAttempt::NoTargetWindow;
    }

    wait_for_modifiers_released(Duration::from_millis(2500));
    crate::window_focus::activate_window(target);

    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        if crate::window_focus::foreground_window() == Some(target) {
            break;
        }
        crate::window_focus::activate_window(target);
        std::thread::sleep(Duration::from_millis(30));
    }

    if crate::window_focus::foreground_window() != Some(target) {
        return PasteAttempt::TargetNotForeground;
    }
    wait_for_modifiers_released(Duration::from_millis(1500));
    std::thread::sleep(Duration::from_millis(40));
    send_ctrl_v();
    PasteAttempt::Sent
}

#[cfg(all(test, windows))]
mod tests {
    use super::{build_cf_html, set_clipboard_table};

    #[test]
    fn cf_html_offsets_are_valid_and_clipboard_carries_html_and_text() {
        let fragment = "<table><tr><td>单元格</td></tr></table>";
        let html = build_cf_html(fragment);
        let start_html: usize = html
            .lines()
            .find_map(|l| l.strip_prefix("StartHTML:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let end_html: usize = html
            .lines()
            .find_map(|l| l.strip_prefix("EndHTML:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let start_fragment: usize = html
            .lines()
            .find_map(|l| l.strip_prefix("StartFragment:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let end_fragment: usize = html
            .lines()
            .find_map(|l| l.strip_prefix("EndFragment:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        let bytes = html.as_bytes();
        assert_eq!(end_html, bytes.len() - 1); // excluding NUL
        assert_eq!(&bytes[start_fragment..end_fragment], fragment.as_bytes());
        assert!(start_html >= 100);
        assert_eq!(end_html, start_html + (bytes.len() - 1 - start_html));

        set_clipboard_table(fragment, "单元格\r\n").expect("set clipboard table");
        assert_eq!(super::read_clipboard_text().as_deref(), Some("单元格\r\n"));

        // Verify the native HTML Format clipboard payload (what Excel/Word read first).
        unsafe {
            use windows_sys::Win32::System::DataExchange::{
                CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW,
            };
            use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
            use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
            let name: Vec<u16> = "HTML Format\0".encode_utf16().collect();
            let fmt = RegisterClipboardFormatW(name.as_ptr());
            assert!(fmt != 0);
            assert!(IsClipboardFormatAvailable(fmt) != 0);
            assert!(IsClipboardFormatAvailable(CF_UNICODETEXT as u32) != 0);
            assert!(OpenClipboard(std::ptr::null_mut()) != 0);
            let h = GetClipboardData(fmt);
            assert!(!h.is_null());
            let ptr = GlobalLock(h);
            let cstr = std::ffi::CStr::from_ptr(ptr as *const std::ffi::c_char);
            let got = std::str::from_utf8(cstr.to_bytes()).unwrap();
            GlobalUnlock(h);
            CloseClipboard();
            let read_sf: usize = got
                .lines()
                .find_map(|l| l.strip_prefix("StartFragment:"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let read_ef: usize = got
                .lines()
                .find_map(|l| l.strip_prefix("EndFragment:"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_eq!(&got.as_bytes()[read_sf..read_ef], fragment.as_bytes());
        }
    }
}
