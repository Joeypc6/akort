import SwiftUI

public struct SettingsView: View {
    @Bindable public var store: AkortMobileStore

    @State private var searchQuery: String = ""
    @State private var pairingCode: String = ""
    @State private var isPairingSheetPresented: Bool = false

    public init(store: AkortMobileStore) {
        self.store = store
    }

    public var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                NavigationLink {
                    AccountsView(store: store)
                } label: {
                    HStack {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("settings.routing_accounts")
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.ink)
                            Text("settings.routing_accounts_subtitle")
                                .font(AkortTypography.metadata)
                                .foregroundStyle(AkortColor.muted)
                        }
                        Spacer()
                        Image(systemName: "chevron.right")
                            .foregroundStyle(AkortColor.muted)
                    }
                    .padding(14)
                    .frame(minHeight: AkortMetrics.minHitTarget)
                    .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                            .stroke(AkortColor.cardEdge, lineWidth: 1)
                    )
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("settings.routing_accounts.link")

                HStack {
                    Text("settings.environments")
                        .font(AkortTypography.sectionTitle)
                        .foregroundStyle(AkortColor.ink)
                    Spacer()
                    Button {
                        isPairingSheetPresented = true
                    } label: {
                        Text("settings.pair_machine")
                            .font(AkortTypography.badge)
                            .foregroundStyle(AkortColor.onPrimary)
                            .padding(.horizontal, 12)
                            .frame(minHeight: AkortMetrics.minHitTarget)
                            .background(AkortColor.primary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    }
                    .accessibilityIdentifier("settings.pair_machine.button")
                }

                ForEach(store.machines) { machine in
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text(machine.name)
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.ink)
                            Text(machine.transport.rawValue)
                                .font(AkortTypography.badge)
                                .foregroundStyle(AkortColor.accent)
                            Spacer()
                            Text("\(machine.latencyMs)ms")
                                .font(AkortTypography.metadata)
                                .foregroundStyle(AkortColor.muted)
                        }

                        Text("\(machine.loadSummary) · \(machine.activeRoots) roots · last ok \(machine.lastContact)")
                            .font(AkortTypography.metadata)
                            .foregroundStyle(AkortColor.muted)

                        HStack {
                            Text("Stale after \(machine.staleInterval)")
                                .font(AkortTypography.badge)
                                .foregroundStyle(AkortColor.tertiary)
                            Spacer()
                            Button("settings.revoke_device") {
                            }
                            .font(AkortTypography.badge)
                            .foregroundStyle(AkortColor.danger)
                            .frame(minHeight: AkortMetrics.minHitTarget)
                        }
                    }
                    .padding(14)
                    .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                            .stroke(machine.isCurrent ? AkortColor.focus : AkortColor.cardEdge, lineWidth: 1)
                    )
                    .accessibilityIdentifier("settings.machine.\(machine.id)")
                }

                Text("settings.capability_matrix")
                    .font(AkortTypography.sectionTitle)
                    .foregroundStyle(AkortColor.ink)

                ForEach(store.capabilities) { row in
                    VStack(alignment: .leading, spacing: 8) {
                        HStack {
                            Text(row.name)
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(AkortColor.ink)
                            Spacer()
                            Text(row.statusLabel)
                                .font(AkortTypography.badge)
                                .foregroundStyle(AkortColor.muted)
                        }

                        ForEach(Array(zip(HarnessCapabilityRow.orderedColumns, row.fields)), id: \.0) { col, support in
                            HStack {
                                Text(col)
                                    .font(AkortTypography.metadata)
                                    .foregroundStyle(AkortColor.muted)
                                Spacer()
                                Text("\(support.glyph) \(support.accessibleLabel)")
                                    .font(AkortTypography.metadata)
                                    .foregroundStyle(AkortColor.body)
                            }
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
            .padding(.horizontal, AkortMetrics.sideGutter)
            .padding(.vertical, 12)
        }
        .background(AkortColor.bg)
        .navigationTitle("tab.settings")
        .sheet(isPresented: $isPairingSheetPresented) {
            VStack(alignment: .leading, spacing: 14) {
                Text("settings.pair_manual_title")
                    .font(AkortTypography.navTitle)
                    .foregroundStyle(AkortColor.ink)
                Text("settings.pair_manual_hint")
                    .font(AkortTypography.body)
                    .foregroundStyle(AkortColor.muted)
                TextField("XXXX-XXXX", text: $pairingCode)
                    .font(AkortTypography.mono)
                    .foregroundStyle(AkortColor.ink)
                    .padding(12)
                    .background(AkortColor.composer, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .stroke(AkortColor.inputEdge, lineWidth: 1)
                    )
                HStack(spacing: 10) {
                    Button("common.cancel") {
                        pairingCode = ""
                        isPairingSheetPresented = false
                    }
                    .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                    .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .foregroundStyle(AkortColor.ink)

                    Button("settings.pair_confirm") {
                        isPairingSheetPresented = false
                    }
                    .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                    .background(AkortColor.primary, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .foregroundStyle(AkortColor.onPrimary)
                }
                Spacer()
            }
            .padding(AkortMetrics.sideGutter)
            .background(AkortColor.palette)
            .presentationDetents([.medium])
        }
    }
}
