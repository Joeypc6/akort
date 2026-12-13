package dev.akort

import dev.akort.bridge.AccountDrainPolicy
import dev.akort.bridge.AccountLifecycleStatus
import dev.akort.bridge.FailbackPolicy
import dev.akort.bridge.HarnessCapabilityRow
import dev.akort.bridge.SetAccountStatusRequest
import dev.akort.bridge.ShadowAkortMobileClient
import dev.akort.theme.AgentState
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RoutingTest {
    @Test
    fun accountDrainAndForceMigrateFollowKeepPinsThenDetachOrder() = runBlocking {
        val client = ShadowAkortMobileClient()
        val initial = client.fetchAccounts().first { it.id == "acct-claude-team" }
        assertEquals(AccountLifecycleStatus.Active, initial.status)
        assertTrue(initial.activePins > 0)

        // Default disconnect keeps pins and shows DRAINING while pins remain
        val draining = client.setAccountStatus(
            SetAccountStatusRequest(
                harnessId = initial.harnessId,
                accountId = initial.id,
                status = AccountLifecycleStatus.Disconnected,
                drainPolicy = AccountDrainPolicy.KeepPins,
                idempotencyKey = "req-drain-1"
            )
        )
        assertNotNull(draining)
        assertEquals(AccountLifecycleStatus.Draining, draining?.status)
        assertEquals(initial.activePins, draining?.activePins)

        // Explicit force migrate detaches pins and reaches DISCONNECTED
        val disconnected = client.setAccountStatus(
            SetAccountStatusRequest(
                harnessId = initial.harnessId,
                accountId = initial.id,
                status = AccountLifecycleStatus.Disconnected,
                drainPolicy = AccountDrainPolicy.ForceMigratePins,
                idempotencyKey = "req-force-1"
            )
        )
        assertEquals(AccountLifecycleStatus.Disconnected, disconnected?.status)
        assertEquals(0, disconnected?.activePins)
    }

    @Test
    fun fallbackChainFailbackPolicyAndCapabilityMatrixMatchSpec() = runBlocking {
        val client = ShadowAkortMobileClient()
        val policy = client.fetchFallbackPolicy()

        assertEquals(4, policy.entries.size)
        assertEquals("local-v1", policy.entries.last().harnessId)
        assertEquals(FailbackPolicy.NewAgentsImmediately, policy.failbackPolicy)

        val saved = client.setFallbackPolicy(policy.copy(failbackPolicy = FailbackPolicy.NextTurn))
        assertEquals(FailbackPolicy.NextTurn, saved.failbackPolicy)
        assertEquals(policy.revision + 1L, saved.revision)

        assertEquals(
            listOf("Tools", "MCP", "Images", "Plan", "Resume", "Subagents", "Effort", "Cost"),
            HarnessCapabilityRow.orderedColumns
        )
        assertEquals(7, AgentState.entries.size)
    }
}
