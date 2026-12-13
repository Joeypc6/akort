//! `DesktopSession`: the one shared entity every window observes. It bridges store revisions into GPUI and owns device-local view state.

use std::collections::HashMap;
use std::sync::Arc;

use akort_client::shadow::atlas::{
    AGENT_CLIENT, AGENT_EVENTS, AGENT_LOCATION_STREAM, AGENT_MAP_VIEW, MISSION_LIVE, PR_248,
};
use akort_client::{AkortStore, Rpc, ScenarioInput, ShadowControls, StoreSnapshot};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Task, TitlebarOptions, Window,
    WindowBounds, WindowOptions, px, size,
};

use crate::theme::AgentState;
use crate::v1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DensityMode {
    Guided,
    #[default]
    Dense,
}

impl DensityMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "guided" => Some(Self::Guided),
            "dense" => Some(Self::Dense),
            _ => None,
        }
    }
}

/// Control Panel tabs in Cmd/Ctrl+1–6 order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PanelTab {
    #[default]
    Tree,
    Grid,
    Plan,
    Prs,
    NeedsYou,
    Details,
}

impl PanelTab {
    pub const ALL: [PanelTab; 6] = [
        PanelTab::Tree,
        PanelTab::Grid,
        PanelTab::Plan,
        PanelTab::Prs,
        PanelTab::NeedsYou,
        PanelTab::Details,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Tree => "Tree",
            Self::Grid => "Grid",
            Self::Plan => "Plan",
            Self::Prs => "PRs",
            Self::NeedsYou => "Needs you",
            Self::Details => "Details",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DetailsSubView {
    #[default]
    Resources,
    Ownership,
    Contracts,
    Stages,
    Watcher,
    Log,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoutingTab {
    Registry,
    Matrix,
    Pools,
    Roles,
    Usage,
    Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnvTab {
    Machines,
    Connect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OnboardingStep {
    Connect,
    Project,
    Stages,
    Launch,
}

/// Management surfaces replace Coordinator + panel with a master list and detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagementView {
    Routing(RoutingTab),
    Environments(EnvTab),
    Onboarding(OnboardingStep),
    NewMission,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PrSubTab {
    #[default]
    Overview,
    Checks,
    Guide,
    Threads,
    Changes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PlanSubView {
    #[default]
    Canvas,
    List,
    Findings,
    LandLane,
    Ownership,
}

/// A 256px L5 menu anchored at a window-space point for one agent.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextMenuState {
    pub agent_id: String,
    pub position: (f32, f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PopoutSurface {
    Tree,
    Grid,
    Plan,
    Prs,
    Agent,
}

impl PopoutSurface {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tree => "Tree",
            Self::Grid => "Grid",
            Self::Plan => "Plan",
            Self::Prs => "PRs",
            Self::Agent => "Agent",
        }
    }
}

/// Immutable pop-out identity: a live match is focused, never duplicated.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WindowKey {
    pub mission_id: String,
    pub surface: PopoutSurface,
    pub target_id: String,
}

impl WindowKey {
    /// Stable, interest-ID-safe identity for per-window store subscriptions.
    pub fn interest_suffix(&self) -> String {
        let raw = format!(
            "{}-{}-{}",
            self.mission_id,
            self.surface.label(),
            self.target_id
        );
        raw.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect()
    }
}

/// Opening is reserved synchronously so repeat requests coalesce until the OS window exists.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowSlot {
    Opening,
    Open(AnyWindowHandle),
}

/// Every view stem the capture harness accepts, matching board numbers without `-dark`.
pub const VIEW_STEMS: [&str; 27] = [
    "101-focused",
    "102-veteran",
    "103-grid",
    "104-plan",
    "105-pools",
    "106-matrix",
    "108-prs",
    "109-needs-you",
    "110-resources",
    "111-ownership",
    "112-contracts",
    "113-inbox",
    "114-landing",
    "115-change",
    "116-mcp",
    "117-machines",
    "118-launch",
    "122-command-center-4k",
    "123-findings",
    "124-registry",
    "125-route-picker",
    "126-role-routing",
    "127-connect",
    "128-usage",
    "129-command-palette",
    "130-agent-menu",
    "201-portrait",
];

pub struct DesktopSession {
    pub rt: Arc<tokio::runtime::Runtime>,
    pub store: AkortStore,
    pub shadow: Option<ShadowControls>,
    pub snapshot: Arc<StoreSnapshot>,
    pub backend_label: String,

    pub density: DensityMode,
    pub sidebar_collapsed: bool,
    pub active_mission_id: String,
    pub active_tab: PanelTab,
    pub previous_tab: PanelTab,
    pub active_details: DetailsSubView,
    pub active_management: Option<ManagementView>,
    pub selected_agent_id: Option<String>,
    pub hovered_agent_id: Option<String>,
    pub pinned_grid_ids: Vec<String>,
    pub selected_pr_id: String,
    pub pr_diff_open: bool,
    pub pr_sub_tab: PrSubTab,
    pub plan_sub_view: PlanSubView,
    pub composer_draft: String,
    pub composer_steer_native: bool,
    pub command_palette_open: bool,
    pub command_palette_query: String,
    pub route_picker_open: bool,
    pub context_menu: Option<ContextMenuState>,
    pub recovery_banner_dismissed: bool,
    pub tree_zoom: f32,
    pub tree_pan: (f32, f32),
    pub tree_camera_custom: bool,
    pub tree_outline_mode: bool,
    pub tree_focused_subtree: Option<String>,
    pub tree_expanded_folded: bool,
    pub window_registry: HashMap<WindowKey, WindowSlot>,
    /// Bumped on every mission switch; a delayed switch task applies only while it still matches.
    pub mission_switch_seq: u64,
    /// Last failed mutation or window open, shown until the next success.
    pub last_error: Option<String>,

    _store_listener: Task<()>,
    _window_closed: gpui::Subscription,
}

impl DesktopSession {
    /// Builds the session from a bootstrapped store and bridges `store.changes()` into `cx.notify()` per revision.
    pub fn new(
        rt: Arc<tokio::runtime::Runtime>,
        store: AkortStore,
        shadow: Option<ShadowControls>,
        backend_label: impl Into<String>,
        active_mission_id: String,
        density: DensityMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = store.snapshot();
        let mut changes = store.changes();
        let listener_store = store.clone();
        let store_listener = cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                let next = listener_store.snapshot();
                let alive = this.update(cx, |session, cx| {
                    if next.revision != session.snapshot.revision {
                        session.snapshot = next;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let window_closed = cx.on_window_closed({
            let this = cx.weak_entity();
            move |cx: &mut App, window_id| {
                this.update(cx, |session, cx| {
                    let before = session.window_registry.len();
                    session.window_registry.retain(|_, slot| {
                        !matches!(slot, WindowSlot::Open(handle) if handle.window_id() == window_id)
                    });
                    if session.window_registry.len() != before {
                        cx.notify();
                    }
                })
                .ok();
            }
        });
        let mut session = Self {
            rt,
            store,
            shadow,
            snapshot,
            backend_label: backend_label.into(),
            density,
            sidebar_collapsed: false,
            active_mission_id,
            active_tab: PanelTab::Tree,
            previous_tab: PanelTab::Tree,
            active_details: DetailsSubView::Resources,
            active_management: None,
            selected_agent_id: None,
            hovered_agent_id: None,
            pinned_grid_ids: [
                AGENT_LOCATION_STREAM,
                AGENT_MAP_VIEW,
                AGENT_CLIENT,
                AGENT_EVENTS,
            ]
            .map(str::to_owned)
            .to_vec(),
            selected_pr_id: PR_248.to_owned(),
            pr_diff_open: false,
            pr_sub_tab: PrSubTab::Overview,
            plan_sub_view: PlanSubView::Canvas,
            composer_draft: String::new(),
            composer_steer_native: true,
            command_palette_open: false,
            command_palette_query: String::new(),
            route_picker_open: false,
            context_menu: None,
            recovery_banner_dismissed: false,
            tree_zoom: 1.0,
            tree_pan: (0.0, 0.0),
            tree_camera_custom: false,
            tree_outline_mode: false,
            tree_focused_subtree: None,
            tree_expanded_folded: false,
            window_registry: HashMap::new(),
            mission_switch_seq: 0,
            last_error: None,
            _store_listener: store_listener,
            _window_closed: window_closed,
        };
        session.composer_draft = session
            .coordinator_thread_id()
            .and_then(|thread| session.snapshot.drafts.get(&thread).cloned())
            .unwrap_or_default();
        session
    }

    // ---- selectors -------------------------------------------------------

    pub fn active_mission(&self) -> Option<&v1::Mission> {
        self.snapshot.missions.get(&self.active_mission_id)
    }

    pub fn agent(&self, agent_id: &str) -> Option<&v1::Agent> {
        self.snapshot.agents.get(agent_id)
    }

    pub fn agent_state(agent: &v1::Agent) -> Option<AgentState> {
        AgentState::from_wire(agent.state)
    }

    pub fn coordinator_agent_id(&self) -> Option<String> {
        self.active_mission().map(|m| m.root_id.clone())
    }

    pub fn coordinator_thread_id(&self) -> Option<String> {
        self.coordinator_thread_id_for_mission(&self.active_mission_id)
    }

    pub fn coordinator_thread_id_for_mission(&self, mission_id: &str) -> Option<String> {
        coordinator_thread_id_in_snapshot(&self.snapshot, mission_id)
    }

    /// The agent the composer and Steer target: the selection, else the mission's Coordinator.
    pub fn composer_target_agent_id(&self) -> Option<String> {
        self.selected_agent_id
            .clone()
            .or_else(|| self.coordinator_agent_id())
    }

    /// Latest turn observed on `thread_id`, used to fence Steer and Stop against stale turns.
    pub fn current_turn(&self, thread_id: &str) -> Option<String> {
        self.snapshot
            .transcript
            .values()
            .filter(|item| item.thread_id == thread_id)
            .max_by_key(|item| item.ordinal)
            .map(|item| item.turn_id.clone())
    }

    pub fn is_paused(&self) -> bool {
        self.active_mission()
            .and_then(|m| m.pause_phase)
            .and_then(|p| v1::PausePhase::try_from(p).ok())
            .is_some_and(|p| matches!(p, v1::PausePhase::Paused | v1::PausePhase::PausePending))
    }

    /// Store is live and the environment interest has applied its snapshot; capture waits for this.
    pub fn is_settled(&self) -> bool {
        settled(&self.snapshot)
    }

    pub fn is_shadow(&self) -> bool {
        self.shadow.is_some()
    }

    // ---- local view state -------------------------------------------------

    pub fn set_tab(&mut self, tab: PanelTab, cx: &mut Context<Self>) {
        if self.active_tab != tab {
            self.previous_tab = self.active_tab;
            self.active_tab = tab;
        }
        self.active_management = None;
        cx.notify();
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        cx.notify();
    }

    pub fn set_density(&mut self, density: DensityMode, cx: &mut Context<Self>) {
        self.density = density;
        self.tree_pan = (0.0, 0.0);
        self.tree_zoom = 1.0;
        self.tree_camera_custom = false;
        cx.notify();
    }

    /// Switches active mission and opens fresh tree, queue and transcript interests on the store.
    pub fn select_mission(&mut self, mission_id: String, cx: &mut Context<Self>) {
        self.mission_switch_seq += 1;
        let seq = self.mission_switch_seq;
        self.active_mission_id = mission_id.clone();
        self.active_management = None;
        self.selected_agent_id = None;
        self.hovered_agent_id = None;
        self.context_menu = None;
        self.tree_focused_subtree = None;
        self.tree_expanded_folded = false;
        self.tree_pan = (0.0, 0.0);
        self.tree_zoom = 1.0;
        self.tree_camera_custom = false;

        let Some(mission) = self.snapshot.missions.get(&mission_id).cloned() else {
            self.composer_draft.clear();
            cx.notify();
            return;
        };
        let root_id = mission.root_id.clone();
        let store = self.store.clone();
        open_mission_tree_interest(&store, &mission_id, &root_id);

        if let Some(thread_id) = self
            .snapshot
            .agents
            .get(&root_id)
            .map(|a| a.thread_id.clone())
        {
            open_coordinator_thread_interests(&store, &thread_id);
            self.composer_draft = self
                .snapshot
                .drafts
                .get(&thread_id)
                .cloned()
                .unwrap_or_default();
            cx.notify();
            return;
        }

        self.composer_draft.clear();
        let expected_gen = store
            .snapshot()
            .interest("tree")
            .map_or(0, |i| i.generation);
        let handle = self.rt.spawn(async move {
            let wait = store.wait_for({
                let root_id = root_id.clone();
                move |s| {
                    interest_live_at_least(s, "tree", expected_gen)
                        && s.agents.contains_key(&root_id)
                }
            });
            let snapshot = tokio::time::timeout(std::time::Duration::from_secs(10), wait)
                .await
                .ok()?
                .ok()?;
            let thread_id = snapshot.agents.get(&root_id)?.thread_id.clone();
            let draft = snapshot.drafts.get(&thread_id).cloned().unwrap_or_default();
            Some((thread_id, draft))
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some((thread_id, draft))) = handle.await {
                this.update(cx, |session, cx| {
                    session.finish_mission_switch(seq, &thread_id, draft, cx);
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    /// Opens the Coordinator's queue and transcript only if no later mission switch superseded `seq`.
    fn finish_mission_switch(
        &mut self,
        seq: u64,
        thread_id: &str,
        draft: String,
        cx: &mut Context<Self>,
    ) {
        if seq != self.mission_switch_seq {
            return;
        }
        open_coordinator_thread_interests(&self.store, thread_id);
        self.composer_draft = draft;
        cx.notify();
    }

    pub fn open_management(&mut self, view: Option<ManagementView>, cx: &mut Context<Self>) {
        self.active_management = view;
        cx.notify();
    }

    pub fn select_agent(&mut self, agent_id: Option<String>, cx: &mut Context<Self>) {
        self.selected_agent_id = agent_id;
        self.context_menu = None;
        cx.notify();
    }

    pub fn hover_agent(&mut self, agent_id: Option<String>, cx: &mut Context<Self>) {
        if self.hovered_agent_id != agent_id {
            self.hovered_agent_id = agent_id;
            cx.notify();
        }
    }

    /// Draft text is owned by thread ID in the store so every window and pop-out shares it.
    pub fn set_composer_draft(&mut self, text: String, cx: &mut Context<Self>) {
        if let Some(thread) = self.coordinator_thread_id() {
            self.store.set_draft(&thread, &text);
        }
        self.composer_draft = text;
        cx.notify();
    }

    /// Appends `quote` to `mission_id`'s coordinator draft without clobbering another active mission.
    pub fn append_quote_for_mission(
        &mut self,
        mission_id: &str,
        quote: &str,
        cx: &mut Context<Self>,
    ) {
        apply_quote_for_mission(
            &self.store,
            &self.snapshot,
            &self.active_mission_id,
            &mut self.composer_draft,
            mission_id,
            quote,
        );
        cx.notify();
    }

    pub fn toggle_command_palette(&mut self, cx: &mut Context<Self>) {
        self.command_palette_open = !self.command_palette_open;
        if !self.command_palette_open {
            self.command_palette_query.clear();
        }
        cx.notify();
    }

    pub fn open_context_menu(
        &mut self,
        agent_id: String,
        position: (f32, f32),
        cx: &mut Context<Self>,
    ) {
        self.selected_agent_id = Some(agent_id.clone());
        self.context_menu = Some(ContextMenuState { agent_id, position });
        cx.notify();
    }

    /// Escape: unwinds the top overlay layer only.
    pub fn dismiss_top_layer(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_none()
            && !std::mem::take(&mut self.route_picker_open)
            && self.command_palette_open
        {
            self.command_palette_open = false;
            self.command_palette_query.clear();
        }
        cx.notify();
    }

    pub fn dismiss_recovery_banner(&mut self, cx: &mut Context<Self>) {
        self.recovery_banner_dismissed = true;
        if let Some(banner) = self.snapshot.recovery_banner() {
            self.store.dismiss_recovery(&banner.recovery_id);
        }
        cx.notify();
    }

    // ---- mutations -------------------------------------------------------

    /// Runs `rpc` on the tokio runtime and folds the outcome back on the GPUI thread.
    fn run<T: Send + 'static>(
        &mut self,
        label: &'static str,
        rpc: Rpc<T>,
        cx: &mut Context<Self>,
        on_ok: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let handle = self.rt.spawn(rpc);
        cx.spawn(async move |this, cx| {
            let outcome = handle.await;
            this.update(cx, |session, cx| {
                match outcome {
                    Ok(Ok(value)) => {
                        session.last_error = None;
                        on_ok(session, value, cx);
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(%error, action = label, "mutation failed");
                        session.last_error = Some(format!("{label}: {error}"));
                    }
                    Err(join) => {
                        session.last_error = Some(format!("{label}: {join}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn fail(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.last_error = Some(message.into());
        cx.notify();
    }

    /// Enter: sends when the target is idle with no backlog, otherwise queues. Text clears only on a receipt.
    pub fn send_or_queue_draft(&mut self, cx: &mut Context<Self>) {
        let text = self.composer_draft.trim().to_owned();
        let Some(thread) = self.coordinator_thread_id() else {
            return self.fail("send: no Coordinator thread", cx);
        };
        if text.is_empty() {
            return;
        }
        let rpc = self.store.enter_message(&thread, &text);
        self.run("send", rpc, cx, |session, _receipt, cx| {
            session.set_composer_draft(String::new(), cx);
        });
    }

    /// Explicit Steer on the current turn; a stale turn is rejected and the draft is preserved.
    pub fn steer_now(&mut self, cx: &mut Context<Self>) {
        let text = self.composer_draft.trim().to_owned();
        let Some(agent_id) = self.composer_target_agent_id() else {
            return self.fail("steer: no target agent", cx);
        };
        let Some(turn) = self
            .agent(&agent_id)
            .and_then(|a| self.current_turn(&a.thread_id))
        else {
            return self.fail("steer: no active turn", cx);
        };
        let method = if self.composer_steer_native {
            v1::SteerMethod::SendNow
        } else {
            v1::SteerMethod::SafeRestart
        };
        let body = (!text.is_empty()).then_some(text);
        let rpc = self.store.steer_agent(&agent_id, &turn, method, body, None);
        self.run("steer", rpc, cx, |session, _receipt, cx| {
            session.set_composer_draft(String::new(), cx);
        });
    }

    pub fn stop_agent(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        let turn = self
            .agent(agent_id)
            .and_then(|a| self.current_turn(&a.thread_id))
            .unwrap_or_default();
        let rpc = self.store.stop_agent(agent_id, &turn);
        self.run("stop", rpc, cx, |_, _, _| {});
    }

    pub fn pause_or_resume_tree(&mut self, cx: &mut Context<Self>) {
        let mission = self.active_mission_id.clone();
        let rpc = if self.is_paused() {
            self.store.resume_tree(&mission)
        } else {
            self.store.pause_tree(&mission)
        };
        self.run("pause tree", rpc, cx, |_, _, _| {});
    }

    pub fn answer_request(
        &mut self,
        request_id: &str,
        answer: v1::RequestAnswer,
        cx: &mut Context<Self>,
    ) {
        let rpc = self.store.answer_request(request_id, answer);
        self.run("answer", rpc, cx, |_, _, _| {});
    }

    pub fn triage_follow_up(
        &mut self,
        finding_id: &str,
        disposition: v1::TriageDisposition,
        reason: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let rpc = self
            .store
            .triage_finding(finding_id, disposition, reason, None);
        self.run("triage", rpc, cx, |_, _, _| {});
    }

    pub fn land_lane(&mut self, node_id: &str, head_sha: &str, cx: &mut Context<Self>) {
        let rpc = self.store.land_lane(node_id, head_sha);
        self.run("land lane", rpc, cx, |_, _, _| {});
    }

    pub fn set_account_status(
        &mut self,
        harness_id: &str,
        account_id: &str,
        status: v1::AccountLifecycleStatus,
        drain_policy: v1::AccountDrainPolicy,
        cx: &mut Context<Self>,
    ) {
        let rpc = self
            .store
            .set_account_status(harness_id, account_id, status, drain_policy);
        self.run("account status", rpc, cx, |_, _, _| {});
    }

    pub fn set_fallback_policy(
        &mut self,
        policy: v1::FallbackPolicy,
        entries: Vec<v1::FallbackEntry>,
        cx: &mut Context<Self>,
    ) {
        let rpc = self.store.set_fallback_policy(policy, entries);
        self.run("fallback policy", rpc, cx, |_, _, _| {});
    }

    /// Resume all: resolves the full unresolved set by cursor and submits bounded groups with fresh keys.
    pub fn resume_all_recovery(&mut self, cx: &mut Context<Self>) {
        let Some(banner) = self.snapshot.recovery_banner() else {
            return;
        };
        let rpc = self.store.retry_unresolved(&banner.recovery_id);
        self.run("resume all", rpc, cx, |_, _, _| {});
    }

    /// Shadow demo controls only; a gRPC session has no fault driver.
    pub fn inject_scenario(&mut self, input: ScenarioInput, cx: &mut Context<Self>) {
        let Some(shadow) = self.shadow.clone() else {
            return self.fail("scenario: Shadow controls unavailable on gRPC", cx);
        };
        self.run("scenario", shadow.inject(input), cx, |_, _, _| {});
    }

    // ---- windows ---------------------------------------------------------

    /// Focuses a live pop-out for `key`, coalesces a pending open, or opens one sharing this session.
    pub fn open_or_focus_popout(
        &mut self,
        key: WindowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.window_registry.get(&key).copied() {
            Some(WindowSlot::Opening) => return,
            Some(WindowSlot::Open(handle)) => {
                if handle
                    .update(cx, |_, window, _| window.activate_window())
                    .is_ok()
                {
                    return;
                }
                self.window_registry.remove(&key);
            }
            None => {}
        }
        self.window_registry
            .insert(key.clone(), WindowSlot::Opening);
        let title = self.popout_title(&key);
        let bounds = Bounds::centered(
            window.display(cx).map(|d| d.id()),
            size(px(1100.0), px(820.0)),
            cx,
        );
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..Default::default()
            }),
            app_id: Some("akort".to_owned()),
            ..Default::default()
        };
        let session = cx.entity();
        let view_key = key.clone();
        let task = cx.open_window(options, move |window, cx| {
            cx.new(|cx| crate::views::popout::PopoutView::new(session, view_key, window, cx))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |session, cx| {
                match result {
                    Ok(handle) => {
                        session
                            .window_registry
                            .insert(key, WindowSlot::Open(handle.into()));
                    }
                    Err(error) => {
                        session.window_registry.remove(&key);
                        session.last_error = Some(format!("open window: {error}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Project, mission, target and machine, per the window title contract.
    pub fn popout_title(&self, key: &WindowKey) -> String {
        let mission = self
            .snapshot
            .missions
            .get(&key.mission_id)
            .map_or(key.mission_id.as_str(), |m| m.title.as_str());
        let target = match key.surface {
            PopoutSurface::Agent => self
                .agent(&key.target_id)
                .map_or(key.target_id.as_str(), |a| a.title.as_str()),
            surface => surface.label(),
        };
        format!("{mission} · {target} · {}", self.snapshot.environment_id)
    }

    // ---- deterministic boards -------------------------------------------

    /// Configures the exact board state for a capture stem; unknown stems are rejected.
    pub fn apply_initial_view(&mut self, view_stem: &str) -> Result<(), String> {
        if !VIEW_STEMS.contains(&view_stem) {
            return Err(format!("unknown view `{view_stem}`"));
        }
        use ManagementView::{Environments, NewMission, Routing};
        let mut tab = PanelTab::Tree;
        let mut management = None;
        self.selected_agent_id = None;
        self.hovered_agent_id = None;
        self.context_menu = None;
        self.tree_pan = (0.0, 0.0);
        self.tree_zoom = 1.0;
        self.tree_camera_custom = false;
        match view_stem {
            "101-focused" => {
                self.density = DensityMode::Guided;
            }
            "102-veteran" | "122-command-center-4k" => {
                self.density = DensityMode::Dense;
                self.hovered_agent_id = Some(AGENT_MAP_VIEW.to_owned());
            }
            "201-portrait" => {
                self.density = DensityMode::Dense;
            }
            "103-grid" => tab = PanelTab::Grid,
            "104-plan" => {
                tab = PanelTab::Plan;
                self.plan_sub_view = PlanSubView::Canvas;
            }
            "105-pools" => management = Some(Routing(RoutingTab::Pools)),
            "106-matrix" => management = Some(Routing(RoutingTab::Matrix)),
            "108-prs" => {
                tab = PanelTab::Prs;
                self.selected_pr_id = PR_248.to_owned();
                self.pr_sub_tab = PrSubTab::Overview;
            }
            "109-needs-you" | "113-inbox" => tab = PanelTab::NeedsYou,
            "110-resources" => {
                tab = PanelTab::Details;
                self.active_details = DetailsSubView::Resources;
            }
            "111-ownership" => {
                tab = PanelTab::Details;
                self.active_details = DetailsSubView::Ownership;
            }
            "112-contracts" => {
                tab = PanelTab::Details;
                self.active_details = DetailsSubView::Contracts;
            }
            "114-landing" => {
                tab = PanelTab::Plan;
                self.plan_sub_view = PlanSubView::LandLane;
            }
            "115-change" => {
                tab = PanelTab::Prs;
                self.selected_pr_id = PR_248.to_owned();
                self.pr_sub_tab = PrSubTab::Changes;
                self.pr_diff_open = true;
            }
            "116-mcp" => management = Some(Routing(RoutingTab::Mcp)),
            "117-machines" => management = Some(Environments(EnvTab::Machines)),
            "118-launch" => management = Some(NewMission),
            "123-findings" => {
                tab = PanelTab::Plan;
                self.plan_sub_view = PlanSubView::Findings;
            }
            "124-registry" => management = Some(Routing(RoutingTab::Registry)),
            "125-route-picker" => {
                self.selected_agent_id = Some(AGENT_MAP_VIEW.to_owned());
                self.route_picker_open = true;
            }
            "126-role-routing" => management = Some(Routing(RoutingTab::Roles)),
            "127-connect" => management = Some(Environments(EnvTab::Connect)),
            "128-usage" => management = Some(Routing(RoutingTab::Usage)),
            "129-command-palette" => self.command_palette_open = true,
            "130-agent-menu" => {
                self.density = DensityMode::Dense;
                self.selected_agent_id = Some(AGENT_MAP_VIEW.to_owned());
                self.hovered_agent_id = Some(AGENT_MAP_VIEW.to_owned());
                self.context_menu = Some(ContextMenuState {
                    agent_id: AGENT_MAP_VIEW.to_owned(),
                    position: (832.0, 468.0),
                });
            }
            _ => {}
        }
        self.previous_tab = PanelTab::Tree;
        self.active_tab = tab;
        self.active_management = management;
        Ok(())
    }
}

fn coordinator_thread_id_in_snapshot(snapshot: &StoreSnapshot, mission_id: &str) -> Option<String> {
    let root = &snapshot.missions.get(mission_id)?.root_id;
    snapshot.agents.get(root).map(|a| a.thread_id.clone())
}

fn append_quote_text(existing: &str, quote: &str) -> String {
    if existing.trim().is_empty() {
        quote.to_owned()
    } else {
        format!("{} {quote}", existing.trim_end())
    }
}

fn apply_quote_for_mission(
    store: &AkortStore,
    snapshot: &StoreSnapshot,
    active_mission_id: &str,
    composer_draft: &mut String,
    mission_id: &str,
    quote: &str,
) {
    let is_active = mission_id == active_mission_id;
    let coord_thread = coordinator_thread_id_in_snapshot(snapshot, mission_id);
    let store_draft = if is_active {
        None
    } else {
        coord_thread
            .as_deref()
            .and_then(|t| store.snapshot().drafts.get(t).cloned())
    };
    let existing = if is_active {
        composer_draft.as_str()
    } else {
        store_draft.as_deref().unwrap_or("")
    };
    let next = append_quote_text(existing, quote);
    if let Some(thread) = coord_thread {
        store.set_draft(&thread, &next);
    }
    if is_active {
        *composer_draft = next;
    }
}

/// Store is live and the environment-wide interest has applied its snapshot.
pub fn settled(snapshot: &StoreSnapshot) -> bool {
    snapshot.connection == akort_client::ConnectionState::Live
        && interest_live(snapshot, "environment")
}

fn interest_live(snapshot: &StoreSnapshot, interest_id: &str) -> bool {
    interest_live_at_least(snapshot, interest_id, 0)
}

fn interest_live_at_least(snapshot: &StoreSnapshot, interest_id: &str, min_gen: u64) -> bool {
    snapshot.interest(interest_id).is_some_and(|i| {
        i.generation >= min_gen
            && i.phase == akort_client::InterestPhase::Live
            && i.applied_cursor.is_some()
    })
}

fn open_mission_tree_interest(store: &AkortStore, mission_id: &str, root_id: &str) {
    use akort_client::{Collection, InterestSpec};
    store.open_interest(InterestSpec {
        interest_id: "tree".to_owned(),
        collection: Collection::Agents,
        target: v1::Target {
            mission_id: Some(mission_id.to_owned()),
            entity_id: Some(root_id.to_owned()),
            ..Default::default()
        },
        filter: String::new(),
        page_size: 200,
    });
}

fn open_coordinator_thread_interests(store: &AkortStore, thread_id: &str) {
    use akort_client::{Collection, InterestSpec};
    for (interest_id, collection) in [
        ("coordinator-queue", Collection::Queue),
        ("coordinator-transcript", Collection::Transcript),
    ] {
        store.open_interest(InterestSpec {
            interest_id: interest_id.to_owned(),
            collection,
            target: v1::Target {
                thread_id: Some(thread_id.to_owned()),
                ..Default::default()
            },
            filter: String::new(),
            page_size: 200,
        });
    }
}

/// Opens fresh `tree`, `coordinator-queue` and `coordinator-transcript` interests for `mission_id` and waits until live.
pub async fn sync_mission_interests(
    store: &AkortStore,
    mission_id: &str,
) -> Result<(), akort_client::ClientError> {
    let snapshot = store.snapshot();
    let Some(mission) = snapshot.missions.get(mission_id).cloned() else {
        return Ok(());
    };
    open_mission_tree_interest(store, mission_id, &mission.root_id);
    let tree_gen = store
        .snapshot()
        .interest("tree")
        .map_or(0, |i| i.generation);
    let root_id = mission.root_id.clone();
    let snapshot = store
        .wait_for(move |s| {
            interest_live_at_least(s, "tree", tree_gen) && s.agents.contains_key(&root_id)
        })
        .await?;
    let Some(thread_id) = snapshot
        .agents
        .get(&mission.root_id)
        .map(|a| a.thread_id.clone())
    else {
        return Ok(());
    };
    open_coordinator_thread_interests(store, &thread_id);
    let snap = store.snapshot();
    let q_gen = snap
        .interest("coordinator-queue")
        .map_or(0, |i| i.generation);
    let t_gen = snap
        .interest("coordinator-transcript")
        .map_or(0, |i| i.generation);
    store
        .wait_for(move |s| {
            interest_live_at_least(s, "coordinator-queue", q_gen)
                && interest_live_at_least(s, "coordinator-transcript", t_gen)
        })
        .await?;
    Ok(())
}

/// Starts the store and opens the main window's interests in dependency order: environment, the
/// mission tree, then the Coordinator queue and transcript. Returns the active mission ID (empty when none).
pub async fn bootstrap_store(store: &AkortStore) -> Result<String, akort_client::ClientError> {
    store.open_environment_interest();
    store.start();
    let snapshot = store.wait_for(settled).await?;
    let Some(mission) = snapshot
        .missions
        .get(MISSION_LIVE)
        .or_else(|| snapshot.missions.values().next())
        .cloned()
    else {
        return Ok(String::new());
    };
    let mission_id = mission
        .r#ref
        .as_ref()
        .map_or(String::new(), |r| r.id.clone());
    sync_mission_interests(store, &mission_id).await?;
    Ok(mission_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(mission_id: &str, surface: PopoutSurface, target_id: &str) -> WindowKey {
        WindowKey {
            mission_id: mission_id.to_owned(),
            surface,
            target_id: target_id.to_owned(),
        }
    }

    #[test]
    fn interest_suffix_is_stable_sanitized_and_unique_per_key() {
        let tree = key(
            "mission-live-courier",
            PopoutSurface::Tree,
            "mission-live-courier",
        );
        assert_eq!(
            tree.interest_suffix(),
            "mission-live-courier-tree-mission-live-courier"
        );
        let agent = key(
            "mission-live-courier",
            PopoutSurface::Agent,
            "agent/Map view",
        );
        assert_eq!(
            agent.interest_suffix(),
            "mission-live-courier-agent-agent-map-view"
        );
        assert_ne!(
            tree.interest_suffix(),
            key("mission-search", PopoutSurface::Tree, "mission-search").interest_suffix()
        );
    }

    #[tokio::test]
    async fn coordinator_thread_and_quote_target_detached_mission_after_switch() {
        use akort_client::shadow::atlas::{ENV_LOCAL, MISSION_SEARCH};
        use akort_client::{BackendMode, Collection, DeviceScope, InterestSpec, connect};

        let connected = connect(BackendMode::Shadow)
            .await
            .expect("shadow backend connects");
        let store = AkortStore::new(
            connected.client,
            DeviceScope {
                environment_id: ENV_LOCAL.to_owned(),
                principal_id: "owner-test".to_owned(),
                device_id: "device-session-test".to_owned(),
            },
        );
        let live_mission = bootstrap_store(&store).await.expect("store bootstraps");
        assert_eq!(live_mission, MISSION_LIVE);

        let live_root = store
            .snapshot()
            .missions
            .get(MISSION_LIVE)
            .expect("live mission present")
            .root_id
            .clone();
        store.open_interest(InterestSpec {
            interest_id: "popout-live-prs-tree".to_owned(),
            collection: Collection::Agents,
            target: v1::Target {
                mission_id: Some(MISSION_LIVE.to_owned()),
                entity_id: Some(live_root),
                ..Default::default()
            },
            filter: String::new(),
            page_size: 200,
        });

        sync_mission_interests(&store, MISSION_SEARCH)
            .await
            .expect("switch to search mission");
        let snapshot = store.snapshot();

        let live_thread = coordinator_thread_id_in_snapshot(&snapshot, MISSION_LIVE)
            .expect("detached live mission resolves its coordinator thread");
        let search_thread = coordinator_thread_id_in_snapshot(&snapshot, MISSION_SEARCH)
            .expect("active search mission resolves its coordinator thread");
        assert_ne!(live_thread, search_thread);

        let mut composer_draft = "search draft".to_owned();
        apply_quote_for_mission(
            &store,
            &snapshot,
            MISSION_SEARCH,
            &mut composer_draft,
            MISSION_LIVE,
            "[quote a]",
        );
        assert_eq!(composer_draft, "search draft");
        assert_eq!(
            store
                .snapshot()
                .drafts
                .get(&live_thread)
                .map(String::as_str),
            Some("[quote a]")
        );

        apply_quote_for_mission(
            &store,
            &snapshot,
            MISSION_SEARCH,
            &mut composer_draft,
            MISSION_LIVE,
            "[quote b]",
        );
        assert_eq!(composer_draft, "search draft");
        assert_eq!(
            store
                .snapshot()
                .drafts
                .get(&live_thread)
                .map(String::as_str),
            Some("[quote a] [quote b]")
        );

        apply_quote_for_mission(
            &store,
            &snapshot,
            MISSION_SEARCH,
            &mut composer_draft,
            MISSION_SEARCH,
            "[quote c]",
        );
        assert_eq!(composer_draft, "search draft [quote c]");
        assert_eq!(
            store
                .snapshot()
                .drafts
                .get(&search_thread)
                .map(String::as_str),
            Some("search draft [quote c]")
        );
    }
}
