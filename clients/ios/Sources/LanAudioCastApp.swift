import SwiftUI

@main
struct LanAudioCastApp: App {
    @StateObject private var vm = CastViewModel()
    @State private var onReceiver = false

    var body: some Scene {
        WindowGroup {
            Group {
                if onReceiver {
                    ReceiverView(vm: vm, onBack: {
                        withAnimation(.easeInOut(duration: 0.22)) { onReceiver = false }
                    })
                } else {
                    DiscoverView(vm: vm) { host in
                        vm.selectHost(host)
                        withAnimation(.easeInOut(duration: 0.22)) { onReceiver = true }
                    }
                }
            }
            .preferredColorScheme(.dark)
        }
    }
}
