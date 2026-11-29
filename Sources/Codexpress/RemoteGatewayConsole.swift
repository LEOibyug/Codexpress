import SwiftUI

/// Captured by user-scoped views, never rebuilt from the current selection on submit.
@MainActor struct RemoteUserTarget {
    let management: RemoteGatewayManagement
    let snapshot: RemoteUserSnapshot
    let generation: UUID
    let endpoint: String

    init(_ management: RemoteGatewayManagement, _ snapshot: RemoteUserSnapshot) {
        self.management = management
        self.snapshot = snapshot
        self.generation = management.targetGeneration
        self.endpoint = management.endpoint
    }

    var current: Bool {
        management.remoteSelected
            && management.targetGeneration == generation
            && snapshot.loadID == generation
            && management.userSnapshot?.instanceID == snapshot.instanceID
            && management.userSnapshot?.user.id == snapshot.user.id
    }

    func call(_ name: String, _ fields: [String: JSONValue] = [:]) async throws -> JSONValue {
        guard current else { throw CancellationError() }
        let result = try await management.operation(name, payload: .object(fields), on: snapshot)
        try Task.checkCancellation()
        guard generation == management.targetGeneration, management.remoteSelected else { throw CancellationError() }
        return result
    }
}

struct RemoteGatewayConsole: View {
    @EnvironmentObject private var management: RemoteGatewayManagement
    let page: SettingsPage
    @State private var choosingGateway = false
    @State private var modelRefreshID = UUID()

    private var pageTitle: String {
        switch page {
        case .overview: "概览"
        case .connections: management.capabilities.contains("apikey.list") ? "API 密钥" : "我的设备"
        case .usage: "我的用量"
        default: page.rawValue
        }
    }

    private var subtitle: String {
        if let user = management.userSnapshot?.user {
            return "\(user.name) · \(management.endpoint)"
        }
        return management.endpoint
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: AppMetrics.sectionSpacing) {
                PageHeading(pageTitle, subtitle: subtitle) {
                    Button("刷新") {
                        Task {
                            await management.refresh()
                            if page == .models { modelRefreshID = UUID() }
                        }
                    }.disabled(management.busy || management.legacyTokenMigrationRequired)
                }
                RemoteGatewayFreshness()
                if management.legacyTokenMigrationRequired {
                    HStack(alignment: .center, spacing: 12) {
                        InfoNote(text: management.message ?? "请更换为管理员分配的用户密钥（cxu-）重新连接。", color: .orange)
                        Spacer()
                        Button("更换为用户密钥…") { choosingGateway = true }
                            .buttonStyle(.borderedProminent)
                    }
                } else if let message = management.message {
                    InfoNote(text: message, color: .orange)
                }
                if let snapshot = management.userSnapshot, snapshot.loadID == management.targetGeneration {
                    let target = RemoteUserTarget(management, snapshot)
                    Group {
                        switch page {
                        case .overview: RemoteConsoleOverview(target: target)
                        case .models: RemoteConsoleModels(target: target, refreshID: modelRefreshID)
                        case .connections:
                            if management.capabilities.contains("apikey.list") { RemoteConsoleAPIKeys(target: target) }
                            else { RemoteConsoleDevices(target: target) }
                        case .usage: RemoteConsoleUsage(target: target)
                        case .sources, .general: EmptyView()
                        }
                    }.id(page).id(management.targetGeneration)
                } else if management.busy {
                    ProgressView("正在连接远端网关…")
                } else if !management.legacyTokenMigrationRequired {
                    InfoNote(text: "尚未获取当前账号状态。请刷新或重新连接。")
                }
            }.settingsPage()
        }
        .sheet(isPresented: $choosingGateway) { GatewayTargetSheet() }
        .background(WindowOpenRefresh(refresh: {
            if !management.legacyTokenMigrationRequired {
                Task { await management.refresh() }
            }
        }))
    }
}

struct RemoteConsoleDevice: Identifiable, Decodable {
    let id: String
    let name: String
    let host: String?
    let port: Int?
}

enum RemoteConsoleError: Error { case invalid }

func remoteConsoleDecode<T: Decodable>(_ type: T.Type, _ value: JSONValue) throws -> T {
    try JSONDecoder().decode(type, from: JSONEncoder().encode(value))
}
