import SwiftUI

struct GatewayTargetSheet: View {
    @EnvironmentObject private var management: RemoteGatewayManagement
    @Environment(\.dismiss) private var dismiss
    @State private var remote = false
    @State private var url = ""
    @State private var token = ""

    private var useSaved: Bool {
        !management.legacyTokenMigrationRequired
            && !management.endpoint.isEmpty
            && url == management.endpoint
            && token.isEmpty
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text("切换网关").font(AppTypography.sectionTitle)
            Picker("运行模式", selection: $remote) {
                Text("本地网关").tag(false)
                Text("远端网关").tag(true)
            }.pickerStyle(.segmented).labelsHidden()
            if remote {
                VStack(alignment: .leading, spacing: 6) {
                    Text("网关根地址")
                    TextField("https://gateway.example.com", text: $url).settingsField().accessibilityLabel("网关根地址")
                }
                VStack(alignment: .leading, spacing: 6) {
                    Text("用户密钥")
                    SecureField(
                        useSaved ? "使用已保存的用户密钥" : "输入管理员分配的用户密钥（cxu-...）",
                        text: $token
                    ).settingsField().accessibilityLabel("用户密钥")
                    Text("验证成功后保存到本机私有文件，仅用于访问个人配额、设备与用量。")
                        .font(AppTypography.caption).foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Text("使用远端满 5 分钟后，本地网关将在空闲时关闭。仍使用本机地址的客户端需等切回本地后再连接。")
                    .font(AppTypography.caption).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                if let error = management.message { InfoNote(text: error, symbol: "exclamationmark.triangle", color: .orange) }
            }
            Text("本机 OMP 扩展默认跟随所选网关；切换到远端后将为当前用户自动签发设备密钥。")
                .font(AppTypography.caption).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                if management.busy { ProgressView().controlSize(.small) }
                Spacer()
                Button("取消") { dismiss() }.keyboardShortcut(.cancelAction).disabled(management.targetSwitchBlocked)
                Button(remote ? "连接远端" : "使用本地网关") {
                    if !remote { if management.selectLocal() { dismiss() }; return }
                    Task {
                        let ok: Bool
                        if useSaved { ok = await management.selectRemote() }
                        else { ok = await management.connect(url: url, token: token) }
                        if ok { token = ""; dismiss() }
                    }
                }.keyboardShortcut(.defaultAction).disabled(management.targetSwitchBlocked || (remote && (url.isEmpty || (!useSaved && token.isEmpty))))
            }
            if !remote, let error = management.message { Text(error).font(AppTypography.caption).foregroundStyle(.secondary) }
        }.padding(24).frame(width: 460)
            .onAppear { remote = management.remoteSelected; url = management.endpoint }
    }
}

struct RemoteGatewayFreshness: View {
    @EnvironmentObject private var management: RemoteGatewayManagement

    var body: some View {
        if let date = management.fetchedAt {
            let stale = management.userSnapshot == nil || Date().timeIntervalSince(date) > 60
            Text("\(stale ? "数据已过期，上次成功刷新" : "上次刷新")：\(date.formatted(date: .abbreviated, time: .standard))")
                .font(AppTypography.caption).foregroundStyle(stale ? Color.orange : Color.secondary)
        }
    }
}
