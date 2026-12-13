import { COPY } from "../content/en";
import { ROUTING_STEPS } from "../demo/atlas";
import {
  getEffectiveRouteForStep,
  type ExampleAction,
  type ExampleState,
} from "../demo/scenario";
import { ReconnectIcon } from "../components/Icons";

interface RecoveryProps {
  state: ExampleState;
  dispatch: (action: ExampleAction) => void;
}

export function Recovery({ state, dispatch }: RecoveryProps) {
  const step = ROUTING_STEPS[state.routingStepIndex]!;
  const effectiveRoute = getEffectiveRouteForStep(state);
  const outageSecs = state.appliedPolicy.triggers.onProviderOutageAfterSecs;

  return (
    <div className="recovery-panel">
      <div className="recovery-head">
        <div>
          <span className="mono detail-label">
            {state.offlineScene
              ? "Offline local opt-in scene"
              : `Outage & failback timeline · Step ${state.routingStepIndex + 1} of ${ROUTING_STEPS.length}`}
          </span>
          <h4 className="recovery-title">
            {state.offlineScene ? "Host offline · Local /v1 evaluation" : step.label}
          </h4>
        </div>

        <div className="recovery-actions">
          <button
            type="button"
            className="btn-ghost mono"
            onClick={() => dispatch({ type: "toggle_offline_scene" })}
          >
            {state.offlineScene ? COPY.routing.exitOffline : COPY.routing.offlineToggle}
          </button>
          {!state.offlineScene ? (
            <>
              <button
                type="button"
                className="btn-ghost mono"
                disabled={state.routingStepIndex === 0}
                onClick={() => dispatch({ type: "step_routing", delta: -1 })}
              >
                {COPY.routing.prevStep}
              </button>
              <button
                type="button"
                className="btn-ghost mono"
                disabled={state.routingStepIndex === ROUTING_STEPS.length - 1}
                onClick={() => dispatch({ type: "step_routing", delta: 1 })}
              >
                {COPY.routing.nextStep}
              </button>
            </>
          ) : null}
        </div>
      </div>

      {!state.offlineScene ? (
        <ol className="step-rail" aria-label="Outage and recovery steps">
          {ROUTING_STEPS.map((s, idx) => (
            <li key={s.id}>
              <button
                type="button"
                className={`step-pill mono${idx === state.routingStepIndex ? " is-active" : ""}`}
                aria-current={idx === state.routingStepIndex ? "step" : undefined}
                onClick={() => dispatch({ type: "set_routing_step", index: idx })}
              >
                <span>{idx + 1}.</span> {s.label}
              </button>
            </li>
          ))}
        </ol>
      ) : null}

      <div className="recovery-body">
        {!state.offlineScene && step.overlay ? (
          <div className="reconnect-banner mono" role="status">
            <ReconnectIcon size={14} />
            <span>
              Reconnecting · attempt {step.overlay.attempt} · Probe failing · last ok{" "}
              {step.overlay.lastOkSecsAgo}s ago
            </span>
          </div>
        ) : null}

        <dl className="recovery-grid mono">
          <div>
            <dt>Active route</dt>
            <dd>{effectiveRoute}</dd>
          </div>
          <div>
            <dt>Previous pin</dt>
            <dd>{state.offlineScene ? "Claude Opus [Team] (unreachable)" : step.previousRoute}</dd>
          </div>
          <div>
            <dt>Threshold</dt>
            <dd>
              {outageSecs === null
                ? "Disabled (original pin held on outage)"
                : `${outageSecs}s sustained outage`}
            </dd>
          </div>
          <div>
            <dt>Failback policy</dt>
            <dd>{state.appliedPolicy.failback}</dd>
          </div>
        </dl>

        <p className="recovery-explain">
          {state.offlineScene
            ? state.appliedPolicy.triggers.onOfflineUseLocal
              ? "Host confirmed offline. New launches route to Local /v1 (vLLM · Studio) · Qwen4-35B-A3B (3/4 slots · 89% cache). Full slots queue safely without failing active siblings."
              : "Host confirmed offline and on_offline_use_local is disabled. New launches enter Queued with reason and wait for connectivity."
            : outageSecs === null &&
                (step.id === "threshold_reached" || step.id === "alternate_route")
              ? "Outage threshold is disabled in your policy draft. Akort keeps the original Claude Opus [Team] pin held rather than switching."
              : step.explanation}
        </p>

        <p className="recovery-sibling mono">{step.siblingNote}</p>

        {!state.offlineScene && step.id === "primary_healthy" ? (
          <div className="failback-confirm-bar">
            {state.appliedPolicy.failback === "NextTurn" && !state.failbackTurnApplied ? (
              <button
                type="button"
                className="btn-outline-accent mono"
                onClick={() => dispatch({ type: "advance_next_turn" })}
              >
                Next turn (switch at safe boundary)
              </button>
            ) : null}
            {state.appliedPolicy.failback === "Manual" && !state.manualSwitchConfirmed ? (
              <button
                type="button"
                className="btn-outline-accent mono"
                onClick={() => dispatch({ type: "confirm_manual_failback" })}
              >
                Switch now (confirm Manual failback)
              </button>
            ) : null}
          </div>
        ) : null}
      </div>

      {state.pausedLeadIds.length > 0 ? (
        <div className="paused-banner" role="status" aria-live="polite">
          <span className="mono">
            Connection restored · {state.pausedLeadIds.length} leads paused (Location stream,
            Client)
          </span>
          <button
            type="button"
            className="btn-ghost mono"
            onClick={() => dispatch({ type: "resume_paused_leads" })}
          >
            Resume all
          </button>
        </div>
      ) : state.resumeReceiptNote ? (
        <div className="paused-banner is-resolved mono" role="status">
          {state.resumeReceiptNote}
        </div>
      ) : null}
    </div>
  );
}
