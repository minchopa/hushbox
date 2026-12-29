//! Direct2D and DirectWrite for the list window on Windows: smooth shapes and
//! text at every scale. Everything is drawn by the processor into the picture
//! that Windows asks for, so the window needs no memory on the graphics card.

use super::icon::Icon;
use std::cell::RefCell;
use std::collections::HashSet;
use windows::core::{Interface, Result, BOOL, HSTRING};
use windows::Win32::Foundation::RECT as Area;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC as Dc;
use windows_numerics::{Matrix3x2, Vector2};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::HDC;

pub struct Canvas {
    shapes: ID2D1Factory,
    texts: IDWriteFactory,
    /// Round ends for the lines of an icon.
    round: ID2D1StrokeStyle,
    target: RefCell<Option<ID2D1DCRenderTarget>>,
    /// Window and top of what could not be drawn the last time.
    failed: RefCell<HashSet<(HWND, i32)>>,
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
                failed: RefCell::default(),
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

    /// Draws `area` of `window`. Nothing is on the screen before all of it is
    /// drawn. Returns whether it has to be drawn once more.
    pub fn draw(&self, window: HWND, dc: HDC, area: RECT, act: impl FnOnce(&Pen)) -> bool {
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
            self.failed.borrow_mut().remove(&(window, area.top));
            return false;
        };
        // A new target helps if the old one was lost. Once for each place: a row
        // that always fails must not have the others drawn again for ever.
        self.target.replace(None);
        if !self.failed.borrow_mut().insert((window, area.top)) {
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

    /// A text of this width that can be marked.
    pub fn passage(&self, font: &Font, text: &[u16], width: i32) -> Result<Passage> {
        let layout = self.layout(font, text, Some(width))?;
        let mut size = DWRITE_TEXT_METRICS::default();
        // SAFETY: the structure is valid.
        unsafe { layout.GetMetrics(&mut size)? };
        Ok(Passage { layout, length: text.len(), height: size.lineCount as i32 * font.height })
    }
}

/// A text on the screen. What is drawn, what a point hits and what is marked
/// all come from the same layout, so the copy is what the eye sees, also at the
/// end of a line and in a text with two directions.
pub struct Passage {
    layout: IDWriteTextLayout,
    length: usize,
    pub height: i32,
}

/// Places in a text, in UTF-16 units.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Hit {
    /// Start of the letter at the point.
    pub letter: usize,
    /// The nearest edge of this letter: where marking begins or ends.
    pub edge: usize,
}

impl Passage {
    pub fn hit(&self, x: i32, y: i32) -> Hit {
        if y < 0 {
            return Hit::default();
        }
        if y >= self.height {
            return Hit { letter: self.length, edge: self.length };
        }
        let (mut after, mut inside, mut found) = (BOOL(0), BOOL(0), DWRITE_HIT_TEST_METRICS::default());
        // SAFETY: the places for the answer are valid.
        if unsafe { self.layout.HitTestPoint(x as f32, y as f32, &mut after, &mut inside, &mut found) }.is_err() {
            return Hit::default();
        }
        let letter = found.textPosition as usize;
        let edge = letter + if after.as_bool() { found.length as usize } else { 0 };
        Hit { letter: letter.min(self.length), edge: edge.min(self.length) }
    }

    /// The areas of a part of the text. One line has several of them if the
    /// part has two directions.
    pub fn areas(&self, from: usize, to: usize) -> Vec<RECT> {
        if from >= to {
            return Vec::new();
        }
        let (from, length, mut count) = (from as u32, (to - from) as u32, 0);
        // SAFETY: the first call asks for the number, the second one has the room.
        let found = unsafe {
            let _ = self.layout.HitTestTextRange(from, length, 0.0, 0.0, None, &mut count);
            let mut found = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
            match self.layout.HitTestTextRange(from, length, 0.0, 0.0, Some(&mut found), &mut count) {
                Ok(()) => found,
                Err(_) => return Vec::new(),
            }
        };
        let edge = |at: f32| at.round() as i32;
        found
            .iter()
            .map(|part| RECT {
                left: edge(part.left),
                top: edge(part.top),
                right: edge(part.left + part.width),
                bottom: edge(part.top + part.height),
            })
            .collect()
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

    pub fn passage(&self, passage: &Passage, color: u32, left: i32, top: i32) {
        let _ = self.put(&passage.layout, color, left, top, Side::Left);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn passage(text: &str, width: i32) -> (Passage, Vec<u16>) {
        let canvas = Canvas::new().unwrap();
        let font = canvas.font("Segoe UI", 15, false, 25).unwrap();
        let text = wide(text);
        (canvas.passage(&font, &text, width).unwrap(), text)
    }

    /// Every letter is marked on the screen exactly if it is copied, for all
    /// ways to pull the pointer over the text.
    fn marks_what_it_copies(text: &str, width: i32) {
        let (passage, _) = passage(text, width);
        let points: Vec<(i32, i32)> =
            (0..passage.height / 25).flat_map(|line| (0..width).step_by(3).map(move |x| (x, line * 25 + 12))).collect();
        let edges: std::collections::BTreeSet<usize> = points.iter().map(|&(x, y)| passage.hit(x, y).edge).collect();
        let mut looked = 0;
        for &from in &edges {
            for &to in edges.range(from..) {
                let areas = passage.areas(from, to);
                for &(x, y) in &points {
                    // Beside the text there is no letter, and at the very edge
                    // of one a pixel belongs to both.
                    let near = [x - 1, x, x + 1].map(|x| passage.hit(x, y).letter);
                    if near[0] != near[2] || !passage.areas(near[1], near[1] + 1).iter().any(|a| x > a.left && x < a.right - 1) {
                        continue;
                    }
                    looked += 1;
                    let marked = areas.iter().any(|a| x >= a.left && x < a.right && y >= a.top && y < a.bottom);
                    assert_eq!(marked, (from..to).contains(&near[1]), "{text:?} {from}..{to} at {x},{y}");
                }
            }
        }
        assert!(looked > 1000, "{text:?}: {looked}");
    }

    #[test]
    fn the_last_letter_of_a_wrapped_line_is_marked() {
        let (passage, text) = passage("가나다라마바사아자차카타파하가나다라마바사아자차카타파하", 120);
        assert!(passage.height >= 50);
        let second = passage.hit(0, 37).edge;
        assert!(second > 1 && second < text.len());
        // Pulled past the end of the first line: all of it, and no more.
        assert_eq!(passage.hit(119, 12).edge, second);
        assert_eq!(passage.hit(5000, 12), Hit { letter: second - 1, edge: second });
        assert_eq!((passage.hit(5, -1).edge, passage.hit(5, 9999).edge), (0, text.len()));
        assert!(passage.areas(3, 3).is_empty());
    }

    #[test]
    fn what_is_marked_is_what_is_copied() {
        marks_what_it_copies("안녕하세요, 금요일 회의에서 볼 자료를 보냅니다.", 110);
        marks_what_it_copies("회의 שלום עולם 3시 abc", 400);
        marks_what_it_copies("abc שלום 123 عالم 가나", 90);
    }

    #[test]
    fn a_row_that_always_fails_is_drawn_twice_at_most() {
        use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};
        let canvas = Canvas::new().unwrap();
        let (window, none) = (std::ptr::null_mut(), std::ptr::null_mut());
        let row = |top| RECT { left: 0, top, right: 50, bottom: top + 20 };
        // SAFETY: a picture in memory, deleted at the end.
        let good = unsafe { CreateCompatibleDC(none) };
        assert!(canvas.draw(window, none, row(0), |_| {}));
        assert!(!canvas.draw(window, good, row(20), |_| {}));
        assert!(!canvas.draw(window, none, row(0), |_| {}), "another row must not start it again");
        // Once it worked, it may try again.
        assert!(!canvas.draw(window, good, row(0), |_| {}));
        assert!(canvas.draw(window, none, row(0), |_| {}));
        unsafe { DeleteDC(good) };
    }
}
