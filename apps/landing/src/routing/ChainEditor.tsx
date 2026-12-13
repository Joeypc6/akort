import { useState } from "react";
import { AVAILABLE_ROUTE_CANDIDATES, type FailbackPolicy } from "../demo/atlas";
import type { ExampleAction, ExampleState } from "../demo/scenario";

interface ChainEditorProps {
  state: ExampleState;
  dispatch: (action: ExampleAction) => void;
}

const FAILBACK_OPTIONS: readonly {
  value: FailbackPolicy;
  label: string;
  detail: string;
}[] = [
  {
    value: "NewAgentsImmediately",
    label: "NewAgentsImmediately (default)",
    detail: "New launches return to primary on recovery; existing pins stay intact.",
  },
  {
    value: "NextTurn",
    label: "NextTurn",
    detail: "Switches eligible work back to primary at the next safe turn boundary.",
  },
  {
    value: "Manual",
    label: "Manual",
    detail: "Requires explicit operator confirmation before moving active work back.",
  },
];

export function ChainEditor({ state, dispatch }: ChainEditorProps) {
  const { draftPolicy, appliedPolicy, policyError, policyConflictRevision } = state;
  const [selectedCandidateId, setSelectedCandidateId] = useState(
    AVAILABLE_ROUTE_CANDIDATES[4]!.id,
  );

  const isDirty = JSON.stringify(draftPolicy) !== JSON.stringify(appliedPolicy);

  return (
    <div className="chain-editor">
      <div className="policy-header">
        <div>
          <span className="mono detail-label">
            Scoped FallbackPolicy · rev {appliedPolicy.revision}
          </span>
          <p className="policy-source mono">{appliedPolicy.winningLabel}</p>
        </div>
        <div className="policy-header-actions">
          <button
            type="button"
            className="btn-ghost mono"
            onClick={() => dispatch({ type: "policy_simulate_conflict" })}
          >
            Simulate conflict
          </button>
          {policyConflictRevision !== null ? (
            <button
              type="button"
              className="btn-ghost is-warn mono"
              onClick={() => dispatch({ type: "policy_reload_after_conflict" })}
            >
              Reload rev {policyConflictRevision}
            </button>
          ) : null}
        </div>
      </div>

      {policyError ? (
        <div className="policy-error mono" role="alert">
          {policyError}
        </div>
      ) : null}

      <div className="chain-grid">
        <div className="chain-column">
          <h4 className="subpanel-title">Tier 2 ordered FallbackChain</h4>
          <p className="subpanel-note">
            Evaluated only after Tier 1 same-harness pool exhaustion. Edits apply to new
            assignments in this local draft.
          </p>

          <ol className="chain-list">
            {draftPolicy.chain.map((entry, idx) => (
              <li key={entry.id} className="chain-item">
                <div className="chain-item-rank mono">#{idx + 1}</div>
                <div className="chain-item-info">
                  <div className="chain-item-title">
                    {entry.harness} · {entry.model}{" "}
                    <span className="chain-pool mono">[{entry.pool}]</span>
                  </div>
                  <div className="chain-item-meta mono">
                    Effort: {entry.effort}
                    {entry.localMeta ? ` · ${entry.localMeta}` : ""}
                  </div>
                </div>
                <div className="chain-item-actions">
                  <button
                    type="button"
                    className="btn-icon"
                    aria-label={`Move ${entry.harness} ${entry.model} up`}
                    disabled={idx === 0}
                    onClick={() =>
                      dispatch({ type: "chain_move", entryId: entry.id, direction: -1 })
                    }
                  >
                    ↑
                  </button>
                  <button
                    type="button"
                    className="btn-icon"
                    aria-label={`Move ${entry.harness} ${entry.model} down`}
                    disabled={idx === draftPolicy.chain.length - 1}
                    onClick={() =>
                      dispatch({ type: "chain_move", entryId: entry.id, direction: 1 })
                    }
                  >
                    ↓
                  </button>
                  <button
                    type="button"
                    className="btn-ghost mono"
                    onClick={() => {
                      const candidate = AVAILABLE_ROUTE_CANDIDATES.find(
                        (c) => c.id === selectedCandidateId,
                      );
                      if (candidate) {
                        dispatch({
                          type: "chain_replace",
                          entryId: entry.id,
                          replacement: candidate,
                        });
                      }
                    }}
                  >
                    Replace
                  </button>
                  <button
                    type="button"
                    className="btn-ghost mono"
                    aria-label={`Remove ${entry.harness} ${entry.model}`}
                    onClick={() => dispatch({ type: "chain_remove", entryId: entry.id })}
                  >
                    Remove
                  </button>
                </div>
              </li>
            ))}
          </ol>

          <div className="chain-add-bar">
            <label className="sr-only" htmlFor="chain-candidate">
              Route candidate
            </label>
            <select
              id="chain-candidate"
              className="select-input mono"
              value={selectedCandidateId}
              onChange={(event) => setSelectedCandidateId(event.target.value)}
            >
              {AVAILABLE_ROUTE_CANDIDATES.map((candidate) => (
                <option key={candidate.id} value={candidate.id}>
                  {candidate.harness} {candidate.model} [{candidate.pool}]
                </option>
              ))}
            </select>
            <button
              type="button"
              className="btn-ghost mono"
              onClick={() => {
                const candidate = AVAILABLE_ROUTE_CANDIDATES.find(
                  (c) => c.id === selectedCandidateId,
                );
                if (candidate) {
                  dispatch({ type: "chain_add", entry: candidate });
                }
              }}
            >
              Add route
            </button>
          </div>

          <div className="chain-save-bar">
            <button
              type="button"
              className="btn-ghost mono"
              disabled={!isDirty}
              onClick={() => dispatch({ type: "policy_cancel" })}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn-outline-accent mono"
              disabled={!isDirty && policyConflictRevision === null}
              onClick={() => dispatch({ type: "policy_save" })}
            >
              Save local draft
            </button>
          </div>
        </div>

        <div className="policy-controls-column">
          <div className="subpanel">
            <h4 className="subpanel-title">Fallback triggers</h4>
            <div className="trigger-list">
              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={draftPolicy.triggers.onMacroQuota}
                  onChange={() =>
                    dispatch({ type: "toggle_trigger_flag", flag: "onMacroQuota" })
                  }
                />
                <span className="mono">on_macro_quota</span>
                <span className="trigger-hint">Roll after Tier 1 macro exhaustion</span>
              </label>

              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={draftPolicy.triggers.onModelError}
                  onChange={() =>
                    dispatch({ type: "toggle_trigger_flag", flag: "onModelError" })
                  }
                />
                <span className="mono">on_model_error</span>
                <span className="trigger-hint">Pre-execution model rejection only</span>
              </label>

              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={draftPolicy.triggers.onOfflineUseLocal}
                  onChange={() =>
                    dispatch({ type: "toggle_trigger_flag", flag: "onOfflineUseLocal" })
                  }
                />
                <span className="mono">on_offline_use_local</span>
                <span className="trigger-hint">Opt-in Local /v1 when host is offline</span>
              </label>

              <div className="outage-secs-row">
                <label htmlFor="outage-secs" className="mono">
                  on_provider_outage_after_secs
                </label>
                <div className="outage-secs-controls">
                  <input
                    id="outage-secs"
                    type="number"
                    min={1}
                    max={600}
                    className="number-input mono"
                    placeholder="Disabled"
                    value={draftPolicy.triggers.onProviderOutageAfterSecs ?? ""}
                    onChange={(event) => {
                      const raw = event.target.value.trim();
                      if (raw === "") {
                        dispatch({ type: "set_trigger_outage_secs", secs: null });
                      } else {
                        const parsed = Number.parseInt(raw, 10);
                        dispatch({
                          type: "set_trigger_outage_secs",
                          secs: Number.isFinite(parsed) ? parsed : null,
                        });
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="btn-ghost mono"
                    onClick={() =>
                      dispatch({
                        type: "set_trigger_outage_secs",
                        secs:
                          draftPolicy.triggers.onProviderOutageAfterSecs === null ? 45 : null,
                      })
                    }
                  >
                    {draftPolicy.triggers.onProviderOutageAfterSecs === null
                      ? "Enable 45s"
                      : "Disable"}
                  </button>
                </div>
              </div>
            </div>
          </div>

          <fieldset className="subpanel failback-fieldset">
            <legend className="subpanel-title">Automatic failback (FailbackPolicy)</legend>
            {FAILBACK_OPTIONS.map((option) => (
              <label key={option.value} className="radio-row">
                <input
                  type="radio"
                  name="failback-policy"
                  value={option.value}
                  checked={appliedPolicy.failback === option.value}
                  onChange={() =>
                    dispatch({ type: "set_failback_policy", policy: option.value })
                  }
                />
                <span>
                  <span className="mono radio-title">{option.label}</span>
                  <span className="radio-detail">{option.detail}</span>
                </span>
              </label>
            ))}
          </fieldset>
        </div>
      </div>
    </div>
  );
}
