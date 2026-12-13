import {
  ALL_ATLAS_AGENTS,
  ATLAS_FOLDED_AGENTS,
  ATLAS_VISIBLE_AGENTS,
  CAPABILITY_ROWS,
  INITIAL_FALLBACK_POLICY,
  ROUTING_STEPS,
  type AgentState,
  type CapabilityKey,
  type CapabilityRow,
  type ExampleAgent,
  type FailbackPolicy,
  type FallbackEntry,
  type FallbackPolicy,
  type ReconnectOverlay,
} from "./atlas";

export type MatrixFilter = "all" | "connected" | "custom_acp" | "local_v1";

export type RoutingTab = "pools" | "policy";

export interface SelectedCapabilityCell {
  rowId: string;
  key: CapabilityKey;
}

export interface ExampleState {
  selectedAgentId: string;
  hoveredAgentId: string | null;
  foldedExpanded: boolean;
  foldedPagesLoaded: number;
  treeViewMode: "canvas" | "outline";
  treeZoom: number;
  outageOverlayActive: boolean;

  matrixFilter: MatrixFilter;
  matrixQuery: string;
  matrixPagesLoaded: number;
  selectedCell: SelectedCapabilityCell;

  routingTab: RoutingTab;
  routingStepIndex: number;
  offlineScene: boolean;
  burst429Active: boolean;
  appliedPolicy: FallbackPolicy;
  draftPolicy: FallbackPolicy;
  policyError: string | null;
  policyConflictRevision: number | null;
  activeChainRouteLabel: string;
  failbackTurnApplied: boolean;
  manualSwitchConfirmed: boolean;
  pausedLeadIds: readonly string[];
  resumeReceiptNote: string | null;
}

export type ExampleAction =
  | { type: "reset" }
  | { type: "select_agent"; agentId: string }
  | { type: "hover_agent"; agentId: string | null }
  | { type: "toggle_folded"; expanded: boolean }
  | { type: "load_more_folded" }
  | { type: "set_tree_view"; mode: "canvas" | "outline" }
  | { type: "set_tree_zoom"; zoom: number }
  | { type: "toggle_outage_overlay" }
  | { type: "set_matrix_filter"; filter: MatrixFilter }
  | { type: "set_matrix_query"; query: string }
  | { type: "clear_matrix_filters" }
  | { type: "load_more_matrix" }
  | { type: "select_matrix_cell"; rowId: string; key: CapabilityKey }
  | { type: "set_routing_tab"; tab: RoutingTab }
  | { type: "step_routing"; delta: -1 | 1 }
  | { type: "set_routing_step"; index: number }
  | { type: "toggle_offline_scene" }
  | { type: "toggle_burst_429" }
  | { type: "set_failback_policy"; policy: FailbackPolicy }
  | { type: "set_trigger_outage_secs"; secs: number | null }
  | { type: "toggle_trigger_flag"; flag: "onMacroQuota" | "onModelError" | "onOfflineUseLocal" }
  | { type: "chain_add"; entry: FallbackEntry }
  | { type: "chain_remove"; entryId: string }
  | { type: "chain_move"; entryId: string; direction: -1 | 1 }
  | { type: "chain_replace"; entryId: string; replacement: FallbackEntry }
  | { type: "policy_save" }
  | { type: "policy_cancel" }
  | { type: "policy_simulate_conflict" }
  | { type: "policy_reload_after_conflict" }
  | { type: "advance_next_turn" }
  | { type: "confirm_manual_failback" }
  | { type: "resume_paused_leads" };

function clonePolicy(policy: FallbackPolicy): FallbackPolicy {
  return {
    ...policy,
    triggers: { ...policy.triggers },
    chain: policy.chain.map((entry) => ({ ...entry })),
  };
}

export function createInitialExampleState(): ExampleState {
  const initialPolicy = clonePolicy(INITIAL_FALLBACK_POLICY);
  return {
    selectedAgentId: "map-view",
    hoveredAgentId: null,
    foldedExpanded: false,
    foldedPagesLoaded: 1,
    treeViewMode: "canvas",
    treeZoom: 1,
    outageOverlayActive: false,

    matrixFilter: "all",
    matrixQuery: "",
    matrixPagesLoaded: 1,
    selectedCell: { rowId: "local-v1", key: "resume" },

    routingTab: "pools",
    routingStepIndex: 0,
    offlineScene: false,
    burst429Active: false,
    appliedPolicy: initialPolicy,
    draftPolicy: clonePolicy(initialPolicy),
    policyError: null,
    policyConflictRevision: null,
    activeChainRouteLabel: "Claude Opus [Team]",
    failbackTurnApplied: false,
    manualSwitchConfirmed: false,
    pausedLeadIds: ["location-stream", "client"],
    resumeReceiptNote: null,
  };
}

export function canOverlayReconnect(state: AgentState): boolean {
  return state === "running" || state === "waiting" || state === "queued";
}

export function getAgentReconnectOverlay(
  agent: ExampleAgent,
  state: ExampleState,
): ReconnectOverlay | null {
  const step = ROUTING_STEPS[state.routingStepIndex]!;
  const overlayFromStep =
    !state.offlineScene && (step.id === "probe_failing" || step.id === "threshold_reached")
      ? step.overlay
      : null;

  if (!state.outageOverlayActive && !overlayFromStep) {
    return null;
  }

  if (!canOverlayReconnect(agent.state)) {
    return null;
  }

  if (overlayFromStep) {
    return overlayFromStep;
  }

  return {
    kind: "reconnecting",
    attempt: 2,
    lastOkSecsAgo: 18,
    retryInSecs: 12,
  };
}

export function getAgentById(id: string): ExampleAgent {
  return (
    ALL_ATLAS_AGENTS.find((a) => a.id === id) ??
    ATLAS_VISIBLE_AGENTS[0]!
  );
}

export function getStateCounts(): Record<AgentState, number> {
  const counts: Record<AgentState, number> = {
    running: 0,
    waiting: 0,
    needs_you: 0,
    queued: 0,
    done: 0,
    failed: 0,
    stopped: 0,
  };
  for (const agent of ALL_ATLAS_AGENTS) {
    counts[agent.state] += 1;
  }
  return counts;
}

export function filterCapabilityRows(
  rows: readonly CapabilityRow[],
  filter: MatrixFilter,
  query: string,
): readonly CapabilityRow[] {
  const trimmed = query.trim().toLowerCase();
  return rows.filter((row) => {
    if (filter === "connected" && row.connection !== "connected") return false;
    if (filter === "custom_acp" && !row.isCustomAcp) return false;
    if (filter === "local_v1" && !row.isLocalV1) return false;
    if (trimmed.length > 0) {
      const hay = `${row.label} ${row.subtitle} ${row.connectionLabel}`.toLowerCase();
      if (!hay.includes(trimmed)) return false;
    }
    return true;
  });
}

export function validateFallbackPolicy(policy: FallbackPolicy): string | null {
  if (policy.chain.length === 0) {
    return "Fallback chain requires at least one route.";
  }
  const seen = new Set<string>();
  for (const entry of policy.chain) {
    if (!entry.harness.trim() || !entry.model.trim() || !entry.pool.trim()) {
      return "Every fallback entry must specify harness, model, and pool.";
    }
    const key = `${entry.harness}::${entry.model}::${entry.pool}`;
    if (seen.has(key)) {
      return `Duplicate route in chain: ${entry.harness} ${entry.model} [${entry.pool}].`;
    }
    seen.add(key);
  }
  if (
    policy.triggers.onProviderOutageAfterSecs !== null &&
    (!Number.isFinite(policy.triggers.onProviderOutageAfterSecs) ||
      policy.triggers.onProviderOutageAfterSecs <= 0)
  ) {
    return "Outage threshold must be a positive number of seconds, or disabled.";
  }
  return null;
}

export function getEffectiveRouteForStep(state: ExampleState): string {
  const primary = state.appliedPolicy.chain[0];
  const secondary = state.appliedPolicy.chain[1];
  const localEntry = state.appliedPolicy.chain.find((e) => e.isLocal);
  const primaryLabel = primary ? `${primary.harness} ${primary.model} [${primary.pool}]` : "Unconfigured";
  const secondaryLabel = secondary
    ? `${secondary.harness} ${secondary.model} [${secondary.pool}]`
    : primaryLabel;

  if (state.offlineScene) {
    if (state.appliedPolicy.triggers.onOfflineUseLocal && localEntry) {
      return `${localEntry.harness} · ${localEntry.model} [${localEntry.pool}]`;
    }
    return "Queued · offline local opt-in disabled (no eligible route)";
  }

  const step = ROUTING_STEPS[state.routingStepIndex]!;
  if (step.id === "healthy" || step.id === "probe_failing") {
    return primaryLabel;
  }

  if (state.appliedPolicy.triggers.onProviderOutageAfterSecs === null) {
    return `${primaryLabel} (held · outage trigger disabled)`;
  }

  if (step.id === "threshold_reached" || step.id === "alternate_route") {
    return secondaryLabel;
  }

  if (state.appliedPolicy.failback === "NewAgentsImmediately") {
    return `${primaryLabel} (new launches) · active pin stays ${secondaryLabel}`;
  }
  if (state.appliedPolicy.failback === "NextTurn") {
    return state.failbackTurnApplied
      ? `${primaryLabel} (switched at turn boundary)`
      : `${secondaryLabel} (waiting for Next turn boundary)`;
  }
  return state.manualSwitchConfirmed
    ? `${primaryLabel} (switched manually)`
    : `${secondaryLabel} (Manual failback awaiting confirmation)`;
}

export function reduceExampleState(
  state: ExampleState,
  action: ExampleAction,
): ExampleState {
  switch (action.type) {
    case "reset":
      return createInitialExampleState();

    case "select_agent":
      return { ...state, selectedAgentId: action.agentId };

    case "hover_agent":
      return { ...state, hoveredAgentId: action.agentId };

    case "toggle_folded": {
      if (!action.expanded) {
        const isSelectedFolded = ATLAS_FOLDED_AGENTS.some(
          (a) => a.id === state.selectedAgentId,
        );
        return {
          ...state,
          foldedExpanded: false,
          foldedPagesLoaded: 1,
          selectedAgentId: isSelectedFolded ? "coordinator" : state.selectedAgentId,
        };
      }
      return { ...state, foldedExpanded: true };
    }

    case "load_more_folded":
      return { ...state, foldedPagesLoaded: state.foldedPagesLoaded + 1 };

    case "set_tree_view":
      return { ...state, treeViewMode: action.mode };

    case "set_tree_zoom": {
      const clamped = Math.max(0.35, Math.min(1.4, Math.round(action.zoom * 100) / 100));
      return { ...state, treeZoom: clamped };
    }

    case "toggle_outage_overlay":
      return { ...state, outageOverlayActive: !state.outageOverlayActive };

    case "set_matrix_filter":
      return { ...state, matrixFilter: action.filter, matrixPagesLoaded: 1 };

    case "set_matrix_query":
      return { ...state, matrixQuery: action.query, matrixPagesLoaded: 1 };

    case "clear_matrix_filters":
      return {
        ...state,
        matrixFilter: "all",
        matrixQuery: "",
        matrixPagesLoaded: 1,
      };

    case "load_more_matrix":
      return { ...state, matrixPagesLoaded: state.matrixPagesLoaded + 1 };

    case "select_matrix_cell":
      return {
        ...state,
        selectedCell: { rowId: action.rowId, key: action.key },
      };

    case "set_routing_tab":
      return { ...state, routingTab: action.tab };

    case "step_routing": {
      const next = Math.max(
        0,
        Math.min(ROUTING_STEPS.length - 1, state.routingStepIndex + action.delta),
      );
      return {
        ...state,
        offlineScene: false,
        routingStepIndex: next,
        failbackTurnApplied: false,
        manualSwitchConfirmed: false,
      };
    }

    case "set_routing_step": {
      const clamped = Math.max(0, Math.min(ROUTING_STEPS.length - 1, action.index));
      return {
        ...state,
        offlineScene: false,
        routingStepIndex: clamped,
        failbackTurnApplied: false,
        manualSwitchConfirmed: false,
      };
    }

    case "toggle_offline_scene":
      return { ...state, offlineScene: !state.offlineScene };

    case "toggle_burst_429":
      return { ...state, burst429Active: !state.burst429Active };

    case "set_failback_policy":
      return {
        ...state,
        draftPolicy: { ...state.draftPolicy, failback: action.policy },
        appliedPolicy: { ...state.appliedPolicy, failback: action.policy },
        failbackTurnApplied: false,
        manualSwitchConfirmed: false,
      };

    case "set_trigger_outage_secs":
      return {
        ...state,
        draftPolicy: {
          ...state.draftPolicy,
          triggers: {
            ...state.draftPolicy.triggers,
            onProviderOutageAfterSecs: action.secs,
          },
        },
        policyError: null,
      };

    case "toggle_trigger_flag":
      return {
        ...state,
        draftPolicy: {
          ...state.draftPolicy,
          triggers: {
            ...state.draftPolicy.triggers,
            [action.flag]: !state.draftPolicy.triggers[action.flag],
          },
        },
        policyError: null,
      };

    case "chain_add": {
      const nextDraft: FallbackPolicy = {
        ...state.draftPolicy,
        chain: [...state.draftPolicy.chain, action.entry],
      };
      const error = validateFallbackPolicy(nextDraft);
      if (error) {
        return { ...state, policyError: error };
      }
      return { ...state, draftPolicy: nextDraft, policyError: null };
    }

    case "chain_remove": {
      const nextChain = state.draftPolicy.chain.filter((e) => e.id !== action.entryId);
      const nextDraft: FallbackPolicy = { ...state.draftPolicy, chain: nextChain };
      const error = validateFallbackPolicy(nextDraft);
      if (error) {
        return { ...state, policyError: error };
      }
      return { ...state, draftPolicy: nextDraft, policyError: null };
    }

    case "chain_move": {
      const idx = state.draftPolicy.chain.findIndex((e) => e.id === action.entryId);
      if (idx < 0) return state;
      const target = idx + action.direction;
      if (target < 0 || target >= state.draftPolicy.chain.length) return state;
      const nextChain = [...state.draftPolicy.chain];
      const [moved] = nextChain.splice(idx, 1);
      nextChain.splice(target, 0, moved!);
      return {
        ...state,
        draftPolicy: { ...state.draftPolicy, chain: nextChain },
        policyError: null,
      };
    }

    case "chain_replace": {
      const nextChain = state.draftPolicy.chain.map((e) =>
        e.id === action.entryId ? action.replacement : e,
      );
      const nextDraft: FallbackPolicy = { ...state.draftPolicy, chain: nextChain };
      const error = validateFallbackPolicy(nextDraft);
      if (error) {
        return { ...state, policyError: error };
      }
      return { ...state, draftPolicy: nextDraft, policyError: null };
    }

    case "policy_save": {
      const error = validateFallbackPolicy(state.draftPolicy);
      if (error) {
        return { ...state, policyError: error };
      }
      if (
        state.policyConflictRevision !== null &&
        state.draftPolicy.revision < state.policyConflictRevision
      ) {
        return {
          ...state,
          policyError: `Revision conflict: policy is now rev ${state.policyConflictRevision} on host. Reload to compare before saving.`,
        };
      }
      const nextPolicy: FallbackPolicy = {
        ...clonePolicy(state.draftPolicy),
        revision: state.appliedPolicy.revision + 1,
      };
      return {
        ...state,
        appliedPolicy: nextPolicy,
        draftPolicy: clonePolicy(nextPolicy),
        policyError: null,
        policyConflictRevision: null,
      };
    }

    case "policy_cancel":
      return {
        ...state,
        draftPolicy: clonePolicy(state.appliedPolicy),
        policyError: null,
      };

    case "policy_simulate_conflict":
      return {
        ...state,
        policyConflictRevision: state.appliedPolicy.revision + 1,
        policyError: `Revision conflict detected: remote desktop saved rev ${state.appliedPolicy.revision + 1}. Your local draft is preserved—reload to rebase.`,
      };

    case "policy_reload_after_conflict": {
      const targetRev = state.policyConflictRevision ?? state.appliedPolicy.revision;
      const rebased: FallbackPolicy = {
        ...clonePolicy(state.draftPolicy),
        revision: targetRev,
      };
      return {
        ...state,
        appliedPolicy: { ...clonePolicy(state.appliedPolicy), revision: targetRev },
        draftPolicy: rebased,
        policyConflictRevision: null,
        policyError: null,
      };
    }

    case "advance_next_turn":
      return { ...state, failbackTurnApplied: true };

    case "confirm_manual_failback":
      return { ...state, manualSwitchConfirmed: true };

    case "resume_paused_leads": {
      if (state.pausedLeadIds.length === 0) return state;
      return {
        ...state,
        pausedLeadIds: [],
        resumeReceiptNote:
          "Resumed Location stream and Client once at reconciled receipts. User-stopped Route replay stays stopped.",
      };
    }
  }
}

export function getCapabilityRow(rowId: string): CapabilityRow {
  return CAPABILITY_ROWS.find((r) => r.id === rowId) ?? CAPABILITY_ROWS[0]!;
}
