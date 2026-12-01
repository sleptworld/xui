//! Title bar pieces for a window that draws its own.
//!
//! # Components
//!
//! | Component | Purpose |
//! | --- | --- |
//! | [`title_bar`](fn@self::title_bar) | A bar the window is dragged by, with the caption buttons where the system draws none. |
//! | [`caption_buttons`](fn@self::caption_buttons) | Minimize, maximize and close, as Windows 10 draws them. |

use xui_core::core::Bounds;
use xui_core::prelude::*;
use xui_core::system::window;

use xui_macros::component;

/// The height of Windows 10's caption buttons, in logical pixels.
pub const CAPTION_HEIGHT: f32 = 30.0;

/// The colours of the cross: along its strokes, at their four tips, and of the
/// softened pixels beside them, whose alpha is how strong those are. Each is
/// what Windows draws at 100%.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CrossColors {
    pub stroke: Color,
    pub tip: Color,
    pub edge: Color,
}

impl CrossColors {
    /// A cross of one colour, softened as Windows does it.
    pub const fn solid(color: Color) -> Self {
        Self {
            stroke: color,
            tip: color,
            edge: Color::rgba(color.r, color.g, color.b, color.a * EDGE),
        }
    }
}

/// The colours of the caption buttons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionColors {
    pub glyph: Color,
    /// Behind the minimize and maximize buttons.
    pub hover: Color,
    pub pressed: Color,
    /// The close button's glyph at rest. Windows shades it along the stroke.
    pub close_rest: CrossColors,
    pub close_glyph: CrossColors,
    pub close_hover: Color,
    pub close_pressed: Color,
}

impl CaptionColors {
    /// Windows 10's, on a light title bar.
    pub const LIGHT: Self = Self {
        glyph: Color::BLACK,
        hover: Color::rgba(0.0, 0.0, 0.0, 26.0 / 255.0),
        pressed: Color::rgba(0.0, 0.0, 0.0, 51.0 / 255.0),
        close_rest: CrossColors {
            stroke: Color::rgb(5.0 / 255.0, 7.0 / 255.0, 8.0 / 255.0),
            tip: Color::BLACK,
            edge: Color::rgba(0.0, 0.0, 0.0, EDGE),
        },
        close_glyph: CrossColors {
            stroke: Color::WHITE,
            tip: Color::rgba(254.0 / 255.0, 254.0 / 255.0, 254.0 / 255.0, 207.0 / 255.0),
            edge: Color::rgba(1.0, 1.0, 1.0, 96.0 / 255.0),
        },
        close_hover: Color::rgb(232.0 / 255.0, 17.0 / 255.0, 35.0 / 255.0),
        close_pressed: Color::rgba(231.0 / 255.0, 16.0 / 255.0, 34.0 / 255.0, 0.6),
    };

    /// Windows 10's, on a dark title bar.
    pub const DARK: Self = Self {
        glyph: Color::WHITE,
        hover: Color::rgba(1.0, 1.0, 1.0, 26.0 / 255.0),
        pressed: Color::rgba(1.0, 1.0, 1.0, 51.0 / 255.0),
        close_rest: CrossColors {
            stroke: Color::rgb(250.0 / 255.0, 248.0 / 255.0, 247.0 / 255.0),
            tip: Color::rgba(250.0 / 255.0, 247.0 / 255.0, 247.0 / 255.0, 207.0 / 255.0),
            edge: Color::rgba(249.0 / 255.0, 247.0 / 255.0, 247.0 / 255.0, 96.0 / 255.0),
        },
        ..Self::LIGHT
    };
}

/// The coverage beside a one pixel stroke of the cross.
const EDGE: f32 = 51.0 / 255.0;

/// How much of the glyph is left in a window that is not active.
const INACTIVE: f32 = 0.4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Glyph {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// A run of pixels in a glyph's box: left, top, width, height and coverage.
type Run = (i32, i32, i32, i32, f32);

/// The side of the box the glyphs are drawn in, in physical pixels.
fn glyph_size(scale: f32) -> i32 {
    (10.0 * scale).floor() as i32
}

/// What Windows 10 draws at `scale`, in physical pixels. Its glyphs are bitmaps,
/// one per scale and not scaled copies of one another; these rules give each of
/// them, pixel for pixel.
fn glyph_runs(glyph: Glyph, scale: f32) -> Vec<Run> {
    let n = glyph_size(scale);
    let stroke = (scale.floor() as i32).max(1);
    let frame = |x: i32, y: i32, side: i32, runs: &mut Vec<Run>| {
        let inner = side - 2 * stroke;
        runs.push((x, y, side, stroke, 1.0));
        runs.push((x, y + side - stroke, side, stroke, 1.0));
        runs.push((x, y + stroke, stroke, inner, 1.0));
        runs.push((x + side - stroke, y + stroke, stroke, inner, 1.0));
    };
    let mut runs = Vec::new();
    match glyph {
        Glyph::Minimize => runs.push((0, n / 2, n, stroke, 1.0)),
        Glyph::Maximize => frame(0, 0, n, &mut runs),
        Glyph::Restore => {
            let offset = (2.0 * scale).floor() as i32;
            let side = n - offset;
            frame(0, offset, side, &mut runs);
            // What shows of the window behind.
            runs.push((offset, 0, side, stroke, 1.0));
            runs.push((offset, stroke, stroke, offset - stroke, 1.0));
            runs.push((n - stroke, stroke, stroke, side - stroke, 1.0));
            runs.push((side, side - stroke, offset - stroke, stroke, 1.0));
        }
        Glyph::Close => {
            for y in 0..n {
                for x in 0..n {
                    let coverage = cross(x, y, n, stroke).max(cross(n - 1 - x, y, n, stroke));
                    if coverage > 0.0 {
                        runs.push((x, y, 1, 1, coverage));
                    }
                }
            }
        }
    }
    runs
}

/// The coverage of one stroke of the cross, from top left to bottom right.
fn cross(x: i32, y: i32, n: i32, stroke: i32) -> f32 {
    let away = (x - y).abs();
    if stroke == 1 {
        return match away {
            0 => 1.0,
            1 => EDGE,
            _ => 0.0,
        };
    }
    let from_end = (x + y).min(2 * (n - 1) - x - y);
    match (away, from_end) {
        (0, 0) => 48.0 / 255.0,
        (1, 1) => 191.0 / 255.0,
        (0, _) => 1.0,
        (1, _) => 207.0 / 255.0,
        (2, _) => 16.0 / 255.0,
        _ => 0.0,
    }
}

trait Scaled {
    fn scaled(self, alpha: f32) -> Self;
}

impl Scaled for Color {
    fn scaled(self, alpha: f32) -> Self {
        Self {
            a: self.a * alpha,
            ..self
        }
    }
}

fn paint_glyph(painter: &mut CanvasPainter<'_>, glyph: Glyph, cross: CrossColors, alpha: f32) {
    let scale = painter.scale_factor().max(1.0);
    let color = painter.color();
    let n = glyph_size(scale);
    let at = |extent: f32| (((extent * scale).round() - n as f32) / 2.0).round();
    let (left, top) = (at(painter.width()), at(painter.height()));
    for (x, y, width, height, coverage) in glyph_runs(glyph, scale) {
        let bounds = Bounds::from_origin_size(
            ((left + x as f32) / scale, (top + y as f32) / scale),
            (width as f32 / scale, height as f32 / scale),
        );
        let color = if glyph != Glyph::Close {
            color.scaled(coverage)
        } else if scale >= 2.0 {
            // Softened throughout, which the coverage has in it already.
            cross.stroke.scaled(coverage)
        } else if coverage < 1.0 {
            cross.edge
        } else if (x == 0 || x == n - 1) && (y == 0 || y == n - 1) {
            cross.tip
        } else {
            cross.stroke
        };
        painter.rect(bounds, color.scaled(alpha));
    }
}

#[component]
fn caption_button(
    #[source] region: &WindowRegion,
    #[source] glyph: &Glyph,
    #[source] width: &f32,
    #[source] colors: &CaptionColors,
) {
    let focused: bool = context!(window::Focused);
    // The runtime's states are of the innermost node, here the glyph's.
    let hovered: bool = state!(false);
    let pressed: bool = state!(false);
    let style: StyleOf<Container> = memo!({
        let background = match (*hovered, *pressed, *region == WindowRegion::Close) {
            (false, ..) => Color::TRANSPARENT,
            (true, false, false) => colors.hover,
            (true, true, false) => colors.pressed,
            (true, false, true) => colors.close_hover,
            (true, true, true) => colors.close_pressed,
        };
        StyleOf::new()
            .with::<container::size>(Size::fix(*width, CAPTION_HEIGHT))
            .with::<container::min_width>(*width)
            .with::<container::background>(background)
            .with::<container::color>(colors.glyph)
    });
    let controller: CanvasController = memo!({
        let glyph = *glyph;
        let cross = if *hovered {
            colors.close_glyph
        } else {
            colors.close_rest
        };
        let alpha = if *focused || *hovered { 1.0 } else { INACTIVE };
        CanvasController::with_painter(move |painter| paint_glyph(painter, glyph, cross, alpha))
    });
    let label: &'static str = memo!(match *glyph {
        Glyph::Minimize => "Minimize",
        Glyph::Maximize => "Maximize",
        Glyph::Restore => "Restore",
        Glyph::Close => "Close",
    });

    view! {
        container(
            style: style.clone(),
            window_region: *region,
            focusable: false,
            accessibility_role: AccessibilityRole::Button,
            accessibility_label: label.to_string(),
            on_pointer_enter: |cx| hovered.set(cx, true),
            on_pointer_leave: |cx| hovered.set(cx, false),
            on_press_start: |cx| {
                pressed.set(cx, true);
                EventResult::Ignored
            },
            on_press_end: |cx| {
                pressed.set(cx, false);
                EventResult::Ignored
            },
            on_press_cancel: |cx| {
                pressed.set(cx, false);
                EventResult::Ignored
            },
            // What makes it a press target; the host carries out the click.
            on_click: |_cx| EventResult::Consumed,
        ) {
            canvas(controller: controller.clone(), width: *width, height: CAPTION_HEIGHT)
        }
    }
}

/// Minimize, maximize and close, drawn as Windows 10 draws them.
///
/// Each declares its window region, so the host knows it for a caption button
/// and carries out the click. `colors` defaults to [`CaptionColors::LIGHT`];
/// override it to have the buttons go with what they are drawn over.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `colors` | `CaptionColors` | `CaptionColors::LIGHT` |
/// | `maximizable` | `bool` | `true` |
#[component]
#[defaults(colors = CaptionColors::LIGHT, maximizable = true)]
pub fn caption_buttons(#[source] colors: &CaptionColors, #[source] maximizable: &bool) {
    let maximized: bool = context!(window::Maximized);
    view! {
        container(flex_direction: FlexDirectionStyle::Row) {
            caption_button(region: WindowRegion::Minimize, glyph: Glyph::Minimize, width: 45.0, colors: *colors)
            if *maximizable {
                caption_button(
                    region: WindowRegion::Maximize,
                    glyph: if *maximized { Glyph::Restore } else { Glyph::Maximize },
                    width: 46.0,
                    colors: *colors,
                )
            }
            caption_button(region: WindowRegion::Close, glyph: Glyph::Close, width: 46.0, colors: *colors)
        }
    }
}

/// A bar the window is dragged by, with `children` on it and, where the system
/// draws no caption buttons, [`caption_buttons`](fn@self::caption_buttons) at
/// its end.
///
/// A control among the children takes the pointer back from the drag with
/// `window_region: WindowRegion::Content`.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `colors` | `CaptionColors` | `CaptionColors::LIGHT` |
/// | `maximizable` | `bool` | `true` |
/// | `style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `children` | `Children` | none |
#[component]
#[defaults(colors = CaptionColors::LIGHT, maximizable = true, style = StyleOf::new())]
pub fn title_bar(
    #[source] colors: &CaptionColors,
    #[source] maximizable: &bool,
    #[source] style: &StyleOf<Container>,
    children: &Children,
) {
    let drawn: bool = context!(window::AppCaptionButtons);
    view! {
        container(
            style: style.clone(),
            window_region: WindowRegion::Caption,
            flex_direction: FlexDirectionStyle::Row,
            min_height: CAPTION_HEIGHT,
            width: Sizing::fill(),
        ) {
            container(width: Sizing::fill(), min_width: 0.0) { slot(children) }
            if *drawn {
                caption_buttons(colors: *colors, maximizable: *maximizable)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The glyph as rows of coverage in 1/255ths, two hex digits a pixel.
    fn rows(glyph: Glyph, scale: f32) -> Vec<String> {
        let n = glyph_size(scale);
        let mut pixels = vec![0u32; (n * n) as usize];
        for (x, y, width, height, coverage) in glyph_runs(glyph, scale) {
            for row in y..y + height {
                for column in x..x + width {
                    let pixel = &mut pixels[(row * n + column) as usize];
                    assert_eq!(*pixel, 0, "{glyph:?} draws ({column}, {row}) twice");
                    *pixel = (coverage * 255.0).round() as u32;
                }
            }
        }
        pixels
            .chunks(n as usize)
            .map(|row| {
                row.iter()
                    .map(|a| {
                        if *a == 0 {
                            " .".into()
                        } else {
                            format!("{a:02X}")
                        }
                    })
                    .collect()
            })
            .collect()
    }

    // Expectations are read off the theme Windows 10 (19045) draws from.

    #[test]
    fn close_at_100() {
        assert_eq!(
            rows(Glyph::Close, 1.0),
            [
                "FF33 . . . . . .33FF",
                "33FF33 . . . .33FF33",
                " .33FF33 . .33FF33 .",
                " . .33FF3333FF33 . .",
                " . . .33FFFF33 . . .",
                " . . .33FFFF33 . . .",
                " . .33FF3333FF33 . .",
                " .33FF33 . .33FF33 .",
                "33FF33 . . . .33FF33",
                "FF33 . . . . . .33FF",
            ]
        );
    }

    #[test]
    fn close_at_200_starts_and_meets_as_windows_has_it() {
        let rows = rows(Glyph::Close, 2.0);
        assert_eq!(rows.len(), 20);
        assert_eq!(rows[0], "30BF10 . . . . . . . . . . . . . .10BF30");
        assert_eq!(rows[1], "BFFFCF10 . . . . . . . . . . . .10CFFFBF");
        assert_eq!(rows[2], "10CFFFCF10 . . . . . . . . . .10CFFFCF10");
        assert_eq!(rows[8], " . . . . . .10CFFFCFCFFFCF10 . . . . . .");
        assert_eq!(rows[9], " . . . . . . .10CFFFFFCF10 . . . . . . .");
    }

    #[test]
    fn restore_at_100() {
        assert_eq!(
            rows(Glyph::Restore, 1.0),
            [
                " . .FFFFFFFFFFFFFFFF",
                " . .FF . . . . . .FF",
                "FFFFFFFFFFFFFFFF .FF",
                "FF . . . . . .FF .FF",
                "FF . . . . . .FF .FF",
                "FF . . . . . .FF .FF",
                "FF . . . . . .FF .FF",
                "FF . . . . . .FFFFFF",
                "FF . . . . . .FF . .",
                "FFFFFFFFFFFFFFFF . .",
            ]
        );
    }

    #[test]
    fn restore_at_150_and_200() {
        let at_150 = rows(Glyph::Restore, 1.5);
        assert_eq!(at_150[0], " . . .FFFFFFFFFFFFFFFFFFFFFFFF");
        assert_eq!(at_150[3], "FFFFFFFFFFFFFFFFFFFFFFFF . .FF");
        assert_eq!(at_150[11], "FF . . . . . . . . . .FFFFFFFF");
        let at_200 = rows(Glyph::Restore, 2.0);
        assert_eq!(at_200[4], "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF . .FFFF");
        assert_eq!(at_200[14], "FFFF . . . . . . . . . . . .FFFFFFFFFFFF");
    }

    #[test]
    fn glyphs_have_windows_sizes() {
        let sizes = [1.0, 1.25, 1.5, 2.0].map(glyph_size);
        assert_eq!(sizes, [10, 12, 15, 20]);
        assert_eq!(rows(Glyph::Minimize, 1.0)[5], "FF".repeat(10));
        assert_eq!(rows(Glyph::Maximize, 1.0)[0], "FF".repeat(10));
        assert_eq!(
            rows(Glyph::Maximize, 1.0)[1],
            format!("FF{}FF", " .".repeat(8))
        );
    }
}
