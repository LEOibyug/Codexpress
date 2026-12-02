import SwiftUI

struct RemoteModelEntry: Decodable, Identifiable {
    let id: String
    let name: String
    let kind: String?
    let input: [String]?
    let maxOutputTokens: Int?
    let reasoning: Bool?
    let supportedReasoningLevels: [JSONValue]?
    let cost: JSONValue?
    let serverDefaultAutoCompactTokenLimit: Int?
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
        case id, name, kind, input, reasoning, cost
        case maxOutputTokens = "max_output_tokens"
        case supportedReasoningLevels = "supported_reasoning_levels"
        case serverDefaultAutoCompactTokenLimit = "server_default_auto_compact_token_limit"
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
    @EnvironmentObject private var management: RemoteGatewayManagement
    let target: RemoteUserTarget
    let refreshID: UUID
    @State private var models: [RemoteModelEntry]?
    @State private var selectedID: String?
    @State private var search = ""
    @State private var statusFilter: ModelStatusFilter = .all
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if let error { InfoNote(text: error, color: .orange) }
            if let models {
                if let selectedID, let model = models.first(where: { $0.id == selectedID }) {
                    RemoteModelEditor(model: model, canSave: management.capabilities.contains("models.save"), onBack: { self.selectedID = nil }) { fields in
                        _ = try await target.call("models.save", fields)
                        await load()
                    }.id(model.id)
                } else { modelList(models) }
            } else if error == nil {
                ProgressView("正在读取模型…")
            }
        }
        .task(id: refreshID) { await load() }
        .onChange(of: management.capabilities.contains("models.save")) { _, allowed in
            if !allowed { selectedID = nil }
        }
    }

    private func modelList(_ models: [RemoteModelEntry]) -> some View {
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        let visible = models.filter { model in
            (statusFilter == .all || model.userEnabled == (statusFilter == .enabled)) &&
                (query.isEmpty || model.id.localizedCaseInsensitiveContains(query) || model.name.localizedCaseInsensitiveContains(query))
        }
        return VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 12) {
                TextField("搜索模型 ID 或名称", text: $search).settingsField().frame(maxWidth: 240).accessibilityLabel("搜索模型")
                Picker("状态", selection: $statusFilter) {
                    ForEach(ModelStatusFilter.allCases) { Text($0.rawValue).tag($0) }
                }.pickerStyle(.segmented).labelsHidden().frame(width: 190)
                Spacer()
                Text("已启用 \(models.lazy.filter(\.userEnabled).count) / \(models.count)")
                    .font(AppTypography.caption).foregroundStyle(.secondary).monospacedDigit()
            }
            if models.isEmpty {
                EmptyState("暂无模型", subtitle: "网关未向此账号提供模型。", symbol: "square.stack")
            } else if visible.isEmpty {
                EmptyState("未找到模型", subtitle: "试试调整搜索关键词或状态筛选。", symbol: "magnifyingglass") {
                    Button("重置筛选") { search = ""; statusFilter = .all }
                }
            } else {
                LazyVStack(spacing: 0) {
                    ForEach(visible) { model in
                        if model.id != visible.first?.id { Divider() }
                        Button { selectedID = model.id } label: {
                            HStack(spacing: 12) {
                                StatusPill(text: model.userEnabled ? "已启用" : "未启用", color: model.userEnabled ? AppPalette.accountHealthy : .secondary, compact: true)
                                VStack(alignment: .leading, spacing: 5) {
                                    Text(model.id).font(.system(size: 13, weight: .semibold, design: .monospaced)).foregroundStyle(.primary)
                                    if model.name != model.id { Text(model.name) }
                                    Text(model.userClients.isEmpty ? "未选择接入端" : model.userClients.map(\.label).joined(separator: "、"))
                                }.frame(maxWidth: .infinity, alignment: .leading)
                                if let window = model.effectiveContextWindow {
                                    Label("\(window.formatted()) Token", systemImage: "text.alignleft").help("当前最大输入")
                                }
                                Image(systemName: "chevron.right").font(.system(size: 10, weight: .semibold))
                            }.font(AppTypography.caption).foregroundStyle(.secondary).lineLimit(1)
                                .padding(.horizontal, 14).padding(.vertical, 12).contentShape(Rectangle())
                        }.buttonStyle(.plain)
                    }
                }.cardSurface()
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
            models = nil
            selectedID = nil
            self.error = target.management.capabilities.contains("models.info")
                ? "读取模型失败。请刷新后重试。" : "当前网关版本尚未提供个人模型设置。"
        }
    }
}

private struct RemoteModelEditor: View {
    let canSave: Bool
    let onBack: () -> Void
    let model: RemoteModelEntry
    let save: ([String: JSONValue]) async throws -> Void
    @State private var enabled: Bool
    @State private var inheritClients: Bool
    @State private var clients: Set<ModelClient>
    @State private var window: String
    @State private var compact: String
    @State private var saving = false
    @State private var error: String?

    init(model: RemoteModelEntry, canSave: Bool, onBack: @escaping () -> Void, save: @escaping ([String: JSONValue]) async throws -> Void) {
        self.canSave = canSave
        self.onBack = onBack
        self.model = model
        self.save = save
        _enabled = State(initialValue: model.userEnabled)
        _inheritClients = State(initialValue: model.userClientsInherited)
        _clients = State(initialValue: Set(model.userClients))
        _window = State(initialValue: model.userContextWindow.map(String.init) ?? "")
        _compact = State(initialValue: model.userAutoCompactTokenLimit.map(String.init) ?? "")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text(model.id).font(.system(.headline, design: .monospaced)).textSelection(.enabled)
                Spacer()
                Button(action: onBack) { Label("返回模型列表", systemImage: "chevron.left") }
                    .keyboardShortcut(.cancelAction).disabled(saving)
            }
            SettingsCard("个人模型设置", subtitle: "只影响当前账号，不更改网关或其他用户的模型。", symbol: "cube") {
                SettingRow(title: "启用此模型") {
                    Toggle("启用此模型", isOn: $enabled).labelsHidden().toggleStyle(.switch).controlSize(.small)
                }
                Divider()
                SettingRow(title: "沿用网关接入端", subtitle: model.allowedClients.map(\.label).joined(separator: "、")) {
                    Toggle("沿用网关接入端", isOn: $inheritClients).labelsHidden().toggleStyle(.switch).controlSize(.small)
                }
                if !inheritClients {
                    ForEach(model.allowedClients, id: \.self) { client in
                        Toggle(client.label, isOn: Binding(get: { clients.contains(client) }, set: { selected in
                            if selected { clients.insert(client) } else { clients.remove(client) }
                        }))
                    }
                }
            }.disabled(!canSave || saving)
            if let maximum = model.serverMaxContextWindow {
                SettingsCard("上下文与压缩", subtitle: "留空沿用网关设置。", symbol: "text.alignleft") {
                    SettingRow(title: "最大输入", subtitle: "网关上限 \(maximum.formatted()) Token") {
                        TextField("沿用网关", text: $window).settingsField().frame(width: 150).accessibilityLabel("最大输入")
                    }
                    Divider()
                    SettingRow(title: "自动压缩阈值", subtitle: model.serverDefaultAutoCompactTokenLimit.map { "网关默认 \($0.formatted()) Token" }) {
                        TextField("沿用网关", text: $compact).settingsField().frame(width: 150).accessibilityLabel("自动压缩阈值")
                    }
                }.disabled(!canSave || saving)
            }
            capabilityCard
            if let error { InfoNote(text: error, color: .orange) }
            if canSave {
                HStack {
                    Button("恢复默认值") {
                        enabled = true; inheritClients = true; clients = Set(model.allowedClients)
                        window = ""; compact = ""; error = nil
                    }.help("恢复草稿，保存后生效。")
                    Spacer()
                    Button(saving ? "保存中…" : "保存模型设置") { saveEdits() }
                        .buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction)
                }.disabled(saving)
            }
        }
    }

    private var capabilityCard: some View {
        SettingsCard("模型能力", symbol: "info.circle") {
            LabeledContent("名称", value: model.name)
            if let kind = model.kind { LabeledContent("类型", value: kind == "image" ? "图片生成" : kind) }
            if let input = model.input, !input.isEmpty {
                LabeledContent("输入类型", value: input.map { ["text": "文本", "image": "图像", "audio": "音频"][$0] ?? $0 }.joined(separator: "、"))
            }
            if let value = model.effectiveContextWindow { LabeledContent("生效最大输入", value: "\(value.formatted()) Token") }
            if let value = model.effectiveAutoCompactTokenLimit { LabeledContent("生效压缩阈值", value: "\(value.formatted()) Token") }
            if let value = model.maxOutputTokens { LabeledContent("最大输出", value: "\(value.formatted()) Token") }
            let levels = model.supportedReasoningLevels?.compactMap { $0.string ?? $0["effort"].string } ?? []
            if !levels.isEmpty { LabeledContent("推理档位", value: levels.joined(separator: " / ")) }
            else if let reasoning = model.reasoning { LabeledContent("推理能力", value: reasoning ? "支持" : "不支持") }
            if let cost = model.cost {
                let prices = [("输入", "input"), ("缓存读", "cacheRead"), ("缓存写", "cacheWrite"), ("输出", "output")].compactMap { label, key in
                    cost[key].number.map { "\(label) $\($0.formatted(.number.precision(.fractionLength(0...4))))" }
                }
                if !prices.isEmpty { LabeledContent("参考价（USD / 百万 Token）", value: prices.joined(separator: " · ")) }
            }
        }.monospacedDigit()
    }

    private func saveEdits() {
        if enabled && inheritClients && window.trimmingCharacters(in: .whitespaces).isEmpty && compact.trimmingCharacters(in: .whitespaces).isEmpty {
            submit(["model": .string(model.id), "reset": .bool(true)])
            return
        }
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
                onBack()
            } catch is CancellationError {
                onBack()
            } catch {
                self.error = "保存失败。请刷新模型列表，核对接入端与预算后重试。"
            }
        }
    }
}
