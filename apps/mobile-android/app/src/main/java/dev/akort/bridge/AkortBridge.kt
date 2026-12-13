package dev.akort.bridge

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.akort.theme.AgentState
import dev.akort.theme.ReconnectingOverlay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.util.UUID

sealed interface BackendMode {
    data object Shadow : BackendMode
    data class Grpc(val endpoint: String) : BackendMode
}

enum class EnvironmentTransport(val label: String) {
    Local("Local"),
    Lan("LAN"),
    Tailscale("Tailscale"),
    Ssh("SSH"),
    SelfHostedRelay("Self-hosted relay")
}

enum class AccountLifecycleStatus(val wireName: String, val displayName: String) {
    Active("ACCOUNT_STATUS_ACTIVE", "Active"),
    Cooldown("ACCOUNT_STATUS_COOLDOWN", "Cooldown"),
    Draining("ACCOUNT_STATUS_DRAINING", "Draining"),
    Disabled("ACCOUNT_STATUS_DISABLED", "Disabled"),
    Disconnected("ACCOUNT_STATUS_DISCONNECTED", "Disconnected")
}

enum class AccountDrainPolicy(val wireName: String) {
    KeepPins("ACCOUNT_DRAIN_KEEP_PINS"),
    ForceMigratePins("ACCOUNT_DRAIN_FORCE_MIGRATE_PINS")
}

enum class FailbackPolicy(val title: String, val subtitle: String) {
    NewAgentsImmediately(
        "New agents immediately",
        "Return new launches to primary on recovery while preserving active pins."
    ),
    NextTurn(
        "Next turn",
        "Switch eligible work at the next safe turn boundary."
    ),
    Manual(
        "Manual",
        "Require an explicit switch bound to the current pin generation."
    )
}

enum class RecoveryOutcomeStatus {
    RESUMED,
    STILL_PAUSED,
    FAILED_RETRYABLE,
    SKIPPED
}

enum class CapabilitySupport(val glyph: String, val accessibleLabel: String) {
    Supported("●", "Supported"),
    Partial("◐", "Partial"),
    Unavailable("—", "Unavailable"),
    Unknown("?", "Unknown")
}

data class PageInfo(
    val nextPageToken: String?,
    val hasMore: Boolean
)

data class RecoveryBatch(
    val recoveryId: String,
    val revision: Long,
    val createdAtMs: Long,
    val totalLeads: Int,
    val unresolvedCount: Int
)

data class RecoveryLeadOutcome(
    val leadId: String,
    val status: RecoveryOutcomeStatus,
    val errorClass: String? = null,
    val detail: String
)

data class RecoveryLeadEntry(
    val leadId: String,
    val title: String,
    val missionName: String,
    val unresolved: Boolean,
    val eligible: Boolean,
    val lastOutcome: RecoveryLeadOutcome? = null
)

data class RecoveryLeadPage(
    val leads: List<RecoveryLeadEntry>,
    val pageInfo: PageInfo
)

data class ResumeAllResponse(
    val recoveryId: String,
    val outcomes: List<RecoveryLeadOutcome>,
    val pageInfo: PageInfo,
    val remainingUnresolved: Int
)

data class MissionRow(
    val id: String,
    val project: String,
    val title: String,
    val hostBadge: String,
    val state: AgentState,
    val overlay: ReconnectingOverlay?,
    val activeAgentCount: Int,
    val updatedLabel: String,
    val rootThreadId: String
)

data class ThreadMessage(
    val id: String,
    val author: String,
    val roleBadge: String,
    val body: String,
    val timestamp: String,
    val isDecision: Boolean,
    val isError: Boolean,
    val spawnSubtreeNodeId: String? = null,
    val spawnLabel: String? = null
)

data class PendingOutboxItem(
    val clientRequestId: String,
    val threadId: String,
    val body: String,
    val createdAtLabel: String
)

data class TreeNodeRow(
    val id: String,
    val parentId: String?,
    val missionId: String,
    val title: String,
    val roleLabel: String,
    val depth: Int,
    val state: AgentState,
    val overlay: ReconnectingOverlay?,
    val foldedCount: Int,
    val hasBlockingDescendant: Boolean,
    val threadId: String
)

data class NeedsYouOption(
    val id: String,
    val label: String,
    val isRecommended: Boolean
)

data class NeedsYouItem(
    val requestId: String,
    val project: String,
    val mission: String,
    val agent: String,
    val machine: String,
    val ageLabel: String,
    val isBlocking: Boolean,
    val title: String,
    val evidenceSummary: String,
    val options: List<NeedsYouOption>,
    val desktopOutcome: String? = null
)

data class SovereignMachine(
    val id: String,
    val name: String,
    val transport: EnvironmentTransport,
    val latencyMs: Int,
    val lastContact: String,
    val loadSummary: String,
    val activeRoots: Int,
    val staleInterval: String,
    val isConnected: Boolean,
    val isCurrent: Boolean
)

data class HarnessCapabilityRow(
    val id: String,
    val name: String,
    val statusLabel: String,
    val fields: List<CapabilitySupport>
) {
    companion object {
        val orderedColumns = listOf("Tools", "MCP", "Images", "Plan", "Resume", "Subagents", "Effort", "Cost")
    }
}

data class AccountRecord(
    val id: String,
    val harnessId: String,
    val harnessName: String,
    val label: String,
    val status: AccountLifecycleStatus,
    val activePins: Int,
    val pinGeneration: Long,
    val headroomSummary: String,
    val resetFiveHour: String,
    val resetWeekly: String,
    val sampleAge: String,
    val rolloverNote: String? = null,
    val localSlotsSummary: String? = null
)

data class SetAccountStatusRequest(
    val harnessId: String,
    val accountId: String,
    val status: AccountLifecycleStatus,
    val drainPolicy: AccountDrainPolicy,
    val idempotencyKey: String
)

data class FallbackEntry(
    val id: String,
    val harnessId: String,
    val harnessDisplay: String,
    val model: String,
    val effort: String,
    val poolLabel: String,
    val eligible: Boolean = true,
    val skippedReason: String? = null
)

data class FallbackPolicy(
    val scopeLabel: String,
    val revision: Long,
    val entries: List<FallbackEntry>,
    val onMacroQuota: Boolean,
    val onProviderOutageAfterSecs: Int?,
    val onModelError: Boolean,
    val onOfflineUseLocal: Boolean,
    val failbackPolicy: FailbackPolicy
)

interface AkortMobileClient {
    val mode: BackendMode
    suspend fun fetchMissions(): List<MissionRow>
    suspend fun fetchThreadMessages(threadId: String): List<ThreadMessage>
    suspend fun fetchTreeNodes(missionId: String): List<TreeNodeRow>
    suspend fun fetchNeedsYou(): List<NeedsYouItem>
    suspend fun fetchMachines(): List<SovereignMachine>
    suspend fun fetchCapabilities(): List<HarnessCapabilityRow>
    suspend fun fetchAccounts(): List<AccountRecord>
    suspend fun fetchFallbackPolicy(): FallbackPolicy
    suspend fun fetchRecoveryBatch(): RecoveryBatch?
    suspend fun listRecoveryLeads(recoveryId: String, pageToken: String?): RecoveryLeadPage
    suspend fun resumeAll(recoveryId: String, leadIds: List<String>, idempotencyKey: String): ResumeAllResponse
    suspend fun listRecoveryOutcomes(recoveryId: String, idempotencyKey: String, pageToken: String?): ResumeAllResponse
    suspend fun setAccountStatus(request: SetAccountStatusRequest): AccountRecord?
    suspend fun setFallbackPolicy(policy: FallbackPolicy): FallbackPolicy
}

class ShadowAkortMobileClient(override val mode: BackendMode = BackendMode.Shadow) : AkortMobileClient {
    private var batch = RecoveryBatch(
        recoveryId = "rec-atlas-01",
        revision = 4L,
        createdAtMs = 1_734_100_000_000L,
        totalLeads = 3,
        unresolvedCount = 3
    )

    private var leads = mutableListOf(
        RecoveryLeadEntry("lead-01", "Location stream", "Atlas", unresolved = true, eligible = true),
        RecoveryLeadEntry("lead-02", "Map view", "Atlas", unresolved = true, eligible = true),
        RecoveryLeadEntry("lead-03", "CI triage #92", "Beacon", unresolved = true, eligible = true)
    )

    private val outcomesByKey = mutableMapOf<String, List<RecoveryLeadOutcome>>()

    private var accounts = mutableListOf(
        AccountRecord("acct-claude-team", "claude", "Claude", "Team", AccountLifecycleStatus.Active, 4, 12L, "78% headroom", "5h reset 2h 14m", "Weekly reset Thu 09:00", "14s ago"),
        AccountRecord("acct-codex-north", "codex", "Codex", "North", AccountLifecycleStatus.Active, 2, 8L, "64% headroom", "5h reset 48m", "Weekly reset Sun 00:00", "9s ago", rolloverNote = "10:42 Codex Studio → North · macro quota"),
        AccountRecord("acct-ag-main", "antigravity", "Antigravity", "Main", AccountLifecycleStatus.Active, 1, 5L, "91% headroom", "5h reset 4h 05m", "Weekly reset Mon 00:00", "22s ago"),
        AccountRecord("acct-opencode-studio", "opencode", "OpenCode", "Studio", AccountLifecycleStatus.Cooldown, 1, 3L, "Burst 429 · retry 38s", "5h reset 1h 12m", "Weekly reset Fri 18:00", "5s ago"),
        AccountRecord("acct-custom-acp", "custom-acp", "Custom ACP", "Internal Runner", AccountLifecycleStatus.Disabled, 0, 1L, "Permission review required", "Telemetry unknown", "Telemetry unknown", "4m ago"),
        AccountRecord("acct-local-vllm", "local-v1", "Local /v1 (vLLM · Studio)", "Studio GPU", AccountLifecycleStatus.Active, 1, 4L, "Qwen4-35B-A3B", "Prefix cache 3m", "Local endpoint reachable", "3s ago", localSlotsSummary = "Slots 2/4 · prefix cache 3m")
    )

    private var fallbackPolicy = FallbackPolicy(
        scopeLabel = "Role · Coordinator",
        revision = 7L,
        entries = listOf(
            FallbackEntry("fb-1", "claude", "Claude", "Claude Opus", "high", "Team"),
            FallbackEntry("fb-2", "codex", "Codex", "Codex GPT-5", "high", "North"),
            FallbackEntry("fb-3", "antigravity", "Antigravity", "Antigravity Neon", "medium", "Main"),
            FallbackEntry("fb-4", "local-v1", "Local /v1 (vLLM · Studio)", "Qwen4-35B-A3B", "default", "Studio GPU")
        ),
        onMacroQuota = true,
        onProviderOutageAfterSecs = 90,
        onModelError = true,
        onOfflineUseLocal = true,
        failbackPolicy = FailbackPolicy.NewAgentsImmediately
    )

    override suspend fun fetchMissions(): List<MissionRow> = listOf(
        MissionRow("mission-atlas", "Atlas", "Live courier tracking", "studio-mbp · LAN", AgentState.Running, ReconnectingOverlay(2, 18), 6, "14s", "thread-atlas-root"),
        MissionRow("mission-beacon", "Beacon", "Release pipeline #92", "north-box · Tailscale", AgentState.NeedsYou, null, 3, "2m", "thread-beacon-root"),
        MissionRow("mission-cedar", "Cedar", "Schema migration audit", "studio-mbp · LAN", AgentState.Waiting, null, 2, "9m", "thread-cedar-root")
    )

    override suspend fun fetchThreadMessages(threadId: String): List<ThreadMessage> = listOf(
        ThreadMessage("msg-1", "Coordinator", "Root", "Split live courier tracking into Location stream ingestion and Map view rendering. Waiting on refresh cadence decision.", "10:39", isDecision = true, isError = false, spawnSubtreeNodeId = "node-location", spawnLabel = "Location stream · 2 children"),
        ThreadMessage("msg-2", "Map view", "Worker", "Provider probe returned 503 during tile diff check. Session and account pin preserved while reconnecting.", "10:42", isDecision = false, isError = true),
        ThreadMessage("msg-3", "Location stream", "Lead", "WebSocket frame parser verified against replay fixtures. Ready to wire 2s or 5s refresh interval once answered.", "10:44", isDecision = false, isError = false)
    )

    override suspend fun fetchTreeNodes(missionId: String): List<TreeNodeRow> = listOf(
        TreeNodeRow("node-root", null, missionId, "Atlas Coordinator", "Root", 0, AgentState.Running, null, 0, true, "thread-atlas-root"),
        TreeNodeRow("node-location", "node-root", missionId, "Location stream", "Lead", 1, AgentState.Running, null, 0, false, "thread-location"),
        TreeNodeRow("node-socket", "node-location", missionId, "Courier frame parser", "Worker", 2, AgentState.Done, null, 0, false, "thread-socket"),
        TreeNodeRow("node-map", "node-location", missionId, "Map view", "Worker", 2, AgentState.Waiting, ReconnectingOverlay(2, 18), 0, true, "thread-map"),
        TreeNodeRow("node-cluster", "node-map", missionId, "Pin clustering pass", "Worker", 3, AgentState.NeedsYou, null, 0, false, "thread-cluster"),
        TreeNodeRow("node-tile-cache", "node-cluster", missionId, "Viewport tile cache", "Worker", 4, AgentState.Queued, null, 118, false, "thread-tile-cache"),
        TreeNodeRow("node-deep-verify", "node-tile-cache", missionId, "Offline replay check", "Verifier", 5, AgentState.Running, null, 0, false, "thread-deep-verify")
    )

    override suspend fun fetchNeedsYou(): List<NeedsYouItem> = listOf(
        NeedsYouItem(
            requestId = "req-atlas-refresh",
            project = "Atlas",
            mission = "Live courier tracking",
            agent = "Map view",
            machine = "studio-mbp",
            ageLabel = "3m",
            isBlocking = true,
            title = "Choose courier map refresh interval",
            evidenceSummary = "2s keeps pins fluid on LAN; 5s halves battery draw during cellular roaming.",
            options = listOf(
                NeedsYouOption("opt-2s", "2 seconds (Recommended)", true),
                NeedsYouOption("opt-5s", "5 seconds adaptive", false),
                NeedsYouOption("opt-manual", "Manual pull only", false)
            )
        ),
        NeedsYouItem(
            requestId = "req-beacon-ci-92",
            project = "Beacon",
            mission = "Release pipeline #92",
            agent = "CI Verifier",
            machine = "north-box",
            ageLabel = "11m",
            isBlocking = true,
            title = "Beacon #92 failed CI check on integration-smoke",
            evidenceSummary = "2/184 tests failed in checkout_retry_test.rs after flake timeout. Logs attached by reference.",
            options = listOf(
                NeedsYouOption("opt-rerun", "Re-run failed job (Recommended)", true),
                NeedsYouOption("opt-investigate", "Pause merge and inspect logs", false)
            )
        ),
        NeedsYouItem(
            requestId = "req-cedar-grant",
            project = "Cedar",
            mission = "Schema migration audit",
            agent = "Migration reviewer",
            machine = "studio-mbp",
            ageLabel = "19m",
            isBlocking = false,
            title = "Confirm read-only diff export",
            evidenceSummary = "Exports SQL diff summary to artifacts directory.",
            options = listOf(
                NeedsYouOption("opt-allow", "Allow once", true),
                NeedsYouOption("opt-deny", "Skip export", false)
            ),
            desktopOutcome = "Answered on desktop: Allow once"
        )
    )

    override suspend fun fetchMachines(): List<SovereignMachine> = listOf(
        SovereignMachine("env-studio", "studio-mbp", EnvironmentTransport.Lan, 4, "2s ago", "Load 1.4 · 48% RAM", 2, "15s", isConnected = true, isCurrent = true),
        SovereignMachine("env-north", "north-box", EnvironmentTransport.Tailscale, 28, "6s ago", "Load 2.1 · 61% RAM", 1, "30s", isConnected = true, isCurrent = false),
        SovereignMachine("env-ssh-gpu", "gpu-rack-01", EnvironmentTransport.Ssh, 41, "12s ago", "Load 0.8 · VRAM 62%", 0, "60s", isConnected = true, isCurrent = false),
        SovereignMachine("env-relay", "home-relay", EnvironmentTransport.SelfHostedRelay, 54, "1m ago", "Load 0.3 · Standby", 0, "60s", isConnected = false, isCurrent = false)
    )

    override suspend fun fetchCapabilities(): List<HarnessCapabilityRow> = listOf(
        HarnessCapabilityRow("claude", "Claude", "Connected", List(8) { CapabilitySupport.Supported }),
        HarnessCapabilityRow("codex", "Codex", "Connected", listOf(CapabilitySupport.Supported, CapabilitySupport.Supported, CapabilitySupport.Supported, CapabilitySupport.Supported, CapabilitySupport.Supported, CapabilitySupport.Supported, CapabilitySupport.Supported, CapabilitySupport.Partial)),
        HarnessCapabilityRow("antigravity", "Antigravity", "Connected", List(8) { CapabilitySupport.Supported }),
        HarnessCapabilityRow("opencode", "OpenCode", "Connected", listOf(CapabilitySupport.Supported, CapabilitySupport.Supported, CapabilitySupport.Partial, CapabilitySupport.Supported, CapabilitySupport.Partial, CapabilitySupport.Supported, CapabilitySupport.Partial, CapabilitySupport.Supported)),
        HarnessCapabilityRow("local-v1", "Local /v1 (vLLM · Studio)", "Connected", listOf(CapabilitySupport.Supported, CapabilitySupport.Supported, CapabilitySupport.Partial, CapabilitySupport.Partial, CapabilitySupport.Partial, CapabilitySupport.Supported, CapabilitySupport.Unavailable, CapabilitySupport.Partial)),
        HarnessCapabilityRow("custom-acp", "Custom ACP", "Disabled", listOf(CapabilitySupport.Supported, CapabilitySupport.Partial, CapabilitySupport.Unavailable, CapabilitySupport.Unknown, CapabilitySupport.Partial, CapabilitySupport.Unavailable, CapabilitySupport.Unavailable, CapabilitySupport.Unknown))
    )

    override suspend fun fetchAccounts(): List<AccountRecord> = accounts.toList()

    override suspend fun fetchFallbackPolicy(): FallbackPolicy = fallbackPolicy

    override suspend fun fetchRecoveryBatch(): RecoveryBatch = batch

    override suspend fun listRecoveryLeads(recoveryId: String, pageToken: String?): RecoveryLeadPage =
        RecoveryLeadPage(leads = leads.toList(), pageInfo = PageInfo(null, false))

    override suspend fun resumeAll(recoveryId: String, leadIds: List<String>, idempotencyKey: String): ResumeAllResponse {
        val sorted = leadIds.distinct().sorted()
        val outcomes = mutableListOf<RecoveryLeadOutcome>()
        leads = leads.map { lead ->
            if (sorted.contains(lead.leadId) && lead.unresolved && lead.eligible) {
                val outcome = RecoveryLeadOutcome(lead.leadId, RecoveryOutcomeStatus.RESUMED, detail = "Resumed cleanly")
                outcomes.add(outcome)
                lead.copy(unresolved = false, eligible = false, lastOutcome = outcome)
            } else {
                lead
            }
        }.toMutableList()
        outcomesByKey[idempotencyKey] = outcomes
        val remaining = leads.count { it.unresolved }
        batch = batch.copy(revision = batch.revision + 1L, unresolvedCount = remaining)
        return ResumeAllResponse(recoveryId, outcomes, PageInfo(null, false), remaining)
    }

    override suspend fun listRecoveryOutcomes(recoveryId: String, idempotencyKey: String, pageToken: String?): ResumeAllResponse {
        val outcomes = outcomesByKey[idempotencyKey].orEmpty()
        return ResumeAllResponse(recoveryId, outcomes, PageInfo(null, false), leads.count { it.unresolved })
    }

    override suspend fun setAccountStatus(request: SetAccountStatusRequest): AccountRecord? {
        val idx = accounts.indexOfFirst { it.id == request.accountId }
        if (idx < 0) return null
        val current = accounts[idx]
        val (nextStatus, nextPins) = when {
            request.status == AccountLifecycleStatus.Disconnected &&
                request.drainPolicy == AccountDrainPolicy.KeepPins &&
                current.activePins > 0 -> AccountLifecycleStatus.Draining to current.activePins
            request.status == AccountLifecycleStatus.Disconnected &&
                request.drainPolicy == AccountDrainPolicy.ForceMigratePins -> AccountLifecycleStatus.Disconnected to 0
            else -> request.status to current.activePins
        }
        val updated = current.copy(
            status = nextStatus,
            activePins = nextPins,
            pinGeneration = current.pinGeneration + 1L,
            sampleAge = "just now",
            rolloverNote = if (request.drainPolicy == AccountDrainPolicy.ForceMigratePins) "Pins force-migrated" else current.rolloverNote
        )
        accounts[idx] = updated
        return updated
    }

    override suspend fun setFallbackPolicy(policy: FallbackPolicy): FallbackPolicy {
        fallbackPolicy = policy.copy(revision = fallbackPolicy.revision + 1L)
        return fallbackPolicy
    }
}

data class AkortUiState(
    val backendMode: BackendMode = BackendMode.Shadow,
    val missions: List<MissionRow> = emptyList(),
    val messagesByThread: Map<String, List<ThreadMessage>> = emptyMap(),
    val treeNodes: List<TreeNodeRow> = emptyList(),
    val needsYouItems: List<NeedsYouItem> = emptyList(),
    val machines: List<SovereignMachine> = emptyList(),
    val capabilities: List<HarnessCapabilityRow> = emptyList(),
    val accounts: List<AccountRecord> = emptyList(),
    val fallbackPolicy: FallbackPolicy? = null,
    val recoveryBatch: RecoveryBatch? = null,
    val recoveryLeads: List<RecoveryLeadEntry> = emptyList(),
    val recoveryOutcomesByLead: Map<String, RecoveryLeadOutcome> = emptyMap(),
    val isRecoveryBannerDismissed: Boolean = false,
    val isResumingRecovery: Boolean = false,
    val draftsByThread: Map<String, String> = emptyMap(),
    val pendingOutbox: List<PendingOutboxItem> = emptyList(),
    val isEnvironmentDisconnected: Boolean = false
) {
    val confirmedRecoveryBannerCount: Int
        get() = if (!isRecoveryBannerDismissed && recoveryBatch != null && recoveryBatch.unresolvedCount > 0) {
            recoveryBatch.unresolvedCount
        } else {
            0
        }
}

class AkortMobileViewModel(
    private val client: AkortMobileClient = ShadowAkortMobileClient()
) : ViewModel() {
    private val _uiState = MutableStateFlow(AkortUiState(backendMode = client.mode))
    val uiState: StateFlow<AkortUiState> = _uiState.asStateFlow()

    init {
        viewModelScope.launch { bootstrap() }
    }

    suspend fun bootstrap() {
        val missions = client.fetchMissions()
        val needsYou = client.fetchNeedsYou()
        val machines = client.fetchMachines()
        val capabilities = client.fetchCapabilities()
        val accounts = client.fetchAccounts()
        val policy = client.fetchFallbackPolicy()
        val batch = client.fetchRecoveryBatch()
        val leads = batch?.let { client.listRecoveryLeads(it.recoveryId, null).leads }.orEmpty()
        val tree = missions.firstOrNull()?.let { client.fetchTreeNodes(it.id) }.orEmpty()
        val rootMessages = missions.firstOrNull()?.let { mapOf(it.rootThreadId to client.fetchThreadMessages(it.rootThreadId)) }.orEmpty()

        _uiState.update { state ->
            state.copy(
                missions = missions,
                needsYouItems = needsYou,
                machines = machines,
                capabilities = capabilities,
                accounts = accounts,
                fallbackPolicy = policy,
                treeNodes = tree,
                messagesByThread = rootMessages,
                recoveryLeads = leads
            )
        }
        if (batch != null) {
            applyConfirmedRecoveryBatch(batch)
        }
    }

    fun applyConfirmedRecoveryBatch(incoming: RecoveryBatch) {
        _uiState.update { state ->
            val current = state.recoveryBatch
            if (current != null && current.recoveryId == incoming.recoveryId && incoming.revision < current.revision) {
                return@update state
            }
            state.copy(
                recoveryBatch = incoming,
                isRecoveryBannerDismissed = if (incoming.unresolvedCount == 0) false else state.isRecoveryBannerDismissed
            )
        }
    }

    fun mergeRecoveryAttemptResponse(response: ResumeAllResponse) {
        // Never set banner count from remainingUnresolved; merge per-lead outcomes only
        _uiState.update { state ->
            val merged = state.recoveryOutcomesByLead.toMutableMap()
            response.outcomes.forEach { merged[it.leadId] = it }
            state.copy(recoveryOutcomesByLead = merged)
        }
    }

    fun resumeAllUnresolvedLeads() {
        val state = _uiState.value
        val batch = state.recoveryBatch ?: return
        if (state.isResumingRecovery || batch.unresolvedCount <= 0) return

        viewModelScope.launch {
            _uiState.update { it.copy(isResumingRecovery = true) }
            val page = client.listRecoveryLeads(batch.recoveryId, null)
            val eligibleIds = page.leads.filter { it.unresolved && it.eligible }.map { it.leadId }.sorted()
            if (eligibleIds.isNotEmpty()) {
                val key = UUID.randomUUID().toString()
                val response = client.resumeAll(batch.recoveryId, eligibleIds, key)
                mergeRecoveryAttemptResponse(response)
                client.fetchRecoveryBatch()?.let { applyConfirmedRecoveryBatch(it) }
            }
            val refreshedLeads = client.listRecoveryLeads(batch.recoveryId, null).leads
            _uiState.update { it.copy(recoveryLeads = refreshedLeads, isResumingRecovery = false) }
        }
    }

    fun dismissRecoveryBanner() {
        _uiState.update { it.copy(isRecoveryBannerDismissed = true) }
    }

    fun updateDraft(threadId: String, text: String) {
        _uiState.update { state ->
            state.copy(draftsByThread = state.draftsByThread + (threadId to text))
        }
    }

    fun setEnvironmentDisconnected(disconnected: Boolean) {
        _uiState.update { it.copy(isEnvironmentDisconnected = disconnected) }
    }

    fun queueMessage(threadId: String, text: String) {
        val trimmed = text.trim()
        if (trimmed.isEmpty()) return
        _uiState.update { state ->
            if (state.isEnvironmentDisconnected) {
                val item = PendingOutboxItem(
                    clientRequestId = UUID.randomUUID().toString(),
                    threadId = threadId,
                    body = trimmed,
                    createdAtLabel = "Pending on this device"
                )
                state.copy(
                    pendingOutbox = state.pendingOutbox + item,
                    draftsByThread = state.draftsByThread + (threadId to "")
                )
            } else {
                val msg = ThreadMessage(
                    id = UUID.randomUUID().toString(),
                    author = "You",
                    roleBadge = "Queued",
                    body = trimmed,
                    timestamp = "Now",
                    isDecision = false,
                    isError = false
                )
                val next = state.messagesByThread[threadId].orEmpty() + msg
                state.copy(
                    messagesByThread = state.messagesByThread + (threadId to next),
                    draftsByThread = state.draftsByThread + (threadId to "")
                )
            }
        }
    }

    fun submitNeedsYouAnswer(requestId: String, answer: String) {
        if (answer.isBlank()) return
        _uiState.update { state ->
            state.copy(needsYouItems = state.needsYouItems.filterNot { it.requestId == requestId && it.desktopOutcome == null })
        }
    }

    fun updateAccountStatus(
        harnessId: String,
        accountId: String,
        status: AccountLifecycleStatus,
        drainPolicy: AccountDrainPolicy
    ) {
        viewModelScope.launch {
            val updated = client.setAccountStatus(
                SetAccountStatusRequest(
                    harnessId = harnessId,
                    accountId = accountId,
                    status = status,
                    drainPolicy = drainPolicy,
                    idempotencyKey = UUID.randomUUID().toString()
                )
            )
            if (updated != null) {
                _uiState.update { state ->
                    state.copy(accounts = state.accounts.map { if (it.id == updated.id) updated else it })
                }
            }
        }
    }

    fun saveFallbackPolicy(policy: FallbackPolicy) {
        viewModelScope.launch {
            val saved = client.setFallbackPolicy(policy)
            _uiState.update { it.copy(fallbackPolicy = saved) }
        }
    }
}
