import { describe, expect, it } from "vitest";
import { ATLAS_VISIBLE_AGENTS } from "../demo/atlas";
import {
  CARD_HEIGHT,
  CARD_WIDTH,
  computeTreeLayout,
  cullVisibleNodes,
  getNextAgentByKey,
  getZoomLod,
} from "./layout";

describe("LR Agent Tree layout", () => {
  it("connects right-center parent ports to left-center child ports with midpoint cubic Bezier", () => {
    const layout = computeTreeLayout(ATLAS_VISIBLE_AGENTS);
    expect(layout.nodes).toHaveLength(8);
    expect(layout.edges).toHaveLength(7);

    const byId = new Map(layout.nodes.map((n) => [n.agent.id, n]));
    for (const edge of layout.edges) {
      const parent = byId.get(edge.fromId)!;
      const child = byId.get(edge.toId)!;
      expect(edge.x1).toBe(parent.x + CARD_WIDTH);
      expect(edge.y1).toBe(parent.y + CARD_HEIGHT / 2);
      expect(edge.x2).toBe(child.x);
      expect(edge.y2).toBe(child.y + CARD_HEIGHT / 2);
      expect(edge.mx).toBe((edge.x1 + edge.x2) / 2);
    }
  });

  it("enforces zoom LOD thresholds and viewport culling with 50% margin", () => {
    expect(getZoomLod(1)).toBe("full");
    expect(getZoomLod(0.75)).toBe("full");
    expect(getZoomLod(0.6)).toBe("compact");
    expect(getZoomLod(0.45)).toBe("compact");
    expect(getZoomLod(0.44)).toBe("semantic");

    const layout = computeTreeLayout(ATLAS_VISIBLE_AGENTS);
    const farCulled = cullVisibleNodes(layout.nodes, {
      x: 5000,
      y: 5000,
      width: 400,
      height: 400,
    });
    expect(farCulled).toHaveLength(0);
  });

  it("traverses relatives deterministically with arrow keys", () => {
    expect(getNextAgentByKey(ATLAS_VISIBLE_AGENTS, "coordinator", "ArrowRight")).toBe(
      "location-stream",
    );
    expect(getNextAgentByKey(ATLAS_VISIBLE_AGENTS, "location-stream", "ArrowDown")).toBe(
      "client",
    );
    expect(getNextAgentByKey(ATLAS_VISIBLE_AGENTS, "map-view", "ArrowLeft")).toBe("client");
    expect(getNextAgentByKey(ATLAS_VISIBLE_AGENTS, "map-view", "ArrowRight")).toBe(
      "route-replay",
    );
  });
});
