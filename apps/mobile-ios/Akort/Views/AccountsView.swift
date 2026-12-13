import SwiftUI

public struct AccountsView: View {
    @Bindable public var store: AkortMobileStore

    @State private var searchQuery: String = ""
    @State private var stagedPolicy: FallbackPolicy?
    @State private var forceMigrateTarget: AccountRecord?

    public init(store: AkortMobileStore) {
        self.store = store
    }

    private var filteredAccounts: [AccountRecord] {
        let q = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return store.accounts }
        return store.accounts.filter {
            $0.harnessName.localizedCaseInsensitiveContains(q)
                || $0.label.localizedCaseInsensitiveContains(q)
        }
    }

    public var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass")
                        .foregroundStyle(AkortColor.muted)
                    TextField("accounts.search", text: $searchQuery)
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

                Text("accounts.pools_title")
                    .font(AkortTypography.sectionTitle)
                    .foregroundStyle(AkortColor.ink)

                ForEach(filteredAccounts) { account in
                    AccountPoolCard(
                        account: account,
                        onDrain: {
                            Task {
                                await store.updateAccountStatus(
                                    harnessId: account.harnessId,
                                    accountId: account.id,
                                    status: .draining,
                                    drainPolicy: .keepPins
                                )
                            }
                        },
                        onDisconnect: {
                            Task {
                                await store.updateAccountStatus(
                                    harnessId: account.harnessId,
                                    accountId: account.id,
                                    status: .disconnected,
                                    drainPolicy: .keepPins
                                )
                            }
                        },
                        onRequestForceMigrate: {
                            forceMigrateTarget = account
                        },
                        onReconnect: {
                            Task {
                                await store.updateAccountStatus(
                                    harnessId: account.harnessId,
                                    accountId: account.id,
                                    status: .active,
                                    drainPolicy: .keepPins
                                )
                            }
                        }
                    )
                }

                if let activePolicy = stagedPolicy ?? store.fallbackPolicy {
                    FallbackPolicyEditorSection(
                        policy: activePolicy,
                        onUpdate: { stagedPolicy = $0 },
                        onCancel: { stagedPolicy = store.fallbackPolicy },
                        onSave: { updated in
                            Task {
                                await store.saveFallbackPolicy(updated)
                                stagedPolicy = nil
                            }
                        }
                    )
                }
            }
            .padding(.horizontal, AkortMetrics.sideGutter)
            .padding(.vertical, 12)
        }
        .background(AkortColor.bg)
        .navigationTitle("accounts.title")
        .confirmationDialog(
            "accounts.force_migrate_title",
            isPresented: Binding(
                get: { forceMigrateTarget != nil },
                set: { if !$0 { forceMigrateTarget = nil } }
            ),
            presenting: forceMigrateTarget
        ) { target in
            Button("accounts.force_migrate_confirm", role: .destructive) {
                Task {
                    await store.updateAccountStatus(
                        harnessId: target.harnessId,
                        accountId: target.id,
                        status: .disconnected,
                        drainPolicy: .forceMigratePins
                    )
                }
                forceMigrateTarget = nil
            }
            Button("common.cancel", role: .cancel) {
                forceMigrateTarget = nil
            }
        } message: { target in
            Text("Force-migrating \(target.harnessName) [\(target.label)] detaches \(target.activePins) active pins and may lose prompt-cache affinity.")
        }
    }
}

private struct AccountPoolCard: View {
    let account: AccountRecord
    let onDrain: () -> Void
    let onDisconnect: () -> Void
    let onRequestForceMigrate: () -> Void
    let onReconnect: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("\(account.harnessName) [\(account.label)]")
                    .font(AkortTypography.sectionTitle)
                    .foregroundStyle(AkortColor.ink)
                Spacer()
                Text(account.status.displayName)
                    .font(AkortTypography.badge)
                    .foregroundStyle(account.status == .active ? AkortColor.stateRunning : AkortColor.reconnect)
            }

            Text("\(account.activePins) pins · gen \(account.pinGeneration) · \(account.headroomSummary)")
                .font(AkortTypography.metadata)
                .foregroundStyle(AkortColor.body)

            Text("\(account.resetFiveHour) · \(account.resetWeekly) · \(account.sampleAge)")
                .font(AkortTypography.metadata)
                .foregroundStyle(AkortColor.muted)

            if let slots = account.localSlotsSummary {
                Text(slots)
                    .font(AkortTypography.badge)
                    .foregroundStyle(AkortColor.accent)
            }

            if let rollover = account.rolloverNote {
                Text(rollover)
                    .font(AkortTypography.badge)
                    .foregroundStyle(AkortColor.reconnect)
            }

            HStack(spacing: 8) {
                if account.status == .active {
                    Button("accounts.drain", action: onDrain)
                        .font(AkortTypography.badge)
                        .foregroundStyle(AkortColor.ink)
                        .padding(.horizontal, 10)
                        .frame(minHeight: AkortMetrics.minHitTarget)
                        .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .accessibilityIdentifier("account.drain.\(account.id)")

                    Button("accounts.disconnect", action: onDisconnect)
                        .font(AkortTypography.badge)
                        .foregroundStyle(AkortColor.danger)
                        .padding(.horizontal, 10)
                        .frame(minHeight: AkortMetrics.minHitTarget)
                        .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .accessibilityIdentifier("account.disconnect.\(account.id)")

                    if account.activePins > 0 {
                        Button("accounts.force_migrate", action: onRequestForceMigrate)
                            .font(AkortTypography.badge)
                            .foregroundStyle(AkortColor.danger)
                            .padding(.horizontal, 10)
                            .frame(minHeight: AkortMetrics.minHitTarget)
                            .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .accessibilityIdentifier("account.force_migrate.\(account.id)")
                    }
                } else {
                    Button("accounts.reconnect", action: onReconnect)
                        .font(AkortTypography.badge)
                        .foregroundStyle(AkortColor.ink)
                        .padding(.horizontal, 12)
                        .frame(minHeight: AkortMetrics.minHitTarget)
                        .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
            }
        }
        .padding(14)
        .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                .stroke(AkortColor.cardEdge, lineWidth: 1)
        )
        .accessibilityIdentifier("account.card.\(account.id)")
    }
}

private struct FallbackPolicyEditorSection: View {
    let policy: FallbackPolicy
    let onUpdate: (FallbackPolicy) -> Void
    let onCancel: () -> Void
    let onSave: (FallbackPolicy) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("accounts.fallback_chain")
                    .font(AkortTypography.sectionTitle)
                    .foregroundStyle(AkortColor.ink)
                Spacer()
                Text("\(policy.scopeLabel) · rev \(policy.revision)")
                    .font(AkortTypography.metadata)
                    .foregroundStyle(AkortColor.muted)
            }

            ForEach(Array(policy.entries.enumerated()), id: \.element.id) { idx, entry in
                HStack(spacing: 8) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("\(idx + 1). \(entry.harnessDisplay) · \(entry.model)")
                            .font(AkortTypography.sectionTitle)
                            .foregroundStyle(AkortColor.ink)
                        Text("[\(entry.poolLabel)] · effort \(entry.effort)")
                            .font(AkortTypography.metadata)
                            .foregroundStyle(AkortColor.muted)
                    }
                    Spacer()
                    Button {
                        guard idx > 0 else { return }
                        var next = policy
                        next.entries.swapAt(idx, idx - 1)
                        onUpdate(next)
                    } label: {
                        Image(systemName: "arrow.up")
                            .frame(minWidth: AkortMetrics.minHitTarget, minHeight: AkortMetrics.minHitTarget)
                    }
                    .disabled(idx == 0)

                    Button {
                        guard idx + 1 < policy.entries.count else { return }
                        var next = policy
                        next.entries.swapAt(idx, idx + 1)
                        onUpdate(next)
                    } label: {
                        Image(systemName: "arrow.down")
                            .frame(minWidth: AkortMetrics.minHitTarget, minHeight: AkortMetrics.minHitTarget)
                    }
                    .disabled(idx + 1 >= policy.entries.count)
                }
                .padding(10)
                .background(AkortColor.raised, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }

            Text("accounts.failback_policy")
                .font(AkortTypography.sectionTitle)
                .foregroundStyle(AkortColor.ink)

            ForEach(FailbackPolicy.allCases) { option in
                Button {
                    var next = policy
                    next.failbackPolicy = option
                    onUpdate(next)
                } label: {
                    HStack {
                        Image(systemName: policy.failbackPolicy == option ? "largecircle.fill.circle" : "circle")
                            .foregroundStyle(policy.failbackPolicy == option ? AkortColor.primary : AkortColor.muted)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(option.title)
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.ink)
                            Text(option.subtitle)
                                .font(AkortTypography.metadata)
                                .foregroundStyle(AkortColor.muted)
                        }
                        Spacer()
                    }
                    .padding(10)
                    .frame(minHeight: AkortMetrics.minHitTarget)
                    .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("failback.option.\(option.rawValue)")
            }

            HStack(spacing: 10) {
                Button("common.cancel", action: onCancel)
                    .font(AkortTypography.sectionTitle)
                    .foregroundStyle(AkortColor.ink)
                    .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                    .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .accessibilityIdentifier("fallback.cancel.button")

                Button("common.save") {
                    onSave(policy)
                }
                .font(AkortTypography.sectionTitle)
                .foregroundStyle(AkortColor.onPrimary)
                .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                .background(AkortColor.primary, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .accessibilityIdentifier("fallback.save.button")
            }
        }
        .padding(14)
        .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                .stroke(AkortColor.cardEdge, lineWidth: 1)
        )
    }
}
