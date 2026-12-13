import SwiftUI

public enum RootDestination: String, Hashable, CaseIterable {
    case missions
    case tree
    case needsYou
    case settings
}

@main
public struct AkortApp: App {
    @State private var store: AkortMobileStore
    @State private var selectedTab: RootDestination = .missions

    public init() {
        let mode: BackendMode
        if ProcessInfo.processInfo.environment["AKORT_BACKEND_MODE"] == "grpc",
           let endpoint = ProcessInfo.processInfo.environment["AKORT_GRPC_ENDPOINT"],
           !endpoint.isEmpty {
            mode = .grpc(endpoint: endpoint)
        } else {
            mode = .shadow
        }
        _store = State(initialValue: AkortMobileStore(client: ShadowAkortMobileClient(mode: mode)))
    }

    public var body: some Scene {
        WindowGroup {
            AkortRootShell(store: store, selectedTab: $selectedTab)
                .preferredColorScheme(.dark)
                .task {
                    await store.bootstrap()
                }
        }
    }
}

public struct AkortRootShell: View {
    @Bindable public var store: AkortMobileStore
    @Binding public var selectedTab: RootDestination

    public init(store: AkortMobileStore, selectedTab: Binding<RootDestination>) {
        self.store = store
        self._selectedTab = selectedTab
    }

    public var body: some View {
        TabView(selection: $selectedTab) {
            NavigationStack {
                MissionsView(store: store, onOpenNeedsYou: { selectedTab = .needsYou })
            }
            .tabItem {
                Label("tab.missions", systemImage: "square.stack.3d.up")
            }
            .tag(RootDestination.missions)

            NavigationStack {
                TreeOutlineView(store: store)
            }
            .tabItem {
                Label("tab.tree", systemImage: "point.3.connected.trianglepath.dotted")
            }
            .tag(RootDestination.tree)

            NavigationStack {
                InboxView(store: store)
            }
            .tabItem {
                Label("tab.needs_you", systemImage: "diamond")
            }
            .badge(store.needsYouItems.filter { $0.desktopOutcome == nil }.count)
            .tag(RootDestination.needsYou)

            NavigationStack {
                SettingsView(store: store)
            }
            .tabItem {
                Label("tab.settings", systemImage: "slider.horizontal.3")
            }
            .tag(RootDestination.settings)
        }
        .tint(AkortColor.primary)
        .background(AkortColor.bg)
    }
}
