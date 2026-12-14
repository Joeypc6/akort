//! Environments: 3-mode remote connect, sovereign machines, real routes, and fenced handoffs.

use std::collections::HashSet;
use std::sync::OnceLock;

use akort_client::StoreSnapshot;
use akort_client::shadow::atlas::{
    ENV_LOCAL, ENV_STUDIO, MISSION_USAGE, PROJECT_ATLAS, PROJECT_BEACON,
};
use chrono::DateTime;
use gpui::{
    AnyElement, ClickEvent, Context, Div, Entity, EntityId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use parking_lot::Mutex;

use crate::components;
use crate::layout::{LayoutMode, LayoutRects, MANAGEMENT_LIST_W};
use crate::session::{DesktopSession, EnvTab, ManagementView, SettingsTab};
use crate::text_input::{TextInput, TextInputConfig, TextInputEvent, input_for};
use crate::theme::{self, Token};
use crate::v1;

const SEARCH_INPUT_KEY: &str = "env-machine-search";
const TS_IP_INPUT_KEY: &str = "env-connect-ts-ip";
const TS_CODE_INPUT_KEY: &str = "env-connect-ts-code";
const DIRECT_HOST_INPUT_KEY: &str = "env-connect-direct-host";
const DAEMON_LINK_RPC_UNAVAILABLE: &str = "Requires daemon link RPC";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MachinesSubTab {
    Machines,
    PairedDevices,
    Handoffs,
}

struct EnvUiState {
    sub_tab: MachinesSubTab,
    selected_env: String,
    search_query: String,
    portrait_picker_open: bool,
    direct_ip_expanded: bool,
    direct_tls_verified: bool,
    direct_firewall_configured: bool,
    ts_ip: String,
    ts_code: String,
    direct_host: String,
    handoff_confirm_env: Option<String>,
}

impl Default for EnvUiState {
    fn default() -> Self {
        Self {
            sub_tab: MachinesSubTab::Machines,
            selected_env: ENV_STUDIO.to_owned(),
            search_query: String::new(),
            portrait_picker_open: false,
            direct_ip_expanded: false,
            direct_tls_verified: false,
            direct_firewall_configured: false,
            ts_ip: String::new(),
            ts_code: String::new(),
            direct_host: String::new(),
            handoff_confirm_env: None,
        }
    }
}

fn ui_state() -> &'static Mutex<EnvUiState> {
    static STATE: OnceLock<Mutex<EnvUiState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(EnvUiState::default()))
}

fn subscribed_inputs() -> &'static Mutex<HashSet<EntityId>> {
    static IDS: OnceLock<Mutex<HashSet<EntityId>>> = OnceLock::new();
    IDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn bound_input(
    key: &'static str,
    placeholder: &'static str,
    monospace: bool,
    cx: &mut Context<DesktopSession>,
    on_change: fn(&mut EnvUiState, String),
) -> Entity<TextInput> {
    let mut cfg = TextInputConfig::single_line(placeholder);
    cfg.monospace = monospace;
    cfg.font_size = if monospace {
        theme::size::MONO_LOG
    } else {
        theme::size::CHROME
    };
    cfg.line_height = if monospace {
        theme::size::MONO_LOG_LINE
    } else {
        18.0
    };
    let input = input_for(key, cfg, cx);
    let id = input.entity_id();
    if subscribed_inputs().lock().insert(id) {
        cx.subscribe(&input, move |_session, _entity, event, cx| {
            if let TextInputEvent::Change(next) = event {
                on_change(&mut ui_state().lock(), next.clone());
                cx.notify();
            }
        })
        .detach();
    }
    input
}

fn env_id_of(env: &v1::Environment) -> &str {
    env.r#ref.as_ref().map_or("", |r| r.id.as_str())
}

fn route_kind_label(kind: Option<i32>) -> &'static str {
    match kind.and_then(|k| v1::ConnectionRouteKind::try_from(k).ok()) {
        Some(v1::ConnectionRouteKind::Local) => "Local",
        Some(v1::ConnectionRouteKind::Lan) => "LAN",
        Some(v1::ConnectionRouteKind::Tailscale) => "Tailscale",
        Some(v1::ConnectionRouteKind::Ssh) => "SSH",
        Some(v1::ConnectionRouteKind::SelfHostedRelay) => "Self-hosted relay",
        Some(v1::ConnectionRouteKind::DirectPublic) => "Direct public",
        None => "Route",
    }
}

fn env_transport_label(session: &DesktopSession, env_id: &str) -> &'static str {
    if let Some(route) = session.snapshot.preferred_route(env_id) {
        return route_kind_label(route.kind);
    }
    if env_id == ENV_LOCAL {
        "Local"
    } else {
        "Unconfigured"
    }
}

fn format_proto_ts(seconds: i64, nanos: i32) -> String {
    let nanos = nanos.clamp(0, 999_999_999) as u32;
    DateTime::from_timestamp(seconds, nanos)
        .map(|dt| dt.format("%H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "Unknown".to_owned())
}

fn env_latency_label(env: &v1::Environment) -> String {
    if env.stale_since.is_some() {
        return "Offline".to_owned();
    }
    match env.latency_ms {
        Some(0) => "<1 ms".to_owned(),
        Some(ms) => format!("{ms} ms"),
        None => "—".to_owned(),
    }
}

fn env_summary(session: &DesktopSession, env: &v1::Environment) -> String {
    let id = env_id_of(env);
    let transport = env_transport_label(session, id);
    format!("{transport} · {}", env_latency_label(env))
}

fn live_environments<'a>(session: &'a DesktopSession, query: &str) -> Vec<&'a v1::Environment> {
    let needle = query.trim().to_ascii_lowercase();
    let mut envs: Vec<&v1::Environment> = session
        .snapshot
        .environments
        .values()
        .filter(|env| {
            if needle.is_empty() {
                return true;
            }
            let id = env_id_of(env);
            let transport = env_transport_label(session, id);
            env.name.to_ascii_lowercase().contains(&needle)
                || id.to_ascii_lowercase().contains(&needle)
                || transport.to_ascii_lowercase().contains(&needle)
        })
        .collect();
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

fn thread_environment_id<'a>(session: &'a DesktopSession, mission: &'a v1::Mission) -> &'a str {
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

fn thread_display_title(mission: &v1::Mission) -> String {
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

fn direct_public_ip_ready(tls_verified: bool, firewall_configured: bool) -> bool {
    tls_verified && firewall_configured
}

fn tailscale_connect_ready(ip: &str, code: &str) -> bool {
    !ip.trim().is_empty() && !code.trim().is_empty()
}

fn direct_connect_disabled_reason(tls_verified: bool, firewall_configured: bool) -> &'static str {
    if direct_public_ip_ready(tls_verified, firewall_configured) {
        DAEMON_LINK_RPC_UNAVAILABLE
    } else {
        "Confirm both TLS certificate verification and firewall IP allowlist before connecting."
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TailscalePeerState {
    Unpaired,
    ReadyToPair {
        ip: String,
    },
    PairedExisting {
        env_id: String,
        env_name: String,
        address: String,
        online: bool,
    },
}

impl TailscalePeerState {
    fn is_paired(&self) -> bool {
        matches!(self, Self::PairedExisting { .. })
    }
}

fn matched_paired_tailscale_env<'a>(
    snapshot: &'a StoreSnapshot,
    ts_ip: &str,
) -> Option<(&'a v1::Environment, &'a v1::ConnectionRoute)> {
    let needle = ts_ip.trim();
    if needle.is_empty() {
        return None;
    }
    let route = snapshot.connection_routes.values().find(|r| {
        if r.kind != Some(v1::ConnectionRouteKind::Tailscale as i32) {
            return false;
        }
        let addr = r.address.trim();
        let host = addr.split(':').next().unwrap_or(addr);
        addr.eq_ignore_ascii_case(needle) || host.eq_ignore_ascii_case(needle)
    })?;
    let env = snapshot.environments.get(&route.environment_id)?;
    Some((env, route))
}

fn tailscale_peer_state(
    snapshot: &StoreSnapshot,
    ts_ip: &str,
    ts_code: &str,
) -> TailscalePeerState {
    if let Some((env, route)) = matched_paired_tailscale_env(snapshot, ts_ip) {
        return TailscalePeerState::PairedExisting {
            env_id: env_id_of(env).to_owned(),
            env_name: env.name.clone(),
            address: route.address.clone(),
            online: env.stale_since.is_none(),
        };
    }
    if tailscale_connect_ready(ts_ip, ts_code) {
        TailscalePeerState::ReadyToPair {
            ip: ts_ip.trim().to_owned(),
        }
    } else {
        TailscalePeerState::Unpaired
    }
}

fn tailscale_fingerprint_copy(
    state: &TailscalePeerState,
) -> (String, Option<(&'static str, Token)>) {
    match state {
        TailscalePeerState::Unpaired => (
            "Enter Tailscale IP and one-time pairing code to verify device fingerprint".to_owned(),
            None,
        ),
        TailscalePeerState::ReadyToPair { .. } => {
            ("Pairing awaits daemon link handshake".to_owned(), None)
        }
        TailscalePeerState::PairedExisting {
            env_name,
            address,
            online,
            ..
        } => (
            format!("{env_name} ({address}) · Linked over Tailscale"),
            Some((
                if *online { "Linked" } else { "Offline" },
                if *online {
                    Token(0x72E0B0)
                } else {
                    theme::MUTED
                },
            )),
        ),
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
    let is_portrait = layout.mode == LayoutMode::Portrait;
    let connect_open = env_tab == EnvTab::Connect;

    let (sub_tab, selected_env, search_query, portrait_picker_open) = {
        let st = ui_state().lock();
        (
            st.sub_tab,
            st.selected_env.clone(),
            st.search_query.clone(),
            st.portrait_picker_open,
        )
    };

    let header = render_header(sub_tab, connect_open, bump, cx);
    let detail = if connect_open {
        render_connect_panel(session, bump, cx)
    } else {
        match sub_tab {
            MachinesSubTab::Machines => render_machine_detail(session, &selected_env, bump, cx),
            MachinesSubTab::PairedDevices => render_paired_devices(bump),
            MachinesSubTab::Handoffs => render_handoffs(session, bump),
        }
    };

    let mut detail_col = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(theme::BG);

    if is_portrait {
        detail_col = detail_col.child(render_portrait_machine_selector(
            session,
            &selected_env,
            portrait_picker_open,
            bump,
            cx,
        ));
    }

    detail_col = detail_col.child(detail);

    let mut body = div().flex().flex_row().flex_1().min_h_0().w_full();
    if show_master {
        body = body.child(render_master_list(
            session,
            &selected_env,
            &search_query,
            bump,
            cx,
        ));
    }
    body = body.child(detail_col);

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .child(header)
        .child(body)
        .into_any_element()
}

fn render_header(
    sub_tab: MachinesSubTab,
    connect_open: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Div {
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
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::icon("monitor", 16.0, theme::INK))
                        .child(
                            components::text(18.0 + bump, theme::INK, "Environments")
                                .font_weight(FontWeight::SEMIBOLD),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .children(tabs.into_iter().map(|(target, label)| {
                            let active = !connect_open && sub_tab == target;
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
                                    st.portrait_picker_open = false;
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
                    if connect_open {
                        components::secondary_button("env-connect-toggle", "Back to machines")
                    } else {
                        components::primary_button("env-connect-toggle", "Connect")
                    }
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        let next_tab = if connect_open {
                            EnvTab::Machines
                        } else {
                            EnvTab::Connect
                        };
                        ui_state().lock().portrait_picker_open = false;
                        s.open_management(Some(ManagementView::Environments(next_tab)), cx);
                    })),
                )
                .child(
                    components::secondary_button("env-close", "Close").on_click(cx.listener(
                        |s, _: &ClickEvent, _, cx| {
                            ui_state().lock().portrait_picker_open = false;
                            s.open_management(None, cx);
                        },
                    )),
                ),
        )
}

fn render_portrait_machine_selector(
    session: &DesktopSession,
    selected_env: &str,
    open: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Div {
    let envs = live_environments(session, "");
    let current = session
        .snapshot
        .environments
        .get(selected_env)
        .or_else(|| envs.first().copied());
    let current_name = current.map_or("Select machine".to_owned(), |e| e.name.clone());
    let current_summary = current.map_or_else(String::new, |e| env_summary(session, e));
    let current_online = current.is_some_and(|e| e.stale_since.is_none());

    let mut wrapper = div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .px(px(14.0))
        .py(px(8.0))
        .gap(px(6.0))
        .child(
            div()
                .id("env-portrait-machine-picker")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(34.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .hover(|s| s.border_color(theme::HOVER_EDGE))
                .cursor_pointer()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .min_w_0()
                        .child(div().flex_none().size(px(6.0)).rounded_full().bg(
                            if current_online {
                                Token(0x72E0B0)
                            } else {
                                theme::DISABLED
                            },
                        ))
                        .child(components::title(theme::size::CHROME + bump, current_name))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::MUTED,
                            current_summary,
                        )),
                )
                .child(components::icon(
                    if open {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    13.0,
                    theme::MUTED,
                ))
                .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                    let mut st = ui_state().lock();
                    st.portrait_picker_open = !st.portrait_picker_open;
                    cx.notify();
                })),
        );

    if open {
        let mut dropdown = div()
            .flex()
            .flex_col()
            .rounded(px(7.0))
            .bg(theme::MENU)
            .border_1()
            .border_color(theme::LIP)
            .py(px(4.0))
            .gap(px(2.0));
        for env in envs {
            let id = env_id_of(env).to_owned();
            let active = id == selected_env;
            let online = env.stale_since.is_none();
            let summary = env_summary(session, env);
            dropdown = dropdown.child(
                div()
                    .id(SharedString::from(format!("env-portrait-opt-{id}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(34.0))
                    .mx(px(4.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .bg(if active { theme::RAISED } else { theme::MENU })
                    .hover(|s| s.bg(theme::RAISED))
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
                            .child(components::text(
                                theme::size::CHROME + bump,
                                if active { theme::INK } else { theme::BODY },
                                env.name.clone(),
                            )),
                    )
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::MUTED,
                        summary,
                    ))
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        let mut st = ui_state().lock();
                        st.selected_env = id.clone();
                        st.sub_tab = MachinesSubTab::Machines;
                        st.portrait_picker_open = false;
                        st.handoff_confirm_env = None;
                        drop(st);
                        s.open_management(Some(ManagementView::Environments(EnvTab::Machines)), cx);
                    })),
            );
        }
        wrapper = wrapper.child(dropdown);
    }

    wrapper
}

fn render_master_list(
    session: &DesktopSession,
    selected_env: &str,
    search_query: &str,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Div {
    let envs = live_environments(session, search_query);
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

    let search_input = bound_input(
        SEARCH_INPUT_KEY,
        "Search machines…",
        false,
        cx,
        |st, next| st.search_query = next,
    );

    let search_box = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .flex_none()
        .h(px(34.0))
        .mx(px(8.0))
        .mb(px(6.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(components::icon("search", 13.0, theme::TERTIARY))
        .child(div().flex_1().min_w_0().child(search_input));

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
            session,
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
                session,
                env,
                active_id == env_id_of(env),
                false,
                bump,
                cx,
            ));
        }
    }

    if envs.is_empty() {
        list = list.child(div().px(px(14.0)).py(px(10.0)).child(components::metadata(
            theme::size::CHROME_SMALL + bump,
            "No machines match your search.",
        )));
    }

    list
}

fn machine_row(
    session: &DesktopSession,
    env: &v1::Environment,
    active: bool,
    online: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let env_id = env_id_of(env).to_owned();
    let summary = env_summary(session, env);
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
        .hover(|s| s.bg(theme::RAISED))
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
        // Always switch back to EnvTab::Machines so clicking a machine never locks behind Connect.
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            let mut st = ui_state().lock();
            st.selected_env = env_id.clone();
            st.sub_tab = MachinesSubTab::Machines;
            st.handoff_confirm_env = None;
            drop(st);
            s.open_management(Some(ManagementView::Environments(EnvTab::Machines)), cx);
        }))
        .into_any_element()
}

fn render_machine_detail(
    session: &DesktopSession,
    selected_env: &str,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let envs = live_environments(session, "");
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
                "Open Connect to pair a machine over Tailscale, Coordination Server, or Direct Public IP.",
            ))
            .into_any_element();
    };

    let dest_id = env_id_of(live_env).to_owned();
    let machine_name = live_env.name.clone();
    let online = live_env.stale_since.is_none();
    let routes = session.snapshot.environment_routes(&dest_id);
    let preferred = session.snapshot.preferred_route(&dest_id);
    let transport = env_transport_label(session, &dest_id);
    let latency_label = env_latency_label(live_env);
    let last_contact_label = live_env.last_contact.as_ref().map_or_else(
        || "Unknown".to_owned(),
        |ts| format_proto_ts(ts.seconds, ts.nanos),
    );
    let stale_since_label = live_env
        .stale_since
        .as_ref()
        .map(|ts| format_proto_ts(ts.seconds, ts.nanos));

    let handoff_confirming =
        ui_state().lock().handoff_confirm_env.as_deref() == Some(dest_id.as_str());

    let running_threads: Vec<(String, u64)> = session
        .snapshot
        .missions
        .values()
        .filter(|m| thread_environment_id(session, m) == dest_id)
        .filter_map(|m| {
            let running = m.counts.map_or(0, |c| c.running);
            (running > 0).then(|| (thread_display_title(m), running))
        })
        .take(4)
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
                    format!(
                        "Last contact: {last_contact_label} · Latency: {latency_label}{}",
                        stale_since_label
                            .as_ref()
                            .map_or(String::new(), |s| format!(" · Stale since: {s}"))
                    ),
                )),
        )
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::MUTED,
            if live_env.active_roots == 1 {
                "1 active root".to_owned()
            } else {
                format!("{} active roots", live_env.active_roots)
            },
        ));

    let preferred_addr = preferred
        .map(|r| r.address.as_str())
        .unwrap_or("No active route");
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
                .child(components::section_label("ACTIVE ROUTE"))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    preferred_addr.to_owned(),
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
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::icon("monitor", 14.0, theme::INK))
                        .child(
                            components::mono(
                                theme::size::MONO_LOG + bump,
                                theme::INK,
                                "This machine",
                            )
                            .font_weight(FontWeight::MEDIUM),
                        )
                        .child(components::icon("arrow-right", 13.0, theme::MUTED))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::MUTED,
                            format!("{transport} · {latency_label}"),
                        ))
                        .child(components::icon("arrow-right", 13.0, theme::MUTED))
                        .child(components::icon(
                            if dest_id == ENV_LOCAL {
                                "shield-check"
                            } else {
                                "network"
                            },
                            14.0,
                            theme::INK,
                        ))
                        .child(
                            components::mono(
                                theme::size::MONO_LOG + bump,
                                theme::INK,
                                machine_name.clone(),
                            )
                            .font_weight(FontWeight::MEDIUM),
                        ),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    if online {
                        Token(0x72E0B0)
                    } else {
                        theme::DISABLED
                    },
                    if online { "Connected" } else { "Unreachable" },
                )),
        );

    let mut threads_card = div()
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
        .child(components::section_label("RUNNING THREADS"));

    if running_threads.is_empty() {
        threads_card = threads_card.child(components::metadata(
            theme::size::CHROME_SMALL + bump,
            "No active threads pinned to this environment.",
        ));
    } else {
        for (title, count) in running_threads {
            threads_card = threads_card.child(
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
        .child(components::section_label("ROUTE").w(px(150.0)))
        .child(components::section_label("ADDRESS").flex_1())
        .child(components::section_label("LAST OK").w(px(110.0)))
        .child(components::section_label("STATE").w(px(90.0)));

    let route_rows = if routes.is_empty() {
        div()
            .px(px(20.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .child(components::metadata(
                theme::size::CHROME_SMALL + bump,
                "No routes reported for this machine.",
            ))
    } else {
        div()
            .flex()
            .flex_col()
            .children(routes.into_iter().map(|r| {
                let kind = route_kind_label(r.kind);
                let last_ok = r.last_ok.as_ref().map_or_else(
                    || "—".to_owned(),
                    |ts| format_proto_ts(ts.seconds, ts.nanos),
                );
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
                            .w(px(150.0))
                            .child(components::title(theme::size::CHROME + bump, kind)),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            components::mono(
                                theme::size::MONO_LOG + bump,
                                theme::BODY,
                                r.address.clone(),
                            )
                            .truncate(),
                        ),
                    )
                    .child(div().w(px(110.0)).child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::MUTED,
                        last_ok,
                    )))
                    .child(div().w(px(90.0)).child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        if r.preferred && online {
                            Token(0x72E0B0)
                        } else {
                            theme::TERTIARY
                        },
                        if r.preferred && online {
                            "Preferred"
                        } else {
                            "Standby"
                        },
                    )))
            }))
    };

    let is_current_env = dest_id == session.snapshot.environment_id;
    let handoff_btn: AnyElement = if !online {
        components::disabled_cta(
            "env-handoff-offline",
            "Hand off thread",
            "Machine is offline. Retry connection before handing off a thread.",
        )
        .into_any_element()
    } else if is_current_env {
        components::disabled_cta(
            "env-handoff-current",
            "Hand off thread",
            "The active thread is already running on this machine.",
        )
        .into_any_element()
    } else {
        let target_id = dest_id.clone();
        components::primary_button("env-handoff-arm", "Hand off thread")
            .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                ui_state().lock().handoff_confirm_env = Some(target_id.clone());
                cx.notify();
            }))
            .into_any_element()
    };

    let mut action_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(handoff_btn);

    if !online {
        action_row = action_row.child(components::disabled_cta(
            "env-retry-offline-disabled",
            "Retry",
            DAEMON_LINK_RPC_UNAVAILABLE,
        ));
    }

    if dest_id != ENV_LOCAL {
        action_row = action_row.child(components::disabled_cta(
            "env-revoke-machine-disabled",
            "Revoke",
            DAEMON_LINK_RPC_UNAVAILABLE,
        ));
    }

    let mut actions = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .mx(px(20.0))
        .mt(px(14.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(action_row);

    if handoff_confirming {
        let dest_for_exec = dest_id.clone();
        let dest_label = machine_name.clone();
        let paused = session.is_paused();
        actions = actions.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(theme::RAISED)
                .border_1()
                .border_color(theme::PRIMARY)
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::BODY,
                    if paused {
                        format!("Thread is paused. Fence owner epoch and transfer to {dest_label}?")
                    } else {
                        format!(
                            "Pause active thread, fence owner epoch, and transfer to {dest_label}?"
                        )
                    },
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .flex_none()
                        .gap(px(6.0))
                        .child(
                            components::primary_button(
                                "env-handoff-confirm",
                                if paused {
                                    "Confirm handoff"
                                } else {
                                    "Pause & hand off"
                                },
                            )
                            .h(px(24.0))
                            .px(px(10.0))
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    ui_state().lock().handoff_confirm_env = None;
                                    if !s.is_paused() {
                                        s.pause_or_resume_tree(cx);
                                    }
                                    s.handoff_thread_to_environment(&dest_for_exec, cx);
                                },
                            )),
                        )
                        .child(
                            components::secondary_button("env-handoff-cancel", "Cancel")
                                .h(px(24.0))
                                .px(px(10.0))
                                .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                                    ui_state().lock().handoff_confirm_env = None;
                                    cx.notify();
                                })),
                        ),
                ),
        );
    }

    actions = actions.child(components::text(
        theme::size::CHROME_SMALL + bump,
        theme::TERTIARY,
        "Thread handoffs pause active runs and advance the owner fence before resuming on the destination machine.",
    ));

    div()
        .id("env-detail-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .pb(px(16.0))
        .child(title_bar)
        .child(topology_card)
        .child(threads_card)
        .child(route_header)
        .child(route_rows)
        .child(actions)
        .into_any_element()
}

fn render_paired_devices(bump: f32) -> AnyElement {
    let devices: [(&str, &str, &str); 3] = [
        ("MacBook Pro", "macos", "Active now"),
        ("iPhone", "ios", "Last seen 2m ago"),
        ("Pixel", "android", "Last seen 18m ago"),
    ];

    div()
        .id("env-paired-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(20.0))
        .gap(px(12.0))
        .child(components::section_label(format!(
            "PAIRED DEVICES · {}",
            devices.len()
        )))
        .children(devices.into_iter().map(|(label, platform, seen)| {
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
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
                        .justify_between()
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
                        .child(components::disabled_cta(
                            SharedString::from(format!("revoke-disabled-{label}")),
                            "Revoke",
                            DAEMON_LINK_RPC_UNAVAILABLE,
                        )),
                )
        }))
        .into_any_element()
}

fn render_handoffs(session: &DesktopSession, bump: f32) -> AnyElement {
    let active_thread = session
        .active_mission()
        .map_or(session.active_mission_id.as_str(), |m| m.title.as_str())
        .to_owned();
    let current_env = session
        .snapshot
        .environments
        .get(&session.snapshot.environment_id)
        .map_or_else(
            || session.snapshot.environment_id.clone(),
            |e| e.name.clone(),
        );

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
                .child(components::title(
                    theme::size::CHROME + bump,
                    format!("Active thread: {active_thread}"),
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    format!("Current owner environment: {current_env}"),
                ))
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::TERTIARY,
                    "Select a destination machine and confirm pause-and-fence to hand off the active thread.",
                )),
        )
        .into_any_element()
}

fn render_connect_panel(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let (ts_ip, ts_code, direct_expanded, tls_verified, firewall_configured) = {
        let st = ui_state().lock();
        (
            st.ts_ip.clone(),
            st.ts_code.clone(),
            st.direct_ip_expanded,
            st.direct_tls_verified,
            st.direct_firewall_configured,
        )
    };

    let ts_ip_input = bound_input(TS_IP_INPUT_KEY, "100.64.0.12", true, cx, |st, next| {
        st.ts_ip = next
    });
    let ts_code_input = bound_input(TS_CODE_INPUT_KEY, "AKRT-4920-8812", true, cx, |st, next| {
        st.ts_code = next
    });
    let direct_host_input = bound_input(
        DIRECT_HOST_INPUT_KEY,
        "203.0.113.10:7443",
        true,
        cx,
        |st, next| st.direct_host = next,
    );

    let peer_state = tailscale_peer_state(&session.snapshot, &ts_ip, &ts_code);
    let is_paired_existing = peer_state.is_paired();
    let (fingerprint_text, fingerprint_badge) = tailscale_fingerprint_copy(&peer_state);

    let ts_connect_btn = components::disabled_cta(
        "env-ts-connect-disabled",
        "Connect",
        DAEMON_LINK_RPC_UNAVAILABLE,
    )
    .into_any_element();

    let ts_reconnect_btn = components::disabled_cta(
        "env-ts-reconnect-disabled",
        "Reconnect",
        DAEMON_LINK_RPC_UNAVAILABLE,
    )
    .into_any_element();

    let ts_revoke_btn = components::disabled_cta(
        "env-ts-revoke-disabled",
        "Revoke key",
        DAEMON_LINK_RPC_UNAVAILABLE,
    )
    .into_any_element();

    let mut fingerprint_row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .bg(theme::RAISED)
        .border_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .min_w_0()
                .child(components::section_label("DEVICE KEY FINGERPRINT"))
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    if is_paired_existing {
                        theme::BODY
                    } else {
                        theme::MUTED
                    },
                    fingerprint_text,
                )),
        );
    if let Some((badge_label, badge_color)) = fingerprint_badge {
        fingerprint_row = fingerprint_row.child(
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    badge_color,
                    badge_label,
                )),
        );
    }

    let tailscale_card = div()
        .flex_1()
        .min_w(px(300.0))
        .p(px(16.0))
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::PRIMARY)
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::icon("shield-check", 15.0, Token(0x72E0B0)))
                        .child(components::heading(
                            theme::size::NODE_TITLE + bump,
                            "Tailscale + Pairing Code",
                        )),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(theme::STATUS_POSITIVE)
                        .child(components::text(
                            theme::size::TRAY_LABEL + bump,
                            Token(0x72E0B0),
                            "Recommended — Zero-Account Default",
                        )),
                ),
        )
        .child(components::metadata(
            theme::size::CHROME_SMALL + bump,
            "Direct peer-to-peer connection over your tailnet. No cloud account or hosted relay required.",
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(components::section_label("TAILSCALE IP (100.x.y.z)"))
                .child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(theme::RAISED)
                        .border_1()
                        .border_color(theme::CARD_EDGE)
                        .child(ts_ip_input),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(components::section_label("ONE-TIME PAIRING CODE"))
                .child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(theme::RAISED)
                        .border_1()
                        .border_color(theme::CARD_EDGE)
                        .child(ts_code_input),
                ),
        )
        .child(fingerprint_row)
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(ts_connect_btn)
                .child(ts_reconnect_btn)
                .child(ts_revoke_btn),
        );

    // 2. Akort Coordination Server (actix-web + Vite/React) — right beside Tailscale
    let coord = &session.coordination_account;
    let mut coord_card = div()
        .flex_1()
        .min_w(px(300.0))
        .p(px(16.0))
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::icon("network", 15.0, theme::INK))
                        .child(components::heading(
                            theme::size::NODE_TITLE + bump,
                            "Akort Coordination Server",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(theme::STATUS_POSITIVE)
                        .child(components::icon("shield-check", 12.0, Token(0x72E0B0)))
                        .child(components::text(
                            theme::size::TRAY_LABEL + bump,
                            Token(0x72E0B0),
                            "End-to-end encrypted payloads",
                        )),
                ),
        )
        .child(components::metadata(
            theme::size::CHROME_SMALL + bump,
            "Self-hostable actix-web + Vite/React coordination server for automatic device discovery.",
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(6.0))
                .bg(theme::RAISED)
                .border_1()
                .border_color(theme::HAIRLINE)
                .child(components::section_label("SERVER URL"))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::BODY,
                    coord.server_url.clone(),
                )),
        );

    if !coord.enabled {
        coord_card = coord_card
            .child(components::metadata(
                theme::size::CHROME_SMALL + bump,
                "Off by default to keep your workspace local-first. Enable in Settings to sync devices automatically.",
            ))
            .child(
                div().flex().flex_row().child(
                    components::secondary_button(
                        "env-coord-enable",
                        "Off — enable in Settings",
                    )
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.set_settings_tab(SettingsTab::Remote, cx);
                        s.set_settings_open(true, cx);
                    })),
                ),
            );
    } else if !coord.signed_in {
        coord_card = coord_card
            .child(components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::MUTED,
                "Enabled · Sign in to list synced devices",
            ))
            .child(
                div().flex().flex_row().child(
                    components::primary_button(
                        "env-coord-signin",
                        "Open Settings → Remote & Account",
                    )
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.set_settings_tab(SettingsTab::Remote, cx);
                        s.set_settings_open(true, cx);
                    })),
                ),
            );
    } else {
        let synced_envs = live_environments(session, "");
        let mut device_list =
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(components::section_label(format!(
                    "SYNCED DEVICES · {}",
                    synced_envs.len()
                )));
        for env in synced_envs {
            let id = env_id_of(env).to_owned();
            let online = env.stale_since.is_none();
            let summary = env_summary(session, env);
            device_list = device_list.child(
                div()
                    .id(SharedString::from(format!("env-coord-device-{id}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .bg(theme::RAISED)
                    .border_1()
                    .border_color(theme::HAIRLINE)
                    .hover(|s| s.border_color(theme::HOVER_EDGE))
                    .cursor_pointer()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().size(px(6.0)).rounded_full().bg(if online {
                                Token(0x72E0B0)
                            } else {
                                theme::DISABLED
                            }))
                            .child(components::title(
                                theme::size::CHROME_SMALL + bump,
                                env.name.clone(),
                            )),
                    )
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::MUTED,
                        summary,
                    ))
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        let mut st = ui_state().lock();
                        st.selected_env = id.clone();
                        st.sub_tab = MachinesSubTab::Machines;
                        drop(st);
                        s.open_management(Some(ManagementView::Environments(EnvTab::Machines)), cx);
                    })),
            );
        }
        coord_card = coord_card.child(device_list);
    }

    // 3. Direct Public IP — collapsed by default with warning badge + mandatory 2-checkbox gate
    let mut direct_card = div()
        .w_full()
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden()
        .child(
            div()
                .id("env-direct-ip-disclosure")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(12.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme::RAISED))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::icon(
                            if direct_expanded {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            },
                            14.0,
                            theme::MUTED,
                        ))
                        .child(components::title(
                            theme::size::CHROME + bump,
                            "Direct Public IP",
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(theme::STATUS_WARN)
                                .child(components::icon("triangle", 11.0, theme::RECONNECT))
                                .child(components::text(
                                    theme::size::TRAY_LABEL + bump,
                                    theme::RECONNECT,
                                    "Advanced (Not recommended for security)",
                                )),
                        ),
                )
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    if direct_expanded { "Hide" } else { "Expand" },
                ))
                .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                    let mut st = ui_state().lock();
                    st.direct_ip_expanded = !st.direct_ip_expanded;
                    cx.notify();
                })),
        );

    if direct_expanded {
        let direct_cta = components::disabled_cta(
            "env-direct-connect-disabled",
            "Connect via Public IP",
            direct_connect_disabled_reason(tls_verified, firewall_configured),
        )
        .into_any_element();

        direct_card = direct_card
            .child(components::hairline_h())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .p(px(16.0))
                    .child(
                        div()
                            .p(px(10.0))
                            .rounded(px(6.0))
                            .bg(theme::STATUS_WARN)
                            .border_1()
                            .border_color(theme::RECONNECT)
                            .child(components::text(
                                theme::size::CHROME_SMALL + bump,
                                theme::RECONNECT,
                                "Exposing a daemon port on a public IP increases attack surface. Prefer Tailscale + Pairing Code unless you manage strict TLS pinning and firewall allowlists.",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(components::section_label("HOST:PORT"))
                            .child(
                                div()
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(7.0))
                                    .bg(theme::RAISED)
                                    .border_1()
                                    .border_color(theme::CARD_EDGE)
                                    .child(direct_host_input),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(components::section_label("PRE-FLIGHT SECURITY CHECKLIST"))
                            .child(
                                preflight_checkbox(
                                    "env-direct-check-tls",
                                    "TLS certificate verified",
                                    tls_verified,
                                    bump,
                                )
                                .on_click(cx.listener(
                                    |_s, _: &ClickEvent, _, cx| {
                                        let mut st = ui_state().lock();
                                        st.direct_tls_verified = !st.direct_tls_verified;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                preflight_checkbox(
                                    "env-direct-check-firewall",
                                    "Firewall IP allowlist configured",
                                    firewall_configured,
                                    bump,
                                )
                                .on_click(cx.listener(
                                    |_s, _: &ClickEvent, _, cx| {
                                        let mut st = ui_state().lock();
                                        st.direct_firewall_configured =
                                            !st.direct_firewall_configured;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(div().flex().flex_row().child(direct_cta)),
            );
    }

    div()
        .id("env-connect-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(20.0))
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(components::heading(
                    theme::size::HEADING + bump,
                    "Connect a machine",
                ))
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    "Choose how this workstation connects to your remote machines.",
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(14.0))
                .child(tailscale_card)
                .child(coord_card),
        )
        .child(direct_card)
        .into_any_element()
}

fn preflight_checkbox(
    id: &'static str,
    label: &'static str,
    checked: bool,
    bump: f32,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .bg(theme::RAISED)
        .border_1()
        .border_color(if checked {
            theme::PRIMARY
        } else {
            theme::CARD_EDGE
        })
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .cursor_pointer()
        .child(components::icon(
            if checked { "square-check" } else { "square" },
            14.0,
            if checked {
                Token(0x72E0B0)
            } else {
                theme::MUTED
            },
        ))
        .child(components::text(
            theme::size::CHROME + bump,
            if checked { theme::INK } else { theme::BODY },
            label,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_public_ip_requires_both_preflight_checks() {
        assert!(!direct_public_ip_ready(false, false));
        assert!(!direct_public_ip_ready(true, false));
        assert!(!direct_public_ip_ready(false, true));
        assert!(direct_public_ip_ready(true, true));
    }

    #[test]
    fn tailscale_connect_requires_non_empty_ip_and_code() {
        assert!(!tailscale_connect_ready("", ""));
        assert!(!tailscale_connect_ready("100.64.0.12", "   "));
        assert!(!tailscale_connect_ready("   ", "AKRT-4920"));
        assert!(tailscale_connect_ready("100.64.0.12", "AKRT-4920"));
    }

    #[test]
    fn route_kind_labels_match_proto_variants() {
        assert_eq!(
            route_kind_label(Some(v1::ConnectionRouteKind::Local as i32)),
            "Local"
        );
        assert_eq!(
            route_kind_label(Some(v1::ConnectionRouteKind::Lan as i32)),
            "LAN"
        );
        assert_eq!(
            route_kind_label(Some(v1::ConnectionRouteKind::Tailscale as i32)),
            "Tailscale"
        );
        assert_eq!(
            route_kind_label(Some(v1::ConnectionRouteKind::Ssh as i32)),
            "SSH"
        );
        assert_eq!(
            route_kind_label(Some(v1::ConnectionRouteKind::SelfHostedRelay as i32)),
            "Self-hosted relay"
        );
        assert_eq!(route_kind_label(None), "Route");
    }

    #[test]
    fn default_ui_state_keeps_direct_public_ip_collapsed_and_unchecked() {
        let state = EnvUiState::default();
        assert!(!state.direct_ip_expanded);
        assert!(!state.direct_tls_verified);
        assert!(!state.direct_firewall_configured);
        assert!(!state.portrait_picker_open);
    }

    #[test]
    fn tailscale_pairing_state_stays_honest_when_unpaired_and_only_enables_paired_controls() {
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let mut envs = BTreeMap::new();
        envs.insert(
            ENV_STUDIO.to_owned(),
            v1::Environment {
                r#ref: Some(v1::Ref {
                    kind: "environment".to_owned(),
                    id: ENV_STUDIO.to_owned(),
                    revision: 1,
                    environment_id: ENV_STUDIO.to_owned(),
                }),
                name: "Studio".to_owned(),
                ..Default::default()
            },
        );
        let mut routes = BTreeMap::new();
        routes.insert(
            "route-studio-ts".to_owned(),
            v1::ConnectionRoute {
                r#ref: Some(v1::Ref {
                    kind: "route".to_owned(),
                    id: "route-studio-ts".to_owned(),
                    revision: 1,
                    environment_id: ENV_STUDIO.to_owned(),
                }),
                environment_id: ENV_STUDIO.to_owned(),
                kind: Some(v1::ConnectionRouteKind::Tailscale as i32),
                address: "100.64.0.12:7443".to_owned(),
                preferred: true,
                last_ok: None,
                tls_spki_sha256: None,
                next_spki_sha256: None,
                public_risk_acknowledged: false,
                coordination_url: None,
            },
        );
        let snap = StoreSnapshot {
            environments: Arc::new(envs),
            connection_routes: Arc::new(routes),
            ..StoreSnapshot::default()
        };

        let empty_state = tailscale_peer_state(&snap, "", "");
        assert_eq!(empty_state, TailscalePeerState::Unpaired);
        assert!(!empty_state.is_paired());
        let (empty_copy, empty_badge) = tailscale_fingerprint_copy(&empty_state);
        assert_eq!(
            empty_copy,
            "Enter Tailscale IP and one-time pairing code to verify device fingerprint"
        );
        assert!(empty_badge.is_none());
        assert!(!empty_copy.contains("SHA256:9f4c"));

        let new_peer = tailscale_peer_state(&snap, "100.64.0.99", "AKRT-4920");
        assert!(matches!(new_peer, TailscalePeerState::ReadyToPair { .. }));
        assert!(!new_peer.is_paired());
        let (ready_copy, ready_badge) = tailscale_fingerprint_copy(&new_peer);
        assert_eq!(ready_copy, "Pairing awaits daemon link handshake");
        assert!(ready_badge.is_none());

        let paired = tailscale_peer_state(&snap, "100.64.0.12", "");
        assert!(paired.is_paired());
        let (paired_copy, paired_badge) = tailscale_fingerprint_copy(&paired);
        assert!(paired_copy.contains("Studio"));
        assert!(!paired_copy.contains("SHA256:9f4c"));
        assert_eq!(paired_badge.map(|(lbl, _)| lbl), Some("Linked"));
        assert_eq!(DAEMON_LINK_RPC_UNAVAILABLE, "Requires daemon link RPC");
        assert_eq!(
            direct_connect_disabled_reason(true, true),
            "Requires daemon link RPC"
        );
        assert!(direct_connect_disabled_reason(false, true).contains("TLS certificate"));
    }
}
