//! 可选的全局热键：立即休息、暂停/继续。默认都不注册。

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};

use crate::config::Config;
use crate::hotkey::Hotkey;

pub const ID_BREAK_NOW: i32 = 1;
pub const ID_TOGGLE_PAUSE: i32 = 2;

/// 按当前配置注册两个全局热键。返回注册失败的组合键文字。
pub fn register_all(hwnd: HWND, cfg: &Config) -> Vec<String> {
    let mut failed = Vec::new();
    register_one(hwnd, ID_BREAK_NOW, cfg.hotkey_break_now, &mut failed);
    register_one(hwnd, ID_TOGGLE_PAUSE, cfg.hotkey_toggle_pause, &mut failed);
    failed
}

pub fn unregister_all(hwnd: HWND) {
    unsafe {
        UnregisterHotKey(hwnd, ID_BREAK_NOW);
        UnregisterHotKey(hwnd, ID_TOGGLE_PAUSE);
    }
}

fn register_one(hwnd: HWND, id: i32, hotkey: Option<Hotkey>, failed: &mut Vec<String>) {
    let Some(hotkey) = hotkey else {
        return;
    };
    let ok = unsafe {
        RegisterHotKey(
            hwnd,
            id,
            hotkey.to_register_mods(),
            u32::from(hotkey.to_register_vk()),
        ) != 0
    };
    if !ok {
        failed.push(hotkey.to_string());
    }
}
