//! First-run welcome onboarding surface.

use std::sync::OnceLock;

use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use parking_lot::Mutex;

use crate::components;
use crate::layout::{LayoutRects, MANAGEMENT_LIST_W};
use crate::session::{DesktopSession, ManagementView, OnboardingStep, RoutingTab};
use crate::theme::{self, Token};

const DEFAULT_STAGES: [&str; 6] = ["Research", "Spec", "Build", "Review", "Verify", "Ship"];

struct OnboardingUiState {
    import_source: &'static str,
    import_previewed: bool,
    enabled_stages: [bool; 6],
}

impl Default for OnboardingUiState {
    fn default() -> Self {
        Self {
            import_source: "T3 Code / Umcode .t3",
            import_previewed: false,
            enabled_stages: [true; 6],
        }
    }
}

fn ui_state() -> &'static Mutex<OnboardingUiState> {
    static STATE: OnceLock<Mutex<OnboardingUiState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(OnboardingUiState::default()))
}

fn onboarding_steps() -> [(OnboardingStep, &'static str, &'static str, &'static str); 4] {
    [
        (
            OnboardingStep::Connect,
            "sliders-horizontal",
            "1. Connect providers",
            "4 built-in providers + ACP",
        ),
        (
            OnboardingStep::Project,
            "folder",
            "2. Bring your work",
            "T3 Code / Umcode .t3 · Claude · Codex",
        ),
        (
            OnboardingStep::Stages,
            "workflow",
            "3. Stage track",
            "Research · Spec · Build · Review · Verify · Ship",
        ),
        (
            OnboardingStep::Launch,
            "play",
            "4. Start a thread",
            "Launch Coordinator on this machine",
        ),
    ]
}

/// Strictly first-run welcome onboarding.
pub fn render_onboarding(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let step = match session.active_management {
        Some(ManagementView::Onboarding(step)) => step,
        _ => OnboardingStep::Connect,
    };
    let bump = layout.type_bump;
    let show_master = layout.management_list.is_some();

    let header = div()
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
                .gap(px(8.0))
                .child(components::icon("orbit", 16.0, theme::INK))
                .child(
                    components::text(18.0 + bump, theme::INK, "Welcome to Akort")
                        .font_weight(FontWeight::SEMIBOLD),
                ),
        )
        .child(
            components::secondary_button("onboard-close", "Close")
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.open_management(None, cx))),
        );

    let step_rail = div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(MANAGEMENT_LIST_W))
        .h_full()
        .bg(theme::NAV)
        .border_r_1()
        .border_color(theme::HAIRLINE)
        .py(px(12.0))
        .gap(px(4.0))
        .child(
            components::section_label("SETUP STEPS")
                .px(px(14.0))
                .pb(px(6.0)),
        )
        .children(
            onboarding_steps()
                .into_iter()
                .map(|(target, icon_name, title, sub)| {
                    let active = step == target;
                    div()
                        .id(SharedString::from(format!("onboard-step-{title}")))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .mx(px(8.0))
                        .p(px(10.0))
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
                                .gap(px(6.0))
                                .child(components::icon(
                                    icon_name,
                                    13.0,
                                    if active { theme::INK } else { theme::TERTIARY },
                                ))
                                .child(
                                    components::text(
                                        theme::size::CHROME + bump,
                                        if active { theme::INK } else { theme::BODY },
                                        title,
                                    )
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    }),
                                ),
                        )
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::MUTED,
                            sub,
                        ))
                        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                            s.open_management(Some(ManagementView::Onboarding(target)), cx);
                        }))
                }),
        );

    let detail = match step {
        OnboardingStep::Connect => render_step_connect(bump, cx),
        OnboardingStep::Project => render_step_import(bump, cx),
        OnboardingStep::Stages => render_step_stages(bump, cx),
        OnboardingStep::Launch => render_step_launch(bump, cx),
    };

    let mut body = div().flex().flex_row().flex_1().min_h_0().w_full();
    if show_master {
        body = body.child(step_rail);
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

fn render_step_connect(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let providers = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(components::section_label(
            "CONNECT PROVIDERS · 4 BUILT-IN PROVIDERS + ACP",
        ))
        .child(
            div().flex().flex_row().flex_wrap().gap(px(8.0)).children(
                [
                    ("Claude", "Built-in provider"),
                    ("Codex", "Built-in provider"),
                    ("OpenCode", "Built-in provider"),
                    ("Antigravity", "Built-in provider"),
                    ("Custom ACP", "stdio / local"),
                ]
                .into_iter()
                .map(|(name, meta)| {
                    div()
                        .w(px(176.0))
                        .p(px(12.0))
                        .rounded(px(8.0))
                        .bg(theme::PANEL)
                        .border_1()
                        .border_color(theme::CARD_EDGE)
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            components::text(theme::size::CHROME + bump, theme::INK, name)
                                .font_weight(FontWeight::MEDIUM),
                        )
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            Token(0x72E0B0),
                            meta,
                        ))
                }),
            ),
        );

    div()
        .flex()
        .flex_col()
        .flex_1()
        .p(px(24.0))
        .gap(px(16.0))
        .child(
            components::text(theme::size::HEADING + bump, theme::INK, "Connect providers")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(components::text(
            theme::size::CHROME_SMALL + bump,
            theme::MUTED,
            "Akort ships with 4 built-in providers + ACP support. Manage accounts and routing pools anytime in Routing & Accounts.",
        ))
        .child(providers)
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .pt(px(8.0))
                .child(
                    components::secondary_button("onboard-open-routing", "Routing & Accounts")
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.open_management(
                                Some(ManagementView::Routing(RoutingTab::Pools)),
                                cx,
                            );
                        })),
                )
                .child(
                    components::primary_button("onboard-next-import", "Continue to import")
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.open_management(
                                Some(ManagementView::Onboarding(OnboardingStep::Project)),
                                cx,
                            );
                        })),
                ),
        )
        .into_any_element()
}

fn render_step_import(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let (source, previewed) = {
        let st = ui_state().lock();
        (st.import_source, st.import_previewed)
    };
    let sources: [&str; 4] = [
        "T3 Code / Umcode .t3",
        "Claude Code",
        "Codex CLI",
        "Local repository",
    ];

    let counts: [(&str, &str); 4] = [
        ("Projects", "6"),
        ("History", "214 threads"),
        ("Roles", "11"),
        ("MCP", "4 disabled"),
    ];

    let mut page = div()
        .flex()
        .flex_col()
        .flex_1()
        .p(px(24.0))
        .gap(px(14.0))
        .child(
            components::text(theme::size::HEADING + bump, theme::INK, "Bring your work")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(components::text(
            theme::size::CHROME_SMALL + bump,
            theme::MUTED,
            "Import existing workspaces from T3 Code, Umcode .t3, Claude Code or Codex CLI without touching source databases.",
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(sources.into_iter().map(|src| {
                    div()
                        .id(SharedString::from(format!("import-src-{src}")))
                        .cursor_pointer()
                        .child(components::pill_chip(src, source == src))
                        .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().import_source = src;
                            cx.notify();
                        }))
                })),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .children(counts.into_iter().map(|(label, val)| {
                    div()
                        .flex_1()
                        .p(px(12.0))
                        .rounded(px(8.0))
                        .bg(theme::PANEL)
                        .border_1()
                        .border_color(theme::CARD_EDGE)
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(components::section_label(label))
                        .child(
                            components::text(theme::size::HEADING + bump, theme::INK, val)
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                })),
        )
        .child(
            div()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label("IMPORT TARGET"))
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::INK,
                    "~/Akort/Imports/Atlas",
                )),
        );

    if previewed {
        page = page.child(
            div()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme::STATUS_POSITIVE)
                .border_1()
                .border_color(Token(0x72E0B0))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    Token(0x72E0B0),
                    format!(
                        "Preview ready ({source}): 6 projects, 214 threads, 11 roles, 4 MCP servers staged disabled at ~/Akort/Imports/Atlas"
                    ),
                )),
        );
    }

    page.child(
        div()
            .flex()
            .flex_row()
            .justify_between()
            .pt(px(8.0))
            .child(
                components::secondary_button("import-back", "Back").on_click(cx.listener(
                    |s, _: &ClickEvent, _, cx| {
                        s.open_management(
                            Some(ManagementView::Onboarding(OnboardingStep::Connect)),
                            cx,
                        );
                    },
                )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(
                        components::secondary_button("import-preview", "Preview import").on_click(
                            cx.listener(|_s, _: &ClickEvent, _, cx| {
                                ui_state().lock().import_previewed = true;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        components::primary_button("import-next", "Continue to stages").on_click(
                            cx.listener(|s, _: &ClickEvent, _, cx| {
                                s.open_management(
                                    Some(ManagementView::Onboarding(OnboardingStep::Stages)),
                                    cx,
                                );
                            }),
                        ),
                    ),
            ),
    )
    .into_any_element()
}

fn render_step_stages(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let enabled = ui_state().lock().enabled_stages;
    div()
        .flex()
        .flex_col()
        .flex_1()
        .p(px(24.0))
        .gap(px(14.0))
        .child(
            components::text(theme::size::HEADING + bump, theme::INK, "Stage track")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(stage_track_row(enabled, cx))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .child(
                    components::secondary_button("stages-restore", "Restore preset").on_click(
                        cx.listener(|_s, _: &ClickEvent, _, cx| {
                            ui_state().lock().enabled_stages = [true; 6];
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    components::primary_button("stages-next", "Continue to launch").on_click(
                        cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.open_management(
                                Some(ManagementView::Onboarding(OnboardingStep::Launch)),
                                cx,
                            );
                        }),
                    ),
                ),
        )
        .into_any_element()
}

fn render_step_launch(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .p(px(24.0))
        .gap(px(14.0))
        .child(
            components::text(theme::size::HEADING + bump, theme::INK, "Start a thread")
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(components::text(
            theme::size::CHROME + bump,
            theme::MUTED,
            "Coordinator runs on your default provider route. All local files and execution stay on this machine.",
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(
                    components::primary_button("onboard-launch-thread", "Start thread").on_click(
                        cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.open_management(None, cx);
                        }),
                    ),
                )
                .child(
                    components::secondary_button("onboard-new-thread-popover", "New thread…")
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.open_management(None, cx);
                            s.open_new_thread_popover(cx);
                        })),
                ),
        )
        .into_any_element()
}

fn stage_track_row(enabled: [bool; 6], cx: &mut Context<DesktopSession>) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .children(DEFAULT_STAGES.into_iter().enumerate().map(|(idx, name)| {
            div()
                .id(SharedString::from(format!("stage-pill-{name}")))
                .cursor_pointer()
                .child(components::pill_chip(name, enabled[idx]))
                .on_click(cx.listener(move |_s, _: &ClickEvent, _, cx| {
                    let mut st = ui_state().lock();
                    let next = !st.enabled_stages[idx];
                    if next || st.enabled_stages.iter().filter(|&&b| b).count() > 1 {
                        st.enabled_stages[idx] = next;
                    }
                    cx.notify();
                }))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_steps_use_thread_and_four_built_in_providers_copy() {
        let steps = onboarding_steps();
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0].3, "4 built-in providers + ACP");
        assert_eq!(steps[3].2, "4. Start a thread");
        for (_, _, title, sub) in steps {
            let lower = format!("{title} {sub}").to_ascii_lowercase();
            assert!(!lower.contains("guided"), "unexpected Guided copy: {lower}");
            assert!(!lower.contains("dense"), "unexpected Dense copy: {lower}");
            assert!(
                !lower.contains("launch 4"),
                "unexpected Launch 4 copy: {lower}"
            );
            assert!(
                !lower.contains("mission"),
                "unexpected Mission copy: {lower}"
            );
        }
    }
}
