import SwiftUI

public enum InboxFilter: String, CaseIterable, Identifiable {
    case all
    case blocking
    case other

    public var id: String { rawValue }

    public var labelKey: LocalizedStringKey {
        switch self {
        case .all: "inbox.filter.all"
        case .blocking: "inbox.filter.blocking"
        case .other: "inbox.filter.other"
        }
    }
}

public struct InboxView: View {
    @Bindable public var store: AkortMobileStore

    @State private var filter: InboxFilter = .all
    @State private var selectedOptionByRequest: [String: String] = [:]
    @State private var customReplyByRequest: [String: String] = [:]
    @State private var copiedNoticeRequestId: String?

    public init(store: AkortMobileStore) {
        self.store = store
    }

    private var filteredItems: [NeedsYouItem] {
        let sorted = store.needsYouItems.sorted { lhs, rhs in
            if lhs.isBlocking != rhs.isBlocking { return lhs.isBlocking && !rhs.isBlocking }
            return lhs.requestId < rhs.requestId
        }
        switch filter {
        case .all: return sorted
        case .blocking: return sorted.filter(\.isBlocking)
        case .other: return sorted.filter { !$0.isBlocking }
        }
    }

    public var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 8) {
                    ForEach(InboxFilter.allCases) { item in
                        Button {
                            filter = item
                        } label: {
                            Text(item.labelKey)
                                .font(AkortTypography.sectionTitle)
                                .foregroundStyle(filter == item ? AkortColor.ink : AkortColor.muted)
                                .frame(maxWidth: .infinity, minHeight: AkortMetrics.segmentedFilterHeight)
                                .background(
                                    filter == item ? AkortColor.raised : AkortColor.panel,
                                    in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                                )
                        }
                        .accessibilityIdentifier("inbox.filter.\(item.rawValue)")
                    }
                }

                ForEach(Array(filteredItems.enumerated()), id: \.element.id) { index, item in
                    DecisionCardView(
                        item: item,
                        isPrimaryCtaHost: index == 0 && item.desktopOutcome == nil,
                        selectedOptionId: Binding(
                            get: { selectedOptionByRequest[item.requestId] },
                            set: { selectedOptionByRequest[item.requestId] = $0 }
                        ),
                        customReply: Binding(
                            get: { customReplyByRequest[item.requestId] ?? "" },
                            set: { newValue in
                                customReplyByRequest[item.requestId] = newValue
                                if !newValue.isEmpty {
                                    selectedOptionByRequest[item.requestId] = nil
                                }
                            }
                        ),
                        copiedNotice: copiedNoticeRequestId == item.requestId,
                        onCopyUnsent: {
                            copiedNoticeRequestId = item.requestId
                        },
                        onSend: { answer in
                            store.submitNeedsYouAnswer(requestId: item.requestId, answer: answer)
                        }
                    )
                }
            }
            .padding(.horizontal, AkortMetrics.sideGutter)
            .padding(.vertical, 12)
        }
        .background(AkortColor.bg)
        .navigationTitle("tab.needs_you")
    }
}

private struct DecisionCardView: View {
    let item: NeedsYouItem
    let isPrimaryCtaHost: Bool
    @Binding var selectedOptionId: String?
    @Binding var customReply: String
    let copiedNotice: Bool
    let onCopyUnsent: () -> Void
    let onSend: (String) -> Void

    private var resolvedAnswer: String {
        let trimmed = customReply.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty { return trimmed }
        if let id = selectedOptionId,
           let match = item.options.first(where: { $0.id == id }) {
            return match.label
        }
        return ""
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                Text("\(item.project) · \(item.mission)")
                    .font(AkortTypography.badge)
                    .foregroundStyle(AkortColor.accent)
                Spacer()
                Text("\(item.machine) · \(item.ageLabel)")
                    .font(AkortTypography.metadata)
                    .foregroundStyle(AkortColor.tertiary)
            }

            Text(item.title)
                .font(AkortTypography.sectionTitle)
                .foregroundStyle(AkortColor.ink)

            Text(item.evidenceSummary)
                .font(AkortTypography.body)
                .foregroundStyle(AkortColor.body)

            if let outcome = item.desktopOutcome {
                VStack(alignment: .leading, spacing: 8) {
                    Text(outcome)
                        .font(AkortTypography.badge)
                        .foregroundStyle(AkortColor.stateDone)
                    Button(copiedNotice ? "inbox.copied" : "inbox.copy_unsent", action: onCopyUnsent)
                        .font(AkortTypography.sectionTitle)
                        .foregroundStyle(AkortColor.ink)
                        .padding(.horizontal, 12)
                        .frame(minHeight: AkortMetrics.minHitTarget)
                        .background(AkortColor.tray, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .accessibilityIdentifier("inbox.copy_unsent.\(item.requestId)")
                }
            } else {
                ForEach(item.options) { option in
                    let isSelected = selectedOptionId == option.id
                    Button {
                        selectedOptionId = option.id
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: isSelected ? "largecircle.fill.circle" : "circle")
                                .foregroundStyle(isSelected ? AkortColor.primary : AkortColor.muted)
                            Text(option.label)
                                .font(AkortTypography.body)
                                .foregroundStyle(AkortColor.ink)
                            Spacer()
                        }
                        .padding(.horizontal, 10)
                        .frame(minHeight: AkortMetrics.minHitTarget)
                        .background(
                            isSelected ? AkortColor.raised : AkortColor.bg,
                            in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                        )
                    }
                    .buttonStyle(.plain)
                }

                TextField("inbox.custom_placeholder", text: $customReply)
                    .font(AkortTypography.editable)
                    .foregroundStyle(AkortColor.ink)
                    .padding(.horizontal, 12)
                    .frame(minHeight: AkortMetrics.minHitTarget)
                    .background(AkortColor.composer, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .stroke(AkortColor.inputEdge, lineWidth: 1)
                    )
                    .accessibilityIdentifier("inbox.custom_input.\(item.requestId)")

                Button {
                    onSend(resolvedAnswer)
                } label: {
                    Text("inbox.send_answer")
                        .font(AkortTypography.sectionTitle)
                        .foregroundStyle(isPrimaryCtaHost ? AkortColor.onPrimary : AkortColor.ink)
                        .frame(maxWidth: .infinity, minHeight: AkortMetrics.minHitTarget)
                        .background(
                            isPrimaryCtaHost ? AkortColor.primary : AkortColor.tray,
                            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                        )
                }
                .disabled(resolvedAnswer.isEmpty)
                .accessibilityIdentifier("inbox.send.\(item.requestId)")
            }
        }
        .padding(14)
        .background(AkortColor.panel, in: RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: AkortMetrics.groupedPanelRadius, style: .continuous)
                .stroke(AkortColor.cardEdge, lineWidth: 1)
        )
        .accessibilityIdentifier("inbox.card.\(item.requestId)")
    }
}
