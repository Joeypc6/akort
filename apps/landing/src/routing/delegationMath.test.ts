import { describe, expect, it } from "vitest";
import { getHeadlineDeltaReadouts } from "./DelegationCalculator";
import {
  computeDelegationComparison,
  DELEGATION_DEFAULTS,
  DELEGATION_LIMITS,
  formatPercent,
  formatTokens,
  formatUsd,
} from "./delegationMath";

describe("Delegation token & cost calculator math", () => {
  it("computes exact turn-by-turn outputs for default 60 turns / 4 agents / +10k per turn", () => {
    const result = computeDelegationComparison(DELEGATION_DEFAULTS);

    expect(result.single.turnsPerThread).toBe(60);
    expect(result.team.turnsPerThread).toBe(15);

    expect(result.single.peakContextK).toBe(300);
    expect(result.single.avgContextK).toBeCloseTo(165.5, 6);
    expect(result.single.totalInputTokens).toBe(9_930_000);
    expect(result.single.surchargeTurns).toBe(20);
    expect(result.single.exceedsLongContextCliff).toBe(true);
    expect(result.single.surchargeMultiplier).toBe(2);
    expect(result.single.compactionBusts).toBe(2);
    expect(result.single.compactionBustPenaltyUsd).toBeCloseTo(0.3888, 6);

    expect(result.team.peakContextK).toBe(160);
    expect(result.team.avgContextK).toBeCloseTo(90, 6);
    expect(result.team.totalInputTokens).toBe(5_400_000);
    expect(result.team.surchargeTurns).toBe(0);
    expect(result.team.exceedsLongContextCliff).toBe(false);
    expect(result.team.surchargeMultiplier).toBe(1);
    expect(result.team.compactionBusts).toBe(0);
    expect(result.team.compactionBustPenaltyUsd).toBe(0);

    expect(result.fewerInputTokens).toBe(4_530_000);
    expect(result.fewerInputTokensPct).toBeCloseTo(45.6193, 3);
    expect(result.single.estimatedCostUsd).toBeCloseTo(9.0045, 4);
    expect(result.team.estimatedCostUsd).toBeCloseTo(3.2724, 4);
    expect(result.costSavingsUsd).toBeCloseTo(5.7321, 4);
    expect(result.costSavingsPct).toBeCloseTo(63.6582, 3);

    expect(formatTokens(result.single.totalInputTokens)).toBe("9.9M");
    expect(formatTokens(result.team.totalInputTokens)).toBe("5.4M");
    expect(formatUsd(result.single.estimatedCostUsd)).toBe("$9.00");
    expect(formatUsd(result.team.estimatedCostUsd)).toBe("$3.27");
    expect(formatPercent(result.fewerInputTokensPct)).toBe("45.6%");
    expect(formatPercent(result.costSavingsPct)).toBe("63.7%");
  });

  it("exhibits super-linear quadratic prefix growth when doubling turns", () => {
    const turns20 = computeDelegationComparison({
      totalTurns: 20,
      scopedAgents: 4,
      tokensPerTurnK: 6,
    });
    const turns40 = computeDelegationComparison({
      totalTurns: 40,
      scopedAgents: 4,
      tokensPerTurnK: 6,
    });

    expect(turns20.single.compactionBusts).toBe(0);
    expect(turns40.single.compactionBusts).toBe(0);
    expect(turns20.single.totalInputTokens).toBe(1_540_000);
    expect(turns40.single.totalInputTokens).toBe(5_480_000);
    expect(turns40.single.totalInputTokens / turns20.single.totalInputTokens).toBeGreaterThan(3.5);

    const default20 = computeDelegationComparison({
      totalTurns: 20,
      scopedAgents: 4,
      tokensPerTurnK: 10,
    });
    const default40 = computeDelegationComparison({
      totalTurns: 40,
      scopedAgents: 4,
      tokensPerTurnK: 10,
    });
    expect(default40.single.totalInputTokens / default20.single.totalInputTokens).toBeGreaterThan(
      2.5,
    );
    expect(default40.single.compactionBusts).toBe(1);
    expect(default40.team.compactionBusts).toBe(0);
  });

  it("tracks >200k surcharge turns and >300k compaction busts dynamically for both modes", () => {
    const bothIdle = computeDelegationComparison({
      totalTurns: 20,
      scopedAgents: 4,
      tokensPerTurnK: 6,
    });
    expect(bothIdle.single.peakContextK).toBe(134);
    expect(bothIdle.single.exceedsLongContextCliff).toBe(false);
    expect(bothIdle.single.surchargeTurns).toBe(0);
    expect(bothIdle.single.compactionBusts).toBe(0);
    expect(bothIdle.team.exceedsLongContextCliff).toBe(false);
    expect(bothIdle.team.compactionBusts).toBe(0);

    const teamCliffNoBust = computeDelegationComparison({
      totalTurns: 100,
      scopedAgents: 4,
      tokensPerTurnK: 10,
    });
    expect(teamCliffNoBust.team.peakContextK).toBe(260);
    expect(teamCliffNoBust.team.exceedsLongContextCliff).toBe(true);
    expect(teamCliffNoBust.team.surchargeTurns).toBe(24);
    expect(teamCliffNoBust.team.compactionBusts).toBe(0);
    expect(teamCliffNoBust.single.compactionBusts).toBeGreaterThan(0);

    const bothBust = computeDelegationComparison({
      totalTurns: 80,
      scopedAgents: 2,
      tokensPerTurnK: 10,
    });
    expect(bothBust.single.exceedsLongContextCliff).toBe(true);
    expect(bothBust.single.compactionBusts).toBe(3);
    expect(bothBust.team.exceedsLongContextCliff).toBe(true);
    expect(bothBust.team.surchargeTurns).toBe(20);
    expect(bothBust.team.compactionBusts).toBe(2);
    expect(bothBust.team.compactionBustPenaltyUsd).toBeGreaterThan(0);
    expect(bothBust.team.estimatedCostUsd).toBeLessThan(bothBust.single.estimatedCostUsd);
  });

  it("is monotonic across turns and reduces team tokens as scoped agents increase", () => {
    let prevTurns = computeDelegationComparison({
      ...DELEGATION_DEFAULTS,
      totalTurns: DELEGATION_LIMITS.turns.min,
    });
    for (let t = DELEGATION_LIMITS.turns.min + 10; t <= DELEGATION_LIMITS.turns.max; t += 10) {
      const next = computeDelegationComparison({ ...DELEGATION_DEFAULTS, totalTurns: t });
      expect(next.single.totalInputTokens).toBeGreaterThan(prevTurns.single.totalInputTokens);
      expect(next.team.totalInputTokens).toBeGreaterThan(prevTurns.team.totalInputTokens);
      expect(next.single.estimatedCostUsd).toBeGreaterThan(prevTurns.single.estimatedCostUsd);
      expect(next.team.estimatedCostUsd).toBeGreaterThan(prevTurns.team.estimatedCostUsd);
      prevTurns = next;
    }

    let prevAgents = computeDelegationComparison({
      ...DELEGATION_DEFAULTS,
      scopedAgents: DELEGATION_LIMITS.agents.min,
    });
    for (let a = DELEGATION_LIMITS.agents.min + 1; a <= DELEGATION_LIMITS.agents.max; a += 1) {
      const next = computeDelegationComparison({ ...DELEGATION_DEFAULTS, scopedAgents: a });
      expect(next.single.totalInputTokens).toBe(prevAgents.single.totalInputTokens);
      expect(next.team.totalInputTokens).toBeLessThan(prevAgents.team.totalInputTokens);
      expect(next.team.estimatedCostUsd).toBeLessThan(prevAgents.team.estimatedCostUsd);
      expect(next.fewerInputTokensPct).toBeGreaterThan(prevAgents.fewerInputTokensPct);
      expect(next.costSavingsPct).toBeGreaterThan(prevAgents.costSavingsPct);
      prevAgents = next;
    }

    const uneven = computeDelegationComparison({
      totalTurns: 61,
      scopedAgents: 4,
      tokensPerTurnK: 10,
    });
    expect(uneven.team.turnsPerThread).toBeCloseTo(15.25, 6);
    expect(uneven.team.peakContextK).toBe(170);
  });

  it("clamps out-of-range inputs to valid bounds", () => {
    const low = computeDelegationComparison({
      totalTurns: 1,
      scopedAgents: 0,
      tokensPerTurnK: 1,
    });
    expect(low.input).toEqual({
      totalTurns: DELEGATION_LIMITS.turns.min,
      scopedAgents: DELEGATION_LIMITS.agents.min,
      tokensPerTurnK: DELEGATION_LIMITS.tokensPerTurnK.min,
    });

    const high = computeDelegationComparison({
      totalTurns: 999,
      scopedAgents: 40,
      tokensPerTurnK: 999,
    });
    expect(high.input).toEqual({
      totalTurns: DELEGATION_LIMITS.turns.max,
      scopedAgents: DELEGATION_LIMITS.agents.max,
      tokensPerTurnK: DELEGATION_LIMITS.tokensPerTurnK.max,
    });
  });

  it("reports signed higher cost for 28 turns / 2 agents / +23k per turn without mislabeling as savings", () => {
    const result = computeDelegationComparison({
      totalTurns: 28,
      scopedAgents: 2,
      tokensPerTurnK: 23,
    });

    expect(formatUsd(result.single.estimatedCostUsd)).toBe("$4.30");
    expect(formatUsd(result.team.estimatedCostUsd)).toBe("$4.34");
    expect(result.teamCostsMore).toBe(true);
    expect(result.costDeltaUsd).toBeLessThan(0);
    expect(result.costDeltaPct).toBeLessThan(0);
    expect(formatUsd(result.costDeltaUsd)).toBe("-$0.04");
    expect(formatPercent(result.costDeltaPct)).toBe("-1%");

    const headlines = getHeadlineDeltaReadouts(result);
    expect(headlines.cost.direction).toBe("higher");
    expect(headlines.cost.percentText).toBe("1%");
    expect(headlines.cost.label).toBe("higher input cost (+$0.04)");
    expect(headlines.cost.label).not.toMatch(/saved|lower input cost/i);
  });

  it("renders lower, higher, and zero-difference headline directions cleanly", () => {
    const savings = computeDelegationComparison(DELEGATION_DEFAULTS);
    expect(savings.teamCostsMore).toBe(false);
    expect(savings.costDeltaUsd).toBeGreaterThan(0);
    expect(getHeadlineDeltaReadouts(savings).cost).toEqual({
      direction: "lower",
      percentText: "63.7%",
      label: "lower input cost ($5.73 saved)",
    });

    const equal = {
      ...savings,
      team: { ...savings.team, estimatedCostUsd: savings.single.estimatedCostUsd },
      costSavingsUsd: 0,
      costSavingsPct: 0,
      costDeltaUsd: 0,
      costDeltaPct: 0,
      teamCostsMore: false,
    };
    expect(getHeadlineDeltaReadouts(equal).cost).toEqual({
      direction: "same",
      percentText: "0%",
      label: "same input cost ($0.00 difference)",
    });
  });

  it("keeps signed cost direction strictly consistent across every supported slider combination", () => {
    let higherCostCount = 0;

    for (
      let totalTurns = DELEGATION_LIMITS.turns.min;
      totalTurns <= DELEGATION_LIMITS.turns.max;
      totalTurns += DELEGATION_LIMITS.turns.step
    ) {
      for (
        let scopedAgents = DELEGATION_LIMITS.agents.min;
        scopedAgents <= DELEGATION_LIMITS.agents.max;
        scopedAgents += DELEGATION_LIMITS.agents.step
      ) {
        for (
          let tokensPerTurnK = DELEGATION_LIMITS.tokensPerTurnK.min;
          tokensPerTurnK <= DELEGATION_LIMITS.tokensPerTurnK.max;
          tokensPerTurnK += DELEGATION_LIMITS.tokensPerTurnK.step
        ) {
          const result = computeDelegationComparison({
            totalTurns,
            scopedAgents,
            tokensPerTurnK,
          });
          const expectedTeamCostsMore =
            result.team.estimatedCostUsd > result.single.estimatedCostUsd;

          expect(result.teamCostsMore).toBe(expectedTeamCostsMore);
          expect(result.costDeltaUsd).toBe(
            result.single.estimatedCostUsd - result.team.estimatedCostUsd,
          );
          expect(result.teamUsesMoreTokens).toBe(
            result.team.totalInputTokens > result.single.totalInputTokens,
          );

          const { cost } = getHeadlineDeltaReadouts(result);
          if (expectedTeamCostsMore) {
            higherCostCount += 1;
            expect(result.costDeltaUsd).toBeLessThan(0);
            expect(cost.direction).toBe("higher");
            expect(cost.label).toContain("higher input cost");
            expect(cost.label).not.toMatch(/saved|lower input cost/i);
          } else if (result.costDeltaUsd > 0) {
            expect(cost.direction).toBe("lower");
            expect(cost.label).toContain("lower input cost");
            expect(cost.label).toContain("saved");
          } else {
            expect(cost.direction).toBe("same");
            expect(cost.label).toContain("same input cost");
          }
        }
      }
    }

    expect(higherCostCount).toBe(12);
  });
});
