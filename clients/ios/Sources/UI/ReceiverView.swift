import SwiftUI

struct ReceiverView: View {
    @ObservedObject var vm: CastViewModel
    let onBack: () -> Void

    @State private var showInspector = false

    private var lockBadge: String {
        if vm.phase == .live && vm.mode == .syncedNative {
            if let err = vm.telemetry.syncErrorMs {
                let s = err >= 0 ? "+" : ""
                return String(format: "Locked %@%.1f ms", s, err)
            }
            return "Locked"
        }
        switch vm.phase {
        case .live: return "Live MP3"
        case .lockingClock: return "Locking \(min(vm.telemetry.lockSamples, 12))/12"
        case .reconnecting: return "Reconnecting"
        case .connecting, .buffering: return "Syncing"
        default: return "Standby"
        }
    }

    var body: some View {
        ZStack {
            ObsidianColors.chassis.ignoresSafeArea()

            ScrollView {
                VStack(spacing: 14) {
                    // Header bar
                    HStack {
                        Button(action: onBack) {
                            Image(systemName: "chevron.left")
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundColor(ObsidianColors.ink)
                                .frame(width: 36, height: 36)
                        }
                        Spacer()
                        Button { showInspector = true } label: {
                            HStack(spacing: 7) {
                                Circle()
                                    .fill(vm.phase == .live ? ObsidianColors.signal : ObsidianColors.inkMuted)
                                    .frame(width: 7, height: 7)
                                Text(lockBadge)
                                    .font(.system(size: 12, weight: .semibold, design: .monospaced))
                                    .foregroundColor(ObsidianColors.ink)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            .background(ObsidianColors.plate, in: Capsule())
                            .overlay(Capsule().stroke(ObsidianColors.hairlineStrong, lineWidth: 1))
                        }
                        Spacer()
                        Button { showInspector = true } label: {
                            Image(systemName: "info.circle")
                                .font(.system(size: 18))
                                .foregroundColor(ObsidianColors.inkSecondary)
                                .frame(width: 36, height: 36)
                        }
                    }

                    LiquidSyncHeroControl(
                        phase: vm.phase,
                        lockSamples: vm.telemetry.lockSamples,
                        audioRms: vm.telemetry.audioRms,
                        syncErrorMs: vm.telemetry.syncErrorMs,
                        onToggle: { vm.togglePlayback() }
                    )

                    Text(vm.selectedHost?.hostName ?? "No host selected")
                        .font(.system(size: 18, weight: .semibold))
                        .foregroundColor(ObsidianColors.ink)

                    Text(vm.statusMessage)
                        .font(.system(size: 13))
                        .foregroundColor(ObsidianColors.inkMuted)
                        .multilineTextAlignment(.center)

                    GlidingPillControl(
                        options: [
                            ("Synced native", "CoreAudio hardware lock"),
                            ("MP3 radio", "Unsynced fallback"),
                        ],
                        selectedIndex: vm.mode == .syncedNative ? 0 : 1,
                        disabledIndices: vm.telemetry.mp3Available ? [] : [1],
                        onSelect: { idx in
                            vm.setMode(idx == 0 ? .syncedNative : .mp3Fallback)
                        }
                    )
                    .padding(.top, 8)

                    if vm.mode == .syncedNative {
                        VStack(spacing: 10) {
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(vm.route.name)
                                        .font(.system(size: 14, weight: .semibold))
                                        .foregroundColor(ObsidianColors.ink)
                                    Text(String(format: "AVAudioSession outputLatency: %.0f ms", vm.telemetry.hwLatencyMs))
                                        .font(.system(size: 11))
                                        .foregroundColor(ObsidianColors.inkMuted)
                                }
                                Spacer()
                                let sign = vm.manualOffsetMs > 0 ? "+" : ""
                                Text("\(sign)\(vm.manualOffsetMs) ms")
                                    .font(.system(size: 12, weight: .semibold, design: .monospaced))
                                    .foregroundColor(vm.manualOffsetMs == 0 ? ObsidianColors.inkSecondary : ObsidianColors.signal)
                                if vm.manualOffsetMs != 0 {
                                    Button("Reset") { vm.setManualOffset(0) }
                                        .font(.system(size: 11, weight: .semibold))
                                        .foregroundColor(ObsidianColors.ink)
                                        .padding(.horizontal, 8)
                                        .padding(.vertical, 4)
                                        .background(ObsidianColors.control, in: RoundedRectangle(cornerRadius: 8))
                                }
                            }

                            VelocityTiltFader(
                                value: Binding(
                                    get: { Double(vm.manualOffsetMs) },
                                    set: { vm.setManualOffset(Int($0.rounded())) }
                                ),
                                range: -150...150,
                                centerZero: true
                            )

                            HStack {
                                Text("-150 ms earlier")
                                Spacer()
                                Text("Saved per device")
                                Spacer()
                                Text("+150 ms later")
                            }
                            .font(.system(size: 11))
                            .foregroundColor(ObsidianColors.inkMuted)
                        }
                        .padding(16)
                        .background(ObsidianColors.plate, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 16).stroke(ObsidianColors.hairline, lineWidth: 1))
                    }

                    // Volume plate
                    VStack(spacing: 10) {
                        HStack {
                            Text("Phone volume")
                                .font(.system(size: 14, weight: .medium))
                                .foregroundColor(ObsidianColors.ink)
                            Spacer()
                            Text(vm.muted ? "Muted" : "\(Int((vm.volume * 100).rounded()))%")
                                .font(.system(size: 13, weight: .semibold, design: .monospaced))
                                .foregroundColor(ObsidianColors.ink)
                            Button(vm.muted ? "Unmute" : "Mute") { vm.toggleMute() }
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundColor(vm.muted ? ObsidianColors.chassis : ObsidianColors.ink)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 5)
                                .background(vm.muted ? ObsidianColors.signal : ObsidianColors.control, in: RoundedRectangle(cornerRadius: 8))
                        }
                        VelocityTiltFader(
                            value: Binding(
                                get: { Double(vm.muted ? 0 : vm.volume) },
                                set: { vm.setVolume(Float($0)) }
                            ),
                            range: 0...1,
                            accent: ObsidianColors.ink
                        )
                    }
                    .padding(16)
                    .background(ObsidianColors.plate, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 16).stroke(ObsidianColors.hairline, lineWidth: 1))
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 12)
            }
        }
        .sheet(isPresented: $showInspector) {
            HardwareInspectorSheet(vm: vm)
                .presentationDetents([.medium])
        }
        .sheet(isPresented: Binding(
            get: { vm.pinPromptRequired },
            set: { if !$0 { vm.dismissPinPrompt() } }
        )) {
            PairingPinSheet(vm: vm)
                .presentationDetents([.height(320)])
        }
    }
}

private struct PairingPinSheet: View {
    @ObservedObject var vm: CastViewModel
    @State private var pinText = ""

    var body: some View {
        ZStack {
            ObsidianColors.plate.ignoresSafeArea()
            VStack(spacing: 14) {
                Text("Enter pairing PIN")
                    .font(.system(size: 18, weight: .semibold))
                    .foregroundColor(ObsidianColors.ink)
                Text("Enter the 6-digit PIN shown in LAN Audio Cast on your desktop.")
                    .font(.system(size: 13))
                    .foregroundColor(ObsidianColors.inkMuted)
                    .multilineTextAlignment(.center)

                TextField("000000", text: $pinText)
                    .keyboardType(.numberPad)
                    .multilineTextAlignment(.center)
                    .font(.system(size: 24, weight: .bold, design: .monospaced))
                    .foregroundColor(ObsidianColors.ink)
                    .padding(12)
                    .background(ObsidianColors.well, in: RoundedRectangle(cornerRadius: 12))
                    .overlay(RoundedRectangle(cornerRadius: 12).stroke(ObsidianColors.signal, lineWidth: 1.5))
                    .onChange(of: pinText) { val in
                        pinText = String(val.filter { $0.isNumber }.prefix(6))
                    }

                if let err = vm.pinErrorMessage, !err.isEmpty {
                    Text(err)
                        .font(.system(size: 12))
                        .foregroundColor(ObsidianColors.signal)
                        .multilineTextAlignment(.center)
                }

                HStack(spacing: 10) {
                    Button("Cancel") { vm.dismissPinPrompt() }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 12)
                        .background(ObsidianColors.control, in: Capsule())
                        .foregroundColor(ObsidianColors.inkSecondary)

                    Button(vm.pairingInProgress ? "Pairing…" : "Pair & Listen") {
                        vm.submitPairingPin(pinText)
                    }
                    .disabled(pinText.count != 6 || vm.pairingInProgress)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 12)
                    .background(ObsidianColors.signal, in: Capsule())
                    .foregroundColor(ObsidianColors.chassis)
                    .font(.system(size: 14, weight: .bold))
                }

                Text("Access control only — LAN audio traffic is not encrypted.")
                    .font(.system(size: 11))
                    .foregroundColor(ObsidianColors.inkMuted)
                    .multilineTextAlignment(.center)
            }
            .padding(20)
        }
    }
}

private struct HardwareInspectorSheet: View {
    @ObservedObject var vm: CastViewModel

    var body: some View {
        ZStack {
            ObsidianColors.plate.ignoresSafeArea()
            VStack(alignment: .leading, spacing: 16) {
                Text("Hardware latency inspector")
                    .font(.system(size: 18, weight: .semibold))
                    .foregroundColor(ObsidianColors.ink)

                HStack {
                    metric("Output latency", String(format: "%.1f ms", vm.telemetry.hwLatencyMs), highlight: true)
                    metric("Wi-Fi min RTT", vm.telemetry.minRttMs.map { String(format: "%.1f ms", $0) } ?? "--")
                }
                .padding(14)
                .background(ObsidianColors.well, in: RoundedRectangle(cornerRadius: 14))

                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Auto hardware latency compensation")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundColor(ObsidianColors.ink)
                        Text("Compensates AirPods, Bluetooth, and DAC outputLatency")
                            .font(.system(size: 11))
                            .foregroundColor(ObsidianColors.inkMuted)
                    }
                    Spacer()
                    SquashToggle(isOn: Binding(get: { vm.autoHwComp }, set: { vm.setAutoHwComp($0) }))
                }

                HStack {
                    Text("Clear saved device offsets")
                        .font(.system(size: 12))
                        .foregroundColor(ObsidianColors.inkMuted)
                    Spacer()
                    HoldToConfirmButton(label: "Hold to reset", holdingLabel: "Resetting…") {
                        vm.resetAllCalibrations()
                    }
                }
                Spacer()
            }
            .padding(20)
        }
    }

    private func metric(_ label: String, _ value: String, highlight: Bool = false) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(label).font(.system(size: 11)).foregroundColor(ObsidianColors.inkMuted)
            Text(value)
                .font(.system(size: 15, weight: .semibold, design: .monospaced))
                .foregroundColor(highlight ? ObsidianColors.signal : ObsidianColors.ink)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
