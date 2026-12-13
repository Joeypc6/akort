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
import androidx.compose.material.icons.outlined.ChevronRight
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.akort.R
import dev.akort.bridge.AkortUiState
import dev.akort.bridge.HarnessCapabilityRow
import dev.akort.theme.AkortColors
import dev.akort.theme.AkortDimens

@Composable
fun SettingsScreen(
    state: AkortUiState,
    onOpenAccounts: () -> Unit
) {
    var showPairingDialog by rememberSaveable { mutableStateOf(false) }
    var pairingCode by rememberSaveable { mutableStateOf("") }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .background(AkortColors.Bg)
            .padding(horizontal = AkortDimens.SideGutter),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        item {
            Text(
                text = stringResource(R.string.tab_settings),
                style = MaterialTheme.typography.titleLarge,
                color = AkortColors.Ink,
                modifier = Modifier.padding(top = 16.dp)
            )
        }

        item {
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = AkortDimens.MinTarget)
                    .clickable(onClick = onOpenAccounts)
                    .testTag("settings.routing_accounts.link"),
                shape = RoundedCornerShape(AkortDimens.CardRadius),
                color = AkortColors.Panel,
                border = BorderStroke(1.dp, AkortColors.CardEdge)
            ) {
                Row(
                    modifier = Modifier.padding(14.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(stringResource(R.string.settings_routing_accounts), style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                        Text(stringResource(R.string.settings_routing_accounts_subtitle), style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                    }
                    Icon(Icons.Outlined.ChevronRight, contentDescription = null, tint = AkortColors.Muted)
                }
            }
        }

        item {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(stringResource(R.string.settings_environments), style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                Button(
                    onClick = { showPairingDialog = true },
                    modifier = Modifier.heightIn(min = AkortDimens.MinTarget).testTag("settings.pair_machine.button"),
                    colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Primary, contentColor = AkortColors.OnPrimary),
                    shape = RoundedCornerShape(12.dp)
                ) {
                    Text(stringResource(R.string.settings_pair_machine))
                }
            }
        }

        items(state.machines, key = { it.id }) { machine ->
            Surface(
                modifier = Modifier.fillMaxWidth().testTag("settings.machine.${machine.id}"),
                shape = RoundedCornerShape(AkortDimens.CardRadius),
                color = AkortColors.Panel,
                border = BorderStroke(1.dp, if (machine.isCurrent) AkortColors.Focus else AkortColors.CardEdge)
            ) {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        Text("${machine.name} · ${machine.transport.label}", style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                        Text("${machine.latencyMs}ms", style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                    }
                    Text("${machine.loadSummary} · ${machine.activeRoots} roots · last ok ${machine.lastContact}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                    Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                        Text("Stale after ${machine.staleInterval}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Tertiary)
                        TextButton(onClick = {}) {
                            Text(stringResource(R.string.settings_revoke_device), color = AkortColors.Danger)
                        }
                    }
                }
            }
        }

        item {
            Text(stringResource(R.string.settings_capability_matrix), style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
        }

        items(state.capabilities, key = { it.id }) { row ->
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(AkortDimens.CardRadius),
                color = AkortColors.Panel,
                border = BorderStroke(1.dp, AkortColors.CardEdge)
            ) {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        Text(row.name, style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                        Text(row.statusLabel, style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                    }
                    HarnessCapabilityRow.orderedColumns.zip(row.fields).forEach { (col, support) ->
                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                            Text(col, style = MaterialTheme.typography.labelMedium, color = AkortColors.Muted)
                            Text("${support.glyph} ${support.accessibleLabel}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Body)
                        }
                    }
                }
            }
        }

        item { Spacer(Modifier.height(16.dp)) }
    }

    if (showPairingDialog) {
        AlertDialog(
            onDismissRequest = { showPairingDialog = false },
            containerColor = AkortColors.Palette,
            title = { Text(stringResource(R.string.settings_pair_manual_title), color = AkortColors.Ink) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(stringResource(R.string.settings_pair_manual_hint), style = MaterialTheme.typography.bodyMedium, color = AkortColors.Muted)
                    OutlinedTextField(
                        value = pairingCode,
                        onValueChange = { pairingCode = it },
                        singleLine = true,
                        placeholder = { Text("XXXX-XXXX", color = AkortColors.Muted) },
                        colors = OutlinedTextFieldDefaults.colors(
                            focusedContainerColor = AkortColors.Composer,
                            unfocusedContainerColor = AkortColors.Composer,
                            focusedBorderColor = AkortColors.Focus,
                            unfocusedBorderColor = AkortColors.InputEdge,
                            focusedTextColor = AkortColors.Ink,
                            unfocusedTextColor = AkortColors.Ink
                        )
                    )
                }
            },
            dismissButton = {
                TextButton(onClick = {
                    pairingCode = ""
                    showPairingDialog = false
                }) {
                    Text(stringResource(R.string.common_cancel), color = AkortColors.Muted)
                }
            },
            confirmButton = {
                Button(
                    onClick = { showPairingDialog = false },
                    colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Primary, contentColor = AkortColors.OnPrimary)
                ) {
                    Text(stringResource(R.string.settings_pair_confirm))
                }
            }
        )
    }
}
