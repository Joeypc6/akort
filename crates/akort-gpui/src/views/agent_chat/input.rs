//! Editable per-thread composer for inline and detached agent chat surfaces.

use std::collections::HashMap;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Corners, FocusHandle, FontWeight, Global,
    InteractiveElement, IntoElement, KeyDownEvent, Keystroke, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledText, Window, canvas, div, fill, point, px, size,
};

use crate::components;
use crate::layout::LayoutRects;
use crate::session::{AgentPresentation, AgentTarget, DesktopSession};
use crate::theme;

use super::{StopButtonSpec, stop_spec_for_session};

pub(crate) fn composer_stop_spec(session: &DesktopSession, agent_id: &str) -> StopButtonSpec {
    stop_spec_for_session(session, agent_id)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ComposerKey {
    presentation: AgentPresentation,
    thread_id: String,
}

#[derive(Default)]
struct AgentChatInputState {
    focus_handles: HashMap<ComposerKey, FocusHandle>,
    cursors: HashMap<ComposerKey, usize>,
}

impl Global for AgentChatInputState {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ComposerKeyOutcome {
    Bubble,
    MoveCursor(usize),
    UpdateDraft { text: String, cursor: usize },
    Paste,
    SubmitQueue,
    SubmitSteer,
    Ignore,
}

pub fn is_any_composer_focused(window: &Window, cx: &App) -> bool {
    cx.try_global::<AgentChatInputState>().is_some_and(|state| {
        state
            .focus_handles
            .values()
            .any(|handle| handle.is_focused(window))
    })
}

pub fn prune_unmounted_composers(
    presentation: AgentPresentation,
    active_thread_id: Option<&str>,
    cx: &mut App,
) {
    let has_stale = cx.try_global::<AgentChatInputState>().is_some_and(|state| {
        state
            .focus_handles
            .keys()
            .chain(state.cursors.keys())
            .any(|key| {
                key.presentation == presentation && active_thread_id != Some(key.thread_id.as_str())
            })
    });
    if !has_stale {
        return;
    }
    let state = cx.global_mut::<AgentChatInputState>();
    state.focus_handles.retain(|key, _| {
        key.presentation != presentation || active_thread_id == Some(key.thread_id.as_str())
    });
    state.cursors.retain(|key, _| {
        key.presentation != presentation || active_thread_id == Some(key.thread_id.as_str())
    });
}

pub(crate) fn clamp_cursor(draft: &str, cursor: usize) -> usize {
    let mut idx = cursor.min(draft.len());
    while idx > 0 && !draft.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

pub(crate) fn prev_char_boundary(draft: &str, cursor: usize) -> usize {
    let idx = clamp_cursor(draft, cursor);
    draft[..idx]
        .char_indices()
        .next_back()
        .map_or(0, |(pos, _)| pos)
}

pub(crate) fn next_char_boundary(draft: &str, cursor: usize) -> usize {
    let idx = clamp_cursor(draft, cursor);
    draft[idx..]
        .chars()
        .next()
        .map_or(draft.len(), |ch| idx + ch.len_utf8())
}

pub(crate) fn sanitize_paste_text(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
        .collect()
}

pub(crate) fn insert_text_at_cursor(
    draft: &str,
    cursor: usize,
    insertion: &str,
) -> (String, usize) {
    let idx = clamp_cursor(draft, cursor);
    let mut next = String::with_capacity(draft.len() + insertion.len());
    next.push_str(&draft[..idx]);
    next.push_str(insertion);
    next.push_str(&draft[idx..]);
    (next, idx + insertion.len())
}

pub(crate) fn paste_at_cursor(draft: &str, cursor: usize, clipboard_text: &str) -> (String, usize) {
    let sanitized = sanitize_paste_text(clipboard_text);
    insert_text_at_cursor(draft, cursor, &sanitized)
}

pub(crate) fn is_paste_shortcut(keystroke: &Keystroke) -> bool {
    (keystroke.modifiers.control || keystroke.modifiers.platform)
        && !keystroke.modifiers.alt
        && !keystroke.modifiers.shift
        && keystroke.key.eq_ignore_ascii_case("v")
}

pub(crate) fn is_global_shortcut(keystroke: &Keystroke) -> bool {
    keystroke.key == "escape"
        || ((keystroke.modifiers.control || keystroke.modifiers.platform)
            && !is_paste_shortcut(keystroke))
}

pub(crate) fn apply_composer_key(
    draft: &str,
    cursor: usize,
    keystroke: &Keystroke,
    steer_armed: bool,
) -> ComposerKeyOutcome {
    if is_paste_shortcut(keystroke) {
        return ComposerKeyOutcome::Paste;
    }
    if is_global_shortcut(keystroke) {
        return ComposerKeyOutcome::Bubble;
    }
    let idx = clamp_cursor(draft, cursor);
    match keystroke.key.as_str() {
        "left" => ComposerKeyOutcome::MoveCursor(prev_char_boundary(draft, idx)),
        "right" => ComposerKeyOutcome::MoveCursor(next_char_boundary(draft, idx)),
        "home" => ComposerKeyOutcome::MoveCursor(0),
        "end" => ComposerKeyOutcome::MoveCursor(draft.len()),
        "backspace" => {
            if idx == 0 {
                return ComposerKeyOutcome::MoveCursor(0);
            }
            let start = prev_char_boundary(draft, idx);
            let mut next = String::with_capacity(draft.len() - (idx - start));
            next.push_str(&draft[..start]);
            next.push_str(&draft[idx..]);
            ComposerKeyOutcome::UpdateDraft {
                text: next,
                cursor: start,
            }
        }
        "delete" => {
            if idx >= draft.len() {
                return ComposerKeyOutcome::MoveCursor(idx);
            }
            let end = next_char_boundary(draft, idx);
            let mut next = String::with_capacity(draft.len() - (end - idx));
            next.push_str(&draft[..idx]);
            next.push_str(&draft[end..]);
            ComposerKeyOutcome::UpdateDraft {
                text: next,
                cursor: idx,
            }
        }
        "enter" if !keystroke.modifiers.shift => {
            if steer_armed {
                ComposerKeyOutcome::SubmitSteer
            } else {
                ComposerKeyOutcome::SubmitQueue
            }
        }
        "space" if keystroke.key_char.is_none() => {
            let (text, cursor) = insert_text_at_cursor(draft, idx, " ");
            ComposerKeyOutcome::UpdateDraft { text, cursor }
        }
        _ => {
            if let Some(ch) = keystroke.key_char.as_deref()
                && !ch.is_empty()
                && !ch.chars().any(char::is_control)
            {
                let (text, cursor) = insert_text_at_cursor(draft, idx, ch);
                return ComposerKeyOutcome::UpdateDraft { text, cursor };
            }
            if keystroke.key_char.is_none()
                && !keystroke.modifiers.alt
                && keystroke.key.chars().count() == 1
                && !keystroke.key.chars().any(char::is_control)
            {
                let inserted = if keystroke.modifiers.shift {
                    keystroke.key.to_ascii_uppercase()
                } else {
                    keystroke.key.clone()
                };
                let (text, cursor) = insert_text_at_cursor(draft, idx, &inserted);
                return ComposerKeyOutcome::UpdateDraft { text, cursor };
            }
            ComposerKeyOutcome::Ignore
        }
    }
}

fn focus_handle_for(key: &ComposerKey, cx: &mut Context<DesktopSession>) -> FocusHandle {
    let has_stale_inline = key.presentation == AgentPresentation::Inline
        && cx.try_global::<AgentChatInputState>().is_some_and(|state| {
            state.focus_handles.keys().any(|existing| {
                existing.presentation == AgentPresentation::Inline && existing != key
            })
        });
    if has_stale_inline {
        let state = cx.global_mut::<AgentChatInputState>();
        state.focus_handles.retain(|existing, _| {
            existing.presentation != AgentPresentation::Inline || existing == key
        });
    }
    if let Some(existing) = cx
        .try_global::<AgentChatInputState>()
        .and_then(|state| state.focus_handles.get(key))
        .cloned()
    {
        return existing;
    }
    let handle = cx.focus_handle();
    cx.default_global::<AgentChatInputState>()
        .focus_handles
        .insert(key.clone(), handle.clone());
    handle
}

fn cursor_for(key: &ComposerKey, draft: &str, cx: &App) -> usize {
    cx.try_global::<AgentChatInputState>()
        .and_then(|state| state.cursors.get(key).copied())
        .map_or(draft.len(), |pos| clamp_cursor(draft, pos))
}

fn set_cursor(key: &ComposerKey, cursor: usize, cx: &mut App) {
    cx.default_global::<AgentChatInputState>()
        .cursors
        .insert(key.clone(), cursor);
}

#[cfg(test)]
pub(crate) fn focus_handle_for_test(
    presentation: AgentPresentation,
    thread_id: &str,
    cx: &mut App,
) -> FocusHandle {
    let key = ComposerKey {
        presentation,
        thread_id: thread_id.to_owned(),
    };
    if let Some(existing) = cx
        .try_global::<AgentChatInputState>()
        .and_then(|state| state.focus_handles.get(&key))
        .cloned()
    {
        return existing;
    }
    let handle = cx.focus_handle();
    cx.default_global::<AgentChatInputState>()
        .focus_handles
        .insert(key, handle.clone());
    handle
}

#[cfg(test)]
pub(crate) fn tracked_composer_count_for_test(presentation: AgentPresentation, cx: &App) -> usize {
    cx.try_global::<AgentChatInputState>().map_or(0, |state| {
        state
            .focus_handles
            .keys()
            .filter(|k| k.presentation == presentation)
            .count()
    })
}

pub(crate) fn render_composer(
    session: &DesktopSession,
    target: &AgentTarget,
    presentation: AgentPresentation,
    agent_title: &str,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let stop_spec = composer_stop_spec(session, &target.agent_id);
    let bump = layout.type_bump;
    let compact = layout.panel.h < 500.0;
    let draft = session.thread_draft(&target.thread_id);
    let steer_armed = presentation == AgentPresentation::Inline && session.inline_steer_armed;
    let overlay_owns_focus =
        presentation == AgentPresentation::Inline && session.main_window_overlay_open();

    let composer_key = ComposerKey {
        presentation,
        thread_id: target.thread_id.clone(),
    };
    let focus = focus_handle_for(&composer_key, cx);
    let focus_click = focus.clone();
    let click_key = composer_key.clone();
    let key_state = composer_key.clone();

    let key_target = target.clone();
    let queue_target = target.clone();
    let steer_target = target.clone();
    let stop_target = target.clone();

    let placeholder = if steer_armed {
        format!("Steer {agent_title} on the current turn…")
    } else {
        format!("Message {agent_title}…")
    };

    let btn_h = if compact { 26.0 } else { 28.0 };
    let queue_primary = !steer_armed && !overlay_owns_focus;
    let steer_primary = steer_armed && !overlay_owns_focus;

    let queue_icon_color = if queue_primary {
        theme::ON_PRIMARY
    } else {
        theme::BODY
    };
    let steer_icon_color = if steer_primary {
        theme::ON_PRIMARY
    } else if steer_armed {
        theme::ACCENT
    } else {
        theme::BODY
    };

    let queue_btn = {
        let base = div()
            .id("agent-chat-queue")
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .gap(px(5.0))
            .h(px(btn_h))
            .px(px(10.0))
            .rounded(px(7.0))
            .font_family(theme::FONT_SANS)
            .text_size(theme::type_px(theme::size::CHROME, bump))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .child(components::icon("list-plus", 13.0, queue_icon_color))
            .child("Queue")
            .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                let text = s.thread_draft(&queue_target.thread_id);
                if presentation == AgentPresentation::Inline && s.inline_steer_armed {
                    s.inline_steer_armed = false;
                }
                s.queue_thread(&queue_target, text, cx);
            }));
        if queue_primary {
            base.bg(theme::PRIMARY).text_color(theme::ON_PRIMARY)
        } else {
            base.bg(theme::RAISED)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .text_color(theme::BODY)
                .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
        }
    };

    let steer_btn = {
        let base = div()
            .id("agent-chat-steer")
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .gap(px(5.0))
            .h(px(btn_h))
            .px(px(10.0))
            .rounded(px(7.0))
            .font_family(theme::FONT_SANS)
            .text_size(theme::type_px(theme::size::CHROME, bump))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .child(components::icon("zap", 13.0, steer_icon_color))
            .child("Steer")
            .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                let text = s.thread_draft(&steer_target.thread_id);
                s.steer_thread(&steer_target, text, cx);
            }));
        if steer_primary {
            base.bg(theme::PRIMARY).text_color(theme::ON_PRIMARY)
        } else if steer_armed {
            base.bg(theme::STATUS_PURPLE)
                .border_1()
                .border_color(theme::ACCENT)
                .text_color(theme::INK)
        } else {
            base.bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .text_color(theme::BODY)
                .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
        }
    };

    let stop_btn = {
        let base = div()
            .id("agent-chat-stop")
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .gap(px(5.0))
            .h(px(btn_h))
            .px(px(10.0))
            .rounded(px(7.0))
            .bg(theme::PANEL)
            .border_1()
            .border_color(theme::CARD_EDGE)
            .font_family(theme::FONT_SANS)
            .text_size(theme::type_px(theme::size::CHROME, bump))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::BODY)
            .cursor_pointer()
            .child(components::icon(stop_spec.icon, 12.0, theme::BODY))
            .child(stop_spec.label)
            .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
                s.dispatch_agent_action(stop_target.clone(), stop_spec.action, window, cx);
            }));
        if stop_spec.is_resume() {
            base.hover(|s| {
                s.bg(theme::RAISED)
                    .border_color(theme::HOVER_EDGE)
                    .text_color(theme::INK)
            })
        } else {
            base.hover(|s| s.text_color(theme::DANGER).border_color(theme::DANGER))
        }
    };

    let mut controls_left = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .gap(px(6.0))
        .child(
            div()
                .id("agent-chat-steer-method")
                .flex_none()
                .flex()
                .items_center()
                .h(px(btn_h))
                .px(px(8.0))
                .rounded(px(6.0))
                .bg(theme::RAISED)
                .border_1()
                .border_color(theme::hairline_rgba())
                .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
                .font_family(theme::FONT_SANS)
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(theme::MUTED)
                .cursor_pointer()
                .child(if session.composer_steer_native {
                    if compact { "Native" } else { "Native steer" }
                } else {
                    "Safe restart"
                })
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.composer_steer_native = !s.composer_steer_native;
                    cx.notify();
                })),
        );

    if steer_armed {
        controls_left = controls_left.child(
            div()
                .id("agent-chat-steer-armed-chip")
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .h(px(btn_h))
                .px(px(8.0))
                .rounded(px(6.0))
                .bg(theme::STATUS_PURPLE)
                .border_1()
                .border_color(theme::ACCENT.alpha(0.6))
                .cursor_pointer()
                .child(components::icon("zap", 11.0, theme::ACCENT))
                .child(
                    components::text(theme::size::CHROME_SMALL + bump, theme::INK, "Steer armed")
                        .truncate(),
                )
                .child(components::icon("x", 11.0, theme::MUTED))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.inline_steer_armed = false;
                    cx.notify();
                })),
        );
    } else if !compact {
        controls_left = controls_left.child(
            components::text(
                theme::size::TRAY_LABEL + bump,
                theme::TERTIARY,
                "Enter to queue",
            )
            .min_w_0()
            .truncate(),
        );
    }

    let controls_right = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(stop_btn)
        .child(steer_btn)
        .child(queue_btn);

    let line_h = px(20.0 + bump);
    let draft_is_empty = draft.is_empty();
    let cursor = cursor_for(&composer_key, &draft, cx);
    let display_text = if draft_is_empty { placeholder } else { draft };
    let styled_text = StyledText::new(display_text);
    let text_layout = styled_text.layout().clone();
    let click_layout = text_layout.clone();
    let caret_layout = text_layout;
    let caret_focus = focus.clone();

    let caret_overlay = canvas(
        move |_, window, _| caret_focus.is_focused(window),
        move |bounds, focused, window, _| {
            if !focused {
                return;
            }
            let caret_pos = if draft_is_empty {
                bounds.origin
            } else {
                caret_layout
                    .position_for_index(cursor)
                    .unwrap_or(bounds.origin)
            };
            let caret_h = px(16.0 + bump);
            let caret_y = caret_pos.y + ((line_h - caret_h) * 0.5).max(px(0.0));
            let max_x = (bounds.right() - px(1.5)).max(bounds.left());
            let caret_x = caret_pos.x.clamp(bounds.left(), max_x);
            let mut quad = fill(
                Bounds::new(point(caret_x, caret_y), size(px(1.5), caret_h)),
                theme::ACCENT,
            );
            quad.corner_radii = Corners::all(px(0.75));
            window.paint_quad(quad);
        },
    )
    .absolute()
    .inset_0();

    let input_row = div()
        .id("agent-chat-input")
        .w_full()
        .min_w_0()
        .min_h(px(if compact { 22.0 } else { 26.0 }))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .cursor_text()
        .on_click(cx.listener(move |s, event: &ClickEvent, window, cx| {
            window.focus(&focus_click, cx);
            let current = s.thread_draft(&click_key.thread_id);
            let next_cursor = if draft_is_empty || current.is_empty() {
                current.len()
            } else {
                let idx = match click_layout.index_for_position(event.position()) {
                    Ok(i) | Err(i) => i,
                };
                clamp_cursor(&current, idx)
            };
            set_cursor(&click_key, next_cursor, cx);
            cx.notify();
        }))
        .child(
            div()
                .relative()
                .w_full()
                .min_w_0()
                .pr(px(2.0))
                .overflow_hidden()
                .font_family(theme::FONT_SANS)
                .text_size(theme::type_px(14.0, bump))
                .line_height(line_h)
                .text_color(if draft_is_empty {
                    theme::TERTIARY
                } else {
                    theme::INK
                })
                .child(styled_text)
                .child(caret_overlay),
        );

    let pres_tag = match presentation {
        AgentPresentation::Inline => "inline",
        AgentPresentation::Detached => "detached",
    };

    div()
        .id(SharedString::from(format!(
            "agent-chat-composer-{pres_tag}-{}",
            target.thread_id
        )))
        .track_focus(&focus)
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(if compact { 6.0 } else { 8.0 }))
        .px(px(if compact { 10.0 } else { 12.0 }))
        .py(px(if compact { 7.0 } else { 10.0 }))
        .rounded(px(if compact { 8.0 } else { 10.0 }))
        .bg(theme::COMPOSER)
        .border_1()
        .border_color(if steer_armed {
            theme::ACCENT
        } else {
            theme::CARD_EDGE
        })
        .focus(|s| s.border_color(theme::FOCUS))
        .on_key_down(cx.listener(move |s, event: &KeyDownEvent, _, cx| {
            let active_steer = presentation == AgentPresentation::Inline && s.inline_steer_armed;
            let current = s.thread_draft(&key_target.thread_id);
            let current_cursor = cursor_for(&key_state, &current, cx);
            match apply_composer_key(&current, current_cursor, &event.keystroke, active_steer) {
                ComposerKeyOutcome::Bubble | ComposerKeyOutcome::Ignore => {}
                ComposerKeyOutcome::MoveCursor(next_cursor) => {
                    set_cursor(&key_state, next_cursor, cx);
                    cx.notify();
                    cx.stop_propagation();
                }
                ComposerKeyOutcome::UpdateDraft { text, cursor } => {
                    set_cursor(&key_state, cursor, cx);
                    s.set_thread_draft(&key_target.thread_id, text, cx);
                    cx.stop_propagation();
                }
                ComposerKeyOutcome::Paste => {
                    if let Some(pasted) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        let (next_text, next_cursor) =
                            paste_at_cursor(&current, current_cursor, &pasted);
                        if next_text != current {
                            set_cursor(&key_state, next_cursor, cx);
                            s.set_thread_draft(&key_target.thread_id, next_text, cx);
                        }
                    }
                    cx.stop_propagation();
                }
                ComposerKeyOutcome::SubmitQueue => {
                    if !current.trim().is_empty() {
                        s.queue_thread(&key_target, current, cx);
                    }
                    cx.stop_propagation();
                }
                ComposerKeyOutcome::SubmitSteer => {
                    if !current.trim().is_empty() {
                        s.steer_thread(&key_target, current, cx);
                    }
                    cx.stop_propagation();
                }
            }
        }))
        .child(input_row)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .gap(px(6.0))
                .child(controls_left)
                .child(controls_right),
        )
        .into_any_element()
}
