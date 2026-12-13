//! Grid: two to four pinned agents with focus ring, per-pane composer and pop-out.

use std::collections::HashSet;

use akort_client::shadow::atlas::{AGENT_EVENTS, AGENT_MAP_VIEW, AGENT_REPLAY_TESTS};
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, Global, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::components;
use crate::layout::{LayoutRects, PANEL_TOOLBAR_H};
use crate::session::{DesktopSession, PopoutSurface, WindowKey};
use crate::theme::{self, AgentState};
use crate::v1;

#[derive(Default)]
struct GridUiState {
    maximized_agent_id: Option<String>,
    expanded_thoughts: HashSet<String>,
    pane_drafts: std::collections::HashMap<String, String>,
}

impl Global for GridUiState {}

struct PaneModel {
    id: String,
    title: String,
    role_key: String,
    harness_account: String,
    steer_label: &'static str,
    state: AgentState,
    reconnecting_attempt: Option<u32>,
    stage: String,
    snippet: String,
    thoughts: String,
    command_chip: String,
    thread_id: String,
}

fn resolve_harness_account(session: &DesktopSession, agent_id: &str) -> String {
    if let Some(pin) = session.snapshot.pins.get(agent_id) {
        let account = session
            .snapshot
            .accounts
            .get(&pin.account_key)
            .map(|a| a.label.as_str());
        if let Some(name) = account {
            return format!("{} · {name}", display_harness(&pin.account_key));
        }
        return pin.account_key.clone();
    }
    match agent_id {
        AGENT_MAP_VIEW => "Codex · North".to_owned(),
        AGENT_EVENTS => "Claude · Team".to_owned(),
        AGENT_REPLAY_TESTS => "OpenCode · Lab".to_owned(),
        "agent-privacy-review" => "Antigravity · Work".to_owned(),
        "agent-location-stream" => "Codex · North".to_owned(),
        "agent-client" => "Claude · Team".to_owned(),
        _ => "Codex · North".to_owned(),
    }
}

fn display_harness(account_key: &str) -> &'static str {
    if account_key.starts_with("claude") {
        "Claude"
    } else if account_key.starts_with("opencode") {
        "OpenCode"
    } else if account_key.starts_with("antigravity") {
        "Antigravity"
    } else if account_key.starts_with("local") {
        "Local /v1"
    } else {
        "Codex"
    }
}

fn stage_label(stage_ref: Option<&v1::Ref>) -> String {
    let Some(r) = stage_ref else {
        return "Build".to_owned();
    };
    let tail = r.id.rsplit('-').next().unwrap_or("build");
    let mut chars = tail.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => "Build".to_owned(),
    }
}

fn default_snippet(agent_id: &str, title: &str) -> (&'static str, &'static str, &'static str) {
    match agent_id {
        AGENT_MAP_VIEW => (
            "Binding courier pin interpolation to the 5s position feed and keeping the fallback marker crisp during reconnects.",
            "Checking whether marker jitter drops below 2px when frames arrive out of order on flaky cellular.",
            "1 command · 06:43",
        ),
        AGENT_EVENTS => (
            "Streaming PositionEvent deltas on atlas-api with monotonic sequence checks and zero duplicate emits.",
            "Validating backpressure watermark before widening the batch window to 250ms.",
            "1 command · 04:18",
        ),
        AGENT_REPLAY_TESTS => (
            "Queued behind Studio GPU slot to run the 8-case offline courier replay fixture against head b21a4dc.",
            "Waiting for map snapshot approval so golden frames can be compared.",
            "1 command · 02:11",
        ),
        "agent-location-stream" => (
            "Paused for owner input on refresh cadence before wiring the background stream heartbeat.",
            "Comparing 5s battery budget against 15s courier ETA drift.",
            "1 command · 05:09",
        ),
        "agent-client" => (
            "Waiting on Location stream contract confirmation before landing the fallback marker hotfix.",
            "Keeping the client subscription hook isolated from transport retries.",
            "1 command · 03:27",
        ),
        _ => (
            if title == "Privacy review" {
                "Auditing courier telemetry payloads to ensure PII stays stripped before offline log capture."
            } else {
                "Active turn in progress against the current mission stage."
            },
            "Reviewing latest diff hunks and verifying scope invariants.",
            "1 command · 01:52",
        ),
    }
}

fn build_pane_models(session: &DesktopSession) -> Vec<PaneModel> {
    let mut ids = session.pinned_grid_ids.clone();
    ids.truncate(4);
    ids.into_iter()
        .map(|id| {
            let agent = session.agent(&id);
            let title = agent.map_or_else(|| id.clone(), |a| a.title.clone());
            let role_key = agent.map_or_else(|| "lead".to_owned(), |a| a.role_key.clone());
            let state = agent
                .and_then(DesktopSession::agent_state)
                .unwrap_or(AgentState::Running);
            let reconnecting_attempt = agent.and_then(|a| {
                theme::reconnecting_overlay(state, a.overlay.as_ref())
                    .map(|_| a.overlay.as_ref().map_or(1, |o| o.attempt))
            });
            let thread_id = agent.map_or_else(|| format!("thread-{id}"), |a| a.thread_id.clone());
            let live_snippet = session
                .snapshot
                .transcript
                .values()
                .rev()
                .find(|item| item.thread_id == thread_id)
                .and_then(|item| match &item.body {
                    Some(v1::transcript_item::Body::Text(seg)) => Some(seg.text.clone()),
                    _ => None,
                });
            let (fallback_snippet, thoughts, command_chip) = default_snippet(&id, &title);
            let steer_label = match id.as_str() {
                AGENT_REPLAY_TESTS | "agent-privacy-review" => "Safe restart",
                _ => "Native steer",
            };
            PaneModel {
                harness_account: resolve_harness_account(session, &id),
                stage: stage_label(agent.and_then(|a| a.stage_ref.as_ref())),
                snippet: live_snippet.unwrap_or_else(|| fallback_snippet.to_owned()),
                thoughts: thoughts.to_owned(),
                command_chip: command_chip.to_owned(),
                id,
                title,
                role_key,
                steer_label,
                state,
                reconnecting_attempt,
                thread_id,
            }
        })
        .collect()
}

fn next_unpinned_agent(session: &DesktopSession) -> Option<String> {
    let preferred = [
        AGENT_MAP_VIEW,
        AGENT_EVENTS,
        AGENT_REPLAY_TESTS,
        "agent-location-stream",
        "agent-client",
        "agent-quality",
        "agent-route-replay",
    ];
    for id in preferred {
        if session.snapshot.agents.contains_key(id)
            && !session.pinned_grid_ids.iter().any(|p| p == id)
        {
            return Some(id.to_owned());
        }
    }
    session
        .snapshot
        .agents
        .keys()
        .find(|id| !session.pinned_grid_ids.contains(*id))
        .cloned()
}

pub fn grid_pane_popout_key(mission_id: &str, agent_id: &str) -> WindowKey {
    WindowKey {
        mission_id: mission_id.to_owned(),
        surface: PopoutSurface::Agent,
        target_id: agent_id.to_owned(),
    }
}

/// Fills `layout.panel` (36px toolbar + 2x2 pinned agent grid).
pub fn render_grid(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    render_grid_for_mission(session, &session.active_mission_id, layout, cx)
}

/// Renders the Grid bound to `mission_id` so detached Grid pop-outs stay pinned to their mission.
pub fn render_grid_for_mission(
    session: &DesktopSession,
    mission_id: &str,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let panes = build_pane_models(session);
    let pin_count = panes.len();
    let maximized_id = cx
        .try_global::<GridUiState>()
        .and_then(|s| s.maximized_agent_id.clone())
        .filter(|id| panes.iter().any(|p| &p.id == id));

    let focused_id = session
        .selected_agent_id
        .as_ref()
        .filter(|id| panes.iter().any(|p| &p.id == *id))
        .cloned()
        .or_else(|| {
            panes
                .iter()
                .find(|p| p.id == AGENT_MAP_VIEW)
                .map(|p| p.id.clone())
        })
        .or_else(|| panes.first().map(|p| p.id.clone()));

    let can_pin = pin_count < 4 && next_unpinned_agent(session).is_some();
    let grid_mission_id = mission_id.to_owned();

    let mut toolbar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(PANEL_TOOLBAR_H))
        .px(px(14.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .bg(theme::BG)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    components::text(
                        theme::size::CHROME + bump,
                        theme::INK,
                        format!("Grid · {pin_count} pinned"),
                    )
                    .font_weight(FontWeight::MEDIUM),
                )
                .when_some(maximized_id.clone(), |el, _| {
                    el.child(components::pill_chip("Maximized", true))
                }),
        );

    let mut right_actions = div().flex().flex_row().items_center().gap(px(6.0));
    if maximized_id.is_some() {
        right_actions = right_actions.child(
            components::secondary_button("grid-restore-all", "Restore 2×2")
                .h(px(26.0))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.default_global::<GridUiState>().maximized_agent_id = None;
                    cx.notify();
                })),
        );
    }
    let pin_btn = components::secondary_button("grid-pin-agent", "Pin agent").h(px(26.0));
    right_actions = right_actions.child(if can_pin {
        pin_btn.on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
            if s.pinned_grid_ids.len() < 4
                && let Some(next) = next_unpinned_agent(s)
            {
                s.pinned_grid_ids.push(next.clone());
                s.select_agent(Some(next), cx);
            }
        }))
    } else {
        pin_btn.text_color(theme::DISABLED).cursor_default()
    });
    right_actions = right_actions.child(
        components::secondary_button("grid-popout", "Pop out Grid")
            .h(px(26.0))
            .on_click(
                cx.listener(move |s, _: &ClickEvent, window: &mut Window, cx| {
                    s.open_or_focus_popout(
                        WindowKey {
                            mission_id: grid_mission_id.clone(),
                            surface: PopoutSurface::Grid,
                            target_id: "grid".to_owned(),
                        },
                        window,
                        cx,
                    );
                }),
            ),
    );
    toolbar = toolbar.child(right_actions);

    let body = if panes.is_empty() {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .p(px(24.0))
            .child(
                components::text(
                    theme::size::HEADING + bump,
                    theme::INK,
                    "No agents pinned to Grid",
                )
                .font_weight(FontWeight::MEDIUM),
            )
            .child(components::text(
                theme::size::CHROME + bump,
                theme::MUTED,
                "Pin two to four active agents to monitor and steer them side by side.",
            ))
            .child(
                components::primary_button("grid-restore-defaults", "Pin 4 Atlas agents").on_click(
                    cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.pinned_grid_ids = vec![
                            AGENT_MAP_VIEW.to_owned(),
                            AGENT_EVENTS.to_owned(),
                            AGENT_REPLAY_TESTS.to_owned(),
                            "agent-location-stream".to_owned(),
                        ];
                        s.select_agent(Some(AGENT_MAP_VIEW.to_owned()), cx);
                    }),
                ),
            )
    } else if let Some(max_id) = maximized_id {
        let pane = panes.into_iter().find(|p| p.id == max_id);
        div()
            .flex_1()
            .flex()
            .flex_col()
            .p(px(12.0))
            .overflow_hidden()
            .when_some(pane, |el, p| {
                el.child(render_pane(session, mission_id, &p, true, true, bump, cx))
            })
    } else {
        let mut iter = panes.into_iter();
        let top_row: Vec<PaneModel> = iter.by_ref().take(2).collect();
        let bottom_row: Vec<PaneModel> = iter.take(2).collect();
        let mut grid_box = div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(12.0))
            .overflow_hidden();
        grid_box = grid_box.child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_row()
                .gap(px(10.0))
                .children(top_row.into_iter().map(|pane| {
                    let focused = focused_id.as_deref() == Some(pane.id.as_str());
                    render_pane(session, mission_id, &pane, focused, false, bump, cx)
                })),
        );
        if !bottom_row.is_empty() {
            grid_box = grid_box.child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .children(bottom_row.into_iter().map(|pane| {
                        let focused = focused_id.as_deref() == Some(pane.id.as_str());
                        render_pane(session, mission_id, &pane, focused, false, bump, cx)
                    })),
            );
        }
        grid_box
    };

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .child(toolbar)
        .child(body)
        .into_any_element()
}

fn render_pane(
    session: &DesktopSession,
    mission_id: &str,
    pane: &PaneModel,
    focused: bool,
    maximized: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let agent_id = pane.id.clone();
    let thread_id = pane.thread_id.clone();

    let (thoughts_open, pane_draft) = cx
        .try_global::<GridUiState>()
        .map(|s| {
            (
                s.expanded_thoughts.contains(&pane.id),
                s.pane_drafts.get(&pane.id).cloned().unwrap_or_default(),
            )
        })
        .unwrap_or_default();
    let draft_text = session
        .snapshot
        .drafts
        .get(&pane.thread_id)
        .cloned()
        .filter(|d| !d.is_empty())
        .unwrap_or(pane_draft);

    let role_tile = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(32.0))
        .rounded(px(6.0))
        .bg(theme::TILE)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .text_size(theme::type_px(theme::size::NODE_TITLE, bump))
        .text_color(theme::MUTED)
        .child(theme::role_symbol(&pane.role_key));

    let title_block = div()
        .flex()
        .flex_col()
        .min_w(px(0.0))
        .flex_1()
        .child(
            components::text(
                theme::size::NODE_TITLE + bump,
                theme::INK,
                pane.title.clone(),
            )
            .font_weight(FontWeight::MEDIUM)
            .truncate(),
        )
        .child(
            components::text(
                theme::size::TRAY_LABEL + bump,
                theme::MUTED,
                pane.harness_account.clone(),
            )
            .truncate(),
        );

    let header = if focused {
        let mode_chip = div()
            .flex()
            .items_center()
            .h(px(20.0))
            .px(px(6.0))
            .rounded(px(5.0))
            .bg(theme::RAISED)
            .border_1()
            .border_color(theme::LINE)
            .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
            .text_color(theme::MUTED)
            .child(pane.steer_label);

        let stage_pill = div()
            .flex()
            .items_center()
            .h(px(20.0))
            .px(px(7.0))
            .rounded_full()
            .bg(theme::TILE)
            .border_1()
            .border_color(theme::CARD_EDGE)
            .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
            .text_color(theme::BODY)
            .child(pane.stage.clone());

        let unpin_id = agent_id.clone();
        let unpin_btn = components::secondary_button(
            SharedString::from(format!("grid-unpin-{agent_id}")),
            "Unpin",
        )
        .h(px(24.0))
        .px(px(8.0))
        .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            s.pinned_grid_ids.retain(|id| id != &unpin_id);
            let ui = cx.default_global::<GridUiState>();
            if ui.maximized_agent_id.as_deref() == Some(unpin_id.as_str()) {
                ui.maximized_agent_id = None;
            }
            cx.notify();
        }));

        let popout_key = grid_pane_popout_key(mission_id, &agent_id);
        let popout_btn = components::secondary_button(
            SharedString::from(format!("grid-popout-{agent_id}")),
            "Pop out",
        )
        .h(px(24.0))
        .px(px(8.0))
        .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
        .on_click(
            cx.listener(move |s, _: &ClickEvent, window: &mut Window, cx| {
                s.open_or_focus_popout(popout_key.clone(), window, cx);
            }),
        );

        let mut actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .flex_none();
        if maximized {
            let max_id = agent_id.clone();
            actions = actions.child(
                components::secondary_button(
                    SharedString::from(format!("grid-max-{agent_id}")),
                    "Restore",
                )
                .h(px(24.0))
                .px(px(8.0))
                .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let ui = cx.default_global::<GridUiState>();
                    if ui.maximized_agent_id.as_deref() == Some(max_id.as_str()) {
                        ui.maximized_agent_id = None;
                    }
                    cx.notify();
                })),
            );
        }
        actions = actions.child(unpin_btn).child(popout_btn);

        let header_top = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(role_tile)
            .child(title_block)
            .child(actions);

        let mut header_badges = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(6.0))
            .child(components::status_badge(pane.state));
        if let Some(attempt) = pane.reconnecting_attempt {
            header_badges = header_badges.child(components::reconnecting_badge(Some(attempt)));
        }
        header_badges = header_badges.child(mode_chip).child(stage_pill);

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(10.0))
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .child(header_top)
            .child(header_badges)
    } else {
        let more_focus_id = agent_id.clone();
        let mut right_meta = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .flex_none()
            .child(components::status_badge(pane.state));
        if let Some(attempt) = pane.reconnecting_attempt {
            right_meta = right_meta.child(components::reconnecting_badge(Some(attempt)));
        }
        right_meta = right_meta.child(
            div()
                .id(SharedString::from(format!("grid-more-{agent_id}")))
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.0))
                .rounded(px(5.0))
                .text_size(theme::type_px(theme::size::CHROME, bump))
                .text_color(theme::TERTIARY)
                .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                .cursor_pointer()
                .child("⋯")
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.select_agent(Some(more_focus_id.clone()), cx);
                })),
        );

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .p(px(10.0))
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .child(role_tile)
            .child(title_block)
            .child(right_meta)
    };

    let command_chip_el = div()
        .flex()
        .items_center()
        .h(px(22.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .bg(theme::RAISED)
        .border_1()
        .border_color(theme::LINE)
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::MUTED,
            pane.command_chip.clone(),
        ));

    let command_row = if focused {
        let thoughts_id = agent_id.clone();
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(command_chip_el)
            .child(
                div()
                    .id(SharedString::from(format!("grid-thoughts-{agent_id}")))
                    .flex()
                    .items_center()
                    .h(px(22.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(if thoughts_open {
                        theme::TINT
                    } else {
                        theme::TILE
                    })
                    .border_1()
                    .border_color(if thoughts_open {
                        theme::PRIMARY
                    } else {
                        theme::CARD_EDGE
                    })
                    .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
                    .text_color(if thoughts_open {
                        theme::INK
                    } else {
                        theme::MUTED
                    })
                    .cursor_pointer()
                    .child(if thoughts_open {
                        "Thoughts · Hide"
                    } else {
                        "Thoughts"
                    })
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let ui = cx.default_global::<GridUiState>();
                        if !ui.expanded_thoughts.remove(&thoughts_id) {
                            ui.expanded_thoughts.insert(thoughts_id.clone());
                        }
                        cx.notify();
                    })),
            )
    } else {
        div()
            .flex()
            .flex_row()
            .items_center()
            .child(command_chip_el)
    };

    let mut body = div()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(10.0))
        .overflow_hidden()
        .child(
            div()
                .text_size(theme::type_px(theme::size::CONVERSATION - 0.5, bump))
                .line_height(px(theme::size::CONVERSATION_LINE - 1.0 + bump))
                .text_color(theme::BODY)
                .child(pane.snippet.clone()),
        )
        .child(command_row);

    if focused && thoughts_open {
        body = body.child(
            div()
                .p(px(8.0))
                .rounded(px(6.0))
                .bg(theme::BG)
                .border_1()
                .border_color(theme::LINE)
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(theme::TERTIARY)
                .child(pane.thoughts.clone()),
        );
    }

    let composer = if focused {
        let stop_id = agent_id.clone();
        let steer_id = agent_id.clone();
        let queue_agent = agent_id.clone();
        let queue_thread = thread_id.clone();
        let draft_for_queue = if draft_text.is_empty() {
            format!("Follow up with {}", pane.title)
        } else {
            draft_text.clone()
        };
        div()
            .flex_none()
            .h(px(80.0))
            .flex()
            .flex_col()
            .justify_between()
            .p(px(8.0))
            .border_t_1()
            .border_color(theme::LINE)
            .bg(theme::PANEL)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(30.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(theme::BG)
                    .border_1()
                    .border_color(theme::INPUT_EDGE)
                    .child(components::text(
                        theme::size::CHROME + bump,
                        if draft_text.is_empty() {
                            theme::TERTIARY
                        } else {
                            theme::INK
                        },
                        if draft_text.is_empty() {
                            format!("Queue or steer {}…", pane.title)
                        } else {
                            draft_text
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                components::secondary_button(
                                    SharedString::from(format!("grid-attach-{agent_id}")),
                                    "+",
                                )
                                .h(px(26.0))
                                .px(px(8.0)),
                            )
                            .child(
                                components::danger_button(
                                    SharedString::from(format!("grid-stop-{agent_id}")),
                                    "Stop",
                                )
                                .h(px(26.0))
                                .px(px(10.0))
                                .on_click(cx.listener(
                                    move |s, _: &ClickEvent, _, cx| {
                                        s.stop_agent(&stop_id, cx);
                                    },
                                )),
                            )
                            .child(
                                components::secondary_button(
                                    SharedString::from(format!("grid-steer-{agent_id}")),
                                    "Steer",
                                )
                                .h(px(26.0))
                                .px(px(10.0))
                                .on_click(cx.listener(
                                    move |s, _: &ClickEvent, _, cx| {
                                        s.selected_agent_id = Some(steer_id.clone());
                                        s.steer_now(cx);
                                    },
                                )),
                            ),
                    )
                    .child(
                        components::primary_button(
                            SharedString::from(format!("grid-queue-{agent_id}")),
                            "Queue",
                        )
                        .h(px(26.0))
                        .px(px(12.0))
                        .on_click(cx.listener(
                            move |s, _: &ClickEvent, _, cx| {
                                s.selected_agent_id = Some(queue_agent.clone());
                                let rpc = s.store.enter_message(&queue_thread, &draft_for_queue);
                                let handle = s.rt.spawn(rpc);
                                cx.spawn(async move |this, cx| {
                                    let _ = handle.await;
                                    let _ = this.update(cx, |_, cx| cx.notify());
                                })
                                .detach();
                            },
                        )),
                    ),
            )
    } else {
        let queue_focus_id = agent_id.clone();
        div()
            .flex_none()
            .h(px(44.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(8.0))
            .border_t_1()
            .border_color(theme::HAIRLINE)
            .bg(theme::PANEL)
            .child(
                div()
                    .flex_1()
                    .h(px(26.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .bg(theme::BG)
                    .border_1()
                    .border_color(theme::CARD_EDGE)
                    .child(
                        components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::TERTIARY,
                            format!("Message {}…", pane.title),
                        )
                        .truncate(),
                    ),
            )
            .child(
                components::secondary_button(
                    SharedString::from(format!("grid-queue-compact-{agent_id}")),
                    "Queue",
                )
                .h(px(26.0))
                .px(px(10.0))
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.select_agent(Some(queue_focus_id.clone()), cx);
                })),
            )
    };

    let focus_id = agent_id.clone();
    let card = div()
        .id(SharedString::from(format!("grid-pane-{agent_id}")))
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .overflow_hidden()
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            s.select_agent(Some(focus_id.clone()), cx);
        }))
        .child(header)
        .child(body)
        .child(composer);

    let card = if focused {
        card.border_2().border_color(theme::FOCUS)
    } else {
        card.border_1().border_color(theme::CARD_EDGE)
    };
    card.into_any_element()
}

trait FluentWhenSome: Sized {
    fn when_some<T>(self, option: Option<T>, f: impl FnOnce(Self, T) -> Self) -> Self {
        match option {
            Some(value) => f(self, value),
            None => self,
        }
    }
}

impl<E> FluentWhenSome for E {}
