//! Draws the host window with Direct2D and DirectWrite, in the Mac app's design language (its colours, radii and
//! spacing). One function paints onto any render target, so the window and
//! the `--render-ui` PNG share it. All layout is in DIPs; the target's DPI does the scaling.

use crate::host::UiDevice;
use crate::ui_i18n::{fill, short_date, Lang};
use std::cell::RefCell;
use std::collections::HashMap;
use windows::core::{Interface, HSTRING};
use windows_numerics::{Matrix3x2, Vector2};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::DirectWrite::*;

pub const WIDTH: f32 = 700.0;
pub const HEIGHT: f32 = 580.0;
const PAD: f32 = 28.0;
const LEFT_W: f32 = 250.0;
const RIGHT_X: f32 = PAD + LEFT_W + 20.0;
const ROW_H: f32 = 48.0;
const ROW_GAP: f32 = 8.0;
const LIST_MAX: f32 = 220.0;
const QR_BOX: f32 = 180.0;
const FOOTER_Y: f32 = HEIGHT - PAD - 26.0;

type Color = D2D1_COLOR_F;
const fn rgb(r: f32, g: f32, b: f32) -> Color {
    D2D1_COLOR_F { r, g, b, a: 1.0 }
}
const CANVAS: Color = rgb(0.11, 0.105, 0.10);
const INK: Color = rgb(0.96, 0.94, 0.91);
const ACCENT: Color = rgb(1.0, 0.56, 0.27);
const GOOD: Color = rgb(0.45, 0.85, 0.55);
const WHITE: Color = rgb(1.0, 1.0, 1.0);
const BLACK: Color = rgb(0.0, 0.0, 0.0);

fn alpha(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}
fn muted() -> Color {
    alpha(INK, 0.6)
}

/// The caption colour for the title bar (BGR for DWM).
pub fn canvas_colorref() -> u32 {
    let b = |v: f32| (v * 255.0).round() as u32;
    b(CANVAS.r) | (b(CANVAS.g) << 8) | (b(CANVAS.b) << 16)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    fn inset(&self, d: f32) -> Rect {
        Rect::new(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }
    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
    fn rounded(&self, r: f32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT { rect: self.d2d(), radiusX: r, radiusY: r }
    }
}

/// What a click or hover can land on.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    CopyLink,
    OpenAtLogin,
    /// The phone's slot.
    Remove(String),
}

#[derive(Default)]
pub struct Layout {
    pub hits: Vec<(Rect, Hit)>,
    /// The phones panel: the mouse wheel scrolls it.
    pub list: Rect,
    pub max_scroll: f32,
}

impl Layout {
    pub fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone())
    }
}

/// Decoded pixels, premultiplied BGRA, with a chain of halved copies so a big picture is not shrunk in one step.
pub struct Image {
    levels: Vec<Pixels>,
}

pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

impl Image {
    pub fn new(first: Pixels) -> Image {
        let mut levels = vec![first];
        while let Some(last) = levels.last() {
            if last.w < 64 || last.h < 64 {
                break;
            }
            let (w, h) = (last.w / 2, last.h / 2);
            let mut data = vec![0u8; (w * h * 4) as usize];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    for c in 0..4 {
                        let at = |dx: usize, dy: usize| last.data[((2 * y + dy) * last.w as usize + 2 * x + dx) * 4 + c] as u32;
                        data[(y * w as usize + x) * 4 + c] = ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8;
                    }
                }
            }
            levels.push(Pixels { w, h, data });
        }
        Image { levels }
    }

    fn first(&self) -> &Pixels {
        &self.levels[0]
    }

    /// The smallest level that still has `pixels` across the picture's width.
    fn level_for(&self, pixels: f32) -> usize {
        self.levels.iter().rposition(|l| l.w as f32 >= pixels).unwrap_or(0)
    }
}

pub struct Art {
    pub icon: Option<Image>,
    pub wallpaper: Option<Image>,
}

/// Device bitmaps made from an `Art` for one render target; dropped with the target.
#[derive(Default)]
pub struct Cache {
    icon: Option<(usize, ID2D1Bitmap)>,
    wallpaper: Option<(usize, ID2D1Bitmap)>,
}

pub struct View<'a> {
    pub name: &'a str,
    pub pair_url: &'a str,
    pub expires_in: u64,
    pub devices: &'a [UiDevice],
    pub lang: Lang,
    /// None: the user's own date format.
    pub date_locale: Option<&'a str>,
    pub copied: bool,
    pub autostart: bool,
    pub away_enabled: bool,
    pub scroll: f32,
    pub hover: Option<Hit>,
    pub scale: f32,
}

pub struct Gfx {
    pub d2d: ID2D1Factory,
    pub dw: IDWriteFactory,
    family: HSTRING,
    locale: HSTRING,
    formats: RefCell<HashMap<(u32, i32), IDWriteTextFormat>>,
    round: ID2D1StrokeStyle,
    dashed: ID2D1StrokeStyle,
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
}

struct Text {
    layout: IDWriteTextLayout,
    w: f32,
    h: f32,
}

impl Gfx {
    pub fn new(lang: Lang) -> windows::core::Result<Gfx> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut family = HSTRING::from("Segoe UI");
            let mut collection = None;
            dw.GetSystemFontCollection(&mut collection, false)?;
            if let Some(collection) = collection {
                let (mut index, mut exists) = (0u32, windows::core::BOOL(0));
                let variable = HSTRING::from("Segoe UI Variable Display");
                if collection.FindFamilyName(&variable, &mut index, &mut exists).is_ok() && exists.as_bool() {
                    family = variable;
                }
            }
            let round = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            let dashed = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_FLAT,
                    endCap: D2D1_CAP_STYLE_FLAT,
                    dashCap: D2D1_CAP_STYLE_FLAT,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_CUSTOM,
                    dashOffset: 0.0,
                },
                Some(&[5.0, 4.0]),
            )?;
            Ok(Gfx { d2d, dw, family, locale: HSTRING::from(lang.words().locale), formats: RefCell::new(HashMap::new()), round, dashed })
        }
    }

    fn format(&self, size: f32, weight: i32) -> IDWriteTextFormat {
        let key = ((size * 10.0) as u32, weight);
        self.formats
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| unsafe {
                self.dw
                    .CreateTextFormat(&self.family, None, DWRITE_FONT_WEIGHT(weight), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, &self.locale)
                    .expect("text format")
            })
            .clone()
    }

    /// `width` is the box the text aligns in and is trimmed to with an ellipsis.
    fn text(&self, s: &str, size: f32, weight: i32, width: f32, align: Align) -> Text {
        unsafe {
            let format = self.format(size, weight);
            let wide: Vec<u16> = s.encode_utf16().collect();
            let layout = self.dw.CreateTextLayout(&wide, &format, width, 1000.0).expect("text layout");
            let _ = layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = layout.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            });
            if let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&format) {
                let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                let _ = layout.SetTrimming(&trimming, &sign);
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            Text { layout, w: m.width, h: m.height }
        }
    }

    /// Width of `s` on one line.
    fn measure(&self, s: &str, size: f32, weight: i32) -> f32 {
        self.text(s, size, weight, 2000.0, Align::Left).w
    }
}

const REGULAR: i32 = 400;
const MEDIUM: i32 = 500;
const SEMIBOLD: i32 = 600;
const BOLD: i32 = 700;

struct P<'a> {
    rt: &'a ID2D1RenderTarget,
    gfx: &'a Gfx,
}

impl P<'_> {
    fn brush(&self, c: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe { self.rt.CreateSolidColorBrush(&c, None).ok() }
    }

    fn gradient(&self, from: (f32, f32), to: (f32, f32), stops: &[(f32, Color)]) -> Option<ID2D1LinearGradientBrush> {
        unsafe {
            let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|&(position, color)| D2D1_GRADIENT_STOP { position, color }).collect();
            let collection = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: pt(from.0, from.1), endPoint: pt(to.0, to.1) };
            self.rt.CreateLinearGradientBrush(&props, None, &collection).ok()
        }
    }

    fn radial(&self, center: (f32, f32), radius: f32, inner: Color, outer: Color) -> Option<ID2D1RadialGradientBrush> {
        unsafe {
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: inner }, D2D1_GRADIENT_STOP { position: 1.0, color: outer }];
            let collection = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
            let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: pt(center.0, center.1), gradientOriginOffset: pt(0.0, 0.0), radiusX: radius, radiusY: radius };
            self.rt.CreateRadialGradientBrush(&props, None, &collection).ok()
        }
    }

    fn fill_rr(&self, r: Rect, radius: f32, c: Color) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.FillRoundedRectangle(&r.rounded(radius), &b) };
        }
    }

    fn fill_rr_with(&self, r: Rect, radius: f32, brush: &ID2D1Brush) {
        unsafe { self.rt.FillRoundedRectangle(&r.rounded(radius), brush) };
    }

    fn stroke_rr(&self, r: Rect, radius: f32, c: Color, width: f32) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.DrawRoundedRectangle(&r.rounded(radius), &b, width, None) };
        }
    }

    fn circle(&self, cx: f32, cy: f32, radius: f32, c: Color) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.FillEllipse(&D2D1_ELLIPSE { point: pt(cx, cy), radiusX: radius, radiusY: radius }, &b) };
        }
    }

    fn ring(&self, cx: f32, cy: f32, rx: f32, ry: f32, c: Color, width: f32) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.DrawEllipse(&D2D1_ELLIPSE { point: pt(cx, cy), radiusX: rx, radiusY: ry }, &b, width, &self.gfx.round) };
        }
    }

    fn line(&self, a: (f32, f32), b: (f32, f32), c: Color, width: f32) {
        if let Some(brush) = self.brush(c) {
            unsafe { self.rt.DrawLine(pt(a.0, a.1), pt(b.0, b.1), &brush, width, &self.gfx.round) };
        }
    }

    fn lines(&self, points: &[(f32, f32)], c: Color, width: f32) {
        for pair in points.windows(2) {
            self.line(pair[0], pair[1], c, width);
        }
    }

    /// A soft shadow behind a rounded rectangle, from stacked translucent shapes (Gaussian falloff; `blur` is SwiftUI's
    /// shadow radius, so sigma is half of it).
    fn glow(&self, r: Rect, radius: f32, c: Color, blur: f32, dy: f32) {
        const LAYERS: usize = 14;
        let sigma = blur / 2.0;
        let (outer, inner) = (2.4 * sigma, -0.6 * sigma);
        let coverage = |d: f32| c.a / (1.0 + (1.702 * d / sigma).exp());
        let mut previous = 0.0f32;
        for i in 0..LAYERS {
            let e = outer + (inner - outer) * i as f32 / LAYERS as f32;
            let next = outer + (inner - outer) * (i + 1) as f32 / LAYERS as f32;
            let target = coverage((e + next) / 2.0).min(0.98);
            let a = (1.0 - (1.0 - target) / (1.0 - previous)).max(0.0);
            previous = target.max(previous);
            let shape = Rect::new(r.x - e, r.y - e + dy, r.w + 2.0 * e, r.h + 2.0 * e);
            self.fill_rr(shape, (radius + e).max(0.0).min(shape.w.min(shape.h) / 2.0), Color { a, ..c });
        }
    }

    fn text(&self, s: &str, x: f32, y: f32, width: f32, size: f32, weight: i32, c: Color, align: Align) -> (f32, f32) {
        let t = self.gfx.text(s, size, weight, width, align);
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.DrawTextLayout(pt(x, y), &t.layout, &b, D2D1_DRAW_TEXT_OPTIONS_NONE) };
        }
        (t.w, t.h)
    }

    fn clip(&self, r: Rect) {
        unsafe { self.rt.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    }
    fn unclip(&self) {
        unsafe { self.rt.PopAxisAlignedClip() };
    }
}

fn pt(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// A frosted panel with a hairline edge.
fn panel(p: &P, r: Rect, radius: f32) {
    p.fill_rr(r, radius, alpha(WHITE, 0.06));
    p.stroke_rr(r.inset(0.4), radius, alpha(WHITE, 0.1), 0.8);
}

/// The Mac's phone drawing: its screen glows while linked.
fn phone_glyph(p: &P, x: f32, y: f32, width: f32, lit: bool, tablet: bool) -> Rect {
    let s = width / 22.0;
    let w = if tablet { width * 1.45 } else { width };
    let h = width * 40.0 / 22.0;
    let body = Rect::new(x, y, w, h);
    if lit {
        p.glow(body, 7.0 * s, alpha(ACCENT, 0.55), 8.0 * s, 0.0);
    }
    p.fill_rr(body, 7.0 * s, rgb(0.05, 0.05, 0.05));
    let screen = body.inset(2.5 * s);
    if lit {
        if let Some(g) = p.gradient((0.0, screen.y), (0.0, screen.y + screen.h), &[(0.0, rgb(0.25, 0.2, 0.22)), (1.0, ACCENT)]) {
            p.fill_rr_with(screen, 5.0 * s, &g.cast().unwrap());
        }
    } else {
        p.fill_rr(screen, 5.0 * s, rgb(0.13, 0.13, 0.13));
    }
    if let Some(g) = p.gradient((0.0, y), (0.0, y + h), &[(0.0, alpha(WHITE, 0.45)), (1.0, alpha(WHITE, 0.08))]) {
        unsafe { p.rt.DrawRoundedRectangle(&body.inset(0.5).rounded(7.0 * s), &g, 1.0, None) };
    }
    if !tablet {
        let notch = Rect::new(x + (w - width * 0.32) / 2.0, y + width * 0.16, width * 0.32, width * 0.09);
        p.fill_rr(notch, notch.h / 2.0, BLACK);
    }
    body
}

/// This PC: a monitor with its own wallpaper (or a dusk gradient), on a stand.
fn monitor(p: &P, bitmap: Option<(&ID2D1Bitmap, f32, f32)>, x: f32, y: f32) {
    let body = Rect::new(x, y, 176.0, 112.0);
    p.glow(body, 8.0, alpha(ACCENT, 0.16), 26.0, 8.0);
    // Stand
    let stand = |r: Rect, radius: f32| {
        if let Some(g) = p.gradient((r.x, 0.0), (r.x + r.w, 0.0), &[(0.0, rgb(0.46, 0.46, 0.48)), (0.5, rgb(0.86, 0.86, 0.88)), (1.0, rgb(0.46, 0.46, 0.48))]) {
            p.fill_rr_with(r, radius, &g.cast().unwrap());
        }
    };
    stand(Rect::new(x + 88.0 - 9.0, y + 108.0, 18.0, 16.0), 2.0);
    stand(Rect::new(x + 88.0 - 34.0, y + 123.0, 68.0, 5.0), 2.5);
    // Bezel
    p.fill_rr(body, 8.0, rgb(0.07, 0.07, 0.08));
    if let Some(g) = p.gradient((0.0, y), (0.0, y + body.h), &[(0.0, rgb(0.86, 0.86, 0.88)), (1.0, rgb(0.55, 0.55, 0.58))]) {
        unsafe { p.rt.DrawRoundedRectangle(&body.inset(1.0).rounded(7.0), &g, 2.0, None) };
    }
    let screen = body.inset(5.0);
    match bitmap {
        Some((bitmap, bw, bh)) => unsafe {
            let k = (screen.w / bw).max(screen.h / bh);
            let (tx, ty) = (screen.x + (screen.w - bw * k) / 2.0, screen.y + (screen.h - bh * k) / 2.0);
            let props = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR };
            let brush_props = D2D1_BRUSH_PROPERTIES { opacity: 1.0, transform: Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: tx, M32: ty } };
            if let Ok(brush) = p.rt.CreateBitmapBrush(bitmap, Some(&props), Some(&brush_props)) {
                p.fill_rr_with(screen, 3.0, &brush.cast().unwrap());
            }
        },
        None => dusk(p, screen),
    }
    // A faint glare across the glass.
    if let Some(g) = p.gradient((screen.x, screen.y), (screen.x + screen.w * 0.6, screen.y + screen.h), &[(0.0, alpha(WHITE, 0.09)), (0.5, alpha(WHITE, 0.0))]) {
        p.fill_rr_with(screen, 3.0, &g.cast().unwrap());
    }
}

fn dusk(p: &P, r: Rect) {
    if let Some(g) = p.gradient((0.0, r.y), (0.0, r.y + r.h), &[(0.0, rgb(0.10, 0.10, 0.26)), (0.55, rgb(0.62, 0.30, 0.40)), (1.0, rgb(0.98, 0.64, 0.38))]) {
        p.fill_rr_with(r, 3.0, &g.cast().unwrap());
    }
    p.clip(r);
    p.circle(r.x + r.w * 0.62, r.y + r.h * 0.66, r.h * 0.14, rgb(1.0, 0.86, 0.58));
    if let Some(b) = p.brush(rgb(0.16, 0.10, 0.20)) {
        unsafe {
            p.rt.FillEllipse(&D2D1_ELLIPSE { point: pt(r.x + r.w * 0.28, r.y + r.h * 1.05), radiusX: r.w * 0.55, radiusY: r.h * 0.36 }, &b);
            p.rt.FillEllipse(&D2D1_ELLIPSE { point: pt(r.x + r.w * 0.86, r.y + r.h * 1.1), radiusX: r.w * 0.5, radiusY: r.h * 0.32 }, &b);
        }
    }
    p.unclip();
}

fn icon_link(p: &P, cx: f32, cy: f32, c: Color) {
    unsafe {
        let old = {
            let mut m = Matrix3x2::default();
            p.rt.GetTransform(&mut m);
            m
        };
        let turn = |dx: f32, dy: f32| {
            // 45 degrees, about the point (cx + dx, cy + dy)
            let (s, co) = (-std::f32::consts::FRAC_PI_4).sin_cos();
            let (x, y) = (cx + dx, cy + dy);
            Matrix3x2 { M11: co, M12: s, M21: -s, M22: co, M31: x - x * co + y * s, M32: y - x * s - y * co }
        };
        for d in [-2.6f32, 2.6] {
            let (dx, dy) = (d * 0.7071, -d * 0.7071);
            p.rt.SetTransform(&turn(dx, dy));
            let r = Rect::new(cx + dx - 4.2, cy + dy - 2.6, 8.4, 5.2);
            if let Some(b) = p.brush(c) {
                p.rt.DrawRoundedRectangle(&r.rounded(2.6), &b, 1.3, None);
            }
        }
        p.rt.SetTransform(&old);
    }
}

fn icon_check(p: &P, cx: f32, cy: f32, c: Color) {
    p.lines(&[(cx - 4.5, cy + 0.2), (cx - 1.5, cy + 3.2), (cx + 4.5, cy - 3.4)], c, 1.7);
}

fn icon_timer(p: &P, cx: f32, cy: f32, c: Color) {
    p.ring(cx, cy + 0.8, 5.0, 5.0, c, 1.2);
    p.line((cx, cy - 4.6), (cx, cy - 6.2), c, 1.2);
    p.line((cx - 1.4, cy - 6.2), (cx + 1.4, cy - 6.2), c, 1.2);
    p.line((cx, cy + 0.8), (cx + 2.4, cy - 1.4), c, 1.2);
}

fn icon_network(p: &P, cx: f32, cy: f32, c: Color, none: bool) {
    p.ring(cx, cy, 5.6, 5.6, c, 1.1);
    p.ring(cx, cy, 2.4, 5.6, c, 1.0);
    p.line((cx - 5.6, cy), (cx + 5.6, cy), c, 1.0);
    if none {
        p.line((cx - 6.2, cy + 6.2), (cx + 6.2, cy - 6.2), c, 1.3);
    }
}

fn icon_cross(p: &P, cx: f32, cy: f32, c: Color) {
    p.line((cx - 3.2, cy - 3.2), (cx + 3.2, cy + 3.2), c, 1.5);
    p.line((cx - 3.2, cy + 3.2), (cx + 3.2, cy - 3.2), c, 1.5);
}

fn bitmap_of(rt: &ID2D1RenderTarget, slot: &mut Option<(usize, ID2D1Bitmap)>, image: &Image, level: usize) -> Option<(ID2D1Bitmap, f32, f32)> {
    if slot.as_ref().map(|(l, _)| *l) != Some(level) {
        let px = &image.levels[level];
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bitmap = unsafe { rt.CreateBitmap(D2D_SIZE_U { width: px.w, height: px.h }, Some(px.data.as_ptr().cast()), px.w * 4, &props).ok()? };
        *slot = Some((level, bitmap));
    }
    // Bitmaps are 96 dpi, so one pixel is one DIP.
    let px = &image.levels[level];
    slot.as_ref().map(|(_, b)| (b.clone(), px.w as f32, px.h as f32))
}

/// Paints the whole window; returns where the clickable things ended up.
pub fn paint(gfx: &Gfx, rt: &ID2D1RenderTarget, cache: &mut Cache, art: &Art, v: &View) -> windows::core::Result<Layout> {
    unsafe {
        rt.BeginDraw();
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
    }
    let layout = draw(gfx, rt, cache, art, v);
    unsafe { rt.EndDraw(None, None)? };
    Ok(layout)
}

fn draw(gfx: &Gfx, rt: &ID2D1RenderTarget, cache: &mut Cache, art: &Art, v: &View) -> Layout {
    let p = P { rt, gfx };
    let w = v.lang.words();
    let mut out = Layout::default();
    let hovered = |h: &Hit| v.hover.as_ref() == Some(h);

    // Backdrop: graphite with a warm light from the top corner.
    unsafe { rt.Clear(Some(&CANVAS)) };
    let whole = Rect::new(0.0, 0.0, WIDTH, HEIGHT);
    if let Some(b) = p.radial((0.08 * WIDTH, -0.1 * HEIGHT), 460.0, alpha(ACCENT, 0.17), alpha(ACCENT, 0.0)) {
        unsafe { rt.FillRectangle(&whole.d2d(), &b) };
    }
    if let Some(b) = p.radial((0.95 * WIDTH, 1.1 * HEIGHT), 420.0, alpha(WHITE, 0.04), alpha(WHITE, 0.0)) {
        unsafe { rt.FillRectangle(&whole.d2d(), &b) };
    }

    let connected: Vec<&UiDevice> = v.devices.iter().filter(|d| d.online).collect();

    // Header
    let icon = Rect::new(PAD, PAD, 58.0, 58.0);
    p.glow(icon, 13.0, alpha(ACCENT, 0.35), 14.0, 4.0);
    if let Some(image) = &art.icon {
        let level = image.level_for(58.0 * v.scale);
        if let Some((bitmap, _, _)) = bitmap_of(rt, &mut cache.icon, image, level) {
            unsafe { rt.DrawBitmap(&bitmap, Some(&icon.d2d()), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
        }
    }
    let text_x = PAD + 58.0 + 16.0;
    let name = p.gfx.text(v.name, 24.0, BOLD, WIDTH - PAD - text_x, Align::Left);
    let status_h = p.gfx.text("X", 13.0, MEDIUM, 100.0, Align::Left).h;
    let top = PAD + (58.0 - (name.h + 5.0 + status_h)) / 2.0;
    if let Some(b) = p.brush(INK) {
        unsafe { rt.DrawTextLayout(pt(text_x, top), &name.layout, &b, D2D1_DRAW_TEXT_OPTIONS_NONE) };
    }
    let (status, dot) = match connected.first() {
        Some(first) => {
            let first_name = if first.name.is_empty() { w.phone } else { &first.name };
            let s = if connected.len() > 1 {
                fill(w.and_more, &[first_name, &(connected.len() - 1).to_string()])
            } else {
                fill(w.is_connected, &[first_name])
            };
            (s, GOOD)
        }
        None => (w.ready.to_string(), ACCENT),
    };
    let status_y = top + name.h + 5.0;
    let dot_c = (text_x + 4.0, status_y + status_h / 2.0);
    p.glow(Rect::new(dot_c.0 - 4.0, dot_c.1 - 4.0, 8.0, 8.0), 4.0, dot, 4.0, 0.0);
    p.circle(dot_c.0, dot_c.1, 4.0, dot);
    let version = concat!("Lidlink ", env!("CARGO_PKG_VERSION"));
    let version_w = p.gfx.measure(version, 11.0, REGULAR);
    let version_h = p.gfx.text(version, 11.0, REGULAR, version_w + 4.0, Align::Left).h;
    p.text(version, WIDTH - PAD - version_w, status_y + (status_h - version_h) / 2.0, version_w + 4.0, 11.0, REGULAR, muted(), Align::Left);
    p.text(&status, text_x + 15.0, status_y, WIDTH - PAD - version_w - 12.0 - text_x - 15.0, 13.0, MEDIUM, muted(), Align::Left);

    let row_top = PAD + 58.0 + 22.0;

    // Add a phone
    let mut y = row_top + 18.0;
    let inner_x = PAD + 18.0;
    let inner_w = LEFT_W - 36.0;
    y += p.gfx.text(w.add_phone, 15.0, SEMIBOLD, inner_w, Align::Left).h + 16.0;
    let halo = Rect::new(inner_x, y, inner_w, inner_w);
    let card = halo.inset(5.0);
    let caption = p.gfx.text(w.scan, 12.0, REGULAR, inner_w, Align::Center);
    let cap_y = y + inner_w + 16.0;
    let button_y = cap_y + caption.h + 16.0;
    let panel_rect = Rect::new(PAD, row_top, LEFT_W, button_y + 24.0 + 18.0 - row_top);
    // The panel is painted first; its contents were measured above.
    panel(&p, panel_rect, 20.0);
    p.text(w.add_phone, inner_x, row_top + 18.0, inner_w, 15.0, SEMIBOLD, INK, Align::Left);
    p.glow(halo, 23.0, alpha(ACCENT, 0.3), 22.0, 6.0);
    p.fill_rr(halo, 23.0, rgb(0.27, 0.19, 0.13));
    p.fill_rr(halo, 23.0, alpha(ACCENT, 0.18));
    p.fill_rr(card, 18.0, WHITE);
    draw_qr(&p, v, Rect::new(card.x + (card.w - QR_BOX) / 2.0, card.y + (card.h - QR_BOX) / 2.0, QR_BOX, QR_BOX));
    if let Some(b) = p.brush(muted()) {
        unsafe { rt.DrawTextLayout(pt(inner_x, cap_y), &caption.layout, &b, D2D1_DRAW_TEXT_OPTIONS_NONE) };
    }
    // Copy Link and the minutes left
    let label = if v.copied { w.copied } else { w.copy_link };
    let label_w = p.gfx.measure(label, 12.0, REGULAR);
    let button = Rect::new(inner_x, button_y, 10.0 + 12.0 + 6.0 + label_w + 10.0, 24.0);
    let hot = hovered(&Hit::CopyLink);
    p.fill_rr(button, 6.0, alpha(WHITE, if hot { 0.2 } else { 0.12 }));
    p.stroke_rr(button.inset(0.4), 6.0, alpha(WHITE, 0.08), 0.8);
    if v.copied {
        icon_check(&p, button.x + 16.0, button.y + 12.0, GOOD);
    } else {
        icon_link(&p, button.x + 16.0, button.y + 12.0, INK);
    }
    let lh = p.gfx.text(label, 12.0, REGULAR, 200.0, Align::Left).h;
    p.text(label, button.x + 28.0, button.y + (24.0 - lh) / 2.0, label_w + 4.0, 12.0, REGULAR, INK, Align::Left);
    out.hits.push((button, Hit::CopyLink));
    let minutes = v.expires_in.div_ceil(60).max(1).to_string();
    let min_text = fill(w.minutes, &[&minutes]);
    let min_w = p.gfx.measure(&min_text, 11.0, MEDIUM);
    let mh = p.gfx.text(&min_text, 11.0, MEDIUM, 200.0, Align::Left).h;
    let right = inner_x + inner_w;
    p.text(&min_text, right - min_w - 2.0, button_y + (24.0 - mh) / 2.0, min_w + 4.0, 11.0, MEDIUM, muted(), Align::Left);
    icon_timer(&p, right - min_w - 15.0, button_y + 12.0, muted());

    // This PC and the phones linked to it
    let scene_top = row_top;
    let k = connected.len().clamp(1, 3);
    let phones_w = k as f32 * 26.0 + (k - 1) as f32 * 8.0;
    let scene_w = 176.0 + 16.0 + phones_w;
    let right_w = WIDTH - PAD - RIGHT_X;
    let mx = RIGHT_X + (right_w - scene_w) / 2.0;
    let my = scene_top + 4.0;
    let wallpaper = art.wallpaper.as_ref().and_then(|image| {
        let first = image.first();
        let k = (166.0 / first.w as f32).max(102.0 / first.h as f32);
        bitmap_of(rt, &mut cache.wallpaper, image, image.level_for(first.w as f32 * k * v.scale))
    });
    monitor(&p, wallpaper.as_ref().map(|(b, bw, bh)| (b, *bw, *bh)), mx, my);
    let glyph_h = 26.0 * 40.0 / 22.0;
    for i in 0..k {
        phone_glyph(&p, mx + 176.0 + 16.0 + i as f32 * 34.0, my + 125.0 - glyph_h, 26.0, !connected.is_empty(), false);
    }

    // Phones
    let phones_top = scene_top + 4.0 + 129.0 + 4.0 + 16.0;
    let title_h = p.text(w.phones, RIGHT_X, phones_top, right_w, 15.0, SEMIBOLD, INK, Align::Left).1;
    let list_top = phones_top + title_h + 10.0;
    if v.devices.is_empty() {
        let r = Rect::new(RIGHT_X, list_top, right_w, 14.0 * 2.0 + 24.0);
        if let Some(b) = p.brush(alpha(WHITE, 0.1)) {
            unsafe { rt.DrawRoundedRectangle(&r.inset(0.5).rounded(16.0), &b, 1.0, &gfx.dashed) };
        }
        phone_glyph(&p, r.x + 14.0, r.y + (r.h - 22.0 * 40.0 / 22.0) / 2.0, 22.0, false, false);
        let th = p.gfx.text(w.none_yet, 13.0, REGULAR, 200.0, Align::Left).h;
        p.text(w.none_yet, r.x + 14.0 + 22.0 + 14.0, r.y + (r.h - th) / 2.0, right_w - 70.0, 13.0, REGULAR, muted(), Align::Left);
        out.list = r;
    } else {
        let n = v.devices.len() as f32;
        let content = n * ROW_H + (n - 1.0) * ROW_GAP;
        let panel_h = (content + 16.0).min(LIST_MAX);
        let list = Rect::new(RIGHT_X, list_top, right_w, panel_h);
        panel(&p, list, 16.0);
        let area = list.inset(8.0);
        out.max_scroll = (content - area.h).max(0.0);
        let scroll = v.scroll.clamp(0.0, out.max_scroll);
        out.list = list;
        p.clip(area);
        for (i, d) in v.devices.iter().enumerate() {
            let row = Rect::new(area.x, area.y + i as f32 * (ROW_H + ROW_GAP) - scroll, area.w, ROW_H);
            if row.y + row.h < area.y || row.y > area.y + area.h {
                continue;
            }
            let hit = Hit::Remove(d.slot.clone());
            let x_rect = Rect::new(row.x + row.w - 10.0 - 24.0, row.y + (ROW_H - 24.0) / 2.0, 24.0, 24.0);
            p.fill_rr(row, 11.0, alpha(WHITE, 0.04));
            let gw = 15.0;
            let gh = gw * 40.0 / 22.0;
            let gcx = row.x + 10.0 + 11.0;
            let gwidth = if d.tablet { gw * 1.45 } else { gw };
            phone_glyph(&p, gcx - gwidth / 2.0, row.y + (ROW_H - gh) / 2.0, gw, d.online, d.tablet);
            let tx = row.x + 10.0 + 22.0 + 10.0;
            let tw = x_rect.x - 6.0 - tx;
            let name = if d.name.is_empty() { w.phone } else { &d.name };
            let (n_h, s_h) = (p.gfx.text(name, 13.0, SEMIBOLD, tw, Align::Left).h, p.gfx.text("X", 11.0, REGULAR, 50.0, Align::Left).h);
            let ty = row.y + (ROW_H - (n_h + 1.0 + s_h)) / 2.0;
            p.text(name, tx, ty, tw, 13.0, SEMIBOLD, INK, Align::Left);
            let (second, color) = if d.online {
                (w.connected_now.to_string(), GOOD)
            } else {
                (fill(w.added, &[&short_date(v.date_locale, d.added)]), muted())
            };
            p.text(&second, tx, ty + n_h + 1.0, tw, 11.0, REGULAR, color, Align::Left);
            let hot = hovered(&hit);
            let c = (x_rect.x + 12.0, x_rect.y + 12.0);
            p.circle(c.0, c.1, 10.0, alpha(WHITE, if hot { 0.18 } else { 0.08 }));
            icon_cross(&p, c.0, c.1, if hot { INK } else { muted() });
            // Rows scrolled partly out of the panel are not clickable there.
            let visible = Rect::new(x_rect.x, x_rect.y.max(area.y), x_rect.w, (x_rect.y + x_rect.h).min(area.y + area.h) - x_rect.y.max(area.y));
            if visible.h > 0.0 {
                out.hits.push((visible, hit));
            }
        }
        p.unclip();
        if out.max_scroll > 0.0 {
            let track = area.h;
            let bar_h = (track * area.h / content).max(24.0);
            let bar_y = area.y + (track - bar_h) * scroll / out.max_scroll;
            p.fill_rr(Rect::new(list.x + list.w - 5.0, bar_y, 2.5, bar_h), 1.25, alpha(WHITE, 0.25));
        }
    }

    // Footer: Open at login, and how far the phones can reach
    let label_h = p.gfx.text(w.open_at_login, 12.0, REGULAR, 300.0, Align::Left).h;
    let label_w = p.gfx.measure(w.open_at_login, 12.0, REGULAR);
    p.text(w.open_at_login, PAD, FOOTER_Y + (26.0 - label_h) / 2.0, label_w + 4.0, 12.0, REGULAR, INK, Align::Left);
    let toggle = Rect::new(PAD + label_w + 12.0, FOOTER_Y + 3.0, 40.0, 20.0);
    let hot = hovered(&Hit::OpenAtLogin);
    if v.autostart {
        p.fill_rr(toggle, 10.0, if hot { rgb(1.0, 0.63, 0.36) } else { ACCENT });
    } else {
        p.fill_rr(toggle, 10.0, alpha(WHITE, if hot { 0.34 } else { 0.26 }));
    }
    let knob_x = if v.autostart { toggle.x + toggle.w - 10.0 - 1.5 } else { toggle.x + 10.0 + 1.5 };
    p.glow(Rect::new(knob_x - 8.0, toggle.y + 2.0, 16.0, 16.0), 8.0, alpha(BLACK, 0.3), 3.0, 1.0);
    p.circle(knob_x, toggle.y + 10.0, 8.0, rgb(0.97, 0.97, 0.97));
    out.hits.push((Rect::new(PAD, FOOTER_Y, toggle.x + toggle.w - PAD, 26.0), Hit::OpenAtLogin));

    let none = v.devices.is_empty() || !v.away_enabled;
    let away = if !v.away_enabled { w.away_off } else if none { w.away_later } else { w.away };
    let away_w = p.gfx.measure(away, 11.0, MEDIUM);
    let cap_w = (10.0 + 14.0 + 6.0 + away_w + 10.0).min(WIDTH - 2.0 * PAD - toggle.x - toggle.w - 20.0 + PAD);
    let cap = Rect::new(WIDTH - PAD - cap_w, FOOTER_Y + 1.0, cap_w, 24.0);
    p.fill_rr(cap, 12.0, alpha(WHITE, 0.06));
    let ink = if none { muted() } else { alpha(INK, 0.8) };
    icon_network(&p, cap.x + 10.0 + 6.0, cap.y + 12.0, ink, none);
    let ah = p.gfx.text(away, 11.0, MEDIUM, 300.0, Align::Left).h;
    p.text(away, cap.x + 10.0 + 14.0 + 6.0, cap.y + (24.0 - ah) / 2.0, cap.w - 10.0 - 14.0 - 6.0 - 10.0, 11.0, MEDIUM, ink, Align::Left);
    out
}

/// Whole-pixel modules keep the code crisp at any scale. The page opens Lidlink, or gets it first, from the phone's own camera;
/// the link with its key sits after the #, which never leaves the phone (`Pairing.scanURL` in the apps).
fn draw_qr(p: &P, v: &View, area: Rect) {
    let Ok(code) = qrcode::QrCode::new(format!("https://agentmesh.uk/lidlink/pair/#{}", v.pair_url).as_bytes()) else { return };
    let n = code.width();
    let colors = code.to_colors();
    let s = v.scale;
    let cell = ((area.w * s) / n as f32).floor().max(1.0);
    let total = cell * n as f32;
    let ox = (area.x * s + ((area.w * s) - total) / 2.0).round();
    let oy = (area.y * s + ((area.h * s) - total) / 2.0).round();
    unsafe { p.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED) };
    if let Some(b) = p.brush(BLACK) {
        for y in 0..n {
            // One rectangle per horizontal run of dark modules.
            let mut x = 0;
            while x < n {
                if colors[y * n + x] == qrcode::Color::Dark {
                    let start = x;
                    while x < n && colors[y * n + x] == qrcode::Color::Dark {
                        x += 1;
                    }
                    let r = D2D_RECT_F {
                        left: (ox + start as f32 * cell) / s,
                        top: (oy + y as f32 * cell) / s,
                        right: (ox + x as f32 * cell) / s,
                        bottom: (oy + (y + 1) as f32 * cell) / s,
                    };
                    unsafe { p.rt.FillRectangle(&r, &b) };
                } else {
                    x += 1;
                }
            }
        }
    }
    unsafe { p.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
}
