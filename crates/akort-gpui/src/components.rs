//! Reusable OLED primitives. Each returns an unfinished `Div` so callers add children, ids and handlers.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyView, App, AppContext as _, Context, Div, ElementId,
    FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Svg, Transformation, Window, div, px, radians,
    relative, svg,
};

use crate::theme::{self, AgentState, RECONNECTING, Token};
use crate::v1;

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

pub fn running_icon(
    id: impl Into<ElementId>,
    size_px: f32,
    color: impl Into<Hsla>,
) -> impl IntoElement {
    let color = color.into();
    icon("loader", size_px, color).with_animation(
        id,
        Animation::new(Duration::from_millis(800))
            .repeat_synced()
            .with_steps(12),
        |svg, delta| {
            svg.with_transformation(Transformation::rotate(radians(
                delta * std::f32::consts::TAU,
            )))
        },
    )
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

pub fn status_badge_animated(id: impl Into<ElementId>, state: v1::AgentState) -> impl IntoElement {
    let theme_state = AgentState::from_wire(Some(state as i32)).unwrap_or(AgentState::Stopped);
    let color = theme_state.color();
    let badge = sans(theme::size::TRAY_LABEL)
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
        .text_color(color);
    let glyph = if state == v1::AgentState::Running {
        any(running_icon(id, 12.0, color))
    } else {
        any(icon(theme_state.icon_name(), 12.0, color))
    };
    badge.child(glyph).child(theme_state.label())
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
        .active(|s| s.bg(theme::SURFACE_ACTIVE))
        .focus(|s| s.border_color(theme::FOCUS))
        .child(label.into());
    match edge {
        Some(edge) => base.border_1().border_color(edge),
        None => base,
    }
}

/// The single filled CTA a view may show.
pub fn primary_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button(id, label, theme::PRIMARY, theme::ON_PRIMARY, None)
        .hover(|s| s.bg(theme::PRIMARY.alpha(0.92)))
        .active(|s| s.bg(theme::PRIMARY.alpha(0.82)))
        .focus(|s| s.border_1().border_color(theme::FOCUS))
}

pub fn secondary_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button(id, label, theme::PANEL, theme::BODY, Some(theme::CARD_EDGE))
        .hover(|s| {
            s.bg(theme::RAISED)
                .border_color(theme::HOVER_EDGE)
                .text_color(theme::INK)
        })
        .active(|s| s.bg(theme::SURFACE_ACTIVE).border_color(theme::HOVER_EDGE))
        .focus(|s| s.border_color(theme::FOCUS))
}

/// Destructive actions stay neutral at rest and reveal danger on hover or focus.
pub fn danger_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button(id, label, theme::PANEL, theme::BODY, Some(theme::CARD_EDGE))
        .hover(|s| {
            s.bg(theme::STATUS_RED)
                .text_color(theme::DANGER)
                .border_color(theme::DANGER)
        })
        .active(|s| {
            s.bg(theme::STATUS_RED)
                .text_color(theme::DANGER)
                .border_color(theme::DANGER)
        })
        .focus(|s| s.text_color(theme::DANGER).border_color(theme::FOCUS))
}

pub fn disabled_cta(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    reason: impl Into<SharedString>,
) -> Stateful<Div> {
    sans(theme::size::CHROME)
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .h(px(28.0))
        .px(px(12.0))
        .rounded(px(7.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .text_color(theme::DISABLED)
        .font_weight(FontWeight::MEDIUM)
        .cursor_not_allowed()
        .child(icon("ban", 12.0, theme::DISABLED))
        .child(label.into())
        .tooltip(text_tooltip(reason))
}

pub fn scrim(id: impl Into<ElementId>, alpha: f32) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .bg(theme::BG.alpha(alpha))
        .occlude()
}

struct TooltipView {
    label: SharedString,
    shortcut: Option<SharedString>,
}

impl Render for TooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = sans(theme::size::CHROME_SMALL)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(theme::MENU)
            .border_1()
            .border_color(theme::LIP)
            .shadow_md()
            .text_color(theme::INK)
            .child(self.label.clone());
        if let Some(shortcut) = self.shortcut.clone() {
            row = row.child(keycap(shortcut));
        }
        row
    }
}

pub fn text_tooltip(
    label: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    move |_window, cx| {
        let label = label.clone();
        cx.new(|_| TooltipView {
            label,
            shortcut: None,
        })
        .into()
    }
}

pub fn tooltip_with_shortcut(
    label: impl Into<SharedString>,
    shortcut: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    let shortcut = shortcut.into();
    move |_window, cx| {
        let label = label.clone();
        let shortcut = shortcut.clone();
        cx.new(|_| TooltipView {
            label,
            shortcut: Some(shortcut),
        })
        .into()
    }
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
        .focus(|s| s.border_color(theme::FOCUS))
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
            .hover(|s| s.border_color(theme::FOCUS))
    } else {
        chip.bg(theme::PANEL)
            .border_color(theme::CARD_EDGE)
            .text_color(theme::MUTED)
            .hover(|s| {
                s.bg(theme::RAISED)
                    .border_color(theme::HOVER_EDGE)
                    .text_color(theme::BODY)
            })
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
