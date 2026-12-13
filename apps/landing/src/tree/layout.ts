import type { ExampleAgent } from "../demo/atlas";

export const CARD_WIDTH = 156;
export const CARD_HEIGHT = 100;
export const COLUMN_PITCH = 178;
export const ROW_PITCH = 118;
export const CANVAS_PAD_X = 24;
export const CANVAS_PAD_Y = 28;

export type ZoomLod = "full" | "compact" | "semantic";

export interface PositionedNode {
  agent: ExampleAgent;
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface TreeEdge {
  id: string;
  fromId: string;
  toId: string;
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  mx: number;
  d: string;
}

export interface TreeLayout {
  nodes: readonly PositionedNode[];
  edges: readonly TreeEdge[];
  width: number;
  height: number;
}

export interface ViewportRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export function getZoomLod(zoom: number): ZoomLod {
  if (zoom >= 0.75) return "full";
  if (zoom >= 0.45) return "compact";
  return "semantic";
}

export function buildCubicBezierPath(
  x1: number,
  y1: number,
  x2: number,
  y2: number,
): { mx: number; d: string } {
  const mx = (x1 + x2) / 2;
  return {
    mx,
    d: `M ${x1} ${y1} C ${mx} ${y1}, ${mx} ${y2}, ${x2} ${y2}`,
  };
}

export function computeTreeLayout(agents: readonly ExampleAgent[]): TreeLayout {
  const childrenByParent = new Map<string | null, ExampleAgent[]>();
  for (const agent of agents) {
    const list = childrenByParent.get(agent.parentId) ?? [];
    list.push(agent);
    childrenByParent.set(agent.parentId, list);
  }

  const rowMap = new Map<string, number>();
  let nextLeafRow = 0;

  function assignRow(agent: ExampleAgent): number {
    const children = childrenByParent.get(agent.id) ?? [];
    if (children.length === 0) {
      const row = nextLeafRow;
      nextLeafRow += 1;
      rowMap.set(agent.id, row);
      return row;
    }
    const childRows = children.map((child) => assignRow(child));
    const avg = (childRows[0]! + childRows[childRows.length - 1]!) / 2;
    rowMap.set(agent.id, avg);
    return avg;
  }

  const roots = childrenByParent.get(null) ?? [];
  for (const root of roots) {
    assignRow(root);
  }

  const nodes: PositionedNode[] = agents.map((agent) => {
    const row = rowMap.get(agent.id) ?? 0;
    return {
      agent,
      x: CANVAS_PAD_X + agent.depth * COLUMN_PITCH,
      y: CANVAS_PAD_Y + row * ROW_PITCH,
      width: CARD_WIDTH,
      height: CARD_HEIGHT,
    };
  });

  const nodeById = new Map(nodes.map((n) => [n.agent.id, n]));
  const edges: TreeEdge[] = [];

  for (const node of nodes) {
    if (!node.agent.parentId) continue;
    const parent = nodeById.get(node.agent.parentId);
    if (!parent) continue;
    const x1 = parent.x + parent.width;
    const y1 = parent.y + parent.height / 2;
    const x2 = node.x;
    const y2 = node.y + node.height / 2;
    const { mx, d } = buildCubicBezierPath(x1, y1, x2, y2);
    edges.push({
      id: `${parent.agent.id}->${node.agent.id}`,
      fromId: parent.agent.id,
      toId: node.agent.id,
      x1,
      y1,
      x2,
      y2,
      mx,
      d,
    });
  }

  const maxX = nodes.reduce((acc, n) => Math.max(acc, n.x + n.width), 0);
  const maxY = nodes.reduce((acc, n) => Math.max(acc, n.y + n.height), 0);

  return {
    nodes,
    edges,
    width: maxX + CANVAS_PAD_X,
    height: maxY + CANVAS_PAD_Y,
  };
}

export function getAncestryIds(
  agents: readonly ExampleAgent[],
  selectedId: string,
): ReadonlySet<string> {
  const byId = new Map(agents.map((a) => [a.id, a]));
  const ids = new Set<string>();
  let cursor = byId.get(selectedId);
  while (cursor) {
    ids.add(cursor.id);
    cursor = cursor.parentId ? byId.get(cursor.parentId) : undefined;
  }
  return ids;
}

export function cullVisibleNodes(
  nodes: readonly PositionedNode[],
  viewport: ViewportRect,
): readonly PositionedNode[] {
  const marginX = viewport.width * 0.5;
  const marginY = viewport.height * 0.5;
  const minX = viewport.x - marginX;
  const maxX = viewport.x + viewport.width + marginX;
  const minY = viewport.y - marginY;
  const maxY = viewport.y + viewport.height + marginY;

  return nodes.filter(
    (node) =>
      node.x + node.width >= minX &&
      node.x <= maxX &&
      node.y + node.height >= minY &&
      node.y <= maxY,
  );
}

export function getNextAgentByKey(
  agents: readonly ExampleAgent[],
  currentId: string,
  key: "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown",
): string | null {
  const current = agents.find((a) => a.id === currentId);
  if (!current) return agents[0]?.id ?? null;

  if (key === "ArrowLeft") {
    return current.parentId;
  }

  if (key === "ArrowRight") {
    const firstChild = agents.find((a) => a.parentId === current.id);
    return firstChild?.id ?? null;
  }

  const siblings = agents.filter((a) => a.parentId === current.parentId);
  const index = siblings.findIndex((a) => a.id === current.id);
  if (index < 0) return null;

  if (key === "ArrowUp") {
    return siblings[index - 1]?.id ?? null;
  }

  return siblings[index + 1]?.id ?? null;
}
