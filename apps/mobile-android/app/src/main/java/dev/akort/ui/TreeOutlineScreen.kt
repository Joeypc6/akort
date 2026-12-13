package dev.akort.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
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
import dev.akort.theme.AgentStateBadge
import dev.akort.theme.AkortColors
import dev.akort.theme.AkortDimens

@Composable
fun TreeOutlineScreen(
    state: AkortUiState,
    onOpenThread: () -> Unit
) {
    var selectedNodeId by rememberSaveable { mutableStateOf<String?>(null) }
    var breadcrumbAnchorId by rememberSaveable { mutableStateOf<String?>(null) }

    val selectedNode = state.treeNodes.firstOrNull { it.id == selectedNodeId }
    val baseDepth = state.treeNodes.firstOrNull { it.id == breadcrumbAnchorId }?.depth ?: 0
    val breadcrumbs = if (breadcrumbAnchorId == null) emptyList() else state.treeNodes.filter { it.id == breadcrumbAnchorId || it.depth < baseDepth }

    Box(modifier = Modifier.fillMaxSize().background(AkortColors.Bg)) {
        Column(modifier = Modifier.fillMaxSize()) {
            Text(
                text = stringResource(R.string.tab_tree),
                style = MaterialTheme.typography.titleLarge,
                color = AkortColors.Ink,
                modifier = Modifier.padding(horizontal = AkortDimens.SideGutter, vertical = 16.dp)
            )

            if (breadcrumbs.isNotEmpty()) {
                LazyRow(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(AkortColors.Nav)
                        .padding(horizontal = AkortDimens.SideGutter)
                        .testTag("tree.breadcrumb"),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    item {
                        TextButton(onClick = { breadcrumbAnchorId = null }) {
                            Text(stringResource(R.string.tree_root), color = AkortColors.Accent)
                        }
                    }
                    items(breadcrumbs, key = { it.id }) { crumb ->
                        Text("/", color = AkortColors.Tertiary)
                        TextButton(onClick = { breadcrumbAnchorId = crumb.id }) {
                            Text(crumb.title, color = AkortColors.Ink)
                        }
                    }
                }
            }

            LazyColumn(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth()
                    .padding(horizontal = AkortDimens.SideGutter),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                items(state.treeNodes, key = { it.id }) { node ->
                    val relativeDepth = (node.depth - baseDepth).coerceAtLeast(0)
                    val clampedDepth = relativeDepth.coerceAtMost(AkortDimens.TreeMaxVisibleDepth)
                    val isSelected = selectedNodeId == node.id

                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = AkortDimens.TreeRowHeight)
                            .clickable {
                                selectedNodeId = node.id
                                if (relativeDepth >= AkortDimens.TreeMaxVisibleDepth) {
                                    breadcrumbAnchorId = node.parentId ?: node.id
                                }
                            }
                            .testTag("tree.row.${node.id}"),
                        shape = RoundedCornerShape(AkortDimens.CardRadius),
                        color = if (isSelected) AkortColors.Raised else AkortColors.Panel,
                        border = BorderStroke(if (isSelected) 2.dp else 1.dp, if (isSelected) AkortColors.Focus else AkortColors.CardEdge)
                    ) {
                        Row(
                            modifier = Modifier
                                .padding(
                                    start = (AkortDimens.TreeIndentPerLevel * clampedDepth) + 12.dp,
                                    end = 12.dp,
                                    top = 10.dp,
                                    bottom = 10.dp
                                ),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                Text("${node.title} · ${node.roleLabel}", style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                                AgentStateBadge(state = node.state, overlay = node.overlay)
                            }
                            if (node.foldedCount > 0) {
                                Text(
                                    text = "+${node.foldedCount} folded",
                                    style = MaterialTheme.typography.labelMedium,
                                    color = AkortColors.Accent,
                                    modifier = Modifier
                                        .background(AkortColors.Tray, RoundedCornerShape(8.dp))
                                        .padding(horizontal = 8.dp, vertical = 4.dp)
                                )
                            }
                        }
                    }
                }
            }
        }

        if (selectedNode != null) {
            Surface(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .fillMaxWidth()
                    .heightIn(min = AkortDimens.TreeSheetHeight)
                    .padding(8.dp)
                    .testTag("tree.agent.sheet"),
                shape = RoundedCornerShape(AkortDimens.SheetRadius),
                color = AkortColors.Palette,
                border = BorderStroke(1.dp, AkortColors.Line)
            ) {
                Column(
                    modifier = Modifier.padding(AkortDimens.SideGutter),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(selectedNode.title, style = MaterialTheme.typography.titleMedium, color = AkortColors.Ink)
                            AgentStateBadge(state = selectedNode.state, overlay = selectedNode.overlay)
                        }
                        IconButton(onClick = { selectedNodeId = null }) {
                            Icon(Icons.Outlined.Close, contentDescription = "Close agent sheet", tint = AkortColors.Muted)
                        }
                    }

                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.fillMaxWidth()) {
                        Button(
                            onClick = {},
                            modifier = Modifier.weight(1f).heightIn(min = AkortDimens.MinTarget),
                            colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Danger),
                            shape = RoundedCornerShape(12.dp)
                        ) {
                            Text(stringResource(R.string.composer_stop))
                        }
                        Button(
                            onClick = {},
                            modifier = Modifier.weight(1f).heightIn(min = AkortDimens.MinTarget),
                            colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Tray, contentColor = AkortColors.Ink),
                            shape = RoundedCornerShape(12.dp)
                        ) {
                            Text(stringResource(R.string.composer_steer))
                        }
                        Button(
                            onClick = onOpenThread,
                            modifier = Modifier.weight(1f).heightIn(min = AkortDimens.MinTarget).testTag("tree.sheet.thread"),
                            colors = ButtonDefaults.buttonColors(containerColor = AkortColors.Primary, contentColor = AkortColors.OnPrimary),
                            shape = RoundedCornerShape(12.dp)
                        ) {
                            Text(stringResource(R.string.tree_sheet_thread))
                        }
                    }
                }
            }
        }
    }
}
