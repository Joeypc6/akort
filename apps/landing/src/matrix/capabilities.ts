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

export interface CapabilityRow {
  id: string;
  label: string;
  kind: string;
  capabilities: Record<CapabilityKey, CapabilityCell>;
}

function cell(support: CapabilitySupport, reason: string): CapabilityCell {
  return { support, reason };
}

export const CAPABILITY_ROWS: readonly CapabilityRow[] = [
  {
    id: "claude",
    label: "Claude Code",
    kind: "Anthropic CLI",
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
    kind: "OpenAI app-server",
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
    kind: "ACP server",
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
    kind: "Multi-model CLI",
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
        "Single shared opencode serve daemon multiplexes concurrent sessions.",
      ),
    },
  },
  {
    id: "local-v1",
    label: "Local /v1 (vLLM)",
    kind: "Local /v1",
    capabilities: {
      tools: cell("supported", "OpenAI-compatible function calling verified during local /v1 handshake."),
      mcp: cell("supported", "Akort bridges host MCP tools into local /v1 tool definitions."),
      images: cell("partial", "Available only when the loaded checkpoint includes a vision encoder."),
      plan: cell("partial", "Prompt-enforced read-only plan phase; no native server-side plan flag."),
      resume: cell("partial", "Rehydrates transcript into the KV prefix cache."),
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
    kind: "Custom ACP · stdio",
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
    kind: "Custom ACP · stdio",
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
    kind: "CLI adapter",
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
    kind: "CLI adapter",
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
    kind: "CLI adapter",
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
    kind: "CLI adapter",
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
    kind: "CLI adapter",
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
    kind: "CLI adapter",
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
    kind: "Local /v1",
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
    kind: "Local /v1",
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
    kind: "CLI bridge",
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
];
