//! The window's look, modelled on WoW Forever's own panels: bronze rim, title strip, header band, dark leather
//! body, steel buttons with gold text, brown list bars. Every value comes from the stylesheet of the window this
//! one replaces; Marcellus (OFL) stands in for Friz Quadrata.

use crate::Message;
use crate::widgets::{MinWidth, Ringed, Shadowed};
use iced::widget::{button, container, rich_text, row, space, span, stack, text_input, tooltip};
use iced::{Background, Border, Color, Degrees, Element, Font, Length, Padding, Shadow, gradient};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// The window's scale factor (f32 bits), for borders a whole number of physical pixels wide.
static SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000);

pub fn set_scale(scale: f32) {
    SCALE.store(scale.to_bits(), Ordering::Relaxed);
}

/// A CSS border width as the old window drew it: a whole number of physical pixels, at least one. (At 150% a 1px
/// border is one physical pixel, two thirds of a logical one; box-shadow rings aren't snapped like this.)
pub fn px(css: f32) -> f32 {
    let s = f32::from_bits(SCALE.load(Ordering::Relaxed));
    (css * s).floor().max(1.0) / s
}

/// A stylesheet's padding inside its `border` px border (iced draws a border inside the padding; CSS outside it).
pub fn pad(top: f32, right: f32, bottom: f32, left: f32, border: f32) -> Padding {
    let b = px(border);
    Padding { top: top + b, right: right + b, bottom: bottom + b, left: left + b }
}

pub const MARCELLUS: Font = Font::with_name("Marcellus");
/// Marcellus' titling 1 reads as I ("IO min ago"): digits come from Palatino. Linux has neither Palatino nor the
/// Windows fonts: DejaVu and Liberation (Arial's metrics), which most distributions install, stand in, or Noto where
/// they're missing (Omarchy).
#[cfg(target_os = "macos")]
pub fn digits() -> Font {
    Font::with_name("Palatino")
}
#[cfg(target_os = "windows")]
pub fn digits() -> Font {
    Font::with_name("Palatino Linotype")
}
#[cfg(target_os = "linux")]
pub fn digits() -> Font {
    LINUX_FONTS.digits
}
#[cfg(target_os = "macos")]
pub fn mono() -> Font {
    Font::with_name("Menlo")
}
#[cfg(target_os = "windows")]
pub fn mono() -> Font {
    Font::with_name("Consolas")
}
#[cfg(target_os = "linux")]
pub fn mono() -> Font {
    LINUX_FONTS.mono
}
#[cfg(not(target_os = "linux"))]
pub fn arial() -> Font {
    Font::with_name("Arial")
}
#[cfg(target_os = "linux")]
pub fn arial() -> Font {
    LINUX_FONTS.arial
}
pub fn arial_bold() -> Font {
    Font { weight: iced::font::Weight::Bold, ..arial() }
}

/// Linux: the stand-ins, each the first of its families installed (as iced's text system finds them), else the first.
#[cfg(target_os = "linux")]
struct LinuxFonts {
    digits: Font,
    mono: Font,
    arial: Font,
}

#[cfg(target_os = "linux")]
static LINUX_FONTS: std::sync::LazyLock<LinuxFonts> = std::sync::LazyLock::new(|| {
    let installed: std::collections::HashSet<String> = iced::advanced::graphics::text::font_system()
        .write()
        .map(|mut fonts| fonts.raw().db().faces().flat_map(|face| face.families.iter().map(|(name, _)| name.clone())).collect())
        .unwrap_or_default();
    let first = |families: &[&'static str]| Font::with_name(families.iter().copied().find(|f| installed.contains(*f)).unwrap_or(families[0]));
    LinuxFonts {
        digits: first(&["DejaVu Serif", "Noto Serif"]),
        mono: first(&["DejaVu Sans Mono", "Noto Sans Mono"]),
        arial: first(&["Liberation Sans", "Noto Sans"]),
    }
});

/// Linux: chooses the stand-ins before the window draws, while the text system is free.
#[cfg(target_os = "linux")]
pub fn choose_fonts() {
    std::sync::LazyLock::force(&LINUX_FONTS);
}

pub const GOLD: Color = rgb(0xffd100);
pub const WHITE: Color = rgb(0xffffff);
pub const MUTED: Color = rgb(0xa8a8a8);
pub const GREEN: Color = rgb(0x1eff00);
pub const ERROR: Color = rgb(0xff2020);
pub const DANGER: Color = rgb(0xff6b57);
pub const BLACK: Color = rgb(0x000000);
pub const BRONZE: Color = rgb(0x8a6238);
pub const BRONZE_DARK: Color = rgb(0x56402a);
pub const RIM: Color = rgb(0x6a4824);
pub const BODY: Color = rgb(0x140d09);
/// The fold signs' gold.
pub const SIGN: Color = rgb(0xffc300);

pub const fn rgb(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const fn rgba(hex: u32, a: f32) -> Color {
    Color { a, ..rgb(hex) }
}

/// `c` faded as by CSS `opacity` (a switched-off client's settings).
pub fn faded(c: Color, dim: bool) -> Color {
    if dim { Color { a: c.a * 0.4, ..c } } else { c }
}

/// A top-to-bottom gradient.
pub fn linear(stops: &[(f32, Color)]) -> Background {
    let mut g = gradient::Linear::new(Degrees(180.0));
    for (offset, color) in stops {
        g = g.add_stop(*offset, *color);
    }
    Background::Gradient(g.into())
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: 1.0 }
}

/// How a piece of text is set: size, colour (None: the colour of what holds it, as a button's label changes
/// with hover), font, centred lines.
#[derive(Clone, Copy)]
pub struct Look {
    pub size: f32,
    pub color: Option<Color>,
    pub font: Font,
    pub centered: bool,
    pub underline: bool,
    /// Line height, times the size: 1.4 like the stylesheet's body text; 1 for the fold signs.
    pub line_height: f32,
}

impl Look {
    pub const fn new(size: f32, color: Color) -> Self {
        Look { size, color: Some(color), font: MARCELLUS, centered: false, underline: false, line_height: 1.4 }
    }

    /// Takes the colour of the button or link that holds it.
    pub const fn inherit(size: f32) -> Self {
        Look { size, color: None, font: MARCELLUS, centered: false, underline: false, line_height: 1.4 }
    }

    pub const fn font(self, font: Font) -> Self {
        Look { font, ..self }
    }

    pub const fn centered(self) -> Self {
        Look { centered: true, ..self }
    }

    pub const fn underline(self) -> Self {
        Look { underline: true, ..self }
    }

    pub const fn line_height(self, line_height: f32) -> Self {
        Look { line_height, ..self }
    }
}

/// Runs of digits and of everything else. A digit run touching other characters ("(117") gets an invisible
/// word joiner: cosmic-text shapes a plain-ASCII word in one go, in its first character's font, which would
/// leave those digits in Marcellus.
pub fn digit_runs(s: &str) -> Vec<(String, bool)> {
    let mut runs: Vec<(String, bool)> = Vec::new();
    for ch in s.chars() {
        let digit = ch.is_ascii_digit();
        match runs.last_mut() {
            Some((run, d)) if *d == digit => run.push(ch),
            _ => runs.push((ch.to_string(), digit)),
        }
    }
    let touches = |run: Option<&(String, bool)>, last: bool| {
        run.and_then(|(r, _)| if last { r.chars().last() } else { r.chars().next() }).is_some_and(|c| !c.is_whitespace())
    };
    for i in 0..runs.len() {
        let joined = runs[i].1 && ((i > 0 && touches(runs.get(i - 1), true)) || touches(runs.get(i + 1), false));
        if joined {
            runs[i].0.insert(0, WORD_JOINER);
        }
    }
    runs
}

const WORD_JOINER: char = '\u{2060}';

/// Text with the window's 1px black drop shadow, digits in Palatino.
pub fn text<'a>(s: impl AsRef<str>, look: Look) -> Element<'a, Message> {
    let spans: Vec<_> = digit_runs(s.as_ref())
        .into_iter()
        .map(|(run, is_digits)| {
            let font = if is_digits && look.font == MARCELLUS { digits() } else { look.font };
            span::<(), Font>(run).font(font).size(look.size).underline(look.underline)
        })
        .collect();
    let t = rich_text(spans).line_height(look.line_height);
    Shadowed::new(if look.centered { t.center() } else { t }, look.color).into()
}

/// One piece of text per row (instead of joining them with dots); empty pieces are left out.
pub fn rows<'a>(lines: &[String], look: Look) -> Element<'a, Message> {
    iced::widget::Column::with_children(lines.iter().filter(|l| !l.is_empty()).map(|l| text(l, look))).into()
}

/// The 1px black ring around frames and buttons (CSS `box-shadow: 0 0 0 1px #000`), outside them.
pub fn ring<'a>(content: impl Into<Element<'a, Message>>, radius: f32) -> Element<'a, Message> {
    Ringed::new(content, radius).into()
}

/// The ring, and around it the gold glow of the chosen storage tile or picked status card when `glow`.
pub fn ring_glowing<'a>(content: impl Into<Element<'a, Message>>, radius: f32, glow: bool) -> Element<'a, Message> {
    Ringed::new(content, radius).glow(glow).into()
}

/// A hover hint, as the old window's `title` attributes gave.
pub fn tip<'a>(content: impl Into<Element<'a, Message>>, hint: impl AsRef<str>) -> Element<'a, Message> {
    let hint = hint.as_ref();
    if hint.is_empty() {
        return content.into();
    }
    let label = container(iced::widget::text(hint.to_string()).size(12).color(rgb(0x1a1a1a)))
        .padding(Padding { top: 2.0, right: 6.0, bottom: 3.0, left: 6.0 })
        .style(|_| container::Style {
            background: Some(Background::Color(WHITE)),
            border: Border { color: rgb(0x767676), width: px(1.0), radius: 0.0.into() },
            ..Default::default()
        });
    tooltip(content, label, tooltip::Position::Bottom).gap(4).delay(Duration::from_millis(600)).snap_within_viewport(true).into()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Size {
    /// The card buttons: 12px, tight.
    Small,
    Regular,
}

/// The steel button (WoW's Filter button): gold text, white on hover; `danger` ones (deleting files) in red.
/// No `on_press`: shown disabled.
pub fn wow_button<'a>(label: &str, size: Size, danger: bool, on_press: Option<Message>) -> Element<'a, Message> {
    wow_button_width(label, size, danger, on_press, None)
}

pub fn wow_button_width<'a>(
    label: &str,
    size: Size,
    danger: bool,
    on_press: Option<Message>,
    width: Option<f32>,
) -> Element<'a, Message> {
    let small = size == Size::Small;
    let (font, padding) = if small { (12.0, pad(1.0, 10.0, 2.0, 10.0, 1.0)) } else { (14.0, pad(3.0, 14.0, 4.0, 14.0, 1.0)) };
    // The face's height, for the 1px top highlight and the shaded bottom edge.
    let height = font * 1.4 + padding.top + padding.bottom;
    // Regular buttons are at least 100px wide, as in the stylesheet; small ones fit their label.
    let content: Element<'a, Message> = match (width, small) {
        (Some(_), _) => container(text(label, Look::inherit(font))).center_x(Length::Fill).into(),
        (None, false) => MinWidth::new(text(label, Look::inherit(font)), 100.0 - padding.left - padding.right).into(),
        (None, true) => text(label, Look::inherit(font)),
    };
    let mut b = button(content).padding(padding).style(move |_, status| steel(status, height, danger));
    if let Some(w) = width {
        b = b.width(w);
    }
    if let Some(message) = on_press {
        b = b.on_press(message);
    }
    ring(b, 4.0)
}

/// A steel button's face for a state.
pub fn steel(status: button::Status, height: f32, danger: bool) -> button::Style {
    let face = |c: [u32; 4], top_light: f32| {
        let c = c.map(rgb);
        let edge = 1.0 / height;
        linear(&[
            (0.0, mix(c[0], WHITE, top_light)),
            (edge, c[0]),
            (0.4, c[1]),
            (0.6, c[2]),
            (1.0 - 2.0 * edge, c[3]),
            (1.0, mix(c[3], BLACK, 0.6)),
        ])
    };
    let (background, text_color, border) = match status {
        button::Status::Hovered => (
            face([0x6c6a66, 0x474542, 0x333336, 0x2a231b], 0.25),
            if danger { rgb(0xff8f7f) } else { WHITE },
            rgb(0x5a4528),
        ),
        button::Status::Pressed => (
            linear(&[(0.0, rgb(0x1e1a15)), (0.5, rgb(0x29292b)), (1.0, rgb(0x3a3936))]),
            if danger { DANGER } else { GOLD },
            rgb(0x5a4528),
        ),
        button::Status::Disabled => (linear(&[(0.0, rgb(0x3a3a3a)), (1.0, rgb(0x222222))]), rgb(0x7f7f7f), rgb(0x3a3a3a)),
        button::Status::Active => {
            (face([0x5a5855, 0x3a3936, 0x29292b, 0x221c16], 0.18), if danger { DANGER } else { GOLD }, rgb(0x5a4528))
        }
    };
    button::Style {
        background: Some(background),
        text_color,
        border: Border { color: border, width: px(1.0), radius: 4.0.into() },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// A bare clickable area: no face, the text's colour from `color` (hovered: `hover`).
pub fn plain<'a>(content: impl Into<Element<'a, Message>>, color: Color, hover: Color, on_press: Message) -> Element<'a, Message> {
    button(content)
        .padding(0)
        .on_press(on_press)
        .style(move |_, status| button::Style {
            background: None,
            text_color: if matches!(status, button::Status::Hovered | button::Status::Pressed) { hover } else { color },
            border: Border::default(),
            shadow: Shadow::default(),
            snap: true,
        })
        .into()
}

/// A section's title bar (WoW's brown list bars), the fold sign at its right; the whole bar folds the section.
pub fn section_bar<'a>(title: &str, folded: bool, on_press: Message) -> Element<'a, Message> {
    let sign = text(if folded { "+" } else { "\u{2212}" }, Look::new(18.0, SIGN).font(arial_bold()).line_height(1.0));
    let content = row![text(title, Look::inherit(15.0)), space().width(Length::Fill), sign].align_y(iced::Alignment::Center);
    let bar = button(container(content).height(20.25).center_y(20.25))
        .width(Length::Fill)
        .padding(pad(3.0, 9.0, 2.0, 9.0, 1.0))
        .on_press(on_press)
        .style(move |_, status| button::Style {
            background: Some(bar_face()),
            text_color: if matches!(status, button::Status::Hovered | button::Status::Pressed) { WHITE } else { GOLD },
            border: Border {
                color: rgb(0x3a2a1b),
                width: px(1.0),
                radius: if folded { 4.0.into() } else { iced::border::Radius { top_left: 4.0, top_right: 4.0, ..Default::default() } },
            },
            shadow: Shadow::default(),
            snap: true,
        });
    bar.into()
}

/// The brown list bar's face (section titles, the addon chooser's row).
pub fn bar_face() -> Background {
    linear(&[(0.0, rgb(0x2c1f14)), (0.5, rgb(0x22150c)), (1.0, rgb(0x1a100a))])
}

/// The dark box under a section bar, the same width, as one panel.
pub fn section<'a>(title: &str, folded: bool, on_press: Message, body: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    section_with(title, folded, on_press, body, 10.0)
}

/// `section`, with the space under the contents: 10px under text (its 6px margin and the box's 4px padding), less
/// under a row of buttons, which has no margin.
pub fn section_with<'a>(title: &str, folded: bool, on_press: Message, body: impl Into<Element<'a, Message>>, bottom: f32) -> Element<'a, Message> {
    let bar = section_bar(title, folded, on_press);
    if folded {
        // A folded bar keeps the title bar's own 8px gap below it.
        return iced::widget::column![ring(bar, 4.0), space().height(8)].into();
    }
    let body = container(body)
        .padding(Padding { top: 10.0, right: 10.0 + px(1.0), bottom: bottom + px(1.0), left: 10.0 + px(1.0) })
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(rgba(0x000000, 0.42))),
            border: Border {
                color: rgb(0x3b2c1c),
                width: px(1.0),
                radius: iced::border::Radius { bottom_left: 4.0, bottom_right: 4.0, ..Default::default() },
            },
            ..Default::default()
        });
    ring(iced::widget::column![bar, body], 4.0)
}

/// A status card: a dark inset with a thin bronze edge, or when `picked` the chosen storage tile's gold edge and glow.
pub fn card<'a>(content: impl Into<Element<'a, Message>>, picked: bool) -> Element<'a, Message> {
    ring_glowing(
        container(content).padding(pad(7.0, 10.0, 9.0, 10.0, 1.0)).width(Length::Fill).style(move |_| container::Style {
            background: Some(Background::Color(rgba(0x000000, 0.42))),
            border: Border { color: if picked { GOLD } else { rgb(0x3b2c1c) }, width: px(1.0), radius: 4.0.into() },
            ..Default::default()
        }),
        4.0,
        picked,
    )
}

/// The small tag at a card's top right ("Playing here", "Playing on Mac").
pub fn badge<'a>(label: &str, color: Color) -> Element<'a, Message> {
    container(text(label, Look::new(12.0, color)))
        .padding(pad(0.0, 7.0, 0.0, 7.0, 1.0))
        .style(|_| container::Style {
            background: Some(Background::Color(rgb(0x0b0708))),
            border: Border { color: rgb(0x4a3f36), width: px(1.0), radius: 4.0.into() },
            ..Default::default()
        })
        .into()
}

/// The gold-edged box for a question the window puts (an approval, a confirmation); `danger`: red-edged.
pub fn question_box<'a>(content: impl Into<Element<'a, Message>>, danger: bool, padding: Padding) -> Element<'a, Message> {
    let padding = pad(padding.top, padding.right, padding.bottom, padding.left, 1.0);
    container(content)
        .padding(padding)
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(if danger { Color::from_rgba8(60, 8, 4, 0.45) } else { Color::from_rgba8(40, 30, 0, 0.35) })),
            border: Border { color: if danger { rgb(0x9a2a1a) } else { rgb(0x8a6a1a) }, width: px(1.0), radius: 4.0.into() },
            ..Default::default()
        })
        .into()
}

/// The rounded edit box (WoW's Search box).
pub fn input_style(status: text_input::Status) -> text_input::Style {
    let focused = matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: Background::Color(rgb(0x0b0708)),
        border: Border { color: if focused { rgb(0x7a6a58) } else { rgb(0x4a3f36) }, width: px(2.0), radius: 6.0.into() },
        icon: rgb(0x9a9a9a),
        placeholder: rgb(0x6f6f6f),
        value: WHITE,
        selection: rgba(0xffd100, 0.35),
    }
}

const TICK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 17 17"><path transform="translate(1 1) rotate(-48 8.5 7)" d="M2 3h3v5h10v3H2z" fill="#000"/><path transform="rotate(-48 8.5 7)" d="M2 3h3v5h10v3H2z" fill="#ffd100"/></svg>"##;

/// A check box (dark square, gold tick) and its label; the box and the label both toggle it. Without
/// `on_toggle` it can't be changed (a switched-off client's rows, also `dim`).
pub fn check<'a>(checked: bool, label: impl Into<Element<'a, Message>>, on_toggle: Option<Message>, dim: bool) -> Element<'a, Message> {
    let tick: Element<'a, Message> = if checked {
        iced::widget::svg(iced::widget::svg::Handle::from_memory(TICK.as_bytes())).width(15).height(15).opacity(if dim { 0.4_f32 } else { 1.0 }).into()
    } else {
        space().width(15).height(15).into()
    };
    let square = button(tick).padding(0).width(17).height(17).on_press_maybe(on_toggle.clone()).style(move |_, status| button::Style {
        background: Some(linear(&[(0.0, faded(rgb(0x050403), dim)), (1.0, faded(rgb(0x1e1915), dim))])),
        text_color: WHITE,
        border: Border {
            color: faded(if matches!(status, button::Status::Hovered) { rgb(0xb89a62) } else { rgb(0x6f6150) }, dim),
            width: px(1.0),
            radius: 3.0.into(),
        },
        shadow: Shadow::default(),
        snap: true,
    });
    let row = row![container(ring(square, 3.0)).padding(Padding { top: 1.0, ..Padding::ZERO }), label.into()]
        .spacing(8)
        .align_y(iced::Alignment::Start);
    match on_toggle {
        Some(message) => iced::widget::mouse_area(row).on_press(message).interaction(iced::mouse::Interaction::Pointer).into(),
        None => row.into(),
    }
}

/// The red close box with its gold cross (paler on hover).
pub fn close_box<'a>(on_press: Message) -> Element<'a, Message> {
    const CROSS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 17 16"><path d="M4.61 4.36 12.39 12.14M12.39 4.36 4.61 12.14" stroke="#f0c200" stroke-width="2.5"/></svg>"##;
    let cross = iced::widget::svg(iced::widget::svg::Handle::from_memory(CROSS.as_bytes())).width(17).height(16).style(|_, status| {
        iced::widget::svg::Style { color: matches!(status, iced::widget::svg::Status::Hovered).then(|| rgb(0xfff2a0)) }
    });
    let b = button(cross).padding(0).width(19).height(18).on_press(on_press).style(|_, status| button::Style {
        background: Some(if matches!(status, button::Status::Hovered | button::Status::Pressed) {
            linear(&[(0.0, rgb(0xc83428)), (0.55, rgb(0x8a140c)), (1.0, rgb(0x5a0800))])
        } else {
            // The 1px light line along its top (inset 0 1px 0 rgba(255,180,120,.3)).
            linear(&[(0.0, mix(rgb(0xa8241a), rgb(0xffb478), 0.3)), (0.06, rgb(0xa8241a)), (0.55, rgb(0x6a0c06)), (1.0, rgb(0x4a0500))])
        }),
        text_color: GOLD,
        border: Border { color: rgb(0xa07040), width: px(1.0), radius: 3.0.into() },
        shadow: Shadow::default(),
        snap: true,
    });
    ring(b, 3.0)
}

/// A progress bar with its label centred on it (WoW's Legacy Points bar): `value` 0..=1.
pub fn progress_bar<'a>(value: f32, label: String) -> Element<'a, Message> {
    let value = value.clamp(0.0, 1.0);
    let fill = container(space())
        .width(Length::FillPortion(((value * 1000.0).round() as u16).max(0)))
        .height(18.0 - 2.0 * px(1.0))
        .style(|_| container::Style {
            background: Some(linear(&[(0.0, rgb(0x2f7a1c)), (0.3, rgb(0x18c018)), (0.65, rgb(0x14b014)), (1.0, rgb(0x2a6a20))])),
            ..Default::default()
        });
    let rest = space().width(Length::FillPortion((((1.0 - value) * 1000.0).round() as u16).max(0))).height(18.0 - 2.0 * px(1.0));
    let bar = if value <= 0.0 { row![rest] } else if value >= 1.0 { row![fill] } else { row![fill, rest] };
    let label = container(text(label, Look::new(12.0, WHITE).font(arial()).line_height(1.0))).center_x(Length::Fill).center_y(18.0 - 2.0 * px(1.0));
    let inner = container(stack![bar, label]).width(Length::Fill).height(18).padding(px(1.0)).style(|_| container::Style {
        background: Some(Background::Color(BLACK)),
        border: Border { color: BLACK, width: px(1.0), radius: 3.0.into() },
        ..Default::default()
    });
    // The 2px brown outline around it.
    container(inner).padding(2).style(|_| container::Style {
        background: Some(Background::Color(rgb(0x3a2614))),
        border: Border { color: rgb(0x3a2614), width: 0.0, radius: 4.0.into() },
        ..Default::default()
    })
    .into()
}

/// The scrollbar's room: 14px, the thumb 6px wide in its middle.
pub fn scroll_direction() -> iced::widget::scrollable::Direction {
    use iced::widget::scrollable::{Direction, Scrollbar};
    Direction::Vertical(Scrollbar::new().width(14).scroller_width(6).margin(0).spacing(0))
}

const CHEVRON_UP: &[u8] = include_bytes!("../assets/img/chevron-up.svg");
const CHEVRON_DOWN: &[u8] = include_bytes!("../assets/img/chevron-down.svg");

/// A scrollbar's end button: a grey chevron in a 14px square.
pub fn scroll_arrow<'a>(up: bool, on_press: Message) -> Element<'a, Message> {
    let chevron = iced::widget::svg(iced::widget::svg::Handle::from_memory(if up { CHEVRON_UP } else { CHEVRON_DOWN })).width(12).height(8);
    button(container(chevron).center(14))
        .padding(0)
        .width(14)
        .height(14)
        .on_press(on_press)
        .style(|_, _| button::Style { background: None, text_color: WHITE, border: Border::default(), shadow: Shadow::default(), snap: true })
        .into()
}

/// A thin scroll track (a dark line between two black ones, in the middle of its 14px) with a bronze thumb.
pub fn scrollbar() -> iced::widget::scrollable::Style {
    use iced::widget::scrollable::{AutoScroll, Rail, Scroller, Style};
    let clear = Color::TRANSPARENT;
    let (a, b, c, d) = (5.0 / 14.0, 6.0 / 14.0, 8.0 / 14.0, 9.0 / 14.0);
    let track = gradient::Linear::new(Degrees(90.0))
        .add_stop(a, clear)
        .add_stop(a, BLACK)
        .add_stop(b, BLACK)
        .add_stop(b, rgb(0x0c0805))
        .add_stop(c, rgb(0x0c0805))
        .add_stop(c, BLACK)
        .add_stop(d, BLACK)
        .add_stop(d, clear);
    let rail = Rail {
        background: Some(Background::Gradient(track.into())),
        border: Border::default(),
        scroller: Scroller {
            background: Background::Gradient(
                gradient::Linear::new(Degrees(90.0)).add_stop(0.0, rgb(0x4a3a28)).add_stop(0.5, rgb(0x7a5e3a)).add_stop(1.0, rgb(0x4a3a28)).into(),
            ),
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 3.0.into() },
        },
    };
    Style {
        container: container::Style::default(),
        vertical_rail: rail,
        horizontal_rail: rail,
        gap: None,
        auto_scroll: AutoScroll {
            background: Background::Color(Color::TRANSPARENT),
            border: Border::default(),
            shadow: Shadow::default(),
            icon: GOLD,
        },
    }
}

/// A popup's box over the darkened window.
pub fn modal_box<'a>(content: impl Into<Element<'a, Message>>, width: f32) -> Element<'a, Message> {
    ring(
        container(content).padding(pad(18.0, 20.0, 18.0, 20.0, 2.0)).max_width(width).style(|_| container::Style {
            background: Some(Background::Color(BODY)),
            border: Border { color: RIM, width: px(2.0), radius: 8.0.into() },
            ..Default::default()
        }),
        8.0,
    )
}

/// A popup's title, as a brown list bar.
pub fn modal_title<'a>(title: &str) -> Element<'a, Message> {
    ring(
        container(text(title, Look::new(15.0, GOLD)))
            .width(Length::Fill)
            .padding(pad(3.0, 9.0, 2.0, 9.0, 1.0))
            .style(|_| container::Style { background: Some(bar_face()), border: Border { color: rgb(0x3a2a1b), width: px(1.0), radius: 4.0.into() }, ..Default::default() }),
        4.0,
    )
}
