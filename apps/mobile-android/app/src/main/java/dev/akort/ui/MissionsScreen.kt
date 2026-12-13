package dev.akort.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material.icons.outlined.ChevronRight
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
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
import dev.akort.theme.AgentState
import dev.akort.theme.AgentStateBadge
import dev.akort.theme.AkortColors
import dev.akort.theme.AkortDimens
import dev.akort.theme.PinBlockMark

@Composable
fun MissionsScreen(
    state: AkortUiState,
    onOpenMission: (MissionRow) -> Unit,
    onOpenNeedsYou: () -> Unit,
    onResumeAll: () -> Unit,
    onDismissRecovery: () -> Unit
) {
    var searchQuery by rememberSaveable { mutableStateOf("") }
    val filtered = state.missions.filter {
        searchQuery.isBlank() ||
            it.project.contains(searchQuery, ignoreCase = true) ||
            it.title.contains(searchQuery, ignoreCase = true) ||
            it.hostBadge.contains(searchQuery, ignoreCase = true)
    }
    val unresolvedNeedsYou = state.needsYouItems.count { it.desktopOutcome == null }

    Box(modifier = Modifier.fillMaxSize().background(AkortColors.Bg)) {
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = AkortDimens.SideGutter),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            item {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(AkortDimens.TopAppContentHeight),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    PinBlockMark(size = 24.dp)
                    Text(
                        text = stringResource(R.string.missions_title),
                        style = MaterialTheme.typography.titleLarge,
                        color = AkortColors.Ink
                    )
                }
            }

            if (state.confirmedRecoveryBannerCount > 0) {
                item {
                    RecoveryBanner(
                        count = state.confirmedRecoveryBannerCount,
                        isResuming = state.isResumingRecovery,
                        onResumeAll = onResumeAll,
                        onDismiss = onDismissRecovery
                    )
                }
            }

            if (unresolvedNeedsYou > 0) {
                item {
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = AkortDimens.MinTarget)
                            .clickable(onClick = onOpenNeedsYou)
                            .testTag("missions.needs_you.banner"),
                        shape = RoundedCornerShape(AkortDimens.CardRadius),
                        color = AkortColors.Panel,
                        border = BorderStroke(1.dp, AkortColors.CardEdge)
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Icon(
                                imageVector = AgentState.NeedsYou.icon,
                                contentDescription = null,
                                tint = AkortColors.StateNeedsYou,
                                modifier = Modifier.size(18.dp)
                            )
                            Spacer(Modifier.width(10.dp))
                            Text(
                                text = "Needs you · $unresolvedNeedsYou waiting",
                                style = MaterialTheme.typography.titleMedium,
                                color = AkortColors.Ink,
                                modifier = Modifier.weight(1f)
                            )
                            Icon(
                                imageVector = Icons.Outlined.ChevronRight,
                                contentDescription = null,
                                tint = AkortColors.Muted
                            )
                        }
                    }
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
                    placeholder = { Text(stringResource(R.string.missions_search), color = AkortColors.Muted) },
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

            items(filtered, key = { it.id }) { mission ->
                MissionCard(mission = mission, onClick = { onOpenMission(mission) })
            }

            item { Spacer(Modifier.height(84.dp)) }
        }

        // 152x56 r16 primary Extended FAB (sole filled primary CTA on screen 301)
        ExtendedFloatingActionButton(
            onClick = {},
            modifier = Modifier
                .align(Alignment.BottomEnd)
                .padding(AkortDimens.SideGutter)
                .size(width = AkortDimens.ExtendedFabWidth, height = AkortDimens.ExtendedFabHeight)
                .testTag("missions.new.fab"),
            shape = RoundedCornerShape(AkortDimens.ExtendedFabRadius),
            containerColor = AkortColors.Primary,
            contentColor = AkortColors.OnPrimary,
            icon = { Icon(Icons.Outlined.Add, contentDescription = null) },
            text = { Text(stringResource(R.string.missions_new)) }
        )
    }
}

@Composable
private fun MissionCard(mission: MissionRow, onClick: () -> Unit) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = AkortDimens.MissionCardHeight)
            .clickable(onClick = onClick)
            .testTag("mission.row.${mission.id}"),
        shape = RoundedCornerShape(AkortDimens.CardRadius),
        color = AkortColors.Panel,
        border = BorderStroke(1.dp, AkortColors.CardEdge)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Box(
                modifier = Modifier
                    .size(AkortDimens.StatusBedSize)
                    .background(AkortColors.Raised, RoundedCornerShape(12.dp)),
                contentAlignment = Alignment.Center
            ) {
                Icon(
                    imageVector = mission.state.icon,
                    contentDescription = mission.state.accessibleName,
                    tint = mission.state.color,
                    modifier = Modifier.size(20.dp)
                )
            }

            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    Text(
                        text = "${mission.project} · ${mission.hostBadge}",
                        style = MaterialTheme.typography.labelMedium,
                        color = AkortColors.Accent
                    )
                    Text(
                        text = mission.updatedLabel,
                        style = MaterialTheme.typography.labelMedium,
                        color = AkortColors.Tertiary
                    )
                }
                Text(
                    text = mission.title,
                    style = MaterialTheme.typography.titleMedium,
                    color = AkortColors.Ink
                )
                AgentStateBadge(state = mission.state, overlay = mission.overlay)
            }
        }
    }
}
