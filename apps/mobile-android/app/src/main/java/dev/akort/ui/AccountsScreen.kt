package dev.akort.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
import androidx.compose.material.icons.outlined.ArrowDownward
import androidx.compose.material.icons.outlined.ArrowUpward
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.akort.R
import dev.akort.bridge.AccountDrainPolicy
import dev.akort.bridge.AccountLifecycleStatus
import dev.akort.bridge.AccountRecord
import dev.akort.bridge.AkortUiState
import dev.akort.bridge.FailbackPolicy
import dev.akort.bridge.FallbackPolicy
import dev.akort.theme.AkortColors
import dev.akort.theme.AkortDimens

@Composable
fun AccountsScreen(
    state: AkortUiState,
    onBack: () -> Unit,
    onUpdateAccountStatus: (String, String, AccountLifecycleStatus, AccountDrainPolicy) -> Unit,
    onSaveFallbackPolicy: (FallbackPolicy) -> Unit
) {
    var searchQuery by rememberSaveable { mutableStateOf("") }
    var stagedPolicy by remember(state.fallbackPolicy) { mutableStateOf(state.fallbackPolicy) }
    var forceMigrateTarget by remember { mutableStateOf<AccountRecord?>(null) }

    val filteredAccounts = state.accounts.filter {
        searchQuery.isBlank() ||
            it.harnessName.contains(searchQuery, ignoreCase = true) ||
            it.label.contains(searchQuery, ignoreCase = true)
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .background(AkortColors.Bg)
            .padding(horizontal = AkortDimens.SideGutter),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        item {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = AkortDimens.TopAppContentHeight),
                verticalAlignment = Alignment.CenterVertically
            ) {
                IconButton(onClick = onBack) {
                    Icon(Icons.AutoMirrored.Outlined.ArrowBack, contentDescription = "Back", tint = AkortColors.Ink)
                }
                Text(stringResource(R.string.accounts_title), style = MaterialTheme.typography.titleLarge, color = AkortColors.Ink)
            }
        }

        item {
            OutlinedTextField(
                value = searchQuery,
                onValueChange = { searchQuery = it },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                shape = RoundedCornerShape(AkortDimens.SearchRadius),
                leadingIcon = { Icon(Icons.Outlined.Search, contentDescription = null, tint = AkortColors.Muted) },
                placeholder = { Text(stringResource(R.string.accounts_search), color = AkortColors.Muted) },
                colors = OutlinedTextFieldDefaults.colors(
                    focusedContainerColor = AkortColors.Panel,
                    unfocusedContainerColor = AkortColors.Panel,
                    focusedBorderColor = AkortColors.Focus,
                    unfocusedBorderColor = AkortColors.Line,
                    focusedTextColor = AkortColors.Ink,
                    unfocusedTextColor = AkortColors.Ink
                )
            )
        }

        item {
            Text(stringResource(R.string.accounts_pools_title), style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
        }

        items(filteredAccounts, key = { it.id }) { account ->
            Surface(
                modifier = Modifier.fillMaxWidth().testTag("account.card.${account.id}"),
                shape = RoundedCornerShape(AkortDimens.CardRadius),
                color = AkortColors.Panel,
                border = BorderStroke(1.dp, AkortColors.CardEdge)
            ) {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        Text("${account.harnessName} [${account.label}]", style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                        Text(
                            text = account.status.displayName,
                            style = MaterialTheme.typography.labelMedium,
                            color = if (account.status == AccountLifecycleStatus.Active) AkortColors.StateRunning else AkortColors.Reconnect
                        )
                    }
                    Text("${account.activePins} pins · gen ${account.pinGeneration} · ${account.headroomSummary}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Body)
                    Text("${account.resetFiveHour} · ${account.resetWeekly} · ${account.sampleAge}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                    if (account.localSlotsSummary != null) {
                        Text(account.localSlotsSummary, style = MaterialTheme.typography.labelMedium, color = AkortColors.Accent)
                    }
                    if (account.rolloverNote != null) {
                        Text(account.rolloverNote, style = MaterialTheme.typography.labelMedium, color = AkortColors.Reconnect)
                    }

                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        if (account.status == AccountLifecycleStatus.Active) {
                            Button(
                                onClick = {
                                    onUpdateAccountStatus(account.harnessId, account.id, AccountLifecycleStatus.Draining, AccountDrainPolicy.KeepPins)
                                },
                                modifier = Modifier.heightIn(min = AkortDimens.MinTarget).testTag("account.drain.${account.id}"),
                                colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Ink),
                                shape = RoundedCornerShape(10.dp)
                            ) { Text(stringResource(R.string.accounts_drain)) }

                            Button(
                                onClick = {
                                    onUpdateAccountStatus(account.harnessId, account.id, AccountLifecycleStatus.Disconnected, AccountDrainPolicy.KeepPins)
                                },
                                modifier = Modifier.heightIn(min = AkortDimens.MinTarget).testTag("account.disconnect.${account.id}"),
                                colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Danger),
                                shape = RoundedCornerShape(10.dp)
                            ) { Text(stringResource(R.string.accounts_disconnect)) }

                            if (account.activePins > 0) {
                                Button(
                                    onClick = { forceMigrateTarget = account },
                                    modifier = Modifier.heightIn(min = AkortDimens.MinTarget).testTag("account.force_migrate.${account.id}"),
                                    colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Danger),
                                    shape = RoundedCornerShape(10.dp)
                                ) { Text(stringResource(R.string.accounts_force_migrate)) }
                            }
                        } else {
                            Button(
                                onClick = {
                                    onUpdateAccountStatus(account.harnessId, account.id, AccountLifecycleStatus.Active, AccountDrainPolicy.KeepPins)
                                },
                                modifier = Modifier.heightIn(min = AkortDimens.MinTarget),
                                colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Ink),
                                shape = RoundedCornerShape(10.dp)
                            ) { Text(stringResource(R.string.accounts_reconnect)) }
                        }
                    }
                }
            }
        }

        stagedPolicy?.let { policy ->
            item {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(AkortDimens.CardRadius),
                    color = AkortColors.Panel,
                    border = BorderStroke(1.dp, AkortColors.CardEdge)
                ) {
                    Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                            Text(stringResource(R.string.accounts_fallback_chain), style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                            Text("${policy.scopeLabel} · rev ${policy.revision}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                        }

                        policy.entries.forEachIndexed { idx, entry ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .background(AkortColors.Raised, RoundedCornerShape(12.dp))
                                    .padding(horizontal = 10.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text("${idx + 1}. ${entry.harnessDisplay} · ${entry.model}", style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                                    Text("[${entry.poolLabel}] · effort ${entry.effort}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                                }
                                IconButton(
                                    enabled = idx > 0,
                                    onClick = {
                                        val next = policy.entries.toMutableList()
                                        val moved = next.removeAt(idx)
                                        next.add(idx - 1, moved)
                                        stagedPolicy = policy.copy(entries = next)
                                    }
                                ) {
                                    Icon(Icons.Outlined.ArrowUpward, contentDescription = "Move up", tint = if (idx > 0) AkortColors.Ink else AkortColors.Disabled)
                                }
                                IconButton(
                                    enabled = idx + 1 < policy.entries.size,
                                    onClick = {
                                        val next = policy.entries.toMutableList()
                                        val moved = next.removeAt(idx)
                                        next.add(idx + 1, moved)
                                        stagedPolicy = policy.copy(entries = next)
                                    }
                                ) {
                                    Icon(Icons.Outlined.ArrowDownward, contentDescription = "Move down", tint = if (idx + 1 < policy.entries.size) AkortColors.Ink else AkortColors.Disabled)
                                }
                            }
                        }

                        Text(stringResource(R.string.accounts_failback_policy), style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)

                        FailbackPolicy.entries.forEach { option ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = AkortDimens.MinTarget)
                                    .clickable { stagedPolicy = policy.copy(failbackPolicy = option) }
                                    .testTag("failback.option.${option.name}"),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                RadioButton(
                                    selected = policy.failbackPolicy == option,
                                    onClick = { stagedPolicy = policy.copy(failbackPolicy = option) },
                                    colors = RadioButtonDefaults.colors(selectedColor = AkortColors.Primary, unselectedColor = AkortColors.Muted)
                                )
                                Column {
                                    Text(option.title, style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                                    Text(option.subtitle, style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                                }
                            }
                        }

                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp), modifier = Modifier.fillMaxWidth()) {
                            Button(
                                onClick = { stagedPolicy = state.fallbackPolicy },
                                modifier = Modifier.weight(1f).heightIn(min = AkortDimens.MinTarget).testTag("fallback.cancel.button"),
                                colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Ink),
                                shape = RoundedCornerShape(12.dp)
                            ) { Text(stringResource(R.string.common_cancel)) }

                            Button(
                                onClick = { onSaveFallbackPolicy(policy) },
                                modifier = Modifier.weight(1f).heightIn(min = AkortDimens.MinTarget).testTag("fallback.save.button"),
                                colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Primary, contentColor = AkortColors.OnPrimary),
                                shape = RoundedCornerShape(12.dp)
                            ) { Text(stringResource(R.string.common_save)) }
                        }
                    }
                }
            }
        }

        item { Spacer(Modifier.height(16.dp)) }
    }

    forceMigrateTarget?.let { target ->
        AlertDialog(
            onDismissRequest = { forceMigrateTarget = null },
            containerColor = AkortColors.Palette,
            title = { Text(stringResource(R.string.accounts_force_migrate_title), color = AkortColors.Ink) },
            text = {
                Text(
                    "Force-migrating ${target.harnessName} [${target.label}] detaches ${target.activePins} active pins and may lose prompt-cache affinity.",
                    color = AkortColors.Body
                )
            },
            dismissButton = {
                TextButton(onClick = { forceMigrateTarget = null }) {
                    Text(stringResource(R.string.common_cancel), color = AkortColors.Muted)
                }
            },
            confirmButton = {
                Button(
                    onClick = {
                        onUpdateAccountStatus(target.harnessId, target.id, AccountLifecycleStatus.Disconnected, AccountDrainPolicy.ForceMigratePins)
                        forceMigrateTarget = null
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Danger, contentColor = AkortColors.Bg)
                ) {
                    Text(stringResource(R.string.accounts_force_migrate_confirm))
                }
            }
        )
    }
}
