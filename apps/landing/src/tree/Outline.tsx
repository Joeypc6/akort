import { STATE_LABELS } from "../content/en";
import { ATLAS_VISIBLE_AGENTS, type ExampleAgent } from "../demo/atlas";
import { getAgentReconnectOverlay, type ExampleAction, type ExampleState } from "../demo/scenario";
import { AgentStateIcon, ReconnectIcon } from "../components/Icons";
import { getNextAgentByKey } from "./layout";

interface OutlineProps {
  state: ExampleState;
  dispatch: (action: ExampleAction) => void;
}

function buildOrderedOutline(agents: readonly ExampleAgent[]): readonly ExampleAgent[] {
  const result: ExampleAgent[] = [];
  function visit(parentId: string | null) {
    for (const agent of agents) {
      if (agent.parentId === parentId) {
        result.push(agent);
        visit(agent.id);
      }
    }
  }
  visit(null);
  return result;
}

const ORDERED_VISIBLE = buildOrderedOutline(ATLAS_VISIBLE_AGENTS);

export function Outline({ state, dispatch }: OutlineProps) {
  return (
    <div className="tree-outline" role="tree" aria-label="Atlas live courier tracking outline">
      {ORDERED_VISIBLE.map((agent) => {
        const selected = state.selectedAgentId === agent.id;
        const overlay = getAgentReconnectOverlay(agent, state);
        return (
          <button
            key={agent.id}
            type="button"
            role="treeitem"
            aria-selected={selected}
            aria-level={agent.depth + 1}
            className={`outline-row${selected ? " is-selected" : ""}`}
            style={{ paddingInlineStart: `${12 + agent.depth * 20}px` }}
            onClick={() => dispatch({ type: "select_agent", agentId: agent.id })}
            onKeyDown={(event) => {
              if (
                event.key === "ArrowLeft" ||
                event.key === "ArrowRight" ||
                event.key === "ArrowUp" ||
                event.key === "ArrowDown"
              ) {
                const nextId = getNextAgentByKey(ATLAS_VISIBLE_AGENTS, agent.id, event.key);
                if (nextId) {
                  event.preventDefault();
                  dispatch({ type: "select_agent", agentId: nextId });
                }
              } else if (event.key === "Escape") {
                dispatch({ type: "select_agent", agentId: "coordinator" });
              }
            }}
          >
            <span className={`state-badge state-${agent.state}`}>
              <AgentStateIcon state={agent.state} size={14} />
              <span className="sr-only">{STATE_LABELS[agent.state]}</span>
            </span>
            <span className="outline-title">{agent.title}</span>
            <span className="outline-role mono">{agent.role}</span>
            <span className="outline-pin mono">{agent.accountPin}</span>
            {overlay ? (
              <span className="reconnect-pill mono">
                <ReconnectIcon size={12} />
                Reconnecting · attempt {overlay.attempt}
              </span>
            ) : (
              <span className={`outline-state mono state-text-${agent.state}`}>
                {STATE_LABELS[agent.state]}
              </span>
            )}
          </button>
        );
      })}
    </div>
  );
}
