import SwiftUI

public struct ThreadView: View {
    @Bindable public var store: AkortMobileStore
    public let mission: MissionRow

    @State private var activeJumpFilter: ThreadJumpFilter = .latest
    @State private var isSteerConfirmPresented: Bool = false

    public init(store: AkortMobileStore, mission: MissionRow) {
        self.store = store
        self.mission = mission
    }

    private var messages: [ThreadMessage] {
        let all = store.messagesByThread[mission.rootThreadId] ?? []
        switch activeJumpFilter {
        case .decisions: return all.filter(\.isDecision)
        case .errors: return all.filter(\.isError)
        case .latest: return all
        }
    }

    private var draftBinding: Binding<String> {
        Binding(
            get: { store.draftsByThread[mission.rootThreadId] ?? "" },
            set: { store.draftsByThread[mission.rootThreadId] = $0 }
        )
    }

    public var body: some View {
        VStack(spacing: 0) {
            if store.confirmedRecoveryBannerCount > 0 {
                RecoveryBannerView(store: store)
                    .padding(.horizontal, AkortMetrics.sideGutter)
                    .padding(.top, 8)
            }

            HStack(spacing: 8) {
                ForEach(ThreadJumpFilter.allCases) { filter in
                    Button {
                        activeJumpFilter = filter
                    } label: {
                        Text(filter.labelKey)
                            .font(AkortTypography.badge)
                            .foregroundStyle(activeJumpFilter == filter ? AkortColor.ink : AkortColor.muted)
                            .padding(.horizontal, 12)
                            .frame(minHeight: AkortMetrics.minHitTarget)
                            .background(
                                activeJumpFilter == filter ? AkortColor.raised : AkortColor.panel,
                                in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                            )
                    }
                }
                Spacer()
            }
            .padding(.horizontal, AkortMetrics.sideGutter)
            .padding(.vertical, 8)

            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    ForEach(messages) { message in
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Text(message.author)
                                    .font(AkortTypography.sectionTitle)
                                    .foregroundStyle(AkortColor.ink)
                                Text(message.roleBadge)
                                    .font(AkortTypography.badge)
                                    .foregroundStyle(AkortColor.muted)
                                Spacer()
                                Text(message.timestamp)
                                    .font(AkortTypography.metadata)
                                    .foregroundStyle(AkortColor.tertiary)
                            }
                            Text(message.body)
                                .font(AkortTypography.body)
                                .foregroundStyle(AkortColor.body)

                            if let spawnLabel = message.spawnLabel {
                                HStack(spacing: 6) {
                                    Image(systemName: "point.3.connected.trianglepath.dotted")
                                        .foregroundStyle(AkortColor.accent)
                                    Text(spawnLabel)
                                        .font(AkortTypography.metadata)
                                        .foregroundStyle(AkortColor.ink)
                                }
                                .padding(.horizontal, 10)
                                .padding(.vertical, 6)
                                .background(AkortColor.raised, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            }
                        }
                        .padding(12)
                        .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                                .stroke(AkortColor.cardEdge, lineWidth: 1)
                        )
                    }

                    ForEach(store.pendingOutbox.filter { $0.threadId == mission.rootThreadId }) { item in
                        HStack {
                            Text(item.body)
                                .font(AkortTypography.body)
                                .foregroundStyle(AkortColor.body)
                            Spacer()
                            Text(item.createdAtLabel)
                                .font(AkortTypography.badge)
                                .foregroundStyle(AkortColor.stateQueued)
                        }
                        .padding(12)
                        .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
                    }
                }
                .padding(.horizontal, AkortMetrics.sideGutter)
                .padding(.bottom, 12)
            }

            // 358x106 r20 composer aligned to board 302
            VStack(spacing: 8) {
                TextField("composer.placeholder", text: draftBinding, axis: .vertical)
                    .font(AkortTypography.editable)
                    .foregroundStyle(AkortColor.ink)
                    .lineLimit(1...3)
                    .accessibilityIdentifier("thread.composer.input")

                HStack(spacing: 8) {
                    Button {
                        store.queueMessage(threadId: mission.rootThreadId, text: draftBinding.wrappedValue)
                    } label: {
                        Text(store.isEnvironmentDisconnected ? "composer.queue_offline" : "composer.queue")
                            .font(AkortTypography.sectionTitle)
                            .foregroundStyle(AkortColor.onPrimary)
                            .padding(.horizontal, 14)
                            .frame(minHeight: AkortMetrics.minHitTarget)
                            .background(AkortColor.primary, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .accessibilityIdentifier("thread.composer.queue")

                    if !store.isEnvironmentDisconnected {
                        Button {
                            isSteerConfirmPresented = true
                        } label: {
                            Text("composer.steer")
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.ink)
                                .padding(.horizontal, 12)
                                .frame(minHeight: AkortMetrics.minHitTarget)
                                .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }
                        .accessibilityIdentifier("thread.composer.steer")

                        Button {
                        } label: {
                            Text("composer.stop")
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.danger)
                                .padding(.horizontal, 12)
                                .frame(minHeight: AkortMetrics.minHitTarget)
                                .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }
                        .accessibilityIdentifier("thread.composer.stop")
                    }

                    Spacer()
                }
            }
            .padding(12)
            .frame(minHeight: AkortMetrics.composerHeight)
            .background(AkortColor.composer, in: RoundedRectangle(cornerRadius: AkortMetrics.composerRadius, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: AkortMetrics.composerRadius, style: .continuous)
                    .stroke(AkortColor.inputEdge, lineWidth: 1)
            )
            .padding(.horizontal, AkortMetrics.sideGutter)
            .padding(.bottom, 8)
        }
        .background(AkortColor.bg)
        .navigationTitle(mission.title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar(.hidden, for: .tabBar)
        .confirmationDialog("composer.steer_confirm", isPresented: $isSteerConfirmPresented) {
            Button("composer.steer_apply") {
                store.queueMessage(threadId: mission.rootThreadId, text: draftBinding.wrappedValue)
            }
            Button("common.cancel", role: .cancel) {}
        }
    }
}

public enum ThreadJumpFilter: String, CaseIterable, Identifiable {
    case latest
    case decisions
    case errors

    public var id: String { rawValue }

    public var labelKey: LocalizedStringKey {
        switch self {
        case .latest: "thread.jump.latest"
        case .decisions: "thread.jump.decisions"
        case .errors: "thread.jump.errors"
        }
    }
}

public struct RecoveryBannerView: View {
    @Bindable public var store: AkortMobileStore

    public init(store: AkortMobileStore) {
        self.store = store
    }

    public var body: some View {
        let count = store.confirmedRecoveryBannerCount
        if count > 0 {
            HStack(spacing: 10) {
                Image(systemName: "arrow.clockwise")
                    .foregroundStyle(AkortColor.reconnect)
                Text("Connection restored · \(count) leads paused")
                    .font(AkortTypography.badge)
                    .foregroundStyle(AkortColor.ink)
                    .lineLimit(2)
                Spacer()
                Button {
                    Task { await store.resumeAllUnresolvedLeads() }
                } label: {
                    Text("recovery.resume_all")
                        .font(AkortTypography.badge)
                        .foregroundStyle(AkortColor.reconnect)
                        .padding(.horizontal, 10)
                        .frame(minHeight: AkortMetrics.minHitTarget)
                        .background(AkortColor.raised, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
                .disabled(store.isResumingRecovery)
                .accessibilityIdentifier("recovery.resume_all.button")

                Button {
                    store.dismissRecoveryBanner()
                } label: {
                    Image(systemName: "xmark")
                        .foregroundStyle(AkortColor.muted)
                        .frame(minWidth: AkortMetrics.minHitTarget, minHeight: AkortMetrics.minHitTarget)
                }
                .accessibilityLabel("Dismiss recovery banner")
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .background(AkortColor.warn, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                    .stroke(AkortColor.reconnect.opacity(0.45), lineWidth: 1)
            )
            .accessibilityIdentifier("recovery.banner")
        }
    }
}
