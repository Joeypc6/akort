export type BaselineCeiling = "compact200k" | "extended367k" | "window1m";
export type RoutingMode = "sameModel" | "roleRouted";

export interface DelegationInput {
  scopedAgents: number;
  callsPerAgent: number;
  growthPerAgentK: number;
  baselineCeiling: BaselineCeiling;
  routingMode: RoutingMode;
}

export interface ModelRate {
  inputPerMTokUsd: number;
  outputPerMTokUsd: number;
}

export interface ModeEstimate {
  totalCalls: number;
  callsPerThread: number;
  avgContextK: number;
  peakContextK: number;
  totalInputTokens: number;
  workerInputTokens: number;
  coordinatorInputTokens: number;
  cachedReadTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  effectiveCacheHitRate: number;
  surchargeSteps: number;
  summarySurchargeSteps: number;
  exceedsLongContextCliff: boolean;
  compactions: number;
  compactionSummaryCostUsd: number;
  estimatedCostUsd: number;
}

export interface CostDecomposition {
  routingSavingsUsd: number;
  contextWindowDeltaUsd: number;
  coordOverheadUsd: number;
  netSavingsUsd: number;
  netSavingsPct: number;
  hasCentRoundingDiff: boolean;
}

export interface DelegationComparison {
  input: DelegationInput;
  ceilingK: number;
  single: ModeEstimate;
  team: ModeEstimate;
  decomposition: CostDecomposition;
  compactionsAvoided: number;
  inputTokensDelta: number;
  inputTokensDeltaPct: number;
  teamUsesMoreTokens: boolean;
  costDeltaUsd: number;
  costDeltaPct: number;
  teamCostsMore: boolean;
}

export const DELEGATION_DEFAULTS: DelegationInput = {
  scopedAgents: 8,
  callsPerAgent: 25,
  growthPerAgentK: 75,
  baselineCeiling: "extended367k",
  routingMode: "roleRouted",
};

export const DELEGATION_LIMITS = {
  scopedAgents: { min: 2, max: 24, step: 1 },
  callsPerAgent: { min: 10, max: 60, step: 1 },
  growthPerAgentK: { min: 30, max: 150, step: 5 },
} as const;

export const BASELINE_CEILINGS_K: Record<BaselineCeiling, number> = {
  compact200k: 195,
  extended367k: 367,
  window1m: 960,
};

export const DELEGATION_RATES = {
  basePrefixK: 45,
  coordOverheadPct: 0.12,
  postCompactK: 65,
  cacheBustWriteK: 44,
  summaryOutputK: 2,
  cacheWriteMultiplier: 1.25,
  cacheReadMultiplier: 0.1,
  longCtxThresholdK: 200,
  longCtxInputMultiplier: 2,
  longCtxOutputMultiplier: 1.5,
  frontierModel: {
    inputPerMTokUsd: 3,
    outputPerMTokUsd: 15,
  } satisfies ModelRate,
  routedWorkerModel: {
    inputPerMTokUsd: 1,
    outputPerMTokUsd: 5,
  } satisfies ModelRate,
} as const;

const MICROS_PER_USD = 1_000_000;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function normalizeCeiling(value: BaselineCeiling): BaselineCeiling {
  if (value === "compact200k" || value === "extended367k" || value === "window1m") {
    return value;
  }
  return DELEGATION_DEFAULTS.baselineCeiling;
}

function normalizeRoutingMode(value: RoutingMode): RoutingMode {
  if (value === "sameModel" || value === "roleRouted") {
    return value;
  }
  return DELEGATION_DEFAULTS.routingMode;
}

function stepInputCostUsdFromTicks(
  cacheReadTicks: number,
  cacheWriteTicks: number,
  isSurcharge: boolean,
  scale: number,
  model: ModelRate,
): number {
  const tierMultiplier = isSurcharge ? DELEGATION_RATES.longCtxInputMultiplier : 1;
  const effectiveInputMTok =
    (cacheReadTicks * DELEGATION_RATES.cacheReadMultiplier +
      cacheWriteTicks * DELEGATION_RATES.cacheWriteMultiplier) /
    (1_000 * scale);
  return effectiveInputMTok * model.inputPerMTokUsd * tierMultiplier;
}

interface SingleThreadResult {
  estimate: ModeEstimate;
  costMicros: number;
}

function simulateSingleThread(
  totalCalls: number,
  callsPerAgent: number,
  growthPerAgentK: number,
  ceilingK: number,
  model: ModelRate,
): SingleThreadResult {
  // All prefix math runs in integer ticks (1 tick = 1k / callsPerAgent) to prevent float threshold drift.
  const scale = callsPerAgent;
  const baseTicks = DELEGATION_RATES.basePrefixK * scale;
  const stepDeltaTicks = growthPerAgentK;
  const ceilingTicks = ceilingK * scale;
  const thresholdTicks = DELEGATION_RATES.longCtxThresholdK * scale;
  const postCompactTicks = DELEGATION_RATES.postCompactK * scale;
  const cacheBustWriteTicks = DELEGATION_RATES.cacheBustWriteK * scale;

  let contextTicks = baseTicks;
  let peakContextTicks = 0;
  let workInputTicks = 0;
  let totalInputTicks = 0;
  let cachedReadTicks = 0;
  let cacheWriteTicks = 0;
  let outputTokens = 0;
  let surchargeSteps = 0;
  let summarySurchargeSteps = 0;
  let compactions = 0;
  let compactionSummaryCostUsd = 0;
  let rawCostUsd = 0;

  for (let step = 1; step <= totalCalls; step += 1) {
    let stepCacheReadTicks: number;
    let stepCacheWriteTicks: number;

    if (step === 1) {
      contextTicks = baseTicks;
      stepCacheReadTicks = 0;
      stepCacheWriteTicks = baseTicks;
    } else {
      const crossingContextTicks = contextTicks + stepDeltaTicks;
      if (crossingContextTicks > ceilingTicks) {
        compactions += 1;
        const summarySurcharge = crossingContextTicks > thresholdTicks;
        if (summarySurcharge) {
          summarySurchargeSteps += 1;
        }
        const summaryInMult = summarySurcharge ? DELEGATION_RATES.longCtxInputMultiplier : 1;
        const summaryOutMult = summarySurcharge ? DELEGATION_RATES.longCtxOutputMultiplier : 1;
        const summaryCost =
          ((crossingContextTicks * DELEGATION_RATES.cacheReadMultiplier) / (1_000 * scale)) *
            model.inputPerMTokUsd *
            summaryInMult +
          (DELEGATION_RATES.summaryOutputK / 1_000) * model.outputPerMTokUsd * summaryOutMult;

        compactionSummaryCostUsd += summaryCost;
        rawCostUsd += summaryCost;
        totalInputTicks += crossingContextTicks;
        cachedReadTicks += crossingContextTicks;
        outputTokens += DELEGATION_RATES.summaryOutputK * 1_000;

        // Reset to post-compaction prefix and charge the 44k cache-bust write on the following work call.
        contextTicks = postCompactTicks;
        stepCacheWriteTicks = cacheBustWriteTicks;
        stepCacheReadTicks = postCompactTicks - cacheBustWriteTicks;
      } else {
        stepCacheReadTicks = contextTicks;
        stepCacheWriteTicks = stepDeltaTicks;
        contextTicks = crossingContextTicks;
      }
    }

    if (contextTicks > peakContextTicks) {
      peakContextTicks = contextTicks;
    }
    const isSurcharge = contextTicks > thresholdTicks;
    if (isSurcharge) {
      surchargeSteps += 1;
    }

    workInputTicks += contextTicks;
    totalInputTicks += contextTicks;
    cachedReadTicks += stepCacheReadTicks;
    cacheWriteTicks += stepCacheWriteTicks;
    rawCostUsd += stepInputCostUsdFromTicks(
      stepCacheReadTicks,
      stepCacheWriteTicks,
      isSurcharge,
      scale,
      model,
    );
  }

  const totalInputTokens = (totalInputTicks * 1_000) / scale;
  const cachedReadTokens = (cachedReadTicks * 1_000) / scale;
  const cacheWriteTokens = (cacheWriteTicks * 1_000) / scale;
  const costMicros = Math.round(rawCostUsd * MICROS_PER_USD);

  return {
    costMicros,
    estimate: {
      totalCalls,
      callsPerThread: totalCalls,
      avgContextK: totalCalls > 0 ? workInputTicks / totalCalls / scale : 0,
      peakContextK: peakContextTicks / scale,
      totalInputTokens,
      workerInputTokens: totalInputTokens,
      coordinatorInputTokens: 0,
      cachedReadTokens,
      cacheWriteTokens,
      outputTokens,
      effectiveCacheHitRate: totalInputTicks > 0 ? cachedReadTicks / totalInputTicks : 0,
      surchargeSteps,
      summarySurchargeSteps,
      exceedsLongContextCliff: surchargeSteps > 0 || summarySurchargeSteps > 0,
      compactions,
      compactionSummaryCostUsd,
      estimatedCostUsd: costMicros / MICROS_PER_USD,
    },
  };
}

interface WorkerSimulation {
  workerInputTokens: number;
  cachedReadTokens: number;
  cacheWriteTokens: number;
  peakContextK: number;
  surchargeSteps: number;
  costMicros: number;
}

function simulateScopedWorkers(
  scopedAgents: number,
  callsPerAgent: number,
  growthPerAgentK: number,
  model: ModelRate,
): WorkerSimulation {
  const scale = callsPerAgent;
  const baseTicks = DELEGATION_RATES.basePrefixK * scale;
  const stepDeltaTicks = growthPerAgentK;
  const thresholdTicks = DELEGATION_RATES.longCtxThresholdK * scale;

  let singleWorkerInputTicks = 0;
  let singleWorkerCachedReadTicks = 0;
  let singleWorkerCacheWriteTicks = 0;
  let singleWorkerPeakTicks = 0;
  let singleWorkerSurchargeSteps = 0;
  let singleWorkerRawCostUsd = 0;

  for (let step = 1; step <= callsPerAgent; step += 1) {
    const contextTicks = baseTicks + (step - 1) * stepDeltaTicks;
    const stepCacheReadTicks = step === 1 ? 0 : contextTicks - stepDeltaTicks;
    const stepCacheWriteTicks = step === 1 ? baseTicks : stepDeltaTicks;
    const isSurcharge = contextTicks > thresholdTicks;

    if (contextTicks > singleWorkerPeakTicks) {
      singleWorkerPeakTicks = contextTicks;
    }
    if (isSurcharge) {
      singleWorkerSurchargeSteps += 1;
    }

    singleWorkerInputTicks += contextTicks;
    singleWorkerCachedReadTicks += stepCacheReadTicks;
    singleWorkerCacheWriteTicks += stepCacheWriteTicks;
    singleWorkerRawCostUsd += stepInputCostUsdFromTicks(
      stepCacheReadTicks,
      stepCacheWriteTicks,
      isSurcharge,
      scale,
      model,
    );
  }

  return {
    workerInputTokens: ((singleWorkerInputTicks * 1_000) / scale) * scopedAgents,
    cachedReadTokens: ((singleWorkerCachedReadTicks * 1_000) / scale) * scopedAgents,
    cacheWriteTokens: ((singleWorkerCacheWriteTicks * 1_000) / scale) * scopedAgents,
    peakContextK: singleWorkerPeakTicks / scale,
    surchargeSteps: singleWorkerSurchargeSteps * scopedAgents,
    costMicros: Math.round(singleWorkerRawCostUsd * scopedAgents * MICROS_PER_USD),
  };
}

export function computeDelegationComparison(raw: DelegationInput): DelegationComparison {
  const input: DelegationInput = {
    scopedAgents: Math.round(
      clamp(raw.scopedAgents, DELEGATION_LIMITS.scopedAgents.min, DELEGATION_LIMITS.scopedAgents.max),
    ),
    callsPerAgent: Math.round(
      clamp(
        raw.callsPerAgent,
        DELEGATION_LIMITS.callsPerAgent.min,
        DELEGATION_LIMITS.callsPerAgent.max,
      ),
    ),
    growthPerAgentK: Math.round(
      clamp(
        raw.growthPerAgentK,
        DELEGATION_LIMITS.growthPerAgentK.min,
        DELEGATION_LIMITS.growthPerAgentK.max,
      ),
    ),
    baselineCeiling: normalizeCeiling(raw.baselineCeiling),
    routingMode: normalizeRoutingMode(raw.routingMode),
  };

  const totalCalls = input.scopedAgents * input.callsPerAgent;
  const ceilingK = BASELINE_CEILINGS_K[input.baselineCeiling];

  const rootModel = DELEGATION_RATES.frontierModel;
  const workerModel =
    input.routingMode === "roleRouted" ? DELEGATION_RATES.routedWorkerModel : rootModel;

  const { estimate: single, costMicros: singleCostMicros } = simulateSingleThread(
    totalCalls,
    input.callsPerAgent,
    input.growthPerAgentK,
    ceilingK,
    rootModel,
  );
  const workersAtRoot = simulateScopedWorkers(
    input.scopedAgents,
    input.callsPerAgent,
    input.growthPerAgentK,
    rootModel,
  );
  const workersActual =
    input.routingMode === "roleRouted"
      ? simulateScopedWorkers(
          input.scopedAgents,
          input.callsPerAgent,
          input.growthPerAgentK,
          workerModel,
        )
      : workersAtRoot;

  // Coordinator always runs on the frontier/root model and is explicitly included in team spend.
  const coordOverheadMicros = Math.round(workersAtRoot.costMicros * DELEGATION_RATES.coordOverheadPct);
  const teamAtRootCostMicros = workersAtRoot.costMicros + coordOverheadMicros;
  const teamActualCostMicros = workersActual.costMicros + coordOverheadMicros;

  const coordinatorInputTokens = workersActual.workerInputTokens * DELEGATION_RATES.coordOverheadPct;
  const teamTotalInputTokens = workersActual.workerInputTokens + coordinatorInputTokens;
  const teamCachedReadTokens =
    workersActual.cachedReadTokens * (1 + DELEGATION_RATES.coordOverheadPct);
  const teamCacheWriteTokens =
    workersActual.cacheWriteTokens * (1 + DELEGATION_RATES.coordOverheadPct);

  const team: ModeEstimate = {
    totalCalls,
    callsPerThread: input.callsPerAgent,
    avgContextK: totalCalls > 0 ? workersActual.workerInputTokens / totalCalls / 1_000 : 0,
    peakContextK: workersActual.peakContextK,
    totalInputTokens: teamTotalInputTokens,
    workerInputTokens: workersActual.workerInputTokens,
    coordinatorInputTokens,
    cachedReadTokens: teamCachedReadTokens,
    cacheWriteTokens: teamCacheWriteTokens,
    outputTokens: 0,
    effectiveCacheHitRate: teamTotalInputTokens > 0 ? teamCachedReadTokens / teamTotalInputTokens : 0,
    surchargeSteps: workersActual.surchargeSteps,
    summarySurchargeSteps: 0,
    exceedsLongContextCliff: workersActual.surchargeSteps > 0,
    compactions: 0,
    compactionSummaryCostUsd: 0,
    estimatedCostUsd: teamActualCostMicros / MICROS_PER_USD,
  };

  // Canonical decomposition: derive netSavingsUsd directly from the component USD values so strict === holds.
  const routingSavingsUsd = (teamAtRootCostMicros - teamActualCostMicros) / MICROS_PER_USD;
  const contextWindowDeltaUsd = (singleCostMicros - workersAtRoot.costMicros) / MICROS_PER_USD;
  const coordOverheadUsd = coordOverheadMicros / MICROS_PER_USD;
  const netSavingsUsd = contextWindowDeltaUsd + routingSavingsUsd - coordOverheadUsd;
  const netSavingsPct =
    single.estimatedCostUsd > 0 ? (netSavingsUsd / single.estimatedCostUsd) * 100 : 0;

  const roundedPartsCents =
    usdToDisplayedCents(contextWindowDeltaUsd) +
    usdToDisplayedCents(routingSavingsUsd) +
    usdToDisplayedCents(-coordOverheadUsd);
  const roundedNetCents = usdToDisplayedCents(netSavingsUsd);
  const hasCentRoundingDiff = roundedPartsCents !== roundedNetCents;

  const inputTokensDelta = single.totalInputTokens - team.totalInputTokens;
  const inputTokensDeltaPct =
    single.totalInputTokens > 0 ? (inputTokensDelta / single.totalInputTokens) * 100 : 0;

  return {
    input,
    ceilingK,
    single,
    team,
    decomposition: {
      routingSavingsUsd,
      contextWindowDeltaUsd,
      coordOverheadUsd,
      netSavingsUsd,
      netSavingsPct,
      hasCentRoundingDiff,
    },
    compactionsAvoided: Math.max(0, single.compactions - team.compactions),
    inputTokensDelta,
    inputTokensDeltaPct,
    teamUsesMoreTokens: team.totalInputTokens > single.totalInputTokens,
    costDeltaUsd: netSavingsUsd,
    costDeltaPct: netSavingsPct,
    teamCostsMore: teamActualCostMicros > singleCostMicros,
  };
}

export function formatTokens(tokens: number): string {
  if (Math.abs(tokens) >= 1_000_000) {
    return `${(tokens / 1_000_000).toFixed(1)}M`;
  }
  return `${Math.round(tokens / 1_000)}k`;
}

export function usdToDisplayedCents(usd: number): number {
  const absCents = Math.round(Number(Math.abs(usd).toFixed(2)) * 100);
  if (absCents === 0) {
    return 0;
  }
  return usd < 0 ? -absCents : absCents;
}

function formatAbsCents(absCents: number): string {
  const dollars = Math.floor(absCents / 100);
  const cents = absCents % 100;
  return `${dollars}.${cents.toString().padStart(2, "0")}`;
}

export function formatUsd(usd: number): string {
  const cents = usdToDisplayedCents(usd);
  const fixed = formatAbsCents(Math.abs(cents));
  return cents < 0 ? `-$${fixed}` : `$${fixed}`;
}

export function formatSignedUsd(usd: number): string {
  const cents = usdToDisplayedCents(usd);
  if (cents === 0) {
    return "$0.00";
  }
  const fixed = formatAbsCents(Math.abs(cents));
  return cents < 0 ? `-$${fixed}` : `+$${fixed}`;
}

export function formatPercent(pct: number): string {
  const abs = Math.abs(pct);
  const rounded =
    Number.isInteger(Math.round(abs * 10) / 10) && Math.abs(abs - Math.round(abs)) < 0.05
      ? `${Math.round(abs)}%`
      : `${abs.toFixed(1)}%`;
  return pct < 0 && rounded !== "0%" && rounded !== "0.0%" ? `-${rounded}` : rounded;
}
