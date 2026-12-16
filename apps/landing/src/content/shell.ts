const GITHUB = "https://github.com/akort-org/akort";

export const SHELL_COPY = {
  skipToContent: "Skip to content",
  brandHomeLabel: "Akort home",
  primaryNavLabel: "Primary",
  mobileNavLabel: "Mobile navigation",
  openMenuLabel: "Open navigation menu",
  closeMenuLabel: "Close navigation menu",
  nav: [
    { href: "#mission", label: "Mission" },
    { href: "#routing", label: "Routing" },
    { href: "#economics", label: "Economics" },
    { href: "#install", label: "Install" },
  ],
  github: {
    label: "GitHub",
    ariaLabel: "Akort on GitHub",
    license: "AGPL-3.0",
    licenseAriaLabel: "Akort source on GitHub, licensed AGPL-3.0",
  },
  cta: { label: "Get Akort", href: "#install" },
  footer: {
    label: "Akort",
    license: "AGPL-3.0",
    navLabel: "Project links",
    links: [
      { href: GITHUB, label: "GitHub" },
      { href: `${GITHUB}/releases`, label: "Releases" },
    ],
    licenseHref: `${GITHUB}/blob/main/LICENSE`,
  },
} as const;
