export type AgentState =
  | "running"
  | "waiting"
  | "needs_you"
  | "queued"
  | "done"
  | "failed"
  | "stopped";

export interface ReconnectOverlay {
  kind: "reconnecting";
  attempt: number;
  lastOkSecsAgo: number;
  retryInSecs: number;
}

export interface ExampleAgent {
  id: string;
  parentId: string | null;
  role: string;
  title: string;
  state: AgentState;
  depth: 0 | 1 | 2 | 3;
  routeId: string;
  accountPin: string;
  machine: string;
  summary: string;
  blockingRequestId?: string;
  blockingQuestion?: string;
  evidenceRef?: string;
  foldedCount?: number;
  folded?: boolean;
  costUsd: string;
}

export type CapabilityKey =
  | "tools"
  | "mcp"
  | "images"
  | "plan"
  | "resume"
  | "subagents"
  | "effort"
  | "cost"
  | "low_memory";

export type CapabilitySupport = "supported" | "partial" | "unavailable" | "unknown";

export interface CapabilityCell {
  support: CapabilitySupport;
  reason: string;
}

export type ConnectionGroup = "connected" | "available" | "disabled";

export interface CapabilityRow {
  id: string;
  label: string;
  subtitle: string;
  connection: ConnectionGroup;
  connectionLabel: string;
  isCustomAcp?: boolean;
  isLocalV1?: boolean;
  capabilities: Record<CapabilityKey, CapabilityCell>;
}

export type FailbackPolicy = "NewAgentsImmediately" | "NextTurn" | "Manual";

export interface FallbackEntry {
  id: string;
  harness: string;
  model: string;
  effort: "low" | "medium" | "high" | "default";
  pool: string;
  isLocal?: boolean;
  localMeta?: string;
  overrideTriggers?: boolean;
}

export interface FallbackTriggers {
  onMacroQuota: boolean;
  onProviderOutageAfterSecs: number | null;
  onModelError: boolean;
  onOfflineUseLocal: boolean;
}

export interface FallbackPolicy {
  revision: number;
  winningSource: "mission_override" | "role" | "harness_pool";
  winningLabel: string;
  failback: FailbackPolicy;
  triggers: FallbackTriggers;
  chain: FallbackEntry[];
}

export interface AccountPoolMember {
  id: string;
  account: string;
  status: "pinned" | "exhausted" | "standby";
  pinGeneration: number;
  headroomPct: number | null;
  fiveHourReset: string;
  weeklyReset: string;
  sampleAgeSecs: number;
  spentUsd: string;
}

export interface RolloverEvent {
  id: string;
  time: string;
  from: string;
  to: string;
  reason: string;
  boundary: string;
}

export const ATLAS_MISSION = {
  id: "atlas-live-courier-tracking",
  name: "Atlas / Live courier tracking",
  totalAgents: 126,
  visibleCount: 8,
  foldedCount: 118,
  unresolvedRequests: 1,
} as const;

export const ATLAS_VISIBLE_AGENTS: readonly ExampleAgent[] = [
  {
    id: "coordinator",
    parentId: null,
    role: "Coordinator",
    title: "Atlas coordinator",
    state: "running",
    depth: 0,
    routeId: "claude-team",
    accountPin: "Claude Opus · Team (gen #1)",
    machine: "studio-m4",
    summary:
      "Coordinating live courier telemetry stream, client map rendering, and PR verification across 126 total agents.",
    foldedCount: 118,
    costUsd: "$1.42",
  },
  {
    id: "location-stream",
    parentId: "coordinator",
    role: "Lead · Backend",
    title: "Location stream",
    state: "needs_you",
    depth: 1,
    routeId: "claude-team",
    accountPin: "Claude Opus · Team (gen #1)",
    machine: "studio-m4",
    summary:
      "Waiting on courier refresh cadence confirmation before committing the WebSocket backpressure window.",
    blockingRequestId: "req-419",
    blockingQuestion:
      "Should courier GPS broadcasts stay at 2s intervals when battery saver is active, or step down to 10s?",
    costUsd: "$0.68",
  },
  {
    id: "client",
    parentId: "coordinator",
    role: "Lead · Frontend",
    title: "Client",
    state: "running",
    depth: 1,
    routeId: "codex-north",
    accountPin: "Codex GPT-5 · North (gen #2)",
    machine: "studio-m4",
    summary:
      "Integrating vector tile diffing and courier interpolation frames into the native map viewport.",
    costUsd: "$0.94",
  },
  {
    id: "pr-watch",
    parentId: "coordinator",
    role: "Verifier",
    title: "PR watch",
    state: "done",
    depth: 1,
    routeId: "antigravity-main",
    accountPin: "Antigravity Neon · Main (gen #1)",
    machine: "linux-build-02",
    summary:
      "Verified protocol schema diff, migration compatibility, and zero wire regressions on branch atlas/courier-v2.",
    evidenceRef: "check/protocol-schema-pass",
    costUsd: "$0.31",
  },
  {
    id: "events",
    parentId: "location-stream",
    role: "Worker",
    title: "Events",
    state: "waiting",
    depth: 2,
    routeId: "claude-team",
    accountPin: "Claude Opus · Team (gen #1)",
    machine: "studio-m4",
    summary:
      "Paused at turn boundary awaiting Location stream cadence decision to finalize protobuf frame bounds.",
    costUsd: "$0.27",
  },
  {
    id: "replay-tests",
    parentId: "events",
    role: "Test runner",
    title: "Replay tests",
    state: "queued",
    depth: 3,
    routeId: "local-v1-studio",
    accountPin: "Local /v1 · Qwen4-35B-A3B (Studio GPU)",
    machine: "studio-gpu",
    summary:
      "Queued behind Events schema commit. Uses local vLLM slot (3/4 active, 89% prefix cache).",
    costUsd: "$0.00",
  },
  {
    id: "map-view",
    parentId: "client",
    role: "Worker",
    title: "Map view",
    state: "running",
    depth: 2,
    routeId: "codex-north",
    accountPin: "Codex GPT-5 · North (gen #2 · rolled 10:42)",
    machine: "studio-m4",
    summary:
      "Rendering live courier markers with cubic path smoothing and viewport culling at 120Hz.",
    costUsd: "$0.53",
  },
  {
    id: "route-replay",
    parentId: "map-view",
    role: "Worker",
    title: "Route replay",
    state: "stopped",
    depth: 3,
    routeId: "codex-studio",
    accountPin: "Codex GPT-5 · Studio (gen #1)",
    machine: "studio-m4",
    summary:
      "Stopped by operator after deterministic replay fixture passed; kept attached for trace comparison.",
    evidenceRef: "fixture/route-replay-08.json",
    costUsd: "$0.19",
  },
];

const FOLDED_MILESTONE_TITLES = [
  "Geo-fence polygon index",
  "Dispatch queue schema",
  "Courier auth token check",
  "ETA drift regression fixture",
  "Tile cache eviction test",
  "Protobuf frame fuzzer",
  "Reconnect receipt audit",
  "Worktree isolation check",
  "Offline outbox replay",
  "Battery telemetry normalizer",
];

function buildFoldedAgents(): readonly ExampleAgent[] {
  const list: ExampleAgent[] = [];
  for (let i = 1; i <= ATLAS_MISSION.foldedCount; i += 1) {
    const template = FOLDED_MILESTONE_TITLES[(i - 1) % FOLDED_MILESTONE_TITLES.length]!;
    const isHistoricalFailure = i === 14;
    list.push({
      id: `folded-${String(i).padStart(3, "0")}`,
      parentId: "coordinator",
      role: i % 3 === 0 ? "Verifier" : "Worker",
      title: `${template} #${i}`,
      state: isHistoricalFailure ? "failed" : "done",
      depth: 1,
      routeId: i % 2 === 0 ? "codex-studio" : "claude-team",
      accountPin: i % 2 === 0 ? "Codex GPT-5 · Studio (gen #1)" : "Claude Opus · Team (gen #1)",
      machine: i % 4 === 0 ? "linux-build-02" : "studio-m4",
      summary: isHistoricalFailure
        ? "Historical fixture failure on malformed GPS timestamp; superseded by milestone #15."
        : `Completed folded milestone ${i} of ${ATLAS_MISSION.foldedCount} with verified artifacts.`,
      evidenceRef: isHistoricalFailure ? "artifact/gps-nan-trace.log" : `artifact/ms-${i}.diff`,
      folded: true,
      costUsd: "$0.04",
    });
  }
  return list;
}

export const ATLAS_FOLDED_AGENTS: readonly ExampleAgent[] = buildFoldedAgents();

export const ALL_ATLAS_AGENTS: readonly ExampleAgent[] = [
  ...ATLAS_VISIBLE_AGENTS,
  ...ATLAS_FOLDED_AGENTS,
];

function cell(support: CapabilitySupport, reason: string): CapabilityCell {
  return { support, reason };
}

export const CAPABILITY_ROWS: readonly CapabilityRow[] = [
  {
    id: "claude",
    label: "Claude Code",
    subtitle: "Opus 4 / Sonnet · Team pool",
    connection: "connected",
    connectionLabel: "Connected",
    capabilities: {
      tools: cell("supported", "Full structured tool calling with schema validation and parallel tool batches."),
      mcp: cell("supported", "Native stdio and streamable HTTP MCP servers with per-tool approval."),
      images: cell("supported", "Reads PNG, JPEG, and WebP screenshots attached to turns."),
      plan: cell("supported", "Explicit plan mode with operator approval before write tools run."),
      resume: cell("supported", "Resumes exact session state by thread ID across daemon restarts."),
      subagents: cell("supported", "Spawns isolated child agents mapped directly into the Akort tree."),
      effort: cell("supported", "Configurable reasoning effort levels per role and fallback entry."),
      cost: cell("supported", "Reports token usage, cache read/write split, and USD estimates per turn."),
      low_memory: cell(
        "unavailable",
        "Spawns one Bun/Node CLI process per active agent (~350–800 MB each); cannot multiplex sessions in one process.",
      ),
    },
  },
  {
    id: "codex",
    label: "Codex",
    subtitle: "GPT-5 · North / Studio pool",
    connection: "connected",
    connectionLabel: "Connected",
    capabilities: {
      tools: cell("supported", "Native shell, patch, and structured function tool execution."),
      mcp: cell("supported", "Supports configured MCP servers under host sandbox policy."),
      images: cell("supported", "Accepts UI screenshots and diff images as multimodal input."),
      plan: cell("supported", "Plan and review checkpoints before destructive workspace edits."),
      resume: cell("supported", "Durable thread continuation with sticky account pin affinity."),
      subagents: cell("supported", "Delegates child tasks with scoped worktrees and receipt tracking."),
      effort: cell("supported", "Exposes low, medium, and high reasoning effort controls."),
      cost: cell("partial", "Reports token counts; seat-included plans display quota headroom instead of USD."),
      low_memory: cell(
        "supported",
        "Single shared codex app-server multiplexes concurrent threads in one process.",
      ),
    },
  },
  {
    id: "antigravity",
    label: "Antigravity",
    subtitle: "Neon · Main pool",
    connection: "connected",
    connectionLabel: "Connected",
    capabilities: {
      tools: cell("supported", "Full file, terminal, and structured tool execution over ACP."),
      mcp: cell("supported", "Lazy-loaded MCP tool schemas with explicit permission gating."),
      images: cell("supported", "Inspects PNG, JPEG, and SVG renders directly in turn context."),
      plan: cell("supported", "Structured step plans with explicit operator checkpoints."),
      resume: cell("supported", "Resumes sessions cleanly from persisted conversation transcripts."),
      subagents: cell("supported", "Supports parallel research and implementation child agents."),
      effort: cell("supported", "Selectable reasoning effort per mission role."),
      cost: cell("partial", "Token accounting reported; billing visibility depends on account tier."),
      low_memory: cell(
        "supported",
        "Single shared ACP server per account multiplexes concurrent sessions.",
      ),
    },
  },
  {
    id: "opencode",
    label: "OpenCode",
    subtitle: "Multi-model CLI · Local daemon",
    connection: "connected",
    connectionLabel: "Connected",
    capabilities: {
      tools: cell("supported", "Built-in filesystem, search, and shell tools."),
      mcp: cell("supported", "Connects to local and remote MCP servers declared in project config."),
      images: cell("partial", "Image input depends on the underlying model selected in the session."),
      plan: cell("supported", "Supports read-only planning passes prior to applying edits."),
      resume: cell("supported", "Restores local SQLite session history by thread ID."),
      subagents: cell("partial", "Single-level child delegation; deep nesting flattens to parent."),
      effort: cell("partial", "Forwarded only when the active model adapter exposes effort levels."),
      cost: cell("supported", "Tracks per-turn token usage and provider rate-card estimates."),
      low_memory: cell(
        "supported",
        "Single shared opencode serve daemon serves unlimited concurrent sessions.",
      ),
    },
  },
  {
    id: "local-v1",
    label: "Local /v1 (vLLM · Studio)",
    subtitle: "Qwen4-35B-A3B · 3/4 slots · 89% cache",
    connection: "connected",
    connectionLabel: "Connected",
    isLocalV1: true,
    capabilities: {
      tools: cell("supported", "OpenAI-compatible function calling verified during local /v1 handshake."),
      mcp: cell("supported", "Akort bridges host MCP tools into local /v1 tool definitions."),
      images: cell("partial", "Available only when the loaded checkpoint includes a vision encoder."),
      plan: cell("partial", "Prompt-enforced read-only plan phase; no native server-side plan flag."),
      resume: cell("partial", "Rehydrates transcript into KV prefix cache (89% hit rate in example; 3/4 slots active)."),
      subagents: cell("supported", "Akort orchestrates child agents across available GPU slots; full slots queue."),
      effort: cell("unavailable", "Local vLLM endpoint does not expose a standardized reasoning effort parameter."),
      cost: cell("partial", "Zero API spend ($0.00); reports local token throughput and KV cache reuse."),
      low_memory: cell(
        "supported",
        "Direct Rust HTTP streaming (~1 MB/agent in akortd; zero per-agent CLI subprocess).",
      ),
    },
  },
  {
    id: "custom-acp-rust",
    label: "Custom ACP · Rust verify",
    subtitle: "stdio binary · Permission reviewed",
    connection: "connected",
    connectionLabel: "Connected",
    isCustomAcp: true,
    capabilities: {
      tools: cell("supported", "Declares deterministic cargo test and clippy tools over ACP."),
      mcp: cell("unavailable", "Scoped verifier binary does not consume external MCP servers."),
      images: cell("unavailable", "Text and diagnostic log inputs only."),
      plan: cell("partial", "Emits dry-run command list before running workspace checks."),
      resume: cell("supported", "Stateless replay from Akort event log checkpoints."),
      subagents: cell("unavailable", "Leaf verifier harness; cannot spawn child agents."),
      effort: cell("unavailable", "Deterministic harness without model reasoning knobs."),
      cost: cell("unavailable", "Runs locally without metered token billing."),
      low_memory: cell(
        "partial",
        "Depends on whether the custom ACP binary multiplexes sessions.",
      ),
    },
  },
  {
    id: "custom-acp-design",
    label: "Custom ACP · Spec linter",
    subtitle: "stdio binary · Permission reviewed",
    connection: "connected",
    connectionLabel: "Connected",
    isCustomAcp: true,
    capabilities: {
      tools: cell("supported", "Validates token contrast and layout invariants over ACP."),
      mcp: cell("partial", "Read-only access to design-token MCP resources."),
      images: cell("supported", "Accepts PNG captures for pixel-diff verification."),
      plan: cell("unavailable", "Executes single-pass audit reports without multi-step plans."),
      resume: cell("partial", "Restores last audit cursor on reconnect."),
      subagents: cell("unavailable", "Leaf auditor harness."),
      effort: cell("unavailable", "Rule-based checker with fixed execution depth."),
      cost: cell("unavailable", "No metered model calls."),
      low_memory: cell(
        "partial",
        "Depends on whether the custom ACP binary multiplexes sessions.",
      ),
    },
  },
  {
    id: "cursor-cli",
    label: "Cursor Agent",
    subtitle: "Available · Not connected",
    connection: "available",
    connectionLabel: "Available",
    capabilities: {
      tools: cell("supported", "Structured edit, grep, and terminal tools."),
      mcp: cell("supported", "Supports workspace MCP server definitions."),
      images: cell("supported", "Supports pasted screenshots and design references."),
      plan: cell("supported", "Plan-before-edit workflow supported."),
      resume: cell("supported", "Session resume supported via local adapter state."),
      subagents: cell("partial", "Limited concurrency based on account plan."),
      effort: cell("partial", "Exposed for reasoning-capable models only."),
      cost: cell("partial", "Usage reported in request units rather than exact USD."),
      low_memory: cell(
        "unavailable",
        "Spawns one CLI subprocess per active agent session without daemon multiplexing.",
      ),
    },
  },
  {
    id: "kiro",
    label: "Kiro",
    subtitle: "Available · Not connected",
    connection: "available",
    connectionLabel: "Available",
    capabilities: {
      tools: cell("supported", "Workspace file and shell tool execution."),
      mcp: cell("supported", "Standard MCP tool bridge supported."),
      images: cell("partial", "Image attachments depend on selected model."),
      plan: cell("supported", "Spec-driven task planning supported natively."),
      resume: cell("supported", "Resumes spec sessions across reconnects."),
      subagents: cell("unavailable", "Single-agent execution per thread."),
      effort: cell("unavailable", "Fixed model reasoning configuration."),
      cost: cell("partial", "Quota usage reported per workspace."),
      low_memory: cell(
        "unavailable",
        "Spawns a dedicated CLI process per active session.",
      ),
    },
  },
  {
    id: "pi-agent",
    label: "Pi",
    subtitle: "Available · Not connected",
    connection: "available",
    connectionLabel: "Available",
    capabilities: {
      tools: cell("supported", "Minimal shell and file tool set."),
      mcp: cell("partial", "Requires stdio bridge wrapper."),
      images: cell("unavailable", "Text-only terminal protocol."),
      plan: cell("partial", "Read-only mode supported via flag."),
      resume: cell("supported", "Resumes from local JSONL transcript."),
      subagents: cell("unavailable", "No native child delegation."),
      effort: cell("supported", "Supports reasoning effort flag."),
      cost: cell("supported", "Exact token and cost reporting."),
      low_memory: cell(
        "partial",
        "Lightweight CLI subprocess per session; low baseline footprint without multiplexing.",
      ),
    },
  },
  {
    id: "grok-cli",
    label: "Grok CLI",
    subtitle: "Available · Not connected",
    connection: "available",
    connectionLabel: "Available",
    capabilities: {
      tools: cell("supported", "Tool calling with shell and file adapters."),
      mcp: cell("partial", "Stdio MCP servers supported."),
      images: cell("supported", "Supports vision-enabled model variants."),
      plan: cell("partial", "Prompt-guided planning pass."),
      resume: cell("supported", "Restores conversation state locally."),
      subagents: cell("unavailable", "Single-thread execution."),
      effort: cell("partial", "Reasoning toggle available on supported models."),
      cost: cell("supported", "Reports prompt and completion token spend."),
      low_memory: cell(
        "unavailable",
        "Spawns one CLI subprocess per active agent thread.",
      ),
    },
  },
  {
    id: "muse-code",
    label: "Muse Code",
    subtitle: "Available · Not connected",
    connection: "available",
    connectionLabel: "Available",
    capabilities: {
      tools: cell("supported", "File editing and test execution tools."),
      mcp: cell("supported", "MCP client supported in daemon mode."),
      images: cell("partial", "Supports static image attachments."),
      plan: cell("supported", "Generates reviewable patch plans."),
      resume: cell("supported", "Resumes from checkpointed turns."),
      subagents: cell("partial", "Supports up to 4 concurrent child tasks."),
      effort: cell("partial", "Configurable per profile."),
      cost: cell("supported", "Reports token usage per turn."),
      low_memory: cell(
        "supported",
        "Runs in shared daemon mode to multiplex concurrent agent sessions.",
      ),
    },
  },
  {
    id: "fx-agent",
    label: "fx",
    subtitle: "Available · Not connected",
    connection: "available",
    connectionLabel: "Available",
    capabilities: {
      tools: cell("supported", "Composable Unix and repo tools."),
      mcp: cell("partial", "Experimental MCP adapter."),
      images: cell("unavailable", "Text-only execution."),
      plan: cell("supported", "Explicit dry-run plan output."),
      resume: cell("supported", "Deterministic log replay."),
      subagents: cell("supported", "Forks isolated worker branches."),
      effort: cell("unavailable", "Model defaults only."),
      cost: cell("partial", "Token counts only."),
      low_memory: cell(
        "partial",
        "Lightweight native binary per session; small footprint without multiplexing.",
      ),
    },
  },
  {
    id: "ollama-v1",
    label: "Local /v1 (Ollama)",
    subtitle: "Available · Requires discovery",
    connection: "available",
    connectionLabel: "Available",
    isLocalV1: true,
    capabilities: {
      tools: cell("partial", "Requires tool-capable checkpoint verified at handshake."),
      mcp: cell("supported", "Akort exposes host MCP tools to the local session."),
      images: cell("partial", "Depends on loaded multimodal model."),
      plan: cell("partial", "Prompt-enforced plan phase."),
      resume: cell("partial", "Replays context window on local host."),
      subagents: cell("partial", "Bounded by local parallel request slots."),
      effort: cell("unavailable", "Not exposed on standard Ollama /v1."),
      cost: cell("partial", "Zero API spend; local hardware telemetry only."),
      low_memory: cell(
        "supported",
        "Direct Rust HTTP streaming (~1 MB/agent in akortd; zero per-agent CLI subprocess).",
      ),
    },
  },
  {
    id: "llama-cpp-v1",
    label: "Local /v1 (llama.cpp)",
    subtitle: "Available · Requires discovery",
    connection: "available",
    connectionLabel: "Available",
    isLocalV1: true,
    capabilities: {
      tools: cell("partial", "Grammar-constrained tool calling when enabled on server."),
      mcp: cell("supported", "Bridged by Akort host daemon."),
      images: cell("partial", "Requires mmproj vision adapter."),
      plan: cell("partial", "Prompt-enforced read-only pass."),
      resume: cell("partial", "Slot KV cache reuse when prompt prefix matches."),
      subagents: cell("partial", "Queued when server slots are full."),
      effort: cell("unavailable", "Not exposed via /v1."),
      cost: cell("partial", "Zero API spend; reports tok/s and cache reuse."),
      low_memory: cell(
        "supported",
        "Direct Rust HTTP streaming (~1 MB/agent in akortd; zero per-agent CLI subprocess).",
      ),
    },
  },
  {
    id: "aider-bridge",
    label: "Aider bridge",
    subtitle: "Available · Adapter discovery pending",
    connection: "available",
    connectionLabel: "Available",
    capabilities: {
      tools: cell("partial", "Diff-oriented edit tools without arbitrary structured tool calls."),
      mcp: cell("unavailable", "No native MCP client."),
      images: cell("partial", "Supported on vision-capable backends."),
      plan: cell("supported", "Architect/editor split planning mode."),
      resume: cell("supported", "Resumes from git commit and chat history."),
      subagents: cell("unavailable", "Single repo-map loop."),
      effort: cell("unknown", "Refresh adapter discovery to inspect model effort support."),
      cost: cell("supported", "Reports session cost summary."),
      low_memory: cell(
        "unknown",
        "Refresh adapter discovery to inspect whether the bridge multiplexes sessions.",
      ),
    },
  },
  {
    id: "legacy-eval",
    label: "Legacy Eval Runner",
    subtitle: "Disabled by host policy",
    connection: "disabled",
    connectionLabel: "Disabled",
    capabilities: {
      tools: cell("unavailable", "Disabled by operator host policy."),
      mcp: cell("unavailable", "Disabled by operator host policy."),
      images: cell("unavailable", "Disabled by operator host policy."),
      plan: cell("unavailable", "Disabled by operator host policy."),
      resume: cell("unavailable", "Disabled by operator host policy."),
      subagents: cell("unavailable", "Disabled by operator host policy."),
      effort: cell("unavailable", "Disabled by operator host policy."),
      cost: cell("unavailable", "Disabled by operator host policy."),
      low_memory: cell("unavailable", "Disabled by operator host policy."),
    },
  },
];

export const INITIAL_CODEX_POOL: readonly AccountPoolMember[] = [
  {
    id: "codex-north",
    account: "North",
    status: "pinned",
    pinGeneration: 2,
    headroomPct: 74,
    fiveHourReset: "14:00 UTC",
    weeklyReset: "Thu 00:00 UTC",
    sampleAgeSecs: 12,
    spentUsd: "$0.53",
  },
  {
    id: "codex-studio",
    account: "Studio",
    status: "exhausted",
    pinGeneration: 1,
    headroomPct: 0,
    fiveHourReset: "13:15 UTC",
    weeklyReset: "Thu 00:00 UTC",
    sampleAgeSecs: 12,
    spentUsd: "$1.18",
  },
  {
    id: "codex-backup",
    account: "West",
    status: "standby",
    pinGeneration: 0,
    headroomPct: null,
    fiveHourReset: "Unknown (no recent sample)",
    weeklyReset: "Unknown",
    sampleAgeSecs: 420,
    spentUsd: "$0.00",
  },
];

export const INITIAL_ROLLOVER_HISTORY: readonly RolloverEvent[] = [
  {
    id: "roll-1042",
    time: "10:42",
    from: "Codex · Studio",
    to: "Codex · North",
    reason: "Confirmed macro 5-hour quota exhausted (0% headroom). Rolled once at turn boundary.",
    boundary: "Turn #14 reconciled · past $1.18 stays on Studio",
  },
  {
    id: "roll-1019",
    time: "10:19",
    from: "Codex · Studio",
    to: "Codex · Studio (pinned)",
    reason: "Transient burst 429 (retry-after 6s). Pin preserved to protect KV prefix cache.",
    boundary: "Same session · pin gen #1 unchanged",
  },
];

export const AVAILABLE_ROUTE_CANDIDATES: readonly FallbackEntry[] = [
  {
    id: "entry-claude-team",
    harness: "Claude",
    model: "Opus",
    effort: "high",
    pool: "Team",
  },
  {
    id: "entry-codex-north",
    harness: "Codex",
    model: "GPT-5",
    effort: "medium",
    pool: "North",
  },
  {
    id: "entry-antigravity-main",
    harness: "Antigravity",
    model: "Neon",
    effort: "high",
    pool: "Main",
  },
  {
    id: "entry-local-v1",
    harness: "Local /v1 (vLLM · Studio)",
    model: "Qwen4-35B-A3B",
    effort: "default",
    pool: "Studio GPU",
    isLocal: true,
    localMeta: "3/4 slots · 89% cache · age 8s",
  },
  {
    id: "entry-opencode-local",
    harness: "OpenCode",
    model: "Sonnet",
    effort: "medium",
    pool: "Ops",
  },
];

export const INITIAL_FALLBACK_POLICY: FallbackPolicy = {
  revision: 4,
  winningSource: "role",
  winningLabel: "Role · Coordinator (mission override empty → role wins → harness pool fallback)",
  failback: "NewAgentsImmediately",
  triggers: {
    onMacroQuota: true,
    onProviderOutageAfterSecs: 45,
    onModelError: true,
    onOfflineUseLocal: true,
  },
  chain: [
    AVAILABLE_ROUTE_CANDIDATES[0]!,
    AVAILABLE_ROUTE_CANDIDATES[1]!,
    AVAILABLE_ROUTE_CANDIDATES[2]!,
    AVAILABLE_ROUTE_CANDIDATES[3]!,
  ],
};

export interface RoutingStepSpec {
  id: "healthy" | "probe_failing" | "threshold_reached" | "alternate_route" | "primary_healthy";
  label: string;
  elapsedSecs: number;
  overlay: ReconnectOverlay | null;
  activeRoute: string;
  previousRoute: string;
  affectedAgent: string;
  explanation: string;
  siblingNote: string;
}

export const ROUTING_STEPS: readonly RoutingStepSpec[] = [
  {
    id: "healthy",
    label: "Healthy",
    elapsedSecs: 0,
    overlay: null,
    activeRoute: "Claude Opus [Team]",
    previousRoute: "Claude Opus [Team]",
    affectedAgent: "Coordinator (separate from Codex Map view pin)",
    explanation:
      "Primary route is healthy. Coordinator stays pinned to Claude Opus [Team]; Map view remains independently pinned to Codex GPT-5 [North].",
    siblingNote: "PR watch (Done · $0.31) and Map view (Running · $0.53) are untouched.",
  },
  {
    id: "probe_failing",
    label: "Probe failing",
    elapsedSecs: 18,
    overlay: { kind: "reconnecting", attempt: 2, lastOkSecsAgo: 18, retryInSecs: 12 },
    activeRoute: "Claude Opus [Team] (pinned · reconnecting)",
    previousRoute: "Claude Opus [Team]",
    affectedAgent: "Coordinator + Location stream",
    explanation:
      "Provider health probe failed 18s ago (< 45s outage threshold). Akort overlays Reconnecting · attempt 2 and preserves the pin without marking any agent Failed.",
    siblingNote: "Zero [failed] cascade. Completed siblings, queue order, and armed barriers survive.",
  },
  {
    id: "threshold_reached",
    label: "Threshold reached",
    elapsedSecs: 45,
    overlay: { kind: "reconnecting", attempt: 4, lastOkSecsAgo: 45, retryInSecs: 0 },
    activeRoute: "Evaluating Tier 2 chain → Codex GPT-5 [North]",
    previousRoute: "Claude Opus [Team]",
    affectedAgent: "Coordinator (new turn boundary)",
    explanation:
      "Sustained outage reached 45s. Tier 1 Claude pool has no healthy alternate; Akort selects the first eligible Tier 2 entry at a reconciled boundary.",
    siblingNote: "Unresolved side effects stay held for reconciliation. Past spend stays on Claude [Team].",
  },
  {
    id: "alternate_route",
    label: "Alternate route",
    elapsedSecs: 52,
    overlay: null,
    activeRoute: "Codex GPT-5 [North] (Tier 2 fallback)",
    previousRoute: "Claude Opus [Team]",
    affectedAgent: "Coordinator",
    explanation:
      "Coordinator continues on Codex GPT-5 [North]. If the outage threshold had been disabled, the original pin would remain held until recovery.",
    siblingNote: "Sibling pins and original costs ($1.42 on Claude Team, $0.53 on Codex North) remain intact.",
  },
  {
    id: "primary_healthy",
    label: "Primary healthy",
    elapsedSecs: 130,
    overlay: null,
    activeRoute: "Claude Opus [Team] (recovered)",
    previousRoute: "Codex GPT-5 [North]",
    affectedAgent: "New launches vs active pin",
    explanation:
      "Primary Claude Opus [Team] probes healthy again. Failback follows the selected FailbackPolicy without ever interrupting an in-flight turn.",
    siblingNote: "Existing siblings stay on their active pins until a safe boundary or manual switch.",
  },
];
