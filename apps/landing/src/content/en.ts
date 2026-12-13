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
      "Akort tracks eight normalized capabilities per harness. Live capabilities depend on adapter discovery, model, account, host policy, and turn. Local models require discovery and handshake; Custom ACP requires permission review.",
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
