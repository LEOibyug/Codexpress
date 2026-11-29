import SwiftUI

struct RemoteModelEntry: Decodable, Identifiable {
    let id: String
    let name: String
    let allowedClients: [ModelClient]
    let userEnabled: Bool
    let userClients: [ModelClient]
    let userClientsInherited: Bool
    let serverMaxContextWindow: Int?
    let userContextWindow: Int?
    let userAutoCompactTokenLimit: Int?
    let effectiveContextWindow: Int?
    let effectiveAutoCompactTokenLimit: Int?

    enum CodingKeys: String, CodingKey {
        case id, name
        case allowedClients = "allowed_clients"
        case userEnabled = "user_enabled"
        case userClients = "user_clients"
        case userClientsInherited = "user_clients_inherited"
        case serverMaxContextWindow = "server_max_context_window"
        case userContextWindow = "user_context_window"
        case userAutoCompactTokenLimit = "user_auto_compact_token_limit"
        case effectiveContextWindow = "effective_context_window"
        case effectiveAutoCompactTokenLimit = "effective_auto_compact_token_limit"
    }
}

struct RemoteConsoleModels: View {
    let target: RemoteUserTarget
    let refreshID: UUID
    @State private var models: [RemoteModelEntry]?
    @State private var editing: RemoteModelEntry?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let error { InfoNote(text: error, color: .orange) }
            if let models {
                if models.isEmpty { InfoNote(text: "网关暂无可用模型。") }
                ForEach(models) { model in
                    SettingsCard(model.name, symbol: "cube") {
                        HStack {
                            VStack(alignment: .leading, spacing: 4) {
                                if model.name != model.id { Text(model.id).foregroundStyle(.secondary) }
                                Text(model.userEnabled ? model.userClients.map(\.label).joined(separator: "、") : "已停用")
                                    .foregroundStyle(.secondary)
                                if let window = model.effectiveContextWindow {
                                    Text("最大输入 \(window.formatted()) Token")
                                }
                                if let limit = model.effectiveAutoCompactTokenLimit {
                                    Text("自动压缩阈值 \(limit.formatted()) Token")
                                }
                            }.font(AppTypography.small)
                            Spacer()
                            Button("编辑…") { editing = model }
                        }
                    }
                }
            } else if error == nil {
                ProgressView("正在读取模型…")
            }
        }
        .task(id: refreshID) { await load() }
        .sheet(item: $editing) { model in
            RemoteModelEditor(model: model) { fields in
                _ = try await target.call("models.save", fields)
                await load()
            }
        }
    }

    private func load() async {
        error = nil
        do {
            let result = try await target.call("models.info")
            models = try remoteConsoleDecode([RemoteModelEntry].self, result["models"])
        } catch is CancellationError {
            return
        } catch {
            self.error = target.management.capabilities.contains("models.info")
                ? "读取模型失败。请刷新后重试。" : "当前网关版本尚未提供个人模型设置。"
        }
    }
}

private struct RemoteModelEditor: View {
    @Environment(\.dismiss) private var dismiss
    let model: RemoteModelEntry
    let save: ([String: JSONValue]) async throws -> Void
    @State private var enabled: Bool
    @State private var inheritClients: Bool
    @State private var clients: Set<ModelClient>
    @State private var window: String
    @State private var compact: String
    @State private var saving = false
    @State private var error: String?

    init(model: RemoteModelEntry, save: @escaping ([String: JSONValue]) async throws -> Void) {
        self.model = model
        self.save = save
        _enabled = State(initialValue: model.userEnabled)
        _inheritClients = State(initialValue: model.userClientsInherited)
        _clients = State(initialValue: Set(model.userClients))
        _window = State(initialValue: model.userContextWindow.map(String.init) ?? "")
        _compact = State(initialValue: model.userAutoCompactTokenLimit.map(String.init) ?? "")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(model.name).font(AppTypography.sectionTitle)
            VStack(alignment: .leading, spacing: 8) {
                Toggle("启用此模型", isOn: $enabled)
                Toggle("沿用网关接入端", isOn: $inheritClients)
                if !inheritClients {
                    ForEach(model.allowedClients, id: \.self) { client in
                        Toggle(client.label, isOn: Binding(
                            get: { clients.contains(client) },
                            set: { selected in
                                if selected { clients.insert(client) }
                                else { clients.remove(client) }
                            }
                        ))
                    }
                }
                if let maximum = model.serverMaxContextWindow {
                    Text("网关最大输入 \(maximum.formatted()) Token").foregroundStyle(.secondary)
                    TextField("最大输入（留空沿用网关）", text: $window)
                    TextField("自动压缩阈值（留空沿用网关）", text: $compact)
                }
                if let error { InfoNote(text: error, color: .orange) }
            }.disabled(saving)
            HStack {
                Button("恢复默认") { submit(["model": .string(model.id), "reset": .bool(true)]) }
                    .disabled(saving)
                Spacer()
                Button("取消", role: .cancel) { dismiss() }.disabled(saving)
                Button(saving ? "保存中…" : "保存") { saveEdits() }
                    .keyboardShortcut(.defaultAction).disabled(saving)
            }
        }.padding(20).frame(width: 390)
    }

    private func saveEdits() {
        var fields: [String: JSONValue] = ["model": .string(model.id), "enabled": .bool(enabled)]
        if !inheritClients {
            fields["clients"] = .array(model.allowedClients.filter(clients.contains).map { .string($0.rawValue) })
        }
        if let maximum = model.serverMaxContextWindow {
            let windowText = window.trimmingCharacters(in: .whitespaces)
            let compactText = compact.trimmingCharacters(in: .whitespaces)
            var effectiveWindow = maximum
            if !windowText.isEmpty {
                guard let value = Int(windowText), value >= 2, value <= maximum else {
                    error = "最大输入须为 2 至 \(maximum.formatted()) Token 的整数。"
                    return
                }
                fields["context_window"] = .number(Double(value))
                effectiveWindow = value
            }
            if !compactText.isEmpty {
                guard let value = Int(compactText), value >= 1, value <= effectiveWindow else {
                    error = "自动压缩阈值须为 1 至 \(effectiveWindow.formatted()) Token 的整数。"
                    return
                }
                fields["auto_compact_token_limit"] = .number(Double(value))
            }
        }
        submit(fields)
    }

    private func submit(_ fields: [String: JSONValue]) {
        saving = true
        error = nil
        Task {
            defer { saving = false }
            do {
                try await save(fields)
                dismiss()
            } catch is CancellationError {
                dismiss()
            } catch {
                self.error = "保存失败。请刷新模型列表，核对接入端与预算后重试。"
            }
        }
    }
}
