//! Environments: sovereign machines, routes, paired devices and fenced handoffs.

use std::sync::OnceLock;

use akort_client::shadow::atlas::{ENV_BUILD, ENV_HOME, ENV_LAB, ENV_LOCAL, ENV_STUDIO};
use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use parking_lot::Mutex;

use crate::components;
use crate::layout::{LayoutRects, MANAGEMENT_LIST_W};
use crate::session::{DesktopSession, EnvTab, ManagementView};
use crate::theme::{self, Token};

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

struct MachineEntry {
    id: &'static str,
    name: &'static str,
    summary: &'static str,
    online: bool,
}

const MACHINES: [MachineEntry; 5] = [
    MachineEntry {
        id: ENV_LOCAL,
        name: "This Mac",
        summary: "Local · <1 ms",
        online: true,
    },
    MachineEntry {
        id: ENV_STUDIO,
        name: "Studio",
        summary: "SSH · 28 ms",
        online: true,
    },
    MachineEntry {
        id: ENV_LAB,
        name: "Lab box",
        summary: "LAN · 4 ms",
        online: true,
    },
    MachineEntry {
        id: ENV_HOME,
        name: "Home server",
        summary: "Self-hosted relay · 61 ms",
        online: true,
    },
    MachineEntry {
        id: ENV_BUILD,
        name: "Build host",
        summary: "Tailscale",
        online: false,
    },
];

struct RouteRow {
    kind: &'static str,
    address: &'static str,
    latency: &'static str,
    active: bool,
}

fn routes_for(env_id: &str) -> Vec<RouteRow> {
    match env_id {
        ENV_LOCAL => vec![RouteRow {
            kind: "Local",
            address: "unix:///run/akortd.sock",
            latency: "<1 ms",
            active: true,
        }],
        ENV_STUDIO => vec![
            RouteRow {
                kind: "SSH",
                address: "studio.local",
                latency: "28 ms",
                active: true,
            },
            RouteRow {
                kind: "LAN",
                address: "192.168.1.20",
                latency: "6 ms",
                active: false,
            },
            RouteRow {
                kind: "Tailscale",
                address: "studio · your tailnet",
                latency: "34 ms",
                active: false,
            },
            RouteRow {
                kind: "Self-hosted relay",
                address: "relay.home.lan",
                latency: "61 ms",
                active: false,
            },
        ],
        ENV_LAB => vec![RouteRow {
            kind: "LAN",
            address: "192.168.1.40",
            latency: "4 ms",
            active: true,
        }],
        ENV_HOME => vec![RouteRow {
            kind: "Self-hosted relay",
            address: "relay.home.lan",
            latency: "61 ms",
            active: true,
        }],
        _ => vec![RouteRow {
            kind: "Tailscale",
            address: "build-host · your tailnet",
            latency: "Offline",
            active: false,
        }],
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
    let is_online = |m: &MachineEntry| {
        session
            .snapshot
            .environments
            .get(m.id)
            .map_or(m.online, |env| env.stale_since.is_none())
    };
    let online: Vec<&MachineEntry> = MACHINES.iter().filter(|m| is_online(m)).collect();
    let offline: Vec<&MachineEntry> = MACHINES.iter().filter(|m| !is_online(m)).collect();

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
        .child(
            components::section_label(format!("ONLINE · {}", online.len()))
                .px(px(14.0))
                .py(px(4.0)),
        );

    for machine in online {
        list = list.child(machine_row(
            machine,
            selected_env == machine.id,
            true,
            bump,
            cx,
        ));
    }

    list = list.child(
        components::section_label(format!("OFFLINE · {}", offline.len()))
            .px(px(14.0))
            .pt(px(12.0))
            .pb(px(4.0)),
    );

    for machine in offline {
        list = list.child(machine_row(
            machine,
            selected_env == machine.id,
            false,
            bump,
            cx,
        ));
    }

    list
}

fn machine_row(
    machine: &MachineEntry,
    active: bool,
    online: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let env_id = machine.id.to_owned();
    div()
        .id(SharedString::from(format!("env-row-{}", machine.id)))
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
                .gap(px(2.0))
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
                        .child(
                            components::text(
                                theme::size::CHROME + bump,
                                if active { theme::INK } else { theme::BODY },
                                machine.name,
                            )
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            }),
                        ),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    machine.summary,
                )),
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
    let machine = MACHINES
        .iter()
        .find(|m| m.id == selected_env)
        .unwrap_or(&MACHINES[1]);
    let live_env = session.snapshot.environments.get(machine.id);
    let online = live_env.map_or(machine.online, |e| e.stale_since.is_none());
    let routes = routes_for(machine.id);
    let dest_id = machine.id.to_owned();
    let machine_name = machine.name.to_owned();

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
                        .child(
                            components::text(theme::size::HEADING + bump, theme::INK, machine.name)
                                .font_weight(FontWeight::SEMIBOLD),
                        )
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
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::MUTED,
                    "Traffic stays on machines you control. No hosted relay and no account login.",
                )),
        );

    let route_header = div()
        .flex()
        .flex_row()
        .items_center()
        .h(px(32.0))
        .px(px(20.0))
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
                .h(px(44.0))
                .px(px(20.0))
                .border_b_1()
                .border_color(theme::HAIRLINE)
                .child(
                    div().w(px(160.0)).child(
                        components::text(theme::size::CHROME + bump, theme::INK, r.kind)
                            .font_weight(FontWeight::MEDIUM),
                    ),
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
            .mt(px(16.0))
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
                            let fence = {
                                let mut st = ui_state().lock();
                                st.handoff_fence += 1;
                                st.status_note = Some(format!(
                                    "Fenced handoff requested to {handoff_name} (handoff_fence={})",
                                    st.handoff_fence
                                ));
                                st.handoff_fence
                            };
                            let rpc =
                                s.store
                                    .handoff_mission(&mission_id, &handoff_dest, None, fence);
                            s.rt.spawn(rpc);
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
        .flex()
        .flex_col()
        .flex_1()
        .child(title_bar)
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
