import { useId, useState, type CSSProperties } from "react";
import { ECONOMICS_COPY } from "../content/economics";
import {
  computeDelegationComparison,
  DELEGATION_LIMITS,
  DELEGATION_DEFAULTS,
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
import { DELEGATION_PRESETS, findActivePreset } from "./presets";

const copy = ECONOMICS_COPY.calculator;

export interface DeltaReadout {
  direction: "lower" | "higher" | "same";
  percentText: string;
  label: string;
}

export function getHeadlineDeltaReadouts(result: DelegationComparison): {
  cost: DeltaReadout;
  compactionsAvoided: number;
} {
  const deltaText = formatUsd(Math.abs(result.costDeltaUsd));
  const tiny = deltaText === "$0.00";
  const cost: DeltaReadout =
    result.costDeltaUsd > 0
      ? {
          direction: "lower",
          percentText: formatPercent(result.costDeltaPct),
          label: tiny ? copy.lowerTiny : copy.lower(deltaText),
        }
      : result.teamCostsMore
        ? {
            direction: "higher",
            percentText: formatPercent(Math.abs(result.costDeltaPct)),
            label: tiny ? copy.higherTiny : copy.higher(deltaText),
          }
        : { direction: "same", percentText: "0%", label: copy.same };

  return { cost, compactionsAvoided: result.compactionsAvoided };
}

const CEILING_ORDER: readonly BaselineCeiling[] = ["compact200k", "extended367k", "window1m"];
const ROUTING_ORDER: readonly RoutingMode[] = ["sameModel", "roleRouted"];

const rateLabel = (rate: { inputPerMTokUsd: number; outputPerMTokUsd: number }) =>
  `$${rate.inputPerMTokUsd} / $${rate.outputPerMTokUsd}`;

interface RangeFieldProps {
  id: string;
  label: string;
  limit: { readonly min: number; readonly max: number; readonly step: number };
  value: number;
  suffix?: string;
  valueText: string;
  onChange: (value: number) => void;
}

function RangeField({ id, label, limit, value, suffix = "", valueText, onChange }: RangeFieldProps) {
  const fill = ((value - limit.min) / (limit.max - limit.min)) * 100;

  return (
    <div className="econ-field">
      <div className="econ-field-head">
        <label htmlFor={id} className="econ-field-label">
          {label}
        </label>
        <output htmlFor={id} className="econ-field-readout">
          {value}
          {suffix}
        </output>
      </div>
      <input
        id={id}
        type="range"
        className="econ-range"
        min={limit.min}
        max={limit.max}
        step={limit.step}
        value={value}
        aria-valuetext={valueText}
        style={{ "--fill": `${fill}%` } as CSSProperties}
        onChange={(event) => onChange(Number(event.target.value))}
      />
      <div className="econ-range-bounds" aria-hidden="true">
        <span>
          {limit.min}
          {suffix}
        </span>
        <span>
          {limit.max}
          {suffix}
        </span>
      </div>
    </div>
  );
}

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
  const scenarioId = useId();
  const tierId = useId();
  const ceilingId = useId();

  const result = computeDelegationComparison(input);
  const { cost } = getHeadlineDeltaReadouts(result);
  const activePreset = findActivePreset(input);
  const { decomposition: parts } = result;

  const singleUsd = result.single.estimatedCostUsd;
  const teamUsd = result.team.estimatedCostUsd;
  const maxUsd = Math.max(singleUsd, teamUsd, 0.01);
  const teamBarPct = Math.max(4, (teamUsd / maxUsd) * 100);
  const singleBarPct = Math.max(4, (singleUsd / maxUsd) * 100);
  const coordUsd = parts.coordOverheadUsd;
  const workersUsd = Math.max(0, teamUsd - coordUsd);
  const workersShare = teamUsd > 0 ? workersUsd / teamUsd : 1;
  const routed = result.input.routingMode === "roleRouted";
  const gained = parts.netSavingsUsd > 0;

  const valueClass = (usd: number) =>
    usd > 0 ? "is-pos" : usd < 0 ? "is-neg" : "";

  return (
    <div className="econ-calc" role="group" aria-label={copy.label}>
      <div className="econ-summary">
        <p className="econ-eyebrow">{copy.resultsLabel}</p>
        <div className={`econ-hero is-${cost.direction}`} aria-live="polite" aria-atomic="true">
          <span className="econ-hero-num">{cost.percentText}</span>
          <span className="econ-hero-label">{cost.label}</span>
        </div>

        <div className="econ-bars">
          <div className="econ-bar-row">
            <span className="econ-bar-name">{copy.singleBar}</span>
            <span className="econ-bar-value">{formatUsd(singleUsd)}</span>
            <div className="econ-bar-track" aria-hidden="true">
              <div className="econ-bar is-single" style={{ width: `${singleBarPct}%` }} />
            </div>
          </div>
          <div className="econ-bar-row">
            <span className="econ-bar-name">
              {copy.delegatedBar}{" "}
              <span className="econ-sm-hide">{copy.delegatedScope(result.input.scopedAgents)}</span>
            </span>
            <span className="econ-bar-value is-team">{formatUsd(teamUsd)}</span>
            <div className="econ-bar-track" aria-hidden="true">
              <div className="econ-bar is-team" style={{ width: `${teamBarPct}%` }}>
                <span className="econ-seg is-workers" style={{ flexGrow: workersShare }} />
                <span className="econ-seg is-coord" style={{ flexGrow: 1 - workersShare }} />
              </div>
            </div>
            <p className="econ-bar-note">
              {copy.barBreakdown(formatUsd(workersUsd), formatUsd(coordUsd))}
            </p>
          </div>
        </div>
      </div>

      <div className="econ-controls">
        <div className="econ-group">
          <span id={scenarioId} className="econ-eyebrow">
            {copy.scenarioLabel}
          </span>
          <div className="econ-chips" role="group" aria-labelledby={scenarioId}>
            {DELEGATION_PRESETS.map((preset) => (
              <button
                key={preset.id}
                type="button"
                className="econ-chip"
                aria-pressed={activePreset === preset.id}
                onClick={() => setInput(preset.input)}
              >
                {copy.presets[preset.id]}
              </button>
            ))}
          </div>
        </div>

        <div className="econ-group">
          <span id={tierId} className="econ-eyebrow">
            {copy.tierLabel}
          </span>
          <div className="econ-tiers" role="group" aria-labelledby={tierId}>
            {ROUTING_ORDER.map((key) => {
              const tier = copy.tiers[key];
              const rate =
                key === "roleRouted"
                  ? DELEGATION_RATES.routedWorkerModel
                  : DELEGATION_RATES.frontierModel;
              return (
                <button
                  key={key}
                  type="button"
                  className="econ-tier"
                  aria-pressed={result.input.routingMode === key}
                  onClick={() => setInput((prev) => ({ ...prev, routingMode: key }))}
                >
                  <span className="econ-tier-name">
                    {tier.name} · {tier.detail}
                    <span className="econ-sm-hide">{tier.detailMore}</span>
                  </span>
                  <span className="econ-tier-rate">{rateLabel(rate)}</span>
                </button>
              );
            })}
          </div>
        </div>

        <RangeField
          id={agentsId}
          label={copy.agentsLabel}
          limit={DELEGATION_LIMITS.scopedAgents}
          value={result.input.scopedAgents}
          valueText={`${result.input.scopedAgents} scoped agents`}
          onChange={(scopedAgents) => setInput((prev) => ({ ...prev, scopedAgents }))}
        />
        <RangeField
          id={callsId}
          label={copy.callsLabel}
          limit={DELEGATION_LIMITS.callsPerAgent}
          value={result.input.callsPerAgent}
          valueText={`${result.input.callsPerAgent} calls per agent`}
          onChange={(callsPerAgent) => setInput((prev) => ({ ...prev, callsPerAgent }))}
        />
        <RangeField
          id={growthId}
          label={copy.growthLabel}
          limit={DELEGATION_LIMITS.growthPerAgentK}
          value={result.input.growthPerAgentK}
          suffix="k"
          valueText={`${result.input.growthPerAgentK}k tokens of context growth per agent`}
          onChange={(growthPerAgentK) => setInput((prev) => ({ ...prev, growthPerAgentK }))}
        />

        <div className="econ-group">
          <span id={ceilingId} className="econ-eyebrow">
            {copy.ceilingLabel}
          </span>
          <div className="econ-chips" role="group" aria-labelledby={ceilingId}>
            {CEILING_ORDER.map((key) => (
              <button
                key={key}
                type="button"
                className="econ-chip"
                aria-pressed={result.input.baselineCeiling === key}
                onClick={() => setInput((prev) => ({ ...prev, baselineCeiling: key }))}
              >
                {copy.ceilingChips[key]}
              </button>
            ))}
          </div>
        </div>
      </div>

      <div className="econ-detail">
        <ul className="econ-rows">
          <li className="econ-row">
            <span>
              {parts.contextWindowDeltaUsd > 0 ? copy.rows.contextGain : copy.rows.contextLoss}
            </span>
            <span className={`econ-row-value ${valueClass(parts.contextWindowDeltaUsd)}`}>
              {formatSignedUsd(parts.contextWindowDeltaUsd)}
            </span>
          </li>
          <li className="econ-row">
            <span>{routed ? copy.rows.routed : copy.rows.notRouted}</span>
            <span className={`econ-row-value ${valueClass(parts.routingSavingsUsd)}`}>
              {formatSignedUsd(parts.routingSavingsUsd)}
            </span>
          </li>
          <li className="econ-row">
            <span>{copy.rows.coordinator}</span>
            <span className="econ-row-value is-neg">{formatSignedUsd(-coordUsd)}</span>
          </li>
          <li className="econ-row is-net">
            <span>{gained ? copy.rows.netGain : copy.rows.netLoss}</span>
            <span className="econ-row-value">
              {Math.abs(parts.netSavingsUsd) < 0.005 && parts.netSavingsUsd !== 0
                ? "< $0.01"
                : gained
                  ? formatUsd(parts.netSavingsUsd)
                  : formatSignedUsd(parts.netSavingsUsd)}
            </span>
          </li>
        </ul>

        {parts.hasCentRoundingDiff ? <p className="econ-note">{copy.roundingNote}</p> : null}
        {result.teamCostsMore ? (
          <p className="econ-callout" role="status">
            {copy.costsMore}
          </p>
        ) : null}

        <div className="econ-tiles">
          <div className="econ-tile">
            <span className="econ-tile-label">{copy.tiles.input}</span>
            <span className="econ-tile-value">
              {formatTokens(result.single.totalInputTokens)} → {formatTokens(result.team.totalInputTokens)}
            </span>
          </div>
          <div className="econ-tile">
            <span className="econ-tile-label">{copy.tiles.peak}</span>
            <span className="econ-tile-value">
              {Math.round(result.single.peakContextK)}k → {Math.round(result.team.peakContextK)}k
            </span>
          </div>
          <div className="econ-tile">
            <span className="econ-tile-label">{copy.tiles.compactions}</span>
            <span className="econ-tile-value">
              {result.single.compactions} → {result.team.compactions}
            </span>
          </div>
        </div>

        <p className="econ-rates">
          {copy.rates(
            rateLabel(DELEGATION_RATES.frontierModel),
            rateLabel(DELEGATION_RATES.routedWorkerModel),
            DELEGATION_RATES.basePrefixK,
            DELEGATION_RATES.cacheReadMultiplier,
            DELEGATION_RATES.cacheWriteMultiplier,
          )}
        </p>
      </div>
    </div>
  );
}
