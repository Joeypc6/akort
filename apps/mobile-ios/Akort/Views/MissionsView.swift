import SwiftUI

public struct MissionsView: View {
    @Bindable public var store: AkortMobileStore
    public let onOpenNeedsYou: () -> Void

    @State private var searchQuery: String = ""
    @State private var isNewMissionPresented: Bool = false

    public init(store: AkortMobileStore, onOpenNeedsYou: @escaping () -> Void) {
        self.store = store
        self.onOpenNeedsYou = onOpenNeedsYou
    }

    private var filteredMissions: [MissionRow] {
        let trimmed = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return store.missions }
        return store.missions.filter {
            $0.project.localizedCaseInsensitiveContains(trimmed)
                || $0.title.localizedCaseInsensitiveContains(trimmed)
                || $0.hostBadge.localizedCaseInsensitiveContains(trimmed)
        }
    }

    private var unresolvedNeedsYouCount: Int {
        store.needsYouItems.filter { $0.desktopOutcome == nil }.count
    }

    public var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 10) {
                    PinBlockMark(size: 24)
                    Text("missions.title")
                        .font(AkortTypography.largeTitle)
                        .foregroundStyle(AkortColor.ink)
                    Spacer()
                    Button {
                        isNewMissionPresented = true
                    } label: {
                        Label("missions.new", systemImage: "plus")
                            .font(AkortTypography.sectionTitle)
                            .foregroundStyle(AkortColor.onPrimary)
                            .padding(.horizontal, 14)
                            .frame(minHeight: AkortMetrics.minHitTarget)
                            .background(AkortColor.primary, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
                    }
                    .accessibilityIdentifier("missions.new.button")
                }

                if store.confirmedRecoveryBannerCount > 0 {
                    RecoveryBannerView(store: store)
                }

                if unresolvedNeedsYouCount > 0 {
                    Button(action: onOpenNeedsYou) {
                        HStack(spacing: 10) {
                            Image(systemName: AgentState.needsYou.symbolName)
                                .foregroundStyle(AkortColor.stateNeedsYou)
                            Text("Needs you · \(unresolvedNeedsYouCount) waiting")
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.ink)
                            Spacer()
                            Image(systemName: "chevron.right")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(AkortColor.muted)
                        }
                        .padding(.horizontal, 14)
                        .frame(minHeight: AkortMetrics.minHitTarget)
                        .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                                .stroke(AkortColor.cardEdge, lineWidth: 1)
                        )
                    }
                    .accessibilityIdentifier("missions.needs_you.banner")
                }

                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass")
                        .foregroundStyle(AkortColor.muted)
                    TextField("missions.search", text: $searchQuery)
                        .font(AkortTypography.editable)
                        .foregroundStyle(AkortColor.ink)
                }
                .padding(.horizontal, 12)
                .frame(minHeight: AkortMetrics.minHitTarget)
                .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                        .stroke(AkortColor.line, lineWidth: 1)
                )

                ForEach(filteredMissions) { mission in
                    NavigationLink {
                        ThreadView(store: store, mission: mission)
                    } label: {
                        MissionRowCard(mission: mission)
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("mission.row.\(mission.id)")
                }
            }
            .padding(.horizontal, AkortMetrics.sideGutter)
            .padding(.vertical, 12)
        }
        .background(AkortColor.bg)
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: $isNewMissionPresented) {
            NewMissionSheet(isPresented: $isNewMissionPresented)
                .presentationDetents([.medium])
                .presentationBackground(AkortColor.palette)
        }
    }
}

private struct MissionRowCard: View {
    let mission: MissionRow

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline) {
                Text(mission.project)
                    .font(AkortTypography.badge)
                    .foregroundStyle(AkortColor.accent)
                Text("·")
                    .foregroundStyle(AkortColor.tertiary)
                Text(mission.hostBadge)
                    .font(AkortTypography.metadata)
                    .foregroundStyle(AkortColor.muted)
                Spacer()
                Text(mission.updatedLabel)
                    .font(AkortTypography.metadata)
                    .foregroundStyle(AkortColor.tertiary)
            }

            HStack {
                Text(mission.title)
                    .font(AkortTypography.sectionTitle)
                    .foregroundStyle(AkortColor.ink)
                    .lineLimit(1)
                Spacer()
                Text("\(mission.activeAgentCount) agents")
                    .font(AkortTypography.metadata)
                    .foregroundStyle(AkortColor.muted)
            }

            AgentStateBadge(state: mission.state, overlay: mission.overlay)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .frame(minHeight: AkortMetrics.missionRowHeight, alignment: .leading)
        .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                .stroke(AkortColor.cardEdge, lineWidth: 1)
        )
    }
}

private struct NewMissionSheet: View {
    @Binding var isPresented: Bool
    @State private var prompt: String = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("missions.new")
                    .font(AkortTypography.navTitle)
                    .foregroundStyle(AkortColor.ink)
                Spacer()
                Button("common.cancel") {
                    isPresented = false
                }
                .foregroundStyle(AkortColor.muted)
                .frame(minWidth: AkortMetrics.minHitTarget, minHeight: AkortMetrics.minHitTarget)
            }

            TextField("missions.prompt_placeholder", text: $prompt, axis: .vertical)
                .font(AkortTypography.editable)
                .foregroundStyle(AkortColor.ink)
                .padding(12)
                .background(AkortColor.composer, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                        .stroke(AkortColor.inputEdge, lineWidth: 1)
                )

            Spacer()

            Button {
                isPresented = false
            } label: {
                Text("missions.start")
                    .font(AkortTypography.sectionTitle)
                    .foregroundStyle(AkortColor.onPrimary)
                    .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                    .background(AkortColor.primary, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
            }
        }
        .padding(AkortMetrics.sideGutter)
        .background(AkortColor.palette)
    }
}
