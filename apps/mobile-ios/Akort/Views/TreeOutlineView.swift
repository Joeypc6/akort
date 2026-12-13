import SwiftUI

public struct TreeOutlineView: View {
    @Bindable public var store: AkortMobileStore

    @State private var selectedNode: TreeNodeRow?
    @State private var breadcrumbAnchorId: String?
    @State private var expandedFoldedIds: Set<String> = []
    @State private var openedThreadMission: MissionRow?

    public init(store: AkortMobileStore) {
        self.store = store
    }

    private var baseDepth: Int {
        guard let anchorId = breadcrumbAnchorId,
              let anchor = store.treeNodes.first(where: { $0.id == anchorId }) else {
            return 0
        }
        return anchor.depth
    }

    private var breadcrumbNodes: [TreeNodeRow] {
        guard let anchorId = breadcrumbAnchorId else { return [] }
        return store.treeNodes.filter { $0.id == anchorId || $0.depth < baseDepth }
    }

    public var body: some View {
        ZStack(alignment: .bottom) {
            VStack(alignment: .leading, spacing: 0) {
                if !breadcrumbNodes.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 6) {
                            Button("tree.root") {
                                breadcrumbAnchorId = nil
                            }
                            .font(AkortTypography.badge)
                            .foregroundStyle(AkortColor.accent)
                            .frame(minHeight: AkortMetrics.minHitTarget)

                            ForEach(breadcrumbNodes) { crumb in
                                Text("/")
                                    .foregroundStyle(AkortColor.tertiary)
                                Button(crumb.title) {
                                    breadcrumbAnchorId = crumb.id
                                }
                                .font(AkortTypography.badge)
                                .foregroundStyle(AkortColor.ink)
                                .frame(minHeight: AkortMetrics.minHitTarget)
                            }
                        }
                        .padding(.horizontal, AkortMetrics.sideGutter)
                    }
                    .background(AkortColor.nav)
                    .accessibilityIdentifier("tree.breadcrumb")
                }

                ScrollView {
                    LazyVStack(spacing: 6) {
                        ForEach(store.treeNodes) { node in
                            let relativeDepth = max(0, node.depth - baseDepth)
                            let clampedDepth = min(relativeDepth, AkortMetrics.treeMaxVisibleDepth)
                            let isSelected = selectedNode?.id == node.id

                            Button {
                                selectedNode = node
                                if relativeDepth >= AkortMetrics.treeMaxVisibleDepth {
                                    breadcrumbAnchorId = node.parentId ?? node.id
                                }
                            } label: {
                                HStack(spacing: 10) {
                                    VStack(alignment: .leading, spacing: 4) {
                                        HStack(spacing: 6) {
                                            Text(node.title)
                                                .font(AkortTypography.sectionTitle)
                                                .foregroundStyle(AkortColor.ink)
                                            Text(node.roleLabel)
                                                .font(AkortTypography.badge)
                                                .foregroundStyle(AkortColor.muted)
                                        }
                                        AgentStateBadge(state: node.state, overlay: node.overlay)
                                    }
                                    Spacer()
                                    if node.foldedCount > 0 {
                                        Text("+\(node.foldedCount) folded")
                                            .font(AkortTypography.badge)
                                            .foregroundStyle(AkortColor.accent)
                                            .padding(.horizontal, 8)
                                            .padding(.vertical, 4)
                                            .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    }
                                }
                                .padding(.leading, CGFloat(clampedDepth) * AkortMetrics.treeIndentPerLevel + 12)
                                .padding(.trailing, 12)
                                .frame(minHeight: AkortMetrics.treeRowHeight)
                                .background(
                                    isSelected ? AkortColor.raised : AkortColor.panel,
                                    in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                                )
                                .overlay(
                                    RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                                        .stroke(isSelected ? AkortColor.focus : AkortColor.cardEdge, lineWidth: isSelected ? AkortMetrics.focusRingWidth : 1)
                                )
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("tree.row.\(node.id)")
                        }
                    }
                    .padding(.horizontal, AkortMetrics.sideGutter)
                    .padding(.top, 10)
                    .padding(.bottom, selectedNode == nil ? 16 : AkortMetrics.treeSheetHeight + 24)
                }
            }

            if let node = selectedNode {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(node.title)
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.ink)
                            AgentStateBadge(state: node.state, overlay: node.overlay)
                        }
                        Spacer()
                        Button {
                            selectedNode = nil
                        } label: {
                            Image(systemName: "xmark")
                                .foregroundStyle(AkortColor.muted)
                                .frame(minWidth: AkortMetrics.minHitTarget, minHeight: AkortMetrics.minHitTarget)
                        }
                        .accessibilityLabel("Close agent sheet")
                    }

                    HStack(spacing: 10) {
                        Button {
                        } label: {
                            Text("composer.stop")
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.danger)
                                .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                                .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }
                        .accessibilityIdentifier("tree.sheet.stop")

                        Button {
                        } label: {
                            Text("composer.steer")
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.ink)
                                .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                                .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }
                        .accessibilityIdentifier("tree.sheet.steer")

                        Button {
                            openedThreadMission = store.missions.first
                        } label: {
                            Text("tree.sheet.thread")
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.onPrimary)
                                .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                                .background(AkortColor.primary, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }
                        .accessibilityIdentifier("tree.sheet.thread")
                    }
                }
                .padding(AkortMetrics.sideGutter)
                .frame(minHeight: AkortMetrics.treeSheetHeight)
                .background(
                    AkortColor.palette,
                    in: RoundedRectangle(cornerRadius: AkortMetrics.bottomSheetRadius, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: AkortMetrics.bottomSheetRadius, style: .continuous)
                        .stroke(AkortColor.line, lineWidth: 1)
                )
                .padding(.horizontal, 8)
                .padding(.bottom, 8)
                .accessibilityIdentifier("tree.agent.sheet")
            }
        }
        .background(AkortColor.bg)
        .navigationTitle("tab.tree")
        .navigationDestination(item: $openedThreadMission) { mission in
            ThreadView(store: store, mission: mission)
        }
    }
}

extension MissionRow: Hashable {
    public func hash(into hasher: inout Hasher) {
        hasher.combine(id)
    }
}
