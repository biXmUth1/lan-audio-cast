import SwiftUI
import UIKit

/// 1. TOGGLE SQUASH
struct SquashToggle: View {
    @Binding var isOn: Bool
    @State private var isPressed = false

    var body: some View {
        ZStack(alignment: isOn ? .trailing : .leading) {
            Capsule()
                .fill(isOn ? ObsidianColors.signal : ObsidianColors.well)
                .overlay(
                    Capsule().stroke(isOn ? ObsidianColors.signal : ObsidianColors.hairlineStrong, lineWidth: 1)
                )
            Circle()
                .fill(isOn ? ObsidianColors.chassis : ObsidianColors.ink)
                .frame(width: 22, height: 22)
                .scaleEffect(x: isPressed ? 1.24 : 1.0, y: isPressed ? 0.85 : 1.0)
                .padding(3)
        }
        .frame(width: 50, height: 28)
        .animation(.spring(response: 0.28, dampingFraction: 0.62), value: isOn)
        .animation(.spring(response: 0.18, dampingFraction: 0.55), value: isPressed)
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { _ in isPressed = true }
                .onEnded { _ in
                    isPressed = false
                    UIImpactFeedbackGenerator(style: .light).impactOccurred()
                    isOn.toggle()
                }
        )
    }
}

/// 2. TAP PILL GLIDE
struct GlidingPillControl: View {
    let options: [(title: String, subtitle: String)]
    let selectedIndex: Int
    var disabledIndices: Set<Int> = []
    let onSelect: (Int) -> Void

    @Namespace private var pillNS

    var body: some View {
        HStack(spacing: 4) {
            ForEach(0..<options.count, id: \.self) { idx in
                let selected = idx == selectedIndex
                let disabled = disabledIndices.contains(idx)
                Button {
                    guard !disabled, !selected else { return }
                    UIImpactFeedbackGenerator(style: .light).impactOccurred()
                    withAnimation(.spring(response: 0.30, dampingFraction: 0.72)) {
                        onSelect(idx)
                    }
                } label: {
                    VStack(spacing: 2) {
                        Text(options[idx].title)
                            .font(.system(size: 13, weight: .semibold))
                        Text(options[idx].subtitle)
                            .font(.system(size: 10, weight: .medium))
                            .opacity(selected ? 0.72 : 0.62)
                    }
                    .foregroundColor(disabled ? ObsidianColors.inkMuted.opacity(0.4) : (selected ? ObsidianColors.chassis : ObsidianColors.ink))
                    .frame(maxWidth: .infinity)
                    .frame(height: 48)
                    .background {
                        if selected {
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .fill(ObsidianColors.ink)
                                .matchedGeometryEffect(id: "activePill", in: pillNS)
                        }
                    }
                }
                .buttonStyle(.plain)
                .disabled(disabled)
            }
        }
        .padding(4)
        .background(ObsidianColors.well, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .stroke(ObsidianColors.hairline, lineWidth: 1)
        )
    }
}

/// 3. LIQUID SYNC LOCK ORB + BUTTON-TO-PROGRESS ACTUATOR
struct LiquidSyncHeroControl: View {
    let phase: PlaybackPhase
    let lockSamples: Int
    let audioRms: Float
    let syncErrorMs: Float?
    let onToggle: () -> Void

    private var isActive: Bool { phase != .idle && phase != .error }

    private var accent: Color {
        switch phase {
        case .live: return ObsidianColors.signal
        case .connecting, .lockingClock, .buffering, .reconnecting: return ObsidianColors.tungsten
        default: return ObsidianColors.ink
        }
    }

    private var lockProgress: CGFloat {
        switch phase {
        case .live: return 1.0
        case .buffering: return 0.88
        case .lockingClock: return CGFloat(min(max(lockSamples, 1), 12)) / 12.0 * 0.82
        case .connecting, .reconnecting: return 0.25
        default: return 0.0
        }
    }

    var body: some View {
        ZStack {
            TimelineView(.animation(minimumInterval: 1.0 / 60.0)) { timeline in
                let t = timeline.date.timeIntervalSinceReferenceDate * 1.8
                Canvas { ctx, size in
                    let cx = size.width / 2
                    let cy = size.height / 2
                    let baseR = min(size.width, size.height) * 0.37

                    ctx.stroke(
                        Path(ellipseIn: CGRect(x: cx - baseR - 20, y: cy - baseR - 20, width: (baseR + 20) * 2, height: (baseR + 20) * 2)),
                        with: .color(ObsidianColors.hairline),
                        lineWidth: 1.2
                    )

                    let rms = CGFloat(phase == .live ? audioRms : 0)
                    let layers = isActive ? 2 : 1
                    for layer in 0..<layers {
                        let amp: CGFloat = phase == .live ? (3 + rms * 20) * (layer == 0 ? 1 : 0.65) : (isActive ? 6 : 2)
                        let rBase = baseR + (layer == 0 ? 7 : 15) + rms * 8
                        var path = Path()
                        let steps = 72
                        for i in 0...steps {
                            let theta = Double(i) / Double(steps) * .pi * 2
                            let sign: Double = layer == 0 ? 1 : -1.3
                            let wobble = CGFloat(sin(theta * 3 + t * sign)) * amp + CGFloat(cos(theta * 2 - t)) * (amp * 0.35)
                            let r = rBase + wobble
                            let pt = CGPoint(x: cx + CGFloat(cos(theta)) * r, y: cy + CGFloat(sin(theta)) * r)
                            if i == 0 { path.move(to: pt) } else { path.addLine(to: pt) }
                        }
                        path.closeSubpath()
                        ctx.stroke(path, with: .color(accent.opacity(layer == 0 ? (isActive ? 0.55 : 0.14) : 0.24)), lineWidth: layer == 0 ? 3.2 : 1.8)
                    }

                    if lockProgress > 0.01 {
                        var arc = Path()
                        arc.addArc(
                            center: CGPoint(x: cx, y: cy),
                            radius: baseR + 20,
                            startAngle: .degrees(-90),
                            endAngle: .degrees(-90 + 360 * Double(lockProgress)),
                            clockwise: false
                        )
                        ctx.stroke(arc, with: .color(accent), style: StrokeStyle(lineWidth: 4, lineCap: .round))
                    }
                }
            }

            Button {
                UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                onToggle()
            } label: {
                HStack(spacing: 8) {
                    switch phase {
                    case .idle, .error:
                        Image(systemName: "play.fill").font(.system(size: 15, weight: .bold))
                        Text("Listen").font(.system(size: 16, weight: .bold))
                    case .live:
                        Image(systemName: "stop.fill").font(.system(size: 14, weight: .bold)).foregroundColor(ObsidianColors.signal)
                        Text("Stop").font(.system(size: 15, weight: .bold))
                    case .lockingClock:
                        Text("Lock \(min(lockSamples, 12))/12").font(.system(size: 14, weight: .semibold)).foregroundColor(ObsidianColors.tungsten)
                    case .buffering:
                        Text("Buffering").font(.system(size: 14, weight: .semibold)).foregroundColor(ObsidianColors.tungsten)
                    case .reconnecting:
                        Text("Retrying").font(.system(size: 14, weight: .semibold)).foregroundColor(ObsidianColors.tungsten)
                    case .connecting:
                        Text("Linking").font(.system(size: 14, weight: .semibold)).foregroundColor(ObsidianColors.tungsten)
                    }
                }
                .foregroundColor(isActive ? ObsidianColors.ink : ObsidianColors.chassis)
                .frame(width: phase == .live ? 136 : (isActive ? 148 : 164), height: 62)
                .background(isActive ? ObsidianColors.plateElevated : ObsidianColors.ink, in: Capsule())
                .overlay(Capsule().stroke(isActive ? accent : ObsidianColors.ink, lineWidth: 1.5))
                .animation(.spring(response: 0.32, dampingFraction: 0.68), value: phase)
            }
            .buttonStyle(.plain)
        }
        .frame(width: 244, height: 244)
    }
}

/// 4. HOLD TO CONFIRM
struct HoldToConfirmButton: View {
    let label: String
    var holdingLabel: String = "Hold…"
    let onConfirmed: () -> Void

    @State private var holding = false
    @State private var progress: CGFloat = 0
    @State private var timer: Timer?

    var body: some View {
        ZStack(alignment: .leading) {
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(ObsidianColors.control)
            GeometryReader { geo in
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(ObsidianColors.signal.opacity(0.35))
                    .frame(width: geo.size.width * progress)
            }
            Text(holding ? holdingLabel : label)
                .font(.system(size: 12, weight: .semibold))
                .foregroundColor(holding ? ObsidianColors.ink : ObsidianColors.inkSecondary)
                .frame(maxWidth: .infinity)
        }
        .frame(width: 132, height: 36)
        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .stroke(holding ? ObsidianColors.signal : ObsidianColors.hairlineStrong, lineWidth: 1)
        )
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { _ in
                    guard !holding else { return }
                    holding = true
                    UIImpactFeedbackGenerator(style: .light).impactOccurred()
                    let start = Date()
                    timer?.invalidate()
                    timer = Timer.scheduledTimer(withTimeInterval: 0.016, repeats: true) { t in
                        let frac = min(1.0, Date().timeIntervalSince(start) / 0.6)
                        progress = CGFloat(frac)
                        if frac >= 1.0 {
                            t.invalidate()
                            UIImpactFeedbackGenerator(style: .heavy).impactOccurred()
                            onConfirmed()
                            holding = false
                            progress = 0
                        }
                    }
                }
                .onEnded { _ in
                    timer?.invalidate()
                    holding = false
                    withAnimation(.spring(response: 0.25, dampingFraction: 0.72)) {
                        progress = 0
                    }
                }
        )
    }
}

/// 5. VELOCITY TILT FADER
struct VelocityTiltFader: View {
    @Binding var value: Double
    let range: ClosedRange<Double>
    var centerZero: Bool = false
    var accent: Color = ObsidianColors.signal

    @State private var tiltDeg: Double = 0
    @State private var lastX: CGFloat? = nil

    var body: some View {
        GeometryReader { geo in
            let span = max(0.001, range.upperBound - range.lowerBound)
            let frac = min(1, max(0, (value - range.lowerBound) / span))
            let thumbW: CGFloat = 22
            let usable = max(1, geo.size.width - thumbW)
            let thumbX = usable * CGFloat(frac)

            ZStack(alignment: .leading) {
                Capsule()
                    .fill(ObsidianColors.well)
                    .frame(height: 8)
                    .overlay(Capsule().stroke(ObsidianColors.hairline, lineWidth: 1))

                if centerZero {
                    let zeroFrac = (0 - range.lowerBound) / span
                    let startF = min(zeroFrac, frac)
                    let endF = max(zeroFrac, frac)
                    Capsule()
                        .fill(accent)
                        .frame(width: max(2, geo.size.width * CGFloat(endF - startF)), height: 8)
                        .offset(x: geo.size.width * CGFloat(startF))
                } else {
                    Capsule()
                        .fill(accent)
                        .frame(width: max(4, geo.size.width * CGFloat(frac)), height: 8)
                }

                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(ObsidianColors.ink)
                    .frame(width: thumbW, height: 28)
                    .overlay(
                        Rectangle()
                            .fill(ObsidianColors.chassis.opacity(0.7))
                            .frame(width: 2, height: 12)
                    )
                    .rotationEffect(.degrees(tiltDeg))
                    .offset(x: thumbX)
            }
            .frame(height: 40)
            .contentShape(Rectangle())
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { g in
                        let f = min(1, max(0, Double(g.location.x / max(1, geo.size.width))))
                        value = range.lowerBound + f * span
                        if let prev = lastX {
                            let dx = Double(g.location.x - prev)
                            tiltDeg = min(6, max(-6, dx * 0.45))
                        }
                        lastX = g.location.x
                    }
                    .onEnded { _ in
                        lastX = nil
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.55)) {
                            tiltDeg = 0
                        }
                    }
            )
        }
        .frame(height: 40)
    }
}
