import type { AgentState, CapabilitySupport } from "../demo/atlas";

export const COPY = {
  skipToContent: "Skip to content",
  brandHomeLabel: "Akort home",
  interactiveBadge: "Interactive example · Atlas",
  resetExample: "Reset example",
  nav: [
    { href: "#tree", label: "Agent tree" },
    { href: "#capabilities", label: "Capabilities" },
    { href: "#routing", label: "Routing" },
    { href: "#architecture", label: "Architecture" },
    { href: "#download", label: "Download" },
  ],
  hero: {
    headline: "One mission. Many agents.",
    subcopy:
      "Follow the work from your desktop or phone. See what’s waiting, answer a question and keep each agent on its account.",
    primaryCta: "Get Akort",
    cliLabel: "CLI launch",
    copyCli: "Copy launch",
    copied: "Copied",
    copyFailed: "Select and copy",
    disclaimer:
      "Public local example. No account, daemon, or live provider call is made from this page.",
  },
  tree: {
    heading: "Follow the left-to-right Agent Tree",
    summary:
      "Inspect a 126-agent mission without losing your place. Active branches stay readable from coordinator to leaf while completed milestones stay folded until you open them.",
    canvasLabel: "Atlas live courier tracking agent tree",
    outlineLabel: "Agent tree outline",
    viewCanvas: "Canvas",
    viewOutline: "Outline",
    fit: "Fit",
    zoomIn: "Zoom in",
    zoomOut: "Zoom out",
    simulateOutage: "Simulate outage",
    clearOutage: "Restore connection",
    foldedExpand: (count: number) => `+${count} folded`,
    foldedCollapse: "Refold milestones",
    showMore: "Show more",
    trayInspect: "Inspect",
    trayFocusBranch: "Focus branch",
    trayQuestion: "View question",
  },
  capabilities: {
    heading: "Compare harness capabilities",
    badge: "Example capabilities",
    summary:
      "Akort tracks nine normalized capabilities per harness. Live capabilities depend on adapter discovery, model, account, host policy, and turn. Local models require discovery and handshake; Custom ACP requires permission review.",
    searchLabel: "Filter harnesses",
    searchPlaceholder: "Search harness or model...",
    clearFilters: "Clear filters",
    showMore: "Show more harnesses",
    viewTable: "Table",
    viewCards: "Cards",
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
  routing: {
    heading: "Sticky cache-affinity, multi-tier fallback and automatic failback",
    summary:
      "Each agent stays pinned to its assigned account across turns and burst retries. Only confirmed macro quota exhaustion or a sustained outage rolls to the next eligible route—never cascading a provider blip into failed siblings.",
    tabPools: "Account pools",
    tabPolicy: "Roles & guidelines",
    prevStep: "Previous",
    nextStep: "Next",
    resetStep: "Reset scenario",
    offlineToggle: "Offline local scene",
    exitOffline: "Return to outage scene",
    calculator: {
      badge: "Interactive calculator · Empirical two-lever model",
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
    heading: "Your machines run the work",
    summary:
      "Native macOS and Linux desktops and iOS and Android phones connect directly to your own Akort daemon. Durable mission records, worktrees, and provider profiles stay on the owning host.",
    sovereignNote:
      "Akort requires no hosted account, Clerk, or managed cloud relay. Choosing a hosted model sends that turn’s prompt and context to that model provider; local /v1 routes stay on your machine.",
  },
  downloads: {
    heading: "Get Akort",
    summary:
      "Native clients for desktop and mobile plus the local daemon CLI. Every platform choice remains selectable on every device.",
    cliHeading: "CLI & daemon",
    copyInstall: "Copy install",
    copyLaunch: "Copy launch",
    checksum: "SHA-256 checksum",
  },
  footer: {
    note: "Akort · Native agent orchestration · Static fixture data shown for demonstration; not live telemetry.",
  },
} as const;

export const STATE_LABELS: Record<AgentState, string> = {
  running: "Running",
  waiting: "Waiting",
  needs_you: "Needs you",
  queued: "Queued",
  done: "Done",
  failed: "Failed",
  stopped: "Stopped",
};

export const SUPPORT_LABELS: Record<CapabilitySupport, { glyph: string; label: string }> = {
  supported: { glyph: "●", label: "Supported" },
  partial: { glyph: "◐", label: "Partial" },
  unavailable: { glyph: "—", label: "Unavailable" },
  unknown: { glyph: "?", label: "Unknown" },
};

export function pluralize(count: number, singular: string, plural = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : plural}`;
}
