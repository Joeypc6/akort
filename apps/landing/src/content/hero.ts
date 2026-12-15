export const HERO_COPY = {
  pill: "Open source · AGPL-3.0",
  titleLine1: "Write higher-quality software.",
  titleLine2: "Cheaper, and faster",
  sub: "Akort turns one coding mission into parallel scoped agents — enforced cross-family reviews for quality, small role-routed contexts for cost, and file-locked Plan DAGs for speed.",
  primaryCta: { label: "Get Akort", href: "#install" },
  githubCta: "View on GitHub",
  harnesses: "Claude Code · Codex · Antigravity (Gemini) · OpenCode · Local /v1",
  shotAlt:
    "Akort coordinator thread with four lead agents beside an inline agent chat; one lead is marked Needs you.",
  callout: {
    label: "Needs you",
    text: "1 agent waits on your call. The other 3 keep shipping.",
  },
} as const;

export const MISSION_COPY = {
  id: "mission",
  eyebrow: "Plan DAG",
  titleLead: "Conflicts caught before Run,",
  titleTail: "not at merge.",
  body: "Slice a mission into dependent seams and parallel lanes. File locks stop sibling agents from clobbering each other; UI lanes enforce design sign-off before coding starts.",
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
