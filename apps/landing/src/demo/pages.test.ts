import { describe, expect, it } from "vitest";
import { ATLAS_FOLDED_AGENTS, ATLAS_VISIBLE_AGENTS, type ExampleAgent } from "./atlas";
import { page, type PageResult } from "./pages";
import { createInitialExampleState, reduceExampleState } from "./scenario";

describe("Cursor pagination and folded milestones", () => {
  it("asserts 8 visible + 118 folded = 126 with no duplicate IDs", () => {
    expect(ATLAS_VISIBLE_AGENTS).toHaveLength(8);
    expect(ATLAS_FOLDED_AGENTS).toHaveLength(118);
    expect(ATLAS_VISIBLE_AGENTS.length + ATLAS_FOLDED_AGENTS.length).toBe(126);

    const ids = new Set([
      ...ATLAS_VISIBLE_AGENTS.map((a) => a.id),
      ...ATLAS_FOLDED_AGENTS.map((a) => a.id),
    ]);
    expect(ids.size).toBe(126);
  });

  it("exhausts opaque cursors cleanly across all 118 folded milestones", () => {
    let cursor: string | null = null;
    const seen = new Set<string>();
    let pages = 0;

    do {
      const result: PageResult<ExampleAgent> = page(ATLAS_FOLDED_AGENTS, cursor, 25);
      for (const item of result.items) {
        expect(seen.has(item.id)).toBe(false);
        seen.add(item.id);
      }
      cursor = result.nextCursor;
      pages += 1;
    } while (cursor !== null);

    expect(seen.size).toBe(118);
    expect(pages).toBe(5);
  });

  it("restores coordinator selection when refolding a selected folded milestone", () => {
    let state = createInitialExampleState();
    state = reduceExampleState(state, { type: "toggle_folded", expanded: true });
    state = reduceExampleState(state, { type: "select_agent", agentId: "folded-001" });
    expect(state.selectedAgentId).toBe("folded-001");

    state = reduceExampleState(state, { type: "toggle_folded", expanded: false });
    expect(state.foldedExpanded).toBe(false);
    expect(state.selectedAgentId).toBe("coordinator");
  });
});
