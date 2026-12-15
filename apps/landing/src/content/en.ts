export const GITHUB_URL = "https://github.com/akort-org/akort";

export const SHOWCASE_SLUGS = [
  "agent-tree",
  "diffs",
  "plan",
  "inline-chat",
  "routing",
  "connect",
] as const;
export type ShowcaseSlug = (typeof SHOWCASE_SLUGS)[number];
