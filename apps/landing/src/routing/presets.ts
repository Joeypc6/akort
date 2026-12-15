import { DELEGATION_DEFAULTS, type DelegationInput } from "./delegationMath";

export const DELEGATION_PRESETS = [
  {
    id: "solo",
    input: {
      scopedAgents: 3,
      callsPerAgent: 12,
      growthPerAgentK: 40,
      baselineCeiling: "compact200k",
      routingMode: "sameModel",
    },
  },
  { id: "team", input: DELEGATION_DEFAULTS },
  {
    id: "platform",
    input: {
      scopedAgents: 14,
      callsPerAgent: 35,
      growthPerAgentK: 90,
      baselineCeiling: "extended367k",
      routingMode: "roleRouted",
    },
  },
  {
    id: "refactor",
    input: {
      scopedAgents: 20,
      callsPerAgent: 50,
      growthPerAgentK: 120,
      baselineCeiling: "compact200k",
      routingMode: "roleRouted",
    },
  },
] as const satisfies readonly { id: string; input: DelegationInput }[];

export type DelegationPresetId = (typeof DELEGATION_PRESETS)[number]["id"];

export function findActivePreset(input: DelegationInput): DelegationPresetId | null {
  const match = DELEGATION_PRESETS.find(
    (preset) =>
      preset.input.scopedAgents === input.scopedAgents &&
      preset.input.callsPerAgent === input.callsPerAgent &&
      preset.input.growthPerAgentK === input.growthPerAgentK &&
      preset.input.baselineCeiling === input.baselineCeiling &&
      preset.input.routingMode === input.routingMode,
  );
  return match?.id ?? null;
}
