import SwiftUI

public enum AkortColor {
    // 7-level OLED elevation ladder (opaque sRGB at rest)
    public static let bg = Color(hex: 0x000000)
    public static let nav = Color(hex: 0x0A0A0B)
    public static let panel = Color(hex: 0x121214)
    public static let composer = Color(hex: 0x121214)
    public static let raised = Color(hex: 0x18181B)
    public static let tray = Color(hex: 0x1C1D21)
    public static let menu = Color(hex: 0x1F2024)
    public static let palette = Color(hex: 0x232428)

    // Boundaries
    public static let hairline = Color(hex: 0x19191A)
    public static let line = Color(hex: 0x262629)
    public static let cardEdge = Color(hex: 0x2A2A2C)
    public static let hoverEdge = Color(hex: 0x3D3D3F)
    public static let inputEdge = Color(hex: 0x666770)

    // Graph and overlays
    public static let edgeIdle = Color(hex: 0x747682)
    public static let path = Color(hex: 0x7A7B8A)
    public static let lip = Color(hex: 0x36373B)
    public static let highlight = Color(hex: 0x303136)
    public static let paletteScrim = Color.black.opacity(0.64)

    // Type
    public static let ink = Color(hex: 0xF4F4F5)
    public static let body = Color(hex: 0xD4D4DC)
    public static let muted = Color(hex: 0xA1A1AA)
    public static let tertiary = Color(hex: 0x8E8E98)
    public static let disabled = Color(hex: 0x71717A)

    // Actions (at most one filled primary CTA per screen)
    public static let primary = Color(hex: 0x3064E8)
    public static let onPrimary = Color(hex: 0xFFFFFF)
    public static let accent = Color(hex: 0xAD8DFD)
    public static let focus = Color(hex: 0xA689F1)
    public static let tint = Color(hex: 0x222F4A)
    public static let danger = Color(hex: 0xF89CA8)

    // Identity and recovery (brand belongs exclusively to the Pin Block square pin)
    public static let brandPin = Color(hex: 0xE5A93B)
    public static let reconnect = Color(hex: 0xF0A85B)
    public static let warn = Color(hex: 0x271F13)

    // 7 exact agent states
    public static let stateRunning = Color(hex: 0x72E0B0)
    public static let stateWaiting = Color(hex: 0x93BBFF)
    public static let stateNeedsYou = Color(hex: 0xFFCA6A)
    public static let stateQueued = Color(hex: 0xC3ACFF)
    public static let stateDone = Color(hex: 0xA9BBCF)
    public static let stateFailed = Color(hex: 0xFF9292)
    public static let stateStopped = Color(hex: 0xBCC3CC)
}

public enum AkortMetrics {
    public static let referenceWidth: CGFloat = 390
    public static let referenceHeight: CGFloat = 844
    public static let sideGutter: CGFloat = 16
    public static let contentWidth: CGFloat = 358

    public static let minHitTarget: CGFloat = 44
    public static let topBarHeight: CGFloat = 88
    public static let navContentHeight: CGFloat = 44
    public static let tabBarHeight: CGFloat = 83
    public static let tabBarContentHeight: CGFloat = 49
    public static let homeIndicatorHeight: CGFloat = 34

    public static let missionRowHeight: CGFloat = 64
    public static let treeRowHeight: CGFloat = 56
    public static let treeIndentPerLevel: CGFloat = 16
    public static let treeMaxVisibleDepth: Int = 4
    public static let treeSheetHeight: CGFloat = 157

    public static let composerWidth: CGFloat = 358
    public static let composerHeight: CGFloat = 106
    public static let composerReferenceY: CGFloat = 712

    public static let segmentedFilterHeight: CGFloat = 44
    public static let groupedPanelRadius: CGFloat = 12
    public static let composerRadius: CGFloat = 20
    public static let bottomSheetRadius: CGFloat = 16

    public static let focusRingWidth: CGFloat = 2
    public static let focusRingOffset: CGFloat = 2
}

public enum AkortTypography {
    public static let largeTitle = Font.system(size: 34, weight: .bold)
    public static let navTitle = Font.system(size: 17, weight: .semibold)
    public static let sectionTitle = Font.system(size: 15, weight: .semibold)
    public static let body = Font.system(size: 15, weight: .regular)
    public static let editable = Font.system(size: 16, weight: .regular)
    public static let metadata = Font.system(size: 13, weight: .regular).monospacedDigit()
    public static let badge = Font.system(size: 12, weight: .medium).monospacedDigit()
    public static let mono = Font.system(size: 13, weight: .regular, design: .monospaced)
}

public enum AgentState: String, CaseIterable, Codable, Sendable, Identifiable {
    case running
    case waiting
    case needsYou
    case queued
    case done
    case failed
    case stopped

    public var id: String { rawValue }

    public var labelKey: LocalizedStringKey {
        switch self {
        case .running: "state.running"
        case .waiting: "state.waiting"
        case .needsYou: "state.needs_you"
        case .queued: "state.queued"
        case .done: "state.done"
        case .failed: "state.failed"
        case .stopped: "state.stopped"
        }
    }

    public var accessibleName: String {
        switch self {
        case .running: "Running"
        case .waiting: "Waiting"
        case .needsYou: "Needs you"
        case .queued: "Queued"
        case .done: "Done"
        case .failed: "Failed"
        case .stopped: "Stopped"
        }
    }

    public var symbolName: String {
        switch self {
        case .running: "rays"
        case .waiting: "arrow.triangle.branch"
        case .needsYou: "diamond.fill"
        case .queued: "pause.fill"
        case .done: "checkmark.circle.fill"
        case .failed: "xmark.circle.fill"
        case .stopped: "stop.fill"
        }
    }

    public var color: Color {
        switch self {
        case .running: AkortColor.stateRunning
        case .waiting: AkortColor.stateWaiting
        case .needsYou: AkortColor.stateNeedsYou
        case .queued: AkortColor.stateQueued
        case .done: AkortColor.stateDone
        case .failed: AkortColor.stateFailed
        case .stopped: AkortColor.stateStopped
        }
    }

    public var supportsReconnectingOverlay: Bool {
        switch self {
        case .running, .waiting, .queued: true
        case .needsYou, .done, .failed, .stopped: false
        }
    }
}

public struct ReconnectingOverlay: Equatable, Codable, Sendable {
    public let attempt: UInt32
    public let probeFailingSecondsAgo: UInt64?

    public init(attempt: UInt32, probeFailingSecondsAgo: UInt64? = nil) {
        self.attempt = attempt
        self.probeFailingSecondsAgo = probeFailingSecondsAgo
    }

    public var label: String {
        if let ago = probeFailingSecondsAgo {
            return "Reconnecting · attempt \(attempt) · Probe failing · last ok \(ago)s ago"
        }
        return "Reconnecting · attempt \(attempt)"
    }
}

public struct AgentStateBadge: View {
    public let state: AgentState
    public let overlay: ReconnectingOverlay?

    public init(state: AgentState, overlay: ReconnectingOverlay? = nil) {
        self.state = state
        self.overlay = overlay
    }

    public var body: some View {
        HStack(spacing: 6) {
            HStack(spacing: 4) {
                Image(systemName: state.symbolName)
                    .font(.system(size: 12, weight: .semibold))
                Text(state.labelKey)
                    .font(AkortTypography.badge)
            }
            .foregroundStyle(state.color)
            .accessibilityLabel(state.accessibleName)

            if let overlay, state.supportsReconnectingOverlay {
                HStack(spacing: 4) {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11, weight: .semibold))
                    Text("Reconnecting · attempt \(overlay.attempt)")
                        .font(AkortTypography.badge)
                }
                .foregroundStyle(AkortColor.reconnect)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(AkortColor.warn, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .accessibilityLabel(overlay.label)
            }
        }
    }
}

public struct PinBlockMark: View {
    public let size: CGFloat

    public init(size: CGFloat = 24) {
        self.size = size
    }

    public var body: some View {
        Canvas { context, canvasSize in
            let scale = min(canvasSize.width, canvasSize.height) / 64.0
            var upper = Path()
            upper.move(to: CGPoint(x: 32 * scale, y: 8 * scale))
            upper.addLine(to: CGPoint(x: 56 * scale, y: 8 * scale))
            upper.addLine(to: CGPoint(x: 56 * scale, y: 32 * scale))
            upper.addLine(to: CGPoint(x: 44 * scale, y: 32 * scale))
            upper.addLine(to: CGPoint(x: 44 * scale, y: 20 * scale))
            upper.addLine(to: CGPoint(x: 20 * scale, y: 20 * scale))
            upper.addLine(to: CGPoint(x: 20 * scale, y: 24 * scale))
            upper.addLine(to: CGPoint(x: 9.373 * scale, y: 24 * scale))
            upper.addArc(
                center: CGPoint(x: 32 * scale, y: 32 * scale),
                radius: 24 * scale,
                startAngle: .degrees(199.471),
                endAngle: .degrees(270),
                clockwise: false
            )
            upper.closeSubpath()

            var lower = Path()
            lower.move(to: CGPoint(x: 32 * scale, y: 56 * scale))
            lower.addLine(to: CGPoint(x: 8 * scale, y: 56 * scale))
            lower.addLine(to: CGPoint(x: 8 * scale, y: 32 * scale))
            lower.addLine(to: CGPoint(x: 20 * scale, y: 32 * scale))
            lower.addLine(to: CGPoint(x: 20 * scale, y: 44 * scale))
            lower.addLine(to: CGPoint(x: 44 * scale, y: 44 * scale))
            lower.addLine(to: CGPoint(x: 44 * scale, y: 40 * scale))
            lower.addLine(to: CGPoint(x: 54.627 * scale, y: 40 * scale))
            lower.addArc(
                center: CGPoint(x: 32 * scale, y: 32 * scale),
                radius: 24 * scale,
                startAngle: .degrees(19.471),
                endAngle: .degrees(90),
                clockwise: false
            )
            lower.closeSubpath()

            let pin = Path(CGRect(x: 28 * scale, y: 28 * scale, width: 8 * scale, height: 8 * scale))

            context.fill(upper, with: .color(AkortColor.ink))
            context.fill(lower, with: .color(AkortColor.ink))
            context.fill(pin, with: .color(AkortColor.brandPin))
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

public extension Color {
    init(hex: UInt32, alpha: Double = 1.0) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: alpha)
    }
}
