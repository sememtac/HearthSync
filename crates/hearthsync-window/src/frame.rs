//! The window's frame, painted once per size and scale: what the old window's stylesheet drew around the contents.
//! Below them: the leather body with its grain, the title strip, header band and footer. Above them, as before:
//! the bronze rim with its inner shadow, and the hearthstone portrait with its sync badge.

use iced::widget::image;
use iced::{Rectangle, Size};
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LinearGradient, Mask, Paint, PathBuilder, Pattern, Pixmap, PixmapPaint,
    Point, RadialGradient, Rect, Shader, SpreadMode, Transform,
};

/// The title strip's height, its 2px bottom border included.
pub const TITLE: f32 = 26.0;
/// The header band under it.
pub const HEADBAND: f32 = 46.0;
/// The footer's height: its 2px top border, 8px, a button (a 14px line, 7px of padding, its border), 10px.
pub fn footer() -> f32 {
    crate::theme::px(2.0) + 8.0 + 14.0 * 1.4 + 7.0 + 2.0 * crate::theme::px(1.0) + 10.0
}
const RIM: f32 = 3.0;
/// How far in the rim's inner shadow (18px blur) can be seen.
const REACH: f32 = 26.0;
/// The portrait's corner, its shadow and the badge included.
const CORNER: (f32, f32) = (92.0, 84.0);
/// The portrait: its circle's centre and radius, border included.
pub const PORTRAIT: (f32, f32, f32) = (36.0, 36.0, 33.0);

pub struct Frame {
    /// The window size it was painted for.
    pub size: Size,
    pub scale: f32,
    /// Behind the contents: the title strip and header band, the body, the footer.
    pub base: Vec<Piece>,
    /// Above the contents: the portrait's corner (first), then the rim in strips along the edges.
    pub top: Vec<Piece>,
    /// The portrait's corner under the mouse: its ring gold, the badge still above it.
    pub corner_hover: Option<Piece>,
}

/// Where a piece goes in a window of another size than the frame was painted for (while the next frame is being
/// painted): it keeps to its edge and stretches along it, so the bands keep their height and the rim stays whole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    Corner,
    Top,
    Bottom,
    Left,
    Right,
    Fill,
}

#[derive(Clone, Debug)]
pub struct Piece {
    pub image: image::Handle,
    /// Its place in the window it was painted for.
    pub rect: Rectangle,
    pub fit: Fit,
}

/// The same window size, give or take the rounding between the two ways iced reports it (a window event's size
/// and the layout's differ in their last digits).
pub fn same_size(a: Size, b: Size) -> bool {
    (a.width - b.width).abs() < 0.01 && (a.height - b.height).abs() < 0.01
}

impl Piece {
    /// Its place in a window `window` large, the frame having been painted for `painted`.
    pub fn place(&self, painted: Size, window: Size) -> Rectangle {
        let r = self.rect;
        if same_size(painted, window) {
            return r;
        }
        // How far it stops short of the right and bottom edges, kept as it stretches.
        let (right, bottom) = (painted.width - (r.x + r.width), painted.height - (r.y + r.height));
        let wide = |r: Rectangle| Rectangle { width: (window.width - r.x - right).max(0.0), ..r };
        let tall = |r: Rectangle| Rectangle { height: (window.height - r.y - bottom).max(0.0), ..r };
        match self.fit {
            Fit::Corner => r,
            Fit::Top => wide(r),
            Fit::Bottom => Rectangle { y: window.height - bottom - r.height, ..wide(r) },
            Fit::Left => tall(r),
            Fit::Right => Rectangle { x: window.width - right - r.width, ..tall(r) },
            Fit::Fill => tall(wide(r)),
        }
    }
}

pub fn paint(size: Size, scale: f32) -> Frame {
    let mut base = Canvas::new(size, scale);
    base.body();
    let mut top = Canvas::new(size, scale);
    top.rim();
    let mut hover = Canvas { pixmap: top.pixmap.clone(), ..top };
    top.portrait(false);
    hover.portrait(true);
    let (w, h) = (size.width, size.height);
    // The title strip and header band with the band's shadow; the footer with the black line above it.
    let (head, foot) = (TITLE + HEADBAND + 12.0, footer() + 1.0);
    let bands = [(0.0, 0.0, w, head, Fit::Top), (0.0, head, w, h - head - foot, Fit::Fill), (0.0, h - foot, w, foot, Fit::Bottom)];
    let strips = [
        (0.0, 0.0, CORNER.0, CORNER.1, Fit::Corner),
        (CORNER.0, 0.0, w - CORNER.0, REACH, Fit::Top),
        (0.0, CORNER.1, REACH, h - CORNER.1 - REACH, Fit::Left),
        (w - REACH, REACH, REACH, h - 2.0 * REACH, Fit::Right),
        (0.0, h - REACH, w, REACH, Fit::Bottom),
    ];
    let cut = |canvas: &Canvas, (x, y, pw, ph, fit): (f32, f32, f32, f32, Fit)| {
        canvas.handle(Some((x, y, pw, ph))).map(|(image, rect)| Piece { image, rect, fit })
    };
    Frame {
        size,
        scale,
        base: bands.into_iter().filter_map(|b| cut(&base, b)).collect(),
        top: strips.into_iter().filter_map(|s| cut(&top, s)).collect(),
        corner_hover: cut(&hover, strips[0]),
    }
}

const GRAIN: &[u8] = include_bytes!("../assets/img/grain.png");
const HEARTH: &[u8] = include_bytes!("../assets/img/hearth.png");
const BADGE: &[u8] = include_bytes!("../assets/img/sync-badge.png");

fn color(hex: u32, a: f32) -> Color {
    Color::from_rgba8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, (a * 255.0).round() as u8)
}

/// The normal distribution's cumulative function: how much of a blur lies on one side of an edge.
fn phi(x: f32) -> f32 {
    // Abramowitz and Stegun 7.1.26.
    let z = x.abs() / std::f32::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = ((((1.061_405_4 * t - 1.453_152) * t + 1.421_413_8) * t - 0.284_496_74) * t + 0.254_829_6) * t;
    let erf = 1.0 - poly * (-z * z).exp();
    0.5 * (1.0 + if x < 0.0 { -erf } else { erf })
}

/// Paints in logical pixels onto a pixmap of the window's physical size.
struct Canvas {
    pixmap: Pixmap,
    s: f32,
    w: f32,
    h: f32,
}

impl Canvas {
    fn new(size: Size, s: f32) -> Self {
        let pw = (size.width * s).round().max(1.0) as u32;
        let ph = (size.height * s).round().max(1.0) as u32;
        Canvas { pixmap: Pixmap::new(pw, ph).expect("frame pixmap"), s, w: size.width, h: size.height }
    }

    /// A logical rectangle on the pixel grid (CSS snaps borders the same way).
    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Option<Rect> {
        let s = self.s;
        Rect::from_ltrb((x * s).round(), (y * s).round(), ((x + w) * s).round(), ((y + h) * s).round())
    }

    fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, shader: Shader) {
        if let Some(rect) = self.rect(x, y, w, h) {
            let paint = Paint { shader, anti_alias: false, ..Paint::default() };
            self.pixmap.fill_rect(rect, &paint, Transform::identity(), None);
        }
    }

    fn solid(&mut self, x: f32, y: f32, w: f32, h: f32, c: Color) {
        self.fill(x, y, w, h, Shader::SolidColor(c));
    }

    /// A top-to-bottom gradient over the rectangle.
    fn vgrad(&mut self, x: f32, y: f32, w: f32, h: f32, top: u32, bottom: u32) {
        let s = self.s;
        let stops = vec![GradientStop::new(0.0, color(top, 1.0)), GradientStop::new(1.0, color(bottom, 1.0))];
        if let Some(shader) =
            LinearGradient::new(Point::from_xy(0.0, y * s), Point::from_xy(0.0, (y + h) * s), stops, SpreadMode::Pad, Transform::identity())
        {
            self.fill(x, y, w, h, shader);
        }
    }

    /// The grain texture tiled over the rectangle from `origin` (a CSS background's top left).
    fn grain(&mut self, x: f32, y: f32, w: f32, h: f32, origin: (f32, f32)) {
        let Ok(grain) = Pixmap::decode_png(GRAIN) else { return };
        let ts = Transform::from_scale(self.s, self.s).pre_translate(origin.0, origin.1);
        let shader = Pattern::new(grain.as_ref(), SpreadMode::Repeat, FilterQuality::Bilinear, 1.0, ts);
        self.fill(x, y, w, h, shader);
    }

    /// Lays `alpha(x, y)` (logical) of `c` over a logical area, pixel by pixel: CSS's blurred shadows.
    fn shade(&mut self, area: (f32, f32, f32, f32), c: (u8, u8, u8), alpha: impl Fn(f32, f32) -> f32) {
        let s = self.s;
        let (pw, ph) = (self.pixmap.width() as i64, self.pixmap.height() as i64);
        let x0 = ((area.0 * s).floor() as i64).clamp(0, pw);
        let y0 = ((area.1 * s).floor() as i64).clamp(0, ph);
        let x1 = (((area.0 + area.2) * s).ceil() as i64).clamp(0, pw);
        let y1 = (((area.1 + area.3) * s).ceil() as i64).clamp(0, ph);
        let pixels = self.pixmap.pixels_mut();
        for py in y0..y1 {
            let ly = (py as f32 + 0.5) / s;
            for px in x0..x1 {
                let a = alpha((px as f32 + 0.5) / s, ly).clamp(0.0, 1.0);
                if a <= 0.0 {
                    continue;
                }
                let dst = &mut pixels[(py * pw + px) as usize];
                let keep = 1.0 - a;
                let mix = |src: u8, d: u8| (src as f32 * a + d as f32 * keep).round() as u8;
                *dst = tiny_skia::PremultipliedColorU8::from_rgba(
                    mix(c.0, dst.red()),
                    mix(c.1, dst.green()),
                    mix(c.2, dst.blue()),
                    (255.0 * a + dst.alpha() as f32 * keep).round() as u8,
                )
                .unwrap_or(*dst);
            }
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, shader: Shader) {
        let s = self.s;
        if let Some(path) = PathBuilder::from_circle(cx * s, cy * s, r * s) {
            let paint = Paint { shader, anti_alias: true, ..Paint::default() };
            self.pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    /// A ring between two radii.
    fn ring(&mut self, cx: f32, cy: f32, inner: f32, outer: f32, c: Color) {
        let s = self.s;
        let mut pb = PathBuilder::new();
        pb.push_circle(cx * s, cy * s, outer * s);
        pb.push_circle(cx * s, cy * s, inner * s);
        if let Some(path) = pb.finish() {
            let paint = Paint { shader: Shader::SolidColor(c), anti_alias: true, ..Paint::default() };
            self.pixmap.fill_path(&path, &paint, FillRule::EvenOdd, Transform::identity(), None);
        }
    }

    /// A band `width` wide, `inset` in from the window's edge.
    fn band(&mut self, inset: f32, width: f32, c: Color) {
        let (Some(outer), Some(inner)) = (
            self.rect(inset, inset, self.w - 2.0 * inset, self.h - 2.0 * inset),
            self.rect(inset + width, inset + width, self.w - 2.0 * (inset + width), self.h - 2.0 * (inset + width)),
        ) else {
            return;
        };
        let mut pb = PathBuilder::new();
        pb.push_rect(outer);
        pb.push_rect(inner);
        if let Some(path) = pb.finish() {
            let paint = Paint { shader: Shader::SolidColor(c), anti_alias: false, ..Paint::default() };
            self.pixmap.fill_path(&path, &paint, FillRule::EvenOdd, Transform::identity(), None);
        }
    }

    /// An image in a logical square, clipped to the circle inside it.
    fn round_image(&mut self, png: &[u8], x: f32, y: f32, size: f32) {
        let s = self.s;
        let Ok(image) = Pixmap::decode_png(png) else { return };
        let mut mask = Mask::new(self.pixmap.width(), self.pixmap.height()).expect("mask");
        if let Some(path) = PathBuilder::from_circle((x + size / 2.0) * s, (y + size / 2.0) * s, size / 2.0 * s) {
            mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
        }
        let k = size * s / image.width() as f32;
        let ts = Transform::from_row(k, 0.0, 0.0, k, x * s, y * s);
        let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..PixmapPaint::default() };
        self.pixmap.draw_pixmap(0, 0, image.as_ref(), &paint, ts, Some(&mask));
    }

    /// The leather body (a radial gradient under the grain), then the title strip, header band and footer.
    fn body(&mut self) {
        let (w, h, s) = (self.w, self.h, self.s);
        // radial-gradient(ellipse at 55% 45%, ...): an ellipse reaching the farthest corner.
        let (cx, cy) = (0.55 * w, 0.45 * h);
        let (rx, ry) = (std::f32::consts::SQRT_2 * cx.max(w - cx), std::f32::consts::SQRT_2 * cy.max(h - cy));
        let stops = vec![
            GradientStop::new(0.0, color(0x231711, 1.0)),
            GradientStop::new(0.55, color(0x160e0a, 1.0)),
            GradientStop::new(1.0, color(0x0a0604, 1.0)),
        ];
        let ts = Transform::from_row(rx * s, 0.0, 0.0, ry * s, cx * s, cy * s);
        if let Some(shader) = RadialGradient::new(Point::zero(), Point::zero(), 1.0, stops, SpreadMode::Pad, ts) {
            self.fill(0.0, 0.0, w, h, shader);
        }
        self.grain(0.0, 0.0, w, h, (0.0, 0.0));

        // The header band's shadow on the body (0 3px 6px rgba(0,0,0,.6)), and its 1px black line.
        let band = (TITLE, TITLE + HEADBAND);
        self.shade((0.0, band.1, w, 12.0), (0, 0, 0), |_, y| 0.6 * (phi((band.1 + 3.0 - y) / 3.0) - phi((band.0 + 3.0 - y) / 3.0)));
        self.solid(0.0, band.1, w, 1.0, color(0x000000, 1.0));
        // Title strip.
        self.vgrad(0.0, 0.0, w, TITLE - 2.0, 0x2b170d, 0x1c0d06);
        self.solid(0.0, TITLE - 2.0, w, 2.0, color(0x68421b, 1.0));
        // Header band.
        self.vgrad(0.0, TITLE, w, HEADBAND - 2.0, 0x2a221e, 0x1c1613);
        self.grain(0.0, TITLE, w, HEADBAND - 2.0, (0.0, TITLE));
        self.solid(0.0, band.1 - 2.0, w, 2.0, color(0x56402a, 1.0));
        // The title strip's own 1px black line falls on the header band.
        self.solid(0.0, TITLE, w, 1.0, color(0x000000, 1.0));
        // Footer, with its 1px black line above.
        let footer = footer();
        let top = h - footer;
        self.solid(0.0, top - 1.0, w, 1.0, color(0x000000, 1.0));
        self.solid(0.0, top, w, 2.0, color(0x56402a, 1.0));
        self.vgrad(0.0, top + 2.0, w, footer - 2.0, 0x221a16, 0x15100d);
        self.grain(0.0, top + 2.0, w, footer - 2.0, (0.0, top + 2.0));
    }

    /// The bronze rim around the whole window: a 3px border, a 1px brown and a 1px black line inside it, and an
    /// inner shadow (inset 0 0 18px rgba(0,0,0,.8)).
    fn rim(&mut self) {
        let (w, h) = (self.w, self.h);
        // The 3px border is snapped to whole physical pixels, like the other borders; the lines inside are shadows.
        let rim = crate::theme::px(RIM);
        let (x0, y0, x1, y1) = (rim, rim, w - rim, h - rim);
        let sigma = 9.0;
        // How much of the blurred window-sized hole is inside, per column and row (the blur separates).
        let inside = move |v: f32, lo: f32, hi: f32| phi((v - lo) / sigma) - phi((v - hi) / sigma);
        let glow = move |x: f32, y: f32| {
            if x < x0 || x > x1 || y < y0 || y > y1 {
                return 0.0;
            }
            0.8 * (1.0 - inside(x, x0, x1) * inside(y, y0, y1))
        };
        // Only near the edges: the strips the top layer keeps.
        for area in [(0.0, 0.0, w, REACH), (0.0, h - REACH, w, REACH), (0.0, REACH, REACH, h - 2.0 * REACH), (w - REACH, REACH, REACH, h - 2.0 * REACH)] {
            self.shade(area, (0, 0, 0), glow);
        }
        self.band(rim, 2.0, color(0x000000, 1.0));
        self.band(rim, 1.0, color(0x2c1c0d, 1.0));
        self.band(0.0, rim, color(0x6a4824, 1.0));
    }

    /// The hearthstone in its bronze ring over the top-left corner, and the sync badge on the ring.
    fn portrait(&mut self, hover: bool) {
        let (cx, cy, r) = PORTRAIT;
        // 2px 3px 6px rgba(0,0,0,.8), then the 2px black ring (0 0 0 2px #000).
        self.shade((cx - r - 8.0, cy - r - 8.0, 2.0 * r + 20.0, 2.0 * r + 20.0), (0, 0, 0), |x, y| {
            0.8 * phi((r - ((x - cx - 2.0).powi(2) + (y - cy - 3.0).powi(2)).sqrt()) / 3.0)
        });
        self.circle(cx, cy, r + 2.0, Shader::SolidColor(color(0x000000, 1.0)));
        // radial-gradient(circle, #3a2a1a 0%, #120b06 70%), out to the 60px box's farthest corner.
        let s = self.s;
        let reach = 30.0 * std::f32::consts::SQRT_2;
        let stops = vec![GradientStop::new(0.0, color(0x3a2a1a, 1.0)), GradientStop::new(0.7, color(0x120b06, 1.0))];
        if let Some(shader) = RadialGradient::new(Point::from_xy(cx * s, cy * s), Point::from_xy(cx * s, cy * s), reach * s, stops, SpreadMode::Pad, Transform::identity()) {
            self.circle(cx, cy, r, shader);
        }
        // Inside the ring: inset 0 0 10px #000, then inset 0 0 0 2px #2a1a0c.
        let inner = r - 3.0;
        self.shade((cx - inner, cy - inner, 2.0 * inner, 2.0 * inner), (0, 0, 0), |x, y| {
            let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            if d > inner { 0.0 } else { 1.0 - phi((inner - d) / 5.0) }
        });
        self.ring(cx, cy, inner - 2.0, inner, color(0x2a1a0c, 1.0));
        self.round_image(HEARTH, cx - inner, cy - inner, 2.0 * inner);
        // Bronze, gold under the mouse (.portrait:hover).
        self.ring(cx, cy, inner, r, if hover { color(0xffd100, 1.0) } else { color(0x8a6238, 1.0) });

        // The badge: 1px 2px 4px rgba(0,0,0,.9), the 1px black ring, the image.
        let (bx, by, br) = (49.0 + 14.0, 47.0 + 14.0, 14.0);
        self.shade((bx - br - 4.0, by - br - 4.0, 2.0 * br + 12.0, 2.0 * br + 12.0), (0, 0, 0), |x, y| {
            0.9 * phi((br - ((x - bx - 1.0).powi(2) + (y - by - 2.0).powi(2)).sqrt()) / 2.0)
        });
        self.circle(bx, by, br + 1.0, Shader::SolidColor(color(0x000000, 1.0)));
        self.round_image(BADGE, bx - br, by - br, 2.0 * br);
    }

    /// The pixmap, or a logical part of it, as an image for iced (which takes straight, not premultiplied, alpha),
    /// with the logical rectangle it covers exactly.
    fn handle(&self, part: Option<(f32, f32, f32, f32)>) -> Option<(image::Handle, Rectangle)> {
        let s = self.s;
        let (pw, ph) = (self.pixmap.width(), self.pixmap.height());
        let (x0, y0, x1, y1) = match part {
            None => (0, 0, pw, ph),
            Some((x, y, w, h)) => (
                ((x * s).round() as u32).min(pw),
                ((y * s).round() as u32).min(ph),
                (((x + w) * s).round() as u32).min(pw),
                (((y + h) * s).round() as u32).min(ph),
            ),
        };
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let pixels = self.pixmap.pixels();
        let mut rgba = Vec::with_capacity(((x1 - x0) * (y1 - y0) * 4) as usize);
        for py in y0..y1 {
            for px in x0..x1 {
                let c = pixels[(py * pw + px) as usize].demultiply();
                rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
            }
        }
        let bounds = Rectangle { x: x0 as f32 / s, y: y0 as f32 / s, width: (x1 - x0) as f32 / s, height: (y1 - y0) as f32 / s };
        Some((image::Handle::from_rgba(x1 - x0, y1 - y0, rgba), bounds))
    }
}
