//! Tabbed Settings surface: General, Remote & Account, Routing & Models, and Keyboard.

use std::collections::HashSet;
use std::sync::OnceLock;

use akort_client::shadow::atlas::ENV_LOCAL;
use gpui::{
    AnyElement, ClickEvent, Context, Div, Entity, EntityId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use parking_lot::Mutex;

use crate::components;
use crate::layout::{LayoutRects, PORTRAIT_TOP_FRACTION};
use crate::session::{
    CoordinationAccountState, DesktopSession, EnvTab, ManagementView, RemoteConnectMode,
    RoutingTab, SettingsTab, resolve_agent_route_view,
};
use crate::text_input::{TextInput, TextInputConfig, TextInputEvent, input_for};
use crate::theme::{self, Token};
use crate::views::shortcuts;

const SETTINGS_COORD_URL_KEY: &str = "settings-coord-url";

fn subscribed_inputs() -> &'static Mutex<HashSet<EntityId>> {
    static IDS: OnceLock<Mutex<HashSet<EntityId>>> = OnceLock::new();
    IDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn coord_url_input(
    session: &DesktopSession,
    cx: &mut Context<DesktopSession>,
) -> Entity<TextInput> {
    let mut cfg = TextInputConfig::single_line("https://sync.akort.dev");
    cfg.monospace = true;
    cfg.font_size = theme::size::MONO_LOG;
    cfg.line_height = theme::size::MONO_LOG_LINE;
    let input = input_for(SETTINGS_COORD_URL_KEY, cfg, cx);
    let id = input.entity_id();
    let is_new = subscribed_inputs().lock().insert(id);
    if is_new {
        let initial = session.coordination_account.server_url.clone();
        input.update(cx, |field, cx| field.sync_external(&initial, cx));
        cx.subscribe(&input, |session, _entity, event, cx| {
            if let TextInputEvent::Change(next) = event {
                session.coordination_account.server_url = next.clone();
                cx.notify();
            }
        })
        .detach();
    }
    input
}

fn settings_tabs() -> [(SettingsTab, &'static str, &'static str); 4] {
    [
        (SettingsTab::General, "General", "settings"),
        (SettingsTab::Remote, "Remote & Account", "shield-check"),
        (
            SettingsTab::Routing,
            "Routing & Models",
            "sliders-horizontal",
        ),
        (SettingsTab::Keyboard, "Keyboard", "keyboard"),
    ]
}

fn composer_shortcut_rows() -> Vec<(&'static str, Vec<SharedString>)> {
    vec![
        ("Send / Queue", vec!["↵".into()]),
        ("Newline", vec!["⇧↵".into()]),
        ("Steer now", vec![shortcuts::chord("↵")]),
    ]
}

fn navigation_shortcut_rows() -> Vec<(&'static str, Vec<SharedString>)> {
    vec![
        ("New thread", vec![shortcuts::chord("N")]),
        (
            "Switch model / Context handoff",
            vec![shortcuts::chord("M")],
        ),
        ("Settings", vec![shortcuts::chord(",")]),
        ("Command palette", vec![shortcuts::chord("K")]),
        (
            "Toggle sidebar or portrait drawer",
            vec![shortcuts::chord("B")],
        ),
        ("Dismiss topmost overlay layer", vec!["Esc".into()]),
        ("Switch Control Panel tabs", vec![shortcuts::chord("1–6")]),
        ("Pop out active surface", vec![shortcuts::shift_chord("O")]),
        (
            "Reset / zoom in / zoom out",
            vec![
                shortcuts::chord("0"),
                shortcuts::chord("="),
                shortcuts::chord("-"),
            ],
        ),
    ]
}

fn backend_info_row(dev_mode: bool, backend_label: &str) -> Option<(&'static str, String)> {
    if dev_mode {
        Some(("Backend (dev)", backend_label.to_owned()))
    } else {
        None
    }
}

fn coord_signin_notice(_coord: &CoordinationAccountState) -> (&'static str, &'static str) {
    (
        "Sign-in requires server handshake",
        "Enter a reachable Coordination Server URL — sign-in completes via server auth handshake",
    )
}

fn active_default_route_summary(session: &DesktopSession) -> String {
    if let Some(root_id) = session.coordinator_agent_id() {
        let view = resolve_agent_route_view(&session.snapshot, &root_id);
        if !view.display_full.is_empty() {
            return view.display_full;
        }
    }
    "Claude · Sonnet · Default pool".to_owned()
}

pub fn render_settings(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(crate::layout::PANEL_TOOLBAR_H))
        .px(px(14.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(components::icon("settings", 14.0, theme::MUTED))
                .child(
                    components::text(theme::size::CHROME + bump, theme::INK, "Settings")
                        .font_weight(FontWeight::MEDIUM),
                ),
        )
        .child(
            components::secondary_button("settings-close", "Done")
                .h(px(24.0))
                .px(px(10.0))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.set_settings_open(false, cx))),
        );

    let tab_strip = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .flex_none()
        .gap(px(4.0))
        .px(px(14.0))
        .py(px(8.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .children(settings_tabs().into_iter().map(|(tab, label, icon_name)| {
            let active = session.settings_tab == tab;
            let btn = div()
                .id(SharedString::from(format!("settings-tab-{label}")))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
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
                .child(components::icon(
                    icon_name,
                    12.5,
                    if active { theme::INK } else { theme::TERTIARY },
                ))
                .child(label)
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.set_settings_tab(tab, cx);
                }));
            if active {
                btn.bg(theme::RAISED)
                    .border_1()
                    .border_color(theme::CARD_EDGE)
            } else {
                btn.hover(|s| s.bg(theme::PANEL).text_color(theme::BODY))
            }
        }));

    let body_content = match session.settings_tab {
        SettingsTab::General => render_general_tab(session, bump, cx),
        SettingsTab::Remote => render_remote_tab(session, bump, cx),
        SettingsTab::Routing => render_routing_tab(session, bump, cx),
        SettingsTab::Keyboard => render_keyboard_tab(bump),
    };

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .child(header)
        .child(tab_strip)
        .child(
            div()
                .id("settings-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(20.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .max_w(px(680.0))
                        .gap(px(20.0))
                        .child(body_content),
                ),
        )
        .into_any_element()
}

fn render_general_tab(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Div {
    let top_pct = (session.portrait_fraction * 100.0).round() as u32;
    let bottom_pct = 100u32.saturating_sub(top_pct);

    let env_id = &session.snapshot.environment_id;
    let env_entry = session.snapshot.environments.get(env_id);
    let env_name = if env_id == ENV_LOCAL {
        env_entry.map_or_else(|| "This machine".to_owned(), |e| e.name.clone())
    } else {
        env_entry.map_or_else(|| env_id.clone(), |e| e.name.clone())
    };
    let latency = match env_entry {
        Some(e) if e.stale_since.is_some() => "Offline".to_owned(),
        Some(e) => match e.latency_ms {
            Some(0) => "<1 ms".to_owned(),
            Some(ms) => format!("{ms} ms"),
            None if env_id == ENV_LOCAL => "Local".to_owned(),
            None => "Unknown".to_owned(),
        },
        None if env_id == ENV_LOCAL => "Local".to_owned(),
        None => "Offline".to_owned(),
    };
    let thread_title = session
        .active_mission()
        .map_or(session.active_mission_id.as_str(), |m| m.title.as_str())
        .to_owned();
    let thread_count = session.snapshot.missions.len();
    let agent_count = session.snapshot.agents.len();
    let open_popouts = session.window_registry.len();

    let workspace_prefs = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(components::section_label("WORKSPACE"))
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(10.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .px(px(14.0))
                        .py(px(11.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .min_w_0()
                                .child(components::title(
                                    theme::size::CHROME + bump,
                                    "Workspace layout",
                                ))
                                .child(components::metadata(
                                    theme::size::CHROME_SMALL + bump,
                                    format!(
                                        "Sidebar: {} · Portrait split: {top_pct}% / {bottom_pct}%",
                                        if session.sidebar_collapsed {
                                            "Collapsed"
                                        } else {
                                            "Expanded"
                                        }
                                    ),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .flex_none()
                                .gap(px(8.0))
                                .child(
                                    components::secondary_button(
                                        "settings-toggle-sidebar",
                                        if session.sidebar_collapsed {
                                            "Expand rail"
                                        } else {
                                            "Collapse rail"
                                        },
                                    )
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .on_click(cx.listener(
                                        |s, _: &ClickEvent, _, cx| {
                                            s.toggle_sidebar(cx);
                                        },
                                    )),
                                )
                                .child(
                                    div()
                                        .id("settings-reset-layout")
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.0))
                                        .h(px(26.0))
                                        .px(px(10.0))
                                        .rounded(px(7.0))
                                        .bg(theme::RAISED)
                                        .border_1()
                                        .border_color(theme::CARD_EDGE)
                                        .hover(|s| {
                                            s.border_color(theme::HOVER_EDGE).text_color(theme::INK)
                                        })
                                        .font_family(theme::FONT_SANS)
                                        .text_size(theme::type_px(theme::size::CHROME, bump))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::BODY)
                                        .cursor_pointer()
                                        .child(components::icon("rotate-ccw", 12.0, theme::MUTED))
                                        .child("Reset layout")
                                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                            s.sidebar_collapsed = false;
                                            s.set_portrait_fraction(PORTRAIT_TOP_FRACTION, cx);
                                            s.push_info_toast(
                                                "Layout reset",
                                                Some("Sidebar and portrait split restored.".into()),
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                ),
        );

    let accessibility_section = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(components::section_label("MOTION & ACCESSIBILITY"))
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(10.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .overflow_hidden()
                .child(info_row(
                    "Reduced motion",
                    "Calm OLED surfaces · no decorative loops",
                    bump,
                ))
                .child(components::hairline_h())
                .child(info_row(
                    "Status indicators",
                    "Icon + label + color (never color alone)",
                    bump,
                ))
                .child(components::hairline_h())
                .child(info_row(
                    "Interface zoom",
                    format!(
                        "{} reset · {} in · {} out",
                        shortcuts::chord("0"),
                        shortcuts::chord("="),
                        shortcuts::chord("-")
                    ),
                    bump,
                )),
        );

    let mut status_card = div()
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden();

    if let Some((label, value)) = backend_info_row(session.dev_mode, &session.backend_label) {
        status_card = status_card
            .child(info_row(label, value, bump))
            .child(components::hairline_h());
    }

    status_card = status_card
        .child(info_row(
            "Environment",
            format!("{env_name} ({env_id}) · {latency}"),
            bump,
        ))
        .child(components::hairline_h())
        .child(info_row(
            "Active thread",
            format!("{thread_title} ({})", session.active_mission_id),
            bump,
        ))
        .child(components::hairline_h())
        .child(info_row(
            "Loaded state",
            format!(
                "{thread_count} threads · {agent_count} agents · {open_popouts} pop-out windows"
            ),
            bump,
        ))
        .child(components::hairline_h())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(10.0))
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    "Manage provider pools, accounts, and linked machines.",
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .flex_none()
                        .gap(px(8.0))
                        .child(
                            components::secondary_button(
                                "settings-open-routing",
                                "Routing & Accounts",
                            )
                            .h(px(26.0))
                            .px(px(10.0))
                            .on_click(cx.listener(
                                |s, _: &ClickEvent, _, cx| {
                                    s.set_settings_open(false, cx);
                                    s.open_management(
                                        Some(ManagementView::Routing(RoutingTab::Pools)),
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            components::secondary_button("settings-open-envs", "Environments")
                                .h(px(26.0))
                                .px(px(10.0))
                                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                    s.set_settings_open(false, cx);
                                    s.open_management(
                                        Some(ManagementView::Environments(EnvTab::Machines)),
                                        cx,
                                    );
                                })),
                        ),
                ),
        );

    let connection_section = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(components::icon("wifi", 13.0, theme::TERTIARY))
                .child(components::section_label("ACTIVE WORKSPACE")),
        )
        .child(status_card);

    div()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(workspace_prefs)
        .child(accessibility_section)
        .child(connection_section)
}

fn render_remote_tab(session: &DesktopSession, bump: f32, cx: &mut Context<DesktopSession>) -> Div {
    let coord = &session.coordination_account;
    let enabled = coord.enabled;
    let signed_in = coord.signed_in;
    let url_input = coord_url_input(session, cx);

    let e2e_badge = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_none()
        .gap(px(5.0))
        .h(px(22.0))
        .px(px(8.0))
        .rounded_full()
        .bg(theme::STATUS_POSITIVE)
        .child(components::icon("shield-check", 12.0, Token(0x72E0B0)))
        .child(components::text(
            theme::size::TRAY_LABEL + bump,
            Token(0x72E0B0),
            "End-to-end encrypted payloads",
        ));

    let toggle_btn = div()
        .id("settings-coord-toggle")
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .h(px(26.0))
        .px(px(10.0))
        .rounded_full()
        .cursor_pointer()
        .bg(if enabled { theme::TINT } else { theme::RAISED })
        .border_1()
        .border_color(if enabled {
            theme::PRIMARY
        } else {
            theme::CARD_EDGE
        })
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .child(div().size(px(7.0)).rounded_full().bg(if enabled {
            Token(0x72E0B0)
        } else {
            theme::DISABLED
        }))
        .child(components::text(
            theme::size::CHROME_SMALL + bump,
            if enabled { theme::INK } else { theme::MUTED },
            if enabled {
                "Enabled"
            } else {
                "Off (Local-first)"
            },
        ))
        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
            let next = !s.coordination_account.enabled;
            s.coordination_account.enabled = next;
            if !next {
                s.coordination_account.signed_in = false;
                s.coordination_account.sync_error = None;
            }
            s.push_info_toast(
                if next {
                    "Coordination Server enabled"
                } else {
                    "Coordination Server disabled"
                },
                Some(
                    if next {
                        "Sign in or point to your self-hosted server URL."
                    } else {
                        "Returned to local-first mode."
                    }
                    .into(),
                ),
                cx,
            );
        }));

    let auth_action: AnyElement = if !enabled {
        components::disabled_cta(
            "settings-coord-signin-disabled",
            "Sign in",
            "Enable Akort Coordination Server to sign in.",
        )
        .into_any_element()
    } else if signed_in {
        components::secondary_button("settings-coord-signout", "Sign out")
            .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                s.coordination_account.signed_in = false;
                s.coordination_account.user_email = None;
                s.coordination_account.user_initials = None;
                s.coordination_account.sync_error = None;
                s.push_info_toast("Signed out", None, cx);
            }))
            .into_any_element()
    } else {
        components::primary_button("settings-coord-signin", "Sign in")
            .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                let (title, detail) = coord_signin_notice(&s.coordination_account);
                s.push_info_toast(title, Some(detail.into()), cx);
            }))
            .into_any_element()
    };

    let sync_status_text = if !enabled {
        "Off · Local-first (no cloud sync)".to_owned()
    } else if coord.sync_error.is_some() {
        "Sync attention required".to_owned()
    } else if signed_in {
        let who = coord
            .user_email
            .as_deref()
            .unwrap_or("Authenticated account");
        format!("Synced as {who}")
    } else {
        "Enabled · Not signed in".to_owned()
    };

    let mut coord_card = div()
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .min_w_0()
                        .child(components::title(
                            theme::size::CHROME + bump,
                            "Akort Coordination Server",
                        ))
                        .child(components::metadata(
                            theme::size::CHROME_SMALL + bump,
                            "Optional actix-web + Vite/React server for automatic device discovery and encrypted sync.",
                        )),
                )
                .child(toggle_btn),
        )
        .child(components::hairline_h())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .px(px(14.0))
                .py(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(components::section_label("SELF-HOSTED SERVER URL"))
                        .child(e2e_badge),
                )
                .child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(theme::RAISED)
                        .border_1()
                        .border_color(theme::CARD_EDGE)
                        .child(url_input),
                ),
        )
        .child(components::hairline_h())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(11.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .min_w_0()
                        .child(components::title(
                            theme::size::CHROME + bump,
                            "Account & sync status",
                        ))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            if signed_in && coord.sync_error.is_none() {
                                Token(0x72E0B0)
                            } else {
                                theme::MUTED
                            },
                            sync_status_text,
                        )),
                )
                .child(auth_action),
        );

    if let Some(err) = coord.sync_error.clone() {
        coord_card = coord_card.child(components::hairline_h()).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(10.0))
                .bg(theme::STATUS_RED)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .min_w_0()
                        .child(components::icon("circle-x", 13.0, theme::DANGER))
                        .child(
                            components::text(theme::size::CHROME_SMALL + bump, theme::DANGER, err)
                                .truncate(),
                        ),
                )
                .child(
                    components::secondary_button("settings-coord-retry", "Retry")
                        .h(px(24.0))
                        .px(px(10.0))
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            let (title, detail) = coord_signin_notice(&s.coordination_account);
                            s.push_info_toast(title, Some(detail.into()), cx);
                        })),
                ),
        );
    }

    let remote_modes_card = div()
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(components::title(
                                    theme::size::CHROME + bump,
                                    "Tailscale + Pairing Code",
                                ))
                                .child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded_full()
                                        .bg(theme::STATUS_POSITIVE)
                                        .child(components::text(
                                            theme::size::TRAY_LABEL + bump,
                                            Token(0x72E0B0),
                                            "Recommended · Zero-Account Default",
                                        )),
                                ),
                        )
                        .child(components::metadata(
                            theme::size::CHROME_SMALL + bump,
                            "Direct peer-to-peer pairing over your tailnet with one-time code and verified Ed25519 key.",
                        )),
                )
                .child(
                    components::secondary_button("settings-goto-tailscale", "Environments → Connect")
                        .h(px(26.0))
                        .px(px(10.0))
                        .flex_none()
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.remote_connect_mode = RemoteConnectMode::TailscalePairing;
                            s.set_settings_open(false, cx);
                            s.open_management(
                                Some(ManagementView::Environments(EnvTab::Connect)),
                                cx,
                            );
                        })),
                ),
        )
        .child(components::hairline_h())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(components::title(
                                    theme::size::CHROME + bump,
                                    "Direct Public IP",
                                ))
                                .child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded_full()
                                        .bg(theme::STATUS_WARN)
                                        .child(components::text(
                                            theme::size::TRAY_LABEL + bump,
                                            theme::RECONNECT,
                                            "Advanced · Not recommended for security",
                                        )),
                                ),
                        )
                        .child(components::metadata(
                            theme::size::CHROME_SMALL + bump,
                            "Collapsed behind TLS certificate and firewall IP allowlist confirmation in Environments.",
                        )),
                )
                .child(
                    components::secondary_button("settings-goto-direct", "Environments → Connect")
                        .h(px(26.0))
                        .px(px(10.0))
                        .flex_none()
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.remote_connect_mode = RemoteConnectMode::DirectPublicIp;
                            s.set_settings_open(false, cx);
                            s.open_management(
                                Some(ManagementView::Environments(EnvTab::Connect)),
                                cx,
                            );
                        })),
                ),
        );

    div()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(components::section_label("COORDINATION SERVER"))
                .child(coord_card),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(components::section_label("REMOTE CONNECTION MODES"))
                .child(remote_modes_card),
        )
}

fn render_routing_tab(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> Div {
    let default_route = active_default_route_summary(session);
    let account_count = session.snapshot.accounts.len();

    let route_card = div()
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden()
        .child(info_row("Active default route", default_route, bump))
        .child(components::hairline_h())
        .child(info_row(
            "Connected accounts",
            format!("{account_count} configured"),
            bump,
        ))
        .child(components::hairline_h())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(10.0))
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    "Configure provider pools, fallback rules, and per-role routing.",
                ))
                .child(
                    components::primary_button("settings-routing-manage", "Routing & Accounts")
                        .h(px(26.0))
                        .px(px(10.0))
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.set_settings_open(false, cx);
                            s.open_management(Some(ManagementView::Routing(RoutingTab::Pools)), cx);
                        })),
                ),
        );

    let handoff_card = div()
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden()
        .child(info_row("Cross-provider handoff", "Smart summary", bump))
        .child(components::hairline_h())
        .child(info_row("Same-provider handoff", "Full context", bump))
        .child(components::hairline_h())
        .child(info_row("Default apply timing", "After this turn", bump));

    div()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(components::section_label("DEFAULT ROUTE"))
                .child(route_card),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(components::section_label("CONTEXT HANDOFF DEFAULTS"))
                .child(handoff_card),
        )
}

fn render_keyboard_tab(bump: f32) -> Div {
    let build_card = |rows: Vec<(&'static str, Vec<SharedString>)>| {
        let mut card = div()
            .flex()
            .flex_col()
            .rounded(px(10.0))
            .bg(theme::PANEL)
            .border_1()
            .border_color(theme::CARD_EDGE)
            .overflow_hidden();
        for (idx, (label, keys)) in rows.into_iter().enumerate() {
            if idx > 0 {
                card = card.child(components::hairline_h());
            }
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .py(px(9.0))
                    .child(components::text(
                        theme::size::CHROME + bump,
                        theme::BODY,
                        label,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .flex_none()
                            .gap(px(6.0))
                            .children(keys.into_iter().map(components::keycap)),
                    ),
            );
        }
        card
    };

    div()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(components::section_label("COMPOSER"))
                .child(build_card(composer_shortcut_rows())),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(components::section_label("WORKSPACE & NAVIGATION"))
                .child(build_card(navigation_shortcut_rows())),
        )
}

fn info_row(label: &'static str, value: impl Into<SharedString>, bump: f32) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(9.0))
        .child(components::text(
            theme::size::CHROME + bump,
            theme::MUTED,
            label,
        ))
        .child(
            components::mono(theme::size::MONO_COUNTER + bump, theme::BODY, value)
                .min_w_0()
                .truncate(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_tabs_match_four_calm_sections() {
        let tabs: Vec<(SettingsTab, &str)> = settings_tabs()
            .into_iter()
            .map(|(tab, label, _)| (tab, label))
            .collect();
        assert_eq!(
            tabs,
            vec![
                (SettingsTab::General, "General"),
                (SettingsTab::Remote, "Remote & Account"),
                (SettingsTab::Routing, "Routing & Models"),
                (SettingsTab::Keyboard, "Keyboard"),
            ]
        );
    }

    #[test]
    fn composer_shortcuts_lock_enter_shift_enter_and_mod_enter() {
        let rows = composer_shortcut_rows();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, "Send / Queue");
        assert_eq!(rows[0].1, vec![SharedString::from("↵")]);
        assert_eq!(rows[1].0, "Newline");
        assert_eq!(rows[1].1, vec![SharedString::from("⇧↵")]);
        assert_eq!(rows[2].0, "Steer now");
        assert_eq!(rows[2].1, vec![shortcuts::chord("↵")]);
        assert_ne!(rows[2].1[0].as_ref(), "⇧↵");
    }

    #[test]
    fn navigation_shortcuts_include_locked_chords() {
        let rows = navigation_shortcut_rows();
        let map: std::collections::HashMap<&str, Vec<String>> = rows
            .into_iter()
            .map(|(label, keys)| (label, keys.into_iter().map(|k| k.to_string()).collect()))
            .collect();
        assert_eq!(map["New thread"], vec![shortcuts::chord("N").to_string()]);
        assert_eq!(
            map["Switch model / Context handoff"],
            vec![shortcuts::chord("M").to_string()]
        );
        assert_eq!(map["Settings"], vec![shortcuts::chord(",").to_string()]);
        assert_eq!(
            map["Command palette"],
            vec![shortcuts::chord("K").to_string()]
        );
    }

    #[test]
    fn backend_jargon_hidden_unless_dev_mode() {
        assert_eq!(backend_info_row(false, "Shadow gRPC"), None);
        assert_eq!(
            backend_info_row(true, "Shadow gRPC"),
            Some(("Backend (dev)", "Shadow gRPC".to_owned()))
        );
    }

    #[test]
    fn coord_signin_does_not_fabricate_signed_in_identity() {
        let state = CoordinationAccountState {
            enabled: true,
            ..CoordinationAccountState::default()
        };
        let (title, detail) = coord_signin_notice(&state);
        assert!(!state.signed_in);
        assert!(state.user_email.is_none());
        assert!(state.user_initials.is_none());
        assert_eq!(
            detail,
            "Enter a reachable Coordination Server URL — sign-in completes via server auth handshake"
        );
        assert!(!title.contains("Signed in"));
    }
}
