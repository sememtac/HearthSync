//! Widgets iced doesn't have.

use crate::Message;
use crate::theme::BLACK;
use iced::advanced::widget::{Operation, Tree, Widget, tree};
use iced::advanced::{Clipboard, Layout, Renderer as _, Shell, layout, mouse, overlay, renderer};
use iced::{Border, Color, Element, Event, Length, Rectangle, Size, Vector};
use std::cell::Cell;

/// Text with the window's 1px black drop shadow: draws its text twice, black 1px down and right, then in its
/// colour (or, without one, the colour of what holds it: a button's label follows its hover). The shadow takes no
/// room, as CSS's `text-shadow` doesn't. One paragraph instead of two copies in a `stack`, which also cost a layer
/// per label (slightly slower frames).
pub struct Shadowed<'a> {
    text: Element<'a, Message>,
    color: Option<Color>,
}

impl<'a> Shadowed<'a> {
    pub fn new(text: impl Into<Element<'a, Message>>, color: Option<Color>) -> Self {
        Shadowed { text: text.into(), color }
    }
}

impl Widget<Message, iced::Theme, iced::Renderer> for Shadowed<'_> {
    fn size(&self) -> Size<Length> {
        self.text.as_widget().size()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.text)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.text));
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        let text = self.text.as_widget_mut().layout(&mut tree.children[0], renderer, limits);
        layout::Node::with_children(text.size(), vec![text])
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let text = layout.children().next().expect("the text's layout");
        let draw = |renderer: &mut iced::Renderer, text_color| {
            self.text.as_widget().draw(&tree.children[0], renderer, theme, &renderer::Style { text_color }, text, cursor, viewport);
        };
        let color = self.color.unwrap_or(style.text_color);
        // The shadow fades with its text (a disabled client's dimmed rows).
        renderer.with_translation(Vector::new(1.0, 1.0), |renderer| draw(renderer, Color { a: color.a, ..BLACK }));
        draw(renderer, color);
    }
}

impl<'a> From<Shadowed<'a>> for Element<'a, Message> {
    fn from(shadowed: Shadowed<'a>) -> Self {
        Element::new(shadowed)
    }
}

/// Makes every redraw repaint the whole window in one pass. The CPU renderer repaints each changed spot on its own,
/// and when the window scrolls every row moves: dozens of spots a frame, each one redrawing the full-window frame
/// image (8 fps in the prototype). This draws an empty layer centred on the window's corner, a different size every
/// frame; the renderer merges changed spots starting from the one nearest that corner, so they all merge into it.
pub struct Repaint;

impl Widget<Message, iced::Theme, iced::Renderer> for Repaint {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Cell<bool>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Cell::new(false))
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Shrink, Length::Shrink)
    }

    fn layout(&mut self, _tree: &mut Tree, _renderer: &iced::Renderer, _limits: &layout::Limits) -> layout::Node {
        layout::Node::new(Size::ZERO)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let odd = tree.state.downcast_ref::<Cell<bool>>();
        odd.set(!odd.get());
        let reach = if odd.get() { 10_000.0 } else { 10_001.0 };
        renderer.with_layer(Rectangle { x: -reach, y: -reach, width: 2.0 * reach, height: 2.0 * reach }, |_| {});
    }
}

/// The painted frame's pieces, drawn in one layer: pixel for pixel in a window of the size they were painted for,
/// fitted to its edges (and smoothed) in one of another size, while a new frame is painted. With `on_size`, it also
/// asks for a frame for the size it's drawn at, should the window's own resize messages not have arrived (Windows
/// holds them during an edge drag while the window keeps redrawing).
pub struct Decor {
    pieces: Vec<crate::frame::Piece>,
    painted: Size,
    on_size: Option<fn(Size) -> Message>,
}

impl Decor {
    pub fn new(pieces: Vec<crate::frame::Piece>, painted: Size) -> Self {
        Decor { pieces, painted, on_size: None }
    }

    pub fn on_size(self, on_size: fn(Size) -> Message) -> Self {
        Decor { on_size: Some(on_size), ..self }
    }
}

/// The size `Decor` last asked a frame for.
#[derive(Default)]
struct DecorState {
    asked: Option<Size>,
}

impl Widget<Message, iced::Theme, iced::Renderer> for Decor {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<DecorState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(DecorState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        _event: &Event,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let Some(on_size) = self.on_size else { return };
        let size = layout.bounds().size();
        let state = tree.state.downcast_mut::<DecorState>();
        if !crate::frame::same_size(size, self.painted) && state.asked != Some(size) {
            state.asked = Some(size);
            shell.publish(on_size(size));
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::image::{FilterMethod, Image, Renderer as _};
        let bounds = layout.bounds();
        for piece in &self.pieces {
            let place = piece.place(self.painted, bounds.size());
            let exact = crate::frame::same_size(place.size(), piece.rect.size());
            let mut image = Image::new(piece.image.clone());
            image.filter_method = if exact { FilterMethod::Nearest } else { FilterMethod::Linear };
            image.snap = exact;
            renderer.draw_image(image, place + Vector::new(bounds.x, bounds.y), *viewport);
        }
    }
}

impl From<Decor> for Element<'_, Message> {
    fn from(decor: Decor) -> Self {
        Element::new(decor)
    }
}

/// Its content at least `min` wide, centred (the stylesheet's `min-width` on buttons).
pub struct MinWidth<'a> {
    content: Element<'a, Message>,
    min: f32,
}

impl<'a> MinWidth<'a> {
    pub fn new(content: impl Into<Element<'a, Message>>, min: f32) -> Self {
        MinWidth { content: content.into(), min }
    }
}

impl Widget<Message, iced::Theme, iced::Renderer> for MinWidth<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Shrink, Length::Shrink)
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        let content = self.content.as_widget_mut().layout(&mut tree.children[0], renderer, &limits.loose());
        let size = content.size();
        let width = size.width.max(self.min).min(limits.max().width);
        let content = content.move_to(iced::Point::new(((width - size.width) / 2.0).max(0.0), 0.0));
        layout::Node::with_children(Size::new(width, size.height), vec![content])
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let content = layout.children().next().expect("the content's layout");
        self.content.as_widget().draw(&tree.children[0], renderer, theme, style, content, cursor, viewport);
    }
}

impl<'a> From<MinWidth<'a>> for Element<'a, Message> {
    fn from(w: MinWidth<'a>) -> Self {
        Element::new(w)
    }
}

/// A 1px black ring just outside its content, taking no room (CSS's `box-shadow: 0 0 0 1px #000` around frames and
/// buttons), and when asked the chosen gold glow around that; everything else goes straight to the content.
pub struct Ringed<'a> {
    content: Element<'a, Message>,
    radius: f32,
    glow: bool,
}

impl<'a> Ringed<'a> {
    pub fn new(content: impl Into<Element<'a, Message>>, radius: f32) -> Self {
        Ringed { content: content.into(), radius, glow: false }
    }

    /// The chosen storage tile's and picked status card's glow (CSS's `0 0 8px rgba(255,209,0,.25)`).
    pub fn glow(mut self, glow: bool) -> Self {
        self.glow = glow;
        self
    }
}

/// How far the glow reaches outside the edge.
const GLOW: f32 = 8.0;

/// The glow's gold `d` px outside the edge: what the renderer gives an 8px blurred shadow of rgba(255,209,0,.25).
fn glow_color(d: f32) -> Color {
    let t = ((d + GLOW) / (2.0 * GLOW)).clamp(0.0, 1.0);
    Color { a: 0.25 * (1.0 - t * t * (3.0 - 2.0 * t)), ..crate::theme::GOLD }
}

impl Widget<Message, iced::Theme, iced::Renderer> for Ringed<'_> {
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        self.content.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let b = layout.bounds();
        let ring = |by: f32, color: Color| renderer::Quad {
            bounds: Rectangle { x: b.x - by, y: b.y - by, width: b.width + 2.0 * by, height: b.height + 2.0 * by },
            border: Border { color, width: 1.0, radius: (self.radius + by).into() },
            ..Default::default()
        };
        renderer.fill_quad(ring(1.0, BLACK), Color::TRANSPARENT);
        // The glow as 1px rings, not as a quad's shadow: the renderer neither clips a shadow to the scrolled page nor
        // repaints what one leaves behind, and where the screen keeps the last frame (Wayland) glows stayed in place
        // over the header. Under the content too, as the shadow was, for a see-through card.
        if self.glow {
            renderer.fill_quad(renderer::Quad { bounds: b, border: Border { radius: self.radius.into(), ..Default::default() }, ..Default::default() }, glow_color(0.0));
            for i in 0..GLOW as usize {
                let by = i as f32 + 1.0;
                renderer.fill_quad(ring(by, glow_color(by - 0.5)), Color::TRANSPARENT);
            }
        }
        self.content.as_widget().draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &iced::Renderer, operation: &mut dyn Operation) {
        self.content.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(&mut tree.children[0], event, layout, cursor, renderer, clipboard, shell, viewport);
    }

    fn mouse_interaction(&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle, renderer: &iced::Renderer) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

impl<'a> From<Ringed<'a>> for Element<'a, Message> {
    fn from(w: Ringed<'a>) -> Self {
        Element::new(w)
    }
}

/// One line of text cut short with "…" where it doesn't fit (long addon names), with the window's text shadow and
/// Palatino digits. The cut is found when the width changes and kept until then.
pub struct Ellipsis {
    text: String,
    size: f32,
    color: Color,
}

impl Ellipsis {
    pub fn new(text: impl Into<String>, size: f32, color: Color) -> Self {
        Ellipsis { text: text.into(), size, color }
    }
}

type Paragraph = <iced::Renderer as iced::advanced::text::Renderer>::Paragraph;

#[derive(Default)]
struct EllipsisState {
    /// The text and width the paragraph was made for.
    made_for: Option<(String, u32)>,
    paragraph: Option<Paragraph>,
}

impl Ellipsis {
    fn paragraph(&self, s: &str) -> Paragraph {
        use crate::theme::{MARCELLUS, digit_runs, digits};
        use iced::advanced::text::{self, Paragraph as _, Span};
        let runs = digit_runs(s);
        let spans: Vec<Span<'_, (), iced::Font>> =
            runs.iter().map(|(run, is_digits)| Span::new(run.as_str()).font(if *is_digits { digits() } else { MARCELLUS })).collect();
        Paragraph::with_spans(text::Text {
            content: spans.as_slice(),
            bounds: Size::new(f32::INFINITY, self.size * 1.4),
            size: self.size.into(),
            line_height: text::LineHeight::Relative(1.4),
            font: MARCELLUS,
            align_x: text::Alignment::Left,
            align_y: iced::alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::None,
        })
    }
}

impl Widget<Message, iced::Theme, iced::Renderer> for Ellipsis {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<EllipsisState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(EllipsisState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(&mut self, tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        use iced::advanced::text::Paragraph as _;
        let max = limits.max().width;
        let state = tree.state.downcast_mut::<EllipsisState>();
        let made_for = (self.text.clone(), max.to_bits());
        if state.made_for.as_ref() != Some(&made_for) {
            let mut paragraph = self.paragraph(&self.text);
            if paragraph.min_width() > max {
                // The longest start that fits with the ellipsis.
                let chars: Vec<char> = self.text.chars().collect();
                let cut = |n: usize| chars[..n].iter().collect::<String>() + "…";
                let (mut lo, mut hi) = (0, chars.len());
                while lo < hi {
                    let mid = (lo + hi + 1) / 2;
                    if self.paragraph(&cut(mid)).min_width() <= max { lo = mid } else { hi = mid - 1 }
                }
                paragraph = self.paragraph(&cut(lo));
            }
            state.paragraph = Some(paragraph);
            state.made_for = Some(made_for);
        }
        layout::Node::new(Size::new(max, self.size * 1.4))
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::text::Renderer as _;
        let Some(paragraph) = &tree.state.downcast_ref::<EllipsisState>().paragraph else { return };
        let at = layout.position();
        renderer.fill_paragraph(paragraph, at + Vector::new(1.0, 1.0), BLACK, *viewport);
        renderer.fill_paragraph(paragraph, at, self.color, *viewport);
    }
}

impl From<Ellipsis> for Element<'_, Message> {
    fn from(e: Ellipsis) -> Self {
        Element::new(e)
    }
}

/// What the main scrollbar knows of the page: how far it's scrolled, how tall it is, how much of it shows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Scroll {
    pub offset: f32,
    pub content: f32,
    pub view: f32,
}

impl Scroll {
    pub fn overflows(&self) -> bool {
        self.content > self.view + 0.5
    }
}

/// The main scrollbar's track as the old window drew it: a thin dark line between two black ones, a bronze thumb.
/// Drag the thumb to scroll; a click beside it scrolls a page.
pub struct ScrollTrack {
    scroll: Scroll,
    on_scroll: fn(f32) -> Message,
}

impl ScrollTrack {
    pub fn new(scroll: Scroll, on_scroll: fn(f32) -> Message) -> Self {
        ScrollTrack { scroll, on_scroll }
    }

    /// The thumb's top and height within a track `track` tall.
    fn thumb(&self, track: f32) -> (f32, f32) {
        let s = self.scroll;
        let height = (track * s.view / s.content.max(1.0)).clamp(20.0_f32.min(track), track);
        let range = (s.content - s.view).max(1.0);
        ((track - height) * (s.offset / range).clamp(0.0, 1.0), height)
    }
}

/// Where the thumb was grabbed: the cursor's y and the page's offset then.
#[derive(Default)]
struct TrackState {
    grab: Option<(f32, f32)>,
}

impl Widget<Message, iced::Theme, iced::Renderer> for ScrollTrack {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<TrackState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(TrackState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(14.0), Length::Fill)
    }

    fn layout(&mut self, _tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(Size::new(14.0, limits.max().height))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        if !self.scroll.overflows() {
            return;
        }
        let state = tree.state.downcast_mut::<TrackState>();
        let bounds = layout.bounds();
        let (top, height) = self.thumb(bounds.height);
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(at) = cursor.position_in(bounds) else { return };
                if at.y >= top && at.y <= top + height {
                    state.grab = Some((at.y, self.scroll.offset));
                } else {
                    // A page toward the click, as browsers do.
                    let page = self.scroll.view * 0.875;
                    let to = if at.y < top { self.scroll.offset - page } else { self.scroll.offset + page };
                    shell.publish((self.on_scroll)(to));
                }
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some((grab_y, start)) = state.grab {
                    let range = (self.scroll.content - self.scroll.view).max(1.0);
                    let travel = (bounds.height - height).max(1.0);
                    let to = start + (position.y - bounds.y - grab_y) * range / travel;
                    shell.publish((self.on_scroll)(to.clamp(0.0, range)));
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => state.grab = None,
            _ => {}
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        if !self.scroll.overflows() {
            return;
        }
        let b = layout.bounds();
        let quad = |x: f32, y: f32, w: f32, h: f32, radius: f32| renderer::Quad {
            bounds: Rectangle { x: b.x + x, y: b.y + y, width: w, height: h },
            border: Border { radius: radius.into(), ..Border::default() },
            ..Default::default()
        };
        // The track: black, 2px of dark brown, black (x 5 to 9 of 14).
        renderer.fill_quad(quad(5.0, 0.0, 4.0, b.height, 0.0), BLACK);
        renderer.fill_quad(quad(6.0, 0.0, 2.0, b.height, 0.0), crate::theme::rgb(0x0c0805));
        let (top, height) = self.thumb(b.height);
        let thumb = iced::gradient::Linear::new(iced::Degrees(90.0))
            .add_stop(0.0, crate::theme::rgb(0x4a3a28))
            .add_stop(0.5, crate::theme::rgb(0x7a5e3a))
            .add_stop(1.0, crate::theme::rgb(0x4a3a28));
        renderer.fill_quad(quad(4.0, top, 6.0, height, 3.0), iced::Background::Gradient(thumb.into()));
    }

    fn mouse_interaction(&self, _tree: &Tree, _layout: Layout<'_>, _cursor: mouse::Cursor, _viewport: &Rectangle, _renderer: &iced::Renderer) -> mouse::Interaction {
        mouse::Interaction::None
    }
}

impl From<ScrollTrack> for Element<'_, Message> {
    fn from(track: ScrollTrack) -> Self {
        Element::new(track)
    }
}
