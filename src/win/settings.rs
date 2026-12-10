//! 原生模态设置对话框，使用内存模板获得系统的键盘导航及 DPI 字体缩放。

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, BST_CHECKED, EM_SETLIMITTEXT, HKCOMB_NONE, HKCOMB_S, HKM_GETHOTKEY,
    HKM_SETHOTKEY, HKM_SETRULES, ICC_HOTKEY_CLASS, INITCOMMONCONTROLSEX,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CANCEL, VK_CONTROL, VK_DELETE, VK_MENU, VK_PAUSE, VK_SHIFT, VK_SPACE,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{autostart, wide};
use crate::config::{Config, ConfigPatch};
use crate::hotkey::{Hotkey, HOTKEYF_ALT, HOTKEYF_CONTROL, HOTKEYF_SHIFT};
use crate::i18n::{self, Lang, LanguagePref, Msg};

const ID_WORK: i32 = 1001;
const ID_BREAK: i32 = 1002;
const ID_WARN: i32 = 1003;
const ID_RESET: i32 = 1004;
const ID_EMERGENCY: i32 = 1005;
const ID_AUTOSTART: i32 = 1006;
const ID_LANGUAGE: i32 = 1007;
const ID_EMERGENCY_HOTKEY: i32 = 1008;
const ID_BREAK_NOW_HOTKEY: i32 = 1009;
const ID_PAUSE_HOTKEY: i32 = 1010;
const ID_CHECK_UPDATE: i32 = 1011;

const DIALOG_WIDTH: u16 = 330;
/// 三行热键插在语言和复选框之间，复选框与按钮下移 3×27。
const DIALOG_HEIGHT: u16 = 275;
const HOTKEY_CLASS: &str = "msctls_hotkey32";

static SETTINGS_HWND: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

struct DialogState {
    initial: Config,
    autostart_initial: bool,
    patch: Option<ConfigPatch>,
    lang: Lang,
}

/// 已有窗口时只将其激活，避免模态对话框嵌套。
pub fn bring_to_front() -> bool {
    let hwnd = SETTINGS_HWND.load(Ordering::SeqCst);
    if hwnd.is_null() {
        return false;
    }
    unsafe {
        // 校验提示存在时激活它，避免把已禁用的设置窗口置前。
        let popup = GetLastActivePopup(hwnd);
        SetForegroundWindow(if popup.is_null() { hwnd } else { popup });
    }
    true
}

/// 休息到点时关闭设置和可能打开的校验提示，不保存输入。
pub fn close_without_save() {
    let hwnd = SETTINGS_HWND.load(Ordering::SeqCst);
    if !hwnd.is_null() {
        unsafe {
            let popup = GetLastActivePopup(hwnd);
            if !popup.is_null() && popup != hwnd {
                PostMessageW(popup, WM_CLOSE, 0, 0);
            }
            EndDialog(hwnd, IDCANCEL as isize);
        }
    }
}

/// 对话框返回后模板及状态才释放，系统消息回调期间地址保持有效。
pub fn show(owner: HWND, cfg: &Config) -> Option<ConfigPatch> {
    if bring_to_front() {
        return None;
    }
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS,
        };
        InitCommonControlsEx(&icc);
    }
    let lang = i18n::current();
    let template = dialog_template(lang);
    let mut state = DialogState {
        initial: cfg.clone(),
        autostart_initial: autostart::is_enabled(),
        patch: None,
        lang,
    };
    let result = unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            template.as_ptr().cast(),
            owner,
            Some(dialog_proc),
            (&mut state as *mut DialogState) as LPARAM,
        )
    };
    if result == IDOK as isize {
        state.patch
    } else {
        None
    }
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam);
            SETTINGS_HWND.store(hwnd, Ordering::SeqCst);
            let state = &*(lparam as *const DialogState);
            for (id, value) in [
                (ID_WORK, state.initial.work_minutes),
                (ID_BREAK, state.initial.break_minutes),
                (ID_WARN, state.initial.warn_seconds),
            ] {
                SetDlgItemInt(hwnd, id, value, 0);
                // 限制输入长度，防止超长文本被截断后误认为合法值。
                SendDlgItemMessageW(hwnd, id, EM_SETLIMITTEXT, 10, 0);
            }
            for (id, checked) in [
                (ID_RESET, state.initial.reset_on_unlock),
                (ID_EMERGENCY, state.initial.emergency_unlock),
                (ID_AUTOSTART, state.autostart_initial),
                (ID_CHECK_UPDATE, state.initial.check_update),
            ] {
                SendDlgItemMessageW(hwnd, id, BM_SETCHECK, usize::from(checked), 0);
            }
            for label in [
                i18n::tr(state.lang, Msg::SettingsLanguageAuto),
                i18n::tr(state.lang, Msg::SettingsLanguageZh),
                i18n::tr(state.lang, Msg::SettingsLanguageEn),
            ] {
                let text = wide(label);
                SendDlgItemMessageW(hwnd, ID_LANGUAGE, CB_ADDSTRING, 0, text.as_ptr() as isize);
            }
            SendDlgItemMessageW(
                hwnd,
                ID_LANGUAGE,
                CB_SETCURSEL,
                language_index(state.initial.language) as usize,
                0,
            );
            load_hotkey_control(
                hwnd,
                ID_EMERGENCY_HOTKEY,
                Some(state.initial.emergency_hotkey),
            );
            load_hotkey_control(hwnd, ID_BREAK_NOW_HOTKEY, state.initial.hotkey_break_now);
            load_hotkey_control(hwnd, ID_PAUSE_HOTKEY, state.initial.hotkey_toggle_pause);
            1
        }
        WM_COMMAND => {
            match (wparam & 0xffff) as i32 {
                IDOK => {
                    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
                    if state_ptr.is_null() {
                        return 1;
                    }
                    // 校验提示也会运行消息循环，弹出前不持有状态的可变引用。
                    match read_patch(hwnd, &(*state_ptr).initial, (*state_ptr).lang) {
                        Ok(patch) => {
                            let checked =
                                SendDlgItemMessageW(hwnd, ID_AUTOSTART, BM_GETCHECK, 0, 0)
                                    == BST_CHECKED as isize;
                            let autostart_ok = if checked != (*state_ptr).autostart_initial {
                                match autostart::set_enabled(checked) {
                                    Ok(()) => true,
                                    Err(message) => {
                                        MessageBoxW(
                                            hwnd,
                                            wide(&i18n::settings_autostart_failed(
                                                (*state_ptr).lang,
                                                &message,
                                            ))
                                            .as_ptr(),
                                            wide(i18n::tr(
                                                (*state_ptr).lang,
                                                Msg::SettingsErrorTitle,
                                            ))
                                            .as_ptr(),
                                            MB_OK | MB_ICONWARNING,
                                        );
                                        false
                                    }
                                }
                            } else {
                                true
                            };
                            if autostart_ok {
                                (*state_ptr).patch =
                                    (patch != ConfigPatch::default()).then_some(patch);
                                EndDialog(hwnd, IDOK as isize);
                            }
                        }
                        Err(message) => {
                            MessageBoxW(
                                hwnd,
                                wide(&message).as_ptr(),
                                wide(i18n::tr((*state_ptr).lang, Msg::SettingsErrorTitle)).as_ptr(),
                                MB_OK | MB_ICONWARNING,
                            );
                        }
                    }
                }
                IDCANCEL => {
                    EndDialog(hwnd, IDCANCEL as isize);
                }
                _ => return 0,
            }
            1
        }
        WM_CLOSE => {
            EndDialog(hwnd, IDCANCEL as isize);
            1
        }
        WM_NCDESTROY => {
            SETTINGS_HWND
                .compare_exchange(hwnd, null_mut(), Ordering::SeqCst, Ordering::SeqCst)
                .ok();
            0
        }
        _ => 0,
    }
}

/// 只保存相对打开窗口时发生变化的字段，保留命令行及磁盘其他配置。
unsafe fn read_patch(hwnd: HWND, initial: &Config, lang: Lang) -> Result<ConfigPatch, String> {
    let mut values = [0; 3];
    for (index, id) in [ID_WORK, ID_BREAK, ID_WARN].into_iter().enumerate() {
        let mut text = [0_u16; 32];
        let len = GetDlgItemTextW(hwnd, id, text.as_mut_ptr(), text.len() as i32);
        values[index] = String::from_utf16_lossy(&text[..len as usize])
            .parse::<u32>()
            .map_err(|_| i18n::tr(lang, Msg::SettingsNotANumber).to_owned())?;
    }
    // 使用配置层统一的范围检查；提醒秒数的归一化在实际应用补丁时执行。
    initial
        .with_times(values[0], values[1], values[2])
        .map_err(|error| error.message(lang))?;
    let reset = SendDlgItemMessageW(hwnd, ID_RESET, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
    let emergency =
        SendDlgItemMessageW(hwnd, ID_EMERGENCY, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
    let check_update =
        SendDlgItemMessageW(hwnd, ID_CHECK_UPDATE, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
    let language = language_from_index(SendDlgItemMessageW(hwnd, ID_LANGUAGE, CB_GETCURSEL, 0, 0));
    let emergency_hotkey = read_hotkey_control(hwnd, ID_EMERGENCY_HOTKEY, lang)?;
    let break_now = read_hotkey_control(hwnd, ID_BREAK_NOW_HOTKEY, lang)?;
    let pause = read_hotkey_control(hwnd, ID_PAUSE_HOTKEY, lang)?;
    if emergency && emergency_hotkey.is_none() {
        return Err(i18n::tr(lang, Msg::SettingsHotkeyInvalid).to_owned());
    }
    if break_now.is_some() && break_now == pause {
        return Err(i18n::tr(lang, Msg::SettingsHotkeyDuplicate).to_owned());
    }
    Ok(ConfigPatch {
        work_minutes: (values[0] != initial.work_minutes).then_some(values[0]),
        break_minutes: (values[1] != initial.break_minutes).then_some(values[1]),
        warn_seconds: (values[2] != initial.warn_seconds).then_some(values[2]),
        reset_on_unlock: (reset != initial.reset_on_unlock).then_some(reset),
        emergency_unlock: (emergency != initial.emergency_unlock).then_some(emergency),
        check_update: (check_update != initial.check_update).then_some(check_update),
        language: (language != initial.language).then_some(language),
        emergency_hotkey: match emergency_hotkey {
            Some(hotkey) if hotkey != initial.emergency_hotkey => Some(hotkey),
            _ => None,
        },
        hotkey_break_now: (break_now != initial.hotkey_break_now).then_some(break_now),
        hotkey_toggle_pause: (pause != initial.hotkey_toggle_pause).then_some(pause),
        ..ConfigPatch::default()
    })
}

unsafe fn load_hotkey_control(hwnd: HWND, id: i32, hotkey: Option<Hotkey>) {
    let control = GetDlgItem(hwnd, id);
    // 标记非法修饰键且不自动补键，保存时统一校验。
    SendMessageW(control, HKM_SETRULES, (HKCOMB_NONE | HKCOMB_S) as usize, 0);
    SetWindowSubclass(control, Some(hotkey_control_proc), 0, 0);
    let value = hotkey.map_or(0, Hotkey::to_hotkey_ctl);
    SendMessageW(control, HKM_SETHOTKEY, usize::from(value), 0);
}

unsafe extern "system" fn hotkey_control_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_GETDLGCODE
            if lparam != 0
                && matches!(
                    wparam as u16,
                    VK_BACK | VK_SPACE | VK_DELETE | VK_PAUSE | VK_CANCEL
                ) =>
        {
            // 保留 Tab、Enter 和 Esc 的对话框行为，直接接收控件原生录入不全的键。
            return DefSubclassProc(hwnd, msg, wparam, lparam) | DLGC_WANTMESSAGE as LRESULT;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam as u16;
            if vk == VK_BACK {
                return DefSubclassProc(hwnd, HKM_SETHOTKEY, 0, 0);
            }
            if matches!(vk, VK_SPACE | VK_DELETE | VK_PAUSE | VK_CANCEL) {
                let mut modifiers = 0;
                for (key, flag) in [
                    (VK_CONTROL, HOTKEYF_CONTROL),
                    (VK_MENU, HOTKEYF_ALT),
                    (VK_SHIFT, HOTKEYF_SHIFT),
                ] {
                    if GetKeyState(i32::from(key)) < 0 {
                        modifiers |= flag;
                    }
                }
                if let Some(hotkey) = Hotkey::from_hotkey_ctl(vk | (modifiers << 8)) {
                    return DefSubclassProc(hwnd, HKM_SETHOTKEY, hotkey.to_hotkey_ctl().into(), 0);
                }
                return 0;
            }
        }
        // 跳过上述按键可能生成的字符，避免原生控件再次处理它们。
        WM_CHAR | WM_SYSCHAR if matches!(wparam, 0 | 0x03 | 0x08 | 0x20 | 0x7f) => return 0,
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(hotkey_control_proc), subclass_id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe fn read_hotkey_control(hwnd: HWND, id: i32, lang: Lang) -> Result<Option<Hotkey>, String> {
    let value = SendDlgItemMessageW(hwnd, id, HKM_GETHOTKEY, 0, 0) as u16;
    if value == 0 {
        return Ok(None);
    }
    Hotkey::from_hotkey_ctl(value)
        .map(Some)
        .ok_or_else(|| i18n::tr(lang, Msg::SettingsHotkeyInvalid).to_owned())
}

const fn language_index(language: LanguagePref) -> isize {
    match language {
        LanguagePref::Auto => 0,
        LanguagePref::Zh => 1,
        LanguagePref::En => 2,
    }
}

const fn language_from_index(index: isize) -> LanguagePref {
    match index {
        1 => LanguagePref::Zh,
        2 => LanguagePref::En,
        _ => LanguagePref::Auto,
    }
}

/// 用小端字段构造标准 DLGTEMPLATE，每个控件起点按 DWORD 对齐。
fn dialog_template(lang: Lang) -> Vec<u32> {
    let mut bytes = Vec::new();
    let mut control_count = 0_u16;
    let style = WS_POPUP
        | WS_CAPTION
        | WS_SYSMENU
        | DS_SETFONT as u32
        | DS_MODALFRAME as u32
        | DS_CENTER as u32;
    bytes.extend_from_slice(&style.to_le_bytes());
    bytes.extend_from_slice(&0_u32.to_le_bytes());
    // 控件数在模板末尾回填，避免新增控件后与实际数量脱节。
    words(&mut bytes, &[0, 0, 0, DIALOG_WIDTH, DIALOG_HEIGHT, 0, 0]);
    string(&mut bytes, i18n::tr(lang, Msg::SettingsTitle));
    words(&mut bytes, &[9]);
    string(&mut bytes, "Microsoft YaHei UI");
    for (row, label, id, range) in [
        (12, Msg::SettingsWorkLabel, ID_WORK, Msg::SettingsWorkRange),
        (
            39,
            Msg::SettingsBreakLabel,
            ID_BREAK,
            Msg::SettingsBreakRange,
        ),
        (66, Msg::SettingsWarnLabel, ID_WARN, Msg::SettingsWarnRange),
    ] {
        control(
            &mut control_count,
            &mut bytes,
            0x82,
            i18n::tr(lang, label),
            0xffff,
            [12, row + 3, 98, 14],
            0,
        );
        control(
            &mut control_count,
            &mut bytes,
            0x81,
            "",
            id as u16,
            [112, row, 50, 16],
            WS_TABSTOP | WS_BORDER | ES_NUMBER as u32 | ES_AUTOHSCROLL as u32,
        );
        control(
            &mut control_count,
            &mut bytes,
            0x82,
            i18n::tr(lang, range),
            0xffff,
            [170, row + 3, 150, 14],
            0,
        );
    }
    control(
        &mut control_count,
        &mut bytes,
        0x82,
        i18n::tr(lang, Msg::SettingsLanguage),
        0xffff,
        [12, 99, 98, 14],
        0,
    );
    control(
        &mut control_count,
        &mut bytes,
        0x85,
        "",
        ID_LANGUAGE as u16,
        [112, 96, 100, 60],
        WS_TABSTOP | CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
    );
    for (row, label, id) in [
        (122, Msg::SettingsEmergencyHotkey, ID_EMERGENCY_HOTKEY),
        (149, Msg::SettingsBreakNowHotkey, ID_BREAK_NOW_HOTKEY),
        (176, Msg::SettingsPauseHotkey, ID_PAUSE_HOTKEY),
    ] {
        control(
            &mut control_count,
            &mut bytes,
            0x82,
            i18n::tr(lang, label),
            0xffff,
            [12, row + 3, 98, 14],
            0,
        );
        control_named(
            &mut control_count,
            &mut bytes,
            HOTKEY_CLASS,
            "",
            id as u16,
            [112, row, 180, 16],
            WS_TABSTOP,
        );
    }
    control(
        &mut control_count,
        &mut bytes,
        0x80,
        i18n::tr(lang, Msg::SettingsReset),
        ID_RESET as u16,
        [12, 203, 145, 16],
        WS_TABSTOP | BS_AUTOCHECKBOX as u32,
    );
    control(
        &mut control_count,
        &mut bytes,
        0x80,
        i18n::tr(lang, Msg::SettingsEmergency),
        ID_EMERGENCY as u16,
        [170, 203, 145, 16],
        WS_TABSTOP | BS_AUTOCHECKBOX as u32,
    );
    control(
        &mut control_count,
        &mut bytes,
        0x80,
        i18n::tr(lang, Msg::SettingsAutostart),
        ID_AUTOSTART as u16,
        [12, 223, 145, 16],
        WS_TABSTOP | BS_AUTOCHECKBOX as u32,
    );
    control(
        &mut control_count,
        &mut bytes,
        0x80,
        i18n::tr(lang, Msg::SettingsCheckUpdate),
        ID_CHECK_UPDATE as u16,
        [170, 223, 145, 16],
        WS_TABSTOP | BS_AUTOCHECKBOX as u32,
    );
    control(
        &mut control_count,
        &mut bytes,
        0x80,
        i18n::tr(lang, Msg::SettingsSave),
        IDOK as u16,
        [200, 243, 52, 20],
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
    );
    control(
        &mut control_count,
        &mut bytes,
        0x80,
        i18n::tr(lang, Msg::SettingsCancel),
        IDCANCEL as u16,
        [264, 243, 52, 20],
        WS_TABSTOP | BS_PUSHBUTTON as u32,
    );
    bytes[8..10].copy_from_slice(&control_count.to_le_bytes());
    bytes.resize((bytes.len() + 3) & !3, 0);
    // Vec<u32> 保证传给 Win32 的模板本身也具有 DWORD 对齐。
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect()
}

fn control(
    count: &mut u16,
    bytes: &mut Vec<u8>,
    class: u16,
    text: &str,
    id: u16,
    rect: [u16; 4],
    style: u32,
) {
    *count += 1;
    begin_control(bytes, rect, id, style);
    words(bytes, &[0xffff, class]);
    string(bytes, text);
    words(bytes, &[0]);
}

fn control_named(
    count: &mut u16,
    bytes: &mut Vec<u8>,
    class: &str,
    text: &str,
    id: u16,
    rect: [u16; 4],
    style: u32,
) {
    *count += 1;
    begin_control(bytes, rect, id, style);
    string(bytes, class);
    string(bytes, text);
    words(bytes, &[0]);
}

fn begin_control(bytes: &mut Vec<u8>, rect: [u16; 4], id: u16, style: u32) {
    bytes.resize((bytes.len() + 3) & !3, 0);
    bytes.extend_from_slice(&(WS_CHILD | WS_VISIBLE | style).to_le_bytes());
    bytes.extend_from_slice(&0_u32.to_le_bytes());
    words(bytes, &rect);
    words(bytes, &[id]);
}

fn words(bytes: &mut Vec<u8>, values: &[u16]) {
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
}

fn string(bytes: &mut Vec<u8>, text: &str) {
    words(bytes, &wide(text));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
    }

    fn dword(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn text(bytes: &[u8], cursor: &mut usize) -> String {
        let mut units = Vec::new();
        loop {
            let unit = word(bytes, *cursor);
            *cursor += 2;
            if unit == 0 {
                break;
            }
            units.push(unit);
        }
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn template_has_aligned_controls_font_and_keyboard_navigation() {
        for (lang, title, range_hint) in [
            (Lang::Zh, "站会儿设置", "0 表示不提醒"),
            (Lang::En, "Liftly Settings", "0 = no warning"),
        ] {
            let template = dialog_template(lang);
            assert_eq!(template.as_ptr() as usize % 4, 0);
            let bytes: Vec<u8> = template
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            let style = dword(&bytes, 0);
            assert_ne!(style & DS_SETFONT as u32, 0);
            assert_ne!(style & DS_MODALFRAME as u32, 0);
            assert_eq!(word(&bytes, 8), 22);
            assert_eq!(word(&bytes, 14), DIALOG_WIDTH, "{lang:?}");
            assert_eq!(word(&bytes, 16), DIALOG_HEIGHT, "{lang:?}");
            assert_eq!(word(&bytes, 18), 0);
            assert_eq!(word(&bytes, 20), 0);
            let mut cursor = 22;
            assert_eq!(text(&bytes, &mut cursor), title);
            assert_eq!(word(&bytes, cursor), 9);
            cursor += 2;
            assert_eq!(text(&bytes, &mut cursor), "Microsoft YaHei UI");
            let mut tab_ids = Vec::new();
            let mut labels = Vec::new();
            let mut ids = Vec::new();
            // 独立遍历模板，验证控件数、边界、预定义类及默认按钮。
            for _ in 0..word(&bytes, 8) {
                cursor = (cursor + 3) & !3;
                let style = dword(&bytes, cursor);
                assert_ne!(style & WS_CHILD, 0);
                assert_ne!(style & WS_VISIBLE, 0);
                assert!(
                    word(&bytes, cursor + 8) + word(&bytes, cursor + 12) <= DIALOG_WIDTH,
                    "{lang:?}"
                );
                assert!(
                    word(&bytes, cursor + 10) + word(&bytes, cursor + 14) <= DIALOG_HEIGHT,
                    "{lang:?}"
                );
                let id = word(&bytes, cursor + 16) as i32;
                ids.push(id);
                if style & WS_TABSTOP != 0 {
                    tab_ids.push(id);
                }
                let class_mark = word(&bytes, cursor + 18);
                if class_mark == 0xffff {
                    let class = word(&bytes, cursor + 20);
                    assert!(
                        (0x80..=0x82).contains(&class) || class == 0x85,
                        "{lang:?} class={class:#x}"
                    );
                    if [ID_WORK, ID_BREAK, ID_WARN].contains(&id) {
                        assert_eq!(class, 0x81);
                        assert_ne!(style & ES_NUMBER as u32, 0);
                    }
                    if [ID_RESET, ID_EMERGENCY, ID_AUTOSTART].contains(&id) {
                        assert_eq!(class, 0x80);
                        assert_eq!(style & 0xf, BS_AUTOCHECKBOX as u32);
                    }
                    if id == ID_LANGUAGE {
                        assert_eq!(class, 0x85);
                        assert_ne!(style & CBS_DROPDOWNLIST as u32, 0);
                        assert_ne!(style & WS_VSCROLL, 0);
                    }
                    if id == IDOK {
                        assert_eq!(style & 0xf, BS_DEFPUSHBUTTON as u32);
                    }
                    cursor += 22;
                } else {
                    cursor += 18;
                    let class_name = text(&bytes, &mut cursor);
                    assert_eq!(class_name, HOTKEY_CLASS, "{lang:?} id={id}");
                    assert!(
                        [ID_EMERGENCY_HOTKEY, ID_BREAK_NOW_HOTKEY, ID_PAUSE_HOTKEY].contains(&id),
                        "{lang:?} id={id}"
                    );
                    assert_ne!(style & WS_TABSTOP, 0, "{lang:?}");
                }
                labels.push(text(&bytes, &mut cursor));
                assert_eq!(word(&bytes, cursor), 0);
                cursor += 2;
            }
            assert_eq!(
                tab_ids,
                [
                    ID_WORK,
                    ID_BREAK,
                    ID_WARN,
                    ID_LANGUAGE,
                    ID_EMERGENCY_HOTKEY,
                    ID_BREAK_NOW_HOTKEY,
                    ID_PAUSE_HOTKEY,
                    ID_RESET,
                    ID_EMERGENCY,
                    ID_AUTOSTART,
                    IDOK,
                    IDCANCEL
                ],
                "{lang:?}"
            );
            assert!(
                labels.iter().any(|label| label.contains(range_hint)),
                "{lang:?}"
            );
            assert!(
                labels
                    .iter()
                    .any(|label| label == i18n::tr(lang, Msg::SettingsLanguage)),
                "{lang:?}"
            );
            for msg in [
                Msg::SettingsEmergencyHotkey,
                Msg::SettingsBreakNowHotkey,
                Msg::SettingsPauseHotkey,
            ] {
                assert!(
                    labels.iter().any(|label| label == i18n::tr(lang, msg)),
                    "{lang:?} {msg:?}"
                );
            }
            assert!(
                labels
                    .iter()
                    .any(|label| label == i18n::tr(lang, Msg::SettingsSave)),
                "{lang:?}"
            );
            assert!(
                labels
                    .iter()
                    .any(|label| label == i18n::tr(lang, Msg::SettingsCancel)),
                "{lang:?}"
            );
            assert_eq!(ids.len(), usize::from(word(&bytes, 8)), "{lang:?}");
            assert_eq!(ids.iter().filter(|&&id| id == IDOK).count(), 1, "{lang:?}");
            assert_eq!(
                ids.iter().filter(|&&id| id == IDCANCEL).count(),
                1,
                "{lang:?}"
            );
            if lang == Lang::En {
                assert!(
                    labels.iter().all(|label| {
                        !label
                            .chars()
                            .any(|character| ('\u{4e00}'..='\u{9fff}').contains(&character))
                    }),
                    "English template contains Chinese labels: {labels:?}"
                );
            }
            assert_eq!((cursor + 3) & !3, bytes.len());
        }
    }
}
