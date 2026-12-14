import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { DelegationCalculator, getHeadlineDeltaReadouts } from "./DelegationCalculator";
import {
  BASELINE_CEILINGS_K,
  computeDelegationComparison,
  DELEGATION_DEFAULTS,
  DELEGATION_LIMITS,
  DELEGATION_RATES,
  formatPercent,
  formatSignedUsd,
  formatTokens,
  formatUsd,
  type BaselineCeiling,
  type RoutingMode,
} from "./delegationMath";

describe("Empirical two-lever delegation token & cost calculator", () => {
  it("computes exact default scenario (8 agents × 25 calls, +75k, 367k extended, role-routed)", () => {
    const result = computeDelegationComparison(DELEGATION_DEFAULTS);

    expect(result.ceilingK).toBe(BASELINE_CEILINGS_K.extended367k);
    expect(result.single.totalCalls).toBe(200);
    expect(result.team.totalCalls).toBe(200);
    expect(result.team.callsPerThread).toBe(25);

    expect(result.team.peakContextK).toBeCloseTo(117, 6);
    expect(result.team.avgContextK).toBeCloseTo(81, 6);
    expect(result.team.surchargeSteps).toBe(0);
    expect(result.team.compactions).toBe(0);

    expect(result.single.compactions).toBe(1);
    expect(result.compactionsAvoided).toBe(1);
    expect(result.single.exceedsLongContextCliff).toBe(true);
    expect(result.single.surchargeSteps).toBeGreaterThan(0);
    expect(result.single.outputTokens).toBe(DELEGATION_RATES.summaryOutputK * 1_000);

    expect(result.decomposition.routingSavingsUsd).toBeGreaterThan(0);
    expect(result.decomposition.contextWindowDeltaUsd).toBeGreaterThan(0);
    expect(result.decomposition.coordOverheadUsd).toBeGreaterThan(0);
    expect(result.decomposition.netSavingsUsd).toBeGreaterThan(0);
    expect(result.teamCostsMore).toBe(false);

    const recomposed =
      result.decomposition.contextWindowDeltaUsd +
      result.decomposition.routingSavingsUsd -
      result.decomposition.coordOverheadUsd;
    expect(recomposed).toBe(result.decomposition.netSavingsUsd);

    const headlines = getHeadlineDeltaReadouts(result);
    expect(headlines.cost.direction).toBe("lower");
    expect(headlines.cost.label).toContain("saved");
    expect(headlines.compactionsAvoided).toBe(1);
  });

  it("pins exact integer-scaled boundary fixtures with zero float threshold drift", () => {
    // 2 × 13 calls, +150k, 195k ceiling: step 14 hits 195k exactly (no compaction), step 15 crosses -> 1 compaction.
    const exact195 = computeDelegationComparison({
      scopedAgents: 2,
      callsPerAgent: 13,
      growthPerAgentK: 150,
      baselineCeiling: "compact200k",
      routingMode: "sameModel",
    });
    expect(exact195.single.peakContextK).toBe(195);
    expect(exact195.single.surchargeSteps).toBe(0);
    expect(exact195.single.compactions).toBe(1);
    expect(exact195.compactionsAvoided).toBe(1);

    // 3 × 15 calls, +115k, 367k ceiling: step 43 hits 367k exactly -> 22 surcharged work calls (steps 22..43).
    const exact367 = computeDelegationComparison({
      scopedAgents: 3,
      callsPerAgent: 15,
      growthPerAgentK: 115,
      baselineCeiling: "extended367k",
      routingMode: "sameModel",
    });
    expect(exact367.single.peakContextK).toBe(367);
    expect(exact367.single.surchargeSteps).toBe(22);
    expect(exact367.single.compactions).toBe(1);
    expect(exact367.compactionsAvoided).toBe(1);
    expect(exact367.single.cachedReadTokens).toBeCloseTo(134_275_000 / 15, 6);
    expect(exact367.single.cacheWriteTokens).toBeCloseTo(6_280_000 / 15, 6);
    expect(exact367.single.compactionSummaryCostUsd).toBeCloseTo(0.2698, 9);
    expect(exact367.single.estimatedCostUsd).toBe(6.8857);

    // 2 × 10 calls, +30k, compact200k, sameModel: strict === additive decomposition identity.
    const smallNegative = computeDelegationComparison({
      scopedAgents: 2,
      callsPerAgent: 10,
      growthPerAgentK: 30,
      baselineCeiling: "compact200k",
      routingMode: "sameModel",
    });
    const recomposed =
      smallNegative.decomposition.contextWindowDeltaUsd +
      smallNegative.decomposition.routingSavingsUsd -
      smallNegative.decomposition.coordOverheadUsd;
    expect(recomposed).toBe(smallNegative.decomposition.netSavingsUsd);
    expect(smallNegative.teamCostsMore).toBe(true);
    expect(smallNegative.decomposition.netSavingsUsd).toBeLessThan(0);
  });

  it("honestly shows negative net savings on compact200k + sameModel without mislabeling as savings", () => {
    const smallBurst = computeDelegationComparison({
      scopedAgents: 2,
      callsPerAgent: 10,
      growthPerAgentK: 30,
      baselineCeiling: "compact200k",
      routingMode: "sameModel",
    });

    expect(smallBurst.teamCostsMore).toBe(true);
    expect(smallBurst.decomposition.routingSavingsUsd).toBe(0);
    expect(smallBurst.decomposition.netSavingsUsd).toBeLessThan(0);
    expect(smallBurst.decomposition.netSavingsPct).toBeLessThan(0);
    expect(smallBurst.single.surchargeSteps).toBe(0);

    const smallHeadline = getHeadlineDeltaReadouts(smallBurst);
    expect(smallHeadline.cost.direction).toBe("higher");
    expect(smallHeadline.cost.percentText).not.toMatch(/^-/);
    expect(smallHeadline.cost.label).toContain("higher total cost");
    expect(smallHeadline.cost.label).not.toMatch(/saved|lower total cost/i);

    const heavyGrowth = computeDelegationComparison({
      scopedAgents: 8,
      callsPerAgent: 25,
      growthPerAgentK: 150,
      baselineCeiling: "compact200k",
      routingMode: "sameModel",
    });

    expect(heavyGrowth.teamCostsMore).toBe(true);
    expect(heavyGrowth.decomposition.netSavingsUsd).toBeLessThan(0);
    expect(heavyGrowth.single.compactions).toBe(8);
    expect(heavyGrowth.compactionsAvoided).toBe(8);
    expect(heavyGrowth.single.surchargeSteps).toBe(0);
    expect(getHeadlineDeltaReadouts(heavyGrowth).cost.direction).toBe("higher");
  });

  it("flips positive under roleRouted even at compact200k and scales up on extended367k and window1m", () => {
    const compactRouted = computeDelegationComparison({
      ...DELEGATION_DEFAULTS,
      baselineCeiling: "compact200k",
      routingMode: "roleRouted",
    });
    const extendedSame = computeDelegationComparison({
      ...DELEGATION_DEFAULTS,
      baselineCeiling: "extended367k",
      routingMode: "sameModel",
    });
    const window1mSame = computeDelegationComparison({
      ...DELEGATION_DEFAULTS,
      baselineCeiling: "window1m",
      routingMode: "sameModel",
    });
    const window1mRouted = computeDelegationComparison({
      ...DELEGATION_DEFAULTS,
      baselineCeiling: "window1m",
      routingMode: "roleRouted",
    });

    expect(compactRouted.teamCostsMore).toBe(false);
    expect(compactRouted.decomposition.routingSavingsUsd).toBeGreaterThan(0);
    expect(compactRouted.decomposition.netSavingsPct).toBeGreaterThan(50);
    expect(compactRouted.compactionsAvoided).toBeGreaterThan(0);

    expect(extendedSame.teamCostsMore).toBe(false);
    expect(extendedSame.decomposition.routingSavingsUsd).toBe(0);
    expect(extendedSame.decomposition.netSavingsUsd).toBeGreaterThan(0);

    expect(window1mSame.decomposition.netSavingsUsd).toBeGreaterThan(
      extendedSame.decomposition.netSavingsUsd,
    );
    expect(window1mRouted.decomposition.netSavingsUsd).toBeGreaterThan(
      window1mSame.decomposition.netSavingsUsd,
    );
  });

  it("clamps out-of-range inputs cleanly", () => {
    const low = computeDelegationComparison({
      scopedAgents: 0,
      callsPerAgent: 1,
      growthPerAgentK: 5,
      baselineCeiling: "compact200k",
      routingMode: "sameModel",
    });
    expect(low.input).toEqual({
      scopedAgents: DELEGATION_LIMITS.scopedAgents.min,
      callsPerAgent: DELEGATION_LIMITS.callsPerAgent.min,
      growthPerAgentK: DELEGATION_LIMITS.growthPerAgentK.min,
      baselineCeiling: "compact200k",
      routingMode: "sameModel",
    });

    const high = computeDelegationComparison({
      scopedAgents: 99,
      callsPerAgent: 500,
      growthPerAgentK: 500,
      baselineCeiling: "window1m",
      routingMode: "roleRouted",
    });
    expect(high.input).toEqual({
      scopedAgents: DELEGATION_LIMITS.scopedAgents.max,
      callsPerAgent: DELEGATION_LIMITS.callsPerAgent.max,
      growthPerAgentK: DELEGATION_LIMITS.growthPerAgentK.max,
      baselineCeiling: "window1m",
      routingMode: "roleRouted",
    });
  });

  it("preserves strict === additive decomposition and dimensional invariants across parameter combinations", () => {
    const ceilings: BaselineCeiling[] = ["compact200k", "extended367k", "window1m"];
    const routings: RoutingMode[] = ["sameModel", "roleRouted"];
    const agentsGrid = [2, 4, 8, 16, 24];
    const callsGrid = [10, 25, 40, 60];
    const growthGrid = [30, 75, 120, 150];

    let negativeCompactSameCount = 0;

    for (const baselineCeiling of ceilings) {
      for (const routingMode of routings) {
        for (const scopedAgents of agentsGrid) {
          for (const callsPerAgent of callsGrid) {
            for (const growthPerAgentK of growthGrid) {
              const result = computeDelegationComparison({
                scopedAgents,
                callsPerAgent,
                growthPerAgentK,
                baselineCeiling,
                routingMode,
              });

              const { decomposition, single, team } = result;
              const recomposed =
                decomposition.contextWindowDeltaUsd +
                decomposition.routingSavingsUsd -
                decomposition.coordOverheadUsd;

              expect(recomposed).toBe(decomposition.netSavingsUsd);
              expect(decomposition.netSavingsUsd).toBeCloseTo(
                single.estimatedCostUsd - team.estimatedCostUsd,
                9,
              );
              expect(decomposition.coordOverheadUsd).toBeGreaterThan(0);

              if (routingMode === "sameModel") {
                expect(decomposition.routingSavingsUsd).toBe(0);
              } else {
                expect(decomposition.routingSavingsUsd).toBeGreaterThan(0);
              }

              expect(single.cachedReadTokens + single.cacheWriteTokens).toBeCloseTo(
                single.totalInputTokens,
                4,
              );
              expect(team.cachedReadTokens + team.cacheWriteTokens).toBeCloseTo(
                team.totalInputTokens,
                4,
              );
              expect(single.effectiveCacheHitRate).toBeGreaterThanOrEqual(0);
              expect(single.effectiveCacheHitRate).toBeLessThanOrEqual(1);
              expect(team.effectiveCacheHitRate).toBeGreaterThanOrEqual(0);
              expect(team.effectiveCacheHitRate).toBeLessThanOrEqual(1);
              expect(result.compactionsAvoided).toBe(Math.max(0, single.compactions - team.compactions));

              const expectedHigher = team.estimatedCostUsd > single.estimatedCostUsd;
              expect(result.teamCostsMore).toBe(expectedHigher);

              const headlines = getHeadlineDeltaReadouts(result);
              if (expectedHigher) {
                if (baselineCeiling === "compact200k" && routingMode === "sameModel") {
                  negativeCompactSameCount += 1;
                }
                expect(headlines.cost.direction).toBe("higher");
                expect(headlines.cost.percentText).not.toMatch(/^-/);
                expect(headlines.cost.label).toContain("higher total cost");
                expect(headlines.cost.label).not.toMatch(/saved|lower total cost/i);
              } else if (result.costDeltaUsd > 0) {
                expect(headlines.cost.direction).toBe("lower");
                expect(headlines.cost.label).toContain("saved");
              } else {
                expect(headlines.cost.direction).toBe("same");
              }
            }
          }
        }
      }
    }

    expect(negativeCompactSameCount).toBeGreaterThan(0);
  });

  it("renders honest negative-state copy, aria-pressed toggles, and slider/card consistency via SSR", () => {
    const defaultHtml = renderToStaticMarkup(createElement(DelegationCalculator));
    expect(defaultHtml).toContain("Tier-rate routing delta");
    expect(defaultHtml).not.toContain("Directly observed");
    expect(defaultHtml).toContain("prompt prefix, cache-write, and compaction-summary costs");
    expect(defaultHtml).toContain("45k base → peak 117k (avg 81k)");
    expect(defaultHtml).toContain("peak 117k (avg 81k)");
    expect(defaultHtml).toContain("Net estimated savings");
    expect(defaultHtml).toContain('aria-pressed="true">367k extended</button>');
    expect(defaultHtml).toContain('aria-pressed="true">Role-routed</button>');

    const negativeHtml = renderToStaticMarkup(
      createElement(DelegationCalculator, {
        initialInput: {
          scopedAgents: 2,
          callsPerAgent: 10,
          growthPerAgentK: 30,
          baselineCeiling: "compact200k",
          routingMode: "sameModel",
        },
      }),
    );
    expect(negativeHtml).toContain('class="calc-saving-num">19.8%</span>');
    expect(negativeHtml).not.toContain("-19.8%</span>");
    expect(negativeHtml).toContain("higher total cost (+$0.16)");
    expect(negativeHtml).toContain("Net estimated delta");
    expect(negativeHtml).toContain("Context-window delta");
    expect(negativeHtml).not.toContain("Context-window savings");

    // 2x11, +110k, compact role-routed: displayed cents differ by $0.01 and must show rounding note.
    const roundingInput = {
      scopedAgents: 2,
      callsPerAgent: 11,
      growthPerAgentK: 110,
      baselineCeiling: "compact200k" as const,
      routingMode: "roleRouted" as const,
    };
    const roundingResult = computeDelegationComparison(roundingInput);
    expect(roundingResult.decomposition.hasCentRoundingDiff).toBe(true);
    const roundingHtml = renderToStaticMarkup(
      createElement(DelegationCalculator, { initialInput: roundingInput }),
    );
    expect(roundingHtml).toContain("Parts rounded to nearest cent (±$0.01)");

    // 2x10, +100k, compact: work steps stay <=200k while compaction summary crosses at 205k (2x tier).
    const summaryCliffInput = {
      scopedAgents: 2,
      callsPerAgent: 10,
      growthPerAgentK: 100,
      baselineCeiling: "compact200k" as const,
      routingMode: "roleRouted" as const,
    };
    const summaryCliffResult = computeDelegationComparison(summaryCliffInput);
    expect(summaryCliffResult.single.surchargeSteps).toBe(0);
    expect(summaryCliffResult.single.summarySurchargeSteps).toBe(1);
    expect(summaryCliffResult.single.exceedsLongContextCliff).toBe(true);
    const summaryCliffHtml = renderToStaticMarkup(
      createElement(DelegationCalculator, { initialInput: summaryCliffInput }),
    );
    const singleCardHtml = summaryCliffHtml.split('class="calc-mode-card calc-mode-team"')[0] ?? "";
    expect(singleCardHtml).toContain("Work ≤200k · 1 summary &gt;200k (2×)");
    expect(singleCardHtml).not.toContain("≤200k peak · 1× base");
    expect(negativeHtml).not.toContain("Net estimated savings");
    expect(negativeHtml).toContain("calc-honest-callout");
    expect(negativeHtml).toContain("At a strict 200k compaction cap on the same model");
    expect(negativeHtml).toContain('aria-pressed="true">200k compact</button>');
    expect(negativeHtml).toContain('aria-pressed="true">Same model</button>');
    expect(negativeHtml).toContain("45k base → peak 72k (avg 59k)");
    expect(negativeHtml).toContain("peak 72k (avg 59k)");
  });

  it("formats token, currency, signed currency, and percentage readouts cleanly", () => {
    expect(formatTokens(16_200_000)).toBe("16.2M");
    expect(formatTokens(81_000)).toBe("81k");
    expect(formatUsd(12.345)).toBe("$12.35");
    expect(formatUsd(-0.04)).toBe("-$0.04");
    expect(formatSignedUsd(5.39)).toBe("+$5.39");
    expect(formatSignedUsd(-0.97)).toBe("-$0.97");
    expect(formatSignedUsd(0)).toBe("$0.00");
    expect(formatPercent(65.24)).toBe("65.2%");
    expect(formatPercent(-19.8)).toBe("-19.8%");
  });
});
