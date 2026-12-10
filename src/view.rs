//! 仅包含可跨平台测试的展示逻辑，供 Windows 倒计时气泡和锁屏遮罩使用。

use crate::config::{BubbleTheme, OverlayTheme, BUBBLE_SCALE_RANGE};
use crate::schedule::Phase;

/// 倒计时气泡在 96 DPI 下的基准宽度。单行布局下文字区为 134−9−22−4−9＝90，仍能完整显示最长倒计时。
pub const BUBBLE_BASE_WIDTH: i32 = 134;
/// 倒计时气泡在 96 DPI 下的基准高度。单行倒计时。
pub const BUBBLE_BASE_HEIGHT: i32 = 32;
/// 气泡默认距工作区边缘的间距（96 DPI）。
pub const BUBBLE_BASE_MARGIN: i32 = 16;
/// 气泡左右内边距（96 DPI）。
pub const BUBBLE_PAD: i32 = 9;
/// 右侧品牌图标边长（96 DPI）。随单行高度缩小。
pub const BUBBLE_ICON: i32 = 22;
/// 文字区与图标之间的间距（96 DPI）。略紧以便英文最长倒计时 “Break in 600:00” 也能放下。
pub const BUBBLE_GAP: i32 = 4;

/// 屏幕工作区，使用 Win32 的 `(left, top, right, bottom)` 约定，但不依赖 Windows 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WorkArea {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
}

/// 气泡窗口的左上角与尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BubbleRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// 把 96 DPI 下的基准尺寸换算到目标 DPI；四舍五入，保证高 DPI 下文字不缩得过小。
pub fn scale_for_dpi(value: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 {
        96
    } else {
        dpi.min(i32::MAX as u32) as i32
    };
    (value.saturating_mul(dpi).saturating_add(48)) / 96
}

/// 把真实 DPI 和用户缩放百分比合成气泡绘制用的有效 DPI。
/// `dpi` 为 0 时按 96 处理；缩放百分比夹到合法范围；结果至少为 1。
pub fn bubble_dpi(dpi: u32, scale_percent: u32) -> u32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    let scale = scale_percent.clamp(*BUBBLE_SCALE_RANGE.start(), *BUBBLE_SCALE_RANGE.end());
    (dpi.saturating_mul(scale).saturating_add(50) / 100).max(1)
}

pub fn bubble_size(dpi: u32, scale: u32) -> (i32, i32) {
    let dpi = bubble_dpi(dpi, scale);
    (
        scale_for_dpi(BUBBLE_BASE_WIDTH, dpi).max(1),
        scale_for_dpi(BUBBLE_BASE_HEIGHT, dpi).max(1),
    )
}

pub fn bubble_margin(dpi: u32) -> i32 {
    scale_for_dpi(BUBBLE_BASE_MARGIN, dpi).max(0)
}

/// 当前窗口宽度下文字区的像素宽度；过窄时返回 0。
pub fn bubble_text_width(width: i32, dpi: u32) -> i32 {
    let pad = scale_for_dpi(BUBBLE_PAD, dpi);
    let icon = scale_for_dpi(BUBBLE_ICON, dpi);
    let gap = scale_for_dpi(BUBBLE_GAP, dpi);
    width
        .saturating_sub(pad)
        .saturating_sub(icon)
        .saturating_sub(gap)
        .saturating_sub(pad)
        .max(0)
}

/// 气泡圆角在基准高度下的半径（96 DPI 逻辑像素）。
pub const BUBBLE_BASE_RADIUS: i32 = 6;

/// 按窗口实际高度等比计算圆角半径，至少为 1。命中测试和绘制共用这一个函数。
pub fn bubble_radius(height: i32) -> i32 {
    (BUBBLE_BASE_RADIUS.saturating_mul(height) / BUBBLE_BASE_HEIGHT).max(1)
}

/// 像素 `(px, py)` 被 `width`×`height` 圆角矩形覆盖的比例：0 为完全在外，255 为完全在内。
///
/// 取像素中心 `(px + 0.5, py + 0.5)` 到圆角矩形边界的有向距离，在边界附近约 1 像素内线性过渡，
/// 得到抗锯齿边缘。`inset` 把四边同时向内收缩，半径变为 `radius - inset`（最小 0），用来求边框内沿。
pub fn rounded_rect_coverage(
    px: i32,
    py: i32,
    width: i32,
    height: i32,
    radius: i32,
    inset: i32,
) -> u8 {
    let inset = inset.max(0);
    let inner_width = f64::from(width) - 2.0 * f64::from(inset);
    let inner_height = f64::from(height) - 2.0 * f64::from(inset);
    if inner_width <= 0.0 || inner_height <= 0.0 {
        return 0;
    }
    let half_width = inner_width / 2.0;
    let half_height = inner_height / 2.0;
    let radius = f64::from(radius.saturating_sub(inset).max(0))
        .min(half_width)
        .min(half_height);
    // 以收缩后矩形的中心为原点，四个角因此天然对称。
    let x = f64::from(px) + 0.5 - f64::from(inset) - half_width;
    let y = f64::from(py) + 0.5 - f64::from(inset) - half_height;
    let qx = x.abs() - (half_width - radius);
    let qy = y.abs() - (half_height - radius);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    let distance = outside + inside - radius;
    let coverage = (0.5 - distance).clamp(0.0, 1.0);
    (coverage * 255.0).round() as u8
}

/// 合成一个预乘 alpha 的 32 位像素 `0xAARRGGBB`（与 32 位 DIB 的 BGRA 字节序一致）。
///
/// `content` 为已画内容的 `0x00RRGGBB`；按边框内沿覆盖率 `inner` 在边框色和内容之间插值；
/// 像素 alpha 为外沿覆盖率 `outer` 乘整体透明度 `alpha`，最后对颜色通道做预乘。
pub fn bubble_pixel(content: u32, border: (u8, u8, u8), outer: u8, inner: u8, alpha: u8) -> u32 {
    let alpha = mul_div_255(outer, alpha);
    if alpha == 0 {
        return 0;
    }
    let channel = |shift: u32, border: u8| {
        let content = ((content >> shift) & 0xff) as u8;
        let mixed = lerp_255(border, content, inner);
        u32::from(mul_div_255(mixed, alpha)) << shift
    };
    (u32::from(alpha) << 24) | channel(16, border.0) | channel(8, border.1) | channel(0, border.2)
}

fn mul_div_255(a: u8, b: u8) -> u8 {
    ((u32::from(a) * u32::from(b) + 127) / 255) as u8
}

fn lerp_255(from: u8, to: u8, t: u8) -> u8 {
    let t = u32::from(t);
    ((u32::from(from) * (255 - t) + u32::from(to) * t + 127) / 255) as u8
}

/// 气泡配色，均为 RGB 三元组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BubblePalette {
    pub background: (u8, u8, u8),
    pub border: (u8, u8, u8),
    pub countdown: (u8, u8, u8),
    /// 暂停时的文字颜色。
    pub status: (u8, u8, u8),
}

/// 按皮肤和工作/暂停状态返回配色。Green 工作态沿用原浅绿卡片。
pub fn bubble_palette(theme: BubbleTheme, paused: bool) -> BubblePalette {
    match (theme, paused) {
        (BubbleTheme::Green, false) => BubblePalette {
            background: (239, 248, 225),
            border: (115, 181, 83),
            countdown: (43, 82, 43),
            status: (58, 104, 48),
        },
        (BubbleTheme::Green, true) => BubblePalette {
            background: (255, 248, 225),
            border: (199, 162, 91),
            countdown: (43, 82, 43),
            status: (143, 99, 27),
        },
        (BubbleTheme::Blue, false) => BubblePalette {
            background: (225, 240, 255),
            border: (70, 140, 210),
            countdown: (30, 70, 120),
            status: (40, 90, 150),
        },
        (BubbleTheme::Blue, true) => BubblePalette {
            background: (232, 238, 246),
            border: (120, 140, 170),
            countdown: (50, 70, 100),
            status: (80, 90, 120),
        },
        (BubbleTheme::Orange, false) => BubblePalette {
            background: (255, 243, 224),
            border: (224, 140, 60),
            countdown: (140, 70, 20),
            status: (160, 85, 30),
        },
        (BubbleTheme::Orange, true) => BubblePalette {
            background: (255, 236, 210),
            border: (180, 110, 50),
            countdown: (120, 70, 30),
            status: (130, 80, 40),
        },
        (BubbleTheme::Dark, false) => BubblePalette {
            background: (40, 44, 52),
            border: (90, 160, 90),
            countdown: (210, 220, 210),
            status: (140, 190, 140),
        },
        (BubbleTheme::Dark, true) => BubblePalette {
            background: (50, 44, 36),
            border: (180, 140, 70),
            countdown: (230, 210, 170),
            status: (200, 170, 100),
        },
        (BubbleTheme::Pink, false) => BubblePalette {
            background: (255, 236, 242),
            border: (232, 128, 163),
            countdown: (150, 45, 90),
            status: (175, 72, 110),
        },
        (BubbleTheme::Pink, true) => BubblePalette {
            background: (255, 242, 236),
            border: (186, 142, 156),
            countdown: (140, 55, 85),
            status: (158, 78, 102),
        },
    }
}

/// 锁屏遮罩的背景、标题、倒计时和提示颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayPalette {
    pub background: (u8, u8, u8),
    pub title: (u8, u8, u8),
    pub countdown: (u8, u8, u8),
    pub hint: (u8, u8, u8),
}

/// 图片上的配色遮罩不透明度，140/255 约为 55%。
pub const OVERLAY_IMAGE_ALPHA: u8 = 140;
/// 文字周围叠加黑色，确保在纯白图片上也能达到 4.5 的对比度。
pub const OVERLAY_TEXT_ALPHA: u8 = 192;

/// 按锁屏配色返回四色。`Dark` 与原先写死的遮罩颜色一致。
pub fn overlay_palette(theme: OverlayTheme) -> OverlayPalette {
    match theme {
        OverlayTheme::Dark => OverlayPalette {
            background: (20, 24, 28),
            title: (238, 243, 248),
            countdown: (112, 198, 255),
            hint: (150, 162, 174),
        },
        OverlayTheme::Navy => OverlayPalette {
            background: (10, 22, 48),
            title: (236, 242, 252),
            countdown: (140, 196, 255),
            hint: (168, 186, 214),
        },
        OverlayTheme::Forest => OverlayPalette {
            background: (14, 32, 22),
            title: (236, 246, 236),
            countdown: (150, 220, 160),
            hint: (168, 196, 172),
        },
        OverlayTheme::Warm => OverlayPalette {
            background: (42, 24, 16),
            title: (255, 244, 230),
            countdown: (255, 196, 120),
            hint: (214, 186, 160),
        },
        OverlayTheme::Purple => OverlayPalette {
            background: (28, 16, 42),
            title: (246, 236, 252),
            countdown: (210, 170, 255),
            hint: (196, 176, 214),
        },
    }
}

/// 等比铺满、居中裁切时，源图上对应目标矩形的区域。
/// 任一尺寸不是正数时返回 `None`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayCover {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn overlay_cover_source(
    src_w: i32,
    src_h: i32,
    dst_w: i32,
    dst_h: i32,
) -> Option<OverlayCover> {
    if src_w <= 0 || src_h <= 0 || dst_w <= 0 || dst_h <= 0 {
        return None;
    }
    let src_w = i64::from(src_w);
    let src_h = i64::from(src_h);
    let dst_w = i64::from(dst_w);
    let dst_h = i64::from(dst_h);
    // 源图比目标更宽时裁左右，更高时裁上下；比例相同则整图铺满。
    let (x, y, width, height) = if src_w * dst_h > src_h * dst_w {
        let crop_w = (src_h * dst_w / dst_h).clamp(1, src_w);
        ((src_w - crop_w) / 2, 0, crop_w, src_h)
    } else {
        let crop_h = (src_w * dst_h / dst_w).clamp(1, src_h);
        (0, (src_h - crop_h) / 2, src_w, crop_h)
    };
    Some(OverlayCover {
        // 裁切尺寸和偏移均在原图范围内，可以转回 i32。
        x: x as i32,
        y: y as i32,
        width: width as i32,
        height: height as i32,
    })
}

/// 把气泡左上角夹到工作区内；工作区比气泡还小时优先保留左上角。
pub fn clamp_bubble_position(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    work: WorkArea,
) -> (i32, i32) {
    if work.right <= work.left || work.bottom <= work.top {
        return (work.left, work.top);
    }
    let width = width.max(1);
    let height = height.max(1);
    let max_x = work.right.saturating_sub(width).max(work.left);
    let max_y = work.bottom.saturating_sub(height).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

/// 计算气泡位置：没有保存坐标时放在工作区右上角，有保存坐标时只做可见性夹取。
/// 尺寸跟随缩放百分比，距边缘的 margin 仍按真实 DPI 计算。
pub fn bubble_rect(dpi: u32, scale: u32, work: WorkArea, saved: Option<(i32, i32)>) -> BubbleRect {
    let (width, height) = bubble_size(dpi, scale);
    let margin = bubble_margin(dpi);
    let (x, y) = saved.unwrap_or_else(|| {
        (
            work.right.saturating_sub(width).saturating_sub(margin),
            work.top.saturating_add(margin),
        )
    });
    let (x, y) = clamp_bubble_position(x, y, width, height, work);
    BubbleRect {
        x,
        y,
        width,
        height,
    }
}

/// 把剩余毫秒格式化为倒计时文本。不足一秒按一秒显示，避免还没到点就出现 `00:00`。
pub fn format_clock(remaining_ms: u64) -> String {
    let total_seconds = remaining_ms.div_ceil(1_000);
    format!("{:02}:{:02}", total_seconds / 60, total_seconds % 60)
}

/// 倒计时气泡只在正常工作和手动暂停时显示；休息、锁屏或用户关闭时不显示。
pub fn bubble_visible(phase: Phase, enabled: bool, locked: bool) -> bool {
    enabled && !locked && matches!(phase, Phase::Working | Phase::Paused)
}

/// 拖动边缘调整大小时命中的边或角。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ResizeEdge {
    const fn flips_dx(self) -> bool {
        matches!(self, Self::Left | Self::TopLeft | Self::BottomLeft)
    }

    const fn flips_dy(self) -> bool {
        matches!(self, Self::Top | Self::TopLeft | Self::TopRight)
    }
}

/// 气泡边缘可拖动调整大小的热区宽度（96 DPI 逻辑像素）。
pub const BUBBLE_RESIZE_BAND: i32 = 6;

/// 坐标落在离边 `band` 像素内时返回对应的边或角；中间区域返回 `None`。
/// 实际热区再夹到 `min(width, height) / 4`，保证缩小后中间仍能拖动移动。
pub fn resize_edge_at(x: i32, y: i32, width: i32, height: i32, band: i32) -> Option<ResizeEdge> {
    if width <= 0 || height <= 0 || x < 0 || y < 0 || x >= width || y >= height {
        return None;
    }
    let max_band = width.min(height) / 4;
    let band = band.min(max_band);
    if band <= 0 {
        return None;
    }
    let left = x < band;
    let right = x >= width.saturating_sub(band);
    let top = y < band;
    let bottom = y >= height.saturating_sub(band);
    match (left, right, top, bottom) {
        (true, false, true, false) => Some(ResizeEdge::TopLeft),
        (false, true, true, false) => Some(ResizeEdge::TopRight),
        (true, false, false, true) => Some(ResizeEdge::BottomLeft),
        (false, true, false, true) => Some(ResizeEdge::BottomRight),
        (true, false, false, false) => Some(ResizeEdge::Left),
        (false, true, false, false) => Some(ResizeEdge::Right),
        (false, false, true, false) => Some(ResizeEdge::Top),
        (false, false, false, true) => Some(ResizeEdge::Bottom),
        _ => None,
    }
}

/// 根据拖边位移计算新的缩放百分比，结果夹到 [`BUBBLE_SCALE_RANGE`]。
/// 左右边看宽度、上下边看高度；角取两个方向里相对起点百分比变化更大的轴。
/// `base_w` / `base_h` 是当前 DPI 下 100% 的尺寸。
#[allow(clippy::too_many_arguments)]
pub fn scale_from_resize(
    edge: ResizeEdge,
    start_w: i32,
    start_h: i32,
    dx: i32,
    dy: i32,
    base_w: i32,
    base_h: i32,
) -> u32 {
    let dx = if edge.flips_dx() {
        dx.saturating_neg()
    } else {
        dx
    };
    let dy = if edge.flips_dy() {
        dy.saturating_neg()
    } else {
        dy
    };
    let new_w = start_w.saturating_add(dx);
    let new_h = start_h.saturating_add(dy);
    let width_percent = percent_from_size(new_w, base_w);
    let height_percent = percent_from_size(new_h, base_h);
    match edge {
        ResizeEdge::Left | ResizeEdge::Right => width_percent,
        ResizeEdge::Top | ResizeEdge::Bottom => height_percent,
        _ if width_change_dominates(new_w, start_w, new_h, start_h) => width_percent,
        _ => height_percent,
    }
}

fn percent_from_size(size: i32, base: i32) -> u32 {
    let min = *BUBBLE_SCALE_RANGE.start();
    let max = *BUBBLE_SCALE_RANGE.end();
    if base <= 0 {
        return min;
    }
    let size = i64::from(size.max(0));
    let base = i64::from(base);
    let percent = size.saturating_mul(100).saturating_add(base / 2) / base;
    percent.clamp(i64::from(min), i64::from(max)) as u32
}

fn width_change_dominates(new_w: i32, start_w: i32, new_h: i32, start_h: i32) -> bool {
    let start_w = start_w.max(1);
    let start_h = start_h.max(1);
    let dw = (i64::from(new_w) - i64::from(start_w)).unsigned_abs();
    let dh = (i64::from(new_h) - i64::from(start_h)).unsigned_abs();
    dw.saturating_mul(start_h as u64) >= dh.saturating_mul(start_w as u64)
}

/// 保持对边或对角不动，返回缩放后的左上角。
pub fn resized_origin(edge: ResizeEdge, start: BubbleRect, new_w: i32, new_h: i32) -> (i32, i32) {
    let new_w = new_w.max(1);
    let new_h = new_h.max(1);
    let x = if edge.flips_dx() {
        start.x.saturating_add(start.width).saturating_sub(new_w)
    } else {
        start.x
    };
    let y = if edge.flips_dy() {
        start.y.saturating_add(start.height).saturating_sub(new_h)
    } else {
        start.y
    };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BUBBLE_THEME_PRESETS;

    #[test]
    fn clock_rounds_up_and_handles_boundaries() {
        for (remaining, expected) in [
            (0, "00:00"),
            (1, "00:01"),
            (999, "00:01"),
            (1_000, "00:01"),
            (1_001, "00:02"),
            (59_000, "00:59"),
            (59_001, "01:00"),
            (60_000, "01:00"),
            (3_599_999, "60:00"),
            (3_600_000, "60:00"),
            (36_000_000, "600:00"),
        ] {
            assert_eq!(format_clock(remaining), expected, "remaining={remaining}");
        }
    }

    #[test]
    fn bubble_is_visible_only_while_working_or_paused_and_unlocked() {
        for phase in [Phase::Working, Phase::Breaking, Phase::Paused] {
            for enabled in [false, true] {
                for locked in [false, true] {
                    let expected =
                        enabled && !locked && matches!(phase, Phase::Working | Phase::Paused);
                    assert_eq!(
                        bubble_visible(phase, enabled, locked),
                        expected,
                        "phase={phase:?}, enabled={enabled}, locked={locked}"
                    );
                }
            }
        }
    }

    #[test]
    fn bubble_hides_during_break_even_when_enabled() {
        assert!(!bubble_visible(Phase::Breaking, true, false));
        assert!(bubble_visible(Phase::Paused, true, false));
        assert!(!bubble_visible(Phase::Working, true, true));
    }

    fn work(left: i32, top: i32, right: i32, bottom: i32) -> WorkArea {
        WorkArea::new(left, top, right, bottom)
    }

    #[test]
    fn bubble_size_and_margin_scale_by_dpi() {
        for (dpi, size, margin) in [
            (0, (134, 32), 16),
            (96, (134, 32), 16),
            (120, (168, 40), 20),
            (144, (201, 48), 24),
            (192, (268, 64), 32),
        ] {
            assert_eq!(bubble_size(dpi, 100), size, "dpi={dpi}");
            assert_eq!(bubble_margin(dpi), margin, "dpi={dpi}");
        }
    }

    #[test]
    fn default_position_is_top_right_of_primary_work_area() {
        let area = work(0, 0, 1920, 1040);
        assert_eq!((area.width(), area.height()), (1920, 1040));
        let rect = bubble_rect(96, 100, area, None);
        assert_eq!(
            rect,
            BubbleRect {
                x: 1770,
                y: 16,
                width: 134,
                height: 32,
            }
        );
        // 高 DPI 下按缩放后的尺寸和边距重新计算。
        let rect = bubble_rect(144, 100, work(0, 0, 1920, 1040), None);
        assert_eq!(rect.x, 1920 - 201 - 24);
        assert_eq!(rect.y, 24);
    }

    #[test]
    fn saved_position_is_kept_when_it_is_visible() {
        let rect = bubble_rect(96, 100, work(0, 0, 1920, 1040), Some((1200, 80)));
        assert_eq!((rect.x, rect.y), (1200, 80));
    }

    #[test]
    fn saved_position_is_clamped_to_work_area() {
        let area = work(0, 0, 1920, 1040);
        assert_eq!(
            bubble_rect(96, 100, area, Some((5000, 5000))),
            BubbleRect {
                x: 1786,
                y: 1008,
                width: 134,
                height: 32,
            }
        );
        assert_eq!(
            (
                bubble_rect(96, 100, area, Some((-5000, -5000))).x,
                bubble_rect(96, 100, area, Some((-5000, -5000))).y
            ),
            (0, 0)
        );
    }

    #[test]
    fn negative_secondary_monitor_coordinates_are_supported() {
        let area = work(-1920, 0, 0, 1040);
        // 副屏在主屏左侧时，默认位置和副屏上的坐标都保持负数。
        let default = bubble_rect(96, 100, area, None);
        assert_eq!((default.x, default.y), (-150, 16));
        let saved = bubble_rect(96, 100, area, Some((-1000, 100)));
        assert_eq!((saved.x, saved.y), (-1000, 100));
        let offscreen = bubble_rect(96, 100, area, Some((-3000, -100)));
        assert_eq!((offscreen.x, offscreen.y), (-1920, 0));
    }

    #[test]
    fn tiny_work_area_keeps_origin_and_size() {
        let rect = bubble_rect(96, 100, work(0, 0, 100, 40), None);
        assert_eq!((rect.x, rect.y), (0, 8));
        assert_eq!((rect.width, rect.height), (134, 32));
        let rect = bubble_rect(96, 100, work(100, 100, 100, 100), Some((120, 130)));
        assert_eq!((rect.x, rect.y), (100, 100));
    }

    #[test]
    fn high_dpi_monitor_above_primary_keeps_negative_y() {
        let area = work(-1920, -1440, 640, 0);
        let saved = bubble_rect(192, 100, area, Some((-800, -900)));
        assert_eq!((saved.x, saved.y), (-800, -900));
        assert_eq!((saved.width, saved.height), (268, 64));
        // 上方副屏边缘的坐标按缩放后的尺寸夹取，不能裁掉卡片。
        let edge = bubble_rect(192, 100, area, Some((600, -10)));
        assert_eq!((edge.x, edge.y), (372, -64));
        let default = bubble_rect(192, 100, area, None);
        assert_eq!((default.x, default.y), (340, -1408));
    }

    #[test]
    fn clamp_handles_work_area_offset_by_taskbar() {
        let area = work(100, 100, 1000, 700);
        assert_eq!(clamp_bubble_position(5000, 5000, 180, 42, area), (820, 658));
        assert_eq!(clamp_bubble_position(0, 0, 180, 42, area), (100, 100));
    }

    #[test]
    fn scaled_bubble_stays_within_secondary_work_area() {
        let area = work(-1920, -1080, 0, 0);
        for dpi in [96, 120, 144, 192] {
            // 对不同缩放下的默认位置和越界保存位置都检查完整可见性。
            for saved in [None, Some((-1, -1)), Some((-5000, -5000))] {
                let rect = bubble_rect(dpi, 100, area, saved);
                assert!(rect.x >= area.left && rect.x + rect.width <= area.right);
                assert!(rect.y >= area.top && rect.y + rect.height <= area.bottom);
            }
            let tiny = bubble_rect(dpi, 100, work(-100, -20, 0, 0), Some((10, 10)));
            assert_eq!((tiny.x, tiny.y), (-100, -20), "dpi={dpi}");
            assert_eq!((tiny.width, tiny.height), bubble_size(dpi, 100));
        }
    }

    #[test]
    fn bubble_scale_100_matches_base_size() {
        assert_eq!(bubble_size(96, 100), (134, 32));
        assert_eq!(bubble_size(0, 100), bubble_size(96, 100));
        assert_eq!(bubble_dpi(0, 100), 96);
        assert_eq!(bubble_dpi(96, 100), 96);
    }

    #[test]
    fn bubble_scale_resizes_at_96_dpi() {
        assert_eq!(bubble_size(96, 150), (201, 48));
        assert_eq!(bubble_size(96, 50), (67, 16));
    }

    #[test]
    fn bubble_scale_out_of_range_is_clamped() {
        assert_eq!(bubble_dpi(96, 49), bubble_dpi(96, 50));
        assert_eq!(bubble_dpi(96, 301), bubble_dpi(96, 300));
        assert_eq!(bubble_size(96, 0), bubble_size(96, 50));
        assert_eq!(bubble_size(96, 999), bubble_size(96, 300));
    }

    #[test]
    fn scaled_auto_position_stays_top_right_with_unscaled_margin() {
        let area = work(0, 0, 1920, 1040);
        let rect = bubble_rect(96, 150, area, None);
        assert_eq!(
            rect,
            BubbleRect {
                x: 1920 - 201 - 16,
                y: 16,
                width: 201,
                height: 48,
            }
        );
        assert!(rect.x >= area.left && rect.x + rect.width <= area.right);
        assert!(rect.y >= area.top && rect.y + rect.height <= area.bottom);
    }

    #[test]
    fn scaled_bubble_rect_stays_within_work_area() {
        let area = work(-1920, -1080, 0, 0);
        for scale in [50, 80, 100, 125, 150, 200, 300, 999] {
            for saved in [None, Some((-1, -1)), Some((-5000, -5000))] {
                let rect = bubble_rect(96, scale, area, saved);
                assert!(
                    rect.x >= area.left && rect.x + rect.width <= area.right,
                    "scale={scale} saved={saved:?} rect={rect:?}"
                );
                assert!(
                    rect.y >= area.top && rect.y + rect.height <= area.bottom,
                    "scale={scale} saved={saved:?} rect={rect:?}"
                );
            }
        }
        let saved = bubble_rect(96, 200, work(0, 0, 1920, 1040), Some((1800, 10)));
        assert_eq!((saved.width, saved.height), (268, 64));
        assert_eq!((saved.x, saved.y), (1652, 10));
    }

    #[test]
    fn resize_edge_hits_all_eight_directions_and_ignores_center() {
        let (w, h, band) = (180, 42, BUBBLE_RESIZE_BAND);
        assert_eq!(resize_edge_at(0, 21, w, h, band), Some(ResizeEdge::Left));
        assert_eq!(resize_edge_at(5, 21, w, h, band), Some(ResizeEdge::Left));
        assert_eq!(resize_edge_at(6, 21, w, h, band), None);
        assert_eq!(resize_edge_at(179, 21, w, h, band), Some(ResizeEdge::Right));
        assert_eq!(resize_edge_at(174, 21, w, h, band), Some(ResizeEdge::Right));
        assert_eq!(resize_edge_at(173, 21, w, h, band), None);
        assert_eq!(resize_edge_at(90, 0, w, h, band), Some(ResizeEdge::Top));
        assert_eq!(resize_edge_at(90, 5, w, h, band), Some(ResizeEdge::Top));
        assert_eq!(resize_edge_at(90, 6, w, h, band), None);
        assert_eq!(resize_edge_at(90, 41, w, h, band), Some(ResizeEdge::Bottom));
        assert_eq!(resize_edge_at(90, 36, w, h, band), Some(ResizeEdge::Bottom));
        assert_eq!(resize_edge_at(90, 35, w, h, band), None);
        assert_eq!(resize_edge_at(0, 0, w, h, band), Some(ResizeEdge::TopLeft));
        assert_eq!(
            resize_edge_at(179, 0, w, h, band),
            Some(ResizeEdge::TopRight)
        );
        assert_eq!(
            resize_edge_at(0, 41, w, h, band),
            Some(ResizeEdge::BottomLeft)
        );
        assert_eq!(
            resize_edge_at(179, 41, w, h, band),
            Some(ResizeEdge::BottomRight)
        );
        assert_eq!(resize_edge_at(90, 21, w, h, band), None);
        assert_eq!(resize_edge_at(-1, 0, w, h, band), None);
        assert_eq!(resize_edge_at(180, 21, w, h, band), None);
    }

    #[test]
    fn resize_band_is_clamped_on_small_bubbles() {
        // 50% 缩放约 90×21；band=6 应夹到 min/4=5，中间仍可拖动移动。
        assert_eq!(resize_edge_at(4, 10, 90, 21, 6), Some(ResizeEdge::Left));
        assert_eq!(resize_edge_at(5, 10, 90, 21, 6), None);
        assert_eq!(resize_edge_at(45, 10, 90, 21, 6), None);
        assert_eq!(resize_edge_at(85, 10, 90, 21, 6), Some(ResizeEdge::Right));
        assert_eq!(resize_edge_at(84, 10, 90, 21, 6), None);
        assert_eq!(resize_edge_at(10, 10, 20, 20, 6), None);
        assert_eq!(resize_edge_at(4, 10, 20, 20, 6), Some(ResizeEdge::Left));
        assert_eq!(resize_edge_at(5, 10, 20, 20, 6), None);
    }

    #[test]
    fn scale_from_resize_grows_from_right_and_left() {
        assert_eq!(
            scale_from_resize(ResizeEdge::Right, 180, 42, 90, 0, 180, 42),
            150
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::Left, 180, 42, -90, 0, 180, 42),
            150
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::Bottom, 180, 42, 0, 21, 180, 42),
            150
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::Top, 180, 42, 0, -21, 180, 42),
            150
        );
    }

    #[test]
    fn scale_from_resize_clamps_to_legal_range() {
        assert_eq!(
            scale_from_resize(ResizeEdge::Right, 180, 42, 10_000, 0, 180, 42),
            300
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::Right, 180, 42, -180, 0, 180, 42),
            50
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::Left, 180, 42, 180, 0, 180, 42),
            50
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::Left, 180, 42, -10_000, 0, 180, 42),
            300
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::Bottom, 180, 42, 0, 10_000, 180, 42),
            300
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::Top, 180, 42, 0, 42, 180, 42),
            50
        );
    }

    #[test]
    fn scale_from_resize_corner_picks_larger_axis() {
        // 宽度 +50%、高度约 +10% → 取宽度。
        assert_eq!(
            scale_from_resize(ResizeEdge::BottomRight, 180, 42, 90, 4, 180, 42),
            150
        );
        // 高度 +50%、宽度 +10% → 取高度。
        assert_eq!(
            scale_from_resize(ResizeEdge::BottomRight, 180, 42, 18, 21, 180, 42),
            150
        );
        // 左上角往外拉，dx/dy 取反后同样放大。
        assert_eq!(
            scale_from_resize(ResizeEdge::TopLeft, 180, 42, -90, -4, 180, 42),
            150
        );
        assert_eq!(
            scale_from_resize(ResizeEdge::TopLeft, 180, 42, -18, -21, 180, 42),
            150
        );
    }

    #[test]
    fn resized_origin_keeps_opposite_edge_fixed() {
        let start = BubbleRect {
            x: 100,
            y: 50,
            width: 180,
            height: 42,
        };
        let (x, y) = resized_origin(ResizeEdge::Left, start, 270, 63);
        assert_eq!((x, y), (10, 50));
        assert_eq!(x + 270, start.x + start.width);
        assert_eq!(y, start.y);

        let (x, y) = resized_origin(ResizeEdge::Top, start, 270, 63);
        assert_eq!((x, y), (100, 29));
        assert_eq!(x, start.x);
        assert_eq!(y + 63, start.y + start.height);

        assert_eq!(resized_origin(ResizeEdge::Right, start, 270, 63), (100, 50));
        assert_eq!(
            resized_origin(ResizeEdge::Bottom, start, 270, 63),
            (100, 50)
        );
        assert_eq!(
            resized_origin(ResizeEdge::TopLeft, start, 270, 63),
            (10, 29)
        );
        assert_eq!(
            resized_origin(ResizeEdge::BottomRight, start, 270, 63),
            (100, 50)
        );

        let secondary = BubbleRect {
            x: -200,
            y: -100,
            width: 180,
            height: 42,
        };
        assert_eq!(
            resized_origin(ResizeEdge::Left, secondary, 270, 63),
            (-290, -100)
        );
        assert_eq!(
            resized_origin(ResizeEdge::Top, secondary, 270, 63),
            (-200, -121)
        );
    }

    #[test]
    fn bubble_text_width_fits_longest_clock_at_100_percent() {
        let (width, _) = bubble_size(96, 100);
        assert_eq!(width, 134);
        let text = bubble_text_width(width, 96);
        // 「距休息 600:00」约 83px，「Break in 600:00」约 90px；96 DPI 标准宽度下文字区为 90px。
        assert!(text >= 90, "text_width={text}");
    }

    #[test]
    fn bubble_text_width_stays_positive_across_scale_range() {
        for scale in *BUBBLE_SCALE_RANGE.start()..=*BUBBLE_SCALE_RANGE.end() {
            let (width, _) = bubble_size(96, scale);
            let dpi = bubble_dpi(96, scale);
            let text = bubble_text_width(width, dpi);
            assert!(
                text > 0,
                "scale={scale} width={width} dpi={dpi} text={text}"
            );
        }
    }

    #[test]
    fn palettes_avoid_color_key_and_green_matches_original() {
        const KEY: (u8, u8, u8) = (255, 0, 255);
        for theme in BUBBLE_THEME_PRESETS {
            for paused in [false, true] {
                let palette = bubble_palette(theme, paused);
                for color in [
                    palette.background,
                    palette.border,
                    palette.countdown,
                    palette.status,
                ] {
                    assert_ne!(
                        color, KEY,
                        "theme={theme:?} paused={paused} color={color:?}"
                    );
                }
            }
        }
        let working = bubble_palette(BubbleTheme::Green, false);
        assert_eq!(working.background, (239, 248, 225));
        assert_eq!(working.border, (115, 181, 83));
        assert_eq!(working.countdown, (43, 82, 43));
        assert_eq!(working.status, (58, 104, 48));
        let paused = bubble_palette(BubbleTheme::Green, true);
        assert_eq!(paused.background, (255, 248, 225));
        assert_eq!(paused.border, (199, 162, 91));
        assert_eq!(paused.countdown, (43, 82, 43));
        assert_eq!(paused.status, (143, 99, 27));
    }

    fn coverage(x: i32, y: i32, width: i32, height: i32, inset: i32) -> u8 {
        rounded_rect_coverage(x, y, width, height, bubble_radius(height), inset)
    }

    fn partial_pixels(width: i32, height: i32) -> usize {
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let value = coverage(x, y, width, height, 0);
                value > 0 && value < 255
            })
            .count()
    }

    #[test]
    fn bubble_radius_matches_base_radius_at_base_height() {
        assert_eq!(bubble_radius(BUBBLE_BASE_HEIGHT), 6);
        assert_eq!(bubble_radius(BUBBLE_BASE_HEIGHT * 3), 18);
        assert_eq!(bubble_radius(1), 1);
    }

    #[test]
    fn coverage_is_full_at_center_and_empty_at_outer_corners() {
        let (width, height) = bubble_size(96, 100);
        assert_eq!(coverage(width / 2, height / 2, width, height, 0), 255);
        for (x, y) in [
            (0, 0),
            (width - 1, 0),
            (0, height - 1),
            (width - 1, height - 1),
        ] {
            assert_eq!(coverage(x, y, width, height, 0), 0, "x={x} y={y}");
        }
    }

    #[test]
    fn coverage_keeps_straight_edge_outer_pixels_opaque() {
        let (width, height) = bubble_size(96, 100);
        let (mid_x, mid_y) = (width / 2, height / 2);
        for (x, y) in [
            (mid_x, 0),
            (mid_x, height - 1),
            (0, mid_y),
            (width - 1, mid_y),
        ] {
            assert_eq!(coverage(x, y, width, height, 0), 255, "x={x} y={y}");
        }
    }

    #[test]
    fn coverage_has_antialiased_values_on_corner_arc() {
        let (width, height) = bubble_size(96, 100);
        let radius = bubble_radius(height);
        let has_partial = (0..radius)
            .flat_map(|y| (0..radius).map(move |x| (x, y)))
            .map(|(x, y)| coverage(x, y, width, height, 0))
            .any(|value| value > 0 && value < 255);
        assert!(has_partial);
    }

    #[test]
    fn coverage_is_symmetric_across_four_corners() {
        for scale in [50, 100, 200, 300] {
            let (width, height) = bubble_size(96, scale);
            for inset in [0, 1, 3] {
                for y in 0..height {
                    for x in 0..width {
                        let value = coverage(x, y, width, height, inset);
                        let mirrored_x = coverage(width - 1 - x, y, width, height, inset);
                        let mirrored_y = coverage(x, height - 1 - y, width, height, inset);
                        assert_eq!(value, mirrored_x, "scale={scale} inset={inset} x={x} y={y}");
                        assert_eq!(value, mirrored_y, "scale={scale} inset={inset} x={x} y={y}");
                    }
                }
            }
        }
    }

    #[test]
    fn larger_bubble_has_more_antialiased_pixels() {
        let (width, height) = bubble_size(96, 100);
        let normal = partial_pixels(width, height);
        let (width, height) = bubble_size(96, 300);
        let large = partial_pixels(width, height);
        assert!(normal > 0);
        assert!(large > normal, "normal={normal} large={large}");
    }

    #[test]
    fn inset_coverage_marks_border_inner_edge() {
        let (width, height) = bubble_size(96, 100);
        let radius = bubble_radius(height);
        // 收缩 1 像素后，直边最外圈像素落在内沿之外，第二圈完全在内。
        assert_eq!(coverage(width / 2, 0, width, height, 1), 0);
        assert_eq!(coverage(width / 2, 1, width, height, 1), 255);
        // 收缩量超过半径时半径归零，收缩到没有面积时覆盖率为 0。
        assert_eq!(
            coverage(width / 2, height / 2, width, height, radius + 2),
            255
        );
        assert_eq!(coverage(0, 0, width, height, width), 0);
    }

    #[test]
    fn bubble_pixel_blends_border_and_premultiplies() {
        let border = (115, 181, 83);
        let content = 0x00EF_F8E1;
        assert_eq!(bubble_pixel(content, border, 0, 255, 248), 0);
        assert_eq!(bubble_pixel(content, border, 255, 255, 255), 0xFFEF_F8E1);
        assert_eq!(bubble_pixel(content, border, 255, 0, 255), 0xFF73_B553);
        let half = bubble_pixel(content, border, 255, 128, 255);
        let red = (half >> 16) & 0xff;
        assert!(red > 115 && red < 239, "red={red}");
        for outer in [0u8, 1, 64, 128, 200, 255] {
            for inner in [0u8, 77, 255] {
                let pixel = bubble_pixel(content, border, outer, inner, 248);
                let alpha = pixel >> 24;
                assert!(alpha <= 248);
                for shift in [0, 8, 16] {
                    assert!((pixel >> shift) & 0xff <= alpha, "pixel={pixel:#010x}");
                }
            }
        }
    }

    fn rgb_sum((red, green, blue): (u8, u8, u8)) -> u16 {
        u16::from(red) + u16::from(green) + u16::from(blue)
    }

    #[test]
    fn pink_working_and_paused_backgrounds_differ_and_text_is_darker() {
        let working = bubble_palette(BubbleTheme::Pink, false);
        let paused = bubble_palette(BubbleTheme::Pink, true);
        assert_ne!(working.background, paused.background);
        for palette in [working, paused] {
            let background = rgb_sum(palette.background);
            assert!(
                rgb_sum(palette.countdown) + 80 < background,
                "countdown={:?} background={:?}",
                palette.countdown,
                palette.background
            );
            assert!(
                rgb_sum(palette.status) + 80 < background,
                "status={:?} background={:?}",
                palette.status,
                palette.background
            );
        }
    }

    fn contrast(left: (u8, u8, u8), right: (u8, u8, u8)) -> f64 {
        fn linear(channel: u8) -> f64 {
            let value = f64::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        fn luminance((red, green, blue): (u8, u8, u8)) -> f64 {
            0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
        }
        let left = luminance(left);
        let right = luminance(right);
        let (lighter, darker) = if left > right {
            (left, right)
        } else {
            (right, left)
        };
        (lighter + 0.05) / (darker + 0.05)
    }

    #[test]
    fn overlay_palettes_meet_contrast_and_dark_matches_original() {
        use crate::config::OVERLAY_THEME_PRESETS;

        let dark = overlay_palette(OverlayTheme::Dark);
        assert_eq!(dark.background, (20, 24, 28));
        assert_eq!(dark.title, (238, 243, 248));
        assert_eq!(dark.countdown, (112, 198, 255));
        assert_eq!(dark.hint, (150, 162, 174));

        let mut backgrounds = Vec::new();
        for theme in OVERLAY_THEME_PRESETS {
            let palette = overlay_palette(theme);
            backgrounds.push(palette.background);
            // 纯白像素是两层遮罩之后最亮的背景，向上取整覆盖混合舍入误差。
            let over_white = |channel: u8| {
                let shaded = 255 - u32::from(OVERLAY_IMAGE_ALPHA)
                    + (u32::from(channel) * u32::from(OVERLAY_IMAGE_ALPHA)).div_ceil(255);
                (shaded * (255 - u32::from(OVERLAY_TEXT_ALPHA))).div_ceil(255) as u8
            };
            let (red, green, blue) = palette.background;
            let white_image_backdrop = (over_white(red), over_white(green), over_white(blue));
            for (name, color) in [
                ("title", palette.title),
                ("countdown", palette.countdown),
                ("hint", palette.hint),
            ] {
                for background in [palette.background, white_image_backdrop] {
                    let ratio = contrast(color, background);
                    assert!(
                        ratio >= 4.5,
                        "{theme:?} {name} {color:?} on {background:?} contrast {ratio:.2}"
                    );
                }
            }
        }
        backgrounds.sort();
        backgrounds.dedup();
        assert_eq!(backgrounds.len(), OVERLAY_THEME_PRESETS.len());
    }

    #[test]
    fn overlay_cover_source_center_crops_the_overflowing_axis() {
        assert_eq!(overlay_cover_source(0, 10, 10, 10), None);
        assert_eq!(overlay_cover_source(10, 10, 0, 10), None);

        assert_eq!(
            overlay_cover_source(1920, 1080, 1920, 1080),
            Some(OverlayCover {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            })
        );
        // 更宽的图裁掉左右。
        assert_eq!(
            overlay_cover_source(200, 100, 100, 100),
            Some(OverlayCover {
                x: 50,
                y: 0,
                width: 100,
                height: 100,
            })
        );
        // 更高的图裁掉上下。
        assert_eq!(
            overlay_cover_source(100, 200, 100, 100),
            Some(OverlayCover {
                x: 0,
                y: 50,
                width: 100,
                height: 100,
            })
        );
        // 1920×1080 铺到 1024×768：裁切后的源区域保持目标宽高比。
        let cover = overlay_cover_source(1920, 1080, 1024, 768).unwrap();
        assert_eq!(
            cover,
            OverlayCover {
                x: 240,
                y: 0,
                width: 1440,
                height: 1080,
            }
        );
        assert_eq!(cover.width * 768, cover.height * 1024);
    }
}
