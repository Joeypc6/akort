//! Coordinator 24/7 surface: 32px jump strip, 24px wave index, bounded transcript, and L2 composer.

use std::collections::HashSet;

use akort_client::QueueEdit;
use akort_client::shadow::atlas::{
    ACCOUNT_CLAUDE_MAX, ACCOUNT_CLAUDE_TEAM, ACCOUNT_CODEX_STUDIO, ACCOUNT_CODEX_TEAM,
    ACCOUNT_NORTH, AGENT_COORDINATOR, AGENT_EVENTS, AGENT_LOCATION_STREAM, AGENT_MAP_VIEW,
    AGENT_ROUTE_REPLAY, WAVE_01, WAVE_02, WAVE_03,
};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};

use crate::components;
use crate::layout::{LayoutMode, LayoutRects, Rect};
use crate::session::{DensityMode, DesktopSession, PanelTab};
use crate::theme::{self, AgentState};
use crate::v1;
use crate::views::{local, placed};

const WAVE_STRIP_W: f32 = 24.0;
const EXPANDED_WAVE_LIMIT: usize = 8;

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

    let jump = render_jump_strip(session, root_agent, jump_filter, ui, bump, cx);
    let reading = render_reading_area(
        session,
        layout,
        &thread_id,
        jump_filter,
        &expanded_waves,
        queue_editor_open,
        ui,
        cx,
    );
    let composer = render_composer(session, layout, &root_id, false, cx);

    div()
        .relative()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .font_weight(FontWeight::NORMAL)
        .child(placed(local(layout.jump_strip, frame)).child(jump))
        .child(placed(local(layout.reading_column, frame)).child(reading))
        .child(placed(local(layout.composer, frame)).child(composer))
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
    queue_editor_open: bool,
    ui: Option<&Entity<CoordinatorUiState>>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let is_guided = session.density == DensityMode::Guided && layout.mode != LayoutMode::Wide;
    let has_attention = !session.snapshot.open_requests().is_empty();
    let thread_col = render_thread_column(
        session,
        layout,
        thread_id,
        jump_filter,
        expanded_waves,
        queue_editor_open,
        ui,
        cx,
    );

    let mut area = div()
        .flex()
        .flex_row()
        .size_full()
        .min_w_0()
        .overflow_hidden();
    if !is_guided && layout.mode != LayoutMode::Portrait {
        area = area.child(render_wave_index_strip(
            expanded_waves,
            has_attention,
            ui,
            bump,
            cx,
        ));
    }
    area.child(thread_col).into_any_element()
}

fn render_wave_index_strip(
    expanded_waves: &HashSet<String>,
    has_attention: bool,
    ui: Option<&Entity<CoordinatorUiState>>,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let entries = [
        (WAVE_01, "01", false, false),
        (WAVE_02, "02", false, false),
        (WAVE_03, "03", true, has_attention),
    ];
    div()
        .flex()
        .flex_col()
        .items_center()
        .flex_none()
        .w(px(WAVE_STRIP_W))
        .h_full()
        .py(px(10.0))
        .gap(px(10.0))
        .border_r_1()
        .border_color(theme::HAIRLINE)
        .children(entries.into_iter().map(|(wave_id, num, live, attention)| {
            let expanded = expanded_waves.contains(wave_id);
            let dot_color = if attention {
                AgentState::NeedsYou.color()
            } else if live {
                theme::ACCENT
            } else if expanded {
                theme::BODY
            } else {
                theme::TERTIARY
            };
            let ui_clone = ui.cloned();
            let wid = wave_id.to_owned();
            div()
                .id(SharedString::from(format!("wave-idx-{wave_id}")))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(3.0))
                .py(px(2.0))
                .cursor_pointer()
                .child(div().size(px(4.0)).rounded_full().bg(dot_color))
                .child(components::mono(
                    (theme::size::MONO_COUNTER - 1.0 + bump).max(10.0),
                    if live { theme::ACCENT } else { theme::TERTIARY },
                    num,
                ))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if let Some(ui_entity) = &ui_clone {
                        ui_entity.update(cx, |s, cx| {
                            if live {
                                s.jump_filter = JumpFilter::Latest;
                            } else {
                                s.toggle_wave(&wid);
                            }
                            cx.notify();
                        });
                    }
                }))
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_thread_column(
    session: &DesktopSession,
    layout: &LayoutRects,
    thread_id: &str,
    jump_filter: JumpFilter,
    expanded_waves: &HashSet<String>,
    queue_editor_open: bool,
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
        .gap(px(10.0))
        .px(px(12.0))
        .py(px(10.0));

    if is_portrait {
        if let Some(bar) = render_portrait_needs_you_bar(session, bump, cx) {
            col = col.child(bar);
        }
        col = col.child(render_portrait_agent_strip(session, thread_id, bump, cx));
    }

    if is_guided {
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
                "Starting with Location research and Map view. I'll check in once the contract is ready or if I need a decision.",
                false,
                None,
                bump,
            ))
            .child(render_guided_spawn_summary(
                session,
                AGENT_LOCATION_STREAM,
                "Location research",
                AgentState::Done,
                "lead",
                "Lead · Stage 1/4 · Claude / Team",
                bump,
                cx,
            ))
            .child(render_guided_spawn_summary(
                session,
                AGENT_MAP_VIEW,
                "Map view",
                AgentState::Running,
                "build",
                "Builder · Stage 1/4 · Codex / North",
                bump,
                cx,
            ));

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

    let queue_entries = session.snapshot.queue_view(thread_id);
    if !queue_entries.is_empty() {
        col = col.child(render_queue_section(
            session,
            &queue_entries,
            queue_editor_open,
            ui,
            bump,
            cx,
        ));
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

fn render_portrait_needs_you_bar(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Option<AnyElement> {
    let request = session.snapshot.open_requests().into_iter().next()?;
    let source = session
        .agent(&request.source_id)
        .map_or("Location stream", |a| a.title.as_str());
    let question = match &request.body {
        Some(v1::owner_request::Body::Decision(d)) if !d.question.is_empty() => d.question.as_str(),
        Some(v1::owner_request::Body::Escalation(e)) if !e.question.is_empty() => {
            e.question.as_str()
        }
        _ => "How often should we refresh the map?",
    };
    let line = format!("{source} · {question}");

    Some(
        div()
            .id("portrait-needs-you-bar")
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(theme::STATUS_WARN)
            .border_1()
            .border_color(AgentState::NeedsYou.color())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .overflow_hidden()
                    .child(components::status_badge(AgentState::NeedsYou).flex_none())
                    .child(
                        components::text(theme::size::CHROME_SMALL + bump, theme::INK, line)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    ),
            )
            .child(
                components::secondary_button("portrait-answer-btn", "Answer")
                    .flex_none()
                    .h(px(24.0))
                    .px(px(10.0))
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.set_tab(PanelTab::NeedsYou, cx);
                    })),
            )
            .into_any_element(),
    )
}

fn render_portrait_agent_strip(
    session: &DesktopSession,
    thread_id: &str,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let mut ids = wave_spawn_agent_ids(session, thread_id, false);
    ids.truncate(2);
    let mut strip = div()
        .flex()
        .flex_row()
        .items_stretch()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap(px(8.0));

    for agent_id in ids {
        if let Some(card) = render_spawn_card(session, &agent_id, bump, cx) {
            strip = strip.child(div().flex_1().min_w_0().overflow_hidden().child(card));
        }
    }
    strip.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_guided_spawn_summary(
    session: &DesktopSession,
    agent_id: &str,
    title: &str,
    state: AgentState,
    role_key: &str,
    subtitle: &str,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let selected = session.selected_agent_id.as_deref() == Some(agent_id);
    let target_id = agent_id.to_owned();

    div()
        .id(SharedString::from(format!("guided-spawn-{agent_id}")))
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap(px(10.0))
        .h(px(56.0))
        .px(px(12.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if selected { theme::ACCENT } else { theme::LINE })
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .cursor_pointer()
        .child(components::role_tile(role_key).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .overflow_hidden()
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
                                theme::size::NODE_TITLE + bump,
                                theme::INK,
                                title.to_owned(),
                            )
                            .font_weight(FontWeight::MEDIUM)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                        )
                        .child(components::status_badge(state).flex_none()),
                )
                .child(
                    components::text(
                        theme::size::CHROME_SMALL + bump,
                        theme::MUTED,
                        subtitle.to_owned(),
                    )
                    .w_full()
                    .min_w_0()
                    .truncate(),
                ),
        )
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            s.select_agent(Some(target_id.clone()), cx);
        }))
        .into_any_element()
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
                .child(
                    components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::TERTIARY,
                        if expanded { "▾" } else { "▸" },
                    )
                    .flex_none(),
                )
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
            format!("+ {truncated} earlier turns in {wave_id}"),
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
    let mut block = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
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
                        theme::size::CHROME_SMALL + bump,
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
                .text_size(theme::type_px(theme::size::CONVERSATION, bump))
                .line_height(px(theme::size::CONVERSATION_LINE + bump))
                .text_color(if is_user { theme::INK } else { theme::BODY })
                .child(body.to_owned()),
        );

    if let Some(chip) = evidence_chip {
        block = block.child(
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

    block.into_any_element()
}

fn wave_spawn_agent_ids(session: &DesktopSession, thread_id: &str, is_dense: bool) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    if session.agent(AGENT_LOCATION_STREAM).is_some() {
        ids.push(AGENT_LOCATION_STREAM.to_owned());
    }
    for item in session.snapshot.transcript.values() {
        if item.thread_id == thread_id
            && item.wave_id == WAVE_03
            && let Some(v1::transcript_item::Body::Spawn(notice)) = &item.body
            && !ids.contains(&notice.child_agent_id)
        {
            ids.push(notice.child_agent_id.clone());
        }
    }
    if ids.is_empty() {
        for fallback in [
            AGENT_LOCATION_STREAM,
            AGENT_MAP_VIEW,
            AGENT_EVENTS,
            AGENT_ROUTE_REPLAY,
        ] {
            if session.agent(fallback).is_some() {
                ids.push(fallback.to_owned());
            }
        }
    }
    let cap = if is_dense { 4 } else { 3 };
    ids.truncate(cap);
    ids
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

    let mut top_row = div()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .child(
            components::text(
                theme::size::NODE_TITLE + bump,
                theme::INK,
                agent.title.clone(),
            )
            .font_weight(FontWeight::MEDIUM)
            .flex_1()
            .min_w_0()
            .truncate(),
        )
        .child(components::status_badge(state).flex_none());
    if overlay.is_some() {
        let attempt = agent.overlay.as_ref().map(|o| o.attempt);
        top_row = top_row.child(components::reconnecting_badge(attempt).flex_none());
    }

    let card = div()
        .id(SharedString::from(format!("spawn-card-{agent_id}")))
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap(px(10.0))
        .h(px(56.0))
        .px(px(12.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if selected { theme::ACCENT } else { theme::LINE })
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .cursor_pointer()
        .child(components::role_tile(&agent.role_key).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .overflow_hidden()
                .child(top_row)
                .child(
                    components::text(theme::size::CHROME_SMALL + bump, theme::MUTED, subtitle)
                        .w_full()
                        .min_w_0()
                        .truncate(),
                ),
        )
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            s.select_agent(Some(target_id.clone()), cx);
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
        .child(
            components::mono(theme::size::CHROME + bump, AgentState::Waiting.color(), "⇄")
                .flex_none(),
        )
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
        .child(components::mono(
            theme::size::CHROME_SMALL + bump,
            AgentState::Queued.color(),
            if editor_open { "▾" } else { "▸" },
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
        .flex()
        .flex_col()
        .gap(px(6.0))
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
                            components::danger_button(
                                SharedString::from(format!("q-rm-{idx}")),
                                "×",
                            )
                            .h(px(24.0))
                            .px(px(7.0))
                            .on_click(cx.listener(
                                move |_, _: &ClickEvent, _, _| {
                                    let rpc = store_rm.edit_queue(&item_id_rm, QueueEdit::Remove);
                                    rt_rm.spawn(rpc);
                                },
                            )),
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
    let overlay_owns_focus =
        session.command_palette_open || session.route_picker_open || session.context_menu.is_some();
    let panel_owns_primary = !standalone_popout && session.active_tab != PanelTab::Tree;
    let queue_is_primary = !overlay_owns_focus && !panel_owns_primary;
    let stop_target = target_agent_id.to_owned();

    let queue_cta = if queue_is_primary {
        components::primary_button("composer-queue", "Queue")
    } else {
        components::secondary_button("composer-queue", "Queue")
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
                .id("composer-attach")
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(px(28.0))
                .rounded(px(7.0))
                .bg(theme::TILE)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
                .text_size(theme::type_px(theme::size::HEADING, bump))
                .text_color(theme::MUTED)
                .cursor_pointer()
                .child("+"),
        )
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
                .child(
                    components::text(theme::size::MONO_COUNTER + bump, theme::TERTIARY, "▾")
                        .flex_none(),
                )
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

    div()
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
        .child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_size(theme::type_px(theme::size::CONVERSATION, bump))
                .text_color(if draft.is_empty() {
                    theme::TERTIARY
                } else {
                    theme::INK
                })
                .child(if draft.is_empty() {
                    "Message the Coordinator".to_owned()
                } else {
                    draft
                }),
        )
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
