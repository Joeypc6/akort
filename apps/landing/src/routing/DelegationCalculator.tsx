import { useId, useState } from "react";
import { COPY } from "../content/en";
import {
  computeDelegationComparison,
  DELEGATION_DEFAULTS,
  DELEGATION_LIMITS,
  DELEGATION_RATES,
  formatPercent,
  formatSignedUsd,
  formatTokens,
  formatUsd,
  type BaselineCeiling,
  type DelegationComparison,
  type DelegationInput,
  type RoutingMode,
} from "./delegationMath";

export interface DeltaReadout {
  direction: "lower" | "higher" | "same";
  percentText: string;
  label: string;
}

export function getHeadlineDeltaReadouts(result: DelegationComparison): {
  cost: DeltaReadout;
  compactionsAvoided: number;
} {
  const copy = COPY.routing.calculator;

  const cost: DeltaReadout =
    result.costDeltaUsd > 0
      ? {
          direction: "lower",
          percentText: formatPercent(result.costDeltaPct),
          label: copy.costLowerLabel(formatUsd(result.costDeltaUsd)),
        }
      : result.teamCostsMore
        ? {
            direction: "higher",
            percentText: formatPercent(Math.abs(result.costDeltaPct)),
            label: copy.costHigherLabel(formatUsd(Math.abs(result.costDeltaUsd))),
          }
        : {
            direction: "same",
            percentText: "0%",
            label: copy.costSameLabel,
          };

  return { cost, compactionsAvoided: result.compactionsAvoided };
}

const CEILING_ORDER: readonly BaselineCeiling[] = ["compact200k", "extended367k", "window1m"];
const ROUTING_ORDER: readonly RoutingMode[] = ["sameModel", "roleRouted"];

export interface DelegationCalculatorProps {
  initialInput?: DelegationInput;
}

export function DelegationCalculator({
  initialInput = DELEGATION_DEFAULTS,
}: DelegationCalculatorProps) {
  const [input, setInput] = useState<DelegationInput>(initialInput);
  const agentsId = useId();
  const callsId = useId();
  const growthId = useId();
  const ceilingGroupId = useId();
  const routingGroupId = useId();

  const copy = COPY.routing.calculator;
  const result = computeDelegationComparison(input);
  const headlines = getHeadlineDeltaReadouts(result);
  const isDefault =
    input.scopedAgents === DELEGATION_DEFAULTS.scopedAgents &&
    input.callsPerAgent === DELEGATION_DEFAULTS.callsPerAgent &&
    input.growthPerAgentK === DELEGATION_DEFAULTS.growthPerAgentK &&
    input.baselineCeiling === DELEGATION_DEFAULTS.baselineCeiling &&
    input.routingMode === DELEGATION_DEFAULTS.routingMode;

  const maxCost = Math.max(result.single.estimatedCostUsd, result.team.estimatedCostUsd, 0.01);
  const singleBarWidthPct = Math.min(
    100,
    Math.max(4, (result.single.estimatedCostUsd / maxCost) * 100),
  );
  const teamBarWidthPct = Math.min(
    100,
    Math.max(4, (result.team.estimatedCostUsd / maxCost) * 100),
  );

  const ceilingOption = copy.ceilingOptions[result.input.baselineCeiling];
  const routingOption = copy.routingOptions[result.input.routingMode];
  const teamPeakK = Math.round(result.team.peakContextK);
  const teamAvgK = Math.round(result.team.avgContextK);

  const calloutText =
    result.input.baselineCeiling === "compact200k" && result.input.routingMode === "sameModel"
      ? copy.honestCalloutCompactSame(result.compactionsAvoided)
      : copy.honestCalloutGeneral(result.compactionsAvoided);

  const frontierLabel = `$${DELEGATION_RATES.frontierModel.inputPerMTokUsd}/$${DELEGATION_RATES.frontierModel.outputPerMTokUsd}`;
  const workerLabel = `$${DELEGATION_RATES.routedWorkerModel.inputPerMTokUsd}/$${DELEGATION_RATES.routedWorkerModel.outputPerMTokUsd}`;

  return (
    <div className="module-shell calc-shell" aria-labelledby="delegation-calc-heading">
      <div className="module-bar">
        <div className="module-bar-left">
          <span className="example-tag mono">{copy.badge}</span>
          <span className="mission-meta mono">
            {result.input.scopedAgents} agents · {result.input.callsPerAgent} calls/agent (
            {result.single.totalCalls} total) · {ceilingOption.label} · {routingOption.label}
          </span>
        </div>
        <div className="module-bar-actions">
          <button
            type="button"
            className="btn-ghost mono"
            disabled={isDefault}
            onClick={() => setInput(DELEGATION_DEFAULTS)}
          >
            {copy.reset}
          </button>
        </div>
      </div>

      <div className="calc-body">
        <div className="calc-head">
          <div>
            <span className="mono detail-label">{copy.eyebrow}</span>
            <h3 id="delegation-calc-heading" className="pools-title">
              {copy.title}
            </h3>
            <p className="pools-note">{copy.summary}</p>
          </div>
          <div className="calc-headline-savings" aria-live="polite">
            <div
              className={`calc-saving-pill ${
                headlines.cost.direction === "lower"
                  ? "calc-saving-pill-cost"
                  : headlines.cost.direction === "higher"
                    ? "calc-saving-pill-negative"
                    : "calc-saving-pill-neutral"
              } mono`}
            >
              <span className="calc-saving-num">{headlines.cost.percentText}</span>
              <span className="calc-saving-label">{headlines.cost.label}</span>
            </div>
            <div className="calc-saving-pill mono">
              <span className="calc-saving-num">{result.compactionsAvoided}</span>
              <span className="calc-saving-label">
                {copy.compactionsAvoidedLabel(result.compactionsAvoided)}
              </span>
            </div>
          </div>
        </div>

        <div className="calc-grid">
          <div className="calc-controls">
            <div className="calc-slider-card">
              <div className="calc-slider-head">
                <label htmlFor={agentsId} className="calc-slider-label">
                  {copy.agentsLabel}
                </label>
                <span className="calc-slider-readout mono">
                  {result.input.scopedAgents} agents
                </span>
              </div>
              <input
                id={agentsId}
                type="range"
                className="calc-range"
                min={DELEGATION_LIMITS.scopedAgents.min}
                max={DELEGATION_LIMITS.scopedAgents.max}
                step={DELEGATION_LIMITS.scopedAgents.step}
                value={input.scopedAgents}
                aria-valuetext={`${result.input.scopedAgents} scoped agents`}
                onChange={(event) =>
                  setInput((prev) => ({ ...prev, scopedAgents: Number(event.target.value) }))
                }
              />
              <div className="calc-slider-bounds mono">
                <span>{DELEGATION_LIMITS.scopedAgents.min}</span>
                <span>{result.single.totalCalls} total API calls</span>
                <span>{DELEGATION_LIMITS.scopedAgents.max}</span>
              </div>
            </div>

            <div className="calc-slider-card">
              <div className="calc-slider-head">
                <label htmlFor={callsId} className="calc-slider-label">
                  {copy.callsPerAgentLabel}
                </label>
                <span className="calc-slider-readout mono">
                  {result.input.callsPerAgent} calls
                </span>
              </div>
              <input
                id={callsId}
                type="range"
                className="calc-range"
                min={DELEGATION_LIMITS.callsPerAgent.min}
                max={DELEGATION_LIMITS.callsPerAgent.max}
                step={DELEGATION_LIMITS.callsPerAgent.step}
                value={input.callsPerAgent}
                aria-valuetext={`${result.input.callsPerAgent} API calls per agent`}
                onChange={(event) =>
                  setInput((prev) => ({ ...prev, callsPerAgent: Number(event.target.value) }))
                }
              />
              <div className="calc-slider-bounds mono">
                <span>{DELEGATION_LIMITS.callsPerAgent.min}</span>
                <span>
                  1-Thread: {result.single.totalCalls} · Team: {result.input.callsPerAgent}/agent
                </span>
                <span>{DELEGATION_LIMITS.callsPerAgent.max}</span>
              </div>
            </div>

            <div className="calc-slider-card">
              <div className="calc-slider-head">
                <label htmlFor={growthId} className="calc-slider-label">
                  {copy.growthLabel}
                </label>
                <span className="calc-slider-readout mono">+{result.input.growthPerAgentK}k</span>
              </div>
              <input
                id={growthId}
                type="range"
                className="calc-range"
                min={DELEGATION_LIMITS.growthPerAgentK.min}
                max={DELEGATION_LIMITS.growthPerAgentK.max}
                step={DELEGATION_LIMITS.growthPerAgentK.step}
                value={input.growthPerAgentK}
                aria-valuetext={`Plus ${result.input.growthPerAgentK}k incremental context per agent`}
                onChange={(event) =>
                  setInput((prev) => ({ ...prev, growthPerAgentK: Number(event.target.value) }))
                }
              />
              <div className="calc-slider-bounds mono">
                <span>+{DELEGATION_LIMITS.growthPerAgentK.min}k</span>
                <span>
                  {DELEGATION_RATES.basePrefixK}k base → peak {teamPeakK}k (avg {teamAvgK}k)
                </span>
                <span>+{DELEGATION_LIMITS.growthPerAgentK.max}k</span>
              </div>
            </div>

            <div className="calc-slider-card">
              <div className="calc-slider-head">
                <span id={ceilingGroupId} className="calc-slider-label">
                  {copy.ceilingLabel}
                </span>
                <span className="calc-slider-readout mono">{result.ceilingK}k cap</span>
              </div>
              <div
                className="calc-toggle-group"
                role="group"
                aria-labelledby={ceilingGroupId}
              >
                {CEILING_ORDER.map((key) => {
                  const opt = copy.ceilingOptions[key];
                  const active = result.input.baselineCeiling === key;
                  return (
                    <button
                      key={key}
                      type="button"
                      className={`calc-toggle-btn mono${active ? " is-active" : ""}`}
                      aria-pressed={active}
                      onClick={() => setInput((prev) => ({ ...prev, baselineCeiling: key }))}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
              <div className="calc-slider-bounds mono">
                <span>{ceilingOption.note}</span>
                <span>Resets to {DELEGATION_RATES.postCompactK}k</span>
              </div>
            </div>

            <div className="calc-slider-card">
              <div className="calc-slider-head">
                <span id={routingGroupId} className="calc-slider-label">
                  {copy.routingLabel}
                </span>
                <span className="calc-slider-readout mono">{routingOption.label}</span>
              </div>
              <div
                className="calc-toggle-group calc-toggle-group-two"
                role="group"
                aria-labelledby={routingGroupId}
              >
                {ROUTING_ORDER.map((key) => {
                  const opt = copy.routingOptions[key];
                  const active = result.input.routingMode === key;
                  return (
                    <button
                      key={key}
                      type="button"
                      className={`calc-toggle-btn mono${active ? " is-active" : ""}`}
                      aria-pressed={active}
                      onClick={() => setInput((prev) => ({ ...prev, routingMode: key }))}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
              <div className="calc-slider-bounds mono">
                <span>{routingOption.note}</span>
                <span>+{Math.round(DELEGATION_RATES.coordOverheadPct * 100)}% coord</span>
              </div>
            </div>
          </div>

          <div className="calc-results">
            <div className="calc-compare-cards">
              <article className="calc-mode-card calc-mode-single">
                <div className="calc-mode-head">
                  <div>
                    <h4 className="calc-mode-title">{copy.singleTitle}</h4>
                    <span className="calc-mode-formula mono">
                      {result.single.totalCalls} steps · peak {Math.round(result.single.peakContextK)}k
                      (avg {Math.round(result.single.avgContextK)}k)
                    </span>
                  </div>
                  <span
                    className={`calc-badge mono ${
                      result.single.exceedsLongContextCliff ? "calc-badge-warn" : "calc-badge-ok"
                    }`}
                  >
                    {result.single.surchargeSteps > 0 && result.single.summarySurchargeSteps > 0
                      ? `${result.single.surchargeSteps} work + ${result.single.summarySurchargeSteps} summary >200k · 2×`
                      : result.single.surchargeSteps > 0
                        ? `${result.single.surchargeSteps} work steps >200k · 2×`
                        : result.single.summarySurchargeSteps > 0
                          ? `Work ≤200k · ${result.single.summarySurchargeSteps} summary >200k (2×)`
                          : "≤200k peak · 1× base"}
                  </span>
                </div>

                <div className="calc-bar-track" aria-hidden="true">
                  <div
                    className="calc-bar-fill calc-bar-single"
                    style={{ width: `${singleBarWidthPct}%` }}
                  />
                </div>

                <dl className="calc-metrics">
                  <div className="calc-metric">
                    <dt>{copy.totalInputLabel}</dt>
                    <dd className="mono">{formatTokens(result.single.totalInputTokens)}</dd>
                  </div>
                  <div className="calc-metric">
                    <dt>{copy.estimatedCostLabel}</dt>
                    <dd className="mono calc-cost-single">
                      {formatUsd(result.single.estimatedCostUsd)}
                    </dd>
                  </div>
                  <div className="calc-metric">
                    <dt>{copy.compactionsLabel}</dt>
                    <dd className="mono">{result.single.compactions}</dd>
                  </div>
                </dl>

                <div className="calc-mode-badges mono">
                  <span
                    className={`calc-badge ${
                      result.single.compactions > 0 ? "calc-badge-warn" : "calc-badge-ok"
                    }`}
                  >
                    {result.single.compactions > 0
                      ? `${result.single.compactions}× compact (${formatUsd(result.single.compactionSummaryCostUsd)} summary)`
                      : "0 compactions · warm cache"}
                  </span>
                  <span className="calc-rate-chip">
                    {result.single.exceedsLongContextCliff
                      ? `${frontierLabel} · 2× >200k`
                      : `${frontierLabel} base`}
                  </span>
                </div>
              </article>

              <article className="calc-mode-card calc-mode-team">
                <div className="calc-mode-head">
                  <div>
                    <h4 className="calc-mode-title">{copy.teamTitle}</h4>
                    <span className="calc-mode-formula mono">
                      {result.input.scopedAgents}×{result.input.callsPerAgent} + 12% coord · peak{" "}
                      {teamPeakK}k (avg {teamAvgK}k)
                    </span>
                  </div>
                  <span
                    className={`calc-badge mono ${
                      result.team.exceedsLongContextCliff ? "calc-badge-warn" : "calc-badge-ok"
                    }`}
                  >
                    {result.team.exceedsLongContextCliff
                      ? `${result.team.surchargeSteps} steps >200k · 2×`
                      : "≤200k peak · 1× base"}
                  </span>
                </div>

                <div className="calc-bar-track" aria-hidden="true">
                  <div
                    className={`calc-bar-fill ${
                      result.teamCostsMore ? "calc-bar-team-higher" : "calc-bar-team"
                    }`}
                    style={{ width: `${teamBarWidthPct}%` }}
                  />
                </div>

                <dl className="calc-metrics">
                  <div className="calc-metric">
                    <dt>{copy.totalInputLabel}</dt>
                    <dd className="mono">{formatTokens(result.team.totalInputTokens)}</dd>
                  </div>
                  <div className="calc-metric">
                    <dt>{copy.estimatedCostLabel}</dt>
                    <dd
                      className={`mono ${
                        headlines.cost.direction === "lower"
                          ? "calc-cost-team"
                          : headlines.cost.direction === "higher"
                            ? "calc-cost-team-negative"
                            : "calc-cost-team-neutral"
                      }`}
                    >
                      {formatUsd(result.team.estimatedCostUsd)}
                    </dd>
                  </div>
                  <div className="calc-metric">
                    <dt>{copy.compactionsLabel}</dt>
                    <dd className="mono">{result.team.compactions}</dd>
                  </div>
                </dl>

                <div className="calc-mode-badges mono">
                  <span className="calc-badge calc-badge-ok">
                    0 compactions · {formatPercent(result.team.effectiveCacheHitRate * 100)} cached
                  </span>
                  <span className="calc-rate-chip">
                    {result.input.routingMode === "roleRouted"
                      ? `Coord ${frontierLabel} · Workers ${workerLabel}`
                      : `All ${frontierLabel}`}
                  </span>
                </div>
              </article>
            </div>

            {result.teamCostsMore ? (
              <div className="calc-honest-callout" role="status">
                <p className="calc-honest-callout-body">{calloutText}</p>
              </div>
            ) : null}

            <div className="calc-decomp-panel" aria-label={copy.decompositionHeading}>
              <div className="calc-decomp-head">
                <h4 className="subpanel-title">{copy.decompositionHeading}</h4>
                <span className="calc-decomp-formula mono">
                  Routing + Context − Coord = Net
                  {result.decomposition.hasCentRoundingDiff
                    ? ` · ${copy.decompCentRoundingNote}`
                    : ""}
                </span>
              </div>
              <div className="calc-decomp-grid">
                <div className="calc-decomp-item">
                  <span className="calc-decomp-label">{copy.decompRoutingTitle}</span>
                  <span
                    className={`calc-decomp-val mono ${
                      result.decomposition.routingSavingsUsd > 0
                        ? "calc-val-pos"
                        : "calc-val-neutral"
                    }`}
                  >
                    {formatSignedUsd(result.decomposition.routingSavingsUsd)}
                  </span>
                  <span className="calc-decomp-sub">
                    {result.input.routingMode === "roleRouted"
                      ? copy.decompRoutingSubRouted
                      : copy.decompRoutingSubSame}
                  </span>
                </div>

                <div className="calc-decomp-item">
                  <span className="calc-decomp-label">{copy.decompContextTitle}</span>
                  <span
                    className={`calc-decomp-val mono ${
                      result.decomposition.contextWindowDeltaUsd > 0
                        ? "calc-val-pos"
                        : result.decomposition.contextWindowDeltaUsd < 0
                          ? "calc-val-neg"
                          : "calc-val-neutral"
                    }`}
                  >
                    {formatSignedUsd(result.decomposition.contextWindowDeltaUsd)}
                  </span>
                  <span className="calc-decomp-sub">{copy.decompContextSub}</span>
                </div>

                <div className="calc-decomp-item">
                  <span className="calc-decomp-label">{copy.decompCoordTitle}</span>
                  <span className="calc-decomp-val mono calc-val-neg">
                    {formatSignedUsd(-result.decomposition.coordOverheadUsd)}
                  </span>
                  <span className="calc-decomp-sub">{copy.decompCoordSub}</span>
                </div>

                <div
                  className={`calc-decomp-item calc-decomp-net${
                    result.teamCostsMore ? " is-negative" : ""
                  }`}
                >
                  <span className="calc-decomp-label">
                    {result.decomposition.netSavingsUsd > 0
                      ? copy.decompNetTitle
                      : copy.decompNetTitleNeutral}
                  </span>
                  <span
                    className={`calc-decomp-val mono ${
                      result.decomposition.netSavingsUsd > 0
                        ? "calc-val-pos"
                        : result.decomposition.netSavingsUsd < 0
                          ? "calc-val-neg"
                          : "calc-val-neutral"
                    }`}
                  >
                    {formatSignedUsd(result.decomposition.netSavingsUsd)} (
                    {formatPercent(result.decomposition.netSavingsPct)})
                  </span>
                  <span className="calc-decomp-sub">
                    {result.teamCostsMore
                      ? copy.decompNetSubNegative(result.compactionsAvoided)
                      : copy.decompNetSubPositive(result.compactionsAvoided)}
                  </span>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>

      <div className="calc-disclosure mono">{copy.disclosure}</div>
    </div>
  );
}
