import SwiftUI

struct DiscoverView: View {
    @ObservedObject var vm: CastViewModel
    let onOpenHost: (HostEndpoint) -> Void

    @State private var searchExpanded = false
    @State private var manualQuery = ""
    @State private var errorMsg: String?

    var body: some View {
        ZStack {
            ObsidianColors.chassis.ignoresSafeArea()

            VStack(alignment: .leading, spacing: 18) {
                // Header + Search Expand Bar
                HStack {
                    if !searchExpanded {
                        HStack(spacing: 10) {
                            Circle()
                                .fill(vm.discovery.hosts.contains(where: \.live) ? ObsidianColors.signal : ObsidianColors.inkMuted)
                                .frame(width: 10, height: 10)
                            Text("LAN Audio Cast")
                                .font(.system(size: 20, weight: .semibold))
                                .foregroundColor(ObsidianColors.ink)
                        }
                        Spacer()
                    }

                    HStack(spacing: 8) {
                        Button {
                            withAnimation(.spring(response: 0.30, dampingFraction: 0.78)) {
                                searchExpanded.toggle()
                                if !searchExpanded { errorMsg = nil }
                            }
                        } label: {
                            Image(systemName: searchExpanded ? "xmark" : "dot.radiowaves.left.and.right")
                                .foregroundColor(searchExpanded ? ObsidianColors.signal : ObsidianColors.ink)
                                .frame(width: 28, height: 28)
                        }

                        if searchExpanded {
                            TextField("192.168.1.x:8080", text: $manualQuery)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .font(.system(size: 13, weight: .medium))
                                .foregroundColor(ObsidianColors.ink)
                                .onSubmit(submitManual)
                            Button("Connect", action: submitManual)
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundColor(ObsidianColors.signal)
                        } else {
                            Text("IP")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundColor(ObsidianColors.inkSecondary)
                                .padding(.trailing, 8)
                                .onTapGesture {
                                    withAnimation(.spring(response: 0.30, dampingFraction: 0.78)) {
                                        searchExpanded = true
                                    }
                                }
                        }
                    }
                    .padding(.horizontal, 10)
                    .frame(height: 42)
                    .background(ObsidianColors.plate, in: Capsule())
                    .overlay(Capsule().stroke(searchExpanded ? ObsidianColors.signal : ObsidianColors.hairlineStrong, lineWidth: 1))
                }

                if let errorMsg {
                    Text(errorMsg)
                        .font(.system(size: 12))
                        .foregroundColor(ObsidianColors.signal)
                }

                HStack {
                    Text("Nearby on Wi-Fi")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundColor(ObsidianColors.inkSecondary)
                    Spacer()
                    Button { vm.discovery.sendProbe() } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 14, weight: .medium))
                            .foregroundColor(ObsidianColors.inkMuted)
                    }
                }

                ScrollView {
                    LazyVStack(spacing: 10) {
                        if vm.discovery.hosts.isEmpty {
                            VStack(alignment: .leading, spacing: 6) {
                                Text("Listening for your laptop on Wi-Fi")
                                    .font(.system(size: 15, weight: .semibold))
                                    .foregroundColor(ObsidianColors.ink)
                                Text("Open LAN Audio Cast on Windows on the same Wi-Fi router, or tap IP above to connect directly.")
                                    .font(.system(size: 13))
                                    .foregroundColor(ObsidianColors.inkMuted)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(18)
                            .background(ObsidianColors.plate, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 16).stroke(ObsidianColors.hairline, lineWidth: 1))
                        } else {
                            ForEach(vm.discovery.hosts) { host in
                                hostCard(host, forgettable: false)
                            }
                        }

                        let discoveredIds = Set(vm.discovery.hosts.map(\.id))
                        let recents = vm.recentHosts.filter { !discoveredIds.contains($0.id) }
                        if !recents.isEmpty {
                            Text("Recent hosts")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundColor(ObsidianColors.inkSecondary)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.top, 12)

                            ForEach(recents) { host in
                                hostCard(host, forgettable: true)
                            }
                        }
                    }
                }
            }
            .padding(.horizontal, 20)
            .padding(.top, 14)
        }
        .onAppear { vm.discovery.start() }
        .onDisappear { vm.discovery.stop() }
    }

    private func hostCard(_ host: HostEndpoint, forgettable: Bool) -> some View {
        VStack(spacing: 12) {
            Button {
                onOpenHost(host)
            } label: {
                HStack(spacing: 14) {
                    Image(systemName: "desktopcomputer")
                        .font(.system(size: 18, weight: .medium))
                        .foregroundColor(host.live ? ObsidianColors.signal : ObsidianColors.inkSecondary)
                        .frame(width: 40, height: 40)
                        .background(ObsidianColors.well, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 10).stroke(host.live ? ObsidianColors.signal : ObsidianColors.hairline, lineWidth: 1))

                    VStack(alignment: .leading, spacing: 2) {
                        Text(host.hostName)
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundColor(ObsidianColors.ink)
                        Text("\(host.ip):\(host.port)")
                            .font(.system(size: 12, weight: .medium, design: .monospaced))
                            .foregroundColor(ObsidianColors.inkMuted)
                    }
                    Spacer()

                    if host.live {
                        Text("Live")
                            .font(.system(size: 11, weight: .bold))
                            .foregroundColor(ObsidianColors.signal)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 4)
                            .background(ObsidianColors.signal.opacity(0.16), in: Capsule())
                            .overlay(Capsule().stroke(ObsidianColors.signal, lineWidth: 1))
                    } else {
                        Image(systemName: "chevron.right")
                            .foregroundColor(ObsidianColors.inkMuted)
                    }
                }
            }
            .buttonStyle(.plain)

            if forgettable {
                HStack {
                    Spacer()
                    HoldToConfirmButton(label: "Hold to forget", holdingLabel: "Forgetting…") {
                        vm.forgetHost(host.id)
                    }
                }
            }
        }
        .padding(16)
        .background(ObsidianColors.plate, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .stroke(host.live ? ObsidianColors.signal.opacity(0.55) : ObsidianColors.hairline, lineWidth: 1)
        )
    }

    private func submitManual() {
        guard let parsed = HostUrlParser.parse(manualQuery) else {
            errorMsg = "Enter a valid LAN IP such as 192.168.1.14:8080"
            return
        }
        errorMsg = nil
        manualQuery = ""
        searchExpanded = false
        onOpenHost(parsed)
    }
}
