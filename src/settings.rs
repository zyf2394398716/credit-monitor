use crate::model::Provider;
use serde::{Deserialize, Serialize};
use std::path::Path;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct Hotkey {
    pub mods: u32,
    pub key: u32,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Look {
    Auto,
    Light,
    Dark,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub hotkey: Hotkey,
    pub look: Look,
    /// 分家查看，一次只看一家；否则是总览
    pub split: bool,
    /// 分家查看时选中的那一家
    pub provider: Provider,
    pub pinned: bool,
    /// 呼出时，离上次读取超过这么多分钟就主动读一次；0 是不读
    pub refresh_minutes: u32,
    pub position: Option<(i32, i32)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { hotkey: Hotkey { mods: MOD_CONTROL.0 | MOD_ALT.0, key: b'Q' as u32 }, look: Look::Auto, split: false, provider: Provider::Claude, pinned: false, refresh_minutes: 5, position: None }
    }
}

impl Settings {
    pub fn showing(&self) -> Option<Provider> {
        self.split.then_some(self.provider)
    }

    pub fn load(data: &Path) -> Settings {
        std::fs::read_to_string(data.join("settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, data: &Path) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::create_dir_all(data).and_then(|_| std::fs::write(data.join("settings.json"), text));
        }
    }
}

impl Hotkey {
    /// 单按字母会抢走正常打字，所以除了 F 键都要带 Ctrl、Alt 或 Win。
    pub fn is_usable(&self) -> bool {
        self.mods & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_WIN.0) != 0 || (VK_F1.0 as u32..=VK_F24.0 as u32).contains(&self.key)
    }

    pub fn names(&self) -> Vec<String> {
        let mut out: Vec<String> = [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")]
            .iter()
            .filter(|(m, _)| self.mods & m.0 != 0)
            .map(|(_, name)| name.to_string())
            .collect();
        out.push(key_name(self.key));
        out
    }
}

fn key_name(key: u32) -> String {
    match key {
        0x30..=0x39 | 0x41..=0x5A => char::from(key as u8).to_string(),
        0x70..=0x87 => format!("F{}", key - 0x6F),
        _ => unsafe {
            let scan = MapVirtualKeyW(key, MAPVK_VK_TO_VSC_EX);
            let extended = matches!(VIRTUAL_KEY(key as u16), VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE);
            let mut name = [0u16; 32];
            let n = GetKeyNameTextW(((scan & 0xFF) << 16 | (extended as u32) << 24) as i32, &mut name);
            if n > 0 { String::from_utf16_lossy(&name[..n as usize]) } else { format!("键 {key}") }
        },
    }
}

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const NAME: PCWSTR = w!("CreditMonitor");

pub fn autostart() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

pub fn set_autostart(on: bool) -> bool {
    unsafe {
        if !on {
            return RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) == ERROR_SUCCESS;
        }
        let Ok(exe) = std::env::current_exe() else { return false };
        let command = HSTRING::from(format!("\"{}\" --tray", exe.display()));
        let bytes = (command.len() + 1) * 2;
        RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(command.as_ptr().cast()), bytes as u32) == ERROR_SUCCESS
    }
}

pub fn system_is_dark() -> bool {
    let mut light = 1u32;
    let mut size = 4u32;
    unsafe {
        let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let _ = RegGetValueW(HKEY_CURRENT_USER, key, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some((&raw mut light).cast()), Some(&mut size));
    }
    light == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys() {
        let q = Settings::default().hotkey;
        assert_eq!(q.names(), ["Ctrl", "Alt", "Q"]);
        assert!(q.is_usable());
        assert!(!Hotkey { mods: MOD_SHIFT.0, key: b'Q' as u32 }.is_usable());
        assert!(Hotkey { mods: 0, key: VK_F8.0 as u32 }.is_usable());
        let old: Settings = serde_json::from_str(r#"{"pinned":true}"#).unwrap();
        assert!(old.pinned && old.hotkey == q && old.showing().is_none());
    }
}
