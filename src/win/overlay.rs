//! 全屏遮罩窗口。每个显示器一个顶层置顶窗口，GDI 双缓冲绘制背景和倒计时。
//! 背景可以是配色纯色，或一张等比铺满、居中裁切的图片加暗色遮罩。

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};

use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    AlphaBlend, BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, EnumDisplayMonitors, FillRect,
    GetMonitorInfoW, GetObjectW, InvalidateRect, SelectObject, SetBkMode, SetBrushOrgEx,
    SetStretchBltMode, SetTextColor, StretchBlt, AC_SRC_OVER, BITMAP, BLENDFUNCTION,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CALCRECT, DT_CENTER,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_BOLD, HALFTONE, HBITMAP, HDC, HMONITOR,
    MONITORINFO, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromFile, GdipCreateHBITMAPFromBitmap, GdipDisposeImage, GdiplusShutdown,
    GdiplusStartup, GdiplusStartupInput, GpBitmap, Ok as GP_OK,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics, LoadCursorW,
    RegisterClassW, SetWindowPos, HWND_TOPMOST, IDC_ARROW, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
    SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, WM_CLOSE, WM_ERASEBKGND, WM_PAINT, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use super::wide;
use crate::config::OverlayTheme;
use crate::hotkey::Hotkey;
use crate::view::{self, overlay_palette, OVERLAY_IMAGE_ALPHA, OVERLAY_TEXT_ALPHA};

const OVERLAY_CLASS: &str = "Liftly.Overlay";

static CLASS_REGISTERED: Once = Once::new();
static BREAK_DEADLINE_MS: AtomicU64 = AtomicU64::new(0);
/// 规范化后的紧急解锁组合键文字；`None` 表示本次休息不显示组合键。
static EMERGENCY_LABEL: Mutex<Option<String>> = Mutex::new(None);
static COLOR_BG: AtomicU32 = AtomicU32::new(rgb(20, 24, 28));
static COLOR_TITLE: AtomicU32 = AtomicU32::new(rgb(238, 243, 248));
static COLOR_COUNTDOWN: AtomicU32 = AtomicU32::new(rgb(112, 198, 255));
static COLOR_HINT: AtomicU32 = AtomicU32::new(rgb(150, 162, 174));
static OVERLAY_BITMAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static GDIPLUS_TOKEN: AtomicUsize = AtomicUsize::new(0);
static GDIPLUS_ON: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub struct Overlay {
    windows: Vec<HWND>,
}

impl Overlay {
    pub fn new() -> Self {
        Self::default()
    }

    /// 显示遮罩。图片加载失败时退回纯色并返回 `true`，不弹窗，窗口仍会创建。
    pub fn start(
        &mut self,
        deadline_ms: u64,
        emergency: Option<Hotkey>,
        theme: OverlayTheme,
        image: Option<&str>,
    ) -> bool {
        self.stop();
        ensure_class();

        BREAK_DEADLINE_MS.store(deadline_ms, Ordering::SeqCst);
        set_emergency_label(emergency);
        let palette = overlay_palette(theme);
        COLOR_BG.store(rgb_tuple(palette.background), Ordering::SeqCst);
        COLOR_TITLE.store(rgb_tuple(palette.title), Ordering::SeqCst);
        COLOR_COUNTDOWN.store(rgb_tuple(palette.countdown), Ordering::SeqCst);
        COLOR_HINT.store(rgb_tuple(palette.hint), Ordering::SeqCst);

        let image_failed =
            image.is_some_and(|path| unsafe { !load_overlay_bitmap(path, palette.background) });
        self.rebuild();
        image_failed
    }

    /// 显示器布局变化时重建窗口，沿用本次休息的配色和已解码的图片。
    pub fn rebuild(&mut self) {
        self.destroy_windows();
        let mut monitors = unsafe { collect_monitors() };
        if monitors.is_empty() {
            monitors.push(fallback_monitor());
        }

        for rect in monitors {
            let hwnd = unsafe { create_overlay_window(rect) };
            if !hwnd.is_null() {
                self.windows.push(hwnd);
            }
        }
    }

    fn destroy_windows(&mut self) {
        unsafe {
            for hwnd in self.windows.drain(..) {
                DestroyWindow(hwnd);
            }
        }
    }

    pub fn stop(&mut self) {
        self.destroy_windows();
        unsafe { release_overlay_image() };
        BREAK_DEADLINE_MS.store(0, Ordering::SeqCst);
        set_emergency_label(None);
    }

    /// 每秒刷新倒计时，并重新压到所有置顶窗口之上。
    pub fn refresh(&self) {
        unsafe {
            for &hwnd in &self.windows {
                InvalidateRect(hwnd, std::ptr::null(), 0);
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
}

fn set_emergency_label(emergency: Option<Hotkey>) {
    let mut slot = EMERGENCY_LABEL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = emergency.map(|hotkey| hotkey.to_string());
}

fn emergency_label() -> Option<String> {
    EMERGENCY_LABEL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn ensure_class() {
    CLASS_REGISTERED.call_once(|| unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class = wide(OVERLAY_CLASS);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
    });
}

unsafe fn collect_monitors() -> Vec<RECT> {
    let mut monitors: Vec<RECT> = Vec::new();
    let data = &mut monitors as *mut Vec<RECT> as LPARAM;
    let ok = EnumDisplayMonitors(
        std::ptr::null_mut(),
        std::ptr::null(),
        Some(monitor_enum_proc),
        data,
    );
    if ok == 0 {
        monitors.clear();
    }
    monitors
}

unsafe extern "system" fn monitor_enum_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(monitor, &mut info) != 0 {
        (*(data as *mut Vec<RECT>)).push(info.rcMonitor);
    }
    1
}

fn fallback_monitor() -> RECT {
    unsafe {
        let mut width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let mut height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let mut left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let mut top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        if width <= 0 || height <= 0 {
            width = GetSystemMetrics(SM_CXSCREEN);
            height = GetSystemMetrics(SM_CYSCREEN);
            left = 0;
            top = 0;
        }
        RECT {
            left,
            top,
            right: left.saturating_add(width),
            bottom: top.saturating_add(height),
        }
    }
}

unsafe fn create_overlay_window(rect: RECT) -> HWND {
    let width = rect.right.saturating_sub(rect.left);
    let height = rect.bottom.saturating_sub(rect.top);
    if width <= 0 || height <= 0 {
        return std::ptr::null_mut();
    }

    let hinstance = GetModuleHandleW(std::ptr::null());
    let class = wide(OVERLAY_CLASS);
    let title = wide(crate::i18n::overlay_window_title(crate::i18n::current()));
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        class.as_ptr(),
        title.as_ptr(),
        WS_POPUP | WS_VISIBLE,
        rect.left,
        rect.top,
        width,
        height,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        hinstance,
        std::ptr::null(),
    );
    if !hwnd.is_null() {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    hwnd
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        // 遮罩不允许被关闭；退出流程由主窗口控制。
        WM_CLOSE => 0,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct TextLine<'a> {
    text: &'a str,
    size: i32,
    weight: i32,
    color: u32,
    top: i32,
}

unsafe fn paint(hwnd: HWND) {
    let mut paint_struct: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut paint_struct);
    if hdc.is_null() {
        return;
    }

    let mut client: RECT = std::mem::zeroed();
    if GetClientRect(hwnd, &mut client) == 0 {
        EndPaint(hwnd, &paint_struct);
        return;
    }
    let width = client.right.saturating_sub(client.left);
    let height = client.bottom.saturating_sub(client.top);
    if width <= 0 || height <= 0 {
        EndPaint(hwnd, &paint_struct);
        return;
    }

    let memory_dc = CreateCompatibleDC(hdc);
    if memory_dc.is_null() {
        EndPaint(hwnd, &paint_struct);
        return;
    }
    let bitmap = CreateCompatibleBitmap(hdc, width, height);
    if bitmap.is_null() {
        DeleteDC(memory_dc);
        EndPaint(hwnd, &paint_struct);
        return;
    }

    let old_bitmap = SelectObject(memory_dc, bitmap);
    let image_visible = paint_background(memory_dc, hdc, &client);
    let image_dc = image_visible.then_some(hdc);

    let title_size = (height / 10).clamp(24, 220);
    let countdown_size = (height / 20).clamp(20, 120);
    let hint_size = (height / 40).clamp(14, 60);

    let lang = crate::i18n::current();
    let title_text = crate::i18n::overlay_title(lang);
    let title = TextLine {
        text: title_text,
        size: title_size,
        weight: FW_BOLD as i32,
        color: COLOR_TITLE.load(Ordering::SeqCst),
        top: height * 38 / 100,
    };
    draw_line(memory_dc, &title, width, image_dc);

    let remaining = BREAK_DEADLINE_MS
        .load(Ordering::SeqCst)
        .saturating_sub(GetTickCount64());
    let countdown_text = crate::i18n::overlay_countdown(lang, remaining);
    let countdown = TextLine {
        text: &countdown_text,
        size: countdown_size,
        weight: FW_BOLD as i32,
        color: COLOR_COUNTDOWN.load(Ordering::SeqCst),
        top: height * 53 / 100,
    };
    draw_line(memory_dc, &countdown, width, image_dc);

    let emergency_label = emergency_label();
    let hint_text = crate::i18n::overlay_hint(lang, emergency_label.as_deref());
    let hint = TextLine {
        text: &hint_text,
        size: hint_size,
        weight: 400,
        color: COLOR_HINT.load(Ordering::SeqCst),
        top: height * 70 / 100,
    };
    draw_line(memory_dc, &hint, width, image_dc);

    BitBlt(hdc, 0, 0, width, height, memory_dc, 0, 0, SRCCOPY);

    SelectObject(memory_dc, old_bitmap);
    DeleteObject(bitmap);
    DeleteDC(memory_dc);
    EndPaint(hwnd, &paint_struct);
}

unsafe fn paint_background(dest: HDC, screen: HDC, rect: &RECT) -> bool {
    let background = COLOR_BG.load(Ordering::SeqCst);
    let bitmap = OVERLAY_BITMAP.load(Ordering::SeqCst);
    if !bitmap.is_null()
        && blit_cover(dest, bitmap, rect.right, rect.bottom)
        && blend_scrim(dest, screen, rect, background, OVERLAY_IMAGE_ALPHA)
    {
        return true;
    }
    fill_background(dest, rect, background);
    false
}

unsafe fn blit_cover(dest: HDC, bitmap: HBITMAP, width: i32, height: i32) -> bool {
    let mut info: BITMAP = std::mem::zeroed();
    if GetObjectW(
        bitmap,
        size_of::<BITMAP>() as i32,
        &mut info as *mut BITMAP as *mut c_void,
    ) == 0
    {
        return false;
    }
    let Some(src) = view::overlay_cover_source(info.bmWidth, info.bmHeight, width, height) else {
        return false;
    };
    let src_dc = CreateCompatibleDC(dest);
    if src_dc.is_null() {
        return false;
    }
    let old = SelectObject(src_dc, bitmap);
    SetStretchBltMode(dest, HALFTONE);
    SetBrushOrgEx(dest, 0, 0, std::ptr::null_mut());
    let ok = StretchBlt(
        dest, 0, 0, width, height, src_dc, src.x, src.y, src.width, src.height, SRCCOPY,
    );
    SelectObject(src_dc, old);
    DeleteDC(src_dc);
    ok != 0
}

unsafe fn blend_scrim(dest: HDC, screen: HDC, rect: &RECT, color: u32, alpha: u8) -> bool {
    let src_dc = CreateCompatibleDC(screen);
    if src_dc.is_null() {
        return false;
    }
    let bitmap = CreateCompatibleBitmap(screen, 1, 1);
    if bitmap.is_null() {
        DeleteDC(src_dc);
        return false;
    }
    let old = SelectObject(src_dc, bitmap);
    let pixel = RECT {
        left: 0,
        top: 0,
        right: 1,
        bottom: 1,
    };
    fill_background(src_dc, &pixel, color);
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: 0,
    };
    let ok = AlphaBlend(
        dest,
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
        src_dc,
        0,
        0,
        1,
        1,
        blend,
    );
    SelectObject(src_dc, old);
    DeleteObject(bitmap);
    DeleteDC(src_dc);
    ok != 0
}

/// 用 GDI+ 把图片转成 `HBITMAP`。失败时不留位图，并立刻关闭 GDI+。
unsafe fn load_overlay_bitmap(path: &str, (red, green, blue): (u8, u8, u8)) -> bool {
    let mut token = 0usize;
    let input = GdiplusStartupInput {
        GdiplusVersion: 1,
        DebugEventCallback: 0,
        SuppressBackgroundThread: 0,
        SuppressExternalCodecs: 0,
    };
    if GdiplusStartup(&mut token, &input, std::ptr::null_mut()) != GP_OK {
        return false;
    }

    let filename = wide(path);
    let mut source: *mut GpBitmap = std::ptr::null_mut();
    let created = GdipCreateBitmapFromFile(filename.as_ptr(), &mut source);
    if created != GP_OK || source.is_null() {
        if !source.is_null() {
            GdipDisposeImage(source.cast());
        }
        GdiplusShutdown(token);
        return false;
    }

    let mut hbitmap: HBITMAP = std::ptr::null_mut();
    // GDI+ 接收 ARGB，把 PNG 透明像素合成到当前配色的不透明背景上。
    let background =
        (0xff << 24) | (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue);
    let converted = GdipCreateHBITMAPFromBitmap(source, &mut hbitmap, background);
    GdipDisposeImage(source.cast());
    if converted != GP_OK || hbitmap.is_null() || !bitmap_usable(hbitmap) {
        if !hbitmap.is_null() {
            DeleteObject(hbitmap);
        }
        GdiplusShutdown(token);
        return false;
    }

    OVERLAY_BITMAP.store(hbitmap, Ordering::SeqCst);
    GDIPLUS_TOKEN.store(token, Ordering::SeqCst);
    GDIPLUS_ON.store(true, Ordering::SeqCst);
    true
}

unsafe fn bitmap_usable(bitmap: HBITMAP) -> bool {
    let mut info: BITMAP = std::mem::zeroed();
    if GetObjectW(
        bitmap,
        size_of::<BITMAP>() as i32,
        &mut info as *mut BITMAP as *mut c_void,
    ) == 0
    {
        return false;
    }
    info.bmWidth > 0 && info.bmHeight > 0
}

unsafe fn release_overlay_image() {
    let bitmap = OVERLAY_BITMAP.swap(std::ptr::null_mut(), Ordering::SeqCst);
    if !bitmap.is_null() {
        DeleteObject(bitmap);
    }
    if GDIPLUS_ON.swap(false, Ordering::SeqCst) {
        let token = GDIPLUS_TOKEN.swap(0, Ordering::SeqCst);
        GdiplusShutdown(token);
    }
}

unsafe fn fill_background(hdc: HDC, rect: &RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    if !brush.is_null() {
        FillRect(hdc, rect, brush);
        DeleteObject(brush);
    }
}

unsafe fn draw_line(hdc: HDC, line: &TextLine, width: i32, image_dc: Option<HDC>) {
    if line.size <= 0 || width <= 0 {
        return;
    }
    let face = wide("Microsoft YaHei UI");
    let font = CreateFontW(
        line.size,
        0,
        0,
        0,
        line.weight,
        0,
        0,
        0,
        u32::from(DEFAULT_CHARSET),
        u32::from(OUT_DEFAULT_PRECIS),
        u32::from(CLIP_DEFAULT_PRECIS),
        u32::from(CLEARTYPE_QUALITY),
        u32::from(DEFAULT_PITCH | FF_DONTCARE),
        face.as_ptr(),
    );
    if font.is_null() {
        return;
    }

    let old_font = SelectObject(hdc, font);
    SetTextColor(hdc, line.color);
    SetBkMode(hdc, TRANSPARENT as i32);

    let line_height = (line.size * 3 / 2).max(line.size);
    let mut rect = RECT {
        left: 0,
        top: line.top,
        right: width,
        bottom: line.top.saturating_add(line_height),
    };
    let text = wide(line.text);
    if let Some(screen) = image_dc {
        // 只在文字周围加深底色，避免亮图上的提示难以辨认。
        let mut bounds = rect;
        DrawTextW(
            hdc,
            text.as_ptr(),
            -1,
            &mut bounds,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        let padding = (line.size / 4).max(4);
        let left = ((width - bounds.right - padding * 2) / 2).max(0);
        let backdrop = RECT {
            left,
            right: width - left,
            ..rect
        };
        if !blend_scrim(hdc, screen, &backdrop, 0, OVERLAY_TEXT_ALPHA) {
            fill_background(hdc, &backdrop, COLOR_BG.load(Ordering::SeqCst));
        }
    }
    DrawTextW(
        hdc,
        text.as_ptr(),
        -1,
        &mut rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );

    SelectObject(hdc, old_font);
    DeleteObject(font);
}

const fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    (red as u32) | ((green as u32) << 8) | ((blue as u32) << 16)
}

const fn rgb_tuple((red, green, blue): (u8, u8, u8)) -> u32 {
    rgb(red, green, blue)
}
