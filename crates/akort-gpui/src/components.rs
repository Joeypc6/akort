//! Reusable OLED primitives. Each returns an unfinished `Div` so callers add children, ids and handlers.

use gpui::{
    Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, Styled, Svg, div, px, relative, svg,
};

use crate::theme::{self, AgentState, RECONNECTING, Token};

fn sans(size: f32) -> Div {
    div().font_family(theme::FONT_SANS).text_size(px(size))
}

/// Returns the `AkortAssets` path for a bundled Lucide SVG icon name.
pub fn icon_path(name: &str) -> SharedString {
    format!("icons/{name}.svg").into()
}

/// Renders a crisp monochrome Lucide SVG icon tinted with `color`.
pub fn icon(name: &'static str, size_px: f32, color: impl Into<Hsla>) -> Svg {
    svg()
        .path(icon_path(name))
        .size(px(size_px))
        .text_color(color.into())
        .flex_none()
}

/// Glyph + color + accessible state name; never color alone.
pub fn status_badge(state: AgentState) -> Div {
    let color = state.color();
    sans(theme::size::TRAY_LABEL)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .h(px(20.0))
        .px(px(6.0))
        .rounded(px(5.0))
        .bg(theme::RAISED)
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(icon(state.icon_name(), 12.0, color))
        .child(state.label())
}

/// The Reconnecting overlay: warn fill, reconnect text, `rotate-cw`. Decorates a state, never replaces it.
pub fn reconnecting_badge(attempt: Option<u32>) -> Div {
    let label: SharedString = match attempt {
        Some(n) => format!("{} · attempt {n}", RECONNECTING.label).into(),
        None => RECONNECTING.label.into(),
    };
    sans(theme::size::TRAY_LABEL)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .h(px(20.0))
        .px(px(6.0))
        .rounded(px(5.0))
        .bg(RECONNECTING.fill)
        .font_weight(FontWeight::MEDIUM)
        .text_color(RECONNECTING.text)
        .child(icon(RECONNECTING.glyph, 12.0, RECONNECTING.text))
        .child(label)
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    fill: Token,
    text: Token,
    edge: Option<Token>,
) -> Stateful<Div> {
    let base = sans(theme::size::CHROME)
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .h(px(28.0))
        .px(px(12.0))
        .rounded(px(7.0))
        .bg(fill)
        .text_color(text)
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(label.into());
    match edge {
        Some(edge) => base.border_1().border_color(edge),
        None => base,
    }
}

/// The single filled CTA a view may show.
pub fn primary_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button(id, label, theme::PRIMARY, theme::ON_PRIMARY, None)
}

pub fn secondary_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button(id, label, theme::PANEL, theme::BODY, Some(theme::CARD_EDGE))
        .hover(|s| s.border_color(theme::HOVER_EDGE))
}

/// Destructive actions stay neutral at rest and reveal danger on hover or focus.
pub fn danger_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button(id, label, theme::PANEL, theme::BODY, Some(theme::CARD_EDGE))
        .hover(|s| s.text_color(theme::DANGER).border_color(theme::DANGER))
}

pub fn pill_chip(label: impl Into<SharedString>, active: bool) -> Div {
    let chip = sans(theme::size::CHROME_SMALL)
        .flex()
        .flex_none()
        .items_center()
        .h(px(24.0))
        .px(px(10.0))
        .rounded_full()
        .border_1()
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .child(label.into());
    if active {
        chip.bg(theme::TINT)
            .border_color(theme::PRIMARY)
            .text_color(theme::INK)
    } else {
        chip.bg(theme::PANEL)
            .border_color(theme::CARD_EDGE)
            .text_color(theme::MUTED)
    }
}

/// Neutral role glyph tile; roles never borrow state colors.
pub fn role_tile(role_key: &str) -> Div {
    sans(theme::size::CHROME)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.0))
        .rounded(px(6.0))
        .bg(theme::TILE)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::BODY)
        .child(icon(theme::role_icon_name(role_key), 14.0, theme::BODY))
}

pub fn keycap(label: impl Into<SharedString>) -> Div {
    div()
        .font_family(theme::FONT_MONO)
        .text_size(px(theme::size::MONO_COUNTER))
        .flex()
        .items_center()
        .justify_center()
        .h(px(18.0))
        .min_w(px(18.0))
        .px(px(4.0))
        .rounded(px(4.0))
        .bg(theme::RAISED)
        .border_1()
        .border_color(theme::LINE)
        .text_color(theme::TERTIARY)
        .child(label.into())
}

pub fn section_label(text: impl Into<SharedString>) -> Div {
    sans(theme::size::SECTION)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::TERTIARY)
        .child(text.into())
}

pub fn hairline_h() -> Div {
    div().w_full().h(px(1.0)).flex_none().bg(theme::HAIRLINE)
}

pub fn hairline_v() -> Div {
    div().h_full().w(px(1.0)).flex_none().bg(theme::HAIRLINE)
}

/// 2px track with a `fraction` (0..=1) fill.
pub fn progress_bar(fraction: f32, fill: Token) -> Div {
    div()
        .w_full()
        .h(px(2.0))
        .rounded(px(1.0))
        .bg(theme::TRACK)
        .child(
            div()
                .h_full()
                .w(relative(fraction.clamp(0.0, 1.0)))
                .rounded(px(1.0))
                .bg(fill),
        )
}

/// Context menus and pickers.
pub fn l5_surface() -> Div {
    div()
        .bg(theme::MENU)
        .border_1()
        .border_color(theme::LIP)
        .rounded(px(10.0))
        .shadow_lg()
}

/// Palette and dialogs.
pub fn l6_surface() -> Div {
    div()
        .bg(theme::PALETTE)
        .border_1()
        .border_color(theme::LIP)
        .rounded(px(12.0))
        .shadow_lg()
}

/// Muted single-line text in the sans face.
pub fn text(size: f32, color: Token, content: impl Into<SharedString>) -> Div {
    sans(size).text_color(color).child(content.into())
}

/// Primary title text (`#F4F4F5` 500) for strong contrast against secondary metadata.
pub fn title(size: f32, content: impl Into<SharedString>) -> Div {
    sans(size)
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::INK)
        .child(content.into())
}

/// Emphasized section or view heading (`#F4F4F5` 600).
pub fn heading(size: f32, content: impl Into<SharedString>) -> Div {
    sans(size)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::INK)
        .child(content.into())
}

/// Secondary metadata copy (`#A1A1AA` 400).
pub fn metadata(size: f32, content: impl Into<SharedString>) -> Div {
    sans(size)
        .font_weight(FontWeight::NORMAL)
        .text_color(theme::MUTED)
        .child(content.into())
}

/// Mono counters, IDs, paths and SHAs.
pub fn mono(size: f32, color: Token, content: impl Into<SharedString>) -> Div {
    div()
        .font_family(theme::FONT_MONO)
        .text_size(px(size))
        .text_color(color)
        .child(content.into())
}

/// Shorthand for an element into `AnyElement` in view code.
pub fn any(element: impl IntoElement) -> gpui::AnyElement {
    element.into_any_element()
}
