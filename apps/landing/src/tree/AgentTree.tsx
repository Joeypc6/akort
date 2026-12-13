import { useMemo, useRef } from "react";
import { COPY, STATE_LABELS } from "../content/en";
import {
  ATLAS_FOLDED_AGENTS,
  ATLAS_MISSION,
  ATLAS_VISIBLE_AGENTS,
  type AgentState,
} from "../demo/atlas";
import { collectPaged } from "../demo/pages";
import {
  getAgentById,
  getAgentReconnectOverlay,
  getStateCounts,
  type ExampleAction,
  type ExampleState,
} from "../demo/scenario";
import { AgentStateIcon, ReconnectIcon } from "../components/Icons";
import {
  computeTreeLayout,
  cullVisibleNodes,
  getAncestryIds,
  getNextAgentByKey,
  getZoomLod,
} from "./layout";
import { Outline } from "./Outline";

interface AgentTreeProps {
  state: ExampleState;
  dispatch: (action: ExampleAction) => void;
  compact?: boolean;
}

const FOLDED_PAGE_SIZE = 10;
const STATE_ORDER: readonly AgentState[] = [
  "running",
  "waiting",
  "needs_you",
  "queued",
  "done",
  "failed",
  "stopped",
];

export function AgentTree({ state, dispatch, compact = false }: AgentTreeProps) {
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const foldedButtonRef = useRef<HTMLButtonElement | null>(null);

  const layout = useMemo(() => computeTreeLayout(ATLAS_VISIBLE_AGENTS), []);
  const lod = getZoomLod(state.treeZoom);
  const ancestry = useMemo(
    () => getAncestryIds(ATLAS_VISIBLE_AGENTS, state.selectedAgentId),
    [state.selectedAgentId],
  );
  const stateCounts = useMemo(() => getStateCounts(), []);
  const selectedAgent = getAgentById(state.selectedAgentId);
  const selectedOverlay = getAgentReconnectOverlay(selectedAgent, state);

  const visibleNodes = useMemo(
    () =>
      cullVisibleNodes(layout.nodes, {
        x: 0,
        y: 0,
        width: layout.width / Math.max(0.35, state.treeZoom),
        height: layout.height / Math.max(0.35, state.treeZoom),
      }),
    [layout, state.treeZoom],
  );

  const foldedPage = useMemo(
    () => collectPaged(ATLAS_FOLDED_AGENTS, state.foldedPagesLoaded, FOLDED_PAGE_SIZE),
    [state.foldedPagesLoaded],
  );

  const handleNodeKeyDown = (agentId: string, event: React.KeyboardEvent<HTMLButtonElement>) => {
    if (
      event.key === "ArrowLeft" ||
      event.key === "ArrowRight" ||
      event.key === "ArrowUp" ||
      event.key === "ArrowDown"
    ) {
      const nextId = getNextAgentByKey(ATLAS_VISIBLE_AGENTS, agentId, event.key);
      if (nextId) {
        event.preventDefault();
        dispatch({ type: "select_agent", agentId: nextId });
        const target = viewportRef.current?.querySelector<HTMLButtonElement>(
          `button[data-agent-id="${nextId}"]`,
        );
        target?.focus();
      }
    } else if (event.key === "Escape") {
      dispatch({ type: "select_agent", agentId: "coordinator" });
    }
  };

  return (
    <div className="module-shell" aria-label={COPY.tree.canvasLabel}>
      <div className="module-bar">
        <div className="module-bar-left">
          <span className="example-tag mono">{COPY.interactiveBadge}</span>
          <span className="mission-name">{ATLAS_MISSION.name}</span>
          <span className="mission-meta mono">
            {ATLAS_MISSION.totalAgents} agents · {ATLAS_MISSION.unresolvedRequests} needs you
          </span>
        </div>
        <div className="module-bar-actions">
          <div className="segmented" role="group" aria-label="Tree view mode">
            <button
              type="button"
              className={`seg-btn${state.treeViewMode === "canvas" ? " is-active" : ""}`}
              aria-pressed={state.treeViewMode === "canvas"}
              onClick={() => dispatch({ type: "set_tree_view", mode: "canvas" })}
            >
              {COPY.tree.viewCanvas}
            </button>
            <button
              type="button"
              className={`seg-btn${state.treeViewMode === "outline" ? " is-active" : ""}`}
              aria-pressed={state.treeViewMode === "outline"}
              onClick={() => dispatch({ type: "set_tree_view", mode: "outline" })}
            >
              {COPY.tree.viewOutline}
            </button>
          </div>

          <button
            type="button"
            className={`btn-ghost${state.outageOverlayActive ? " is-warn" : ""}`}
            aria-pressed={state.outageOverlayActive}
            onClick={() => dispatch({ type: "toggle_outage_overlay" })}
          >
            <ReconnectIcon size={13} />
            {state.outageOverlayActive ? COPY.tree.clearOutage : COPY.tree.simulateOutage}
          </button>

          {state.treeViewMode === "canvas" ? (
            <div className="zoom-controls" role="group" aria-label="Zoom controls">
              <button
                type="button"
                className="btn-icon"
                aria-label={COPY.tree.zoomOut}
                onClick={() =>
                  dispatch({ type: "set_tree_zoom", zoom: state.treeZoom - 0.15 })
                }
              >
                −
              </button>
              <button
                type="button"
                className="btn-ghost mono"
                onClick={() => dispatch({ type: "set_tree_zoom", zoom: 1 })}
              >
                {COPY.tree.fit} {Math.round(state.treeZoom * 100)}%
              </button>
              <button
                type="button"
                className="btn-icon"
                aria-label={COPY.tree.zoomIn}
                onClick={() =>
                  dispatch({ type: "set_tree_zoom", zoom: state.treeZoom + 0.15 })
                }
              >
                +
              </button>
            </div>
          ) : null}
        </div>
      </div>

      <div className="state-strip" aria-label="Mission agent state counts">
        {STATE_ORDER.map((st) => (
          <span key={st} className={`state-chip state-text-${st} mono`}>
            <AgentStateIcon state={st} size={13} />
            <span>{STATE_LABELS[st]}</span>
            <span className="state-count">{stateCounts[st]}</span>
          </span>
        ))}
        {state.outageOverlayActive ? (
          <span className="reconnect-pill mono" role="status">
            <ReconnectIcon size={12} />
            Reconnecting · attempt 2 · 0 failed cascade
          </span>
        ) : null}
      </div>

      {state.treeViewMode === "outline" ? (
        <Outline state={state} dispatch={dispatch} />
      ) : (
        <div
          ref={viewportRef}
          className={`tree-viewport${compact ? " is-compact" : ""}`}
          tabIndex={0}
          aria-label="Scrollable left-to-right agent tree canvas"
        >
          <div
            className="tree-stage"
            style={{
              width: `${Math.round(layout.width * state.treeZoom)}px`,
              height: `${Math.round(layout.height * state.treeZoom)}px`,
            }}
          >
            <div
              className="tree-world"
              style={{
                width: `${layout.width}px`,
                height: `${layout.height}px`,
                transform: `scale(${state.treeZoom})`,
                transformOrigin: "0 0",
              }}
            >
              <svg
                className="tree-edges"
                width={layout.width}
                height={layout.height}
                viewBox={`0 0 ${layout.width} ${layout.height}`}
                aria-hidden="true"
              >
                {layout.edges.map((edge) => {
                  const isActivePath =
                    ancestry.has(edge.fromId) && ancestry.has(edge.toId);
                  return (
                    <path
                      key={edge.id}
                      d={edge.d}
                      fill="none"
                      stroke={isActivePath ? "var(--path)" : "var(--edge-idle)"}
                      strokeWidth={isActivePath ? 2 : 1.25}
                      strokeOpacity={isActivePath ? 1 : 0.72}
                    />
                  );
                })}
              </svg>

              {visibleNodes.map((node) => {
                const { agent } = node;
                const isSelected = state.selectedAgentId === agent.id;
                const isHovered = state.hoveredAgentId === agent.id;
                const overlay = getAgentReconnectOverlay(agent, state);
                const showTray = (isHovered || isSelected) && lod === "full";

                return (
                  <div
                    key={agent.id}
                    className="tree-node-wrap"
                    style={{
                      left: `${node.x}px`,
                      top: `${node.y}px`,
                      width: `${node.width}px`,
                      height: `${node.height}px`,
                    }}
                    onMouseEnter={() => dispatch({ type: "hover_agent", agentId: agent.id })}
                    onMouseLeave={() => dispatch({ type: "hover_agent", agentId: null })}
                  >
                    <button
                      type="button"
                      data-agent-id={agent.id}
                      className={`tree-card lod-${lod}${isSelected ? " is-selected" : ""}${overlay ? " has-overlay" : ""}`}
                      aria-pressed={isSelected}
                      aria-label={`${agent.title}, ${agent.role}, ${STATE_LABELS[agent.state]}${overlay ? `, Reconnecting attempt ${overlay.attempt}` : ""}`}
                      onClick={() => dispatch({ type: "select_agent", agentId: agent.id })}
                      onKeyDown={(event) => handleNodeKeyDown(agent.id, event)}
                    >
                      <div className="tree-card-top">
                        <span className={`state-badge state-${agent.state}`}>
                          <AgentStateIcon state={agent.state} size={13} />
                        </span>
                        <span className="tree-card-role mono">{agent.role}</span>
                      </div>

                      {lod !== "semantic" ? (
                        <div className="tree-card-title">{agent.title}</div>
                      ) : (
                        <div className="tree-card-semantic mono">
                          {STATE_LABELS[agent.state]}
                        </div>
                      )}

                      {lod === "full" ? (
                        <div className="tree-card-foot mono">
                          {overlay ? (
                            <span className="tree-card-reconnect">
                              <ReconnectIcon size={11} />
                              Reconnecting · #{overlay.attempt}
                            </span>
                          ) : agent.blockingRequestId ? (
                            <span className="state-text-needs_you">
                              Question · {agent.blockingRequestId}
                            </span>
                          ) : agent.foldedCount ? (
                            <span className="tree-card-folded">
                              +{agent.foldedCount} folded
                            </span>
                          ) : (
                            <span>{agent.machine}</span>
                          )}
                        </div>
                      ) : null}
                    </button>

                    {showTray ? (
                      <div
                        className="node-tray"
                        role="toolbar"
                        aria-label={`Actions for ${agent.title}`}
                      >
                        <button
                          type="button"
                          className="tray-btn mono"
                          onClick={() => dispatch({ type: "select_agent", agentId: agent.id })}
                        >
                          {agent.blockingRequestId
                            ? COPY.tree.trayQuestion
                            : COPY.tree.trayInspect}
                        </button>
                        {agent.foldedCount ? (
                          <button
                            type="button"
                            className="tray-btn mono"
                            onClick={() =>
                              dispatch({
                                type: "toggle_folded",
                                expanded: !state.foldedExpanded,
                              })
                            }
                          >
                            {state.foldedExpanded
                              ? COPY.tree.foldedCollapse
                              : COPY.tree.foldedExpand(agent.foldedCount)}
                          </button>
                        ) : (
                          <span className="tray-meta mono">{agent.costUsd}</span>
                        )}
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          </div>
        </div>
      )}

      <div className="folded-bar">
        <button
          ref={foldedButtonRef}
          type="button"
          className="btn-ghost mono"
          aria-expanded={state.foldedExpanded}
          onClick={() => {
            dispatch({ type: "toggle_folded", expanded: !state.foldedExpanded });
            if (state.foldedExpanded) {
              foldedButtonRef.current?.focus();
            }
          }}
        >
          {state.foldedExpanded
            ? COPY.tree.foldedCollapse
            : `${COPY.tree.foldedExpand(ATLAS_MISSION.foldedCount)} milestones`}
        </button>
        <span className="folded-note mono">
          8 active visible + 118 folded = 126 unique agents
        </span>
      </div>

      {state.foldedExpanded ? (
        <div className="folded-deck" aria-label="Folded milestone agents">
          <div className="folded-deck-head mono">
            <span>
              Showing {foldedPage.startIndex}–{foldedPage.endIndex} of {foldedPage.total} folded
              milestones (opaque cursor pagination)
            </span>
            <button
              type="button"
              className="btn-ghost mono"
              onClick={() => {
                dispatch({ type: "toggle_folded", expanded: false });
                foldedButtonRef.current?.focus();
              }}
            >
              {COPY.tree.foldedCollapse}
            </button>
          </div>
          <div className="folded-list">
            {foldedPage.items.map((item) => {
              const isSelected = state.selectedAgentId === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  className={`folded-item${isSelected ? " is-selected" : ""}`}
                  aria-pressed={isSelected}
                  onClick={() => dispatch({ type: "select_agent", agentId: item.id })}
                >
                  <span className={`state-badge state-${item.state}`}>
                    <AgentStateIcon state={item.state} size={13} />
                  </span>
                  <span className="folded-item-title">{item.title}</span>
                  <span className="folded-item-ref mono">{item.evidenceRef}</span>
                  <span className={`mono state-text-${item.state}`}>
                    {STATE_LABELS[item.state]}
                  </span>
                </button>
              );
            })}
          </div>
          {foldedPage.hasMore ? (
            <div className="folded-more">
              <button
                type="button"
                className="btn-ghost mono"
                onClick={() => dispatch({ type: "load_more_folded" })}
              >
                {COPY.tree.showMore} ({foldedPage.total - foldedPage.endIndex} remaining)
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      <div className="agent-detail" aria-live="polite">
        <div className="agent-detail-head">
          <div className="agent-detail-title-group">
            <span className={`state-badge state-${selectedAgent.state}`}>
              <AgentStateIcon state={selectedAgent.state} size={15} />
            </span>
            <h3 className="agent-detail-title">{selectedAgent.title}</h3>
            <span className="detail-pill mono">{selectedAgent.role}</span>
            <span className={`detail-pill mono state-text-${selectedAgent.state}`}>
              {STATE_LABELS[selectedAgent.state]}
            </span>
            {selectedOverlay ? (
              <span className="reconnect-pill mono">
                <ReconnectIcon size={12} />
                Reconnecting · attempt {selectedOverlay.attempt} · last ok{" "}
                {selectedOverlay.lastOkSecsAgo}s ago
              </span>
            ) : null}
          </div>
          <span className="mono detail-cost">{selectedAgent.costUsd}</span>
        </div>

        <p className="agent-detail-summary">{selectedAgent.summary}</p>

        {selectedAgent.blockingQuestion ? (
          <div className="blocking-box">
            <span className="mono state-text-needs_you">
              Needs you · {selectedAgent.blockingRequestId}
            </span>
            <p>{selectedAgent.blockingQuestion}</p>
          </div>
        ) : null}

        <dl className="agent-meta-grid mono">
          <div>
            <dt>Account pin</dt>
            <dd>{selectedAgent.accountPin}</dd>
          </div>
          <div>
            <dt>Machine</dt>
            <dd>{selectedAgent.machine}</dd>
          </div>
          <div>
            <dt>Route ID</dt>
            <dd>{selectedAgent.routeId}</dd>
          </div>
          {selectedAgent.evidenceRef ? (
            <div>
              <dt>Evidence</dt>
              <dd>{selectedAgent.evidenceRef}</dd>
            </div>
          ) : null}
        </dl>
      </div>
    </div>
  );
}
