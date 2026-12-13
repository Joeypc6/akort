import { COPY } from "../content/en";
import { INITIAL_CODEX_POOL, INITIAL_ROLLOVER_HISTORY } from "../demo/atlas";
import type { ExampleAction, ExampleState } from "../demo/scenario";
import { ChainEditor } from "./ChainEditor";
import { Recovery } from "./Recovery";

interface RoutingStoryProps {
  state: ExampleState;
  dispatch: (action: ExampleAction) => void;
}

export function RoutingStory({ state, dispatch }: RoutingStoryProps) {
  return (
    <div className="module-shell">
      <div className="module-bar">
        <div className="module-bar-left">
          <span className="example-tag mono">{COPY.interactiveBadge}</span>
          <div className="segmented" role="tablist" aria-label="Routing & Accounts views">
            <button
              type="button"
              role="tab"
              aria-selected={state.routingTab === "pools"}
              className={`seg-btn${state.routingTab === "pools" ? " is-active" : ""}`}
              onClick={() => dispatch({ type: "set_routing_tab", tab: "pools" })}
            >
              {COPY.routing.tabPools}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={state.routingTab === "policy"}
              className={`seg-btn${state.routingTab === "policy" ? " is-active" : ""}`}
              onClick={() => dispatch({ type: "set_routing_tab", tab: "policy" })}
            >
              {COPY.routing.tabPolicy}
            </button>
          </div>
        </div>
        <div className="module-bar-actions">
          <button
            type="button"
            className="btn-ghost mono"
            onClick={() => dispatch({ type: "reset" })}
          >
            {COPY.routing.resetStep}
          </button>
        </div>
      </div>

      {state.routingTab === "pools" ? (
        <div className="pools-panel" role="tabpanel" aria-label="Account pools">
          <div className="pools-top">
            <div>
              <span className="mono detail-label">
                Tier 1 sticky cache-affinity · Agent: Map view (Codex)
              </span>
              <h3 className="pools-title">
                Pinned to Codex GPT-5 · North (pin gen #2)
              </h3>
              <p className="pools-note">
                Healthy assignments stay pinned across turns and burst retries. Only confirmed
                macro quota exhaustion rolls once to an eligible same-harness account at a
                reconciled boundary.
              </p>
            </div>
            <button
              type="button"
              className={`btn-ghost mono${state.burst429Active ? " is-warn" : ""}`}
              aria-pressed={state.burst429Active}
              onClick={() => dispatch({ type: "toggle_burst_429" })}
            >
              {state.burst429Active ? "Clear burst 429" : "Simulate micro-429"}
            </button>
          </div>

          {state.burst429Active ? (
            <div className="reconnect-banner mono" role="status">
              Burst 429 on Codex · North · retry-after 6s · Pin gen #2 preserved (no rollover,
              prefix cache kept warm)
            </div>
          ) : null}

          <div className="pool-table-wrap">
            <table className="pool-table mono">
              <thead>
                <tr>
                  <th scope="col">Account</th>
                  <th scope="col">State</th>
                  <th scope="col">Pin gen</th>
                  <th scope="col">5h headroom</th>
                  <th scope="col">5h reset</th>
                  <th scope="col">Weekly reset</th>
                  <th scope="col">Sample age</th>
                  <th scope="col">Recorded spend</th>
                </tr>
              </thead>
              <tbody>
                {INITIAL_CODEX_POOL.map((member) => (
                  <tr key={member.id}>
                    <td>{member.account}</td>
                    <td>
                      <span className={`pool-status status-${member.status}`}>
                        {member.status}
                      </span>
                    </td>
                    <td>#{member.pinGeneration}</td>
                    <td>
                      {member.headroomPct === null
                        ? "Unknown telemetry"
                        : `${member.headroomPct}%`}
                    </td>
                    <td>{member.fiveHourReset}</td>
                    <td>{member.weeklyReset}</td>
                    <td>{member.sampleAgeSecs}s ago</td>
                    <td>{member.spentUsd}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          <div className="rollover-history">
            <h4 className="subpanel-title">Rollover history</h4>
            <ul className="rollover-list">
              {INITIAL_ROLLOVER_HISTORY.map((ev) => (
                <li key={ev.id} className="rollover-item">
                  <span className="rollover-time mono">{ev.time}</span>
                  <div>
                    <div className="rollover-route mono">
                      {ev.from} → {ev.to}
                    </div>
                    <div className="rollover-reason">{ev.reason}</div>
                    <div className="rollover-boundary mono">{ev.boundary}</div>
                  </div>
                </li>
              ))}
            </ul>
          </div>
        </div>
      ) : (
        <div role="tabpanel" aria-label="Roles & guidelines">
          <ChainEditor state={state} dispatch={dispatch} />
        </div>
      )}

      <Recovery state={state} dispatch={dispatch} />
    </div>
  );
}
