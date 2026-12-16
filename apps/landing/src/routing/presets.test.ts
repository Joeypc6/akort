import { describe, expect, it } from "vitest";
import { ECONOMICS_COPY } from "../content/economics";
import {
  BASELINE_CEILINGS_K,
  computeDelegationComparison,
  DELEGATION_LIMITS,
  type DelegationInput,
} from "./delegationMath";
import { DELEGATION_PRESETS, findActivePreset } from "./presets";

const inRange = (value: number, limit: { min: number; max: number; step: number }) =>
  value >= limit.min && value <= limit.max && (value - limit.min) % limit.step === 0;

describe("delegation presets", () => {
  it("has unique ids, distinct inputs, and a label for every preset", () => {
    const ids = DELEGATION_PRESETS.map((preset) => preset.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(new Set(DELEGATION_PRESETS.map((preset) => JSON.stringify(preset.input))).size).toBe(
      ids.length,
    );
    for (const id of ids) {
      expect(ECONOMICS_COPY.calculator.presets[id].length).toBeGreaterThan(0);
    }
  });

  it.each(DELEGATION_PRESETS)("$id passes the math input ranges with finite results", (preset) => {
    const { input } = preset;
    expect(inRange(input.scopedAgents, DELEGATION_LIMITS.scopedAgents)).toBe(true);
    expect(inRange(input.callsPerAgent, DELEGATION_LIMITS.callsPerAgent)).toBe(true);
    expect(inRange(input.growthPerAgentK, DELEGATION_LIMITS.growthPerAgentK)).toBe(true);
    expect(Object.keys(BASELINE_CEILINGS_K)).toContain(input.baselineCeiling);
    expect(["sameModel", "roleRouted"]).toContain(input.routingMode);

    const result = computeDelegationComparison(input);
    expect(result.input).toEqual(input);
    for (const value of [
      result.single.estimatedCostUsd,
      result.team.estimatedCostUsd,
      result.costDeltaUsd,
      result.costDeltaPct,
      result.decomposition.netSavingsUsd,
      result.compactionsAvoided,
    ]) {
      expect(Number.isFinite(value)).toBe(true);
    }
    expect(result.single.estimatedCostUsd).toBeGreaterThan(0);
    expect(result.team.estimatedCostUsd).toBeGreaterThan(0);
  });

  it("marks a preset active only while the input matches it exactly", () => {
    for (const preset of DELEGATION_PRESETS) {
      expect(findActivePreset(preset.input)).toBe(preset.id);
    }
    const edited: DelegationInput = {
      ...DELEGATION_PRESETS[0].input,
      scopedAgents: DELEGATION_PRESETS[0].input.scopedAgents + 1,
    };
    expect(findActivePreset(edited)).toBeNull();
  });
});
