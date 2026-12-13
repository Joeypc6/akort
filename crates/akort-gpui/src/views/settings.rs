//! In-window Settings surface: density, layout, keyboard shortcuts, and workspace info.

use akort_client::shadow::atlas::ENV_LOCAL;
use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};

use crate::components;
use crate::layout::{LayoutRects, PORTRAIT_TOP_FRACTION};
use crate::session::{DensityMode, DesktopSession, EnvTab, ManagementView, RoutingTab};
use crate::theme;

pub fn render_settings(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let comfortable = session.density == DensityMode::Guided;
    let dense = session.density == DensityMode::Dense;
    let top_pct = (session.portrait_fraction * 100.0).round() as u32;
    let bottom_pct = 100u32.saturating_sub(top_pct);

    let env_id = &session.snapshot.environment_id;
    let env_name = if env_id == ENV_LOCAL {
        "Local".to_owned()
    } else {
        session
            .snapshot
            .environments
            .get(env_id)
            .map_or_else(|| env_id.clone(), |e| e.name.clone())
    };
    let latency = match session
        .snapshot
        .environments
        .get(env_id)
        .and_then(|e| e.latency_ms)
    {
        Some(0) | None => "12 ms".to_owned(),
        Some(ms) => format!("{ms} ms"),
    };
    let mission_title = session
        .active_mission()
        .map_or(session.active_mission_id.as_str(), |m| m.title.as_str())
        .to_owned();
    let mission_count = session.snapshot.missions.len();
    let agent_count = session.snapshot.agents.len();
    let open_popouts = session.window_registry.len();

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

    let density_section = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(components::section_label("DENSITY & LAYOUT"))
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
                    density_option_row(
                        "settings-density-comfortable",
                        "Comfortable",
                        "Roomier rail and Coordinator measure with focused tabs (Tree, Plan, Needs you, Details).",
                        comfortable,
                        bump,
                    )
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.set_density(DensityMode::Guided, cx);
                    })),
                )
                .child(components::hairline_h())
                .child(
                    density_option_row(
                        "settings-density-dense",
                        "Dense",
                        "Compact chrome and full six-tab Control Panel for high-throughput supervision.",
                        dense,
                        bump,
                    )
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.set_density(DensityMode::Dense, cx);
                    })),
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
                                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                        s.toggle_sidebar(cx);
                                    })),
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
                                            cx.notify();
                                        })),
                                ),
                        ),
                ),
        );

    let shortcuts: [(&str, &[&str]); 7] = [
        ("Open command palette", &["Ctrl+K", "⌘K"]),
        ("Toggle sidebar or portrait drawer", &["Ctrl+B", "⌘B"]),
        ("Dismiss topmost overlay layer", &["Esc"]),
        ("Switch Control Panel tabs", &["Ctrl+1–6", "⌘1–6"]),
        ("Pause or resume active tree", &["⇧Ctrl+P", "⇧⌘P"]),
        ("Arm stop all active agents", &["⇧Ctrl+.", "⇧⌘."]),
        ("Insert newline in composer", &["Ctrl+Enter", "⌘Enter"]),
    ];

    let mut shortcuts_card = div()
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden();

    for (idx, (label, keys)) in shortcuts.into_iter().enumerate() {
        if idx > 0 {
            shortcuts_card = shortcuts_card.child(components::hairline_h());
        }
        shortcuts_card = shortcuts_card.child(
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
                        .children(keys.iter().copied().map(components::keycap)),
                ),
        );
    }

    let shortcuts_section = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(components::icon("keyboard", 13.0, theme::TERTIARY))
                .child(components::section_label("KEYBOARD SHORTCUTS")),
        )
        .child(shortcuts_card);

    let workspace_section = div()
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
                .child(components::section_label("WORKSPACE & CONNECTION")),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(10.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .overflow_hidden()
                .child(info_row("Backend", session.backend_label.clone(), bump))
                .child(components::hairline_h())
                .child(info_row(
                    "Environment",
                    format!("{env_name} ({env_id}) · {latency}"),
                    bump,
                ))
                .child(components::hairline_h())
                .child(info_row(
                    "Active mission",
                    format!("{mission_title} ({})", session.active_mission_id),
                    bump,
                ))
                .child(components::hairline_h())
                .child(info_row(
                    "Loaded state",
                    format!(
                        "{mission_count} missions · {agent_count} agents · {open_popouts} pop-out windows"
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
                            "Manage harness pools, accounts, and paired host environments.",
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .flex_none()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("settings-open-routing")
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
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
                                        .child(components::icon(
                                            "sliders-horizontal",
                                            12.0,
                                            theme::MUTED,
                                        ))
                                        .child("Routing & Accounts")
                                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                            s.open_management(
                                                Some(ManagementView::Routing(RoutingTab::Pools)),
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    div()
                                        .id("settings-open-envs")
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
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
                                        .child(components::icon("monitor", 12.0, theme::MUTED))
                                        .child("Environments")
                                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                            s.open_management(
                                                Some(ManagementView::Environments(
                                                    EnvTab::Machines,
                                                )),
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                ),
        );

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .child(header)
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
                        .child(density_section)
                        .child(shortcuts_section)
                        .child(workspace_section),
                ),
        )
        .into_any_element()
}

fn density_option_row(
    id: &'static str,
    title: &'static str,
    description: &'static str,
    selected: bool,
    bump: f32,
) -> gpui::Stateful<Div> {
    let mut row = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(11.0))
        .bg(if selected {
            theme::RAISED
        } else {
            theme::PANEL
        })
        .hover(|s| s.bg(theme::RAISED))
        .cursor_pointer()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .min_w_0()
                .child(components::title(theme::size::CHROME + bump, title))
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    description,
                )),
        );
    if selected {
        row = row.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_none()
                .gap(px(5.0))
                .px(px(8.0))
                .h(px(22.0))
                .rounded_full()
                .bg(theme::STATUS_PURPLE)
                .child(components::icon("check", 12.0, theme::ACCENT))
                .child(components::text(
                    theme::size::TRAY_LABEL + bump,
                    theme::ACCENT,
                    "Active",
                )),
        );
    }
    row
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
