import { describe, expect, it } from "vitest";
import {
  ALL_ATLAS_AGENTS,
  ATLAS_MISSION,
  ATLAS_VISIBLE_AGENTS,
  AVAILABLE_ROUTE_CANDIDATES,
  CAPABILITY_ROWS,
} from "./atlas";
import {
  canOverlayReconnect,
  createInitialExampleState,
  filterCapabilityRows,
  getAgentReconnectOverlay,
  getEffectiveRouteForStep,
  getStateCounts,
  reduceExampleState,
} from "./scenario";
import { COPY } from "../content/en";

describe("Atlas scenario state machine", () => {
  it("tracks all seven states and sums to 126 unique agents", () => {
    const counts = getStateCounts();
    const total = Object.values(counts).reduce((a, b) => a + b, 0);
    expect(total).toBe(ATLAS_MISSION.totalAgents);
    expect(total).toBe(126);
    for (const count of Object.values(counts)) {
      expect(count).toBeGreaterThan(0);
    }
    const ids = new Set(ALL_ATLAS_AGENTS.map((a) => a.id));
    expect(ids.size).toBe(126);
  });

  it("overlays Reconnecting only on running, waiting, and queued without cascading failed", () => {
    let state = createInitialExampleState();
    state = reduceExampleState(state, { type: "toggle_outage_overlay" });

    for (const agent of ATLAS_VISIBLE_AGENTS) {
      const overlay = getAgentReconnectOverlay(agent, state);
      if (canOverlayReconnect(agent.state)) {
        expect(overlay?.kind).toBe("reconnecting");
      } else {
        expect(overlay).toBeNull();
      }
      expect(agent.state).not.toBe("failed");
    }
  });

  it("supports all three FailbackPolicy modes and opt-in offline local route", () => {
    let state = createInitialExampleState();
    state = reduceExampleState(state, { type: "set_routing_step", index: 4 });
    expect(getEffectiveRouteForStep(state)).toContain("new launches");

    state = reduceExampleState(state, { type: "set_failback_policy", policy: "NextTurn" });
    expect(getEffectiveRouteForStep(state)).toContain("waiting for Next turn");
    state = reduceExampleState(state, { type: "advance_next_turn" });
    expect(getEffectiveRouteForStep(state)).toContain("switched at turn boundary");

    state = reduceExampleState(state, { type: "set_failback_policy", policy: "Manual" });
    expect(getEffectiveRouteForStep(state)).toContain("awaiting confirmation");
    state = reduceExampleState(state, { type: "confirm_manual_failback" });
    expect(getEffectiveRouteForStep(state)).toContain("switched manually");

    state = reduceExampleState(state, { type: "toggle_offline_scene" });
    expect(getEffectiveRouteForStep(state)).toContain("Qwen4-35B-A3B");
  });

  it("validates chain duplicates, handles revision conflicts, resumes paused leads once, and resets cleanly", () => {
    let state = createInitialExampleState();
    state = reduceExampleState(state, {
      type: "chain_add",
      entry: AVAILABLE_ROUTE_CANDIDATES[0]!,
    });
    expect(state.policyError).toContain("Duplicate route");

    state = reduceExampleState(state, { type: "policy_simulate_conflict" });
    expect(state.policyConflictRevision).toBe(5);
    state = reduceExampleState(state, { type: "policy_reload_after_conflict" });
    expect(state.policyConflictRevision).toBeNull();

    state = reduceExampleState(state, { type: "resume_paused_leads" });
    expect(state.pausedLeadIds).toHaveLength(0);
    expect(state.resumeReceiptNote).toContain("Resumed");

    const reset = reduceExampleState(state, { type: "reset" });
    expect(reset.selectedAgentId).toBe("map-view");
    expect(reset.pausedLeadIds).toHaveLength(2);
    expect(reset.outageOverlayActive).toBe(false);
  });

  it("filters 17 capability rows accurately and includes Local /v1 and Low memory exact glyphs", () => {
    expect(CAPABILITY_ROWS).toHaveLength(17);
    expect(COPY.capabilities.columns).toHaveLength(9);
    expect(COPY.capabilities.columns.at(-1)).toEqual({ key: "low_memory", label: "Low memory" });
    expect(filterCapabilityRows(CAPABILITY_ROWS, "connected", "")).toHaveLength(7);
    expect(filterCapabilityRows(CAPABILITY_ROWS, "custom_acp", "")).toHaveLength(2);

    const local = CAPABILITY_ROWS.find((r) => r.id === "local-v1")!;
    expect(local.capabilities.tools.support).toBe("supported");
    expect(local.capabilities.mcp.support).toBe("supported");
    expect(local.capabilities.images.support).toBe("partial");
    expect(local.capabilities.plan.support).toBe("partial");
    expect(local.capabilities.resume.support).toBe("partial");
    expect(local.capabilities.subagents.support).toBe("supported");
    expect(local.capabilities.effort.support).toBe("unavailable");
    expect(local.capabilities.cost.support).toBe("partial");
    expect(local.capabilities.low_memory.support).toBe("supported");

    const byId = new Map(CAPABILITY_ROWS.map((r) => [r.id, r]));
    expect(byId.get("claude")!.capabilities.low_memory.support).toBe("unavailable");
    expect(byId.get("codex")!.capabilities.low_memory.support).toBe("supported");
    expect(byId.get("opencode")!.capabilities.low_memory.support).toBe("supported");
    expect(byId.get("antigravity")!.capabilities.low_memory.support).toBe("supported");
    expect(byId.get("ollama-v1")!.capabilities.low_memory.support).toBe("supported");
    expect(byId.get("llama-cpp-v1")!.capabilities.low_memory.support).toBe("supported");
    expect(byId.get("custom-acp-rust")!.capabilities.low_memory.support).toBe("partial");
    expect(byId.get("custom-acp-design")!.capabilities.low_memory.support).toBe("partial");
  });

  it("contains zero banned CUT words in copy", () => {
    const serialized = JSON.stringify(COPY);
    for (const banned of ["Shift+Enter", "Snooze", "Settled", "Schedules", "Unsettle"]) {
      expect(serialized).not.toContain(banned);
    }
  });
});
