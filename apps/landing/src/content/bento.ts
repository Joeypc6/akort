export const BENTO_COPY = {
  id: "everywhere",
  headingId: "everywhere-heading",
  eyebrow: "Everywhere you work",
  headingLead: "Runs where your code lives.",
  headingMuted: "Stays out of your way.",
  connect: {
    title: "Your machines, zero cloud lock-in",
    body: "Connect over Tailscale with a one-time pairing code, or self-host the sync server. Control your desktop, Mac or build box from desktop or mobile.",
    alt: "Akort Desktop remote connect screen with a Tailscale pairing code and a sync server option.",
    mobileCrop: { width: 982, height: 614, x: -375, y: -108 },
    mobileHeight: 294,
  },
  soonLabel: "Arriving in 1.0",
  browser: {
    title: "Browser control & native design previews",
    body: "Akort Browser Extension drives isolated tab groups across every provider. Inspect designs and view rich media inline, right in chat.",
    chipsLabel: "Works with",
    chips: [
      { label: "Claude Code", selected: true },
      { label: "Codex", selected: false },
      { label: "OpenCode", selected: false },
      { label: "Isolated tab group", selected: false },
    ],
  },
  updates: {
    title: "Zero-disruption updates",
    body: "1-click updates keep live hosts attached and auto-resume agents right where they left off.",
    exampleLabel: "Example",
    status: "Hosts attached · agents resumed",
    count: "4/4",
  },
} as const;
