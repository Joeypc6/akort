import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { DelegationCalculator, getHeadlineDeltaReadouts } from "./DelegationCalculator";
import {
  computeDelegationComparison,
  DELEGATION_DEFAULTS,
  type DelegationInput,
} from "./delegationMath";
import { DELEGATION_PRESETS } from "./presets";

const render = (initialInput?: DelegationInput) =>
  renderToStaticMarkup(createElement(DelegationCalculator, { initialInput }));

const negativeInput: DelegationInput = {
  scopedAgents: 2,
  callsPerAgent: 10,
  growthPerAgentK: 30,
  baselineCeiling: "compact200k",
  routingMode: "sameModel",
};

describe("DelegationCalculator markup", () => {
  it("renders the default scenario with design-v2 numbers and pressed controls", () => {
    const html = render();
    expect(html).toContain('<span class="econ-hero-num">85%</span>');
    expect(html).toContain("lower · $20.73 saved");
    expect(html).toContain("$24.39");
    expect(html).toContain("$3.67");
    expect(html).toContain("Net saved");
    expect(html).toContain("+$16.30");
    expect(html).toContain("+$5.39");
    expect(html).toContain("-$0.97");
    expect(html).toContain("41.1M → 18.1M");
    expect(html).toContain("1 → 0");
    expect(html).toContain("An estimate, not a benchmark.");
    expect(html).toContain('aria-pressed="true">Team</button>');
    expect(html).toContain('aria-pressed="true">367k</button>');
    expect(html).not.toContain("econ-callout");
    expect(html.match(/aria-pressed="true"/g)).toHaveLength(3);
  });

  it("marks exactly one scenario chip pressed for every preset", () => {
    for (const preset of DELEGATION_PRESETS) {
      const html = render(preset.input);
      expect(html.match(/class="econ-chip" aria-pressed="true"/g)).toHaveLength(2);
    }
  });

  it("says so honestly when delegation costs more", () => {
    const result = computeDelegationComparison(negativeInput);
    expect(result.teamCostsMore).toBe(true);
    const html = render(negativeInput);
    expect(html).toContain('<span class="econ-hero-num">19.8%</span>');
    expect(html).not.toContain("-19.8%");
    expect(html).toContain("higher total cost (+$0.16)");
    expect(html).toContain("Net change");
    expect(html).toContain("Context window effect");
    expect(html).toContain("econ-callout");
    expect(html).toContain("No model routing");
    expect(html).not.toContain("Net saved");
    expect(html).not.toMatch(/saved<\/span>/);
    expect(html).toContain('aria-pressed="true">195k</button>');
  });

  it("never claims +$0.00 when the delta rounds to zero", () => {
    const tiny: DelegationInput = {
      scopedAgents: 2,
      callsPerAgent: 10,
      growthPerAgentK: 145,
      baselineCeiling: "compact200k",
      routingMode: "sameModel",
    };
    const result = computeDelegationComparison(tiny);
    expect(result.teamCostsMore).toBe(true);
    expect(Math.abs(result.costDeltaUsd)).toBeLessThan(0.005);
    expect(getHeadlineDeltaReadouts(result).cost.label).toBe(
      "higher total cost (less than $0.01 more)",
    );
    expect(render(tiny)).not.toContain("+$0.00");
  });

  it("fills the delegated bar with its two segments", () => {
    for (const input of [DELEGATION_DEFAULTS, { ...negativeInput, routingMode: "roleRouted" as const }]) {
      const html = render(input);
      const grows = [...html.matchAll(/class="econ-seg is-(?:workers|coord)" style="flex-grow:([\d.e-]+)"/g)].map(
        (m) => Number(m[1]),
      );
      expect(grows).toHaveLength(2);
      expect(grows[0]! + grows[1]!).toBeCloseTo(1, 9);
    }
  });

  it("shows the rounding note exactly when displayed cents differ", () => {
    for (const preset of DELEGATION_PRESETS) {
      const expected = computeDelegationComparison(preset.input).decomposition.hasCentRoundingDiff;
      expect(render(preset.input).includes("Parts rounded")).toBe(expected);
    }
    const rounding: DelegationInput = {
      scopedAgents: 2,
      callsPerAgent: 11,
      growthPerAgentK: 110,
      baselineCeiling: "compact200k",
      routingMode: "roleRouted",
    };
    expect(computeDelegationComparison(rounding).decomposition.hasCentRoundingDiff).toBe(true);
    expect(render(rounding)).toContain("Parts rounded to the nearest cent (±$0.01).");
  });

  it("keeps implementation jargon out of the copy", () => {
    expect(render()).not.toMatch(/120fps|SQLite|WAL|bwrap|cgroup|Noise IK|GPUI/i);
  });
});
