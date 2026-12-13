package dev.akort.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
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
import dev.akort.bridge.AkortUiState
import dev.akort.theme.AkortColors
import dev.akort.theme.AkortDimens

private enum class InboxFilter(val labelRes: Int) {
    All(R.string.inbox_filter_all),
    Blocking(R.string.inbox_filter_blocking),
    Other(R.string.inbox_filter_other)
}

@Composable
fun InboxScreen(
    state: AkortUiState,
    onSubmitAnswer: (String, String) -> Unit
) {
    var filter by rememberSaveable { mutableStateOf(InboxFilter.All) }
    val selectedOptionByRequest = remember { mutableStateMapOf<String, String>() }
    val customReplyByRequest = remember { mutableStateMapOf<String, String>() }
    var copiedRequestId by rememberSaveable { mutableStateOf<String?>(null) }

    val sorted = state.needsYouItems.sortedWith(compareByDescending<dev.akort.bridge.NeedsYouItem> { it.isBlocking }.thenBy { it.requestId })
    val filtered = when (filter) {
        InboxFilter.All -> sorted
        InboxFilter.Blocking -> sorted.filter { it.isBlocking }
        InboxFilter.Other -> sorted.filter { !it.isBlocking }
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .background(AkortColors.Bg)
            .padding(horizontal = AkortDimens.SideGutter),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        item {
            Text(
                text = stringResource(R.string.tab_needs_you),
                style = MaterialTheme.typography.titleLarge,
                color = AkortColors.Ink,
                modifier = Modifier.padding(top = 16.dp)
            )
        }

        item {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                InboxFilter.entries.forEach { item ->
                    FilterChip(
                        selected = filter == item,
                        onClick = { filter = item },
                        modifier = Modifier.heightIn(min = AkortDimens.FilterChipHeight),
                        label = { Text(stringResource(item.labelRes)) },
                        colors = FilterChipDefaults.filterChipColors(
                            selectedContainerColor = AkortColors.Tint,
                            selectedLabelColor = AkortColors.Ink,
                            containerColor = AkortColors.Panel,
                            labelColor = AkortColors.Muted
                        )
                    )
                }
            }
        }

        itemsIndexed(filtered, key = { _, item -> item.requestId }) { index, item ->
            val selectedOpt = selectedOptionByRequest[item.requestId]
            val customReply = customReplyByRequest[item.requestId].orEmpty()
            val resolvedAnswer = customReply.trim().ifEmpty {
                item.options.firstOrNull { it.id == selectedOpt }?.label.orEmpty()
            }
            val isPrimaryHost = index == 0 && item.desktopOutcome == null

            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .testTag("inbox.card.${item.requestId}"),
                shape = RoundedCornerShape(AkortDimens.CardRadius),
                color = AkortColors.Panel,
                border = BorderStroke(1.dp, AkortColors.CardEdge)
            ) {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        Text("${item.project} · ${item.mission}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Accent)
                        Text("${item.machine} · ${item.ageLabel}", style = MaterialTheme.typography.labelMedium, color = AkortColors.Tertiary)
                    }
                    Text(item.title, style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                    Text(item.evidenceSummary, style = MaterialTheme.typography.bodyMedium, color = AkortColors.Body)

                    if (item.desktopOutcome != null) {
                        Text(item.desktopOutcome, style = MaterialTheme.typography.labelMedium, color = AkortColors.StateDone)
                        Button(
                            onClick = { copiedRequestId = item.requestId },
                            modifier = Modifier.heightIn(min = AkortDimens.MinTarget),
                            colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Ink),
                            shape = RoundedCornerShape(12.dp)
                        ) {
                            Text(stringResource(if (copiedRequestId == item.requestId) R.string.inbox_copied else R.string.inbox_copy_unsent))
                        }
                    } else {
                        item.options.forEach { option ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = AkortDimens.MinTarget)
                                    .clickable { selectedOptionByRequest[item.requestId] = option.id },
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                RadioButton(
                                    selected = selectedOpt == option.id,
                                    onClick = { selectedOptionByRequest[item.requestId] = option.id },
                                    colors = RadioButtonDefaults.colors(selectedColor = AkortColors.Primary, unselectedColor = AkortColors.Muted)
                                )
                                Text(option.label, style = MaterialTheme.typography.bodyMedium, color = AkortColors.Ink)
                            }
                        }

                        OutlinedTextField(
                            value = customReply,
                            onValueChange = { value ->
                                customReplyByRequest[item.requestId] = value
                                if (value.isNotEmpty()) selectedOptionByRequest.remove(item.requestId)
                            },
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(AkortDimens.ComposerRadius),
                            placeholder = { Text(stringResource(R.string.inbox_custom_placeholder), color = AkortColors.Muted) },
                            colors = OutlinedTextFieldDefaults.colors(
                                focusedContainerColor = AkortColors.Composer,
                                unfocusedContainerColor = AkortColors.Composer,
                                focusedBorderColor = AkortColors.Focus,
                                unfocusedBorderColor = AkortColors.InputEdge,
                                focusedTextColor = AkortColors.Ink,
                                unfocusedTextColor = AkortColors.Ink
                            )
                        )

                        Button(
                            onClick = { onSubmitAnswer(item.requestId, resolvedAnswer) },
                            enabled = resolvedAnswer.isNotEmpty(),
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = AkortDimens.MinTarget)
                                .testTag("inbox.send.${item.requestId}"),
                            colors = ButtonDefaults.buttonColors(
                                containerColor = if (isPrimaryHost) AkortColors.Primary else AkortColors.Tray,
                                contentColor = if (isPrimaryHost) AkortColors.OnPrimary else AkortColors.Ink
                            ),
                            shape = RoundedCornerShape(12.dp)
                        ) {
                            Text(stringResource(R.string.inbox_send_answer))
                        }
                    }
                }
            }
        }
    }
}
