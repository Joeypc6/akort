export const HERO_COPY = {
  pill: "Open source · AGPL-3.0",
  titleLine1: "Write higher-quality software.",
  titleLine2: "Cheaper, and faster",
  sub: "One native workspace for coding-agent teams — direct your coordinator, track the live Agent Tree, run file-locked Plan DAGs, and let cross-family AI reviewers gate every merge.",
  primaryCta: { label: "Get Akort", href: "#install" },
  githubCta: "View on GitHub",
  harnesses: "Claude Code · Codex · Antigravity (Gemini) · OpenCode · Local /v1",
  switcherLabel: "Workspace views",
  views: [
    {
      id: "agent-tree",
      label: "Workspace & Tree",
      caption:
        "Chat with your coordinator on the left, track every parallel agent on the right — step in only when one needs your call.",
      alt: "Akort workspace showing the Coordinator coding thread beside the live branching Agent Tree, with Location stream marked Needs you while sibling leads keep running.",
      ring: { x: 63.3, y: 31.1, w: 11.9, h: 12.2 },
      mobileCrop: { width: 960, height: 600, x: -460, y: -120 },
    },
    {
      id: "plan",
      label: "Plan DAG",
      caption:
        "Slice a mission into dependent seams and parallel lanes — file-lock conflicts are caught before Run, not at merge.",
      alt: "Akort Plan DAG canvas showing dependent seams, parallel lanes, a file-conflict warning, and Run ready.",
      ring: { x: 68.9, y: 51.4, w: 13.25, h: 11.4 },
      mobileCrop: { width: 864, height: 540, x: -447, y: -168 },
    },
    {
      id: "inline-chat",
      label: "Live Steer",
      caption:
        "Open any delegated agent inline to watch tool runs, tests, and lossless model handoffs — or steer direction mid-turn.",
      alt: "Akort workspace showing the Coordinator thread beside an active Map view agent running file edits, cargo tests, and a lossless context handoff.",
      mobileCrop: { width: 920, height: 575, x: -460, y: -110 },
    },
    {
      id: "prs",
      label: "AI Review Gates",
      caption:
        "Never read raw diffs line by line — cross-family AI reviewers summarize risk, catch failing checks, and gate merges automatically.",
      alt: "Akort workspace showing the Coordinator thread beside an AI review narrative, failing CI check, and cross-family merge gate.",
      mobileCrop: { width: 920, height: 575, x: -460, y: -120 },
    },
  ] as const,
} as const;

export const MISSION_COPY = {
  id: "mission",
  eyebrow: "Plan DAG · File Locks",
  titleLead: "Conflicts caught before Run,",
  titleTail: "not at merge.",
  body: "Slice a mission into a visual Plan DAG of dependent seams and parallel lanes. File locks stop sibling agents from clobbering each other; UI lanes enforce design sign-off before coding starts.",
  shotAlt:
    "Akort plan canvas with per-node status, a file-conflict warning on the Location stream lane and a Run ready action.",
  annotation: { label: "Conflict", text: "Conflict caught before Run" },
} as const;

export const ROUTING_COPY = {
  id: "routing",
  eyebrow: "Routing & governance",
  titleLead: "Claude writes. Codex reviews.",
  titleTail: "Nothing burns scarce quota unasked.",
  body: "Pin each role to its own model chain and account pool. Switch models mid-thread with lossless Context Handoff and enforce cross-family code reviews.",
  soonLabel: "Arriving in 1.0",
  soon: "Arriving in 1.0: quota guardrails with 1-click approval before touching scarce models, and auto-resume when Wi-Fi or a provider drops.",
  shotAlt:
    "Akort role routing settings showing an Implementer role with a four-step fallback chain and trigger rules.",
} as const;

export const SHOT_COPY = {
  expand: "Expand",
  expandLabel: "Expand screenshot",
} as const;

export const LIGHTBOX_COPY = {
  close: "Close",
  hint: "Scroll or pinch to pan · Esc to close",
  dialogLabel: "Akort screenshot viewer",
} as const;
