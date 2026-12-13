//! Environments: sovereign machines, routes, paired devices and fenced handoffs.

use std::sync::OnceLock;

use akort_client::shadow::atlas::{
    ENV_BUILD, ENV_HOME, ENV_LAB, ENV_LOCAL, ENV_STUDIO, MISSION_USAGE, PROJECT_ATLAS,
    PROJECT_BEACON,
};
use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use parking_lot::Mutex;

use crate::components;
use crate::layout::{LayoutRects, MANAGEMENT_LIST_W};
use crate::session::{DesktopSession, EnvTab, ManagementView};
use crate::theme::{self, Token};
use crate::v1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MachinesSubTab {
    Machines,
    PairedDevices,
    Handoffs,
}

struct EnvUiState {
    sub_tab: MachinesSubTab,
    selected_env: String,
    handoff_fence: u64,
    status_note: Option<String>,
    link_panel_open: bool,
}

impl Default for EnvUiState {
    fn default() -> Self {
        Self {
            sub_tab: MachinesSubTab::Machines,
            selected_env: ENV_STUDIO.to_owned(),
            handoff_fence: 1,
            status_note: None,
            link_panel_open: false,
        }
    }
}

fn ui_state() -> &'static Mutex<EnvUiState> {
    static STATE: OnceLock<Mutex<EnvUiState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(EnvUiState::default()))
}

fn env_id_of(env: &v1::Environment) -> &str {
    env.r#ref.as_ref().map_or("", |r| r.id.as_str())
}

fn env_transport_label(env_id: &str) -> &'static str {
    match env_id {
        ENV_LOCAL => "Local",
        ENV_STUDIO => "SSH",
        ENV_LAB => "LAN",
        ENV_HOME => "Self-hosted relay",
        ENV_BUILD => "Tailscale",
        _ => "SSH",
    }
}

fn env_latency_label(env: &v1::Environment) -> String {
    if env.stale_since.is_some() {
        return "Offline".to_owned();
    }
    match env.latency_ms {
        Some(0) => "<1 ms".to_owned(),
        Some(ms) => format!("{ms} ms"),
        None => "Offline".to_owned(),
    }
}

fn env_summary(env: &v1::Environment) -> String {
    let id = env_id_of(env);
    let transport = env_transport_label(id);
    format!("{transport} · {}", env_latency_label(env))
}

fn env_workspace_path(env_id: &str) -> &'static str {
    match env_id {
        ENV_LOCAL => "~/projects/atlas",
        ENV_STUDIO => "~/projects/atlas",
        ENV_LAB => "/srv/akort/atlas",
        ENV_HOME => "/var/lib/akort/workspaces",
        ENV_BUILD => "/opt/build/atlas",
        _ => "~/projects/atlas",
    }
}

fn env_telemetry(session: &DesktopSession, env_id: &str) -> String {
    let studio_slots = session
        .snapshot
        .accounts
        .get("local-v1-studio")
        .and_then(|a| Some((a.slots_used?, a.slots_total?)))
        .map_or_else(
            || "3/4 slots".to_owned(),
            |(used, total)| format!("{used}/{total} slots"),
        );
    match env_id {
        ENV_LOCAL => "CPU 18% · Mem 46% · Apple M4 Max".to_owned(),
        ENV_STUDIO => format!("CPU 24% · Mem 58% · RTX 4090 {studio_slots}"),
        ENV_LAB => "CPU 11% · Mem 32% · 2/4 build slots".to_owned(),
        ENV_HOME => "CPU 7% · Mem 29% · Relay standby".to_owned(),
        ENV_BUILD => "Offline · Last telemetry 09:12".to_owned(),
        _ => "CPU 16% · Mem 42% · Ready".to_owned(),
    }
}

fn live_environments(session: &DesktopSession) -> Vec<&v1::Environment> {
    let mut envs: Vec<&v1::Environment> = session.snapshot.environments.values().collect();
    envs.sort_by(|a, b| {
        let a_id = env_id_of(a);
        let b_id = env_id_of(b);
        let rank = |id: &str, online: bool| match (online, id) {
            (true, ENV_LOCAL) => 0,
            (true, ENV_STUDIO) => 1,
            (true, _) => 2,
            (false, _) => 3,
        };
        rank(a_id, a.stale_since.is_none())
            .cmp(&rank(b_id, b.stale_since.is_none()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a_id.cmp(b_id))
    });
    envs
}

struct RouteRow {
    kind: &'static str,
    address: &'static str,
    latency: String,
    active: bool,
}

fn routes_for(env: &v1::Environment) -> Vec<RouteRow> {
    let env_id = env_id_of(env);
    let active_latency = env_latency_label(env);
    match env_id {
        ENV_LOCAL => vec![RouteRow {
            kind: "Local",
            address: "unix:///run/akortd.sock",
            latency: active_latency,
            active: true,
        }],
        ENV_STUDIO => vec![
            RouteRow {
                kind: "SSH",
                address: "studio.local",
                latency: active_latency,
                active: true,
            },
            RouteRow {
                kind: "LAN",
                address: "192.168.1.20",
                latency: "6 ms".to_owned(),
                active: false,
            },
            RouteRow {
                kind: "Tailscale",
                address: "studio · your tailnet",
                latency: "34 ms".to_owned(),
                active: false,
            },
            RouteRow {
                kind: "Self-hosted relay",
                address: "relay.home.lan",
                latency: "61 ms".to_owned(),
                active: false,
            },
        ],
        ENV_LAB => vec![RouteRow {
            kind: "LAN",
            address: "192.168.1.40",
            latency: active_latency,
            active: true,
        }],
        ENV_HOME => vec![RouteRow {
            kind: "Self-hosted relay",
            address: "relay.home.lan",
            latency: active_latency,
            active: true,
        }],
        _ => vec![RouteRow {
            kind: "Tailscale",
            address: "build-host · your tailnet",
            latency: active_latency,
            active: false,
        }],
    }
}

fn mission_environment_id<'a>(session: &'a DesktopSession, mission: &'a v1::Mission) -> &'a str {
    if let Some(root) = session.snapshot.agents.get(&mission.root_id)
        && !root.execution_environment_id.is_empty()
    {
        return root.execution_environment_id.as_str();
    }
    let id = mission.r#ref.as_ref().map_or("", |r| r.id.as_str());
    if id == MISSION_USAGE {
        return ENV_STUDIO;
    }
    mission
        .r#ref
        .as_ref()
        .map(|r| r.environment_id.as_str())
        .filter(|env| !env.is_empty())
        .unwrap_or(ENV_LOCAL)
}

fn mission_display_title(mission: &v1::Mission) -> String {
    let project = match mission.project_id.as_str() {
        PROJECT_ATLAS => Some("Atlas"),
        PROJECT_BEACON => Some("Beacon"),
        "" => None,
        other => Some(other),
    };
    match project {
        Some(name) => format!("{name} / {}", mission.title),
        None => mission.title.clone(),
    }
}

/// Fills the management area: `layout.management_list` + `layout.management_detail` (a sheet in portrait).
pub fn render_environments(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let env_tab = match session.active_management {
        Some(ManagementView::Environments(t)) => t,
        _ => EnvTab::Machines,
    };
    let bump = layout.type_bump;
    let show_master = layout.management_list.is_some();

    let (sub_tab, selected_env, handoff_fence, status_note, link_panel_open) = {
        let st = ui_state().lock();
        (
            st.sub_tab,
            st.selected_env.clone(),
            st.handoff_fence,
            st.status_note.clone(),
            st.link_panel_open || env_tab == EnvTab::Connect,
        )
    };

    let header = render_header(sub_tab, bump, cx);
    let detail = if link_panel_open {
        render_link_machine(bump, cx)
    } else {
        match sub_tab {
            MachinesSubTab::Machines => {
                render_machine_detail(session, &selected_env, handoff_fence, status_note, bump, cx)
            }
            MachinesSubTab::PairedDevices => render_paired_devices(bump),
            MachinesSubTab::Handoffs => render_handoffs(handoff_fence, status_note, bump),
        }
    };

    let mut body = div().flex().flex_row().flex_1().min_h_0().w_full();
    if show_master {
        body = body.child(render_master_list(session, &selected_env, bump, cx));
    }
    body = body.child(
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme::BG)
            .child(detail),
    );

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .child(header)
        .child(body)
        .into_any_element()
}

fn render_header(sub_tab: MachinesSubTab, bump: f32, cx: &mut Context<DesktopSession>) -> Div {
    let tabs: [(MachinesSubTab, &'static str); 3] = [
        (MachinesSubTab::Machines, "Machines"),
        (MachinesSubTab::PairedDevices, "Paired devices"),
        (MachinesSubTab::Handoffs, "Handoffs"),
    ];

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(48.0))
        .px(px(16.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(18.0))
                .child(
                    components::text(18.0 + bump, theme::INK, "Environments")
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .children(tabs.into_iter().map(|(target, label)| {
                            let active = sub_tab == target;
                            let btn = div()
                                .id(SharedString::from(format!("env-tab-{label}")))
                                .flex()
                                .items_center()
                                .h(px(28.0))
                                .px(px(10.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .text_size(theme::type_px(theme::size::CHROME, bump))
                                .font_weight(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if active { theme::INK } else { theme::MUTED })
                                .child(label)
                                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                                    let mut st = ui_state().lock();
                                    st.sub_tab = target;
                                    st.link_panel_open = false;
                                    drop(st);
                                    s.open_management(
                                        Some(ManagementView::Environments(EnvTab::Machines)),
                                        cx,
                                    );
                                }));
                            if active {
                                btn.bg(theme::RAISED)
                            } else {
                                btn.hover(|s| s.text_color(theme::BODY))
                            }
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    components::primary_button("env-link-machine", "Link machine").on_click(
                        cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            st.link_panel_open = !st.link_panel_open;
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    components::secondary_button("env-close", "Close").on_click(cx.listener(
                        |s, _: &ClickEvent, _, cx| {
                            ui_state().lock().link_panel_open = false;
                            s.open_management(None, cx);
                        },
                    )),
                ),
        )
}

fn render_master_list(
    session: &DesktopSession,
    selected_env: &str,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Div {
    let envs = live_environments(session);
    let online: Vec<&v1::Environment> = envs
        .iter()
        .copied()
        .filter(|env| env.stale_since.is_none())
        .collect();
    let offline: Vec<&v1::Environment> = envs
        .iter()
        .copied()
        .filter(|env| env.stale_since.is_some())
        .collect();

    let active_id = if session.snapshot.environments.contains_key(selected_env) {
        selected_env
    } else {
        envs.first().map_or("", |e| env_id_of(e))
    };

    let search_box = div()
        .flex()
        .items_center()
        .flex_none()
        .h(px(34.0))
        .mx(px(8.0))
        .mb(px(6.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(components::metadata(
            theme::size::CHROME_SMALL + bump,
            "Search machines…",
        ));

    let mut list = div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(MANAGEMENT_LIST_W))
        .h_full()
        .bg(theme::NAV)
        .border_r_1()
        .border_color(theme::HAIRLINE)
        .py(px(10.0))
        .gap(px(2.0))
        .child(search_box)
        .child(
            components::section_label(format!("ONLINE · {}", online.len()))
                .px(px(14.0))
                .py(px(4.0)),
        );

    for env in online {
        list = list.child(machine_row(
            env,
            active_id == env_id_of(env),
            true,
            bump,
            cx,
        ));
    }

    if !offline.is_empty() {
        list = list.child(
            components::section_label(format!("OFFLINE · {}", offline.len()))
                .px(px(14.0))
                .pt(px(12.0))
                .pb(px(4.0)),
        );

        for env in offline {
            list = list.child(machine_row(
                env,
                active_id == env_id_of(env),
                false,
                bump,
                cx,
            ));
        }
    }

    list
}

fn machine_row(
    env: &v1::Environment,
    active: bool,
    online: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let env_id = env_id_of(env).to_owned();
    let summary = env_summary(env);
    div()
        .id(SharedString::from(format!("env-row-{env_id}")))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(44.0))
        .mx(px(8.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(if active { theme::RAISED } else { theme::NAV })
        .border_1()
        .border_color(if active { theme::CARD_EDGE } else { theme::NAV })
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_none()
                                .size(px(6.0))
                                .rounded_full()
                                .bg(if online {
                                    Token(0x72E0B0)
                                } else {
                                    theme::DISABLED
                                }),
                        )
                        .child(
                            components::text(
                                theme::size::CHROME + bump,
                                if active { theme::INK } else { theme::BODY },
                                env.name.clone(),
                            )
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .truncate(),
                        ),
                )
                .child(
                    components::mono(theme::size::MONO_COUNTER + bump, theme::MUTED, summary)
                        .truncate(),
                ),
        )
        .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
            let mut st = ui_state().lock();
            st.selected_env = env_id.clone();
            st.link_panel_open = false;
            st.sub_tab = MachinesSubTab::Machines;
            cx.notify();
        }))
        .into_any_element()
}

fn render_machine_detail(
    session: &DesktopSession,
    selected_env: &str,
    handoff_fence: u64,
    status_note: Option<String>,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let envs = live_environments(session);
    let Some(live_env) = session
        .snapshot
        .environments
        .get(selected_env)
        .or_else(|| envs.first().copied())
    else {
        return div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(24.0))
            .gap(px(8.0))
            .child(components::heading(
                theme::size::HEADING + bump,
                "No linked machines",
            ))
            .child(components::metadata(
                theme::size::CHROME_SMALL + bump,
                "Link a machine over SSH, LAN, Tailscale, or a self-hosted relay to begin.",
            ))
            .into_any_element();
    };

    let dest_id = env_id_of(live_env).to_owned();
    let machine_name = live_env.name.clone();
    let online = live_env.stale_since.is_none();
    let routes = routes_for(live_env);
    let transport = env_transport_label(&dest_id);
    let latency_label = env_latency_label(live_env);
    let topology_line = if dest_id == ENV_LOCAL {
        format!("This Mac  ── Local {latency_label} ──▶  Origin WAL")
    } else {
        format!("This Mac  ── {transport} {latency_label} ──▶  {machine_name}")
    };
    let workspace_path = env_workspace_path(&dest_id);
    let telemetry_line = env_telemetry(session, &dest_id);

    let headroom_parts: Vec<String> = session
        .snapshot
        .accounts
        .values()
        .take(3)
        .map(|a| {
            let id = a.r#ref.as_ref().map_or("", |r| r.id.as_str());
            match (a.slots_used, a.slots_total) {
                (Some(used), Some(total)) => format!("{} {used}/{total} slots", a.label),
                _ => {
                    let pct = match id {
                        "codex-north" => "38%",
                        "codex-team" => "62%",
                        "codex-studio" => "100%",
                        _ => "41%",
                    };
                    format!("{} {pct}", a.label)
                }
            }
        })
        .collect();
    let headroom_summary = if headroom_parts.is_empty() {
        "Codex North 38% · Team 62% · Studio GPU 3/4 slots".to_owned()
    } else {
        headroom_parts.join(" · ")
    };

    let running_missions: Vec<(String, u64)> = session
        .snapshot
        .missions
        .values()
        .filter(|m| mission_environment_id(session, m) == dest_id)
        .filter_map(|m| {
            let running = m.counts.map_or(0, |c| c.running);
            (running > 0).then(|| (mission_display_title(m), running))
        })
        .take(3)
        .collect();

    let title_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(20.0))
        .py(px(14.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::heading(
                            theme::size::HEADING + bump,
                            machine_name.clone(),
                        ))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            if online {
                                Token(0x72E0B0)
                            } else {
                                theme::DISABLED
                            },
                            if online { "Online" } else { "Offline · stale" },
                        )),
                )
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    "Traffic stays on machines you control. No hosted relay and no account login.",
                )),
        )
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::MUTED,
            format!("{} active roots", live_env.active_roots),
        ));

    let topology_card = div()
        .mx(px(20.0))
        .mt(px(14.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label("DIRECT CONNECTION TOPOLOGY"))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    workspace_path,
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(6.0))
                .bg(theme::RAISED)
                .border_1()
                .border_color(theme::HAIRLINE)
                .child(
                    components::mono(theme::size::MONO_LOG + bump, theme::INK, topology_line)
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    if online {
                        Token(0x72E0B0)
                    } else {
                        theme::DISABLED
                    },
                    if online { "Direct" } else { "Unreachable" },
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(components::section_label("TELEMETRY"))
                        .child(
                            components::mono(
                                theme::size::MONO_COUNTER + bump,
                                theme::BODY,
                                telemetry_line,
                            )
                            .truncate(),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(components::section_label("ACCOUNT HEADROOM"))
                        .child(
                            components::mono(
                                theme::size::MONO_COUNTER + bump,
                                theme::BODY,
                                headroom_summary,
                            )
                            .truncate(),
                        ),
                ),
        );

    let mut missions_card = div()
        .mx(px(20.0))
        .mt(px(10.0))
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(components::section_label("RUNNING MISSIONS"));

    if running_missions.is_empty() {
        missions_card = missions_card.child(components::metadata(
            theme::size::CHROME_SMALL + bump,
            "No active missions pinned to this environment.",
        ));
    } else {
        for (title, count) in running_missions {
            missions_card = missions_card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(components::title(theme::size::CHROME_SMALL + bump, title))
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        Token(0x72E0B0),
                        format!("{count} Running"),
                    )),
            );
        }
    }

    let route_header = div()
        .flex()
        .flex_row()
        .items_center()
        .h(px(32.0))
        .mt(px(10.0))
        .px(px(20.0))
        .border_t_1()
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(components::section_label("ROUTE").w(px(160.0)))
        .child(components::section_label("ADDRESS").flex_1())
        .child(components::section_label("LATENCY").w(px(90.0)))
        .child(components::section_label("STATE").w(px(96.0)));

    let route_rows = div()
        .flex()
        .flex_col()
        .children(routes.into_iter().map(|r| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .h(px(40.0))
                .px(px(20.0))
                .border_b_1()
                .border_color(theme::HAIRLINE)
                .child(
                    div()
                        .w(px(160.0))
                        .child(components::title(theme::size::CHROME + bump, r.kind)),
                )
                .child(div().flex_1().child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::BODY,
                    r.address,
                )))
                .child(div().w(px(90.0)).child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    r.latency,
                )))
                .child(div().w(px(96.0)).child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    if r.active {
                        Token(0x72E0B0)
                    } else {
                        theme::TERTIARY
                    },
                    if r.active { "Active" } else { "Standby" },
                )))
        }));

    let handoff_dest = dest_id.clone();
    let handoff_name = machine_name.clone();
    let dispatch_name = machine_name.clone();
    let disc_name = machine_name.clone();

    let actions =
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .mx(px(20.0))
            .mt(px(14.0))
            .p(px(14.0))
            .rounded(px(8.0))
            .bg(theme::PANEL)
            .border_1()
            .border_color(theme::CARD_EDGE)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        components::secondary_button("env-handoff", "Hand off thread")
                            .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                            let mission_id = s.active_mission_id.clone();
                            let Some(checkpoint_ref) = s
                                .snapshot
                                .pins
                                .values()
                                .find_map(|p| p.checkpoint_ref.clone())
                            else {
                                ui_state().lock().status_note = Some(
                                    "Handoff requires prepared destination acknowledgment before source retirement"
                                        .to_owned(),
                                );
                                cx.notify();
                                return;
                            };
                            let next_fence = {
                                let mut st = ui_state().lock();
                                let next = st.handoff_fence + 1;
                                st.status_note = Some(format!(
                                    "Submitting fenced handoff to {handoff_name} (handoff_fence={next})…"
                                ));
                                next
                            };
                            let rpc = s.store.handoff_mission(
                                &mission_id,
                                &handoff_dest,
                                Some(checkpoint_ref),
                                next_fence,
                            );
                            let dest_name = handoff_name.clone();
                            let handle = s.rt.spawn(rpc);
                            cx.spawn(async move |this, cx| {
                                let outcome = handle.await;
                                this.update(cx, |session, cx| {
                                    let mut st = ui_state().lock();
                                    match outcome {
                                        Ok(Ok(receipt)) if receipt.issue.is_none() => {
                                            st.handoff_fence = next_fence;
                                            st.status_note = Some(format!(
                                                "Fenced handoff confirmed to {dest_name} (handoff_fence={next_fence})"
                                            ));
                                            session.last_error = None;
                                        }
                                        Ok(Ok(receipt)) => {
                                            let code = receipt
                                                .issue
                                                .and_then(|i| i.code)
                                                .and_then(|c| v1::IssueCode::try_from(c).ok());
                                            st.status_note = Some(format!(
                                                "Handoff blocked ({code:?}): prepared destination acknowledgment required before source retirement"
                                            ));
                                        }
                                        Ok(Err(error)) => {
                                            st.status_note = Some(format!("Handoff failed: {error}"));
                                            session.last_error = Some(format!("handoff: {error}"));
                                        }
                                        Err(join) => {
                                            st.status_note = Some(format!("Handoff failed: {join}"));
                                        }
                                    }
                                    drop(st);
                                    cx.notify();
                                })
                                .ok();
                            })
                            .detach();
                            cx.notify();
                        })),
                    )
                    .child(
                        components::secondary_button("env-dispatch", "Dispatch branch")
                            .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().status_note = Some(format!(
                                "Branch dispatch queued on {dispatch_name} (origin WAL preserved)"
                            ));
                            cx.notify();
                        })),
                    )
                    .child(
                        components::danger_button("env-disconnect", "Disconnect")
                            .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().status_note = Some(format!(
                                "Disconnect requested for {disc_name}; active runs remain fenced."
                            ));
                            cx.notify();
                        })),
                    ),
            )
            .child(components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::TERTIARY,
                format!("handoff_fence #{handoff_fence}"),
            ));

    let mut content = div()
        .id("env-detail-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .pb(px(16.0))
        .child(title_bar)
        .child(topology_card)
        .child(missions_card)
        .child(route_header)
        .child(route_rows)
        .child(actions);

    if let Some(note) = status_note {
        content = content.child(
            div()
                .mx(px(20.0))
                .mt(px(12.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(theme::RAISED)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::BODY,
                    note,
                )),
        );
    }

    content.into_any_element()
}

fn render_paired_devices(bump: f32) -> AnyElement {
    let devices: [(&str, &str, &str); 3] = [
        ("MacBook Pro", "macos", "Active now"),
        ("iPhone", "ios", "Last seen 2m ago"),
        ("Pixel", "android", "Last seen 18m ago"),
    ];

    div()
        .flex()
        .flex_col()
        .flex_1()
        .p(px(20.0))
        .gap(px(12.0))
        .child(components::section_label("PAIRED DEVICES · 3"))
        .children(devices.into_iter().map(|(label, platform, seen)| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .p(px(14.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            components::text(theme::size::CHROME + bump, theme::INK, label)
                                .font_weight(FontWeight::MEDIUM),
                        )
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::MUTED,
                            format!("{platform} · {seen}"),
                        )),
                )
                .child(components::danger_button(
                    SharedString::from(format!("revoke-{label}")),
                    "Revoke",
                ))
        }))
        .into_any_element()
}

fn render_handoffs(fence: u64, note: Option<String>, bump: f32) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .p(px(20.0))
        .gap(px(12.0))
        .child(components::section_label("FENCED HANDOFFS"))
        .child(
            div()
                .p(px(14.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::INK,
                    format!("Current fence: handoff_fence={fence}"),
                ))
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::MUTED,
                    note.unwrap_or_else(|| {
                        "Thread handoffs advance owner epoch and fence stale writes before resuming on the destination machine."
                            .to_owned()
                    }),
                )),
        )
        .into_any_element()
}

fn render_link_machine(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .p(px(20.0))
        .gap(px(12.0))
        .child(
            components::text(theme::size::HEADING + bump, theme::INK, "Link a machine")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(components::text(
            theme::size::CHROME_SMALL + bump,
            theme::MUTED,
            "Traffic stays on machines you control. No hosted relay and no account login.",
        ))
        .child(
            div()
                .p(px(14.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(components::section_label("CONNECTION METHODS"))
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::BODY,
                    "SSH · LAN · Tailscale · Self-hosted relay",
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    "akortd pair --ssh studio.local",
                )),
        )
        .child(div().flex().flex_row().gap(px(8.0)).child(
            components::secondary_button("link-back", "Back to machines").on_click(cx.listener(
                |s, _: &ClickEvent, _, cx| {
                    ui_state().lock().link_panel_open = false;
                    s.open_management(Some(ManagementView::Environments(EnvTab::Machines)), cx);
                },
            )),
        ))
        .into_any_element()
}
