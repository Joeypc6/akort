package dev.akort.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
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
import dev.akort.bridge.MissionRow
import dev.akort.theme.AkortColors
import dev.akort.theme.AkortDimens

private enum class ThreadFilter(val labelRes: Int) {
    Latest(R.string.thread_jump_latest),
    Decisions(R.string.thread_jump_decisions),
    Errors(R.string.thread_jump_errors)
}

@Composable
fun ThreadScreen(
    state: AkortUiState,
    mission: MissionRow,
    onBack: () -> Unit,
    onDraftChange: (String) -> Unit,
    onQueueMessage: (String) -> Unit,
    onResumeAll: () -> Unit,
    onDismissRecovery: () -> Unit
) {
    var activeFilter by rememberSaveable { mutableStateOf(ThreadFilter.Latest) }
    val draft = state.draftsByThread[mission.rootThreadId].orEmpty()
    val allMessages = state.messagesByThread[mission.rootThreadId].orEmpty()
    val visibleMessages = when (activeFilter) {
        ThreadFilter.Latest -> allMessages
        ThreadFilter.Decisions -> allMessages.filter { it.isDecision }
        ThreadFilter.Errors -> allMessages.filter { it.isError }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(AkortColors.Bg)
            .imePadding()
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = AkortDimens.TopAppContentHeight)
                .background(AkortColors.Nav)
                .padding(horizontal = 8.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            IconButton(
                onClick = onBack,
                modifier = Modifier.testTag("thread.back")
            ) {
                Icon(Icons.AutoMirrored.Outlined.ArrowBack, contentDescription = "Back", tint = AkortColors.Ink)
            }
            Text(
                text = mission.title,
                style = MaterialTheme.typography.titleLarge,
                color = AkortColors.Ink,
                modifier = Modifier.weight(1f)
            )
        }

        if (state.confirmedRecoveryBannerCount > 0) {
            RecoveryBanner(
                count = state.confirmedRecoveryBannerCount,
                isResuming = state.isResumingRecovery,
                onResumeAll = onResumeAll,
                onDismiss = onDismissRecovery,
                modifier = Modifier.padding(horizontal = AkortDimens.SideGutter, vertical = 8.dp)
            )
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = AkortDimens.SideGutter, vertical = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            ThreadFilter.entries.forEach { filter ->
                val selected = activeFilter == filter
                Button(
                    onClick = { activeFilter = filter },
                    modifier = Modifier.heightIn(min = AkortDimens.MinTarget),
                    colors = ButtonDefaults.buttonColors(
                        containerColor = if (selected) AkortColors.Raised else AkortColors.Panel,
                        contentColor = if (selected) AkortColors.Ink else AkortColors.Muted
                    ),
                    shape = RoundedCornerShape(12.dp)
                ) {
                    Text(stringResource(filter.labelRes))
                }
            }
        }

        LazyColumn(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .padding(horizontal = AkortDimens.SideGutter),
            verticalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            items(visibleMessages, key = { it.id }) { msg ->
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(AkortDimens.CardRadius),
                    color = AkortColors.Panel,
                    border = BorderStroke(1.dp, AkortColors.CardEdge)
                ) {
                    Column(
                        modifier = Modifier.padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                            Text("${msg.author} · ${msg.roleBadge}", style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                            Text(msg.timestamp, style = MaterialTheme.typography.labelMedium, color = AkortColors.Tertiary)
                        }
                        Text(msg.body, style = MaterialTheme.typography.bodyMedium, color = AkortColors.Body)
                        if (msg.spawnLabel != null) {
                            Text(
                                text = msg.spawnLabel,
                                style = MaterialTheme.typography.labelMedium,
                                color = AkortColors.Accent,
                                modifier = Modifier
                                    .background(AkortColors.Raised, RoundedCornerShape(8.dp))
                                    .padding(horizontal = 8.dp, vertical = 4.dp)
                            )
                        }
                    }
                }
            }

            items(state.pendingOutbox.filter { it.threadId == mission.rootThreadId }, key = { it.clientRequestId }) { item ->
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(AkortDimens.CardRadius),
                    color = AkortColors.Tray
                ) {
                    Row(
                        modifier = Modifier.padding(12.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(item.body, style = MaterialTheme.typography.bodyMedium, color = AkortColors.Body, modifier = Modifier.weight(1f))
                        Spacer(Modifier.width(8.dp))
                        Text(item.createdAtLabel, style = MaterialTheme.typography.labelMedium, color = AkortColors.StateQueued)
                    }
                }
            }
        }

        // 48dp action band + 358x56dp r28 message field aligned to Android board 302
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = AkortDimens.ActionBandHeight)
                .padding(horizontal = AkortDimens.SideGutter, vertical = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Button(
                onClick = { onQueueMessage(draft) },
                modifier = Modifier
                    .heightIn(min = AkortDimens.MinTarget)
                    .testTag("thread.composer.queue"),
                colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Primary, contentColor = AkortColors.OnPrimary),
                shape = RoundedCornerShape(12.dp)
            ) {
                Text(stringResource(if (state.isEnvironmentDisconnected) R.string.composer_queue_offline else R.string.composer_queue))
            }

            if (!state.isEnvironmentDisconnected) {
                Button(
                    onClick = {},
                    modifier = Modifier.heightIn(min = AkortDimens.MinTarget),
                    colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Ink),
                    shape = RoundedCornerShape(12.dp)
                ) {
                    Text(stringResource(R.string.composer_steer))
                }
                Button(
                    onClick = {},
                    modifier = Modifier.heightIn(min = AkortDimens.MinTarget),
                    colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Danger),
                    shape = RoundedCornerShape(12.dp)
                ) {
                    Text(stringResource(R.string.composer_stop))
                }
            }
        }

        OutlinedTextField(
            value = draft,
            onValueChange = onDraftChange,
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = AkortDimens.ComposerFieldHeight)
                .padding(horizontal = AkortDimens.SideGutter, vertical = 8.dp)
                .testTag("thread.composer.input"),
            shape = RoundedCornerShape(AkortDimens.ComposerRadius),
            placeholder = { Text(stringResource(R.string.composer_placeholder), color = AkortColors.Muted) },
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
}

@Composable
fun RecoveryBanner(
    count: Int,
    isResuming: Boolean,
    onResumeAll: () -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier
) {
    Surface(
        modifier = modifier
            .fillMaxWidth()
            .testTag("recovery.banner"),
        shape = RoundedCornerShape(AkortDimens.CardRadius),
        color = AkortColors.Warn,
        border = BorderStroke(1.dp, AkortColors.Reconnect.copy(alpha = 0.45f))
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Icon(Icons.Outlined.Refresh, contentDescription = null, tint = AkortColors.Reconnect)
            Text(
                text = "Connection restored · $count leads paused",
                style = MaterialTheme.typography.labelMedium,
                color = AkortColors.Ink,
                modifier = Modifier.weight(1f)
            )
            Button(
                onClick = onResumeAll,
                enabled = !isResuming,
                modifier = Modifier
                    .heightIn(min = AkortDimens.MinTarget)
                    .testTag("recovery.resume_all.button"),
                colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Raised, contentColor = AkortColors.Reconnect),
                shape = RoundedCornerShape(10.dp)
            ) {
                Text(stringResource(R.string.recovery_resume_all))
            }
            IconButton(onClick = onDismiss) {
                Icon(Icons.Outlined.Close, contentDescription = "Dismiss recovery banner", tint = AkortColors.Muted)
            }
        }
    }
}
