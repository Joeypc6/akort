import Foundation
import Observation

public enum BackendMode: Equatable, Sendable {
    case shadow
    case grpc(endpoint: String)
}

public enum EnvironmentTransport: String, CaseIterable, Codable, Sendable {
    case local = "Local"
    case lan = "LAN"
    case tailscale = "Tailscale"
    case ssh = "SSH"
    case selfHostedRelay = "Self-hosted relay"
}

public enum AccountLifecycleStatus: String, CaseIterable, Codable, Sendable {
    case active = "ACCOUNT_STATUS_ACTIVE"
    case cooldown = "ACCOUNT_STATUS_COOLDOWN"
    case draining = "ACCOUNT_STATUS_DRAINING"
    case disabled = "ACCOUNT_STATUS_DISABLED"
    case disconnected = "ACCOUNT_STATUS_DISCONNECTED"

    public var displayName: String {
        switch self {
        case .active: "Active"
        case .cooldown: "Cooldown"
        case .draining: "Draining"
        case .disabled: "Disabled"
        case .disconnected: "Disconnected"
        }
    }
}

public enum AccountDrainPolicy: String, Codable, Sendable {
    case keepPins = "ACCOUNT_DRAIN_KEEP_PINS"
    case forceMigratePins = "ACCOUNT_DRAIN_FORCE_MIGRATE_PINS"
}

public enum FailbackPolicy: String, CaseIterable, Codable, Sendable, Identifiable {
    case newAgentsImmediately
    case nextTurn
    case manual

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .newAgentsImmediately: "New agents immediately"
        case .nextTurn: "Next turn"
        case .manual: "Manual"
        }
    }

    public var subtitle: String {
        switch self {
        case .newAgentsImmediately: "Return new launches to primary on recovery while preserving active pins."
        case .nextTurn: "Switch eligible work at the next safe turn boundary."
        case .manual: "Require an explicit switch bound to the current pin generation."
        }
    }
}

public enum RecoveryOutcomeStatus: String, Codable, Sendable {
    case resumed = "RESUMED"
    case stillPaused = "STILL_PAUSED"
    case failedRetryable = "FAILED_RETRYABLE"
    case skipped = "SKIPPED"
}

public enum CapabilitySupport: String, Codable, Sendable {
    case supported
    case partial
    case unavailable
    case unknown

    public var glyph: String {
        switch self {
        case .supported: "●"
        case .partial: "◐"
        case .unavailable: "—"
        case .unknown: "?"
        }
    }

    public var accessibleLabel: String {
        switch self {
        case .supported: "Supported"
        case .partial: "Partial"
        case .unavailable: "Unavailable"
        case .unknown: "Unknown"
        }
    }
}

public struct PageInfo: Equatable, Codable, Sendable {
    public let nextPageToken: String?
    public let hasMore: Bool

    public init(nextPageToken: String?, hasMore: Bool) {
        self.nextPageToken = nextPageToken
        self.hasMore = hasMore
    }
}

public struct RecoveryBatch: Equatable, Codable, Sendable, Identifiable {
    public let recoveryId: String
    public let revision: UInt64
    public let createdAtMs: Int64
    public let totalLeads: UInt32
    public let unresolvedCount: UInt32

    public var id: String { recoveryId }

    public init(
        recoveryId: String,
        revision: UInt64,
        createdAtMs: Int64,
        totalLeads: UInt32,
        unresolvedCount: UInt32
    ) {
        self.recoveryId = recoveryId
        self.revision = revision
        self.createdAtMs = createdAtMs
        self.totalLeads = totalLeads
        self.unresolvedCount = unresolvedCount
    }
}

public struct RecoveryLeadOutcome: Equatable, Codable, Sendable, Identifiable {
    public let leadId: String
    public let status: RecoveryOutcomeStatus
    public let errorClass: String?
    public let detail: String

    public var id: String { leadId }

    public init(leadId: String, status: RecoveryOutcomeStatus, errorClass: String? = nil, detail: String) {
        self.leadId = leadId
        self.status = status
        self.errorClass = errorClass
        self.detail = detail
    }
}

public struct RecoveryLeadEntry: Equatable, Codable, Sendable, Identifiable {
    public let leadId: String
    public let title: String
    public let missionName: String
    public let unresolved: Bool
    public let eligible: Bool
    public let lastOutcome: RecoveryLeadOutcome?

    public var id: String { leadId }

    public init(
        leadId: String,
        title: String,
        missionName: String,
        unresolved: Bool,
        eligible: Bool,
        lastOutcome: RecoveryLeadOutcome? = nil
    ) {
        self.leadId = leadId
        self.title = title
        self.missionName = missionName
        self.unresolved = unresolved
        self.eligible = eligible
        self.lastOutcome = lastOutcome
    }
}

public struct RecoveryLeadPage: Equatable, Sendable {
    public let leads: [RecoveryLeadEntry]
    public let pageInfo: PageInfo
}

public struct ResumeAllResponse: Equatable, Sendable {
    public let recoveryId: String
    public let outcomes: [RecoveryLeadOutcome]
    public let pageInfo: PageInfo
    public let remainingUnresolved: UInt32
}

public struct MissionRow: Equatable, Identifiable, Sendable {
    public let id: String
    public let project: String
    public let title: String
    public let hostBadge: String
    public let state: AgentState
    public let overlay: ReconnectingOverlay?
    public let activeAgentCount: Int
    public let updatedLabel: String
    public let rootThreadId: String
}

public struct ThreadMessage: Equatable, Identifiable, Sendable {
    public let id: String
    public let author: String
    public let roleBadge: String
    public let body: String
    public let timestamp: String
    public let isDecision: Bool
    public let isError: Bool
    public let spawnSubtreeNodeId: String?
    public let spawnLabel: String?
}

public struct PendingOutboxItem: Equatable, Identifiable, Sendable {
    public let clientRequestId: String
    public let threadId: String
    public let body: String
    public let createdAtLabel: String

    public var id: String { clientRequestId }
}

public struct TreeNodeRow: Equatable, Identifiable, Sendable {
    public let id: String
    public let parentId: String?
    public let missionId: String
    public let title: String
    public let roleLabel: String
    public let depth: Int
    public let state: AgentState
    public let overlay: ReconnectingOverlay?
    public let foldedCount: Int
    public let hasBlockingDescendant: Bool
    public let threadId: String
}

public struct NeedsYouOption: Equatable, Identifiable, Sendable {
    public let id: String
    public let label: String
    public let isRecommended: Bool
}

public struct NeedsYouItem: Equatable, Identifiable, Sendable {
    public let requestId: String
    public let project: String
    public let mission: String
    public let agent: String
    public let machine: String
    public let ageLabel: String
    public let isBlocking: Bool
    public let title: String
    public let evidenceSummary: String
    public let options: [NeedsYouOption]
    public let desktopOutcome: String?

    public var id: String { requestId }
}

public struct SovereignMachine: Equatable, Identifiable, Sendable {
    public let id: String
    public let name: String
    public let transport: EnvironmentTransport
    public let latencyMs: Int
    public let lastContact: String
    public let loadSummary: String
    public let activeRoots: Int
    public let staleInterval: String
    public let isConnected: Bool
    public let isCurrent: Bool
}

public struct HarnessCapabilityRow: Equatable, Identifiable, Sendable {
    public let id: String
    public let name: String
    public let statusLabel: String
    public let fields: [CapabilitySupport]

    public static let orderedColumns = [
        "Tools", "MCP", "Images", "Plan", "Resume", "Subagents", "Effort", "Cost"
    ]
}

public struct AccountRecord: Equatable, Identifiable, Sendable {
    public let id: String
    public let harnessId: String
    public let harnessName: String
    public let label: String
    public let status: AccountLifecycleStatus
    public let activePins: Int
    public let pinGeneration: UInt64
    public let headroomSummary: String
    public let resetFiveHour: String
    public let resetWeekly: String
    public let sampleAge: String
    public let rolloverNote: String?
    public let localSlotsSummary: String?
}

public struct SetAccountStatusRequest: Equatable, Sendable {
    public let harnessId: String
    public let accountId: String
    public let status: AccountLifecycleStatus
    public let drainPolicy: AccountDrainPolicy
    public let idempotencyKey: String
}

public struct FallbackEntry: Equatable, Identifiable, Codable, Sendable {
    public let id: String
    public let harnessId: String
    public let harnessDisplay: String
    public let model: String
    public let effort: String
    public let poolLabel: String
    public let eligible: Bool
    public let skippedReason: String?

    public init(
        id: String,
        harnessId: String,
        harnessDisplay: String,
        model: String,
        effort: String,
        poolLabel: String,
        eligible: Bool = true,
        skippedReason: String? = nil
    ) {
        self.id = id
        self.harnessId = harnessId
        self.harnessDisplay = harnessDisplay
        self.model = model
        self.effort = effort
        self.poolLabel = poolLabel
        self.eligible = eligible
        self.skippedReason = skippedReason
    }
}

public struct FallbackPolicy: Equatable, Codable, Sendable {
    public let scopeLabel: String
    public let revision: UInt64
    public var entries: [FallbackEntry]
    public var onMacroQuota: Bool
    public var onProviderOutageAfterSecs: UInt32?
    public var onModelError: Bool
    public var onOfflineUseLocal: Bool
    public var failbackPolicy: FailbackPolicy
}

public protocol AkortMobileClient: Sendable {
    var mode: BackendMode { get }
    func fetchMissions() async -> [MissionRow]
    func fetchThreadMessages(threadId: String) async -> [ThreadMessage]
    func fetchTreeNodes(missionId: String) async -> [TreeNodeRow]
    func fetchNeedsYou() async -> [NeedsYouItem]
    func fetchMachines() async -> [SovereignMachine]
    func fetchCapabilities() async -> [HarnessCapabilityRow]
    func fetchAccounts() async -> [AccountRecord]
    func fetchFallbackPolicy() async -> FallbackPolicy
    func fetchRecoveryBatch() async -> RecoveryBatch?
    func listRecoveryLeads(recoveryId: String, pageToken: String?) async -> RecoveryLeadPage
    func resumeAll(recoveryId: String, leadIds: [String], idempotencyKey: String) async -> ResumeAllResponse
    func listRecoveryOutcomes(recoveryId: String, idempotencyKey: String, pageToken: String?) async -> ResumeAllResponse
    func setAccountStatus(_ request: SetAccountStatusRequest) async -> AccountRecord?
    func setFallbackPolicy(_ policy: FallbackPolicy) async -> FallbackPolicy
}

public actor ShadowAkortMobileClient: AkortMobileClient {
    public let mode: BackendMode

    private var batch: RecoveryBatch
    private var leads: [RecoveryLeadEntry]
    private var outcomesByKey: [String: [RecoveryLeadOutcome]] = [:]
    private var accounts: [AccountRecord]
    private var fallbackPolicy: FallbackPolicy

    public init(mode: BackendMode = .shadow) {
        self.mode = mode
        self.batch = RecoveryBatch(
            recoveryId: "rec-atlas-01",
            revision: 4,
            createdAtMs: 1_734_100_000_000,
            totalLeads: 3,
            unresolvedCount: 3
        )
        self.leads = [
            RecoveryLeadEntry(leadId: "lead-01", title: "Location stream", missionName: "Atlas", unresolved: true, eligible: true),
            RecoveryLeadEntry(leadId: "lead-02", title: "Map view", missionName: "Atlas", unresolved: true, eligible: true),
            RecoveryLeadEntry(leadId: "lead-03", title: "CI triage #92", missionName: "Beacon", unresolved: true, eligible: true)
        ]
        self.accounts = [
            AccountRecord(
                id: "acct-claude-team",
                harnessId: "claude",
                harnessName: "Claude",
                label: "Team",
                status: .active,
                activePins: 4,
                pinGeneration: 12,
                headroomSummary: "78% headroom",
                resetFiveHour: "5h reset 2h 14m",
                resetWeekly: "Weekly reset Thu 09:00",
                sampleAge: "14s ago",
                rolloverNote: nil,
                localSlotsSummary: nil
            ),
            AccountRecord(
                id: "acct-codex-north",
                harnessId: "codex",
                harnessName: "Codex",
                label: "North",
                status: .active,
                activePins: 2,
                pinGeneration: 8,
                headroomSummary: "64% headroom",
                resetFiveHour: "5h reset 48m",
                resetWeekly: "Weekly reset Sun 00:00",
                sampleAge: "9s ago",
                rolloverNote: "10:42 Codex Studio → North · macro quota",
                localSlotsSummary: nil
            ),
            AccountRecord(
                id: "acct-ag-main",
                harnessId: "antigravity",
                harnessName: "Antigravity",
                label: "Main",
                status: .active,
                activePins: 1,
                pinGeneration: 5,
                headroomSummary: "91% headroom",
                resetFiveHour: "5h reset 4h 05m",
                resetWeekly: "Weekly reset Mon 00:00",
                sampleAge: "22s ago",
                rolloverNote: nil,
                localSlotsSummary: nil
            ),
            AccountRecord(
                id: "acct-opencode-studio",
                harnessId: "opencode",
                harnessName: "OpenCode",
                label: "Studio",
                status: .cooldown,
                activePins: 1,
                pinGeneration: 3,
                headroomSummary: "Burst 429 · retry 38s",
                resetFiveHour: "5h reset 1h 12m",
                resetWeekly: "Weekly reset Fri 18:00",
                sampleAge: "5s ago",
                rolloverNote: nil,
                localSlotsSummary: nil
            ),
            AccountRecord(
                id: "acct-custom-acp",
                harnessId: "custom-acp",
                harnessName: "Custom ACP",
                label: "Internal Runner",
                status: .disabled,
                activePins: 0,
                pinGeneration: 1,
                headroomSummary: "Permission review required",
                resetFiveHour: "Telemetry unknown",
                resetWeekly: "Telemetry unknown",
                sampleAge: "4m ago",
                rolloverNote: nil,
                localSlotsSummary: nil
            ),
            AccountRecord(
                id: "acct-local-vllm",
                harnessId: "local-v1",
                harnessName: "Local /v1 (vLLM · Studio)",
                label: "Studio GPU",
                status: .active,
                activePins: 1,
                pinGeneration: 4,
                headroomSummary: "Qwen4-35B-A3B",
                resetFiveHour: "Prefix cache 3m",
                resetWeekly: "Local endpoint reachable",
                sampleAge: "3s ago",
                rolloverNote: nil,
                localSlotsSummary: "Slots 2/4 · prefix cache 3m"
            )
        ]
        self.fallbackPolicy = FallbackPolicy(
            scopeLabel: "Role · Coordinator",
            revision: 7,
            entries: [
                FallbackEntry(id: "fb-1", harnessId: "claude", harnessDisplay: "Claude", model: "Claude Opus", effort: "high", poolLabel: "Team"),
                FallbackEntry(id: "fb-2", harnessId: "codex", harnessDisplay: "Codex", model: "Codex GPT-5", effort: "high", poolLabel: "North"),
                FallbackEntry(id: "fb-3", harnessId: "antigravity", harnessDisplay: "Antigravity", model: "Antigravity Neon", effort: "medium", poolLabel: "Main"),
                FallbackEntry(id: "fb-4", harnessId: "local-v1", harnessDisplay: "Local /v1 (vLLM · Studio)", model: "Qwen4-35B-A3B", effort: "default", poolLabel: "Studio GPU")
            ],
            onMacroQuota: true,
            onProviderOutageAfterSecs: 90,
            onModelError: true,
            onOfflineUseLocal: true,
            failbackPolicy: .newAgentsImmediately
        )
    }

    public func fetchMissions() async -> [MissionRow] {
        [
            MissionRow(
                id: "mission-atlas",
                project: "Atlas",
                title: "Live courier tracking",
                hostBadge: "studio-mbp · LAN",
                state: .running,
                overlay: ReconnectingOverlay(attempt: 2, probeFailingSecondsAgo: 18),
                activeAgentCount: 6,
                updatedLabel: "14s",
                rootThreadId: "thread-atlas-root"
            ),
            MissionRow(
                id: "mission-beacon",
                project: "Beacon",
                title: "Release pipeline #92",
                hostBadge: "north-box · Tailscale",
                state: .needsYou,
                overlay: nil,
                activeAgentCount: 3,
                updatedLabel: "2m",
                rootThreadId: "thread-beacon-root"
            ),
            MissionRow(
                id: "mission-cedar",
                project: "Cedar",
                title: "Schema migration audit",
                hostBadge: "studio-mbp · LAN",
                state: .waiting,
                overlay: nil,
                activeAgentCount: 2,
                updatedLabel: "9m",
                rootThreadId: "thread-cedar-root"
            )
        ]
    }

    public func fetchThreadMessages(threadId: String) async -> [ThreadMessage] {
        [
            ThreadMessage(
                id: "msg-1",
                author: "Coordinator",
                roleBadge: "Root",
                body: "Split live courier tracking into Location stream ingestion and Map view rendering. Waiting on refresh cadence decision.",
                timestamp: "10:39",
                isDecision: true,
                isError: false,
                spawnSubtreeNodeId: "node-location",
                spawnLabel: "Location stream · 2 children"
            ),
            ThreadMessage(
                id: "msg-2",
                author: "Map view",
                roleBadge: "Worker",
                body: "Provider probe returned 503 during tile diff check. Session and account pin preserved while reconnecting.",
                timestamp: "10:42",
                isDecision: false,
                isError: true,
                spawnSubtreeNodeId: nil,
                spawnLabel: nil
            ),
            ThreadMessage(
                id: "msg-3",
                author: "Location stream",
                roleBadge: "Lead",
                body: "WebSocket frame parser verified against replay fixtures. Ready to wire 2s or 5s refresh interval once answered.",
                timestamp: "10:44",
                isDecision: false,
                isError: false,
                spawnSubtreeNodeId: nil,
                spawnLabel: nil
            )
        ]
    }

    public func fetchTreeNodes(missionId: String) async -> [TreeNodeRow] {
        [
            TreeNodeRow(id: "node-root", parentId: nil, missionId: missionId, title: "Atlas Coordinator", roleLabel: "Root", depth: 0, state: .running, overlay: nil, foldedCount: 0, hasBlockingDescendant: true, threadId: "thread-atlas-root"),
            TreeNodeRow(id: "node-location", parentId: "node-root", missionId: missionId, title: "Location stream", roleLabel: "Lead", depth: 1, state: .running, overlay: nil, foldedCount: 0, hasBlockingDescendant: false, threadId: "thread-location"),
            TreeNodeRow(id: "node-socket", parentId: "node-location", missionId: missionId, title: "Courier frame parser", roleLabel: "Worker", depth: 2, state: .done, overlay: nil, foldedCount: 0, hasBlockingDescendant: false, threadId: "thread-socket"),
            TreeNodeRow(id: "node-map", parentId: "node-location", missionId: missionId, title: "Map view", roleLabel: "Worker", depth: 2, state: .waiting, overlay: ReconnectingOverlay(attempt: 2, probeFailingSecondsAgo: 18), foldedCount: 0, hasBlockingDescendant: true, threadId: "thread-map"),
            TreeNodeRow(id: "node-cluster", parentId: "node-map", missionId: missionId, title: "Pin clustering pass", roleLabel: "Worker", depth: 3, state: .needsYou, overlay: nil, foldedCount: 0, hasBlockingDescendant: false, threadId: "thread-cluster"),
            TreeNodeRow(id: "node-tile-cache", parentId: "node-cluster", missionId: missionId, title: "Viewport tile cache", roleLabel: "Worker", depth: 4, state: .queued, overlay: nil, foldedCount: 118, hasBlockingDescendant: false, threadId: "thread-tile-cache"),
            TreeNodeRow(id: "node-deep-verify", parentId: "node-tile-cache", missionId: missionId, title: "Offline replay check", roleLabel: "Verifier", depth: 5, state: .running, overlay: nil, foldedCount: 0, hasBlockingDescendant: false, threadId: "thread-deep-verify")
        ]
    }

    public func fetchNeedsYou() async -> [NeedsYouItem] {
        [
            NeedsYouItem(
                requestId: "req-atlas-refresh",
                project: "Atlas",
                mission: "Live courier tracking",
                agent: "Map view",
                machine: "studio-mbp",
                ageLabel: "3m",
                isBlocking: true,
                title: "Choose courier map refresh interval",
                evidenceSummary: "2s keeps pins fluid on LAN; 5s halves battery draw during cellular roaming.",
                options: [
                    NeedsYouOption(id: "opt-2s", label: "2 seconds (Recommended)", isRecommended: true),
                    NeedsYouOption(id: "opt-5s", label: "5 seconds adaptive", isRecommended: false),
                    NeedsYouOption(id: "opt-manual", label: "Manual pull only", isRecommended: false)
                ],
                desktopOutcome: nil
            ),
            NeedsYouItem(
                requestId: "req-beacon-ci-92",
                project: "Beacon",
                mission: "Release pipeline #92",
                agent: "CI Verifier",
                machine: "north-box",
                ageLabel: "11m",
                isBlocking: true,
                title: "Beacon #92 failed CI check on integration-smoke",
                evidenceSummary: "2/184 tests failed in checkout_retry_test.rs after flake timeout. Logs attached by reference.",
                options: [
                    NeedsYouOption(id: "opt-rerun", label: "Re-run failed job (Recommended)", isRecommended: true),
                    NeedsYouOption(id: "opt-investigate", label: "Pause merge and inspect logs", isRecommended: false)
                ],
                desktopOutcome: nil
            ),
            NeedsYouItem(
                requestId: "req-cedar-grant",
                project: "Cedar",
                mission: "Schema migration audit",
                agent: "Migration reviewer",
                machine: "studio-mbp",
                ageLabel: "19m",
                isBlocking: false,
                title: "Confirm read-only diff export",
                evidenceSummary: "Exports SQL diff summary to artifacts directory.",
                options: [
                    NeedsYouOption(id: "opt-allow", label: "Allow once", isRecommended: true),
                    NeedsYouOption(id: "opt-deny", label: "Skip export", isRecommended: false)
                ],
                desktopOutcome: "Answered on desktop: Allow once"
            )
        ]
    }

    public func fetchMachines() async -> [SovereignMachine] {
        [
            SovereignMachine(id: "env-studio", name: "studio-mbp", transport: .lan, latencyMs: 4, lastContact: "2s ago", loadSummary: "Load 1.4 · 48% RAM", activeRoots: 2, staleInterval: "15s", isConnected: true, isCurrent: true),
            SovereignMachine(id: "env-north", name: "north-box", transport: .tailscale, latencyMs: 28, lastContact: "6s ago", loadSummary: "Load 2.1 · 61% RAM", activeRoots: 1, staleInterval: "30s", isConnected: true, isCurrent: false),
            SovereignMachine(id: "env-ssh-gpu", name: "gpu-rack-01", transport: .ssh, latencyMs: 41, lastContact: "12s ago", loadSummary: "Load 0.8 · VRAM 62%", activeRoots: 0, staleInterval: "60s", isConnected: true, isCurrent: false),
            SovereignMachine(id: "env-relay", name: "home-relay", transport: .selfHostedRelay, latencyMs: 54, lastContact: "1m ago", loadSummary: "Load 0.3 · Standby", activeRoots: 0, staleInterval: "60s", isConnected: false, isCurrent: false)
        ]
    }

    public func fetchCapabilities() async -> [HarnessCapabilityRow] {
        [
            HarnessCapabilityRow(id: "claude", name: "Claude", statusLabel: "Connected", fields: [.supported, .supported, .supported, .supported, .supported, .supported, .supported, .supported]),
            HarnessCapabilityRow(id: "codex", name: "Codex", statusLabel: "Connected", fields: [.supported, .supported, .supported, .supported, .supported, .supported, .supported, .partial]),
            HarnessCapabilityRow(id: "antigravity", name: "Antigravity", statusLabel: "Connected", fields: [.supported, .supported, .supported, .supported, .supported, .supported, .supported, .supported]),
            HarnessCapabilityRow(id: "opencode", name: "OpenCode", statusLabel: "Connected", fields: [.supported, .supported, .partial, .supported, .partial, .supported, .partial, .supported]),
            HarnessCapabilityRow(id: "local-v1", name: "Local /v1 (vLLM · Studio)", statusLabel: "Connected", fields: [.supported, .supported, .partial, .partial, .partial, .supported, .unavailable, .partial]),
            HarnessCapabilityRow(id: "custom-acp", name: "Custom ACP", statusLabel: "Disabled", fields: [.supported, .partial, .unavailable, .unknown, .partial, .unavailable, .unavailable, .unknown])
        ]
    }

    public func fetchAccounts() async -> [AccountRecord] {
        accounts
    }

    public func fetchFallbackPolicy() async -> FallbackPolicy {
        fallbackPolicy
    }

    public func fetchRecoveryBatch() async -> RecoveryBatch? {
        batch
    }

    public func listRecoveryLeads(recoveryId: String, pageToken: String?) async -> RecoveryLeadPage {
        RecoveryLeadPage(leads: leads, pageInfo: PageInfo(nextPageToken: nil, hasMore: false))
    }

    public func resumeAll(recoveryId: String, leadIds: [String], idempotencyKey: String) async -> ResumeAllResponse {
        let sorted = Array(Set(leadIds)).sorted()
        var outcomes: [RecoveryLeadOutcome] = []
        for idx in leads.indices {
            if sorted.contains(leads[idx].leadId), leads[idx].unresolved, leads[idx].eligible {
                let outcome = RecoveryLeadOutcome(leadId: leads[idx].leadId, status: .resumed, detail: "Resumed cleanly")
                leads[idx] = RecoveryLeadEntry(
                    leadId: leads[idx].leadId,
                    title: leads[idx].title,
                    missionName: leads[idx].missionName,
                    unresolved: false,
                    eligible: false,
                    lastOutcome: outcome
                )
                outcomes.append(outcome)
            }
        }
        outcomesByKey[idempotencyKey] = outcomes
        let remaining = UInt32(leads.filter(\.unresolved).count)
        batch = RecoveryBatch(
            recoveryId: batch.recoveryId,
            revision: batch.revision + 1,
            createdAtMs: batch.createdAtMs,
            totalLeads: batch.totalLeads,
            unresolvedCount: remaining
        )
        return ResumeAllResponse(
            recoveryId: recoveryId,
            outcomes: outcomes,
            pageInfo: PageInfo(nextPageToken: nil, hasMore: false),
            remainingUnresolved: remaining
        )
    }

    public func listRecoveryOutcomes(recoveryId: String, idempotencyKey: String, pageToken: String?) async -> ResumeAllResponse {
        let outcomes = outcomesByKey[idempotencyKey] ?? []
        return ResumeAllResponse(
            recoveryId: recoveryId,
            outcomes: outcomes,
            pageInfo: PageInfo(nextPageToken: nil, hasMore: false),
            remainingUnresolved: UInt32(leads.filter(\.unresolved).count)
        )
    }

    public func setAccountStatus(_ request: SetAccountStatusRequest) async -> AccountRecord? {
        guard let idx = accounts.firstIndex(where: { $0.id == request.accountId }) else { return nil }
        let current = accounts[idx]
        let nextStatus: AccountLifecycleStatus
        let nextPins: Int
        switch (request.status, request.drainPolicy) {
        case (.disconnected, .keepPins) where current.activePins > 0:
            nextStatus = .draining
            nextPins = current.activePins
        case (.disconnected, .forceMigratePins):
            nextStatus = .disconnected
            nextPins = 0
        default:
            nextStatus = request.status
            nextPins = current.activePins
        }
        let updated = AccountRecord(
            id: current.id,
            harnessId: current.harnessId,
            harnessName: current.harnessName,
            label: current.label,
            status: nextStatus,
            activePins: nextPins,
            pinGeneration: current.pinGeneration + 1,
            headroomSummary: current.headroomSummary,
            resetFiveHour: current.resetFiveHour,
            resetWeekly: current.resetWeekly,
            sampleAge: "just now",
            rolloverNote: request.drainPolicy == .forceMigratePins ? "Pins force-migrated" : current.rolloverNote,
            localSlotsSummary: current.localSlotsSummary
        )
        accounts[idx] = updated
        return updated
    }

    public func setFallbackPolicy(_ policy: FallbackPolicy) async -> FallbackPolicy {
        let updated = FallbackPolicy(
            scopeLabel: policy.scopeLabel,
            revision: fallbackPolicy.revision + 1,
            entries: policy.entries,
            onMacroQuota: policy.onMacroQuota,
            onProviderOutageAfterSecs: policy.onProviderOutageAfterSecs,
            onModelError: policy.onModelError,
            onOfflineUseLocal: policy.onOfflineUseLocal,
            failbackPolicy: policy.failbackPolicy
        )
        fallbackPolicy = updated
        return updated
    }
}

@MainActor
@Observable
public final class AkortMobileStore {
    public let backendMode: BackendMode
    private let client: any AkortMobileClient

    public var missions: [MissionRow] = []
    public var messagesByThread: [String: [ThreadMessage]] = [:]
    public var treeNodes: [TreeNodeRow] = []
    public var needsYouItems: [NeedsYouItem] = []
    public var machines: [SovereignMachine] = []
    public var capabilities: [HarnessCapabilityRow] = []
    public var accounts: [AccountRecord] = []
    public var fallbackPolicy: FallbackPolicy?

    // Confirmed RecoveryBatch projection ordered monotonically by revision
    public private(set) var recoveryBatch: RecoveryBatch?
    public private(set) var recoveryLeads: [RecoveryLeadEntry] = []
    public private(set) var recoveryOutcomesByLead: [String: RecoveryLeadOutcome] = [:]
    public var isRecoveryBannerDismissed: Bool = false
    public var isResumingRecovery: Bool = false

    // Preserved drafts and offline queue scoped by thread ID
    public var draftsByThread: [String: String] = [:]
    public var pendingOutbox: [PendingOutboxItem] = []
    public var selectedMissionId: String? = "mission-atlas"
    public var isEnvironmentDisconnected: Bool = false

    public var confirmedRecoveryBannerCount: UInt32 {
        guard !isRecoveryBannerDismissed, let batch = recoveryBatch, batch.unresolvedCount > 0 else {
            return 0
        }
        return batch.unresolvedCount
    }

    public init(client: any AkortMobileClient = ShadowAkortMobileClient()) {
        self.client = client
        self.backendMode = client.mode
    }

    public func bootstrap() async {
        async let m = client.fetchMissions()
        async let n = client.fetchNeedsYou()
        async let env = client.fetchMachines()
        async let cap = client.fetchCapabilities()
        async let acc = client.fetchAccounts()
        async let pol = client.fetchFallbackPolicy()
        async let rec = client.fetchRecoveryBatch()

        missions = await m
        needsYouItems = await n
        machines = await env
        capabilities = await cap
        accounts = await acc
        fallbackPolicy = await pol
        if let batch = await rec {
            applyConfirmedRecoveryBatch(batch)
            let page = await client.listRecoveryLeads(recoveryId: batch.recoveryId, pageToken: nil)
            recoveryLeads = page.leads
        }
        if let selected = selectedMissionId {
            treeNodes = await client.fetchTreeNodes(missionId: selected)
        }
        if let rootThread = missions.first?.rootThreadId {
            messagesByThread[rootThread] = await client.fetchThreadMessages(threadId: rootThread)
        }
    }

    public func applyConfirmedRecoveryBatch(_ incoming: RecoveryBatch) {
        if let current = recoveryBatch,
           current.recoveryId == incoming.recoveryId,
           incoming.revision < current.revision {
            return
        }
        recoveryBatch = incoming
        if incoming.unresolvedCount == 0 {
            isRecoveryBannerDismissed = false
        }
    }

    public func mergeRecoveryAttemptResponse(_ response: ResumeAllResponse) {
        // Never set the banner count from remainingUnresolved; keep per-lead outcomes only
        for outcome in response.outcomes {
            recoveryOutcomesByLead[outcome.leadId] = outcome
        }
    }

    public func resumeAllUnresolvedLeads() async {
        guard !isResumingRecovery, let batch = recoveryBatch, batch.unresolvedCount > 0 else { return }
        isResumingRecovery = true
        defer { isResumingRecovery = false }

        let page = await client.listRecoveryLeads(recoveryId: batch.recoveryId, pageToken: nil)
        recoveryLeads = page.leads
        let eligibleIds = page.leads
            .filter { $0.unresolved && $0.eligible }
            .map(\.leadId)
            .sorted()
        guard !eligibleIds.isEmpty else { return }

        let key = UUID().uuidString.lowercased()
        let response = await client.resumeAll(
            recoveryId: batch.recoveryId,
            leadIds: eligibleIds,
            idempotencyKey: key
        )
        mergeRecoveryAttemptResponse(response)

        if let refreshed = await client.fetchRecoveryBatch() {
            applyConfirmedRecoveryBatch(refreshed)
        }
        let refreshedLeads = await client.listRecoveryLeads(recoveryId: batch.recoveryId, pageToken: nil)
        recoveryLeads = refreshedLeads.leads
    }

    public func dismissRecoveryBanner() {
        isRecoveryBannerDismissed = true
    }

    public func queueMessage(threadId: String, text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if isEnvironmentDisconnected {
            pendingOutbox.append(
                PendingOutboxItem(
                    clientRequestId: UUID().uuidString.lowercased(),
                    threadId: threadId,
                    body: trimmed,
                    createdAtLabel: "Pending on this device"
                )
            )
        } else {
            var list = messagesByThread[threadId] ?? []
            list.append(
                ThreadMessage(
                    id: UUID().uuidString.lowercased(),
                    author: "You",
                    roleBadge: "Queued",
                    body: trimmed,
                    timestamp: "Now",
                    isDecision: false,
                    isError: false,
                    spawnSubtreeNodeId: nil,
                    spawnLabel: nil
                )
            )
            messagesByThread[threadId] = list
        }
        draftsByThread[threadId] = ""
    }

    public func submitNeedsYouAnswer(requestId: String, answer: String) {
        guard !answer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        needsYouItems.removeAll { $0.requestId == requestId && $0.desktopOutcome == nil }
    }

    public func updateAccountStatus(
        harnessId: String,
        accountId: String,
        status: AccountLifecycleStatus,
        drainPolicy: AccountDrainPolicy
    ) async {
        let request = SetAccountStatusRequest(
            harnessId: harnessId,
            accountId: accountId,
            status: status,
            drainPolicy: drainPolicy,
            idempotencyKey: UUID().uuidString.lowercased()
        )
        if let updated = await client.setAccountStatus(request),
           let idx = accounts.firstIndex(where: { $0.id == updated.id }) {
            accounts[idx] = updated
        }
    }

    public func saveFallbackPolicy(_ policy: FallbackPolicy) async {
        let saved = await client.setFallbackPolicy(policy)
        fallbackPolicy = saved
    }
}
