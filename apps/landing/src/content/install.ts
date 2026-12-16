const GITHUB = "https://github.com/akort-org/akort";

export const INSTALL_COPY = {
  id: "install",
  headingId: "install-heading",
  heading: "Take back the loop",
  blockLabel: "Build from source",
  commandsLabel: "Build from source commands",
  lines: [
    { id: "clone", command: "git clone https://github.com/akort-org/akort && cd akort" },
    { id: "build", command: "cargo build --release -p akort-daemon -p akort-desktop" },
    { id: "terminal-1", comment: "# Terminal 1: the daemon keeps running" },
    {
      id: "daemon",
      command:
        'cargo run --release -p akort-daemon --bin akortd -- --state-dir "${XDG_STATE_HOME:-$HOME/.local/state}/akort"',
    },
    { id: "terminal-2", comment: "# Terminal 2 (in the akort checkout): the desktop app" },
    { id: "desktop", command: "cargo run --release -p akort-desktop" },
  ],
  copy: {
    idle: "Copy",
    copied: "Copied",
    failed: "Select and copy",
    idleAriaLabel: "Copy all build commands",
    copiedAnnounce: "Build commands copied to clipboard.",
    failedAnnounce: "Copy failed. The commands are selected; press Ctrl+C or Command+C to copy them.",
  },
  note: "1.0.0 desktop installers coming soon",
  github: { label: "GitHub (AGPL-3.0)", href: GITHUB, ariaLabel: "Akort source on GitHub, licensed AGPL-3.0" },
} as const;
