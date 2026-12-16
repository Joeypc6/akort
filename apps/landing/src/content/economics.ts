import type { BaselineCeiling, RoutingMode } from "../routing/delegationMath";
import type { DelegationPresetId } from "../routing/presets";

export const ECONOMICS_COPY = {
  eyebrow: "Why delegation pays",
  headingLead: "You don't pay to write code.",
  headingMuted: "You pay to re-read context.",
  stats: [
    {
      lead: "150",
      tail: " : 1",
      text: "Input-to-output token ratio across 2,453 real coding threads. Context re-reading dominates spend.",
    },
    {
      lead: "13.6",
      tail: "%",
      text: "Total token spend burned by a single unrotated coordinator (2.72B tokens). Akort sets per-role context caps that flag a coordinator before it balloons.",
    },
    {
      lead: "2",
      tail: " rounds",
      text: "Default review budget per plan node, counted in daemon code, not prompts. Each round past the second needs an open P0/P1 finding on production code and a one-time Lead override.",
    },
  ],
  source: "Source: Dec 2026 audit, 2,453 production coding threads, 20.0B input / 134M output tokens.",
  calculator: {
    label: "Delegation savings calculator",
    scenarioLabel: "Scenario",
    presets: {
      solo: "Solo dev",
      team: "Team",
      platform: "Platform",
      refactor: "Big refactor",
    } satisfies Record<DelegationPresetId, string>,
    tierLabel: "Model tier",
    tiers: {
      sameModel: { name: "Same model", detail: "Sonnet / Opus", detailMore: "" },
      roleRouted: { name: "Role-routed", detail: "Codex / Fast", detailMore: " workers" },
    } satisfies Record<RoutingMode, { name: string; detail: string; detailMore: string }>,
    agentsLabel: "Scoped agents",
    callsLabel: "Calls per agent",
    growthLabel: "Context growth per agent",
    ceilingLabel: "1-thread context ceiling",
    ceilingChips: {
      compact200k: "195k",
      extended367k: "367k",
      window1m: "960k",
    } satisfies Record<BaselineCeiling, string>,
    resultsLabel: "Net savings per mission",
    lower: (saved: string) => `lower · ${saved} saved`,
    lowerTiny: "lower · less than $0.01 saved",
    higher: (extra: string) => `higher total cost (+${extra})`,
    higherTiny: "higher total cost (less than $0.01 more)",
    same: "no difference",
    singleBar: "1 thread",
    delegatedBar: "Delegated",
    delegatedScope: (agents: number) => `· ${agents} scoped agents`,
    barBreakdown: (workers: string, coordinator: string) =>
      `workers ${workers} · coordinator cold-start +${coordinator} (subtracted from savings)`,
    rows: {
      contextGain: "Smaller contexts, no compaction",
      contextLoss: "Context window effect",
      routed: "Routine work on fast workers",
      notRouted: "No model routing",
      coordinator: "Coordinator cold-start overhead",
      netGain: "Net saved",
      netLoss: "Net change",
    },
    roundingNote: "Parts rounded to the nearest cent (±$0.01).",
    costsMore:
      "At this size the coordinator overhead outweighs the savings. Add agents, calls or context growth, or route workers to a fast model.",
    tiles: {
      input: "Input tokens",
      peak: "Peak context",
      compactions: "Compactions",
    },
    rates: (frontier: string, worker: string, prefixK: number, read: number, write: number) =>
      `Rates per 1M tokens in / out: Sonnet-class ${frontier} · fast workers ${worker} · cache read ×${read} · cache write ×${write} · ${prefixK}k shared prefix. An estimate, not a benchmark.`,
  },
};
