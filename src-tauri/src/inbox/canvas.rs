//! Direct2D and DirectWrite for the list window on Windows: smooth shapes and
//! text at every scale. Everything is drawn by the processor into the picture
//! that Windows asks for, so the window needs no memory on the graphics card.

use super::icon::Icon;
use super::mark::Cell;
use std::cell::{Cell as Slot, RefCell};
use windows::core::{Interface, Result, HSTRING};
use windows::Win32::Foundation::RECT as Area;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC as Dc;
use windows_numerics::{Matrix3x2, Vector2};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::HDC;

pub struct Canvas {
    shapes: ID2D1Factory,
    texts: IDWriteFactory,
    /// Round ends for the lines of an icon.
    round: ID2D1StrokeStyle,
    target: RefCell<Option<ID2D1DCRenderTarget>>,
    failed: Slot<bool>,
}

/// One size and weight of text, in pixels.
pub struct Font {
    format: IDWriteTextFormat,
    dots: IDWriteInlineObject,
    /// Height of a line.
    pub height: i32,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Side {
    Left,
    Center,
    Right,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

impl Canvas {
    pub fn new() -> Result<Self> {
        // SAFETY: plain COM calls; the window has one thread.
        unsafe {
            let shapes: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let style = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            };
            let round = shapes.CreateStrokeStyle(&style, None)?;
            let canvas = Self {
                texts: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                shapes,
                round,
                target: RefCell::default(),
                failed: Slot::new(false),
            };
            canvas.target.replace(Some(canvas.target()?));
            Ok(canvas)
        }
    }

    unsafe fn target(&self) -> Result<ID2D1DCRenderTarget> {
        let target = self.shapes.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            // One unit is one pixel; the window scales by itself.
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        })?;
        target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        // The user's own settings, but smooth from top to bottom as well: small
        // Korean letters have rough edges otherwise.
        let user = self.texts.CreateRenderingParams()?;
        if let Ok(smooth) = self.texts.CreateCustomRenderingParams(
            user.GetGamma(),
            user.GetEnhancedContrast(),
            user.GetClearTypeLevel(),
            user.GetPixelGeometry(),
            DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
        ) {
            target.SetTextRenderingParams(&smooth);
        }
        Ok(target)
    }

    /// Draws `area` of a window. Nothing is on the screen before all of it is
    /// drawn. Returns whether it has to be drawn once more.
    pub fn draw(&self, dc: HDC, area: RECT, act: impl FnOnce(&Pen)) -> bool {
        if area.right <= area.left || area.bottom <= area.top {
            return false;
        }
        // SAFETY: Windows gave us the picture and keeps it until we return.
        let drawn = unsafe {
            (|| {
                let ready = self.target.borrow().clone();
                let target = match ready {
                    Some(target) => target,
                    None => self.target()?,
                };
                self.target.replace(Some(target.clone()));
                target.BindDC(Dc(dc), &Area { left: area.left, top: area.top, right: area.right, bottom: area.bottom })?;
                target.BeginDraw();
                target.SetTransform(&Matrix3x2::translation(-area.left as f32, -area.top as f32));
                act(&Pen { canvas: self, target: target.cast()? });
                target.EndDraw(None, None)
            })()
        };
        let Err(e) = drawn else {
            self.failed.set(false);
            return false;
        };
        // A new target helps if the old one was lost. Once: not for ever.
        self.target.replace(None);
        if self.failed.replace(true) {
            eprintln!("[inbox] drawing: {e}");
            return false;
        }
        true
    }

    pub fn font(&self, family: &str, size: i32, strong: bool, height: i32) -> Result<Font> {
        // SAFETY: plain COM calls.
        unsafe {
            let format = self.texts.CreateTextFormat(
                &HSTRING::from(family),
                None,
                if strong { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size as f32,
                &HSTRING::from("ko-kr"),
            )?;
            // All lines are the same height, whichever font a letter comes from.
            let base = (height as f32 / 2.0 + size as f32 * 0.37).round();
            format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, height as f32, base)?;
            let dots = self.texts.CreateEllipsisTrimmingSign(&format)?;
            Ok(Font { format, dots, height })
        }
    }

    fn layout(&self, font: &Font, text: &[u16], width: Option<i32>) -> Result<IDWriteTextLayout> {
        // SAFETY: plain COM calls.
        unsafe {
            let layout = self.texts.CreateTextLayout(text, &font.format, width.unwrap_or(1 << 20).max(1) as f32, 1e6)?;
            layout.SetWordWrapping(if width.is_some() { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP })?;
            Ok(layout)
        }
    }

    pub fn width(&self, font: &Font, text: &str) -> i32 {
        let mut size = DWRITE_TEXT_METRICS::default();
        // SAFETY: the structure is valid.
        let known = self.layout(font, &wide(text), None).and_then(|layout| unsafe { layout.GetMetrics(&mut size) });
        known.map_or(0, |()| size.widthIncludingTrailingWhitespace.ceil() as i32)
    }

    /// Lengths of the lines of a text of this width, in UTF-16 units.
    fn line_lengths(&self, layout: &IDWriteTextLayout) -> Vec<usize> {
        let mut count = 0;
        // SAFETY: the first call asks for the number, the second one has the room.
        unsafe {
            let _ = layout.GetLineMetrics(None, &mut count);
            let mut lines = vec![DWRITE_LINE_METRICS::default(); count as usize];
            match layout.GetLineMetrics(Some(&mut lines), &mut count) {
                Ok(()) => lines.iter().map(|line| line.length as usize).collect(),
                Err(_) => Vec::new(),
            }
        }
    }

    /// The text cut to a number of lines, and their height.
    pub fn cut(&self, font: &Font, text: &str, width: i32, most: usize) -> (String, i32) {
        let units = wide(text);
        let lines = |units: &[u16]| self.layout(font, units, Some(width)).map(|l| self.line_lengths(&l)).unwrap_or_default();
        let mut lengths = lines(&units);
        if lengths.len() <= most {
            return (text.to_string(), lengths.len().max(1) as i32 * font.height);
        }
        let mut end = lengths[..most].iter().sum::<usize>();
        loop {
            let short = String::from_utf16_lossy(&units[..end]);
            let short = format!("{}…", short.trim_end_matches('\u{fffd}').trim_end());
            lengths = lines(&wide(&short));
            if lengths.len() <= most || end == 0 {
                return (short, most as i32 * font.height);
            }
            end -= 1;
        }
    }

    /// Where the letters of a text of this width are.
    pub fn cells(&self, font: &Font, text: &[u16], width: i32) -> Vec<Cell> {
        let Ok(layout) = self.layout(font, text, Some(width)) else { return Vec::new() };
        let mut count = 0;
        // SAFETY: as in `line_lengths`.
        let clusters = unsafe {
            let _ = layout.GetClusterMetrics(None, &mut count);
            let mut clusters = vec![DWRITE_CLUSTER_METRICS::default(); count as usize];
            if layout.GetClusterMetrics(Some(&mut clusters), &mut count).is_err() {
                return Vec::new();
            }
            clusters
        };
        let ends: Vec<usize> = self
            .line_lengths(&layout)
            .iter()
            .scan(0, |end, length| {
                *end += length;
                Some(*end)
            })
            .collect();
        let (mut line, mut left, mut at) = (0, 0.0, 0);
        let mut cells = Vec::with_capacity(clusters.len());
        for cluster in clusters {
            while line + 1 < ends.len() && at >= ends[line] {
                line += 1;
                left = 0.0;
            }
            let length = usize::from(cluster.length);
            cells.push(Cell { line, left, width: cluster.width, at, length });
            left += cluster.width;
            at += length;
        }
        cells
    }
}

pub struct Pen<'a> {
    pub canvas: &'a Canvas,
    target: ID2D1RenderTarget,
}

fn rect(area: RECT) -> D2D_RECT_F {
    D2D_RECT_F { left: area.left as f32, top: area.top as f32, right: area.right as f32, bottom: area.bottom as f32 }
}

/// SAFETY of the methods: they run between `BeginDraw` and `EndDraw`, which
/// also reports what goes wrong in them.
impl Pen<'_> {
    fn brush(&self, color: u32) -> Result<ID2D1SolidColorBrush> {
        let part = |shift: u32| (color >> shift & 0xff) as f32 / 255.0;
        unsafe { self.target.CreateSolidColorBrush(&D2D1_COLOR_F { r: part(16), g: part(8), b: part(0), a: 1.0 }, None) }
    }

    pub fn fill(&self, area: RECT, color: u32) {
        let Ok(brush) = self.brush(color) else { return };
        unsafe { self.target.FillRectangle(&rect(area), &brush) };
    }

    /// A shape with round corners, and a frame of this width inside of it.
    pub fn round(&self, area: RECT, corner: i32, fill: u32, frame: Option<(u32, i32)>) {
        let Ok(brush) = self.brush(fill) else { return };
        let shape = |by: f32| {
            let r = rect(area);
            let radius = (corner as f32 - by).max(0.0);
            D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: r.left + by, top: r.top + by, right: r.right - by, bottom: r.bottom - by },
                radiusX: radius,
                radiusY: radius,
            }
        };
        unsafe {
            self.target.FillRoundedRectangle(&shape(0.0), &brush);
            if let Some((Ok(brush), width)) = frame.map(|(color, width)| (self.brush(color), width as f32)) {
                self.target.DrawRoundedRectangle(&shape(width / 2.0), &brush, width, None);
            }
        }
    }

    /// One line in the middle of `area`, cut with `…` at its end.
    pub fn write(&self, font: &Font, color: u32, text: &str, area: RECT, side: Side) {
        let width = area.right - area.left;
        if width <= 0 {
            return;
        }
        let top = area.top + (area.bottom - area.top - font.height) / 2;
        let _ = (|| {
            let layout = self.canvas.layout(font, &wide(text), None)?;
            unsafe {
                layout.SetMaxWidth(width as f32)?;
                let end = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                layout.SetTrimming(&end, &font.dots)?;
            }
            self.put(&layout, color, area.left, top, side)
        })();
    }

    /// As many lines as the text needs.
    pub fn lines(&self, font: &Font, color: u32, text: &str, area: RECT, side: Side) {
        let _ = self
            .canvas
            .layout(font, &wide(text), Some(area.right - area.left))
            .and_then(|layout| self.put(&layout, color, area.left, area.top, side));
    }

    fn put(&self, layout: &IDWriteTextLayout, color: u32, left: i32, top: i32, side: Side) -> Result<()> {
        unsafe {
            layout.SetTextAlignment(match side {
                Side::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Side::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Side::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            let place = Vector2 { X: left as f32, Y: top as f32 };
            // Emoji in their own colours.
            self.target.DrawTextLayout(place, layout, &self.brush(color)?, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
        Ok(())
    }

    /// `thick`: width of the lines in pixels.
    pub fn icon(&self, icon: Icon, area: RECT, color: u32, thick: f32) {
        let scale = (area.right - area.left) as f32 / super::icon::SIZE;
        let place = |(x, y): (f32, f32)| Vector2 { X: area.left as f32 + x * scale, Y: area.top as f32 + y * scale };
        let _ = (|| unsafe {
            let path = self.canvas.shapes.CreatePathGeometry()?;
            let sink = path.Open()?;
            for line in icon.lines() {
                let points: Vec<Vector2> = line.into_iter().map(place).collect();
                sink.BeginFigure(points[0], D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddLines(&points[1..]);
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close()?;
            self.target.DrawGeometry(&path, &self.brush(color)?, thick, &self.canvas.round);
            Result::Ok(())
        })();
    }
}
