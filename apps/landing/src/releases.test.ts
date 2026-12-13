import { describe, expect, it } from "vitest";
import {
  RELEASE_CATALOG,
  stripShellPrompt,
  validateReleaseCatalog,
  type ReleaseCatalog,
} from "./releases";

describe("Release catalog validation", () => {
  it("ships all four native platforms cleanly", () => {
    expect(validateReleaseCatalog(RELEASE_CATALOG)).toEqual([]);
    const ids = RELEASE_CATALOG.platforms.map((p) => p.platform);
    expect(ids).toEqual(["macos", "linux", "ios", "android"]);
  });

  it("rejects published entries without HTTPS URLs and missing CLI install data", () => {
    const broken: ReleaseCatalog = {
      platforms: [
        {
          ...RELEASE_CATALOG.platforms[0]!,
          status: "published",
          url: "http://insecure.example.com/akort.dmg",
        },
        RELEASE_CATALOG.platforms[1]!,
        RELEASE_CATALOG.platforms[2]!,
        RELEASE_CATALOG.platforms[3]!,
      ],
      cli: {
        ...RELEASE_CATALOG.cli,
        status: "published",
        installCommand: null,
      },
    };
    const errors = validateReleaseCatalog(broken);
    expect(errors.length).toBeGreaterThanOrEqual(2);
  });

  it("strips leading shell prompt for prompt-free clipboard copy", () => {
    expect(stripShellPrompt("$ akort")).toBe("akort");
    expect(stripShellPrompt("  $ curl -fsSL https://akort.dev/install.sh | sh")).toBe(
      "curl -fsSL https://akort.dev/install.sh | sh",
    );
  });
});
