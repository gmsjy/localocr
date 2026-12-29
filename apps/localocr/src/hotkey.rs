use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};

pub const DEFAULT_QUICK_HOTKEY: &str = "Ctrl+Alt+O";
pub const DEFAULT_ENGINE_HOTKEY: &str = "Ctrl+Shift+O";
pub const DEFAULT_HISTORY_HOTKEY: &str = "Ctrl+Alt+H";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    QuickText = 0,
    EngineCapture = 1,
    History = 2,
}

impl HotkeyAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::QuickText => "快速文字截图",
            Self::EngineCapture => "选引擎截图",
            Self::History => "历史与剪贴板面板",
        }
    }
}

pub fn parse_hotkey(input: &str) -> Result<HotKey, String> {
    let normalized = input.trim().to_lowercase().replace(' ', "");
    if normalized.is_empty() {
        return Err("快捷键不能为空".into());
    }
    let mut mods = Modifiers::empty();
    let mut key: Option<Code> = None;
    for part in normalized.split('+').filter(|p| !p.is_empty()) {
        match part {
            "ctrl" | "control" | "ctrlleft" | "ctrlright" => mods |= Modifiers::CONTROL,
            "alt" => mods |= Modifiers::ALT,
            "shift" => mods |= Modifiers::SHIFT,
            "win" | "meta" | "super" | "cmd" => mods |= Modifiers::META,
            other => {
                if key.is_some() {
                    return Err("快捷键只能包含一个主键".into());
                }
                key = Some(parse_main_key(other)?);
            }
        }
    }
    let key = key.ok_or_else(|| "快捷键缺少主键（如字母、数字或 F1-F12）".to_string())?;
    if !mods.intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT | Modifiers::META)
        && !matches!(
            key,
            Code::F1
                | Code::F2
                | Code::F3
                | Code::F4
                | Code::F5
                | Code::F6
                | Code::F7
                | Code::F8
                | Code::F9
                | Code::F10
                | Code::F11
                | Code::F12
                | Code::F13
                | Code::F14
                | Code::F15
                | Code::F16
                | Code::F17
                | Code::F18
                | Code::F19
                | Code::F20
                | Code::F21
                | Code::F22
                | Code::F23
                | Code::F24
                | Code::PrintScreen
        )
    {
        return Err(
            "为避免打字时误触，请使用 Ctrl/Alt/Shift 组合键，或 F1-F12、PrintScreen 功能键".into(),
        );
    }
    if (mods == Modifiers::CONTROL
        && matches!(
            key,
            Code::KeyC | Code::KeyV | Code::KeyX | Code::KeyA | Code::KeyZ | Code::KeyS | Code::Tab
        ))
        || (mods == Modifiers::ALT && key == Code::F4)
        || (mods == Modifiers::ALT && key == Code::Space)
    {
        return Err("该组合键属于系统复制/粘贴/窗口关闭等常用操作，请换一个组合".into());
    }
    Ok(HotKey::new(Some(mods).filter(|m| !m.is_empty()), key))
}

fn parse_main_key(part: &str) -> Result<Code, String> {
    let code = match part {
        "a" => Code::KeyA,
        "b" => Code::KeyB,
        "c" => Code::KeyC,
        "d" => Code::KeyD,
        "e" => Code::KeyE,
        "f" => Code::KeyF,
        "g" => Code::KeyG,
        "h" => Code::KeyH,
        "i" => Code::KeyI,
        "j" => Code::KeyJ,
        "k" => Code::KeyK,
        "l" => Code::KeyL,
        "m" => Code::KeyM,
        "n" => Code::KeyN,
        "o" => Code::KeyO,
        "p" => Code::KeyP,
        "q" => Code::KeyQ,
        "r" => Code::KeyR,
        "s" => Code::KeyS,
        "t" => Code::KeyT,
        "u" => Code::KeyU,
        "v" => Code::KeyV,
        "w" => Code::KeyW,
        "x" => Code::KeyX,
        "y" => Code::KeyY,
        "z" => Code::KeyZ,
        "0" => Code::Digit0,
        "1" => Code::Digit1,
        "2" => Code::Digit2,
        "3" => Code::Digit3,
        "4" => Code::Digit4,
        "5" => Code::Digit5,
        "6" => Code::Digit6,
        "7" => Code::Digit7,
        "8" => Code::Digit8,
        "9" => Code::Digit9,
        "f1" => Code::F1,
        "f2" => Code::F2,
        "f3" => Code::F3,
        "f4" => Code::F4,
        "f5" => Code::F5,
        "f6" => Code::F6,
        "f7" => Code::F7,
        "f8" => Code::F8,
        "f9" => Code::F9,
        "f10" => Code::F10,
        "f11" => Code::F11,
        "f12" => Code::F12,
        "f13" => Code::F13,
        "f14" => Code::F14,
        "f15" => Code::F15,
        "f16" => Code::F16,
        "f17" => Code::F17,
        "f18" => Code::F18,
        "f19" => Code::F19,
        "f20" => Code::F20,
        "space" | "空格" => Code::Space,
        "printscreen" | "prtsc" | "截图键" => Code::PrintScreen,
        "insert" | "ins" => Code::Insert,
        "delete" | "del" => Code::Delete,
        "home" => Code::Home,
        "end" => Code::End,
        "pageup" => Code::PageUp,
        "pagedown" => Code::PageDown,
        "up" => Code::ArrowUp,
        "down" => Code::ArrowDown,
        "left" => Code::ArrowLeft,
        "right" => Code::ArrowRight,
        "tab" => Code::Tab,
        "backquote" | "`" | "~" => Code::Backquote,
        "minus" | "-" => Code::Minus,
        "equal" | "=" => Code::Equal,
        "comma" | "," => Code::Comma,
        "period" | "." => Code::Period,
        "slash" | "/" => Code::Slash,
        "semicolon" | ";" => Code::Semicolon,
        _ => {
            return Err(format!(
                "暂不支持按键：{part}（支持字母、数字、F1-F12、空格等）"
            ));
        }
    };
    Ok(code)
}

pub fn format_hotkey(hotkey: HotKey) -> String {
    let mut parts = Vec::new();
    if hotkey.mods.contains(Modifiers::CONTROL) {
        parts.push("Ctrl");
    }
    if hotkey.mods.contains(Modifiers::ALT) {
        parts.push("Alt");
    }
    if hotkey.mods.contains(Modifiers::SHIFT) {
        parts.push("Shift");
    }
    if hotkey.mods.intersects(Modifiers::META | Modifiers::META) {
        parts.push("Win");
    }
    parts.push(key_name(hotkey.key));
    parts.join("+")
}

pub fn canonical_hotkey(input: &str) -> Result<String, String> {
    parse_hotkey(input).map(format_hotkey)
}

fn key_name(code: Code) -> &'static str {
    match code {
        Code::KeyA => "A",
        Code::KeyB => "B",
        Code::KeyC => "C",
        Code::KeyD => "D",
        Code::KeyE => "E",
        Code::KeyF => "F",
        Code::KeyG => "G",
        Code::KeyH => "H",
        Code::KeyI => "I",
        Code::KeyJ => "J",
        Code::KeyK => "K",
        Code::KeyL => "L",
        Code::KeyM => "M",
        Code::KeyN => "N",
        Code::KeyO => "O",
        Code::KeyP => "P",
        Code::KeyQ => "Q",
        Code::KeyR => "R",
        Code::KeyS => "S",
        Code::KeyT => "T",
        Code::KeyU => "U",
        Code::KeyV => "V",
        Code::KeyW => "W",
        Code::KeyX => "X",
        Code::KeyY => "Y",
        Code::KeyZ => "Z",
        Code::Digit0 => "0",
        Code::Digit1 => "1",
        Code::Digit2 => "2",
        Code::Digit3 => "3",
        Code::Digit4 => "4",
        Code::Digit5 => "5",
        Code::Digit6 => "6",
        Code::Digit7 => "7",
        Code::Digit8 => "8",
        Code::Digit9 => "9",
        Code::F1 => "F1",
        Code::F2 => "F2",
        Code::F3 => "F3",
        Code::F4 => "F4",
        Code::F5 => "F5",
        Code::F6 => "F6",
        Code::F7 => "F7",
        Code::F8 => "F8",
        Code::F9 => "F9",
        Code::F10 => "F10",
        Code::F11 => "F11",
        Code::F12 => "F12",
        Code::F13 => "F13",
        Code::F14 => "F14",
        Code::F15 => "F15",
        Code::F16 => "F16",
        Code::F17 => "F17",
        Code::F18 => "F18",
        Code::F19 => "F19",
        Code::F20 => "F20",
        Code::F21 => "F21",
        Code::F22 => "F22",
        Code::F23 => "F23",
        Code::F24 => "F24",
        Code::Space => "Space",
        Code::PrintScreen => "PrintScreen",
        Code::Insert => "Insert",
        Code::Delete => "Delete",
        Code::Home => "Home",
        Code::End => "End",
        Code::PageUp => "PageUp",
        Code::PageDown => "PageDown",
        Code::ArrowUp => "Up",
        Code::ArrowDown => "Down",
        Code::ArrowLeft => "Left",
        Code::ArrowRight => "Right",
        Code::Tab => "Tab",
        Code::Backquote => "`",
        Code::Minus => "-",
        Code::Equal => "=",
        Code::Comma => ",",
        Code::Period => ".",
        Code::Slash => "/",
        Code::Semicolon => ";",
        _ => "Key",
    }
}

pub fn hotkey_triple(quick: &str, engine: &str, history: &str) -> Result<[HotKey; 3], String> {
    let result = [
        parse_hotkey(quick).map_err(|e| format!("快速文字快捷键：{e}"))?,
        parse_hotkey(engine).map_err(|e| format!("选引擎快捷键：{e}"))?,
        parse_hotkey(history).map_err(|e| format!("历史面板快捷键：{e}"))?,
    ];
    let labels = [
        HotkeyAction::QuickText.label(),
        HotkeyAction::EngineCapture.label(),
        HotkeyAction::History.label(),
    ];
    for i in 0..3 {
        for j in (i + 1)..3 {
            if result[i].mods == result[j].mods && result[i].key == result[j].key {
                return Err(format!(
                    "{} 与 {} 不能使用同一个快捷键",
                    labels[i], labels[j]
                ));
            }
        }
    }
    Ok(result)
}

enum HotkeyCmd {
    Apply {
        hotkeys: [HotKey; 3],
        reply: mpsc::Sender<Result<[u32; 3], String>>,
    },
}

pub struct HotkeyService {
    cmd_tx: Mutex<mpsc::Sender<HotkeyCmd>>,
}

impl HotkeyService {
    pub fn start<F>(mut on_action: F) -> Arc<Self>
    where
        F: FnMut(HotkeyAction) + Send + 'static,
    {
        let (cmd_tx, cmd_rx) = mpsc::channel::<HotkeyCmd>();

        thread::Builder::new()
            .name("localocr-hotkey-manager".to_string())
            .spawn(move || {
                let mut manager: Option<GlobalHotKeyManager> = None;
                let mut registered_ids = [0u32; 3];
                let mut registered_hotkeys: Vec<HotKey> = Vec::new();
                loop {
                    pump_windows_messages();
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        match cmd {
                            HotkeyCmd::Apply { hotkeys, reply } => {
                                let outcome =
                                    apply_hotkeys(&mut manager, &mut registered_hotkeys, &hotkeys);
                                match &outcome {
                                    Ok(ids) => {
                                        registered_ids = *ids;
                                    }
                                    Err(_) => {}
                                }
                                let _ = reply.send(outcome);
                            }
                        }
                    }

                    let mut handled_event = false;
                    if let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
                        handled_event = true;
                        if event.state == HotKeyState::Pressed && registered_ids.contains(&event.id)
                        {
                            let action = if event.id == registered_ids[0] {
                                HotkeyAction::QuickText
                            } else if event.id == registered_ids[1] {
                                HotkeyAction::EngineCapture
                            } else {
                                HotkeyAction::History
                            };
                            on_action(action);
                        }
                    }
                    pump_windows_messages();
                    if !handled_event {
                        thread::sleep(Duration::from_millis(15));
                    }
                }
            })
            .expect("failed to spawn hotkey manager thread");

        Arc::new(Self {
            cmd_tx: Mutex::new(cmd_tx),
        })
    }

    pub fn apply(&self, quick: &str, engine: &str, history: &str) -> Result<[String; 3], String> {
        let hotkeys = hotkey_triple(quick, engine, history)?;
        let labels = [
            format_hotkey(hotkeys[0]),
            format_hotkey(hotkeys[1]),
            format_hotkey(hotkeys[2]),
        ];
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(HotkeyCmd::Apply {
                hotkeys,
                reply: reply_tx,
            })
            .map_err(|_| "快捷键服务未在运行".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "快捷键注册超时".to_string())??;
        Ok(labels)
    }
}

#[cfg(windows)]
fn pump_windows_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(windows))]
fn pump_windows_messages() {}

fn apply_hotkeys(
    manager_slot: &mut Option<GlobalHotKeyManager>,
    registered_hotkeys: &mut Vec<HotKey>,
    hotkeys: &[HotKey; 3],
) -> Result<[u32; 3], String> {
    if manager_slot.is_none() {
        *manager_slot =
            Some(GlobalHotKeyManager::new().map_err(|e| format!("无法初始化快捷键管理器：{e}"))?);
    }
    let manager = manager_slot.as_ref().unwrap();

    let previous = registered_hotkeys.clone();
    for hk in &previous {
        let _ = manager.unregister(*hk);
    }
    registered_hotkeys.clear();

    let mut registered = Vec::new();
    for hk in hotkeys {
        if let Err(err) = manager.register(*hk) {
            for added in &registered {
                let _ = manager.unregister(*added);
            }
            for old in &previous {
                let _ = manager.register(*old);
            }
            *registered_hotkeys = previous;
            return Err(match err {
                global_hotkey::Error::AlreadyRegistered(_) => {
                    format!("{} 已被其他软件占用", format_hotkey(*hk))
                }
                other => format!("注册 {} 失败：{other}", format_hotkey(*hk)),
            });
        }
        registered.push(*hk);
    }
    *registered_hotkeys = registered;
    let ids = [hotkeys[0].id(), hotkeys[1].id(), hotkeys[2].id()];
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_common_combinations() {
        assert_eq!(canonical_hotkey("ctrl+alt+o").unwrap(), "Ctrl+Alt+O");
        assert_eq!(
            canonical_hotkey(" Shift + Ctrl + H ").unwrap(),
            "Ctrl+Shift+H"
        );
        assert_eq!(canonical_hotkey("alt + f9").unwrap(), "Alt+F9");
        assert_eq!(canonical_hotkey("F8").unwrap(), "F8");
        assert_eq!(
            canonical_hotkey("Ctrl + Alt + PrintScreen").unwrap(),
            "Ctrl+Alt+PrintScreen"
        );
    }

    #[test]
    fn rejects_plain_letters_and_empty_input_to_prevent_typing_interference() {
        assert!(parse_hotkey("O").is_err());
        assert!(parse_hotkey("Ctrl").is_err());
        assert!(parse_hotkey("").is_err());
        assert!(parse_hotkey("Ctrl+NotAKey").is_err());
    }

    #[test]
    fn triple_rejects_duplicates_in_any_order() {
        assert!(hotkey_triple("Ctrl+Alt+O", "alt+ctrl+o", "Ctrl+Alt+H").is_err());
        assert!(hotkey_triple("Ctrl+Alt+O", "Ctrl+Shift+O", "Ctrl+Alt+H").is_ok());
    }
}
