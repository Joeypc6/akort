import { useId, useState } from "react";
import { COPY } from "../content/en";
import {
  computeDelegationComparison,
  DELEGATION_DEFAULTS,
  DELEGATION_LIMITS,
  DELEGATION_RATES,
  formatPercent,
  formatTokens,
  formatUsd,
  type DelegationComparison,
  type DelegationInput,
} from "./delegationMath";

export interface DeltaReadout {
  direction: "lower" | "higher" | "same";
  percentText: string;
  label: string;
}

export function getHeadlineDeltaReadouts(result: DelegationComparison): {
  tokens: DeltaReadout;
  cost: DeltaReadout;
} {
  const copy = COPY.routing.calculator;

  const tokens: DeltaReadout =
    result.inputTokensDelta > 0
      ? {
          direction: "lower",
          percentText: formatPercent(result.inputTokensDeltaPct),
          label: copy.tokensLowerLabel,
        }
      : result.teamUsesMoreTokens
        ? {
            direction: "higher",
            percentText: formatPercent(Math.abs(result.inputTokensDeltaPct)),
            label: copy.tokensHigherLabel,
          }
        : {
            direction: "same",
            percentText: "0%",
            label: copy.tokensSameLabel,
          };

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

  return { tokens, cost };
}

export function DelegationCalculator() {
  const [input, setInput] = useState<DelegationInput>(DELEGATION_DEFAULTS);
  const turnsId = useId();
  const agentsId = useId();
  const growthId = useId();

  const copy = COPY.routing.calculator;
  const result = computeDelegationComparison(input);
  const headlines = getHeadlineDeltaReadouts(result);
  const isDefault =
    input.totalTurns === DELEGATION_DEFAULTS.totalTurns &&
    input.scopedAgents === DELEGATION_DEFAULTS.scopedAgents &&
    input.tokensPerTurnK === DELEGATION_DEFAULTS.tokensPerTurnK;

  const teamBarWidthPct =
    result.single.totalInputTokens > 0
      ? Math.min(100, Math.max(4, (result.team.totalInputTokens / result.single.totalInputTokens) * 100))
      : 100;

  const turnsPerAgentLabel = Number.isInteger(result.team.turnsPerThread)
    ? `${result.team.turnsPerThread}`
    : result.team.turnsPerThread.toFixed(1);

  const anyCliff =
    result.single.exceedsLongContextCliff || result.team.exceedsLongContextCliff;
  const cliffBody =
    result.single.exceedsLongContextCliff && result.team.exceedsLongContextCliff
      ? copy.cliffBodyBoth
      : result.single.exceedsLongContextCliff
        ? copy.cliffBodyActive
        : copy.cliffBodyIdle;

  const cliffBadge =
    result.single.exceedsLongContextCliff && result.team.exceedsLongContextCliff
      ? `1-thread ${result.single.surchargeTurns}t · team ${result.team.surchargeTurns}t >200k`
      : result.single.exceedsLongContextCliff
        ? `${result.single.peakContextK}k peak · ${result.single.surchargeTurns} turns >200k`
        : `≤${DELEGATION_RATES.longContextCliffK}k peak`;

  const anyBusts = result.single.compactionBusts > 0 || result.team.compactionBusts > 0;
  const bustBody =
    result.single.compactionBusts > 0 && result.team.compactionBusts > 0
      ? copy.bustBodyBoth
      : result.single.compactionBusts > 0
        ? copy.bustBodyActive
        : copy.bustBodyIdle;

  const bustBadge =
    result.single.compactionBusts > 0 && result.team.compactionBusts > 0
      ? `${result.single.compactionBusts}× 1-thread · ${result.team.compactionBusts}× team`
      : result.single.compactionBusts > 0
        ? `${result.single.compactionBusts}× 1-thread · 0 team`
        : "0 resets · warm cache";

  const baseRateLabel = `$${DELEGATION_RATES.baseUncachedPerMTokUsd.toFixed(2)} / $${DELEGATION_RATES.baseCachedPerMTokUsd.toFixed(2)} per MTok`;

  return (
    <div className="module-shell calc-shell" aria-labelledby="delegation-calc-heading">
      <div className="module-bar">
        <div className="module-bar-left">
          <span className="example-tag mono">{copy.badge}</span>
          <span className="mission-meta mono">
            {result.input.totalTurns} turns · {result.input.scopedAgents} agents · +
            {result.input.tokensPerTurnK}k/turn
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
            <span className="mono detail-label">
              Turn-by-turn prefix accumulation · Per-thread compaction & cache economics
            </span>
            <h3 id="delegation-calc-heading" className="pools-title">
              {copy.title}
            </h3>
            <p className="pools-note">{copy.summary}</p>
          </div>
          <div className="calc-headline-savings" aria-live="polite">
            <div
              className={`calc-saving-pill${
                headlines.tokens.direction === "higher"
                  ? " calc-saving-pill-higher"
                  : headlines.tokens.direction === "same"
                    ? " calc-saving-pill-neutral"
                    : ""
              } mono`}
            >
              <span className="calc-saving-num">{headlines.tokens.percentText}</span>
              <span className="calc-saving-label">{headlines.tokens.label}</span>
            </div>
            <div
              className={`calc-saving-pill ${
                headlines.cost.direction === "lower"
                  ? "calc-saving-pill-cost"
                  : headlines.cost.direction === "higher"
                    ? "calc-saving-pill-higher"
                    : "calc-saving-pill-neutral"
              } mono`}
            >
              <span className="calc-saving-num">{headlines.cost.percentText}</span>
              <span className="calc-saving-label">{headlines.cost.label}</span>
            </div>
          </div>
        </div>

        <div className="calc-grid">
          <div className="calc-controls">
            <div className="calc-slider-card">
              <div className="calc-slider-head">
                <label htmlFor={turnsId} className="calc-slider-label">
                  {copy.turnsLabel}
                </label>
                <span className="calc-slider-readout mono">{result.input.totalTurns} turns</span>
              </div>
              <input
                id={turnsId}
                type="range"
                className="calc-range"
                min={DELEGATION_LIMITS.turns.min}
                max={DELEGATION_LIMITS.turns.max}
                step={DELEGATION_LIMITS.turns.step}
                value={input.totalTurns}
                aria-valuetext={`${result.input.totalTurns} total turns`}
                onChange={(event) =>
                  setInput((prev) => ({ ...prev, totalTurns: Number(event.target.value) }))
                }
              />
              <div className="calc-slider-bounds mono">
                <span>{DELEGATION_LIMITS.turns.min}</span>
                <span>
                  1-Thread: {result.input.totalTurns} · Team: {turnsPerAgentLabel}/agent
                </span>
                <span>{DELEGATION_LIMITS.turns.max}</span>
              </div>
            </div>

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
                min={DELEGATION_LIMITS.agents.min}
                max={DELEGATION_LIMITS.agents.max}
                step={DELEGATION_LIMITS.agents.step}
                value={input.scopedAgents}
                aria-valuetext={`${result.input.scopedAgents} scoped agents`}
                onChange={(event) =>
                  setInput((prev) => ({ ...prev, scopedAgents: Number(event.target.value) }))
                }
              />
              <div className="calc-slider-bounds mono">
                <span>{DELEGATION_LIMITS.agents.min}</span>
                <span>
                  {result.input.scopedAgents} independent threads ({turnsPerAgentLabel} turns each)
                </span>
                <span>{DELEGATION_LIMITS.agents.max}</span>
              </div>
            </div>

            <div className="calc-slider-card">
              <div className="calc-slider-head">
                <label htmlFor={growthId} className="calc-slider-label">
                  {copy.growthLabel}
                </label>
                <span className="calc-slider-readout mono">
                  +{result.input.tokensPerTurnK}k / turn
                </span>
              </div>
              <input
                id={growthId}
                type="range"
                className="calc-range"
                min={DELEGATION_LIMITS.tokensPerTurnK.min}
                max={DELEGATION_LIMITS.tokensPerTurnK.max}
                step={DELEGATION_LIMITS.tokensPerTurnK.step}
                value={input.tokensPerTurnK}
                aria-valuetext={`Plus ${result.input.tokensPerTurnK}k tokens added per turn`}
                onChange={(event) =>
                  setInput((prev) => ({
                    ...prev,
                    tokensPerTurnK: Number(event.target.value),
                  }))
                }
              />
              <div className="calc-slider-bounds mono">
                <span>+{DELEGATION_LIMITS.tokensPerTurnK.min}k</span>
                <span>{copy.growthFormula}</span>
                <span>+{DELEGATION_LIMITS.tokensPerTurnK.max}k</span>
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
                      {copy.singleFormula} · peak {result.single.peakContextK}k (avg{" "}
                      {Math.round(result.single.avgContextK)}k)
                    </span>
                  </div>
                  <span
                    className={`calc-badge mono ${
                      result.single.exceedsLongContextCliff ? "calc-badge-warn" : "calc-badge-ok"
                    }`}
                  >
                    {result.single.exceedsLongContextCliff
                      ? `${result.single.surchargeTurns} turns >200k · ${result.single.surchargeMultiplier}×`
                      : "≤200k peak · 1× base"}
                  </span>
                </div>

                <div className="calc-bar-track" aria-hidden="true">
                  <div className="calc-bar-fill calc-bar-single" style={{ width: "100%" }} />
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
                    <dt>{copy.cacheHitLabel}</dt>
                    <dd className="mono">
                      {formatPercent(result.single.effectiveCacheHitRate * 100)}
                    </dd>
                  </div>
                </dl>

                <div className="calc-mode-badges mono">
                  <span
                    className={`calc-badge ${
                      result.single.compactionBusts > 0 ? "calc-badge-warn" : "calc-badge-ok"
                    }`}
                  >
                    {result.single.compactionBusts > 0
                      ? `${result.single.compactionBusts} compaction cache ${
                          result.single.compactionBusts === 1 ? "bust" : "busts"
                        } (+${formatUsd(result.single.compactionBustPenaltyUsd)})`
                      : "0 compaction busts · warm cache"}
                  </span>
                  <span className="calc-rate-chip">
                    {result.single.exceedsLongContextCliff
                      ? `${baseRateLabel} · 2× >200k`
                      : baseRateLabel}
                  </span>
                </div>
              </article>

              <article className="calc-mode-card calc-mode-team">
                <div className="calc-mode-head">
                  <div>
                    <h4 className="calc-mode-title">{copy.teamTitle}</h4>
                    <span className="calc-mode-formula mono">
                      {copy.teamFormula} · peak {result.team.peakContextK}k (avg{" "}
                      {Math.round(result.team.avgContextK)}k)
                    </span>
                  </div>
                  <span
                    className={`calc-badge mono ${
                      result.team.exceedsLongContextCliff ? "calc-badge-warn" : "calc-badge-ok"
                    }`}
                  >
                    {result.team.exceedsLongContextCliff
                      ? `${result.team.surchargeTurns} turns >200k · ${result.team.surchargeMultiplier}×`
                      : "≤200k peak · 1× base"}
                  </span>
                </div>

                <div className="calc-bar-track" aria-hidden="true">
                  <div
                    className="calc-bar-fill calc-bar-team"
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
                            ? "calc-cost-team-higher"
                            : "calc-cost-team-neutral"
                      }`}
                    >
                      {formatUsd(result.team.estimatedCostUsd)}
                    </dd>
                  </div>
                  <div className="calc-metric">
                    <dt>{copy.cacheHitLabel}</dt>
                    <dd className="mono">
                      {formatPercent(result.team.effectiveCacheHitRate * 100)}
                    </dd>
                  </div>
                </dl>

                <div className="calc-mode-badges mono">
                  <span
                    className={`calc-badge ${
                      result.team.compactionBusts > 0 ? "calc-badge-warn" : "calc-badge-ok"
                    }`}
                  >
                    {result.team.compactionBusts > 0
                      ? `${result.team.compactionBusts} compaction cache ${
                          result.team.compactionBusts === 1 ? "bust" : "busts"
                        } (+${formatUsd(result.team.compactionBustPenaltyUsd)})`
                      : "0 compaction busts · warm sticky cache"}
                  </span>
                  <span className="calc-rate-chip">
                    {result.team.exceedsLongContextCliff
                      ? `${baseRateLabel} · 2× >200k`
                      : baseRateLabel}
                  </span>
                </div>
              </article>
            </div>

            <div className="calc-mechanisms">
              <div className={`calc-mech-card${anyCliff ? " is-triggered" : ""}`}>
                <div className="calc-mech-head">
                  <h4 className="subpanel-title">{copy.cliffHeading}</h4>
                  <span
                    className={`calc-badge mono ${anyCliff ? "calc-badge-warn" : "calc-badge-ok"}`}
                  >
                    {cliffBadge}
                  </span>
                </div>
                <p className="calc-mech-body">{cliffBody}</p>
              </div>

              <div className={`calc-mech-card${anyBusts ? " is-triggered" : ""}`}>
                <div className="calc-mech-head">
                  <h4 className="subpanel-title">{copy.bustHeading}</h4>
                  <span
                    className={`calc-badge mono ${anyBusts ? "calc-badge-warn" : "calc-badge-ok"}`}
                  >
                    {bustBadge}
                  </span>
                </div>
                <p className="calc-mech-body">{bustBody}</p>
              </div>
            </div>
          </div>
        </div>
      </div>

      <div className="calc-disclosure mono">{copy.disclosure}</div>
    </div>
  );
}
