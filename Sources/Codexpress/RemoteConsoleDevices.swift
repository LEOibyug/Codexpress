import AppKit
import SwiftUI

private struct RemoteClientConnection<KeyControl: View>: View {
    let target: RemoteUserTarget
    @Binding var purpose: RemoteIngressPurpose
    let usesAPIKeys: Bool
    @ViewBuilder var keyControl: KeyControl
    @State private var copied = false

    var body: some View {
        Picker("接入方式", selection: $purpose) {
            ForEach([RemoteIngressPurpose.codex, .omp, .chat, .images], id: \.self) { Text($0.title).tag($0) }
        }.pickerStyle(.segmented).labelsHidden().frame(maxWidth: 490)
        SettingsCard("\(purpose.title) 接入", symbol: "cable.connector") {
            let address = purpose.baseURL(endpoint: target.endpoint)
            SettingRow(title: "Base URL", subtitle: address) {
                Button(copied ? "已复制地址" : "复制地址") {
                    guard target.current else { return }
                    NSPasteboard.general.clearContents()
                    copied = NSPasteboard.general.setString(address, forType: .string)
                }
            }
            keyControl
            if purpose == .omp {
                Divider()
                RemoteOMPSetupRow(subtitle: usesAPIKeys ? "扩展自动使用当前用户的有效 API 密钥。" : "扩展自动连接当前用户对应的网关配置。")
            }
        }.onChange(of: purpose) { _, _ in copied = false }
    }
}

@MainActor
struct RemoteConsoleAPIKeys: View {
    @EnvironmentObject private var management: RemoteGatewayManagement
    let target: RemoteUserTarget
    let canEditSources: Bool
    @State private var purpose: RemoteIngressPurpose = .codex
    @State private var keys: [KeyLabel]?
    @State private var name = ""
    @State private var revocation: KeyLabel?
    @State private var sourceEditor: SourceEditorKey?
    @State private var busy = false
    @State private var message: String?

    private struct KeyLabel: Identifiable, Decodable { let id: String; let name: String }
    private struct SourceEditorKey: Identifiable { let id: UUID; let name: String }
    private var trimmed: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        RemoteClientConnection(target: target, purpose: $purpose, usesAPIKeys: true) {
            SettingRow(title: "API Key", subtitle: "从下方列表复制个人密钥，填入客户端的 API Key。") { EmptyView() }
        }
        SettingsCard("我的 API 密钥", symbol: "key", accessory: {
            Button("刷新") { run { try await reload() } }.disabled(busy)
        }) {
            if let message { InfoNote(text: message) }
            if keys?.isEmpty == true { Text("暂无 API 密钥").foregroundStyle(.secondary) }
            if keys == nil && busy { ProgressView("正在读取密钥…").controlSize(.small) }
            ForEach(keys ?? []) { key in
                SettingRow(title: key.name) {
                    HStack {
                        Button("复制密钥") {
                            run {
                                let available = try await target.management.apiKeys(for: target.snapshot)
                                guard let current = available.first(where: { $0.id == key.id }), target.current,
                                      management.capabilities.contains("apikey.list") else { throw RemoteConsoleError.invalid }
                                guard RemoteIngressClipboard.shared.copy(current.key) else { throw RemoteConsoleError.invalid }
                                message = "已复制密钥，60 秒后清除。"
                            }
                        }
                        if canEditSources, let id = UUID(uuidString: key.id) {
                            Button("来源范围…") { sourceEditor = SourceEditorKey(id: id, name: key.name) }
                                .accessibilityIdentifier("api-key-sources-\(key.id)")
                        }
                        if management.capabilities.contains("apikey.revoke") {
                            Button("撤销…", role: .destructive) { revocation = key }
                        }
                    }.disabled(busy)
                }
            }
            if management.capabilities.contains("apikey.issue") {
                SettingRow(title: "新增 API 密钥") {
                    HStack {
                        TextField("密钥名称", text: $name).settingsField().frame(maxWidth: 180)
                        Button("创建") {
                            let label = trimmed
                            run {
                                _ = try await target.call("apikey.issue", ["name": .string(label)])
                                name = ""
                                try await reload()
                                await target.management.refresh()
                            }
                        }.disabled(trimmed.isEmpty || trimmed.utf8.count > 256)
                    }.disabled(busy)
                }
            }
        }
        .onAppear { run { try await reload() } }
        .onChange(of: management.fetchedAt) { _, _ in run { try await reload() } }
        .onChange(of: canEditSources) { _, allowed in if !allowed { sourceEditor = nil } }
        .onChange(of: management.capabilities.contains("apikey.revoke")) { _, allowed in if !allowed { revocation = nil } }
        .sheet(item: $sourceEditor) { key in
            if canEditSources {
                RemoteKeySourceEditor(target: target, keyID: key.id, name: key.name).id(key.id)
            }
        }
        .alert("撤销 API 密钥？", isPresented: Binding(get: { revocation != nil }, set: { if !$0 { revocation = nil } }), presenting: revocation) { key in
            Button("取消", role: .cancel) {}
            Button("撤销", role: .destructive) {
                run {
                    _ = try await target.call("apikey.revoke", ["id": .string(key.id), "confirm": .bool(true)])
                    try await reload()
                    await target.management.refresh()
                }
            }
        } message: { key in Text("「\(key.name)」将立即失效。") }
    }

    private func reload() async throws {
        keys = try remoteConsoleDecode([KeyLabel].self, await target.call("apikey.list"))
    }

    private func run(_ action: @escaping @MainActor () async throws -> Void) {
        guard !busy, target.current else { return }
        busy = true
        message = nil
        Task { @MainActor in
            defer { busy = false }
            do { try await action() }
            catch {
                guard target.current else { return }
                message = (error as? LocalizedError)?.errorDescription ?? "操作未确认，请刷新密钥列表。"
            }
        }
    }
}

@MainActor
private struct RemoteKeySourceEditor: View {
    @Environment(\.dismiss) private var dismiss
    let target: RemoteUserTarget
    let keyID: UUID
    let name: String
    @State private var scope: RemoteKeySources?
    @State private var limited = false
    @State private var selected = Set<String>()
    @State private var hasUnavailableSources = false
    @State private var saveTask: Task<Void, Never>?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("「\(name)」的来源范围").font(AppTypography.sectionTitle)
            if let scope {
                Picker("来源范围", selection: $limited) {
                    Text("不限来源").tag(false)
                    Text("仅选定来源").tag(true)
                }.pickerStyle(.segmented).labelsHidden()
                if limited {
                    if !scope.sources.isEmpty {
                        ScrollView {
                            LazyVStack(alignment: .leading, spacing: 8) {
                                ForEach(scope.sources) { source in
                                    Toggle(source.name, isOn: Binding(
                                        get: { selected.contains(source.id) },
                                        set: { if $0 { selected.insert(source.id) } else { selected.remove(source.id) } }
                                    ))
                                }
                            }.padding(2)
                        }.frame(maxHeight: 210)
                    } else {
                        Text("当前没有可选来源。").foregroundStyle(.secondary)
                    }
                    if selected.isEmpty { InfoNote(text: "未选来源：此密钥不能使用任何来源。", color: .orange) }
                    if hasUnavailableSources { Text("已失效的来源将在保存时移除。").foregroundStyle(.secondary) }
                }
                Text("来源范围只筛选此密钥可用的来源，不改变模型原有的来源优先级。")
                    .font(AppTypography.caption).foregroundStyle(.secondary)
            } else if error == nil {
                ProgressView("正在读取来源…")
            }
            if let error { InfoNote(text: error, color: .orange) }
            HStack {
                Spacer()
                Button("取消", role: .cancel) { dismiss() }
                Button(saveTask == nil ? "保存" : "保存中…") { save() }
                    .keyboardShortcut(.defaultAction).disabled(scope == nil)
            }
        }
        .padding(20).frame(width: 400)
        .disabled(saveTask != nil).interactiveDismissDisabled(saveTask != nil)
        .task {
            do {
                let loaded = try await target.keySources(for: keyID)
                limited = loaded.allowedSourceIDs != nil
                if let ids = loaded.allowedSourceIDs {
                    selected = ids.intersection(loaded.sources.map(\.id))
                    hasUnavailableSources = selected.count != ids.count
                }
                scope = loaded
            } catch is CancellationError {} catch {
                self.error = "未能读取此密钥的来源范围，请关闭后刷新重试。"
            }
        }
        .onDisappear { saveTask?.cancel() }
    }

    private func save() {
        guard scope != nil, saveTask == nil else { return }
        let ids = limited ? selected : nil
        error = nil
        saveTask = Task {
            defer { saveTask = nil }
            do {
                try await target.saveKeySources(ids, for: keyID)
                dismiss()
            } catch is CancellationError {} catch {
                self.error = "未能确认保存结果，请关闭并重新打开来源范围以核对。"
            }
        }
    }
}

@MainActor
struct RemoteConsoleDevices: View {
    @EnvironmentObject private var management: RemoteGatewayManagement
    let target: RemoteUserTarget
    @State private var purpose: RemoteIngressPurpose = .codex
    @State private var devices: [RemoteConsoleDevice]?
    @State private var deviceRecord: RemoteIngressKeys.Record?
    @State private var keysVerified = false
    @State private var deviceName = ""
    @State private var handoff: RemoteIngressCredential?
    @State private var confirmation: Confirmation?
    @State private var operationID: UUID?
    @State private var note: String?
    @State private var error: String?

    private enum Confirmation {
        case issue, other(String), revoke(RemoteConsoleDevice), discard(String)
        var title: String {
            switch self {
            case .issue: "为这台 Mac 签发通用推理密钥？"
            case .other: "为其他设备签发密钥？"
            case .revoke: "撤销设备密钥？"
            case .discard: "清除未确认的签发记录？"
            }
        }
        var detail: String {
            switch self {
            case .issue: "密钥保存在这台 Mac，仅限当前用户使用此网关的全部推理入口。"
            case .other(let name): "设备：\(name)。密钥只在本次交付时可复制，之后无法找回。"
            case .revoke(let device): "\(device.name)（\(device.id)）将无法再使用此密钥。"
            case .discard(let name): "请确认我的设备列表中没有“\(name)”。清除本机记录不会签发或撤销任何密钥。"
            }
        }
    }

    private var busy: Bool { operationID != nil }
    private var trimmedName: String { deviceName.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(alignment: .leading, spacing: AppMetrics.sectionSpacing) {
            connectionCard
            if let error { InfoNote(text: error, symbol: "exclamationmark.triangle", color: .orange) }
            if let note { Text(note).font(AppTypography.caption).foregroundStyle(.secondary) }
            devicesCard
        }
        .onAppear { refresh() }
        .onChange(of: management.fetchedAt) { _, _ in refresh() }
        .onChange(of: purpose) { _, _ in note = nil }
        .onDisappear { operationID = nil; deviceRecord = nil; keysVerified = false; devices = nil; handoff = nil; confirmation = nil; note = nil }
        .alert(confirmation?.title ?? "", isPresented: Binding(get: { confirmation != nil }, set: { if !$0 { confirmation = nil } }), presenting: confirmation) { action in
            Button("取消", role: .cancel) { }
            switch action {
            case .issue, .other: Button("签发密钥") { submit(action) }
            case .revoke: Button("撤销", role: .destructive) { submit(action) }
            case .discard: Button("清除记录", role: .destructive) { submit(action) }
            }
        } message: { Text("\($0.detail)\n\(target.endpoint)") }
    }

    private var connectionCard: some View {
        RemoteClientConnection(target: target, purpose: $purpose, usesAPIKeys: false) {
            Divider()
            if let record = deviceRecord, let credential = record.credential {
                SettingRow(title: "通用 API Key", subtitle: record.name) {
                    Button("复制密钥") { copyKey(credential.id) }.buttonStyle(.borderedProminent).disabled(busy)
                }
            } else if let pending = deviceRecord {
                SettingRow(title: "签发结果待核对", subtitle: "检查“\(pending.name)”。若已签发但密钥未保存，请在下方撤销该设备。") {
                    Button("清除记录…") { confirmation = .discard(pending.name) }
                        .disabled(busy || devices?.contains { $0.name == pending.name } != false)
                }
            } else {
                SettingRow(title: "通用 API Key", subtitle: keysVerified ? "这台 Mac 尚未为当前用户签发推理密钥。" : "尚未核实本机密钥。") {
                    Button("签发密钥…") { confirmation = .issue }.buttonStyle(.borderedProminent)
                        .disabled(busy || !keysVerified || !management.capabilities.contains("device.issue"))
                }
            }
            Text("四个推理入口共用这把设备密钥，配额与用量均计入当前用户。切换客户端只需更换地址；撤销后四个入口同时失效。")
                .font(AppTypography.caption).foregroundStyle(.secondary)
        }
    }

    private var devicesCard: some View {
        SettingsCard("我的设备", subtitle: "仅显示当前用户名下的设备；服务器不回显密钥。", symbol: "laptopcomputer.and.iphone", accessory: {
            Button("刷新列表") { refresh() }.disabled(busy)
        }) {
            if let devices {
                if devices.isEmpty { Text("当前用户名下暂无已授权设备").foregroundStyle(.secondary) }
                ForEach(devices) { device in
                    SettingRow(title: device.name, subtitle: device.id) {
                        Button("撤销…", role: .destructive) { confirmation = .revoke(device) }
                            .disabled(busy || !management.capabilities.contains("device.revoke"))
                    }
                }
            } else if busy { ProgressView("正在核对设备…").controlSize(.small) }
            Divider()
            if let handoff {
                SettingRow(title: "交付新设备的密钥", subtitle: "关闭或离开本页后不能再复制。") {
                    HStack {
                        Button("复制密钥") { copyKey(handoff.id) }.buttonStyle(.borderedProminent).disabled(busy || devices == nil)
                        Button("完成交付") { self.handoff = nil; note = nil }.disabled(busy)
                    }
                }
            } else {
                SettingRow(title: "添加其他设备", subtitle: "为另一台设备签发归属当前用户的独立密钥。") {
                    HStack {
                        TextField("设备名称", text: $deviceName).textFieldStyle(.roundedBorder).frame(maxWidth: 180)
                        Button("签发…") { confirmation = .other(trimmedName) }
                            .disabled(busy || devices == nil || trimmedName.isEmpty || trimmedName.utf8.count > 256 || !management.capabilities.contains("device.issue"))
                    }
                }
            }
        }
    }

    private func check(_ id: UUID) throws {
        guard operationID == id, target.current else { throw CancellationError() }
    }

    private func perform(_ work: @escaping @MainActor (UUID) async throws -> Void) {
        guard !busy, target.current else { return }
        let id = UUID(); operationID = id; note = nil; error = nil
        Task { @MainActor in
            defer { if operationID == id { operationID = nil } }
            do { try check(id); try await work(id) }
            catch {
                guard operationID == id, target.current else { return }
                devices = nil; deviceRecord = nil; keysVerified = false
                self.error = (error as? LocalizedError)?.errorDescription ?? "未能确认设备操作。请刷新列表核对结果，不要直接重复签发。"
            }
        }
    }

    private func refresh() {
        guard confirmation == nil else { return }
        perform { id in _ = try await reload(id) }
    }

    @discardableResult private func reload(_ id: UUID) async throws -> [RemoteConsoleDevice] {
        try check(id)
        let listed = try remoteConsoleDecode([RemoteConsoleDevice].self, await target.call("device.list"))
        try check(id)
        let activeIDs = Set(listed.map(\.id))
        guard activeIDs.count == listed.count else { throw RemoteConsoleError.invalid }
        devices = listed
        if let handoff, !activeIDs.contains(handoff.id) { self.handoff = nil }
        do { deviceRecord = try management.ingressKeys(for: target.snapshot).verified(activeIDs: activeIDs); keysVerified = true }
        catch { deviceRecord = nil; keysVerified = false; self.error = "无法安全读取本机设备密钥。请检查状态目录和密钥文件权限。" }
        return listed
    }

    private func submit(_ action: Confirmation) {
        perform { id in
            let listed = try await reload(id)
            try check(id)
            switch action {
            case .issue:
                guard keysVerified, deviceRecord == nil else { return }
                let store = try management.ingressKeys(for: target.snapshot)
                let name = try store.reserve()
                let credential = try await issue(name, listed: listed)
                guard target.current else { throw CancellationError() }
                try store.finish(reservation: name, credential: credential)
            case .other(let name):
                guard handoff == nil, !listed.contains(where: { $0.name == name }) else { error = "已有同名设备，请核对列表或换一个设备名称。"; return }
                let credential = try await issue(name, listed: listed)
                try check(id); handoff = credential; deviceName = ""
            case .revoke(let device):
                guard listed.contains(where: { $0.id == device.id }) else { return }
                let result = try await target.call("device.revoke", ["id": .string(device.id), "confirm": .bool(true)])
                guard result["revoked"].bool == true else { throw RemoteConsoleError.invalid }
            case .discard(let name):
                try management.ingressKeys(for: target.snapshot).discardUnconfirmed(reservation: name, listed: listed)
            }
            try await reload(id)
        }
    }

    private func issue(_ name: String, listed: [RemoteConsoleDevice]) async throws -> RemoteIngressCredential {
        let credential = try RemoteIngressCredential(await target.call("device.issue", ["name": .string(name)]))
        guard !listed.contains(where: { $0.id == credential.id }) else { throw RemoteConsoleError.invalid }
        return credential
    }

    private func copyKey(_ expectedID: String) {
        perform { id in
            let listed = try await reload(id)
            try check(id)
            let credential = handoff?.id == expectedID ? handoff : deviceRecord?.credential
            guard let credential, credential.id == expectedID, listed.contains(where: { $0.id == expectedID }) else {
                error = "无法核实此设备密钥，未复制。"; return
            }
            guard RemoteIngressClipboard.shared.copy(credential.key) else { error = "未能写入本机剪贴板。"; return }
            note = "密钥已复制到本机剪贴板，60 秒后清除。"
        }
    }
}

@MainActor private final class RemoteIngressClipboard: NSObject {
    static let shared = RemoteIngressClipboard()
    private var ownedChange: Int?

    private override init() {
        super.init()
        NotificationCenter.default.addObserver(self, selector: #selector(willTerminate(_:)), name: NSApplication.willTerminateNotification, object: nil)
    }

    func copy(_ key: String) -> Bool {
        let item = NSPasteboardItem()
        guard item.setString(key, forType: .string),
              item.setData(Data(), forType: .init("org.nspasteboard.ConcealedType")),
              item.setData(Data(), forType: .init("org.nspasteboard.TransientType")) else { return false }
        let board = NSPasteboard.general
        board.prepareForNewContents(with: .currentHostOnly)
        guard board.writeObjects([item]) else { return false }
        let change = board.changeCount
        ownedChange = change
        Task {
            try await Task.sleep(for: .seconds(60))
            if ownedChange == change { clearOwnedContents() }
        }
        return true
    }

    @objc private func willTerminate(_ notification: Notification) { clearOwnedContents() }

    private func clearOwnedContents() {
        let board = NSPasteboard.general
        if let ownedChange, board.changeCount == ownedChange { board.prepareForNewContents(with: .currentHostOnly) }
        ownedChange = nil
    }
}
