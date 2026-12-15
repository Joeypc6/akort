import type { CapabilitySupport } from "../matrix/capabilities";

export const GITHUB_URL = "https://github.com/akort-org/akort";

export const SHOWCASE_SLUGS = ["agent-tree", "plan", "routing", "connect"] as const;
export type ShowcaseSlug = (typeof SHOWCASE_SLUGS)[number];

export const COPY = {
  skipToContent: "Skip to content",
  brandHomeLabel: "Akort home",
  nav: [
    { href: "#showcase", label: "Showcase" },
    { href: "#capabilities", label: "Capabilities" },
    { href: "#roi", label: "ROI" },
    { href: "#architecture", label: "Architecture" },
    { href: "#download", label: "Download" },
  ],
  github: {
    label: "GitHub",
    ariaLabel: "Akort on GitHub",
    license: "AGPL-3.0",
    licenseAriaLabel: "Akort source on GitHub, licensed AGPL-3.0",
  },
  hero: {
    headline: "Run a team of coding agents on your own machines.",
    subcopy:
      "Akort Desktop is a native Rust and GPUI workspace for multi-agent missions: an agent tree, a plan DAG, sticky account routing and a sovereign daemon you host yourself.",
    primaryCta: "Download",
    cliLabel: "CLI launch",
    copyCli: "Copy launch",
    copied: "Copied",
    copyFailed: "Select and copy",
    copy: "Copy",
  },
  showcase: {
    label: "Akort Desktop screenshots",
    note: "Real Akort Desktop captures, rendered with demo data.",
    tabs: [
      {
        slug: "agent-tree",
        label: "Agent tree",
        caption: "Coordinator thread with four lead agents beside an inline agent chat.",
        alt: "Akort Desktop showing a coordinator thread with four lead agents beside an inline agent chat.",
      },
      {
        slug: "plan",
        label: "Plan DAG",
        caption: "Plan canvas with per-node status, a file-conflict warning and Run ready.",
        alt: "Akort Desktop plan canvas with per-node status, a file-conflict warning and a Run ready action.",
      },
      {
        slug: "routing",
        label: "Routing",
        caption:
          "Role routing: an Implementer role with a four-step fallback chain and trigger rules.",
        alt: "Akort Desktop role routing settings showing an Implementer role with a four-step fallback chain and trigger rules.",
      },
      {
        slug: "connect",
        label: "Remote connect",
        caption: "Connect a machine over Tailscale with a pairing code, or use a sync server.",
        alt: "Akort Desktop remote connect screen with a Tailscale pairing code and a sync server option.",
      },
    ] as const satisfies readonly {
      slug: ShowcaseSlug;
      label: string;
      caption: string;
      alt: string;
    }[],
  },
  capabilities: {
    heading: "Harness capabilities",
    summary:
      "Akort normalizes nine capabilities per harness. Live support depends on adapter discovery, model, account, host policy, and turn; local models require discovery and a handshake, and Custom ACP requires permission review.",
    tableLabel: "Harness capability comparison table",
    footnote:
      "Static reference. Hover a cell for the reason. This page never runs adapter discovery.",
    harness: "Harness",
    columns: [
      { key: "tools", label: "Tools" },
      { key: "mcp", label: "MCP" },
      { key: "images", label: "Images" },
      { key: "plan", label: "Plan" },
      { key: "resume", label: "Resume" },
      { key: "subagents", label: "Subagents" },
      { key: "effort", label: "Effort" },
      { key: "cost", label: "Cost" },
      { key: "low_memory", label: "Low memory" },
    ] as const,
  },
  roi: {
    heading: "Delegation ROI",
    summary:
      "Estimate what scoped agents save against one long thread, net of coordinator and cache-write overhead.",
    calculator: {
      badge: "Calculator · Empirical two-lever model",
      reset: "Reset defaults",
      title: "1-Thread vs. Delegated Team",
      summary:
        "Every tool-call round-trip re-sends the prompt prefix. Scoped agents keep each window small and let you route mechanical lanes to fast models—while paying real coordinator and cold-start cache-write overhead that we subtract below.",
      eyebrow: "Step-by-step prefix simulation · Two-lever empirical ROI model",
      agentsLabel: "Scoped Agents",
      callsPerAgentLabel: "API Calls per Agent",
      growthLabel: "Incremental Context per Agent",
      ceilingLabel: "1-Thread Compaction Ceiling",
      ceilingOptions: {
        compact200k: { label: "200k compact", note: "Conservative 195k cap" },
        extended367k: { label: "367k extended", note: "Empirical P25 cap" },
        window1m: { label: "960k 1M", note: "1M-window cap" },
      },
      routingLabel: "Model Routing",
      routingOptions: {
        sameModel: { label: "Same model", note: "Frontier ($3/$15) for all" },
        roleRouted: { label: "Role-routed", note: "Frontier coord + Mid/Fast workers" },
      },
      singleTitle: "1-Thread",
      teamTitle: "Delegated Team",
      totalInputLabel: "Total input tokens",
      estimatedCostLabel: "Estimated cost",
      compactionsLabel: "Compactions forced",
      cacheHitLabel: "Cache read share",
      costLowerLabel: (savedUsd: string) => `lower total cost (${savedUsd} saved)`,
      costHigherLabel: (extraUsd: string) => `higher total cost (+${extraUsd})`,
      costSameLabel: "same total cost ($0.00 difference)",
      compactionsAvoidedLabel: (count: number) =>
        count === 1 ? "forced compaction avoided" : "forced compactions avoided",
      decompositionHeading: "Additive cost decomposition",
      decompRoutingTitle: "Role model-routing savings",
      decompRoutingSubRouted: "Tier-rate routing delta ($3 → $1/MTok workers)",
      decompRoutingSubSame: "Disabled in same-model mode ($0.00)",
      decompContextTitle: "Context-window delta",
      decompContextSub: "Net of cold-start cache writes (45k base/agent)",
      decompCoordTitle: "Coordinator overhead",
      decompCoordSub: "−12% frontier coordination (always subtracted)",
      decompNetTitle: "Net estimated savings",
      decompNetTitleNeutral: "Net estimated delta",
      decompCentRoundingNote: "Parts rounded to nearest cent (±$0.01)",
      decompNetSubPositive: (compactions: number) =>
        compactions > 0
          ? `Context + routing − coord · ${compactions} ${compactions === 1 ? "compaction" : "compactions"} avoided`
          : "Context + routing − coordinator overhead",
      decompNetSubNegative: (compactions: number) =>
        compactions > 0
          ? `Team costs more in raw $ · ${compactions} ${compactions === 1 ? "compaction" : "compactions"} avoided`
          : "Team costs more in raw dollars on this workload",
      honestCalloutCompactSame: (compactionsAvoided: number) =>
        compactionsAvoided > 0
          ? `At a strict 200k compaction cap on the same model, cold-start cache writes + coordinator overhead (12%) outweigh raw input savings—the win here is avoiding ${compactionsAvoided} lossy ${compactionsAvoided === 1 ? "compaction" : "compactions"} and running in parallel. Enable Role-routed workers or Extended/1M single-thread window to see where dollar savings compound.`
          : "At a strict 200k compaction cap on the same model, cold-start cache writes + coordinator overhead (12%) outweigh raw input savings—the win here is parallel execution. Enable Role-routed workers or Extended/1M single-thread window to see where dollar savings compound.",
      honestCalloutGeneral: (compactionsAvoided: number) =>
        compactionsAvoided > 0
          ? `On this same-model workload, cold-start cache writes + coordinator overhead (12%) outweigh prefix savings—the win here is avoiding ${compactionsAvoided} lossy ${compactionsAvoided === 1 ? "compaction" : "compactions"} and running in parallel. Enable Role-routed workers to see where dollar savings compound.`
          : "On this small same-model burst, cold-start cache writes + coordinator overhead (12%) outweigh prefix savings—the win here is parallel execution. Enable Role-routed workers or larger runs to see where dollar savings compound.",
      disclosure:
        "Step-by-step prefix simulation modeling prompt prefix, cache-write, and compaction-summary costs (ordinary per-turn assistant output tokens are equal across both modes and omitted). Constants: 45k shared base prefix, 12% coordinator overhead, 1.25× cache writes, 0.10× cache reads, 2× input / 1.5× output >200k cliff, 44k post-compaction cache bust; 0% assumed compaction-amnesia rework. Calibrated from 404k real production tool-call steps.",
    },
  },
  architecture: {
    heading: "Native core, your machines",
    summary:
      "A Rust workspace with a GPUI desktop client that renders at 120fps. State lives in SQLite (WAL) on the host that owns it; agents run inside bwrap and cgroup v2 sandboxes; devices pair over an end-to-end encrypted mesh.",
    sovereignNote:
      "Akort needs no hosted account or managed cloud relay. Choosing a hosted model sends that turn’s prompt and context to that model provider; local /v1 routes stay on your machine.",
    stack: [
      { term: "UI", detail: "Rust + GPUI, 120fps native rendering" },
      { term: "Storage", detail: "SQLite in WAL mode, on the owning host" },
      { term: "Sandbox", detail: "bwrap + cgroup v2 per agent" },
      { term: "Mesh", detail: "Sovereign, end-to-end encrypted (E2EE)" },
      { term: "License", detail: "AGPL-3.0" },
    ],
  },
  downloads: {
    heading: "Download",
    summary:
      "Native clients for desktop and mobile plus the local daemon CLI. Release channels are listed below with their current status.",
    cliHeading: "CLI & daemon",
    copyInstall: "Copy install",
    copyLaunch: "Copy launch",
    checksum: "SHA-256 checksum",
  },
  footer: {
    note: "Akort · Native agent orchestration · AGPL-3.0",
  },
} as const;

export const SUPPORT_LABELS: Record<CapabilitySupport, { glyph: string; label: string }> = {
  supported: { glyph: "●", label: "Supported" },
  partial: { glyph: "◐", label: "Partial" },
  unavailable: { glyph: "—", label: "Unavailable" },
  unknown: { glyph: "?", label: "Unknown" },
};
