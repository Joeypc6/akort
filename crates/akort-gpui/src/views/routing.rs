//! Routing & Accounts: pools, 8-column capability matrix, registry, roles/fallback, usage and MCP.

use std::collections::HashMap;
use std::sync::OnceLock;

use akort_client::ScenarioInput;
use akort_client::shadow::atlas::{
    ACCOUNT_NORTH, AGENT_EVENTS, AGENT_MAP_VIEW, ENV_LOCAL, ENV_STUDIO, HARNESS_ANTIGRAVITY,
    HARNESS_CLAUDE, HARNESS_CODEX, HARNESS_LOCAL_V1, MODEL_CLAUDE_OPUS, MODEL_GPT5, MODEL_NEON,
    MODEL_QWEN, POLICY_CODEX_POOL, POOL_ANTIGRAVITY, POOL_CLAUDE, POOL_CODEX_ATLAS,
    POOL_STUDIO_GPU,
};
use gpui::{
    AnyElement, ClickEvent, Context, Div, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
    relative,
};
use parking_lot::Mutex;

use crate::components;
use crate::layout::{LayoutRects, MANAGEMENT_LIST_W};
use crate::session::{DesktopSession, ManagementView, PanelTab, RoutingTab};
use crate::theme::{self, Token};
use crate::v1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatrixFilter {
    All,
    Connected,
    CustomAcp,
    Available,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegistryFilter {
    All,
    Official,
    Community,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuidelinesScope {
    Global,
    Repository,
    RootTree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsageScope {
    Thread,
    Tree,
    Account,
    Provider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McpPermission {
    Allow,
    Ask,
    Deferred,
}

impl McpPermission {
    const ALL: [Self; 3] = [Self::Allow, Self::Ask, Self::Deferred];

    const fn label(self) -> &'static str {
        match self {
            Self::Allow => "Allow",
            Self::Ask => "Ask",
            Self::Deferred => "Deferred",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolsSubTab {
    Overview,
    PinnedSubagents,
    RolloverLog,
}

#[derive(Debug, Clone)]
struct ChainDraft {
    harness_key: String,
    model_key: String,
    pool_key: String,
    environment_id: String,
    display_label: String,
    pool_badge: String,
    health_meter: String,
    execution_mode: v1::RouteExecutionMode,
}

struct RoutingUiState {
    selected_harness: String,
    show_all_available: bool,
    rollover_mode: &'static str,
    pools_sub_tab: PoolsSubTab,
    pools_show_all_pins: bool,
    expanded_account_actions: Option<String>,
    force_migrate_target: Option<(String, String, String, usize)>,
    matrix_filter: MatrixFilter,
    matrix_show_all: bool,
    matrix_search: String,
    matrix_search_focus: Option<FocusHandle>,
    selected_cell: (String, usize),
    registry_filter: RegistryFilter,
    acp_test_status: Option<String>,
    selected_role: String,
    guidelines_scope: GuidelinesScope,
    chain: Vec<ChainDraft>,
    on_macro_quota: bool,
    outage_after_secs: Option<u64>,
    on_model_error: bool,
    on_offline_use_local: bool,
    failback_policy: v1::FailbackPolicy,
    pool_sticky_cache: bool,
    pool_keep_micro_429: bool,
    pool_exhaust_tier1: bool,
    shadow_sim_open: bool,
    usage_scope: UsageScope,
    mcp_permissions: [McpPermission; 4],
    pi_enabled: bool,
}

impl Default for RoutingUiState {
    fn default() -> Self {
        Self {
            selected_harness: HARNESS_CODEX.to_owned(),
            show_all_available: false,
            rollover_mode: "Rollover by headroom",
            pools_sub_tab: PoolsSubTab::PinnedSubagents,
            pools_show_all_pins: false,
            expanded_account_actions: None,
            force_migrate_target: None,
            matrix_filter: MatrixFilter::All,
            matrix_show_all: false,
            matrix_search: String::new(),
            matrix_search_focus: None,
            selected_cell: ("Codex".to_owned(), 4),
            registry_filter: RegistryFilter::All,
            acp_test_status: None,
            selected_role: "Implementer".to_owned(),
            guidelines_scope: GuidelinesScope::Repository,
            chain: default_chain(),
            on_macro_quota: true,
            outage_after_secs: Some(30),
            on_model_error: true,
            on_offline_use_local: true,
            failback_policy: v1::FailbackPolicy::FailbackNewAgentsImmediately,
            pool_sticky_cache: true,
            pool_keep_micro_429: true,
            pool_exhaust_tier1: true,
            shadow_sim_open: false,
            usage_scope: UsageScope::Tree,
            mcp_permissions: [
                McpPermission::Allow,
                McpPermission::Ask,
                McpPermission::Ask,
                McpPermission::Deferred,
            ],
            pi_enabled: false,
        }
    }
}

fn default_chain() -> Vec<ChainDraft> {
    vec![
        ChainDraft {
            harness_key: HARNESS_CLAUDE.to_owned(),
            model_key: MODEL_CLAUDE_OPUS.to_owned(),
            pool_key: POOL_CLAUDE.to_owned(),
            environment_id: ENV_LOCAL.to_owned(),
            display_label: "Claude · Opus".to_owned(),
            pool_badge: "Team".to_owned(),
            health_meter: "38%".to_owned(),
            execution_mode: v1::RouteExecutionMode::LocalExecution,
        },
        ChainDraft {
            harness_key: HARNESS_CODEX.to_owned(),
            model_key: MODEL_GPT5.to_owned(),
            pool_key: POOL_CODEX_ATLAS.to_owned(),
            environment_id: ENV_LOCAL.to_owned(),
            display_label: "Codex · GPT-5".to_owned(),
            pool_badge: "North".to_owned(),
            health_meter: "62%".to_owned(),
            execution_mode: v1::RouteExecutionMode::LocalExecution,
        },
        ChainDraft {
            harness_key: HARNESS_ANTIGRAVITY.to_owned(),
            model_key: MODEL_NEON.to_owned(),
            pool_key: POOL_ANTIGRAVITY.to_owned(),
            environment_id: ENV_LOCAL.to_owned(),
            display_label: "Antigravity · Neon".to_owned(),
            pool_badge: "Main".to_owned(),
            health_meter: "14%".to_owned(),
            execution_mode: v1::RouteExecutionMode::LocalExecution,
        },
        ChainDraft {
            harness_key: HARNESS_LOCAL_V1.to_owned(),
            model_key: MODEL_QWEN.to_owned(),
            pool_key: POOL_STUDIO_GPU.to_owned(),
            environment_id: ENV_STUDIO.to_owned(),
            display_label: "Local /v1 · Qwen4-35B-A3B".to_owned(),
            pool_badge: "Studio GPU".to_owned(),
            health_meter: "3/4 slots".to_owned(),
            execution_mode: v1::RouteExecutionMode::RemoteInferenceLocalExecution,
        },
    ]
}

fn ui_state() -> &'static Mutex<RoutingUiState> {
    static STATE: OnceLock<Mutex<RoutingUiState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(RoutingUiState::default()))
}

const MATRIX_COLS: [&str; 8] = [
    "Tools",
    "MCP",
    "Images",
    "Plan",
    "Resume",
    "Subagents",
    "Effort",
    "Cost",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CapLevel {
    Full,
    Partial,
    None,
}

impl CapLevel {
    const fn icon_name(self) -> &'static str {
        match self {
            Self::Full => "circle-check",
            Self::Partial => "circle-dot",
            Self::None => "minus",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::Partial => "Partial",
            Self::None => "None",
        }
    }

    const fn color(self) -> Token {
        match self {
            Self::Full => Token(0x72E0B0),
            Self::Partial => Token(0xFFCA6A),
            Self::None => theme::DISABLED,
        }
    }
}

struct MatrixRow {
    name: &'static str,
    group: MatrixFilter,
    caps: [CapLevel; 8],
}

const MATRIX_ROWS: [MatrixRow; 17] = {
    use CapLevel::{Full as F, None as N, Partial as P};
    [
        MatrixRow {
            name: "Claude",
            group: MatrixFilter::Connected,
            caps: [F, F, F, F, F, F, F, F],
        },
        MatrixRow {
            name: "Codex",
            group: MatrixFilter::Connected,
            caps: [F, F, F, F, P, F, F, F],
        },
        MatrixRow {
            name: "OpenCode",
            group: MatrixFilter::Connected,
            caps: [F, F, F, F, F, F, F, F],
        },
        MatrixRow {
            name: "Antigravity",
            group: MatrixFilter::Connected,
            caps: [F, F, F, F, F, F, F, F],
        },
        MatrixRow {
            name: "Lab runner",
            group: MatrixFilter::CustomAcp,
            caps: [F, F, N, P, P, N, N, N],
        },
        MatrixRow {
            name: "Docs bot",
            group: MatrixFilter::CustomAcp,
            caps: [F, F, N, P, P, N, N, N],
        },
        MatrixRow {
            name: "Local Endpoint (/v1)",
            group: MatrixFilter::Connected,
            caps: [F, F, P, P, P, F, N, P],
        },
        MatrixRow {
            name: "Cursor",
            group: MatrixFilter::Available,
            caps: [F, F, F, F, F, F, F, F],
        },
        MatrixRow {
            name: "Grok",
            group: MatrixFilter::Available,
            caps: [F, F, P, P, N, F, P, F],
        },
        MatrixRow {
            name: "Kiro",
            group: MatrixFilter::Available,
            caps: [F, F, F, F, P, F, P, F],
        },
        MatrixRow {
            name: "Muse Code",
            group: MatrixFilter::Available,
            caps: [F, P, N, P, P, N, N, P],
        },
        MatrixRow {
            name: "Pi",
            group: MatrixFilter::Disabled,
            caps: [N, N, N, N, N, N, N, N],
        },
        MatrixRow {
            name: "Sample adapter 01",
            group: MatrixFilter::Available,
            caps: [N, N, N, N, N, N, N, N],
        },
        MatrixRow {
            name: "Sample adapter 02",
            group: MatrixFilter::Available,
            caps: [N, N, N, N, N, N, N, N],
        },
        MatrixRow {
            name: "Sample adapter 03",
            group: MatrixFilter::Available,
            caps: [N, N, N, N, N, N, N, N],
        },
        MatrixRow {
            name: "Sample adapter 04",
            group: MatrixFilter::Available,
            caps: [N, N, N, N, N, N, N, N],
        },
        MatrixRow {
            name: "Sample adapter 05",
            group: MatrixFilter::Available,
            caps: [N, N, N, N, N, N, N, N],
        },
    ]
};

fn cell_note(harness: &str, col: usize, level: CapLevel) -> &'static str {
    if harness == "Codex" && col == 4 {
        return "Sessions resume within 30 days of the last turn.";
    }
    if harness == "Local Endpoint (/v1)" {
        return match col {
            2 => "Vision depends on the served /v1/models checkpoint.",
            3 => "Plan mode uses structured tool calls over OpenAI /v1.",
            4 => "Resume replays compacted transcript over local prefix cache.",
            6 => "Reasoning effort is not exposed by this vLLM endpoint.",
            7 => "Local GPU compute reports slot hours instead of cloud tokens.",
            _ => "Discovered via host /v1/models and capability handshake.",
        };
    }
    match level {
        CapLevel::Full => "Verified by live handshake on This Mac.",
        CapLevel::Partial => "Supported with provider-specific limits.",
        CapLevel::None => "Unavailable on this harness.",
    }
}

/// Fills the management area: `layout.management_list` + `layout.management_detail` (a sheet in portrait).
pub fn render_routing(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let tab = match session.active_management {
        Some(ManagementView::Routing(t)) => t,
        _ => RoutingTab::Pools,
    };
    let bump = layout.type_bump;
    let show_master =
        layout.management_list.is_some() && !matches!(tab, RoutingTab::Matrix | RoutingTab::Roles);

    let header = render_header(tab, bump, cx);
    let detail = match tab {
        RoutingTab::Pools => render_pools(session, bump, cx),
        RoutingTab::Matrix => render_matrix(bump, cx),
        RoutingTab::Registry => render_registry(bump, cx),
        RoutingTab::Roles => render_roles(session, bump, cx),
        RoutingTab::Usage => render_usage(bump, cx),
        RoutingTab::Mcp => render_mcp(bump, cx),
    };

    let mut body = div().flex().flex_row().flex_1().min_h_0().w_full();
    if show_master {
        body = body.child(render_master_list(bump, cx));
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

fn icon_button(id: impl Into<gpui::ElementId>, icon_name: &'static str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .h(px(24.0))
        .px(px(7.0))
        .rounded(px(7.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .cursor_pointer()
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .child(components::icon(icon_name, 12.0, theme::BODY))
}

fn render_header(tab: RoutingTab, bump: f32, cx: &mut Context<DesktopSession>) -> Div {
    let tabs: [(RoutingTab, &'static str); 6] = [
        (RoutingTab::Pools, "Account pools"),
        (RoutingTab::Matrix, "Capabilities"),
        (RoutingTab::Roles, "Roles & guidelines"),
        (RoutingTab::Usage, "Usage"),
        (RoutingTab::Mcp, "MCP servers"),
        (RoutingTab::Registry, "Registry"),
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
                        .child(components::icon("sliders-horizontal", 16.0, theme::INK))
                        .child(
                            components::text(18.0 + bump, theme::INK, "Routing & Accounts")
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
                            let active = tab == target;
                            let btn = div()
                                .id(SharedString::from(format!("routing-tab-{label}")))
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
                                    s.open_management(Some(ManagementView::Routing(target)), cx);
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
            components::secondary_button("routing-close", "Close")
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.open_management(None, cx))),
        )
}

fn render_master_list(bump: f32, cx: &mut Context<DesktopSession>) -> Div {
    let (selected, show_all, pi_enabled) = {
        let st = ui_state().lock();
        (
            st.selected_harness.clone(),
            st.show_all_available,
            st.pi_enabled,
        )
    };

    let connected: [(&str, &str, &str); 7] = [
        (HARNESS_CLAUDE, "Claude", "3/5"),
        (HARNESS_CODEX, "Codex", "2/3"),
        ("opencode", "OpenCode", "2/2"),
        (HARNESS_ANTIGRAVITY, "Antigravity", "1/1"),
        ("lab-runner", "Lab runner ACP", "1/1"),
        ("docs-bot", "Docs bot ACP", "1/1"),
        (HARNESS_LOCAL_V1, "Local /v1 [vLLM]", "3/4 slots"),
    ];
    let available: [(&str, &str); 9] = [
        ("cursor", "Cursor"),
        ("grok", "Grok"),
        ("kiro", "Kiro"),
        ("muse-code", "Muse Code"),
        ("sample-01", "Sample adapter 01"),
        ("sample-02", "Sample adapter 02"),
        ("sample-03", "Sample adapter 03"),
        ("sample-04", "Sample adapter 04"),
        ("sample-05", "Sample adapter 05"),
    ];
    let visible_available = if show_all { 9 } else { 4 };

    let mut list = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .py(px(8.0))
        .gap(px(2.0))
        .child(
            components::section_label("CONNECTED · 7")
                .px(px(14.0))
                .py(px(4.0)),
        );

    for (key, label, stat) in connected {
        let active = selected == key;
        let key_owned = key.to_owned();
        let row = div()
            .id(SharedString::from(format!("master-{key}")))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(40.0))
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
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().size(px(6.0)).rounded_full().bg(Token(0x72E0B0)))
                    .child(
                        components::text(
                            theme::size::CHROME + bump,
                            if active { theme::INK } else { theme::BODY },
                            label,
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
                stat,
            ))
            .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                let mut st = ui_state().lock();
                st.selected_harness = key_owned.clone();
                st.pools_show_all_pins = false;
                st.force_migrate_target = None;
                cx.notify();
            }));
        list = list.child(row);
    }

    list = list.child(
        components::section_label("AVAILABLE · 9")
            .px(px(14.0))
            .pt(px(10.0))
            .pb(px(4.0)),
    );

    for (key, label) in available.into_iter().take(visible_available) {
        let key_owned = key.to_owned();
        list = list.child(
            div()
                .id(SharedString::from(format!("master-avail-{key}")))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(40.0))
                .mx(px(8.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme::PANEL))
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::MUTED,
                    label,
                ))
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::TERTIARY,
                    "Add",
                ))
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    ui_state().lock().selected_harness = key_owned.clone();
                    s.open_management(Some(ManagementView::Routing(RoutingTab::Registry)), cx);
                })),
        );
    }

    list = list.child(
        div()
            .id("master-show-all-available")
            .flex()
            .items_center()
            .h(px(30.0))
            .mx(px(8.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme::PANEL))
            .child(components::text(
                theme::size::CHROME_SMALL + bump,
                theme::ACCENT,
                if show_all { "Show fewer" } else { "Show all 9" },
            ))
            .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                let mut st = ui_state().lock();
                st.show_all_available = !st.show_all_available;
                cx.notify();
            })),
    );

    list = list
        .child(
            components::section_label("DISABLED · 1")
                .px(px(14.0))
                .pt(px(10.0))
                .pb(px(4.0)),
        )
        .child(
            div()
                .id("master-disabled-pi")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(40.0))
                .mx(px(8.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::text(
                            theme::size::CHROME + bump,
                            theme::DISABLED,
                            "Pi",
                        ))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::DISABLED,
                            if pi_enabled { "On" } else { "Off" },
                        )),
                )
                .child(
                    components::secondary_button(
                        "pi-toggle",
                        if pi_enabled { "Turn off" } else { "Turn on" },
                    )
                    .h(px(24.0))
                    .px(px(8.0))
                    .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                        let mut st = ui_state().lock();
                        st.pi_enabled = !st.pi_enabled;
                        cx.notify();
                    })),
                ),
        );

    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(MANAGEMENT_LIST_W))
        .h_full()
        .bg(theme::NAV)
        .border_r_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .items_center()
                .flex_none()
                .h(px(36.0))
                .m(px(8.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::TERTIARY,
                    "Search 17 harnesses",
                )),
        )
        .child(list)
        .child(
            div()
                .flex_none()
                .p(px(10.0))
                .border_t_1()
                .border_color(theme::HAIRLINE)
                .child(
                    components::secondary_button("add-harness-footer", "Add harness / Custom ACP")
                        .w_full()
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.open_management(
                                Some(ManagementView::Routing(RoutingTab::Registry)),
                                cx,
                            );
                        })),
                ),
        )
}

fn lifecycle_badge(
    status: v1::AccountLifecycleStatus,
    pending: Option<v1::AccountLifecycleStatus>,
    resets_str: &str,
    bump: f32,
) -> Div {
    let (label, fill, text) = match status {
        v1::AccountLifecycleStatus::AccountStatusActive => {
            ("Active".to_owned(), theme::STATUS_POSITIVE, Token(0x72E0B0))
        }
        v1::AccountLifecycleStatus::AccountStatusDraining => {
            ("Draining".to_owned(), theme::STATUS_WARN, theme::RECONNECT)
        }
        v1::AccountLifecycleStatus::AccountStatusCooldown => (
            format!("Cooldown {resets_str}"),
            theme::STATUS_WARN,
            Token(0xFFCA6A),
        ),
        v1::AccountLifecycleStatus::AccountStatusDisabled => {
            ("Disabled".to_owned(), theme::RAISED, theme::MUTED)
        }
        v1::AccountLifecycleStatus::AccountStatusDisconnected => {
            ("Disconnected".to_owned(), theme::STATUS_RED, theme::DANGER)
        }
    };
    let text_str: SharedString = match pending {
        Some(v1::AccountLifecycleStatus::AccountStatusDisconnected) => {
            format!("{label} → Disconnect").into()
        }
        _ => label.into(),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(22.0))
        .px(px(8.0))
        .rounded(px(5.0))
        .bg(fill)
        .child(
            components::text(theme::size::TRAY_LABEL + bump, text, text_str)
                .font_weight(FontWeight::MEDIUM),
        )
}

fn render_pools(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let (
        selected_harness,
        rollover_mode,
        pools_sub_tab,
        pools_show_all_pins,
        expanded_actions,
        force_target,
    ) = {
        let st = ui_state().lock();
        (
            st.selected_harness.clone(),
            st.rollover_mode,
            st.pools_sub_tab,
            st.pools_show_all_pins,
            st.expanded_account_actions.clone(),
            st.force_migrate_target.clone(),
        )
    };
    let modal_open = force_target.is_some();

    let mut accounts: Vec<&v1::Account> = session
        .snapshot
        .accounts
        .values()
        .filter(|a| a.harness_key == selected_harness)
        .collect();
    if accounts.is_empty() {
        accounts = session
            .snapshot
            .accounts
            .values()
            .filter(|a| a.harness_key == HARNESS_CODEX)
            .collect();
    }
    accounts.sort_by(|a, b| {
        let rank = |label: &str| match label {
            "North" => 0,
            "Team" => 1,
            "Studio" => 2,
            _ => 3,
        };
        rank(&a.label)
            .cmp(&rank(&b.label))
            .then_with(|| a.label.cmp(&b.label))
    });

    let account_meta: HashMap<String, (String, String)> = accounts
        .iter()
        .map(|a| {
            let id = a
                .r#ref
                .as_ref()
                .map_or_else(|| a.label.clone(), |r| r.id.clone());
            let cache_pct = a.cache_rate.map_or_else(
                || match id.as_str() {
                    "codex-north" => "91% cache".to_owned(),
                    "codex-team" => "84% cache".to_owned(),
                    "codex-studio" => "79% cache".to_owned(),
                    "local-v1-studio" => "89% cache".to_owned(),
                    _ => "86% cache".to_owned(),
                },
                |rate| format!("{}% cache", (rate * 100.0).round() as u32),
            );
            (id, (a.label.clone(), cache_pct))
        })
        .collect();

    let mut live_pins: Vec<&v1::Pin> = session
        .snapshot
        .pins
        .values()
        .filter(|pin| account_meta.contains_key(&pin.account_key))
        .collect();
    live_pins.sort_by(|a, b| {
        let rank = |id: &str| match id {
            AGENT_MAP_VIEW => 0,
            AGENT_EVENTS => 1,
            other if !other.starts_with("agent-w") => 2,
            _ => 3,
        };
        rank(&a.agent_id)
            .cmp(&rank(&b.agent_id))
            .then_with(|| a.agent_id.cmp(&b.agent_id))
    });
    let pinned_display = live_pins.len();

    let add_btn = if modal_open {
        components::secondary_button("pools-add-account", "Add account")
    } else {
        components::primary_button("pools-add-account", "Add account")
    };

    let header = div()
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
                .child(components::heading(
                    theme::size::HEADING + bump,
                    "Codex · Account pool",
                ))
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    "Official harness · 3 accounts · Native steer · Cache stats",
                )),
        )
        .child(add_btn);

    let sticky_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(20.0))
        .py(px(10.0))
        .bg(theme::PANEL)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(components::text(
            theme::size::CHROME_SMALL + bump,
            theme::BODY,
            "Sticky: one account per subagent. It moves only when that account runs out of quota.",
        ))
        .child(
            components::secondary_button("rollover-mode", rollover_mode)
                .gap(px(5.0))
                .h(px(24.0))
                .child(components::icon("chevron-down", 12.0, theme::MUTED))
                .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                    let mut st = ui_state().lock();
                    st.rollover_mode = if st.rollover_mode == "Rollover by headroom" {
                        "Rollover by reset time"
                    } else {
                        "Rollover by headroom"
                    };
                    cx.notify();
                })),
        );

    let table_header = div()
        .flex()
        .flex_row()
        .items_center()
        .h(px(32.0))
        .px(px(20.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(components::section_label("ACCOUNT").w(px(116.0)))
        .child(components::section_label("PINNED").w(px(80.0)))
        .child(components::section_label("QUOTA · 5H WINDOW").flex_1())
        .child(components::section_label("RESETS").w(px(90.0)))
        .child(components::section_label("CACHE READS").w(px(96.0)))
        .child(components::section_label("STATUS").w(px(136.0)))
        .child(components::section_label("ACTION").w(px(84.0)));

    let mut rows = div().flex().flex_col();
    for account in accounts {
        let account_id = account
            .r#ref
            .as_ref()
            .map_or_else(|| account.label.clone(), |r| r.id.clone());
        let harness_id = account.harness_key.clone();
        let label = account.label.clone();
        let pins = session.snapshot.pins_on(&account_id);
        let status = account
            .status
            .and_then(|s| v1::AccountLifecycleStatus::try_from(s).ok())
            .unwrap_or(v1::AccountLifecycleStatus::AccountStatusActive);
        let pending = account
            .pending_status
            .and_then(|s| v1::AccountLifecycleStatus::try_from(s).ok());

        let (quota_pct, resets_str, cache_str) = match account_id.as_str() {
            "codex-north" => (0.38_f32, "2h 14m", "91%"),
            "codex-team" => (0.62_f32, "2h 43m", "84%"),
            "codex-studio" => (1.00_f32, "18m", "79%"),
            "local-v1-studio" => (0.75_f32, "3/4 slots", "89%"),
            _ => (0.41_f32, "4h 12m", "86%"),
        };
        let bar_fill = if quota_pct >= 0.95 {
            theme::DANGER
        } else if quota_pct >= 0.6 {
            Token(0xFFCA6A)
        } else {
            Token(0x72E0B0)
        };

        let is_draining = status == v1::AccountLifecycleStatus::AccountStatusDraining;
        let drain_label = if is_draining { "Resume" } else { "Drain" };
        let drain_next = if is_draining {
            v1::AccountLifecycleStatus::AccountStatusActive
        } else {
            v1::AccountLifecycleStatus::AccountStatusDraining
        };
        let menu_open = expanded_actions.as_deref() == Some(account_id.as_str());

        let toggle_id = account_id.clone();
        let h_drain = harness_id.clone();
        let a_drain = account_id.clone();
        let h_disc = harness_id.clone();
        let a_disc = account_id.clone();
        let h_force = harness_id.clone();
        let a_force = account_id.clone();
        let l_force = label.clone();

        let row = div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(48.0))
            .px(px(20.0))
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .child(
                div()
                    .w(px(116.0))
                    .child(components::title(theme::size::CHROME + bump, label.clone())),
            )
            .child(div().w(px(80.0)).child(components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::BODY,
                format!("{pins} pins"),
            )))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::BODY,
                        format!("{}%", (quota_pct * 100.0).round() as u32),
                    ))
                    .child(components::progress_bar(quota_pct, bar_fill)),
            )
            .child(div().w(px(90.0)).child(components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::MUTED,
                resets_str,
            )))
            .child(div().w(px(96.0)).child(components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::BODY,
                cache_str,
            )))
            .child(
                div()
                    .w(px(136.0))
                    .flex()
                    .items_center()
                    .child(lifecycle_badge(status, pending, resets_str, bump)),
            )
            .child(div().w(px(84.0)).flex().justify_end().child({
                let btn_id = SharedString::from(format!("acct-menu-{account_id}"));
                let btn = if menu_open {
                    components::secondary_button(btn_id, "Close")
                        .gap(px(4.0))
                        .h(px(24.0))
                        .px(px(8.0))
                        .child(components::icon("x", 12.0, theme::BODY))
                } else {
                    icon_button(btn_id, "ellipsis").px(px(10.0))
                };
                btn.on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                    let mut st = ui_state().lock();
                    if st.expanded_account_actions.as_deref() == Some(toggle_id.as_str()) {
                        st.expanded_account_actions = None;
                    } else {
                        st.expanded_account_actions = Some(toggle_id.clone());
                    }
                    cx.notify();
                }))
            }));
        rows = rows.child(row);

        if menu_open {
            rows = rows.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(20.0))
                    .py(px(8.0))
                    .bg(theme::PANEL)
                    .border_b_1()
                    .border_color(theme::HAIRLINE)
                    .child(components::metadata(
                        theme::size::CHROME_SMALL + bump,
                        format!("{label} lifecycle actions · {pins} active pins"),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                components::secondary_button(
                                    SharedString::from(format!("drain-{account_id}")),
                                    drain_label,
                                )
                                .h(px(24.0))
                                .px(px(8.0))
                                .on_click(cx.listener(
                                    move |s, _: &ClickEvent, _, cx| {
                                        ui_state().lock().expanded_account_actions = None;
                                        s.set_account_status(
                                            &h_drain,
                                            &a_drain,
                                            drain_next,
                                            v1::AccountDrainPolicy::AccountDrainKeepPins,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                components::secondary_button(
                                    SharedString::from(format!("disconnect-{account_id}")),
                                    "Disconnect",
                                )
                                .h(px(24.0))
                                .px(px(8.0))
                                .on_click(cx.listener(
                                    move |s, _: &ClickEvent, _, cx| {
                                        ui_state().lock().expanded_account_actions = None;
                                        s.set_account_status(
                                            &h_disc,
                                            &a_disc,
                                            v1::AccountLifecycleStatus::AccountStatusDisconnected,
                                            v1::AccountDrainPolicy::AccountDrainKeepPins,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                components::danger_button(
                                    SharedString::from(format!("force-migrate-{account_id}")),
                                    "Force migrate",
                                )
                                .h(px(24.0))
                                .px(px(8.0))
                                .on_click(cx.listener(
                                    move |_s, _: &ClickEvent, _, cx| {
                                        let mut st = ui_state().lock();
                                        st.expanded_account_actions = None;
                                        st.force_migrate_target = Some((
                                            h_force.clone(),
                                            a_force.clone(),
                                            l_force.clone(),
                                            pins,
                                        ));
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            );
        }
    }

    let mut content = div()
        .id("pools-detail-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .pb(px(16.0))
        .child(header)
        .child(sticky_bar)
        .child(table_header)
        .child(rows);

    if let Some((h_id, a_id, a_label, pin_count)) = force_target {
        content = content.child(
            div()
                .mx(px(20.0))
                .mt(px(14.0))
                .p(px(14.0))
                .rounded(px(8.0))
                .bg(theme::PALETTE)
                .border_1()
                .border_color(theme::DANGER)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(components::heading(
                            theme::size::CHROME + bump,
                            format!("Force migrate {a_label} ({pin_count} active pins)?"),
                        ))
                        .child(components::metadata(
                            theme::size::CHROME_SMALL + bump,
                            "Force migrating moves pinned subagents to another account and may forfeit warm prompt cache.",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .gap(px(8.0))
                        .child(
                            components::secondary_button("force-cancel", "Cancel")
                                .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                                    ui_state().lock().force_migrate_target = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            components::primary_button("force-confirm", "Confirm force migrate")
                                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                                    ui_state().lock().force_migrate_target = None;
                                    s.set_account_status(
                                        &h_id,
                                        &a_id,
                                        v1::AccountLifecycleStatus::AccountStatusDisconnected,
                                        v1::AccountDrainPolicy::AccountDrainForceMigratePins,
                                        cx,
                                    );
                                })),
                        ),
                ),
        );
    }

    let sub_tabs = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(20.0))
        .pt(px(16.0))
        .pb(px(10.0))
        .children(
            [
                (PoolsSubTab::Overview, "Overview".to_owned()),
                (
                    PoolsSubTab::PinnedSubagents,
                    format!("Pinned subagents ({pinned_display})"),
                ),
                (PoolsSubTab::RolloverLog, "Rollover log".to_owned()),
            ]
            .into_iter()
            .map(|(target, label)| {
                div()
                    .id(SharedString::from(format!("pools-subtab-{label}")))
                    .cursor_pointer()
                    .child(components::pill_chip(label, pools_sub_tab == target))
                    .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                        ui_state().lock().pools_sub_tab = target;
                        cx.notify();
                    }))
            }),
        );

    let visible_pin_count = if pools_show_all_pins {
        live_pins.len()
    } else {
        live_pins.len().min(4)
    };

    let mut pinned_table = div()
        .mx(px(20.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(30.0))
                .px(px(14.0))
                .border_b_1()
                .border_color(theme::HAIRLINE)
                .child(components::section_label(format!(
                    "PINNED SUBAGENTS ({pinned_display})"
                )))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    "Click row to inspect agent",
                )),
        )
        .children(live_pins.iter().take(visible_pin_count).map(|pin| {
            let target_id = pin.agent_id.clone();
            let name = session
                .snapshot
                .agents
                .get(&pin.agent_id)
                .map_or_else(|| pin.agent_id.clone(), |a| a.title.clone());
            let (acct, cache) = account_meta
                .get(&pin.account_key)
                .cloned()
                .unwrap_or_else(|| (pin.account_key.clone(), "86% cache".to_owned()));
            div()
                .id(SharedString::from(format!("pinned-row-{}", pin.agent_id)))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(36.0))
                .px(px(14.0))
                .border_b_1()
                .border_color(theme::HAIRLINE)
                .cursor_pointer()
                .hover(|s| s.bg(theme::RAISED))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::title(theme::size::CHROME_SMALL + bump, name))
                        .child(components::icon("arrow-right", 12.0, theme::MUTED))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::MUTED,
                            format!("{acct} · gen {}", pin.generation),
                        )),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    Token(0x72E0B0),
                    cache,
                ))
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    if !s.open_agent_inline_by_id(&target_id, cx) {
                        s.selected_agent_id = Some(target_id.clone());
                        s.active_management = None;
                        s.set_tab(PanelTab::Tree, cx);
                    }
                }))
        }));

    if live_pins.is_empty() {
        pinned_table =
            pinned_table.child(div().px(px(14.0)).py(px(12.0)).child(components::metadata(
                theme::size::CHROME_SMALL + bump,
                "No subagents pinned to this pool.",
            )));
    } else if live_pins.len() > 4 {
        let toggle_label = if pools_show_all_pins {
            "Show fewer pinned subagents".to_owned()
        } else {
            format!("Show all {} pinned subagents", live_pins.len())
        };
        pinned_table = pinned_table.child(
            div()
                .id("pools-toggle-all-pins")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(34.0))
                .px(px(14.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme::RAISED))
                .child({
                    let mut row = div().flex().flex_row().items_center().gap(px(5.0)).child(
                        components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::ACCENT,
                            toggle_label,
                        ),
                    );
                    if !pools_show_all_pins {
                        row = row.child(components::icon("arrow-right", 12.0, theme::ACCENT));
                    }
                    row
                })
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    format!("Showing {visible_pin_count} of {}", live_pins.len()),
                ))
                .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                    let mut st = ui_state().lock();
                    st.pools_show_all_pins = !st.pools_show_all_pins;
                    cx.notify();
                })),
        );
    }

    let rollover_card = div()
        .id("pools-rollover-map-view")
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .mx(px(20.0))
        .mt(px(12.0))
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .cursor_pointer()
        .hover(|s| s.border_color(theme::HOVER_EDGE).bg(theme::RAISED))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .min_w_0()
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    Token(0xFFCA6A),
                    "10:42 ROLLOVER",
                ))
                .child(
                    components::text(
                        theme::size::CHROME_SMALL + bump,
                        theme::BODY,
                        "Studio hit its 5h limit. Map view rolled over to North automatically.",
                    )
                    .truncate(),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::ACCENT,
                    "Open Map view",
                ))
                .child(components::icon("arrow-right", 12.0, theme::ACCENT)),
        )
        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
            if !s.open_agent_inline_by_id(AGENT_MAP_VIEW, cx) {
                s.selected_agent_id = Some(AGENT_MAP_VIEW.to_owned());
                s.active_management = None;
                s.set_tab(PanelTab::Tree, cx);
            }
        }));

    let sub_body = match pools_sub_tab {
        PoolsSubTab::Overview => div()
            .flex()
            .flex_col()
            .child(pinned_table)
            .child(rollover_card),
        PoolsSubTab::PinnedSubagents => div()
            .flex()
            .flex_col()
            .child(pinned_table)
            .child(rollover_card),
        PoolsSubTab::RolloverLog => div().flex().flex_col().child(rollover_card).child(
            div()
                .mx(px(20.0))
                .mt(px(8.0))
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    "09:58 Events pinned to North (headroom 68% · warm cache 89%).",
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    "Pin kept",
                )),
        ),
    };

    content.child(sub_tabs).child(sub_body).into_any_element()
}

fn render_matrix(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let (filter, show_all, search_query, search_focus, selected_cell) = {
        let mut st = ui_state().lock();
        let focus = st
            .matrix_search_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        (
            st.matrix_filter,
            st.matrix_show_all,
            st.matrix_search.clone(),
            focus,
            st.selected_cell.clone(),
        )
    };

    let filters: [(MatrixFilter, &'static str); 5] = [
        (MatrixFilter::All, "All 17"),
        (MatrixFilter::Connected, "Connected 7"),
        (MatrixFilter::CustomAcp, "Custom ACP 2"),
        (MatrixFilter::Available, "Available 9"),
        (MatrixFilter::Disabled, "Disabled 1"),
    ];

    let search_focus_click = search_focus.clone();
    let mut search_bar = div()
        .id("matrix-harness-search")
        .track_focus(&search_focus)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w(px(220.0))
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if search_query.is_empty() {
            theme::INPUT_EDGE
        } else {
            theme::PRIMARY
        })
        .cursor_text()
        .on_click(cx.listener(move |_s, _: &ClickEvent, window, cx| {
            window.focus(&search_focus_click, cx);
            cx.notify();
        }))
        .on_key_down(cx.listener(|_s, event: &KeyDownEvent, _, cx| {
            let mut st = ui_state().lock();
            match event.keystroke.key.as_str() {
                "backspace" => {
                    st.matrix_search.pop();
                }
                "escape" => {
                    st.matrix_search.clear();
                }
                _ => {
                    if !event.keystroke.modifiers.platform
                        && !event.keystroke.modifiers.control
                        && let Some(ch) = event.keystroke.key_char.as_deref()
                        && !ch.is_empty()
                        && !ch.chars().any(char::is_control)
                    {
                        st.matrix_search.push_str(ch);
                    }
                }
            }
            cx.notify();
        }))
        .child(
            components::text(
                theme::size::CHROME_SMALL + bump,
                if search_query.is_empty() {
                    theme::MUTED
                } else {
                    theme::INK
                },
                if search_query.is_empty() {
                    "Search 17 harnesses…".to_owned()
                } else {
                    search_query.clone()
                },
            )
            .truncate(),
        );

    if !search_query.is_empty() {
        search_bar = search_bar.child(
            div()
                .id("matrix-harness-search-clear")
                .flex()
                .items_center()
                .px(px(4.0))
                .cursor_pointer()
                .text_color(theme::MUTED)
                .hover(|s| s.text_color(theme::INK))
                .child(components::icon("x", 12.0, theme::MUTED))
                .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                    ui_state().lock().matrix_search.clear();
                    cx.notify();
                })),
        );
    }

    let top_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .gap(px(12.0))
        .px(px(20.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .children(filters.into_iter().map(|(f, label)| {
                    div()
                        .id(SharedString::from(format!("matrix-filter-{label}")))
                        .cursor_pointer()
                        .child(components::pill_chip(label, filter == f))
                        .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().matrix_filter = f;
                            cx.notify();
                        }))
                })),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(search_bar)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(components::icon(
                                    CapLevel::Full.icon_name(),
                                    12.0,
                                    CapLevel::Full.color(),
                                ))
                                .child(components::mono(
                                    theme::size::MONO_COUNTER + bump,
                                    theme::MUTED,
                                    "Full",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(components::icon(
                                    CapLevel::Partial.icon_name(),
                                    12.0,
                                    CapLevel::Partial.color(),
                                ))
                                .child(components::mono(
                                    theme::size::MONO_COUNTER + bump,
                                    theme::MUTED,
                                    "Partial",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(components::icon(
                                    CapLevel::None.icon_name(),
                                    12.0,
                                    CapLevel::None.color(),
                                ))
                                .child(components::mono(
                                    theme::size::MONO_COUNTER + bump,
                                    theme::MUTED,
                                    "None",
                                )),
                        ),
                ),
        );

    let mut sticky_header = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_none()
        .h(px(36.0))
        .px(px(20.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(components::section_label("HARNESS").w(px(220.0)));
    for col in MATRIX_COLS {
        sticky_header = sticky_header.child(
            div()
                .flex_1()
                .flex()
                .justify_center()
                .child(components::section_label(col)),
        );
    }

    let needle = search_query.trim().to_ascii_lowercase();
    let filtered: Vec<&MatrixRow> = MATRIX_ROWS
        .iter()
        .filter(|row| {
            let group_ok = match filter {
                MatrixFilter::All => true,
                MatrixFilter::Connected => {
                    matches!(row.group, MatrixFilter::Connected | MatrixFilter::CustomAcp)
                }
                other => row.group == other,
            };
            group_ok && (needle.is_empty() || row.name.to_ascii_lowercase().contains(&needle))
        })
        .collect();
    let limit = if show_all || !needle.is_empty() {
        filtered.len()
    } else {
        12
    };

    let mut table_rows = div().flex().flex_col().flex_none();
    if filtered.is_empty() {
        table_rows = table_rows.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(20.0))
                .py(px(16.0))
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    format!("No harnesses match \"{search_query}\"."),
                ))
                .child(
                    components::secondary_button("matrix-clear-empty-search", "Clear search")
                        .h(px(24.0))
                        .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().matrix_search.clear();
                            cx.notify();
                        })),
                ),
        );
    }
    for row in filtered.iter().take(limit) {
        let mut r = div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(34.0))
            .px(px(20.0))
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .child(
                div().w(px(220.0)).child(
                    components::text(
                        theme::size::CHROME_SMALL + bump,
                        if row.name == "Local Endpoint (/v1)" {
                            theme::INK
                        } else {
                            theme::BODY
                        },
                        row.name,
                    )
                    .font_weight(if row.name == "Local Endpoint (/v1)" {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    }),
                ),
            );
        for (col_idx, level) in row.caps.into_iter().enumerate() {
            let is_sel = selected_cell.0 == row.name && selected_cell.1 == col_idx;
            let row_name = row.name.to_owned();
            r = r.child(
                div()
                    .id(SharedString::from(format!("cell-{}-{col_idx}", row.name)))
                    .flex_1()
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .bg(if is_sel { theme::TINT } else { theme::BG })
                    .border_1()
                    .border_color(if is_sel { theme::PRIMARY } else { theme::BG })
                    .child(components::icon(level.icon_name(), 13.0, level.color()))
                    .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                        ui_state().lock().selected_cell = (row_name.clone(), col_idx);
                        cx.notify();
                    })),
            );
        }
        table_rows = table_rows.child(r);
    }

    if filtered.len() > 12 {
        table_rows = table_rows.child(
            div().px(px(20.0)).py(px(8.0)).child(
                components::secondary_button(
                    "matrix-show-all-17",
                    if show_all {
                        "Show 12 harnesses"
                    } else {
                        "Show all 17 harnesses"
                    },
                )
                .h(px(26.0))
                .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                    let mut st = ui_state().lock();
                    st.matrix_show_all = !st.matrix_show_all;
                    cx.notify();
                })),
            ),
        );
    }

    let sel_level = MATRIX_ROWS
        .iter()
        .find(|r| r.name == selected_cell.0)
        .and_then(|r| r.caps.get(selected_cell.1).copied())
        .unwrap_or(CapLevel::Partial);
    let col_name = MATRIX_COLS
        .get(selected_cell.1)
        .copied()
        .unwrap_or("Resume");
    let inspector = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .mx(px(20.0))
        .mt(px(10.0))
        .px(px(14.0))
        .py(px(10.0))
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
                .child(components::icon(
                    sel_level.icon_name(),
                    13.0,
                    sel_level.color(),
                ))
                .child(components::title(
                    theme::size::CHROME_SMALL + bump,
                    format!("{} · {col_name} · {}", selected_cell.0, sel_level.label()),
                ))
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    cell_note(&selected_cell.0, selected_cell.1, sel_level),
                )),
        );

    div()
        .id("matrix-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .pb(px(16.0))
        .child(top_bar)
        .child(sticky_header)
        .child(table_rows)
        .child(inspector)
        .into_any_element()
}

fn render_registry(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let (filter, test_status) = {
        let st = ui_state().lock();
        (st.registry_filter, st.acp_test_status.clone())
    };

    let cards: [(&str, &str, &str, RegistryFilter); 4] = [
        ("Cursor", "Official", "8/8", RegistryFilter::Official),
        ("Grok", "Official", "6/8", RegistryFilter::Official),
        ("Kiro", "Official", "7/8", RegistryFilter::Official),
        ("Muse Code", "Community", "4/8", RegistryFilter::Community),
    ];

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(20.0))
        .py(px(14.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(components::section_label("REGISTRY · 9 AVAILABLE"))
        .child(
            div().flex().flex_row().gap(px(6.0)).children(
                [
                    (RegistryFilter::All, "All"),
                    (RegistryFilter::Official, "Official"),
                    (RegistryFilter::Community, "Community"),
                ]
                .into_iter()
                .map(|(f, label)| {
                    div()
                        .id(SharedString::from(format!("reg-filter-{label}")))
                        .cursor_pointer()
                        .child(components::pill_chip(label, filter == f))
                        .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().registry_filter = f;
                            cx.notify();
                        }))
                }),
            ),
        );

    let grid = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(10.0))
        .px(px(20.0))
        .pt(px(14.0))
        .children(
            cards
                .into_iter()
                .filter(|(_, _, _, kind)| filter == RegistryFilter::All || filter == *kind)
                .map(|(name, tier, score, _)| {
                    div()
                        .w(px(210.0))
                        .p(px(12.0))
                        .rounded(px(8.0))
                        .bg(theme::PANEL)
                        .border_1()
                        .border_color(theme::CARD_EDGE)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    components::text(theme::size::CHROME + bump, theme::INK, name)
                                        .font_weight(FontWeight::MEDIUM),
                                )
                                .child(components::mono(
                                    theme::size::MONO_COUNTER + bump,
                                    theme::MUTED,
                                    score,
                                )),
                        )
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::TERTIARY,
                            tier,
                        ))
                        .child(
                            components::secondary_button(
                                SharedString::from(format!("reg-connect-{name}")),
                                "Connect",
                            )
                            .h(px(24.0)),
                        )
                }),
        );

    let custom_acp = div()
        .mx(px(20.0))
        .mt(px(16.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(components::section_label("CUSTOM ACP CONNECTION"))
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(12.0))
                .child(field_box("NAME", "Lab runner", bump).flex_1())
                .child(field_box("HOST", "This Mac · Local", bump).flex_1()),
        )
        .child(field_box("COMMAND", "lab-acp --stdio --workspace .", bump))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    test_status
                        .unwrap_or_else(|| "Handshake and permission review required.".to_owned()),
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(
                            components::secondary_button("acp-test", "Test connection").on_click(
                                cx.listener(|_s, _: &ClickEvent, _, cx| {
                                    ui_state().lock().acp_test_status =
                                        Some("Handshake OK · stdio ready on This Mac".to_owned());
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            components::primary_button("acp-connect", "Connect harness").on_click(
                                cx.listener(|_s, _: &ClickEvent, _, cx| {
                                    ui_state().lock().acp_test_status =
                                        Some("Connected Lab runner · 1/1 account".to_owned());
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        );

    let local_v1 = div()
        .mx(px(20.0))
        .mt(px(14.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    components::text(
                        theme::size::NODE_TITLE + bump,
                        theme::INK,
                        "Local Endpoint (/v1)",
                    )
                    .font_weight(FontWeight::SEMIBOLD),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    Token(0x72E0B0),
                    "OpenAI /v1 · Anthropic /v1/messages",
                )),
        )
        .child(components::text(
            theme::size::CHROME_SMALL + bump,
            theme::MUTED,
            "llama-server · vLLM · SGLang · MLX · LM Studio · Ollama",
        ))
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::BODY,
            "vLLM · Studio (Tailscale) · Qwen4-35B-A3B · 3/4 slots · 89% cache",
        ))
        .child(components::text(
            theme::size::CHROME_SMALL + bump,
            theme::TERTIARY,
            "/v1/models auto-discovery · No cloud sign-in",
        ));

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .child(header)
        .child(grid)
        .child(custom_acp)
        .child(local_v1)
        .into_any_element()
}

fn field_box(label: &'static str, value: &'static str, bump: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(components::section_label(label))
        .child(
            div()
                .flex()
                .items_center()
                .h(px(32.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .bg(theme::RAISED)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::INK,
                    value,
                )),
        )
}

fn render_roles(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let roles: [&str; 12] = [
        "Coordinator",
        "Lead",
        "Implementer",
        "Reviewer",
        "Tester",
        "Watcher",
        "Probe",
        "Research",
        "Architect",
        "Release",
        "Docs",
        "Security",
    ];

    let (
        selected_role,
        scope,
        chain,
        on_macro_quota,
        outage_after_secs,
        on_model_error,
        on_offline_use_local,
        failback_policy,
        pool_sticky,
        pool_micro,
        pool_tier1,
        shadow_sim_open,
    ) = {
        let st = ui_state().lock();
        (
            st.selected_role.clone(),
            st.guidelines_scope,
            st.chain.clone(),
            st.on_macro_quota,
            st.outage_after_secs,
            st.on_model_error,
            st.on_offline_use_local,
            st.failback_policy,
            st.pool_sticky_cache,
            st.pool_keep_micro_429,
            st.pool_exhaust_tier1,
            st.shadow_sim_open,
        )
    };

    let policy_rev = session
        .snapshot
        .policies
        .get(POLICY_CODEX_POOL)
        .and_then(|p| p.r#ref.as_ref())
        .map_or(8, |r| r.revision.max(8));

    let role_list = div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(220.0))
        .h_full()
        .bg(theme::NAV)
        .border_r_1()
        .border_color(theme::HAIRLINE)
        .py(px(10.0))
        .gap(px(2.0))
        .child(
            components::section_label("ROLES · 12")
                .px(px(14.0))
                .pb(px(6.0)),
        )
        .children(roles.into_iter().map(|role| {
            let active = selected_role == role;
            let role_owned = role.to_owned();
            let role_key = role.to_ascii_lowercase();
            div()
                .id(SharedString::from(format!("role-item-{role}")))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .h(px(32.0))
                .mx(px(8.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .bg(if active { theme::RAISED } else { theme::NAV })
                .border_1()
                .border_color(if active { theme::CARD_EDGE } else { theme::NAV })
                .child(components::icon(
                    theme::role_icon_name(&role_key),
                    14.0,
                    if active { theme::INK } else { theme::TERTIARY },
                ))
                .child(
                    components::text(
                        theme::size::CHROME_SMALL + bump,
                        if active { theme::INK } else { theme::MUTED },
                        role,
                    )
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    }),
                )
                .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                    ui_state().lock().selected_role = role_owned.clone();
                    cx.notify();
                }))
        }));

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .pb(px(10.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .min_w_0()
                .child(components::role_tile(&selected_role.to_ascii_lowercase()))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(components::heading(
                                    theme::size::HEADING + bump,
                                    selected_role.clone(),
                                ))
                                .child(components::pill_chip("High · Native steer", true)),
                        )
                        .child(components::metadata(
                            theme::size::CHROME_SMALL + bump,
                            format!("Mission → Role → Pool · Atlas · Revision {policy_rev}"),
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_none()
                .gap(px(8.0))
                .child(
                    components::secondary_button("chain-add", "Add fallback").on_click(
                        cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            if st.chain.len() < 6 {
                                st.chain.push(ChainDraft {
                                    harness_key: HARNESS_CLAUDE.to_owned(),
                                    model_key: "claude-sonnet".to_owned(),
                                    pool_key: POOL_CLAUDE.to_owned(),
                                    environment_id: ENV_LOCAL.to_owned(),
                                    display_label: "Claude · Sonnet".to_owned(),
                                    pool_badge: "Max".to_owned(),
                                    health_meter: "28%".to_owned(),
                                    execution_mode: v1::RouteExecutionMode::LocalExecution,
                                });
                            }
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    components::primary_button("chain-save", "Save").on_click(cx.listener(
                        |s, _: &ClickEvent, _, cx| {
                            let st = ui_state().lock();
                            let existing_rev = s
                                .snapshot
                                .policies
                                .get(POLICY_CODEX_POOL)
                                .and_then(|p| p.r#ref.as_ref())
                                .map_or(0, |r| r.revision);
                            let first = st
                                .chain
                                .first()
                                .cloned()
                                .unwrap_or_else(|| default_chain()[0].clone());
                            let policy = v1::FallbackPolicy {
                                r#ref: Some(v1::Ref {
                                    kind: "policy".to_owned(),
                                    id: POLICY_CODEX_POOL.to_owned(),
                                    revision: existing_rev,
                                    environment_id: ENV_LOCAL.to_owned(),
                                }),
                                scope: Some(v1::fallback_policy::Scope::PoolKey(
                                    POOL_CODEX_ATLAS.to_owned(),
                                )),
                                primary: Some(v1::RouteTarget {
                                    environment_id: first.environment_id,
                                    harness_key: first.harness_key,
                                    model_key: first.model_key,
                                    pool_key: first.pool_key,
                                    effort_key: None,
                                    execution_mode: Some(first.execution_mode as i32),
                                }),
                                chain: None,
                                trigger: Some(v1::FallbackTrigger {
                                    on_macro_quota: st.on_macro_quota,
                                    on_provider_outage_after_secs: st.outage_after_secs,
                                    on_model_error: st.on_model_error,
                                    on_offline_use_local: st.on_offline_use_local,
                                }),
                                failback: Some(st.failback_policy as i32),
                            };
                            let entries: Vec<v1::FallbackEntry> = st
                                .chain
                                .iter()
                                .enumerate()
                                .map(|(idx, item)| v1::FallbackEntry {
                                    r#ref: None,
                                    ordinal: idx as u64,
                                    route: Some(v1::RouteTarget {
                                        environment_id: item.environment_id.clone(),
                                        harness_key: item.harness_key.clone(),
                                        model_key: item.model_key.clone(),
                                        pool_key: item.pool_key.clone(),
                                        effort_key: None,
                                        execution_mode: Some(item.execution_mode as i32),
                                    }),
                                    trigger_override: None,
                                })
                                .collect();
                            drop(st);
                            s.set_fallback_policy(policy, entries, cx);
                        },
                    )),
                ),
        );

    let chain_len = chain.len();
    let chain_list = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(components::section_label("TIER 2 · ORDERED FALLBACK CHAIN"))
        .children(chain.into_iter().enumerate().map(|(idx, entry)| {
            let mode_tag = match entry.execution_mode {
                v1::RouteExecutionMode::LocalExecution => "Local execution",
                v1::RouteExecutionMode::RemoteInferenceLocalExecution => {
                    "Remote inference · Origin WAL"
                }
            };
            let meter_color = if entry.health_meter.contains("62%") {
                Token(0xFFCA6A)
            } else {
                Token(0x72E0B0)
            };
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .h(px(40.0))
                .px(px(12.0))
                .rounded(px(7.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .child(
                            components::mono(
                                theme::size::MONO_COUNTER + bump,
                                theme::ACCENT,
                                format!("{}.", idx + 1),
                            )
                            .flex_none(),
                        )
                        .child(
                            components::title(theme::size::CHROME + bump, entry.display_label)
                                .truncate(),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_none()
                                .items_center()
                                .gap(px(5.0))
                                .h(px(20.0))
                                .px(px(7.0))
                                .rounded(px(5.0))
                                .bg(theme::RAISED)
                                .border_1()
                                .border_color(theme::HAIRLINE)
                                .child(components::mono(
                                    theme::size::MONO_COUNTER + bump,
                                    theme::BODY,
                                    entry.pool_badge,
                                ))
                                .child(components::mono(
                                    theme::size::MONO_COUNTER + bump,
                                    meter_color,
                                    entry.health_meter,
                                )),
                        )
                        .child(
                            components::metadata(theme::size::CHROME_SMALL + bump, mode_tag)
                                .truncate(),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .flex_none()
                        .gap(px(4.0))
                        .child(
                            icon_button(SharedString::from(format!("chain-up-{idx}")), "arrow-up")
                                .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                                    if idx > 0 {
                                        ui_state().lock().chain.swap(idx, idx - 1);
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("chain-down-{idx}")),
                                "arrow-down",
                            )
                            .on_click(cx.listener(
                                move |_s, _: &ClickEvent, _, cx| {
                                    let mut st = ui_state().lock();
                                    if idx + 1 < chain_len && idx + 1 < st.chain.len() {
                                        st.chain.swap(idx, idx + 1);
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                        .child(
                            icon_button(SharedString::from(format!("chain-remove-{idx}")), "x")
                                .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                                    let mut st = ui_state().lock();
                                    if st.chain.len() > 1 && idx < st.chain.len() {
                                        st.chain.remove(idx);
                                        cx.notify();
                                    }
                                })),
                        ),
                )
        }));

    let triggers = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(components::section_label("TRIGGER RULES"))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .id("trig-macro")
                        .cursor_pointer()
                        .child(components::pill_chip(
                            "Macro quota exhausted",
                            on_macro_quota,
                        ))
                        .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            st.on_macro_quota = !st.on_macro_quota;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("trig-outage")
                        .cursor_pointer()
                        .child(components::pill_chip(
                            match outage_after_secs {
                                Some(s) => format!("Provider outage · {s}s"),
                                None => "Provider outage · Off".to_owned(),
                            },
                            outage_after_secs.is_some(),
                        ))
                        .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            st.outage_after_secs = match st.outage_after_secs {
                                Some(30) => Some(60),
                                Some(_) => None,
                                None => Some(30),
                            };
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("trig-model-err")
                        .cursor_pointer()
                        .child(components::pill_chip("Model error", on_model_error))
                        .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            st.on_model_error = !st.on_model_error;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("trig-offline")
                        .cursor_pointer()
                        .child(components::pill_chip(
                            "Offline → Local GPU",
                            on_offline_use_local,
                        ))
                        .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            st.on_offline_use_local = !st.on_offline_use_local;
                            cx.notify();
                        })),
                ),
        );

    let failback_options: [(v1::FailbackPolicy, &'static str); 3] = [
        (
            v1::FailbackPolicy::FailbackNewAgentsImmediately,
            "New agents immediately",
        ),
        (v1::FailbackPolicy::FailbackNextTurn, "Next safe turn"),
        (v1::FailbackPolicy::FailbackManual, "Manual confirm"),
    ];
    let failback_bar = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(components::section_label("FAILBACK POLICY"))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .children(failback_options.into_iter().map(|(fp, label)| {
                    div()
                        .id(SharedString::from(format!("failback-{label}")))
                        .cursor_pointer()
                        .child(components::pill_chip(label, failback_policy == fp))
                        .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().failback_policy = fp;
                            cx.notify();
                        }))
                })),
        )
        .child(components::metadata(
            theme::size::CHROME_SMALL + bump,
            match failback_policy {
                v1::FailbackPolicy::FailbackNewAgentsImmediately => {
                    "New spawns return to primary on green while active fallback pins stay intact for prompt cache."
                }
                v1::FailbackPolicy::FailbackNextTurn => {
                    "Eligible work switches back at the next safe turn boundary."
                }
                v1::FailbackPolicy::FailbackManual => {
                    "Fallback pins remain until an explicit failback confirmation."
                }
            },
        ));

    let pool_rules = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(components::section_label("POOL RULES"))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .id("pool-rule-sticky")
                        .cursor_pointer()
                        .child(components::pill_chip(
                            "Sticky pin per subagent",
                            pool_sticky,
                        ))
                        .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            st.pool_sticky_cache = !st.pool_sticky_cache;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("pool-rule-micro")
                        .cursor_pointer()
                        .child(components::pill_chip("Retain pin on micro-429", pool_micro))
                        .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            st.pool_keep_micro_429 = !st.pool_keep_micro_429;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("pool-rule-tier1")
                        .cursor_pointer()
                        .child(components::pill_chip(
                            "Exhaust pool before Tier 2",
                            pool_tier1,
                        ))
                        .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                            let mut st = ui_state().lock();
                            st.pool_exhaust_tier1 = !st.pool_exhaust_tier1;
                            cx.notify();
                        })),
                ),
        );

    let guidelines_preview = match scope {
        GuidelinesScope::Global => {
            "Prefer smallest diff that satisfies the contract. Keep prompt cache warm across follow-ups."
        }
        GuidelinesScope::Repository => {
            "Run targeted crate checks before handback. Keep WAL ownership strictly on the origin machine."
        }
        GuidelinesScope::RootTree => {
            "Coordinate file ownership with sibling lanes before modifying shared routing contracts."
        }
    };

    let guidelines = div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .pt(px(4.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label("GUIDELINES"))
                .child(
                    div().flex().flex_row().gap(px(6.0)).children(
                        [
                            (GuidelinesScope::Global, "Global"),
                            (GuidelinesScope::Repository, "Repository"),
                            (GuidelinesScope::RootTree, "Root tree"),
                        ]
                        .into_iter()
                        .map(|(sc, label)| {
                            div()
                                .id(SharedString::from(format!("guide-scope-{label}")))
                                .cursor_pointer()
                                .child(components::pill_chip(label, scope == sc))
                                .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                                    ui_state().lock().guidelines_scope = sc;
                                    cx.notify();
                                }))
                        }),
                    ),
                ),
        )
        .child(
            div()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::BODY,
                            format!("Atlas · Revision {policy_rev}"),
                        ))
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(theme::STATUS_POSITIVE)
                                .child(components::mono(
                                    theme::size::MONO_COUNTER + bump,
                                    Token(0x72E0B0),
                                    "+2 / −1 vs Global",
                                )),
                        ),
                )
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    guidelines_preview,
                )),
        );

    let mut right = div()
        .id("roles-editor-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(18.0))
        .gap(px(12.0))
        .child(header)
        .child(chain_list)
        .child(triggers)
        .child(failback_bar)
        .child(pool_rules)
        .child(guidelines);

    if session.is_shadow() {
        let mut disclosure = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pt(px(6.0))
            .border_t_1()
            .border_color(theme::HAIRLINE)
            .child(
                div()
                    .id("shadow-sim-disclosure")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::PANEL))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .child(components::icon(
                                if shadow_sim_open {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                },
                                12.0,
                                theme::MUTED,
                            ))
                            .child(components::metadata(
                                theme::size::CHROME_SMALL + bump,
                                "Dev fault simulator",
                            )),
                    )
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::TERTIARY,
                        "Shadow only",
                    ))
                    .on_click(cx.listener(|_s, _: &ClickEvent, _, cx| {
                        let mut st = ui_state().lock();
                        st.shadow_sim_open = !st.shadow_sim_open;
                        cx.notify();
                    })),
            );

        if shadow_sim_open {
            disclosure = disclosure.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(theme::STATUS_WARN)
                    .border_1()
                    .border_color(theme::RECONNECT)
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::RECONNECT,
                        "FAULT INJECTION",
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                components::secondary_button("sim-outage", "Outage")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                        s.inject_scenario(
                                            ScenarioInput::ProviderOutage {
                                                account_key: ACCOUNT_NORTH.to_owned(),
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                components::secondary_button("sim-429", "Micro-429")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                        s.inject_scenario(
                                            ScenarioInput::MicroRateLimit {
                                                account_key: ACCOUNT_NORTH.to_owned(),
                                                retry_after_ms: 4_000,
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                components::secondary_button("sim-macro", "Macro Quota")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                        s.inject_scenario(
                                            ScenarioInput::MacroQuotaExhausted {
                                                account_key: ACCOUNT_NORTH.to_owned(),
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                components::secondary_button("sim-restore", "Restore Green")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                        s.inject_scenario(
                                            ScenarioInput::ProviderRecovered {
                                                account_key: ACCOUNT_NORTH.to_owned(),
                                            },
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            );
        }
        right = right.child(disclosure);
    }

    div()
        .flex()
        .flex_row()
        .flex_1()
        .min_h_0()
        .child(role_list)
        .child(right)
        .into_any_element()
}

fn render_usage(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let scope = ui_state().lock().usage_scope;
    let scopes: [(UsageScope, &'static str); 4] = [
        (UsageScope::Thread, "Thread"),
        (UsageScope::Tree, "Tree"),
        (UsageScope::Account, "Account"),
        (UsageScope::Provider, "Provider"),
    ];

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(20.0))
        .py(px(14.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            components::text(theme::size::HEADING + bump, theme::INK, "Usage & cache")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(6.0))
                .children(scopes.into_iter().map(|(sc, label)| {
                    div()
                        .id(SharedString::from(format!("usage-scope-{label}")))
                        .cursor_pointer()
                        .child(components::pill_chip(label, scope == sc))
                        .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().usage_scope = sc;
                            cx.notify();
                        }))
                })),
        );

    let metrics: [(&str, &str, &str); 4] = [
        ("TOKENS", "1.24M total", "+18%"),
        ("PROMPT CACHE", "86% cached", "1.07M"),
        ("SPEND", "$8.42", "5h window"),
        ("SAVINGS", "$3.10 saved", "27%"),
    ];

    let cards = div()
        .flex()
        .flex_row()
        .gap(px(12.0))
        .px(px(20.0))
        .pt(px(16.0))
        .children(metrics.into_iter().map(|(k, v, sub)| {
            div()
                .flex_1()
                .p(px(14.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(components::section_label(k))
                .child(
                    components::text(22.0 + bump, theme::INK, v).font_weight(FontWeight::SEMIBOLD),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    sub,
                ))
        }));

    let bar = div()
        .mx(px(20.0))
        .mt(px(18.0))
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
                .child(components::section_label(
                    "CACHE / INPUT / OUTPUT BREAKDOWN",
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    Token(0xFFCA6A),
                    "10:42 rollover · Studio → North",
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .w_full()
                .h(px(12.0))
                .rounded(px(4.0))
                .overflow_hidden()
                .bg(theme::TRACK)
                .child(div().h_full().w(relative(0.86)).bg(Token(0x72E0B0)))
                .child(div().h_full().w(relative(0.09)).bg(theme::PRIMARY))
                .child(div().h_full().w(relative(0.05)).bg(theme::ACCENT)),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(16.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(components::icon("circle-dot", 11.0, Token(0x72E0B0)))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            Token(0x72E0B0),
                            "Cached 86% (1.07M)",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(components::icon("circle-dot", 11.0, theme::PRIMARY))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::PRIMARY,
                            "Input 9% (112K)",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(components::icon("circle-dot", 11.0, theme::ACCENT))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::ACCENT,
                            "Output 5% (62K)",
                        )),
                ),
        );

    div()
        .flex()
        .flex_col()
        .flex_1()
        .child(header)
        .child(cards)
        .child(bar)
        .into_any_element()
}

fn render_mcp(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let perms = ui_state().lock().mcp_permissions;
    let servers: [(&str, &str, &str); 4] = [
        ("Route fixtures", "Local · stdio · 12 tools", "Connected"),
        (
            "Design library",
            "Remote · Streamable HTTP · OAuth · 6 tools",
            "Connected",
        ),
        (
            "Release notes",
            "Remote · Streamable HTTP · OAuth",
            "Sign in",
        ),
        ("Old search", "Local · stdio · 4 tools", "Off"),
    ];

    let header = div()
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
                .gap(px(2.0))
                .child(
                    components::text(theme::size::HEADING + bump, theme::INK, "MCP servers")
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::MUTED,
                    "This Mac · no hosted proxy",
                )),
        )
        .child(components::primary_button("mcp-add", "Add server"));

    let rows = div().flex().flex_col().p(px(20.0)).gap(px(10.0)).children(
        servers
            .into_iter()
            .enumerate()
            .map(|(idx, (name, detail, status))| {
                let current = perms[idx];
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
                            .gap(px(4.0))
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
                                            name,
                                        )
                                        .font_weight(FontWeight::MEDIUM),
                                    )
                                    .child(components::mono(
                                        theme::size::MONO_COUNTER + bump,
                                        match status {
                                            "Connected" => Token(0x72E0B0),
                                            "Sign in" => Token(0xFFCA6A),
                                            _ => theme::DISABLED,
                                        },
                                        status,
                                    )),
                            )
                            .child(components::text(
                                theme::size::CHROME_SMALL + bump,
                                theme::MUTED,
                                detail,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .children(McpPermission::ALL.into_iter().map(|perm| {
                                div()
                                    .id(SharedString::from(format!(
                                        "mcp-perm-{idx}-{}",
                                        perm.label()
                                    )))
                                    .cursor_pointer()
                                    .child(components::pill_chip(perm.label(), current == perm))
                                    .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                                        ui_state().lock().mcp_permissions[idx] = perm;
                                        cx.notify();
                                    }))
                            })),
                    )
            }),
    );

    div()
        .flex()
        .flex_col()
        .flex_1()
        .child(header)
        .child(rows)
        .into_any_element()
}
