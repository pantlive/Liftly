//! Windows 专用实现：单实例、隐藏消息窗口、托盘、提醒弹窗、计时驱动与休息锁定。

mod autostart;
pub mod bubble;
mod global_hotkey;
pub mod hooks;
pub mod overlay;
pub mod popup;
pub mod settings;
pub mod tray;
mod update;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, BOOL, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM,
    LRESULT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_ENABLEHOOK, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
    OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::Shell::NIN_BALLOONUSERCLICK;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::config::{
    merge_into_ini, BubblePosition, BubbleTheme, Config, ConfigPatch, OverlayTheme,
    BUBBLE_SCALE_RANGE,
};
use crate::hotkey::Hotkey;
use crate::i18n::{self, Lang, Msg};
use crate::schedule::{Event, Phase, Schedule};
use crate::view;

const MUTEX_NAME: &str = "Local\\Liftly.SingleInstance";
const WINDOW_CLASS: &str = "Liftly.HiddenWindow";
const TIMER_ID: usize = 1;
const STARTUP_TIMER_ID: usize = 2;
const STARTUP_RETRY_LIMIT: u32 = 10;

pub const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
pub const WM_EMERGENCY_UNLOCK: u32 = WM_APP + 2;
pub const WM_BUBBLE_MOVED: u32 = WM_APP + 3;
pub const WM_BUBBLE_SCALED: u32 = WM_APP + 4;
const WM_UPDATE_CHECKED: u32 = WM_APP + 5;
const WM_UPDATE_DOWNLOADED: u32 = WM_APP + 6;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

thread_local! {
    static APP: RefCell<Option<Box<App>>> = const { RefCell::new(None) };
    static OVERLAY_PICKER: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
}

/// UTF-16 字符串辅助函数，返回值以 0 结尾。
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn message_box(lang: Lang, text: &str, flags: u32) {
    unsafe {
        let title = wide(i18n::tr(lang, Msg::AppName));
        let text = wide(text);
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), flags);
    }
}

/// GUI 子系统没有控制台；panic 时至少给用户一个可见的本地化提示。
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let lang = i18n::current();
        message_box(lang, i18n::tr(lang, Msg::Panic), MB_OK | MB_ICONERROR);
        previous(info);
    }));
}

/// 程序入口。
pub fn run() {
    install_panic_hook();
    if !update::wait_for_previous_process() {
        return;
    }

    // 先读取配置并确定界面语言，连“已在运行”的提示也要使用正确的语言。
    let cfg = load_config();
    apply_ui_language(&cfg);
    let lang = i18n::current();

    unsafe {
        let Some(instance) = Instance::acquire() else {
            if crate::autostart::is_autostart_launch(
                update::launch_args().filter_map(|arg| arg.into_string().ok()),
            ) {
                return;
            }
            message_box(
                lang,
                i18n::tr(lang, Msg::AlreadyRunning),
                MB_OK | MB_ICONINFORMATION,
            );
            return;
        };

        set_dpi_awareness();

        let hinstance = GetModuleHandleW(std::ptr::null());
        // 图标必须活到窗口类注销之后，失败时由 None 提前结束启动。
        let Some(_main_icons) = register_main_class(hinstance, lang) else {
            return;
        };

        let class = wide(WINDOW_CLASS);
        let title = wide(i18n::tr(lang, Msg::AppName));
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            let code = GetLastError();
            message_box(
                lang,
                &i18n::create_main_window_failed(lang, code),
                MB_OK | MB_ICONERROR,
            );
            UnregisterClassW(class.as_ptr(), hinstance);
            return;
        }
        update::cleanup_staging();

        let taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        TASKBAR_CREATED.store(taskbar_created, Ordering::Relaxed);

        let now = now_ms();
        let schedule = Schedule::new(&cfg, now);
        let app = App {
            hwnd,
            cfg,
            schedule,
            tray: tray::Tray::new(hwnd, i18n::tr(lang, Msg::AppName)),
            overlay: overlay::Overlay::new(),
            popup: popup::Popup::new(),
            bubble: bubble::Bubble::new(hwnd),
            hooks: None,
            wts_registered: false,
            away: false,
            locked: false,
            startup_attempts: 0,
            startup_announced: false,
            hotkey_notice: None,
            updater: update::Updater::default(),
        };
        APP.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(app));
        });

        // 会话解锁通知；失败不影响主功能。
        let wts_ok = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) != 0;
        APP.with(|cell| {
            if let Some(app) = cell.borrow_mut().as_mut() {
                app.wts_registered = wts_ok;
                app.register_global_hotkeys();
                app.update_tip(now);
                app.sync_bubble(now);
                app.arm_timer(now);
                app.arm_update_timer(update::INITIAL_DELAY);
                // 托盘图标和启动气泡等主循环开始后再处理，避免启动阶段弹窗阻塞初始化。
                SetTimer(hwnd, STARTUP_TIMER_ID, 500, None);
            }
        });

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // 正常退出时的兜底清理；cleanup 本身可重复调用。
        let restart = APP.with(|cell| {
            let mut app = cell.borrow_mut().take()?;
            app.cleanup();
            app.updater.take_restart()
        });
        // 先注销窗口类，再由局部变量释放该类引用的图标。
        UnregisterClassW(class.as_ptr(), hinstance);
        drop(instance);
        if let Some(restart) = restart {
            if let Err(text) = restart.resume(i18n::current()) {
                message_box(i18n::current(), &text, MB_OK | MB_ICONERROR);
            }
        }
    }
}

struct Instance(HANDLE);

impl Instance {
    unsafe fn acquire() -> Option<Self> {
        SetLastError(0);
        let handle = CreateMutexW(std::ptr::null(), 0, wide(MUTEX_NAME).as_ptr());
        let instance = Self(handle);
        if !handle.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            return None;
        }
        Some(instance)
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

unsafe fn set_dpi_awareness() {
    let user32 = GetModuleHandleW(wide("user32.dll").as_ptr());
    if !user32.is_null() {
        let proc_name = b"SetProcessDpiAwarenessContext\0";
        if let Some(proc) = GetProcAddress(user32, proc_name.as_ptr()) {
            type SetProcessDpiAwarenessContext = unsafe extern "system" fn(*mut c_void) -> BOOL;
            let set_context: SetProcessDpiAwarenessContext = std::mem::transmute(proc);
            if set_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) != 0 {
                return;
            }
        }
    }
    let _ = SetProcessDPIAware();
}

/// 相对路径按 `liftly.exe` 所在目录解析，和 INI 放在同一处。绝对路径原样使用。
fn overlay_image_path(cfg: &Config) -> Option<String> {
    let path = cfg.overlay_image.as_deref()?;
    let candidate = std::path::Path::new(path);
    if candidate.is_absolute() {
        return Some(path.to_owned());
    }
    let Ok(ini) = ini_path() else {
        return Some(path.to_owned());
    };
    let Some(dir) = ini.parent() else {
        return Some(path.to_owned());
    };
    Some(dir.join(candidate).to_string_lossy().into_owned())
}

fn ini_path() -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or_else(|| std::io::Error::other("无法确定程序目录"))?;
    Ok(dir.join("liftly.ini"))
}

fn apply_ui_language(cfg: &Config) {
    let langid = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    crate::i18n::set_current(crate::i18n::resolve(cfg.language, langid));
}

fn load_config() -> Config {
    let ini = ini_path()
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok());
    let mut cfg = match ini {
        Some(text) => Config::parse_ini(&text),
        None => Config::default(),
    };
    cfg.apply_args(update::launch_args().filter_map(|arg| arg.into_string().ok()));
    cfg
}

/// 自有图标按需释放；系统兜底图标为共享句柄，不销毁。
struct AppIcon {
    handle: HICON,
    owned: bool,
}

impl AppIcon {
    fn load(width: i32, height: i32) -> Self {
        unsafe {
            let handle = LoadImageW(
                GetModuleHandleW(std::ptr::null()),
                std::ptr::without_provenance::<u16>(1), // MAKEINTRESOURCEW(1)，组图标资源 ID。
                IMAGE_ICON,
                width,
                height,
                0,
            ) as HICON;
            if handle.is_null() {
                Self {
                    handle: LoadIconW(std::ptr::null_mut(), IDI_APPLICATION),
                    owned: false,
                }
            } else {
                Self {
                    handle,
                    owned: true,
                }
            }
        }
    }
}

impl Drop for AppIcon {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                DestroyIcon(self.handle);
            }
        }
    }
}

/// 注册成功时返回持有图标的数组；失败时显示错误码并返回 None。
unsafe fn register_main_class(
    hinstance: windows_sys::Win32::Foundation::HINSTANCE,
    lang: Lang,
) -> Option<[AppIcon; 2]> {
    let class = wide(WINDOW_CLASS);
    // 分别按系统尺寸加载大小图标，避免共享缓存返回错误尺寸。
    let icons = [
        AppIcon::load(GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON)),
        AppIcon::load(GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)),
    ];
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(main_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: icons[0].handle,
        hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: icons[1].handle,
    };
    if RegisterClassExW(&wc) == 0 {
        let code = GetLastError();
        message_box(
            lang,
            &i18n::register_class_failed(lang, code),
            MB_OK | MB_ICONERROR,
        );
        return None;
    }
    Some(icons)
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

enum WndOutcome {
    Handled(LRESULT),
    Default,
    ShowMenu,
    OpenSettings,
    ShowUpdate,
    DestroyMain,
}

struct App {
    hwnd: HWND,
    cfg: Config,
    schedule: Schedule,
    tray: tray::Tray,
    overlay: overlay::Overlay,
    popup: popup::Popup,
    bubble: bubble::Bubble,
    hooks: Option<hooks::Hooks>,
    wts_registered: bool,
    away: bool,
    locked: bool,
    startup_attempts: u32,
    startup_announced: bool,
    /// 启动气泡之后再提示，避免被“已启动”气泡盖住；托盘未就绪时先留着。
    hotkey_notice: Option<String>,
    updater: update::Updater,
}

impl App {
    /// 所有设置入口共用同一流程，写盘失败仍保留本次运行的新配置。
    /// 返回 `true` 表示已经按新配置重新注册了全局热键。
    fn apply_patch(&mut self, patch: ConfigPatch) -> bool {
        let Ok(cfg) = self.cfg.apply_patch(&patch) else {
            return false;
        };
        let hotkeys_changed =
            patch.hotkey_break_now.is_some() || patch.hotkey_toggle_pause.is_some();
        self.cfg = cfg;
        apply_ui_language(&self.cfg);
        let now = now_ms();
        // 只改语言或热键时无需重启工作周期，也不应关闭正在显示的提醒弹窗。
        let mut timing_patch = patch.clone();
        timing_patch.language = None;
        timing_patch.emergency_hotkey = None;
        timing_patch.hotkey_break_now = None;
        timing_patch.hotkey_toggle_pause = None;
        // 锁屏背景只影响下一次休息，不重置当前计时。
        timing_patch.overlay_theme = None;
        timing_patch.overlay_image = None;
        timing_patch.check_update = None;
        if timing_patch != ConfigPatch::default() {
            self.schedule.apply_config(&self.cfg, now);
            self.popup.hide();
        }
        self.sync_bubble(now);
        self.update_tip(now);
        self.arm_timer(now);
        if patch.check_update.is_some() {
            self.arm_update_timer(update::INITIAL_DELAY);
        }
        self.save_patch(&patch);
        if hotkeys_changed {
            self.register_global_hotkeys();
        }
        hotkeys_changed
    }

    fn emergency_combo(&self) -> Option<Hotkey> {
        self.cfg
            .emergency_unlock
            .then_some(self.cfg.emergency_hotkey)
    }

    fn register_global_hotkeys(&mut self) {
        global_hotkey::unregister_all(self.hwnd);
        let failed = global_hotkey::register_all(self.hwnd, &self.cfg);
        self.hotkey_notice = if failed.is_empty() {
            None
        } else {
            let lang = i18n::current();
            Some(
                failed
                    .iter()
                    .map(|combo| i18n::hotkey_register_failed(lang, combo))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        // 启动提示还没显示时先留着，避免失败提示被下一条气泡盖住。
        if self.startup_announced {
            self.flush_hotkey_notice();
        }
    }

    fn flush_hotkey_notice(&mut self) {
        let Some(text) = self.hotkey_notice.as_deref() else {
            return;
        };
        let lang = i18n::current();
        if self.tray.balloon(i18n::tr(lang, Msg::AppName), text) {
            self.hotkey_notice = None;
        }
    }

    /// 只把本次用户修改的字段写回 INI；保存失败不影响本次运行。
    fn save_patch(&mut self, patch: &ConfigPatch) {
        let saved = (|| -> Result<(), String> {
            let path = ini_path().map_err(|error| error.to_string())?;
            let original = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(error) => return Err(error.to_string()),
            };
            let text = merge_into_ini(&original, patch)?;
            std::fs::write(path, text).map_err(|error| error.to_string())
        })();
        if saved.is_err() {
            let lang = i18n::current();
            self.tray.balloon(
                i18n::tr(lang, Msg::AppName),
                i18n::tr(lang, Msg::SaveFailed),
            );
        }
    }

    /// 气泡开关只影响显示和 1 秒刷新节奏，不重置计时，也不关闭提醒弹窗。
    fn set_bubble_enabled(&mut self, enabled: bool) {
        if self.cfg.show_bubble == enabled {
            return;
        }
        let now = now_ms();
        self.cfg.show_bubble = enabled;
        if enabled {
            self.bubble.reset_failure();
        }
        self.sync_bubble(now);
        self.update_tip(now);
        self.arm_timer(now);
        self.save_patch(&ConfigPatch {
            show_bubble: Some(enabled),
            ..ConfigPatch::default()
        });
    }

    /// 气泡大小只影响窗口尺寸和绘制缩放，不重置计时。
    fn set_bubble_scale(&mut self, percent: u32) {
        if self.cfg.bubble_scale == percent {
            return;
        }
        let now = now_ms();
        self.cfg.bubble_scale = percent;
        self.sync_bubble(now);
        self.save_patch(&ConfigPatch {
            bubble_scale: Some(percent),
            ..ConfigPatch::default()
        });
    }

    /// 气泡皮肤只影响配色，不重置计时。
    fn set_bubble_theme(&mut self, theme: BubbleTheme) {
        if self.cfg.bubble_theme == theme {
            return;
        }
        let now = now_ms();
        self.cfg.bubble_theme = theme;
        self.sync_bubble(now);
        self.save_patch(&ConfigPatch {
            bubble_theme: Some(theme),
            ..ConfigPatch::default()
        });
    }

    /// 锁屏配色写入配置，不重置计时，下次休息才生效。
    fn set_overlay_theme(&mut self, theme: OverlayTheme) {
        if self.cfg.overlay_theme == theme {
            return;
        }
        self.cfg.overlay_theme = theme;
        self.save_patch(&ConfigPatch {
            overlay_theme: Some(theme),
            ..ConfigPatch::default()
        });
    }

    /// 设置或清除锁屏图片。`None` 表示清除。不重置计时，下次休息才生效。
    fn set_overlay_image(&mut self, image: Option<String>) {
        if self.cfg.overlay_image == image {
            return;
        }
        self.cfg.overlay_image = image.clone();
        self.save_patch(&ConfigPatch {
            overlay_image: Some(image),
            ..ConfigPatch::default()
        });
    }

    fn update_tip(&mut self, now: u64) {
        let lang = i18n::current();
        let tip = match self.schedule.phase() {
            Phase::Working if self.schedule.warning_active(now) => {
                let secs = self.schedule.remaining_ms(now).div_ceil(1_000);
                i18n::tray_tip_warning(lang, secs)
            }
            Phase::Working => {
                let minutes = self.schedule.remaining_ms(now).saturating_add(59_999) / 60_000;
                i18n::tray_tip_work(lang, minutes.max(1))
            }
            Phase::Paused => i18n::tr(lang, Msg::TipPaused).to_owned(),
            Phase::Breaking => i18n::tr(lang, Msg::TipBreaking).to_owned(),
        };
        self.tray.update_tip(&tip);
    }

    fn bubble_should_show(&self) -> bool {
        view::bubble_visible(self.schedule.phase(), self.cfg.show_bubble, self.locked)
    }

    /// 工作且气泡可用时每秒刷新，暂停时保持静态文本。
    fn sync_bubble(&mut self, now: u64) {
        if !self.bubble_should_show() {
            self.bubble.hide();
            return;
        }
        if self.bubble.failed() {
            return;
        }
        let remaining = self.schedule.remaining_ms(now);
        let paused = self.schedule.phase() == Phase::Paused;
        let saved = self.cfg.bubble_position.coordinates();
        // 创建失败时静默降级，核心计时和托盘功能不受影响。
        self.bubble.show(
            remaining,
            paused,
            saved,
            self.cfg.bubble_scale,
            self.cfg.bubble_theme,
        );
    }

    /// 拖动结束或显示器变化后，把窗口实际左上角写回 INI；不走 apply_patch，避免重置计时。
    fn save_bubble_position(&mut self, x: i32, y: i32) {
        if self.cfg.bubble_position == BubblePosition::At(x, y) {
            return;
        }
        self.cfg.bubble_position = BubblePosition::At(x, y);
        self.save_patch(&ConfigPatch {
            bubble_position: Some(BubblePosition::At(x, y)),
            ..ConfigPatch::default()
        });
    }

    fn arm_timer(&mut self, now: u64) {
        let mut delay = self.schedule.next_wakeup_ms(now);
        if self.schedule.phase() == Phase::Working
            && self.bubble_should_show()
            && !self.bubble.failed()
        {
            delay = delay.min(1_000);
        }
        unsafe {
            SetTimer(self.hwnd, TIMER_ID, delay, None);
        }
    }

    /// 托盘缺失时重试添加，成功后显示一次带当前时长的启动气泡。
    /// 返回 false 表示启动失败，调用方应销毁主窗口退出。
    fn announce_startup(&mut self) -> bool {
        if !self.tray.is_added() {
            self.tray.readd();
            if !self.tray.is_added() {
                self.startup_attempts = self.startup_attempts.saturating_add(1);
                if self.startup_attempts >= STARTUP_RETRY_LIMIT {
                    unsafe {
                        KillTimer(self.hwnd, STARTUP_TIMER_ID);
                    }
                    let lang = i18n::current();
                    message_box(
                        lang,
                        i18n::tr(lang, Msg::TrayCreateFailed),
                        MB_OK | MB_ICONERROR,
                    );
                    return false;
                }
                unsafe {
                    SetTimer(self.hwnd, STARTUP_TIMER_ID, 1_000, None);
                }
                return true;
            }
        }

        unsafe {
            KillTimer(self.hwnd, STARTUP_TIMER_ID);
        }
        let lang = i18n::current();
        let text = i18n::startup_balloon(lang, self.cfg.work_minutes, self.cfg.break_minutes);
        if !self.tray.balloon(i18n::tr(lang, Msg::StartupTitle), &text) {
            message_box(
                lang,
                i18n::tr(lang, Msg::StartupBalloonFailed),
                MB_OK | MB_ICONWARNING,
            );
        }
        self.startup_announced = true;
        update::cleanup_backup();
        self.flush_hotkey_notice();
        true
    }

    fn on_timer(&mut self) {
        let now = now_ms();
        let lang = i18n::current();
        let events = self.schedule.tick(now);

        for event in events {
            match event {
                Event::Warn { secs_left } => {
                    update::suspend_prompt(self.hwnd);
                    if !self.popup.show(self.schedule.deadline_ms()) {
                        // 弹窗创建失败时保留原来的托盘气泡提醒。
                        let text = i18n::warn_balloon(lang, secs_left);
                        self.tray.balloon(i18n::tr(lang, Msg::AppName), &text);
                    }
                }
                Event::StartBreak => {
                    // 菜单的模态循环会分发 WM_TIMER；进入休息前先关闭菜单。
                    if MENU_OPEN.load(Ordering::SeqCst) {
                        unsafe {
                            EndMenu();
                        }
                    }
                    settings::close_without_save();
                    self.enter_break(now);
                }
                Event::EndBreak => {
                    self.stop_break_resources();
                    self.tray
                        .balloon(i18n::tr(lang, Msg::AppName), i18n::tr(lang, Msg::BreakOver));
                }
            }
        }

        if self.schedule.warning_active(now) {
            if self.popup.is_visible() {
                self.popup.refresh();
            }
        } else if self.popup.is_visible() {
            self.popup.hide();
        }

        if self.schedule.phase() == Phase::Breaking {
            // LL 钩子可能被系统静默卸载，休息期间随每秒刷新一起续装。
            if let Some(hooks) = self.hooks.as_mut() {
                hooks::reinstall(hooks);
            }
            self.overlay.refresh();
        }
        self.update_tip(now);
        self.sync_bubble(now);
        self.arm_timer(now);
    }

    fn enter_break(&mut self, now: u64) {
        update::suspend_prompt(self.hwnd);
        self.popup.hide();
        close_overlay_picker();
        let emergency = self.emergency_combo();
        let image = overlay_image_path(&self.cfg);
        let failed = self.overlay.start(
            self.schedule.deadline_ms(),
            emergency,
            self.cfg.overlay_theme,
            image.as_deref(),
        );
        if self.hooks.is_none() {
            self.hooks = Some(hooks::install(self.hwnd, emergency));
        }
        if failed {
            let lang = i18n::current();
            self.tray.balloon(
                i18n::tr(lang, Msg::AppName),
                i18n::tr(lang, Msg::OverlayImageFailed),
            );
        }
        self.update_tip(now);
        self.sync_bubble(now);
    }

    fn break_now(&mut self) {
        // 定时器可能已经在菜单打开期间进入了休息，此时不要重置休息截止时间。
        if self.schedule.phase() == Phase::Breaking {
            return;
        }
        let now = now_ms();
        self.schedule.start_break_now(now);
        self.enter_break(now);
        self.arm_timer(now);
    }

    fn toggle_pause(&mut self) {
        // 用户通过菜单操作说明已经回到前台，不再处于锁屏离开状态。
        self.away = false;
        let now = now_ms();
        match self.schedule.phase() {
            Phase::Working => self.schedule.pause(now),
            Phase::Paused => self.schedule.resume(now),
            Phase::Breaking => return,
        }
        self.popup.hide();
        self.update_tip(now);
        self.sync_bubble(now);
        self.arm_timer(now);
    }

    fn restart_work(&mut self) {
        if self.schedule.phase() == Phase::Breaking {
            return;
        }
        let now = now_ms();
        self.schedule.reset_work(now);
        self.popup.hide();
        self.update_tip(now);
        self.sync_bubble(now);
        self.arm_timer(now);
    }

    fn emergency_unlock(&mut self) {
        if !self.cfg.emergency_unlock || self.schedule.phase() != Phase::Breaking {
            return;
        }
        let now = now_ms();
        self.schedule.end_break_now(now);
        self.stop_break_resources();
        let lang = i18n::current();
        self.tray
            .balloon(i18n::tr(lang, Msg::AppName), i18n::tr(lang, Msg::BreakOver));
        self.update_tip(now);
        self.sync_bubble(now);
        self.arm_timer(now);
    }

    fn on_display_change(&mut self) {
        if self.schedule.phase() == Phase::Breaking {
            self.overlay.rebuild();
        }
        self.sync_bubble(now_ms());
        // 显示器拔插或缩放变化后，尺寸和位置可能越界；同步时不会移动已有窗口。
        self.bubble.reclamp();
    }

    fn stop_break_resources(&mut self) {
        if let Some(hooks) = self.hooks.take() {
            hooks::uninstall(hooks);
        }
        self.overlay.stop();
    }

    fn cleanup(&mut self) {
        global_hotkey::unregister_all(self.hwnd);
        settings::close_without_save();
        close_overlay_picker();
        unsafe {
            KillTimer(self.hwnd, TIMER_ID);
            KillTimer(self.hwnd, STARTUP_TIMER_ID);
            KillTimer(self.hwnd, update::TIMER_ID);
            KillTimer(self.hwnd, update::POLL_TIMER_ID);
        }
        self.stop_break_resources();
        self.popup.hide();
        self.bubble.hide();
        self.tray.remove();
        if self.wts_registered {
            unsafe {
                WTSUnRegisterSessionNotification(self.hwnd);
            }
            self.wts_registered = false;
        }
    }

    fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> WndOutcome {
        if msg == TASKBAR_CREATED.load(Ordering::Relaxed) && msg != 0 {
            self.tray.readd();
            self.update_tip(now_ms());
            if self.startup_announced {
                self.flush_hotkey_notice();
            }
            return WndOutcome::Handled(0);
        }

        match msg {
            WM_TIMER => {
                // 菜单打开期间也照常处理：TrackPopupMenu 的模态循环会分发 WM_TIMER。
                match wparam {
                    TIMER_ID => self.on_timer(),
                    STARTUP_TIMER_ID => {
                        if !self.announce_startup() {
                            return WndOutcome::DestroyMain;
                        }
                    }
                    update::TIMER_ID => self.automatic_update(),
                    update::POLL_TIMER_ID => return self.handle_update_result(),
                    _ => {}
                }
                WndOutcome::Handled(0)
            }
            WM_UPDATE_CHECKED | WM_UPDATE_DOWNLOADED => self.handle_update_result(),
            WM_TRAY_CALLBACK => {
                let mouse_msg = lparam as u32;
                if mouse_msg == WM_RBUTTONUP || mouse_msg == WM_CONTEXTMENU {
                    WndOutcome::ShowMenu
                } else if mouse_msg == WM_LBUTTONDBLCLK {
                    WndOutcome::OpenSettings
                } else if mouse_msg == NIN_BALLOONUSERCLICK && self.tray.take_update_balloon_click()
                {
                    self.request_update();
                    WndOutcome::ShowUpdate
                } else {
                    WndOutcome::Handled(0)
                }
            }
            WM_EMERGENCY_UNLOCK => {
                self.emergency_unlock();
                WndOutcome::Handled(0)
            }
            WM_HOTKEY => {
                // 设置窗口打开时所有者会被禁用，忽略注销前已经入队的热键消息。
                if !MENU_OPEN.load(Ordering::SeqCst)
                    && !self.locked
                    && self.schedule.phase() != Phase::Breaking
                    && unsafe { IsWindowEnabled(self.hwnd) != 0 }
                {
                    match wparam as i32 {
                        global_hotkey::ID_BREAK_NOW => self.break_now(),
                        global_hotkey::ID_TOGGLE_PAUSE => self.toggle_pause(),
                        _ => {}
                    }
                }
                WndOutcome::Handled(0)
            }
            WM_BUBBLE_MOVED => {
                self.save_bubble_position(wparam as i32, lparam as i32);
                WndOutcome::Handled(0)
            }
            WM_BUBBLE_SCALED => {
                let scale =
                    (wparam as u32).clamp(*BUBBLE_SCALE_RANGE.start(), *BUBBLE_SCALE_RANGE.end());
                self.set_bubble_scale(scale);
                WndOutcome::Handled(0)
            }
            WM_DISPLAYCHANGE => {
                self.on_display_change();
                WndOutcome::Handled(0)
            }
            WM_SETTINGCHANGE if wparam == SPI_SETWORKAREA as usize => {
                // 任务栏位置或占用区域改变时，分辨率可能不变，仍需重新夹取。
                self.bubble.reclamp();
                WndOutcome::Handled(0)
            }
            WM_WTSSESSION_CHANGE => {
                let now = now_ms();
                match wparam as u32 {
                    WTS_SESSION_LOCK if !self.locked => {
                        self.locked = true;
                        update::suspend_prompt(self.hwnd);
                        // 锁屏始终隐藏气泡；是否暂停计时仍由 reset_on_unlock 决定。
                        if self.cfg.reset_on_unlock && self.schedule.phase() == Phase::Working {
                            self.schedule.pause(now);
                            self.away = true;
                            self.popup.hide();
                            self.update_tip(now);
                        }
                        self.sync_bubble(now);
                        self.arm_timer(now);
                    }
                    WTS_SESSION_UNLOCK if self.locked => {
                        self.locked = false;
                        if self.cfg.reset_on_unlock && self.away {
                            self.schedule.reset_work(now);
                            self.away = false;
                            self.popup.hide();
                            self.update_tip(now);
                        }
                        self.sync_bubble(now);
                        self.arm_timer(now);
                    }
                    _ => {}
                }
                WndOutcome::Handled(0)
            }
            WM_POWERBROADCAST => {
                let event = wparam as u32;
                // 唤醒时若会话仍处于锁屏离开状态（away），保持暂停，等 WTS_SESSION_UNLOCK 再重置；
                // 只有正常工作时才直接重置，避免清掉 away 后在锁屏背后继续计时。
                if self.cfg.reset_on_unlock
                    && (event == PBT_APMRESUMEAUTOMATIC || event == PBT_APMRESUMESUSPEND)
                    && !self.away
                    && self.schedule.phase() == Phase::Working
                {
                    let now = now_ms();
                    self.schedule.reset_work(now);
                    self.popup.hide();
                    self.update_tip(now);
                    self.sync_bubble(now);
                    self.arm_timer(now);
                }
                WndOutcome::Handled(1)
            }
            WM_QUERYENDSESSION => WndOutcome::Handled(1),
            WM_ENDSESSION => {
                if wparam != 0 {
                    self.cleanup();
                    unsafe {
                        PostQuitMessage(0);
                    }
                }
                WndOutcome::Handled(0)
            }
            WM_CLOSE => {
                self.cleanup();
                WndOutcome::DestroyMain
            }
            WM_DESTROY => {
                self.cleanup();
                unsafe {
                    PostQuitMessage(0);
                }
                WndOutcome::Handled(0)
            }
            _ => WndOutcome::Default,
        }
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let outcome = APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut slot) => match slot.as_mut() {
            Some(app) => app.handle_message(msg, wparam, lparam),
            None => WndOutcome::Default,
        },
        Err(_) => WndOutcome::Default,
    });

    match outcome {
        WndOutcome::Handled(value) => value,
        WndOutcome::Default => DefWindowProcW(hwnd, msg, wparam, lparam),
        WndOutcome::ShowMenu => {
            show_tray_menu(hwnd);
            0
        }
        WndOutcome::OpenSettings => {
            open_settings(hwnd);
            0
        }
        WndOutcome::ShowUpdate => {
            update::show_prompt(hwnd);
            0
        }
        WndOutcome::DestroyMain => {
            DestroyWindow(hwnd);
            0
        }
    }
}

/// 弹出托盘菜单。菜单期间不暂停定时器：TrackPopupMenu 的模态循环会分发 WM_TIMER，
/// 若计时到点会在关闭菜单后进入休息。
unsafe fn show_tray_menu(hwnd: HWND) {
    if !OVERLAY_PICKER.with(Cell::get).is_null()
        || settings::bring_to_front()
        || IsWindowEnabled(hwnd) == 0
        || MENU_OPEN.load(Ordering::SeqCst)
    {
        return;
    }
    let state = APP.with(|cell| {
        let slot = cell.try_borrow().ok()?;
        let app = slot.as_ref()?;
        (app.schedule.phase() != Phase::Breaking).then(|| {
            (
                app.schedule.phase() == Phase::Paused,
                app.cfg.clone(),
                app.updater.menu_item(i18n::current()),
            )
        })
    });
    let Some((paused, cfg, update_item)) = state else {
        return;
    };
    MENU_OPEN.store(true, Ordering::SeqCst);
    let action = tray::show_menu(hwnd, paused, &cfg, &update_item);
    MENU_OPEN.store(false, Ordering::SeqCst);

    // 任何模态窗口都必须在释放 APP 借用后打开，确保 WM_TIMER 能重入。
    if action == Some(tray::MenuAction::OpenSettings) {
        open_settings(hwnd);
        return;
    }
    if action == Some(tray::MenuAction::CheckUpdate) {
        APP.with(|cell| {
            if let Some(app) = cell.borrow_mut().as_mut() {
                app.request_update();
            }
        });
        update::show_prompt(hwnd);
        return;
    }
    if action == Some(tray::MenuAction::ChooseOverlayImage) {
        // 取消对话框则不改配置。
        if let Some(path) = pick_overlay_image(hwnd) {
            APP.with(|cell| {
                if let Some(app) = cell.borrow_mut().as_mut() {
                    if app.schedule.phase() != Phase::Breaking {
                        app.set_overlay_image(Some(path));
                    }
                }
            });
        }
        return;
    }
    let destroy = APP.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(app) = slot.as_mut() else {
            return false;
        };
        match action {
            Some(tray::MenuAction::BreakNow) => app.break_now(),
            Some(tray::MenuAction::TogglePause) => app.toggle_pause(),
            Some(tray::MenuAction::Restart) => app.restart_work(),
            Some(tray::MenuAction::ToggleBubble) => {
                let enabled = !app.cfg.show_bubble;
                app.set_bubble_enabled(enabled);
            }
            Some(tray::MenuAction::SetBubbleScale(value)) => app.set_bubble_scale(value),
            Some(tray::MenuAction::SetBubbleTheme(value)) => app.set_bubble_theme(value),
            Some(tray::MenuAction::SetOverlayTheme(value)) => app.set_overlay_theme(value),
            Some(tray::MenuAction::ClearOverlayImage) => app.set_overlay_image(None),
            Some(tray::MenuAction::SetWork(value)) => {
                app.apply_patch(ConfigPatch {
                    work_minutes: Some(value),
                    ..ConfigPatch::default()
                });
            }
            Some(tray::MenuAction::SetBreak(value)) => {
                app.apply_patch(ConfigPatch {
                    break_minutes: Some(value),
                    ..ConfigPatch::default()
                });
            }
            Some(tray::MenuAction::SetWarn(value)) => {
                app.apply_patch(ConfigPatch {
                    warn_seconds: Some(value),
                    ..ConfigPatch::default()
                });
            }
            Some(tray::MenuAction::Exit) => {
                app.cleanup();
                return true;
            }
            _ => {}
        }
        app.update_tip(now_ms());
        app.arm_timer(now_ms());
        false
    });
    if destroy {
        DestroyWindow(hwnd);
    }
}

/// 系统对话框自带模态消息循环；调用前后均只短暂借用 APP。
unsafe fn open_settings(hwnd: HWND) {
    if !OVERLAY_PICKER.with(Cell::get).is_null() {
        return;
    }
    if settings::bring_to_front() || MENU_OPEN.load(Ordering::SeqCst) {
        return;
    }
    if IsWindowEnabled(hwnd) == 0 {
        return;
    }
    let cfg = APP.with(|cell| {
        let slot = cell.try_borrow().ok()?;
        let app = slot.as_ref()?;
        (app.schedule.phase() != Phase::Breaking).then(|| app.cfg.clone())
    });
    let Some(cfg) = cfg else {
        return;
    };
    // 设置窗口里的热键控件需要收到按键；已注册的全局热键会被系统直接截走。
    global_hotkey::unregister_all(hwnd);
    let patch = settings::show(hwnd, &cfg);
    if IsWindow(hwnd) == 0 {
        return;
    }
    APP.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return;
        };
        let Some(app) = slot.as_mut() else {
            return;
        };
        let reregistered = patch.is_some_and(|patch| app.apply_patch(patch));
        if !reregistered {
            app.register_global_hotkeys();
        }
        app.arm_timer(now_ms());
    });
}

/// 选择 jpg、jpeg、png 或 bmp。取消或失败时返回 `None`。
unsafe fn pick_overlay_image(owner: HWND) -> Option<String> {
    let lang = i18n::current();
    let filter = image_file_filter(lang);
    let title = wide(i18n::tr(lang, Msg::TrayChooseOverlayImage));
    let mut file = vec![0_u16; 32_768];
    let mut dialog: OPENFILENAMEW = std::mem::zeroed();
    dialog.lStructSize = u32::try_from(size_of::<OPENFILENAMEW>()).unwrap_or(u32::MAX);
    dialog.hwndOwner = owner;
    dialog.lpstrFilter = filter.as_ptr();
    dialog.lpstrFile = file.as_mut_ptr();
    dialog.nMaxFile = u32::try_from(file.len()).unwrap_or(u32::MAX);
    dialog.lpstrTitle = title.as_ptr();
    dialog.Flags = OFN_FILEMUSTEXIST
        | OFN_PATHMUSTEXIST
        | OFN_HIDEREADONLY
        | OFN_EXPLORER
        | OFN_NOCHANGEDIR
        | OFN_ENABLEHOOK;
    dialog.nFilterIndex = 1;
    dialog.lpfnHook = Some(overlay_picker_hook);
    let selected = GetOpenFileNameW(&mut dialog);
    OVERLAY_PICKER.with(|picker| picker.set(std::ptr::null_mut()));
    if selected == 0 {
        return None;
    }
    let end = file
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(file.len());
    let path = String::from_utf16_lossy(&file[..end]);
    (!path.is_empty()).then_some(path)
}

unsafe extern "system" fn overlay_picker_hook(
    child: HWND,
    message: u32,
    _wparam: WPARAM,
    _lparam: LPARAM,
) -> usize {
    if message == WM_INITDIALOG {
        // Explorer 样式的钩子接收子窗口句柄，取消命令要发给父对话框。
        OVERLAY_PICKER.with(|picker| picker.set(GetParent(child)));
    }
    0
}

fn close_overlay_picker() {
    let dialog = OVERLAY_PICKER.with(Cell::get);
    if !dialog.is_null() {
        unsafe { PostMessageW(dialog, WM_COMMAND, IDCANCEL as WPARAM, 0) };
    }
}

fn image_file_filter(lang: Lang) -> Vec<u16> {
    let mut filter = Vec::new();
    filter.extend(i18n::tr(lang, Msg::OverlayImageFilter).encode_utf16());
    filter.push(0);
    filter.extend("*.jpg;*.jpeg;*.png;*.bmp".encode_utf16());
    filter.push(0);
    filter.push(0);
    filter
}
