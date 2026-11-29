import SwiftUI

struct RemoteSettingsWorkspace: View {
    let page: SettingsPage

    private var normalizedPage: SettingsPage {
        switch page {
        case .overview, .models, .connections, .usage: page
        default: .overview
        }
    }

    var body: some View {
        RemoteGatewayConsole(page: normalizedPage)
    }
}
