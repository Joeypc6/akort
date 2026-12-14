export interface DelegationInput {
  totalTurns: number;
  scopedAgents: number;
  tokensPerTurnK: number;
}

export interface ModeEstimate {
  avgContextK: number;
  peakContextK: number;
  turnsPerThread: number;
  totalInputTokens: number;
  cachedTokens: number;
  uncachedTokens: number;
  effectiveCacheHitRate: number;
  surchargeTurns: number;
  exceedsLongContextCliff: boolean;
  surchargeMultiplier: number;
  compactionBusts: number;
  compactionBustPenaltyUsd: number;
  estimatedCostUsd: number;
}

export interface DelegationComparison {
  input: DelegationInput;
  single: ModeEstimate;
  team: ModeEstimate;
  fewerInputTokens: number;
  fewerInputTokensPct: number;
  inputTokensDelta: number;
  inputTokensDeltaPct: number;
  teamUsesMoreTokens: boolean;
  costSavingsUsd: number;
  costSavingsPct: number;
  costDeltaUsd: number;
  costDeltaPct: number;
  teamCostsMore: boolean;
}

export const DELEGATION_DEFAULTS: DelegationInput = {
  totalTurns: 60,
  scopedAgents: 4,
  tokensPerTurnK: 10,
};

export const DELEGATION_LIMITS = {
  turns: { min: 20, max: 120, step: 1 },
  agents: { min: 2, max: 6, step: 1 },
  tokensPerTurnK: { min: 4, max: 24, step: 1 },
} as const;

export const DELEGATION_RATES = {
  basePrefixK: 20,
  longContextCliffK: 200,
  compactionCeilingK: 300,
  compactedPrefixK: 80,
  surchargeMultiplier: 2,
  baseUncachedPerMTokUsd: 3,
  baseCachedPerMTokUsd: 0.3,
  warmCacheHitRate: 0.9,
} as const;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

interface ThreadAccumulator {
  peakContextK: number;
  totalInputTokens: number;
  cachedTokens: number;
  uncachedTokens: number;
  surchargeTurns: number;
  compactionBusts: number;
  compactionBustPenaltyUsd: number;
  estimatedCostUsd: number;
}

function simulateThread(turns: number, tokensPerTurnK: number): ThreadAccumulator {
  let prefixK: number = DELEGATION_RATES.basePrefixK;
  let peakContextK = 0;
  let totalInputTokens = 0;
  let cachedTokens = 0;
  let uncachedTokens = 0;
  let surchargeTurns = 0;
  let compactionBusts = 0;
  let compactionBustPenaltyUsd = 0;
  let estimatedCostUsd = 0;

  for (let turn = 1; turn <= turns; turn += 1) {
    let isBustTurn = false;
    if (turn > 1) {
      const nextPrefixK = prefixK + tokensPerTurnK;
      if (nextPrefixK > DELEGATION_RATES.compactionCeilingK) {
        prefixK = DELEGATION_RATES.compactedPrefixK;
        compactionBusts += 1;
        isBustTurn = true;
      } else {
        prefixK = nextPrefixK;
      }
    }

    peakContextK = Math.max(peakContextK, prefixK);
    const turnTokens = prefixK * 1_000;
    const isSurcharge = prefixK > DELEGATION_RATES.longContextCliffK;
    if (isSurcharge) {
      surchargeTurns += 1;
    }

    const multiplier = isSurcharge ? DELEGATION_RATES.surchargeMultiplier : 1;
    const cachedRate = DELEGATION_RATES.baseCachedPerMTokUsd * multiplier;
    const uncachedRate = DELEGATION_RATES.baseUncachedPerMTokUsd * multiplier;

    // Turn 1 starts cold and compaction rewrites the prefix, invalidating the prompt cache.
    const isWarmTurn = turn > 1 && !isBustTurn;
    const turnCached = isWarmTurn ? turnTokens * DELEGATION_RATES.warmCacheHitRate : 0;
    const turnUncached = turnTokens - turnCached;

    totalInputTokens += turnTokens;
    cachedTokens += turnCached;
    uncachedTokens += turnUncached;
    estimatedCostUsd +=
      (turnCached / 1_000_000) * cachedRate + (turnUncached / 1_000_000) * uncachedRate;

    if (isBustTurn) {
      compactionBustPenaltyUsd +=
        (turnTokens / 1_000_000) *
        (uncachedRate - cachedRate) *
        DELEGATION_RATES.warmCacheHitRate;
    }
  }

  return {
    peakContextK,
    totalInputTokens,
    cachedTokens,
    uncachedTokens,
    surchargeTurns,
    compactionBusts,
    compactionBustPenaltyUsd,
    estimatedCostUsd,
  };
}

function estimateMode(
  totalTurns: number,
  threadCount: number,
  tokensPerTurnK: number,
): ModeEstimate {
  const baseTurns = Math.floor(totalTurns / threadCount);
  const remainder = totalTurns % threadCount;

  let peakContextK = 0;
  let totalInputTokens = 0;
  let cachedTokens = 0;
  let uncachedTokens = 0;
  let surchargeTurns = 0;
  let compactionBusts = 0;
  let compactionBustPenaltyUsd = 0;
  let estimatedCostUsd = 0;

  for (let i = 0; i < threadCount; i += 1) {
    const turnsForThread = baseTurns + (i < remainder ? 1 : 0);
    const thread = simulateThread(turnsForThread, tokensPerTurnK);
    peakContextK = Math.max(peakContextK, thread.peakContextK);
    totalInputTokens += thread.totalInputTokens;
    cachedTokens += thread.cachedTokens;
    uncachedTokens += thread.uncachedTokens;
    surchargeTurns += thread.surchargeTurns;
    compactionBusts += thread.compactionBusts;
    compactionBustPenaltyUsd += thread.compactionBustPenaltyUsd;
    estimatedCostUsd += thread.estimatedCostUsd;
  }

  const avgContextK = totalTurns > 0 ? totalInputTokens / totalTurns / 1_000 : 0;
  const effectiveCacheHitRate = totalInputTokens > 0 ? cachedTokens / totalInputTokens : 0;
  const exceedsLongContextCliff = surchargeTurns > 0;

  return {
    avgContextK,
    peakContextK,
    turnsPerThread: totalTurns / threadCount,
    totalInputTokens,
    cachedTokens,
    uncachedTokens,
    effectiveCacheHitRate,
    surchargeTurns,
    exceedsLongContextCliff,
    surchargeMultiplier: exceedsLongContextCliff ? DELEGATION_RATES.surchargeMultiplier : 1,
    compactionBusts,
    compactionBustPenaltyUsd,
    estimatedCostUsd,
  };
}

export function computeDelegationComparison(raw: DelegationInput): DelegationComparison {
  const input: DelegationInput = {
    totalTurns: Math.round(
      clamp(raw.totalTurns, DELEGATION_LIMITS.turns.min, DELEGATION_LIMITS.turns.max),
    ),
    scopedAgents: Math.round(
      clamp(raw.scopedAgents, DELEGATION_LIMITS.agents.min, DELEGATION_LIMITS.agents.max),
    ),
    tokensPerTurnK: Math.round(
      clamp(
        raw.tokensPerTurnK,
        DELEGATION_LIMITS.tokensPerTurnK.min,
        DELEGATION_LIMITS.tokensPerTurnK.max,
      ),
    ),
  };

  const single = estimateMode(input.totalTurns, 1, input.tokensPerTurnK);
  const team = estimateMode(input.totalTurns, input.scopedAgents, input.tokensPerTurnK);

  const inputTokensDelta = single.totalInputTokens - team.totalInputTokens;
  const inputTokensDeltaPct =
    single.totalInputTokens > 0 ? (inputTokensDelta / single.totalInputTokens) * 100 : 0;
  const teamUsesMoreTokens = team.totalInputTokens > single.totalInputTokens;
  const costDeltaUsd = single.estimatedCostUsd - team.estimatedCostUsd;
  const costDeltaPct =
    single.estimatedCostUsd > 0 ? (costDeltaUsd / single.estimatedCostUsd) * 100 : 0;
  const teamCostsMore = team.estimatedCostUsd > single.estimatedCostUsd;

  return {
    input,
    single,
    team,
    fewerInputTokens: inputTokensDelta,
    fewerInputTokensPct: inputTokensDeltaPct,
    inputTokensDelta,
    inputTokensDeltaPct,
    teamUsesMoreTokens,
    costSavingsUsd: costDeltaUsd,
    costSavingsPct: costDeltaPct,
    costDeltaUsd,
    costDeltaPct,
    teamCostsMore,
  };
}

export function formatTokens(tokens: number): string {
  if (tokens >= 1_000_000) {
    return `${(tokens / 1_000_000).toFixed(1)}M`;
  }
  return `${Math.round(tokens / 1_000)}k`;
}

export function formatUsd(usd: number): string {
  const fixed = Math.abs(usd).toFixed(2);
  return usd < 0 && fixed !== "0.00" ? `-$${fixed}` : `$${fixed}`;
}

export function formatPercent(pct: number): string {
  const abs = Math.abs(pct);
  const rounded =
    Number.isInteger(Math.round(abs * 10) / 10) && Math.abs(abs - Math.round(abs)) < 0.05
      ? `${Math.round(abs)}%`
      : `${abs.toFixed(1)}%`;
  return pct < 0 && rounded !== "0%" && rounded !== "0.0%" ? `-${rounded}` : rounded;
}
