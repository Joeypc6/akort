//! Coordinator 24/7 surface: 32px jump strip, bounded transcript, and L2 composer.

use std::collections::{HashMap, HashSet};

use akort_client::shadow::atlas::{
    ACCOUNT_CLAUDE_MAX, ACCOUNT_CLAUDE_TEAM, ACCOUNT_CODEX_STUDIO, ACCOUNT_CODEX_TEAM,
    ACCOUNT_NORTH, AGENT_COORDINATOR, AGENT_EVENTS, AGENT_LOCATION_STREAM, AGENT_MAP_VIEW,
    AGENT_ROUTE_REPLAY, WAVE_01, WAVE_02, WAVE_03,
};
use akort_client::{QueueEdit, StoreSnapshot};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, ContentMask, Context, Entity, FocusHandle, FontWeight,
    Global, InteractiveElement, IntoElement, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, TextAlign, TextRun, canvas,
    div, fill, point, px, size,
};

use crate::components;
use crate::layout::{LayoutMode, LayoutRects, Rect};
use crate::session::{DensityMode, DesktopSession, PanelTab};
use crate::theme::{self, AgentState};
use crate::v1;
use crate::views::{local, placed, tree};

const EXPANDED_WAVE_LIMIT: usize = 8;
const NEEDS_YOU_STRIP_H: f32 = 32.0;
const MESSAGE_AVATAR_SIZE: f32 = 28.0;
const MESSAGE_TEXT_SIZE: f32 = 14.0;
const MESSAGE_LINE_HEIGHT: f32 = 21.7;
const SPAWN_CARD_H: f32 = 56.0;
const COMPOSER_CARET_PADDING: f32 = 12.0;

#[cfg(test)]
fn left_wave_gutter_width(_mode: LayoutMode, _density: DensityMode) -> f32 {
    0.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JumpFilter {
    #[default]
    Latest,
    Decisions,
    Errors,
}

#[derive(Debug, Default)]
pub struct CoordinatorUiState {
    pub expanded_waves: HashSet<String>,
    pub queue_editor_open: bool,
    pub jump_filter: JumpFilter,
}

impl CoordinatorUiState {
    pub fn toggle_wave(&mut self, wave_id: &str) {
        if !self.expanded_waves.remove(wave_id) {
            self.expanded_waves.insert(wave_id.to_owned());
        }
    }
}

#[derive(Default)]
struct ComposerCursorEntry {
    cursor: usize,
    scroll_x: f32,
    last_draft: String,
}

#[derive(Default)]
struct CoordinatorComposerState {
    focus_handle: Option<FocusHandle>,
    popout_focus_handles: HashMap<String, FocusHandle>,
    cursors: HashMap<String, ComposerCursorEntry>,
}

impl Global for CoordinatorComposerState {}

/// Returns the persistent FocusHandle for the main Coordinator composer, creating it lazily.
pub fn coordinator_composer_focus_handle(cx: &mut App) -> FocusHandle {
    if let Some(existing) = cx
        .try_global::<CoordinatorComposerState>()
        .and_then(|s| s.focus_handle.clone())
    {
        return existing;
    }
    let handle = cx.focus_handle();
    cx.default_global::<CoordinatorComposerState>().focus_handle = Some(handle.clone());
    handle
}

fn popout_composer_focus_handle(target_agent_id: &str, cx: &mut App) -> FocusHandle {
    if let Some(existing) = cx
        .try_global::<CoordinatorComposerState>()
        .and_then(|s| s.popout_focus_handles.get(target_agent_id))
        .cloned()
    {
        return existing;
    }
    let handle = cx.focus_handle();
    cx.default_global::<CoordinatorComposerState>()
        .popout_focus_handles
        .insert(target_agent_id.to_owned(), handle.clone());
    handle
}

fn clamp_cursor(text: &str, cursor: usize) -> usize {
    let mut c = cursor.min(text.len());
    while c > 0 && !text.is_char_boundary(c) {
        c -= 1;
    }
    c
}

fn prev_char_boundary(text: &str, cursor: usize) -> usize {
    let c = clamp_cursor(text, cursor);
    if c == 0 {
        return 0;
    }
    text[..c]
        .char_indices()
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

fn next_char_boundary(text: &str, cursor: usize) -> usize {
    let c = clamp_cursor(text, cursor);
    if c >= text.len() {
        return text.len();
    }
    text[c..]
        .chars()
        .next()
        .map_or(text.len(), |ch| c + ch.len_utf8())
}

fn coordinator_composer_cursor(key: &str, draft: &str, cx: &mut App) -> usize {
    let state = cx.default_global::<CoordinatorComposerState>();
    let entry = state.cursors.entry(key.to_owned()).or_default();
    if entry.last_draft != draft {
        entry.cursor = draft.len();
        if draft.is_empty() {
            entry.scroll_x = 0.0;
        }
        entry.last_draft = draft.to_owned();
    } else {
        entry.cursor = clamp_cursor(draft, entry.cursor);
    }
    entry.cursor
}

fn coordinator_composer_scroll_x(key: &str, draft: &str, cx: &mut App) -> f32 {
    if draft.is_empty() {
        return 0.0;
    }
    cx.try_global::<CoordinatorComposerState>()
        .and_then(|s| s.cursors.get(key))
        .map_or(0.0, |entry| entry.scroll_x)
}

fn set_coordinator_composer_cursor(key: &str, draft: &str, cursor: usize, cx: &mut App) {
    let state = cx.default_global::<CoordinatorComposerState>();
    let entry = state.cursors.entry(key.to_owned()).or_default();
    entry.cursor = clamp_cursor(draft, cursor);
    if draft.is_empty() {
        entry.scroll_x = 0.0;
    }
    entry.last_draft = draft.to_owned();
}

fn set_coordinator_composer_scroll_x(key: &str, scroll_x: f32, cx: &mut App) {
    let state = cx.default_global::<CoordinatorComposerState>();
    let entry = state.cursors.entry(key.to_owned()).or_default();
    entry.scroll_x = scroll_x;
}

/// Maps CR/LF to ASCII spaces (1:1 byte-offset preserving) for GPUI's single-line `shape_line`.
fn single_line_display_text(draft: &str) -> String {
    draft
        .chars()
        .map(|ch| if matches!(ch, '\r' | '\n') { ' ' } else { ch })
        .collect()
}

/// Computes the exact horizontal scroll offset in logical pixels using shaped text coordinates.
fn compute_composer_scroll_x(
    prev_scroll_x: f32,
    caret_x: f32,
    line_width: f32,
    viewport_width: f32,
) -> f32 {
    let usable_width = (viewport_width - COMPOSER_CARET_PADDING).max(1.0);
    let mut scroll_x = if prev_scroll_x.is_finite() {
        prev_scroll_x.max(0.0)
    } else {
        0.0
    };
    if caret_x - scroll_x > usable_width {
        scroll_x = caret_x - usable_width;
    } else if caret_x < scroll_x {
        scroll_x = caret_x;
    }
    let max_scroll = (line_width - usable_width).max(0.0);
    scroll_x.clamp(0.0, max_scroll)
}

/// Fills `layout.coordinator`; children use `jump_strip`, `reading_column` and `composer`.
pub fn render_coordinator(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    render_coordinator_with_state(session, layout, None, cx)
}

/// Renders Coordinator with optional interactive view-local state (expanded waves, queue editor, jump filter).
pub fn render_coordinator_with_state(
    session: &DesktopSession,
    layout: &LayoutRects,
    ui: Option<&Entity<CoordinatorUiState>>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let frame = layout.coordinator;
    let jump_filter = ui.map_or(JumpFilter::Latest, |u| u.read(cx).jump_filter);
    let expanded_waves = ui
        .map(|u| u.read(cx).expanded_waves.clone())
        .unwrap_or_default();
    let queue_editor_open = ui.is_some_and(|u| u.read(cx).queue_editor_open);

    let root_id = session
        .coordinator_agent_id()
        .unwrap_or_else(|| AGENT_COORDINATOR.to_owned());
    let root_agent = session.agent(&root_id);
    let thread_id = session.coordinator_thread_id().unwrap_or_default();
    let queue_entries = session.snapshot.queue_view(&thread_id);

    let jump = render_jump_strip(session, root_agent, jump_filter, ui, bump, cx);
    let reading = render_reading_area(
        session,
        layout,
        &thread_id,
        jump_filter,
        &expanded_waves,
        ui,
        cx,
    );
    let composer = render_composer(session, layout, &root_id, false, cx);

    let jump_local = local(layout.jump_strip, frame);
    let body_rect = Rect::new(
        0.0,
        jump_local.bottom(),
        frame.w,
        (frame.h - jump_local.bottom()).max(0.0),
    );
    let reading_left = (layout.reading_column.x - frame.x).max(0.0);
    let reading_right = (frame.right() - layout.reading_column.right()).max(0.0);
    let composer_left = (layout.composer.x - frame.x).max(0.0);
    let composer_right = (frame.right() - layout.composer.right()).max(0.0);
    let composer_bottom = (frame.bottom() - layout.composer.bottom()).max(0.0);

    let mut bottom_dock = div()
        .id("coordinator-composer-dock")
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .pt(px(6.0))
        .pl(px(composer_left))
        .pr(px(composer_right))
        .pb(px(composer_bottom));
    if !queue_entries.is_empty() {
        bottom_dock = bottom_dock.child(render_queue_section(
            session,
            &queue_entries,
            queue_editor_open,
            ui,
            bump,
            cx,
        ));
    }
    bottom_dock = bottom_dock.child(
        div()
            .w_full()
            .h(px(layout.composer.h))
            .flex_none()
            .child(composer),
    );

    let body = div()
        .flex()
        .flex_col()
        .size_full()
        .min_w_0()
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_hidden()
                .pl(px(reading_left))
                .pr(px(reading_right))
                .child(reading),
        )
        .child(bottom_dock);

    div()
        .relative()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .font_weight(FontWeight::NORMAL)
        .child(placed(jump_local).child(jump))
        .child(placed(body_rect).child(body))
        .into_any_element()
}

/// Renders a focused single-agent transcript and composer for `PopoutSurface::Agent`.
pub fn render_agent_surface(
    session: &DesktopSession,
    agent_id: &str,
    area: Rect,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let agent = session.agent(agent_id);
    let title = agent.map_or(agent_id, |a| a.title.as_str()).to_owned();
    let thread_id = agent.map_or_else(String::new, |a| a.thread_id.clone());
    let state = agent
        .and_then(DesktopSession::agent_state)
        .unwrap_or(AgentState::Waiting);
    let overlay = agent.and_then(|a| theme::reconnecting_overlay(state, a.overlay.as_ref()));

    let mut header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(crate::layout::JUMP_STRIP_H))
        .px(px(16.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(components::role_tile(
                    agent.map_or("lead", |a| a.role_key.as_str()),
                ))
                .child(
                    components::text(theme::size::CHROME + bump, theme::INK, title)
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(components::status_badge(state)),
        );
    if overlay.is_some() {
        let attempt = agent.and_then(|a| a.overlay.as_ref()).map(|o| o.attempt);
        header = header.child(components::reconnecting_badge(attempt));
    }

    let items: Vec<String> = session
        .snapshot
        .transcript
        .values()
        .filter(|item| item.thread_id == thread_id)
        .filter_map(|item| match &item.body {
            Some(v1::transcript_item::Body::Text(seg)) => Some(seg.text.clone()),
            _ => None,
        })
        .collect();

    let mut transcript = div()
        .id("popout-agent-thread")
        .flex_1()
        .min_w_0()
        .w_full()
        .overflow_hidden()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .px(px(20.0))
        .py(px(14.0))
        .text_size(theme::type_px(theme::size::CONVERSATION, bump))
        .line_height(px(theme::size::CONVERSATION_LINE + bump))
        .text_color(theme::BODY);

    if items.is_empty() {
        let route_text = agent_route_summary(session, agent_id);
        transcript = transcript.child(
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::LINE)
                .child(components::text(
                    theme::size::CONVERSATION + bump,
                    theme::BODY,
                    format!("Active route: {route_text}"),
                )),
        );
    } else {
        transcript = transcript.children(
            items
                .into_iter()
                .map(|line| div().w_full().min_w_0().overflow_hidden().child(line)),
        );
    }

    let composer_layout = LayoutRects {
        mode: LayoutMode::Laptop,
        window: area,
        chrome: Rect::default(),
        rail: None,
        folded: false,
        coordinator: area,
        jump_strip: Rect::default(),
        reading_column: area,
        composer: Rect::new(16.0, area.h - 88.0, (area.w - 32.0).max(0.0), 72.0),
        panel: area,
        panel_toolbar: Rect::default(),
        panel_body: area,
        status: Rect::default(),
        splitter: None,
        splitter_grip: None,
        management_list: None,
        management_detail: None,
        type_bump: bump,
        composer_radius: 10.0,
    };

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .child(header)
        .child(transcript)
        .child(
            div()
                .flex_none()
                .h(px(88.0))
                .px(px(16.0))
                .pb(px(16.0))
                .child(render_composer(
                    session,
                    &composer_layout,
                    agent_id,
                    true,
                    cx,
                )),
        )
        .into_any_element()
}

fn render_jump_strip(
    session: &DesktopSession,
    root_agent: Option<&v1::Agent>,
    active_filter: JumpFilter,
    ui: Option<&Entity<CoordinatorUiState>>,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let state = root_agent
        .and_then(DesktopSession::agent_state)
        .unwrap_or(AgentState::Waiting);
    let wire_overlay =
        root_agent.and_then(|a| theme::reconnecting_overlay(state, a.overlay.as_ref()));
    let conn_attempt = match session.snapshot.connection {
        akort_client::ConnectionState::Reconnecting { attempt } if state.accepts_reconnecting() => {
            Some(attempt)
        }
        _ => None,
    };
    let show_reconnecting = wire_overlay.is_some() || conn_attempt.is_some();
    let reconnect_attempt = root_agent
        .and_then(|a| a.overlay.as_ref())
        .map(|o| o.attempt)
        .or(conn_attempt);

    let mut left = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            components::text(theme::size::CHROME + bump, theme::INK, "Coordinator")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(components::status_badge(state));
    if show_reconnecting {
        left = left.child(components::reconnecting_badge(reconnect_attempt));
    }

    let pills = [
        ("jump-decisions", "Decisions", JumpFilter::Decisions),
        ("jump-errors", "Errors", JumpFilter::Errors),
        ("jump-latest", "Latest", JumpFilter::Latest),
    ];
    let right = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .children(pills.into_iter().map(|(id, label, filter)| {
            let active = active_filter == filter;
            let ui_clone = ui.cloned();
            let pill = div()
                .id(id)
                .flex()
                .items_center()
                .h(px(22.0))
                .px(px(8.0))
                .rounded(px(5.0))
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(if active { theme::INK } else { theme::MUTED })
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if let Some(ui_entity) = &ui_clone {
                        ui_entity.update(cx, |s, cx| {
                            s.jump_filter = filter;
                            cx.notify();
                        });
                    }
                }));
            if active {
                pill.bg(theme::RAISED)
            } else {
                pill.hover(|s| s.text_color(theme::BODY).bg(theme::PANEL))
            }
        }));

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .size_full()
        .px(px(16.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(left)
        .child(right)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_reading_area(
    session: &DesktopSession,
    layout: &LayoutRects,
    thread_id: &str,
    jump_filter: JumpFilter,
    expanded_waves: &HashSet<String>,
    ui: Option<&Entity<CoordinatorUiState>>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let thread_col = render_thread_column(
        session,
        layout,
        thread_id,
        jump_filter,
        expanded_waves,
        ui,
        cx,
    );

    div()
        .flex()
        .flex_row()
        .size_full()
        .min_w_0()
        .bg(theme::BG)
        .overflow_hidden()
        .child(thread_col)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_thread_column(
    session: &DesktopSession,
    layout: &LayoutRects,
    thread_id: &str,
    jump_filter: JumpFilter,
    expanded_waves: &HashSet<String>,
    ui: Option<&Entity<CoordinatorUiState>>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let is_guided = session.density == DensityMode::Guided && layout.mode != LayoutMode::Wide;
    let is_dense = !is_guided;
    let is_portrait = layout.mode == LayoutMode::Portrait;
    let mut col = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(12.0));

    if is_portrait && let Some(bar) = render_needs_you_strip(session, bump, cx) {
        col = col.child(bar);
    }

    if is_guided {
        let root_id = session.coordinator_agent_id().unwrap_or_default();
        let focus_ids: Vec<String> = tree::guided_focus_ids(&session.snapshot.agents, &root_id)
            .into_iter()
            .filter(|id| *id != root_id)
            .collect();
        let titles: Vec<&str> = focus_ids
            .iter()
            .filter_map(|id| session.agent(id).map(|a| a.title.as_str()))
            .collect();
        let opener = if titles.is_empty() {
            "Planning the first wave. I'll check in once the contract is ready or if I need a decision.".to_owned()
        } else {
            format!(
                "Starting with {}. I'll check in once the contract is ready or if I need a decision.",
                titles.join(" and ")
            )
        };
        col = col
            .child(render_message_block(
                "You",
                "10:23",
                "Ship live courier tracking on iOS and Android without breaking offline replay. Keep the map responsive when pings spike.",
                true,
                None,
                bump,
            ))
            .child(render_message_block(
                "Coordinator",
                "10:24",
                &opener,
                false,
                None,
                bump,
            ));
        for agent_id in &focus_ids {
            if let Some(card) = render_spawn_card(session, agent_id, bump, cx) {
                col = col.child(card);
            }
        }

        for extra in extra_live_messages(session, thread_id) {
            col = col.child(render_message_block("You", "now", &extra, true, None, bump));
        }
    } else {
        if jump_filter != JumpFilter::Errors {
            col = col
                .child(render_folded_wave(
                    session,
                    thread_id,
                    WAVE_01,
                    "01 Location events · 38 turns",
                    "3/3 done",
                    expanded_waves.contains(WAVE_01),
                    ui,
                    bump,
                    cx,
                ))
                .child(render_folded_wave(
                    session,
                    thread_id,
                    WAVE_02,
                    "02 Map prototype · 62 turns",
                    "4/4 done",
                    expanded_waves.contains(WAVE_02),
                    ui,
                    bump,
                    cx,
                ));
        }

        let (w3_done, w3_req) = session
            .snapshot
            .waves
            .get(WAVE_03)
            .map_or((4, 6), |w| (w.finished_count, w.required_count));
        col = col.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .gap(px(8.0))
                .pt(px(2.0))
                .child(
                    components::mono(theme::size::MONO_COUNTER + bump, theme::ACCENT, "03")
                        .flex_none(),
                )
                .child(
                    components::text(theme::size::SECTION + bump, theme::ACCENT, "LIVE UPDATES")
                        .font_weight(FontWeight::SEMIBOLD)
                        .flex_none(),
                )
                .child(div().flex_1().min_w(px(8.0)).h(px(1.0)).bg(theme::HAIRLINE))
                .child(
                    components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::TERTIARY,
                        format!("{w3_done}/{w3_req} leads done · Barrier armed"),
                    )
                    .min_w_0()
                    .truncate(),
                ),
        );

        if jump_filter == JumpFilter::Errors {
            col = col.child(render_rollover_line(session, bump));
        } else {
            col = col
                .child(render_message_block(
                    "You",
                    "10:23",
                    "Ship live courier tracking on iOS and Android without breaking offline replay. Keep the map responsive when pings spike.",
                    true,
                    None,
                    bump,
                ))
                .child(render_message_block(
                    "Coordinator",
                    "10:24",
                    "Splitting into Wave 03: Location stream, Map view, Client, Events, and Replay tests. I'll hold the barrier until all leads report back and flag any API contract questions.",
                    false,
                    None,
                    bump,
                ));

            if jump_filter != JumpFilter::Decisions {
                let spawn_ids = wave_spawn_agent_ids(session, thread_id, is_dense);
                for agent_id in spawn_ids {
                    if let Some(card) = render_spawn_card(session, &agent_id, bump, cx) {
                        col = col.child(card);
                    }
                }
                col = col.child(render_rollover_line(session, bump));
            }

            if is_dense {
                col = col.child(render_message_block(
                    "Coordinator",
                    "10:47",
                    "Wave 03 · 4/6 leads done · Barrier armed. Map view rolled over cleanly to North; Location stream is waiting on the refresh cadence.",
                    false,
                    Some("Replay evidence · 8 cases"),
                    bump,
                ));
            }

            for extra in extra_live_messages(session, thread_id) {
                col = col.child(render_message_block("You", "now", &extra, true, None, bump));
            }
        }
    }

    div()
        .id("coordinator-thread")
        .flex_1()
        .min_w_0()
        .w_full()
        .h_full()
        .overflow_hidden()
        .overflow_y_scroll()
        .child(col)
        .into_any_element()
}

fn render_needs_you_strip(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Option<AnyElement> {
    let open = session.snapshot.open_requests();
    let count = open.len();
    let request = open.into_iter().next()?;
    let source = session
        .agent(&request.source_id)
        .map_or("Location stream", |a| a.title.as_str());
    let summary = format!("{count} Needs you · {source}");
    let amber = AgentState::NeedsYou.color();

    Some(
        div()
            .id("coordinator-needs-you-strip")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .h(px(NEEDS_YOU_STRIP_H))
            .overflow_hidden()
            .gap(px(8.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .bg(theme::STATUS_WARN)
            .border_1()
            .border_color(amber.alpha(0.45))
            .hover(|s| s.border_color(amber))
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .child(components::icon(
                        AgentState::NeedsYou.icon_name(),
                        13.0,
                        amber,
                    ))
                    .child(
                        components::text(theme::size::CHROME_SMALL + bump, theme::INK, summary)
                            .font_weight(FontWeight::MEDIUM)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    ),
            )
            .child(components::icon("chevron-right", 14.0, amber))
            .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                s.set_tab(PanelTab::NeedsYou, cx);
            }))
            .into_any_element(),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_folded_wave(
    session: &DesktopSession,
    thread_id: &str,
    wave_id: &str,
    title: &str,
    summary: &str,
    expanded: bool,
    ui: Option<&Entity<CoordinatorUiState>>,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let ui_clone = ui.cloned();
    let wid = wave_id.to_owned();
    let row = div()
        .id(SharedString::from(format!("folded-wave-{wave_id}")))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap(px(8.0))
        .h(px(29.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(theme::NAV)
        .border_1()
        .border_color(theme::HAIRLINE)
        .hover(|s| s.border_color(theme::LINE))
        .cursor_pointer()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .overflow_hidden()
                .gap(px(8.0))
                .child(components::icon(
                    if expanded {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    13.0,
                    theme::TERTIARY,
                ))
                .child(
                    components::text(
                        theme::size::CHROME_SMALL + bump,
                        theme::MUTED,
                        title.to_owned(),
                    )
                    .min_w_0()
                    .truncate(),
                ),
        )
        .child(
            components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::TERTIARY,
                summary.to_owned(),
            )
            .flex_none(),
        )
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            if let Some(ui_entity) = &ui_clone {
                ui_entity.update(cx, |s, cx| {
                    s.toggle_wave(&wid);
                    cx.notify();
                });
            }
        }));

    if !expanded {
        return row.into_any_element();
    }

    let mut turns: Vec<String> = session
        .snapshot
        .transcript
        .values()
        .filter(|item| item.thread_id == thread_id && item.wave_id == wave_id)
        .filter_map(|item| match &item.body {
            Some(v1::transcript_item::Body::Text(seg)) => Some(seg.text.clone()),
            _ => None,
        })
        .collect();
    let total = turns.len();
    let truncated = total.saturating_sub(EXPANDED_WAVE_LIMIT);
    turns.truncate(EXPANDED_WAVE_LIMIT);

    let mut list =
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .pl(px(18.0))
            .pr(px(10.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .bg(theme::PANEL)
            .border_1()
            .border_color(theme::HAIRLINE)
            .children(turns.into_iter().map(|line| {
                components::text(theme::size::CHROME_SMALL + bump, theme::MUTED, line)
            }));
    if truncated > 0 {
        list = list.child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::TERTIARY,
            format!("{truncated} more earlier turns in {wave_id}"),
        ));
    }

    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(row)
        .child(list)
        .into_any_element()
}

fn render_message_block(
    author: &str,
    time: &str,
    body: &str,
    is_user: bool,
    evidence_chip: Option<&str>,
    bump: f32,
) -> AnyElement {
    let avatar = if is_user {
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(MESSAGE_AVATAR_SIZE))
            .rounded_full()
            .bg(theme::RAISED)
            .border_1()
            .border_color(theme::CARD_EDGE)
            .font_family(theme::FONT_SANS)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::INK)
            .child("JD")
    } else {
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(MESSAGE_AVATAR_SIZE))
            .rounded_full()
            .bg(theme::STATUS_PURPLE)
            .border_1()
            .border_color(theme::ACCENT.alpha(0.35))
            .child(components::icon("orbit", 15.0, theme::ACCENT))
    };

    let mut content = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(px(8.0))
                .child(
                    components::text(
                        theme::size::CHROME + bump,
                        if is_user { theme::INK } else { theme::ACCENT },
                        author.to_owned(),
                    )
                    .font_weight(FontWeight::SEMIBOLD),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    time.to_owned(),
                )),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .text_size(px(MESSAGE_TEXT_SIZE + bump))
                .line_height(px(MESSAGE_LINE_HEIGHT + bump))
                .text_color(if is_user { theme::INK } else { theme::BODY })
                .child(body.to_owned()),
        );

    if let Some(chip) = evidence_chip {
        content = content.child(
            div().flex().flex_row().items_center().pt(px(2.0)).child(
                div()
                    .flex()
                    .items_center()
                    .h(px(22.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .bg(theme::RAISED)
                    .border_1()
                    .border_color(theme::LINE)
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::BODY,
                        chip.to_owned(),
                    )),
            ),
        );
    }

    div()
        .flex()
        .flex_row()
        .items_start()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap(px(10.0))
        .child(avatar)
        .child(content)
        .into_any_element()
}

fn wave_spawn_agent_ids(session: &DesktopSession, thread_id: &str, is_dense: bool) -> Vec<String> {
    timeline_spawn_agent_ids(&session.snapshot, thread_id, is_dense)
}

fn timeline_spawn_agent_ids(
    snapshot: &StoreSnapshot,
    thread_id: &str,
    is_dense: bool,
) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut spawns: Vec<(u64, &str)> = snapshot
        .transcript
        .values()
        .filter(|item| item.thread_id == thread_id && item.wave_id == WAVE_03)
        .filter_map(|item| match &item.body {
            Some(v1::transcript_item::Body::Spawn(notice)) => {
                Some((item.ordinal, notice.child_agent_id.as_str()))
            }
            _ => None,
        })
        .collect();
    spawns.sort_by_key(|(ordinal, _)| *ordinal);

    for (_, child_id) in spawns {
        if snapshot.agents.contains_key(child_id) && !ids.iter().any(|id| id == child_id) {
            ids.push(child_id.to_owned());
        }
    }
    if ids.is_empty() {
        for fallback in [
            AGENT_LOCATION_STREAM,
            AGENT_MAP_VIEW,
            AGENT_EVENTS,
            AGENT_ROUTE_REPLAY,
        ] {
            if snapshot.agents.contains_key(fallback) && !ids.iter().any(|id| id == fallback) {
                ids.push(fallback.to_owned());
            }
        }
    } else if snapshot.agents.contains_key(AGENT_LOCATION_STREAM)
        && !ids.iter().any(|id| id == AGENT_LOCATION_STREAM)
    {
        ids.insert(0, AGENT_LOCATION_STREAM.to_owned());
    }
    let cap = if is_dense { 4 } else { 3 };
    ids.truncate(cap);
    ids
}

fn spawn_card_progress(state: AgentState, density: DensityMode) -> f32 {
    match state {
        AgentState::Done => 1.0,
        AgentState::Running => {
            if density == DensityMode::Guided {
                0.35
            } else {
                0.68
            }
        }
        AgentState::NeedsYou => 0.72,
        AgentState::Waiting => 0.50,
        AgentState::Queued => 0.15,
        AgentState::Failed | AgentState::Stopped => 0.25,
    }
}

fn render_spawn_card(
    session: &DesktopSession,
    agent_id: &str,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Option<AnyElement> {
    let agent = session.agent(agent_id)?;
    let state = DesktopSession::agent_state(agent).unwrap_or(AgentState::Waiting);
    let selected = session.selected_agent_id.as_deref() == Some(agent_id);
    let overlay = theme::reconnecting_overlay(state, agent.overlay.as_ref());
    let role_label = capitalize_role(&agent.role_key);
    let stage_text = if session.density == DensityMode::Guided {
        "Stage 1/4"
    } else {
        "Stage 4/6"
    };
    let route_label = agent_route_summary(session, agent_id);
    let subtitle = format!("{role_label} · {stage_text} · {route_label}");
    let target_id = agent_id.to_owned();

    let mut right = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(components::status_badge(state));
    if overlay.is_some() {
        let attempt = agent.overlay.as_ref().map(|o| o.attempt);
        right = right.child(components::reconnecting_badge(attempt));
    }
    right = right.child(components::icon("chevron-right", 14.0, theme::TERTIARY));

    let card = div()
        .id(SharedString::from(format!("spawn-card-{agent_id}")))
        .flex()
        .flex_col()
        .justify_between()
        .w_full()
        .min_w_0()
        .h(px(SPAWN_CARD_H))
        .overflow_hidden()
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if selected {
            theme::ACCENT
        } else {
            theme::HAIRLINE
        })
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .cursor_pointer()
        .child(
            div()
                .flex_1()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .gap(px(10.0))
                .px(px(12.0))
                .child(components::role_tile(&agent.role_key).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .overflow_hidden()
                        .child(
                            components::title(theme::size::NODE_TITLE + bump, agent.title.clone())
                                .w_full()
                                .min_w_0()
                                .truncate(),
                        )
                        .child(
                            components::metadata(theme::size::CHROME_SMALL + bump, subtitle)
                                .w_full()
                                .min_w_0()
                                .truncate(),
                        ),
                )
                .child(right),
        )
        .child(components::progress_bar(
            spawn_card_progress(state, session.density),
            state.color(),
        ))
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            s.open_agent_inline_by_id(&target_id, cx);
        }));

    Some(card.into_any_element())
}

fn render_rollover_line(session: &DesktopSession, bump: f32) -> AnyElement {
    let text = session
        .snapshot
        .route_events
        .values()
        .find(|e| e.kind == Some(v1::RouteEventKind::Rollover as i32))
        .map(|event| {
            let agent = session
                .agent(&event.agent_id)
                .map_or("Map view", |a| a.title.as_str());
            let from = account_short_name(&event.from_account_key);
            let to = account_short_name(&event.to_account_key);
            format!("10:42 {from} hit its 5h limit. {agent} rolled over to {to} automatically.")
        })
        .unwrap_or_else(|| {
            "10:42 Studio hit its 5h limit. Map view rolled over to North automatically.".to_owned()
        });

    div()
        .flex()
        .flex_row()
        .items_start()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap(px(8.0))
        .px(px(4.0))
        .py(px(2.0))
        .child(div().pt(px(2.0)).flex_none().child(components::icon(
            "arrow-left-right",
            13.0,
            AgentState::Waiting.color(),
        )))
        .child(
            components::text(theme::size::CHROME + bump, theme::MUTED, text)
                .flex_1()
                .min_w_0()
                .overflow_hidden(),
        )
        .into_any_element()
}

fn render_queue_section(
    session: &DesktopSession,
    entries: &[akort_client::QueueEntry],
    editor_open: bool,
    ui: Option<&Entity<CoordinatorUiState>>,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let count = entries.len();
    let ui_clone = ui.cloned();
    let summary_row = div()
        .id("coordinator-queue-summary")
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(4.0))
        .py(px(3.0))
        .cursor_pointer()
        .child(components::icon(
            if editor_open {
                "chevron-down"
            } else {
                "chevron-right"
            },
            13.0,
            AgentState::Queued.color(),
        ))
        .child(
            components::text(
                theme::size::CHROME + bump,
                AgentState::Queued.color(),
                format!("{count} Queued · Edit queue"),
            )
            .font_weight(FontWeight::MEDIUM),
        )
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            if let Some(ui_entity) = &ui_clone {
                ui_entity.update(cx, |s, cx| {
                    s.queue_editor_open = !s.queue_editor_open;
                    cx.notify();
                });
            }
        }));

    if !editor_open {
        return summary_row.into_any_element();
    }

    let mut list = div()
        .id("coordinator-queue-list")
        .flex()
        .flex_col()
        .gap(px(6.0))
        .max_h(px(180.0))
        .overflow_y_scroll()
        .p(px(10.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::LINE);

    for (idx, entry) in entries.iter().enumerate() {
        let label = entry
            .text
            .clone()
            .unwrap_or_else(|| queue_fallback_label(&entry.item_id, idx));
        let item_id_hold = entry.item_id.clone();
        let next_held = !entry.held;
        let item_id_rm = entry.item_id.clone();
        let store_hold = session.store.clone();
        let rt_hold = session.rt.clone();
        let store_rm = session.store.clone();
        let rt_rm = session.rt.clone();

        list = list.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(theme::RAISED)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .overflow_hidden()
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            AgentState::Queued.color(),
                            format!("{}", idx + 1),
                        ))
                        .child(
                            components::text(
                                theme::size::CHROME_SMALL + bump,
                                if entry.held {
                                    theme::TERTIARY
                                } else {
                                    theme::BODY
                                },
                                if entry.held {
                                    format!("{label} (held)")
                                } else {
                                    label
                                },
                            )
                            .truncate(),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            components::secondary_button(
                                SharedString::from(format!("q-hold-{idx}")),
                                if entry.held { "Release" } else { "Hold" },
                            )
                            .h(px(24.0))
                            .px(px(8.0))
                            .on_click(cx.listener(
                                move |_, _: &ClickEvent, _, _| {
                                    let rpc = store_hold
                                        .edit_queue(&item_id_hold, QueueEdit::SetHeld(next_held));
                                    rt_hold.spawn(rpc);
                                },
                            )),
                        )
                        .child(
                            components::secondary_button(
                                SharedString::from(format!("q-steer-{idx}")),
                                "Steer Now",
                            )
                            .h(px(24.0))
                            .px(px(8.0))
                            .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.steer_now(cx))),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("q-rm-{idx}")))
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(24.0))
                                .rounded(px(7.0))
                                .bg(theme::PANEL)
                                .border_1()
                                .border_color(theme::CARD_EDGE)
                                .text_color(theme::BODY)
                                .hover(|s| s.text_color(theme::DANGER).border_color(theme::DANGER))
                                .cursor_pointer()
                                .child(components::icon("x", 12.0, theme::BODY))
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, _| {
                                    let rpc = store_rm.edit_queue(&item_id_rm, QueueEdit::Remove);
                                    rt_rm.spawn(rpc);
                                })),
                        ),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(summary_row)
        .child(list)
        .into_any_element()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ComposerKeyOutcome {
    Bubble,
    MoveCursor(usize),
    Update { draft: String, cursor: usize },
    Submit,
    Ignore,
}

fn is_global_shortcut_keystroke(keystroke: &Keystroke) -> bool {
    if keystroke.key == "escape" {
        return true;
    }
    if keystroke.modifiers.control || keystroke.modifiers.platform {
        return matches!(
            keystroke.key.as_str(),
            "k" | "b" | "1" | "2" | "3" | "4" | "5" | "6"
        );
    }
    false
}

fn is_paste_keystroke(keystroke: &Keystroke) -> bool {
    (keystroke.modifiers.control || keystroke.modifiers.platform)
        && !keystroke.modifiers.alt
        && keystroke.key.eq_ignore_ascii_case("v")
}

fn apply_coordinator_composer_key(
    draft: &str,
    cursor: usize,
    keystroke: &Keystroke,
    clipboard_text: Option<&str>,
) -> ComposerKeyOutcome {
    if is_global_shortcut_keystroke(keystroke) {
        return ComposerKeyOutcome::Bubble;
    }
    let cursor = clamp_cursor(draft, cursor);
    if is_paste_keystroke(keystroke) {
        let Some(raw) = clipboard_text else {
            return ComposerKeyOutcome::MoveCursor(cursor);
        };
        let sanitized: String = raw
            .replace("\r\n", " ")
            .replace(['\r', '\n'], " ")
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        if sanitized.is_empty() {
            return ComposerKeyOutcome::MoveCursor(cursor);
        }
        let mut next = String::with_capacity(draft.len() + sanitized.len());
        next.push_str(&draft[..cursor]);
        next.push_str(&sanitized);
        next.push_str(&draft[cursor..]);
        return ComposerKeyOutcome::Update {
            draft: next,
            cursor: cursor + sanitized.len(),
        };
    }
    if keystroke.modifiers.control || keystroke.modifiers.platform {
        return ComposerKeyOutcome::Bubble;
    }
    match keystroke.key.as_str() {
        "left" => ComposerKeyOutcome::MoveCursor(prev_char_boundary(draft, cursor)),
        "right" => ComposerKeyOutcome::MoveCursor(next_char_boundary(draft, cursor)),
        "home" => ComposerKeyOutcome::MoveCursor(0),
        "end" => ComposerKeyOutcome::MoveCursor(draft.len()),
        "backspace" => {
            if cursor == 0 {
                return ComposerKeyOutcome::MoveCursor(0);
            }
            let prev = prev_char_boundary(draft, cursor);
            let mut next = String::with_capacity(draft.len() - (cursor - prev));
            next.push_str(&draft[..prev]);
            next.push_str(&draft[cursor..]);
            ComposerKeyOutcome::Update {
                draft: next,
                cursor: prev,
            }
        }
        "delete" => {
            if cursor >= draft.len() {
                return ComposerKeyOutcome::MoveCursor(cursor);
            }
            let next_pos = next_char_boundary(draft, cursor);
            let mut next = String::with_capacity(draft.len() - (next_pos - cursor));
            next.push_str(&draft[..cursor]);
            next.push_str(&draft[next_pos..]);
            ComposerKeyOutcome::Update {
                draft: next,
                cursor,
            }
        }
        "enter" if !keystroke.modifiers.shift => ComposerKeyOutcome::Submit,
        "space" if keystroke.key_char.is_none() => {
            let mut next = String::with_capacity(draft.len() + 1);
            next.push_str(&draft[..cursor]);
            next.push(' ');
            next.push_str(&draft[cursor..]);
            ComposerKeyOutcome::Update {
                draft: next,
                cursor: cursor + 1,
            }
        }
        _ => {
            if let Some(ch) = keystroke.key_char.as_deref()
                && !ch.is_empty()
                && !ch.chars().any(char::is_control)
            {
                let mut next = String::with_capacity(draft.len() + ch.len());
                next.push_str(&draft[..cursor]);
                next.push_str(ch);
                next.push_str(&draft[cursor..]);
                return ComposerKeyOutcome::Update {
                    draft: next,
                    cursor: cursor + ch.len(),
                };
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
                let mut next = String::with_capacity(draft.len() + inserted.len());
                next.push_str(&draft[..cursor]);
                next.push_str(&inserted);
                next.push_str(&draft[cursor..]);
                return ComposerKeyOutcome::Update {
                    draft: next,
                    cursor: cursor + inserted.len(),
                };
            }
            ComposerKeyOutcome::Ignore
        }
    }
}

fn coordinator_queue_is_primary_for(
    active_tab: PanelTab,
    inline_agent_open: bool,
    overlay_owns_focus: bool,
    settings_or_management_open: bool,
    standalone_popout: bool,
) -> bool {
    let panel_owns_primary = !standalone_popout
        && (inline_agent_open || active_tab == PanelTab::NeedsYou || settings_or_management_open);
    !overlay_owns_focus && !panel_owns_primary
}

fn coordinator_queue_is_primary(session: &DesktopSession, standalone_popout: bool) -> bool {
    let overlay_owns_focus = if standalone_popout {
        false
    } else {
        session.main_window_overlay_open()
    };
    let settings_or_management_open = session.settings_open || session.active_management.is_some();
    coordinator_queue_is_primary_for(
        session.active_tab,
        session.inline_agent.is_some(),
        overlay_owns_focus,
        settings_or_management_open,
        standalone_popout,
    )
}

fn render_composer(
    session: &DesktopSession,
    layout: &LayoutRects,
    target_agent_id: &str,
    standalone_popout: bool,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let draft = session.composer_draft.clone();
    let route_pill_label = composer_route_pill_label(session, target_agent_id);
    let queue_is_primary = coordinator_queue_is_primary(session, standalone_popout);
    let stop_target = target_agent_id.to_owned();

    let composer_key = if standalone_popout {
        format!("popout:{target_agent_id}")
    } else {
        "coordinator".to_owned()
    };
    let focus_handle = if standalone_popout {
        popout_composer_focus_handle(target_agent_id, cx)
    } else {
        coordinator_composer_focus_handle(cx)
    };
    let cursor = coordinator_composer_cursor(&composer_key, &draft, cx);
    let font_size = theme::type_px(theme::size::CONVERSATION, bump);

    let queue_cta = if queue_is_primary {
        components::primary_button("composer-queue", "Queue")
    } else {
        components::secondary_button("composer-queue", "Queue")
            .bg(theme::RAISED)
            .border_color(theme::HAIRLINE)
            .text_color(theme::INK)
    }
    .flex_none()
    .w(px(77.0))
    .h(px(28.0))
    .px(px(10.0))
    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.send_or_queue_draft(cx)));

    let controls_left = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .gap(px(6.0))
        .child(
            div()
                .id("composer-route-pill")
                .min_w_0()
                .flex_shrink(1.0)
                .overflow_hidden()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .h(px(28.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .bg(theme::RAISED)
                .border_1()
                .border_color(if session.route_picker_open {
                    theme::ACCENT
                } else {
                    theme::LINE
                })
                .hover(|s| s.border_color(theme::HOVER_EDGE))
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(theme::BODY)
                .cursor_pointer()
                .child(div().min_w_0().truncate().child(route_pill_label))
                .child(components::icon("chevron-down", 12.0, theme::TERTIARY))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.route_picker_open = !s.route_picker_open;
                    cx.notify();
                })),
        )
        .child(
            div()
                .id("composer-steer-mode")
                .flex_none()
                .flex()
                .items_center()
                .h(px(28.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(theme::MUTED)
                .cursor_pointer()
                .child(if session.composer_steer_native {
                    "Native"
                } else {
                    "Safe restart"
                })
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.composer_steer_native = !s.composer_steer_native;
                    cx.notify();
                })),
        );

    let controls_right = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            components::danger_button("composer-stop", "Stop")
                .flex_none()
                .h(px(28.0))
                .px(px(10.0))
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.stop_agent(&stop_target, cx);
                })),
        )
        .child(
            components::secondary_button("composer-steer", "Steer")
                .flex_none()
                .h(px(28.0))
                .px(px(10.0))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.steer_now(cx))),
        )
        .child(queue_cta);

    let focus_input = focus_handle.clone();
    let focus_caret = focus_handle.clone();
    let key_composer_id = composer_key.clone();
    let scroll_key = composer_key.clone();
    let canvas_draft = draft.clone();

    let mut input_row = div()
        .id(SharedString::from(format!("composer-input-{composer_key}")))
        .w_full()
        .min_w_0()
        .h(px(22.0))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .cursor_text()
        .text_size(font_size)
        .text_color(if draft.is_empty() {
            theme::TERTIARY
        } else {
            theme::INK
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_, _: &MouseDownEvent, window, cx| {
                focus_input.focus(window, cx);
                cx.notify();
            }),
        );

    if draft.is_empty() {
        let caret = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if focus_caret.is_focused(window) {
                    window.paint_quad(fill(bounds, theme::FOCUS));
                }
            },
        )
        .w(px(1.5))
        .h(px(16.0))
        .flex_none();
        input_row = input_row.child(caret).child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child("Message the Coordinator"),
        );
    } else {
        let line_height = px(20.0 + bump);
        let text_canvas = canvas(
            move |bounds, window, cx| {
                let display = single_line_display_text(&canvas_draft);
                let run = TextRun {
                    len: display.len(),
                    font: window.text_style().font(),
                    color: theme::INK.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window.text_system().shape_line(
                    SharedString::from(display),
                    font_size,
                    &[run],
                    None,
                );
                let caret_x = f32::from(shaped.x_for_index(cursor));
                let line_width = f32::from(shaped.width);
                let viewport_width = f32::from(bounds.size.width).max(1.0);
                let prev_scroll = coordinator_composer_scroll_x(&scroll_key, &canvas_draft, cx);
                let scroll_x =
                    compute_composer_scroll_x(prev_scroll, caret_x, line_width, viewport_width);
                set_coordinator_composer_scroll_x(&scroll_key, scroll_x, cx);
                let focused = focus_caret.is_focused(window);
                (shaped, caret_x, scroll_x, focused)
            },
            move |bounds, (shaped, caret_x, scroll_x, focused), window, cx| {
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    let text_y =
                        bounds.origin.y + ((bounds.size.height - line_height) * 0.5).max(px(0.0));
                    let _ = shaped.paint(
                        point(bounds.origin.x - px(scroll_x), text_y),
                        line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                    if focused {
                        let caret_h = px(16.0);
                        let caret_y =
                            bounds.origin.y + ((bounds.size.height - caret_h) * 0.5).max(px(0.0));
                        let max_x = (f32::from(bounds.size.width) - 1.5).max(0.0);
                        let visible_x = (caret_x - scroll_x).clamp(0.0, max_x);
                        window.paint_quad(fill(
                            Bounds::new(
                                point(bounds.origin.x + px(visible_x), caret_y),
                                size(px(1.5), caret_h),
                            ),
                            theme::FOCUS,
                        ));
                    }
                });
            },
        )
        .w_full()
        .h_full();
        input_row = input_row.child(text_canvas);
    }

    let focus_container = focus_handle.clone();
    div()
        .id(SharedString::from(format!("composer-box-{composer_key}")))
        .track_focus(&focus_handle)
        .flex()
        .flex_col()
        .justify_between()
        .size_full()
        .overflow_hidden()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(layout.composer_radius))
        .bg(theme::COMPOSER)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .focus(|s| s.border_color(theme::FOCUS))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_, _: &MouseDownEvent, window, cx| {
                focus_container.focus(window, cx);
                cx.notify();
            }),
        )
        .on_key_down(cx.listener(move |s, event: &KeyDownEvent, _, cx| {
            let clipboard_text = is_paste_keystroke(&event.keystroke)
                .then(|| cx.read_from_clipboard().and_then(|item| item.text()))
                .flatten();
            let cursor = coordinator_composer_cursor(&key_composer_id, &s.composer_draft, cx);
            match apply_coordinator_composer_key(
                &s.composer_draft,
                cursor,
                &event.keystroke,
                clipboard_text.as_deref(),
            ) {
                ComposerKeyOutcome::Bubble | ComposerKeyOutcome::Ignore => {}
                ComposerKeyOutcome::MoveCursor(next_cursor) => {
                    set_coordinator_composer_cursor(
                        &key_composer_id,
                        &s.composer_draft,
                        next_cursor,
                        cx,
                    );
                    cx.notify();
                    cx.stop_propagation();
                }
                ComposerKeyOutcome::Update { draft, cursor } => {
                    set_coordinator_composer_cursor(&key_composer_id, &draft, cursor, cx);
                    s.set_composer_draft(draft, cx);
                    cx.stop_propagation();
                }
                ComposerKeyOutcome::Submit => {
                    if !s.composer_draft.trim().is_empty() {
                        set_coordinator_composer_cursor(&key_composer_id, "", 0, cx);
                        s.send_or_queue_draft(cx);
                        cx.stop_propagation();
                    }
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

fn extra_live_messages(session: &DesktopSession, thread_id: &str) -> Vec<String> {
    session
        .snapshot
        .transcript
        .values()
        .filter(|item| item.thread_id == thread_id && item.wave_id == WAVE_03)
        .filter_map(|item| match &item.body {
            Some(v1::transcript_item::Body::Text(seg))
                if !seg.text.starts_with("Wave 03 · Live updates") =>
            {
                Some(seg.text.clone())
            }
            _ => None,
        })
        .collect()
}

fn composer_route_pill_label(session: &DesktopSession, agent_id: &str) -> String {
    if let Some(pin) = session
        .snapshot
        .pins
        .values()
        .find(|p| p.agent_id == agent_id)
        && let Some(route) = &pin.route
    {
        return format!(
            "{} · {}",
            harness_display(&route.harness_key),
            model_display(&route.model_key),
        );
    }
    "Codex · GPT-5".to_owned()
}

fn agent_route_summary(session: &DesktopSession, agent_id: &str) -> String {
    if let Some(pin) = session
        .snapshot
        .pins
        .values()
        .find(|p| p.agent_id == agent_id)
        && let Some(route) = &pin.route
    {
        return format!(
            "{} / {}",
            harness_display(&route.harness_key),
            account_short_name(&pin.account_key)
        );
    }
    match agent_id {
        AGENT_LOCATION_STREAM | AGENT_COORDINATOR => "Claude / Team".to_owned(),
        AGENT_MAP_VIEW => "Codex / North".to_owned(),
        _ => "Codex / North".to_owned(),
    }
}

fn harness_display(key: &str) -> &'static str {
    match key {
        "claude" => "Claude",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "opencode" => "OpenCode",
        "local-v1" => "Local /v1",
        _ => "Codex",
    }
}

fn model_display(key: &str) -> &'static str {
    match key {
        "claude-opus" => "Opus",
        "gpt-5" => "GPT-5",
        "neon" => "Neon",
        "qwen4-35b-a3b" => "Qwen4-35B",
        _ => "GPT-5",
    }
}

fn account_short_name(key: &str) -> &'static str {
    match key {
        ACCOUNT_NORTH => "North",
        ACCOUNT_CODEX_STUDIO => "Studio",
        ACCOUNT_CODEX_TEAM | ACCOUNT_CLAUDE_TEAM => "Team",
        ACCOUNT_CLAUDE_MAX => "Max",
        _ => "North",
    }
}

fn capitalize_role(role: &str) -> &'static str {
    match role {
        "coordinator" | "root" => "Coordinator",
        "lead" => "Lead",
        "worker" | "build" | "builder" | "implementer" => "Builder",
        "reviewer" | "review" => "Reviewer",
        "watcher" => "Watcher",
        "tester" | "verify" => "Verify",
        _ => "Agent",
    }
}

fn queue_fallback_label(item_id: &str, idx: usize) -> String {
    match item_id {
        "queue-001" => "Add a fallback marker test".to_owned(),
        "queue-002" => "Summarize Wave 03 when the barrier wakes".to_owned(),
        _ => format!("Queued message {}", idx + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AssetSource, Modifiers};

    #[test]
    fn zero_left_wave_gutter_width_in_all_modes() {
        let modes = [
            LayoutMode::Portrait,
            LayoutMode::Laptop,
            LayoutMode::Expanded,
            LayoutMode::Wide,
        ];
        let densities = [DensityMode::Guided, DensityMode::Dense];
        for mode in modes {
            for density in densities {
                assert_eq!(left_wave_gutter_width(mode, density), 0.0);
            }
        }
    }

    #[test]
    fn spawn_cards_render_once_in_timeline_order_with_no_leading_strip() {
        let mut snapshot = StoreSnapshot::default();
        let agents = std::sync::Arc::make_mut(&mut snapshot.agents);
        for (id, title) in [
            (AGENT_LOCATION_STREAM, "Location stream"),
            (AGENT_MAP_VIEW, "Map view"),
            (AGENT_EVENTS, "Events"),
        ] {
            agents.insert(
                id.to_owned(),
                v1::Agent {
                    title: title.to_owned(),
                    ..Default::default()
                },
            );
        }

        let transcript = std::sync::Arc::make_mut(&mut snapshot.transcript);
        let spawns = [
            ("item-3", 30_u64, AGENT_EVENTS),
            ("item-1", 10_u64, AGENT_LOCATION_STREAM),
            ("item-2", 20_u64, AGENT_MAP_VIEW),
            ("item-dup", 25_u64, AGENT_MAP_VIEW),
        ];
        for (item_id, ordinal, child_id) in spawns {
            transcript.insert(
                item_id.to_owned(),
                v1::TranscriptItem {
                    thread_id: "thread-coord".to_owned(),
                    wave_id: WAVE_03.to_owned(),
                    ordinal,
                    body: Some(v1::transcript_item::Body::Spawn(v1::SpawnNotice {
                        child_agent_id: child_id.to_owned(),
                        ..Default::default()
                    })),
                    ..Default::default()
                },
            );
        }

        let ordered = timeline_spawn_agent_ids(&snapshot, "thread-coord", true);
        assert_eq!(
            ordered,
            vec![
                AGENT_LOCATION_STREAM.to_owned(),
                AGENT_MAP_VIEW.to_owned(),
                AGENT_EVENTS.to_owned(),
            ]
        );
    }

    #[test]
    fn needs_you_strip_height_is_32px() {
        assert_eq!(NEEDS_YOU_STRIP_H, 32.0);
    }

    #[test]
    fn composer_global_shortcuts_bubble_to_shell() {
        let cases = [
            ("k", Modifiers::control(), true),
            ("k", Modifiers::command(), true),
            ("b", Modifiers::control(), true),
            ("b", Modifiers::command(), true),
            ("1", Modifiers::control(), true),
            ("6", Modifiers::control(), true),
            ("1", Modifiers::command(), true),
            ("6", Modifiers::command(), true),
            ("escape", Modifiers::none(), true),
            ("v", Modifiers::control(), false),
            ("v", Modifiers::command(), false),
            ("a", Modifiers::none(), false),
            ("enter", Modifiers::none(), false),
            ("backspace", Modifiers::none(), false),
        ];
        for (key, modifiers, expected) in cases {
            let ks = Keystroke {
                modifiers,
                key: key.to_owned(),
                key_char: None,
            };
            assert_eq!(
                is_global_shortcut_keystroke(&ks),
                expected,
                "unexpected shortcut classification for {key} ({modifiers:?})"
            );
        }
    }

    #[test]
    fn coordinator_queue_primary_emphasis_toggles_off_when_inline_agent_open() {
        assert!(coordinator_queue_is_primary_for(
            PanelTab::Tree,
            false,
            false,
            false,
            false,
        ));
        assert!(!coordinator_queue_is_primary_for(
            PanelTab::NeedsYou,
            false,
            false,
            false,
            false,
        ));
        assert!(!coordinator_queue_is_primary_for(
            PanelTab::Tree,
            true,
            false,
            false,
            false,
        ));
        assert!(!coordinator_queue_is_primary_for(
            PanelTab::Tree,
            false,
            true,
            false,
            false,
        ));
        assert!(!coordinator_queue_is_primary_for(
            PanelTab::Tree,
            false,
            false,
            true,
            false,
        ));
        assert!(coordinator_queue_is_primary_for(
            PanelTab::NeedsYou,
            true,
            false,
            true,
            true,
        ));
    }

    #[gpui::test]
    fn coordinator_composer_shaped_scroll_keeps_caret_onscreen_for_wide_and_long_drafts(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, vcx) = cx.add_window_view(|_, _| gpui::Empty);
        let viewport_width = 454.0_f32;
        let max_caret_x = viewport_width - COMPOSER_CARET_PADDING;
        let font_size = px(theme::size::CONVERSATION);

        vcx.update(|window, _| {
            let shape = |draft: &str| {
                let run = TextRun {
                    len: draft.len(),
                    font: window.text_style().font(),
                    color: theme::INK.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window.text_system().shape_line(
                    SharedString::from(draft.to_owned()),
                    font_size,
                    &[run],
                    None,
                )
            };

            // 36 consecutive wide 'W' glyphs (measures wider than heuristic estimates).
            let wide_draft = "W".repeat(36);
            let wide_line = shape(&wide_draft);
            let wide_end_x = f32::from(wide_line.x_for_index(wide_draft.len()));
            let wide_scroll = compute_composer_scroll_x(
                0.0,
                wide_end_x,
                f32::from(wide_line.width),
                viewport_width,
            );
            let wide_visible_x = wide_end_x - wide_scroll;
            assert!(
                wide_visible_x >= 0.0 && wide_visible_x <= max_caret_x,
                "36x 'W' caret ({wide_visible_x}px) must stay within [0, {max_caret_x}]"
            );

            // Long 2000-character paste: single O(N) shape + O(1) scroll update.
            let long_draft: String = (0..2000)
                .map(|idx| char::from(b'a' + (idx % 26) as u8))
                .collect();
            let long_line = shape(&long_draft);
            let long_width = f32::from(long_line.width);
            assert!(long_width > viewport_width);

            let end_x = f32::from(long_line.x_for_index(long_draft.len()));
            let scroll_at_end = compute_composer_scroll_x(0.0, end_x, long_width, viewport_width);
            assert!(scroll_at_end > 0.0);
            assert!(end_x - scroll_at_end >= 0.0 && end_x - scroll_at_end <= max_caret_x);

            // Moving left shifts scroll_x left so caret stays onscreen.
            let mid_x = f32::from(long_line.x_for_index(40));
            let scroll_at_mid =
                compute_composer_scroll_x(scroll_at_end, mid_x, long_width, viewport_width);
            assert!(scroll_at_mid <= mid_x);
            assert!(mid_x - scroll_at_mid >= 0.0 && mid_x - scroll_at_mid <= max_caret_x);

            // Home returns scroll_x to 0.
            let home_x = f32::from(long_line.x_for_index(0));
            let scroll_at_home =
                compute_composer_scroll_x(scroll_at_mid, home_x, long_width, viewport_width);
            assert_eq!(scroll_at_home, 0.0);
            assert_eq!(home_x - scroll_at_home, 0.0);

            // Multi-byte UTF-8 glyphs keep caret strictly onscreen.
            let utf8_draft = "é—🚀".repeat(80);
            let utf8_line = shape(&utf8_draft);
            let utf8_end_x = f32::from(utf8_line.x_for_index(utf8_draft.len()));
            let utf8_scroll = compute_composer_scroll_x(
                0.0,
                utf8_end_x,
                f32::from(utf8_line.width),
                viewport_width,
            );
            assert!(utf8_end_x - utf8_scroll >= 0.0 && utf8_end_x - utf8_scroll <= max_caret_x);

            // Shared multiline drafts (e.g. pasted via inline Agent Chat) never panic `shape_line`
            // and preserve exact 1:1 byte offsets without mutating the underlying draft.
            let multiline = "first line\nsecond line\r\nthird line";
            let display = single_line_display_text(multiline);
            assert_eq!(display.len(), multiline.len());
            assert!(!display.contains('\n') && !display.contains('\r'));
            let multiline_line = shape(&display);
            let second_line_idx = multiline.find("second").unwrap();
            let second_x = f32::from(multiline_line.x_for_index(second_line_idx));
            let end_multiline_x = f32::from(multiline_line.x_for_index(multiline.len()));
            assert!(second_x > 0.0 && end_multiline_x >= second_x);
        });
    }

    #[test]
    fn coordinator_composer_editing_cursor_paste_and_shortcut_bubbling() {
        let key = |k: &str, ch: Option<&str>, modifiers: Modifiers| Keystroke {
            modifiers,
            key: k.to_owned(),
            key_char: ch.map(str::to_owned),
        };

        let mut draft = String::new();
        let mut cursor = 0;

        for ch in ["h", "i", "!"] {
            let out = apply_coordinator_composer_key(
                &draft,
                cursor,
                &key(ch, Some(ch), Modifiers::none()),
                None,
            );
            match out {
                ComposerKeyOutcome::Update {
                    draft: next,
                    cursor: next_cursor,
                } => {
                    draft = next;
                    cursor = next_cursor;
                }
                other => panic!("expected Update for {ch}, got {other:?}"),
            }
        }
        assert_eq!(draft, "hi!");
        assert_eq!(cursor, 3);

        // Move left once (before '!') and insert " there" via paste
        assert_eq!(
            apply_coordinator_composer_key(
                &draft,
                cursor,
                &key("left", None, Modifiers::none()),
                None
            ),
            ComposerKeyOutcome::MoveCursor(2)
        );
        cursor = 2;

        let pasted = apply_coordinator_composer_key(
            &draft,
            cursor,
            &key("v", None, Modifiers::control()),
            Some(" there\nnow"),
        );
        assert_eq!(
            pasted,
            ComposerKeyOutcome::Update {
                draft: "hi there now!".to_owned(),
                cursor: 12,
            }
        );
        if let ComposerKeyOutcome::Update {
            draft: next,
            cursor: next_cursor,
        } = pasted
        {
            draft = next;
            cursor = next_cursor;
        }

        // Backspace at cursor deletes 'w' from "now"
        let bs = apply_coordinator_composer_key(
            &draft,
            cursor,
            &key("backspace", None, Modifiers::none()),
            None,
        );
        assert_eq!(
            bs,
            ComposerKeyOutcome::Update {
                draft: "hi there no!".to_owned(),
                cursor: 11,
            }
        );
        if let ComposerKeyOutcome::Update {
            draft: next,
            cursor: next_cursor,
        } = bs
        {
            draft = next;
            cursor = next_cursor;
        }

        // Delete at cursor deletes '!'
        let del = apply_coordinator_composer_key(
            &draft,
            cursor,
            &key("delete", None, Modifiers::none()),
            None,
        );
        assert_eq!(
            del,
            ComposerKeyOutcome::Update {
                draft: "hi there no".to_owned(),
                cursor: 11,
            }
        );

        // Home / End / Right
        assert_eq!(
            apply_coordinator_composer_key(
                &draft,
                cursor,
                &key("home", None, Modifiers::none()),
                None
            ),
            ComposerKeyOutcome::MoveCursor(0)
        );
        assert_eq!(
            apply_coordinator_composer_key(&draft, 0, &key("right", None, Modifiers::none()), None),
            ComposerKeyOutcome::MoveCursor(1)
        );
        assert_eq!(
            apply_coordinator_composer_key(&draft, 1, &key("end", None, Modifiers::none()), None),
            ComposerKeyOutcome::MoveCursor(draft.len())
        );

        // Enter submits, Shift+Enter does not
        assert_eq!(
            apply_coordinator_composer_key(
                &draft,
                cursor,
                &key("enter", None, Modifiers::none()),
                None
            ),
            ComposerKeyOutcome::Submit
        );
        assert_eq!(
            apply_coordinator_composer_key(
                &draft,
                cursor,
                &key("enter", None, Modifiers::shift()),
                None
            ),
            ComposerKeyOutcome::Ignore
        );

        // Global shortcuts always bubble
        for (shortcut_key, mods) in [
            ("k", Modifiers::control()),
            ("k", Modifiers::command()),
            ("b", Modifiers::control()),
            ("b", Modifiers::command()),
            ("1", Modifiers::control()),
            ("6", Modifiers::command()),
            ("escape", Modifiers::none()),
        ] {
            assert_eq!(
                apply_coordinator_composer_key(
                    &draft,
                    cursor,
                    &key(shortcut_key, None, mods),
                    None
                ),
                ComposerKeyOutcome::Bubble,
                "expected {shortcut_key} ({mods:?}) to bubble"
            );
        }
    }

    #[test]
    fn coordinator_lucide_icons_exist_in_assets() {
        let assets = crate::AkortAssets;
        for name in [
            "orbit",
            "chevron-right",
            "chevron-down",
            "arrow-left-right",
            "x",
            "diamond-plus",
        ] {
            let path = components::icon_path(name);
            assert!(
                assets.load(&path).unwrap().is_some(),
                "missing coordinator icon: {path}"
            );
        }
    }
}
