//! 平台无关的热键解析，以及和 Win32 热键控件、`RegisterHotKey` 的数值转换。
//!
//! 不依赖 `windows-sys`，修饰键和虚拟键码常量都定义在本模块，方便 Linux 上跑测试。

/// 热键控件修饰键：Shift。
pub const HOTKEYF_SHIFT: u16 = 1;
/// 热键控件修饰键：Ctrl。
pub const HOTKEYF_CONTROL: u16 = 2;
/// 热键控件修饰键：Alt。
pub const HOTKEYF_ALT: u16 = 4;
/// 热键控件扩展键标志。方向键、Insert、Delete、Home、End、PageUp、PageDown 会带上它。
const HOTKEYF_EXT: u16 = 8;

/// `RegisterHotKey` 的 Alt。
pub const MOD_ALT: u32 = 0x0001;
/// `RegisterHotKey` 的 Ctrl。
pub const MOD_CONTROL: u32 = 0x0002;
/// `RegisterHotKey` 的 Shift。
pub const MOD_SHIFT: u32 = 0x0004;
/// 按住不放时不重复触发。
pub const MOD_NOREPEAT: u32 = 0x4000;

const VK_CANCEL: u16 = 0x03;
const VK_PAUSE: u16 = 0x13;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
const VK_0: u16 = 0x30;
const VK_9: u16 = 0x39;
const VK_A: u16 = 0x41;
const VK_Z: u16 = 0x5A;
const VK_F1: u16 = 0x70;
const VK_F24: u16 = 0x87;

/// 一个组合键。不支持 Win 键；至少要有 Ctrl 或 Alt。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u16,
}

impl Hotkey {
    /// 默认紧急解锁组合键：Ctrl+Alt+Shift+F12。
    pub const DEFAULT_EMERGENCY: Self = Self {
        ctrl: true,
        alt: true,
        shift: true,
        vk: 0x7B,
    };

    /// 解析 `ctrl + alt + b` 这类写法。大小写不敏感，加号两侧空格可有可无。
    /// 只有 Shift、没有修饰键、包含 Win 或无法识别的按键都返回 `None`。
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut vk = None;
        for part in text.split('+') {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            if part.eq_ignore_ascii_case("ctrl") {
                if ctrl {
                    return None;
                }
                ctrl = true;
            } else if part.eq_ignore_ascii_case("alt") {
                if alt {
                    return None;
                }
                alt = true;
            } else if part.eq_ignore_ascii_case("shift") {
                if shift {
                    return None;
                }
                shift = true;
            } else if is_win_token(part) {
                return None;
            } else {
                if vk.is_some() {
                    return None;
                }
                vk = Some(parse_key(part)?);
            }
        }
        let vk = vk?;
        if !ctrl && !alt {
            return None;
        }
        Some(Self {
            ctrl,
            alt,
            shift,
            vk,
        })
    }

    /// 转成热键控件的 `HKM_GETHOTKEY` / `HKM_SETHOTKEY` 数值。
    /// 低字节是虚拟键码，高字节是 `HOTKEYF_*`。
    pub fn to_hotkey_ctl(self) -> u16 {
        let mut mods = 0;
        if self.shift {
            mods |= HOTKEYF_SHIFT;
        }
        if self.ctrl {
            mods |= HOTKEYF_CONTROL;
        }
        if self.alt {
            mods |= HOTKEYF_ALT;
        }
        if is_extended(self.vk) {
            mods |= HOTKEYF_EXT;
        }
        self.vk | (mods << 8)
    }

    /// 从热键控件数值还原。空值、只有 Shift、没有修饰键或不支持的键返回 `None`。
    /// `HOTKEYF_EXT` 被忽略，因此控件读回的扩展键仍能还原。
    pub fn from_hotkey_ctl(value: u16) -> Option<Self> {
        if value == 0 {
            return None;
        }
        let mods = value >> 8;
        if mods & !(HOTKEYF_SHIFT | HOTKEYF_CONTROL | HOTKEYF_ALT | HOTKEYF_EXT) != 0 {
            return None;
        }
        let ctrl = mods & HOTKEYF_CONTROL != 0;
        let alt = mods & HOTKEYF_ALT != 0;
        let shift = mods & HOTKEYF_SHIFT != 0;
        let vk = value & 0xFF;
        let vk = if ctrl { Self::normalize_win_vk(vk) } else { vk };
        if (!ctrl && !alt) || !is_supported_vk(vk) {
            return None;
        }
        Some(Self {
            ctrl,
            alt,
            shift,
            vk,
        })
    }

    /// Windows 会把物理 Ctrl+Pause 转成 Ctrl+Break，注册时使用对应的虚拟键码。
    pub fn to_register_vk(self) -> u16 {
        if self.ctrl && self.vk == VK_PAUSE {
            VK_CANCEL
        } else {
            self.vk
        }
    }

    /// 组合键配置和遮罩文字统一使用 Pause 表示同一个物理键。
    pub fn normalize_win_vk(vk: u16) -> u16 {
        if vk == VK_CANCEL {
            VK_PAUSE
        } else {
            vk
        }
    }

    /// `RegisterHotKey` 的修饰键标志，始终带上 `MOD_NOREPEAT`。
    pub fn to_register_mods(self) -> u32 {
        let mut mods = MOD_NOREPEAT;
        if self.alt {
            mods |= MOD_ALT;
        }
        if self.ctrl {
            mods |= MOD_CONTROL;
        }
        if self.shift {
            mods |= MOD_SHIFT;
        }
        mods
    }
}

impl std::fmt::Display for Hotkey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.ctrl {
            formatter.write_str("Ctrl+")?;
        }
        if self.alt {
            formatter.write_str("Alt+")?;
        }
        if self.shift {
            formatter.write_str("Shift+")?;
        }
        write_key(formatter, self.vk)
    }
}

fn is_win_token(token: &str) -> bool {
    token.eq_ignore_ascii_case("win")
        || token.eq_ignore_ascii_case("lwin")
        || token.eq_ignore_ascii_case("rwin")
        || token.eq_ignore_ascii_case("windows")
        || token.eq_ignore_ascii_case("meta")
        || token.eq_ignore_ascii_case("super")
}

fn parse_key(token: &str) -> Option<u16> {
    let bytes = token.as_bytes();
    if bytes.len() == 1 {
        let ch = bytes[0];
        if ch.is_ascii_alphabetic() {
            return Some(u16::from(ch.to_ascii_uppercase()));
        }
        if ch.is_ascii_digit() {
            return Some(u16::from(ch));
        }
        return None;
    }
    if bytes.len() >= 2 && bytes[0].eq_ignore_ascii_case(&b'f') {
        if let Ok(number) = token[1..].parse::<u16>() {
            if (1..=24).contains(&number) {
                return Some(VK_F1 + number - 1);
            }
        }
    }
    let vk = if token.eq_ignore_ascii_case("space") {
        VK_SPACE
    } else if token.eq_ignore_ascii_case("insert") {
        VK_INSERT
    } else if token.eq_ignore_ascii_case("delete") {
        VK_DELETE
    } else if token.eq_ignore_ascii_case("home") {
        VK_HOME
    } else if token.eq_ignore_ascii_case("end") {
        VK_END
    } else if token.eq_ignore_ascii_case("pageup") {
        VK_PRIOR
    } else if token.eq_ignore_ascii_case("pagedown") {
        VK_NEXT
    } else if token.eq_ignore_ascii_case("pause") {
        VK_PAUSE
    } else if token.eq_ignore_ascii_case("left") {
        VK_LEFT
    } else if token.eq_ignore_ascii_case("up") {
        VK_UP
    } else if token.eq_ignore_ascii_case("right") {
        VK_RIGHT
    } else if token.eq_ignore_ascii_case("down") {
        VK_DOWN
    } else {
        return None;
    };
    Some(vk)
}

fn is_supported_vk(vk: u16) -> bool {
    matches!(vk, VK_0..=VK_9 | VK_A..=VK_Z | VK_F1..=VK_F24)
        || matches!(
            vk,
            VK_SPACE
                | VK_INSERT
                | VK_DELETE
                | VK_HOME
                | VK_END
                | VK_PRIOR
                | VK_NEXT
                | VK_PAUSE
                | VK_LEFT
                | VK_UP
                | VK_RIGHT
                | VK_DOWN
        )
}

fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_UP
            | VK_RIGHT
            | VK_DOWN
    )
}

fn write_key(formatter: &mut std::fmt::Formatter<'_>, vk: u16) -> std::fmt::Result {
    match vk {
        VK_0..=VK_9 | VK_A..=VK_Z => {
            let mut buf = [0_u8; 4];
            let text = char::from(vk as u8).encode_utf8(&mut buf);
            formatter.write_str(text)
        }
        VK_F1..=VK_F24 => write!(formatter, "F{}", vk - VK_F1 + 1),
        VK_SPACE => formatter.write_str("Space"),
        VK_INSERT => formatter.write_str("Insert"),
        VK_DELETE => formatter.write_str("Delete"),
        VK_HOME => formatter.write_str("Home"),
        VK_END => formatter.write_str("End"),
        VK_PRIOR => formatter.write_str("PageUp"),
        VK_NEXT => formatter.write_str("PageDown"),
        VK_PAUSE => formatter.write_str("Pause"),
        VK_LEFT => formatter.write_str("Left"),
        VK_UP => formatter.write_str("Up"),
        VK_RIGHT => formatter.write_str("Right"),
        VK_DOWN => formatter.write_str("Down"),
        _ => write!(formatter, "{vk:#X}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> Hotkey {
        Hotkey::parse(text).unwrap_or_else(|| panic!("parse {text}"))
    }

    #[test]
    fn parse_is_case_insensitive_and_ignores_spaces() {
        let expected = Hotkey {
            ctrl: true,
            alt: true,
            shift: false,
            vk: u16::from(b'B'),
        };
        assert_eq!(key("ctrl + alt + b"), expected);
        assert_eq!(key("  CTRL+ALT+B  "), expected);
        assert_eq!(key("b+ alt +ctrl"), expected);
        assert_eq!(expected.to_string(), "Ctrl+Alt+B");
    }

    #[test]
    fn display_uses_ctrl_alt_shift_then_key() {
        assert_eq!(key("shift+alt+ctrl+f12").to_string(), "Ctrl+Alt+Shift+F12");
        assert_eq!(Hotkey::DEFAULT_EMERGENCY.to_string(), "Ctrl+Alt+Shift+F12");
        assert_eq!(key("Ctrl+Alt+Shift+F12"), Hotkey::DEFAULT_EMERGENCY);
        assert_eq!(key("alt+1").to_string(), "Alt+1");
        assert_eq!(key("ctrl+space").to_string(), "Ctrl+Space");
        assert_eq!(key("shift+ctrl+left").to_string(), "Ctrl+Shift+Left");
        assert_eq!(key("alt+pageup").to_string(), "Alt+PageUp");
        assert_eq!(key("ctrl+pagedown").to_string(), "Ctrl+PageDown");
        assert_eq!(key("alt+insert").to_string(), "Alt+Insert");
        assert_eq!(key("ctrl+delete").to_string(), "Ctrl+Delete");
        assert_eq!(key("alt+home").to_string(), "Alt+Home");
        assert_eq!(key("ctrl+end").to_string(), "Ctrl+End");
        assert_eq!(key("alt+pause").to_string(), "Alt+Pause");
        assert_eq!(key("ctrl+up").to_string(), "Ctrl+Up");
        assert_eq!(key("alt+down").to_string(), "Alt+Down");
        assert_eq!(key("ctrl+right").to_string(), "Ctrl+Right");
        assert_eq!(key("ctrl+alt+f1").to_string(), "Ctrl+Alt+F1");
        assert_eq!(key("ctrl+alt+f24").to_string(), "Ctrl+Alt+F24");
        assert_eq!(key("ctrl+0").to_string(), "Ctrl+0");
        assert_eq!(key("alt+9").to_string(), "Alt+9");
    }

    #[test]
    fn rejects_illegal_input() {
        for text in [
            "",
            "   ",
            "none",
            "f12",
            "shift+f12",
            "shift+a",
            "a",
            "ctrl",
            "ctrl+alt",
            "ctrl+",
            "ctrl++a",
            "+ctrl+a",
            "ctrl+a+",
            "ctrl+ctrl+a",
            "ctrl+alt+shift+ctrl+b",
            "ctrl+a+b",
            "win+a",
            "ctrl+win+a",
            "windows+a",
            "ctrl+alt+f0",
            "ctrl+alt+f25",
            "ctrl+alt+esc",
            "ctrl+tab",
            "ctrl+enter",
            "alt+pgup",
            "ctrl+page up",
        ] {
            assert_eq!(Hotkey::parse(text), None, "value={text}");
        }
    }

    #[test]
    fn hotkey_control_round_trip_and_numeric_value() {
        let samples = [
            "ctrl+alt+b",
            "alt+f9",
            "ctrl+shift+delete",
            "ctrl+left",
            "alt+pageup",
            "ctrl+alt+shift+f12",
            "ctrl+space",
            "alt+pause",
        ];
        for text in samples {
            let hotkey = key(text);
            let encoded = hotkey.to_hotkey_ctl();
            assert_eq!(Hotkey::from_hotkey_ctl(encoded), Some(hotkey), "{text}");
            assert_eq!(
                Hotkey::from_hotkey_ctl(encoded | (HOTKEYF_EXT << 8)),
                Some(hotkey),
                "{text}"
            );
            assert_eq!(key(&hotkey.to_string()), hotkey, "{text}");
        }

        let chord = key("ctrl+alt+b");
        assert_eq!(
            chord.to_hotkey_ctl(),
            u16::from(b'B') | ((HOTKEYF_CONTROL | HOTKEYF_ALT) << 8)
        );
        assert_eq!(
            chord.to_register_mods(),
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT
        );

        let emergency = Hotkey::DEFAULT_EMERGENCY;
        assert_eq!(
            emergency.to_register_mods(),
            MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT
        );
        assert_eq!(
            key("alt+shift+f2").to_register_mods(),
            MOD_ALT | MOD_SHIFT | MOD_NOREPEAT
        );
        assert_eq!(key("ctrl+a").to_register_mods(), MOD_CONTROL | MOD_NOREPEAT);
    }

    #[test]
    fn control_value_rejects_empty_shift_only_and_unknown_keys() {
        assert_eq!(Hotkey::from_hotkey_ctl(0), None);
        let shift_a = u16::from(b'A') | (HOTKEYF_SHIFT << 8);
        assert_eq!(Hotkey::from_hotkey_ctl(shift_a), None);
        assert_eq!(Hotkey::from_hotkey_ctl(u16::from(b'A')), None);
        let ctrl_tab = 0x09 | (HOTKEYF_CONTROL << 8);
        assert_eq!(Hotkey::from_hotkey_ctl(ctrl_tab), None);
        let unknown_mod = u16::from(b'A') | ((HOTKEYF_CONTROL | 0x10) << 8);
        assert_eq!(Hotkey::from_hotkey_ctl(unknown_mod), None);
        let ctrl_left = VK_LEFT | ((HOTKEYF_CONTROL | HOTKEYF_EXT) << 8);
        assert_eq!(Hotkey::from_hotkey_ctl(ctrl_left), Some(key("ctrl+left")));
    }

    #[test]
    fn control_break_and_pause_share_one_config_key() {
        let ctrl_pause = key("Ctrl+Pause");
        let ctrl_break = VK_CANCEL | ((HOTKEYF_CONTROL | HOTKEYF_EXT) << 8);
        assert_eq!(Hotkey::from_hotkey_ctl(ctrl_break), Some(ctrl_pause));
        assert_eq!(ctrl_pause.to_register_vk(), VK_CANCEL);
        assert_eq!(key("Alt+Pause").to_register_vk(), VK_PAUSE);
        assert_eq!(Hotkey::normalize_win_vk(VK_CANCEL), VK_PAUSE);
        assert_eq!(ctrl_pause.to_string(), "Ctrl+Pause");
    }
}
