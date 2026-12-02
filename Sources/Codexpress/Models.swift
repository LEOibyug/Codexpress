import Foundation

// JSON values are used only inside the transient, owner-only IPC boundary.
enum JSONValue: Codable, Sendable, Equatable {
    case object([String: JSONValue]), array([JSONValue]), string(String), number(Double), bool(Bool), null
    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let x = try? c.decode(Bool.self) { self = .bool(x) }
        else if let x = try? c.decode(Double.self) { self = .number(x) }
        else if let x = try? c.decode(String.self) { self = .string(x) }
        else if let x = try? c.decode([String: JSONValue].self) { self = .object(x) }
        else { self = .array(try c.decode([JSONValue].self)) }
    }
    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .object(let x): try c.encode(x)
        case .array(let x): try c.encode(x)
        case .string(let x): try c.encode(x)
        case .number(let x): try c.encode(x)
        case .bool(let x): try c.encode(x)
        case .null: try c.encodeNil()
        }
    }
    subscript(_ key: String) -> JSONValue { if case .object(let x) = self { return x[key] ?? .null }; return .null }
    var string: String? { if case .string(let x) = self { return x }; return nil }
    var number: Double? { if case .number(let x) = self { return x }; return nil }
    var bool: Bool? { if case .bool(let x) = self { return x }; return nil }
    var array: [JSONValue] { if case .array(let x) = self { return x }; return [] }
    static func from<T: Encodable>(_ value: T) throws -> JSONValue { try JSONDecoder().decode(Self.self, from: JSONEncoder().encode(value)) }
}

struct ProxyPolicy: Codable, Equatable, Sendable {
    var mode = "direct"
    var url: String? = nil
    var localPort: String? {
        guard let url, let parts = URLComponents(string: url),
              ["127.0.0.1", "localhost", "::1", "[::1]"].contains(parts.host?.lowercased() ?? ""),
              let port = parts.port else { return nil }
        return String(port)
    }
    func withLocalPort(_ text: String) throws -> Self {
        let raw = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty, raw.allSatisfy(\.isASCII), raw.allSatisfy(\.isNumber),
              let port = Int(raw), (1...65535).contains(port) else { throw AppError.message("代理端口须为 1–65535 的整数。") }
        // Retain a previously configured local SOCKS listener when editing its port.
        let scheme = localPort != nil ? URLComponents(string: url ?? "")?.scheme ?? "http" : "http"
        return Self(mode: "explicit", url: "\(scheme)://127.0.0.1:\(port)")
    }
}
struct Source: Codable, Identifiable, Equatable, Sendable {
    var id = UUID().uuidString
    var name = ""
    var kind = "api"
    var show_in_cmux: Bool? = nil
    var is_subscription: Bool? = nil
    var remote_compaction_v2: Bool? = nil
    var balanceWarningThreshold: Double? = nil
    var base_url = "https://api.openai.com/v1"
    var enabled = true
    var priority = 0
    var proxy = ProxyPolicy()
    var models: [String] = []
    var automaticModelDiscovery: Bool? = nil
    var account_id: String? = nil
    var max_active_conversations: Int? = nil
    var active_conversation_window_seconds: Int? = nil
    var official: Bool { kind == "official" }
    var showInCmux: Bool { show_in_cmux ?? true }
    var isGoogle: Bool { kind == "google" }
    var isOpenAI: Bool { kind == "openai" }
    var supportsBalanceQuery: Bool { kind == "api" }
    var defaultsDiscoveredModelsDisabled: Bool { isGoogle || isOpenAI }
    // nil means the adapter cannot use V2; it is not the same as a disabled preference.
    var effectiveRemoteCompactionV2: Bool? {
        switch kind {
        case "official": remote_compaction_v2 ?? true
        case "api", "openai": remote_compaction_v2 ?? false
        default: nil
        }
    }
    var kindLabel: String {
        switch kind {
        case "official": return "官方账号"
        case "openai": return "OpenAI API Platform"
        case "google": return "Google AI Studio"
        default: return "Responses API"
        }
    }
    var discoversModels: Bool { automaticModelDiscovery ?? models.isEmpty }
    var policyLabel: String {
        switch proxy.mode {
        case "direct": return "强制直连"
        case "system": return "系统代理"
        default: return "指定代理"
        }
    }
    var activeConversationWindowSeconds: Int { active_conversation_window_seconds ?? 15 }
    static func newOfficial() -> Source {
        var s = Source(); s.kind = "official"; s.name = "官方账号"; s.base_url = "https://chatgpt.com/backend-api/codex"; s.proxy.mode = "explicit"; return s
    }
    static func newOpenAI() -> Source {
        var s = Source()
        s.kind = "openai"
        s.name = "OpenAI API Platform"
        s.base_url = "https://api.openai.com/v1"
        s.proxy.mode = "direct"
        s.automaticModelDiscovery = true
        return s
    }
    static func newGoogle() -> Source {
        var s = Source()
        s.kind = "google"
        s.name = "Google AI Studio"
        s.base_url = "https://generativelanguage.googleapis.com/v1beta"
        s.proxy.mode = "direct"
        s.automaticModelDiscovery = true
        return s
    }
    func validate() throws {
        if let limit = max_active_conversations, !(1...1024).contains(limit) {
            throw AppError.message("活跃对话上限须为 1–1024 的整数。")
        }
        if !(1...300).contains(activeConversationWindowSeconds) {
            throw AppError.message("空闲释放时间须为 1–300 秒的整数。")
        }
        if let threshold = balanceWarningThreshold, !threshold.isFinite || threshold < 0 {
            throw AppError.message("预警余额须为大于或等于 0 的金额。")
        }
        guard !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw AppError.message("请填写来源名称。") }
        guard let u = URLComponents(string: base_url), ["http", "https"].contains(u.scheme?.lowercased() ?? ""), u.host != nil, u.user == nil, u.password == nil, u.query == nil, u.fragment == nil else { throw AppError.message("来源地址须为不含账号、密码、查询参数的 HTTP 或 HTTPS 地址。") }
        guard !official || base_url.trimmingCharacters(in: CharacterSet(charactersIn: "/")) == "https://chatgpt.com/backend-api/codex" else { throw AppError.message("官方来源必须使用官方 Codex 地址。") }
        guard ["api", "official", "google", "openai"].contains(kind),
              ["direct", "system", "explicit"].contains(proxy.mode) else { throw AppError.message("来源类型或网络策略无效。") }
        guard !official || proxy.mode != "direct" else { throw AppError.message("官方账号不能使用强制直连，请使用系统代理或指定代理。") }
        if proxy.mode == "explicit" {
            guard let raw = proxy.url, let p = URLComponents(string: raw), ["http", "https", "socks5", "socks5h"].contains(p.scheme?.lowercased() ?? ""), p.host != nil, let port = p.port, (1...65535).contains(port), p.user == nil, p.password == nil, p.query == nil, p.fragment == nil, p.path.isEmpty || p.path == "/" else { throw AppError.message("请填写有效的代理端口（1–65535）。") }
        }
    }
    func withConversationCapacity(enabled: Bool, limit: String, windowSeconds: String) throws -> Self {
        var source = self
        guard enabled else { source.max_active_conversations = nil; return source }
        let rawLimit = limit.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !rawLimit.isEmpty, rawLimit.allSatisfy(\.isASCII), rawLimit.allSatisfy(\.isNumber),
              let parsedLimit = Int(rawLimit), (1...1024).contains(parsedLimit) else {
            throw AppError.message("活跃对话上限须为 1–1024 的整数。")
        }
        let rawWindow = windowSeconds.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !rawWindow.isEmpty, rawWindow.allSatisfy(\.isASCII), rawWindow.allSatisfy(\.isNumber),
              let parsedWindow = Int(rawWindow), (1...300).contains(parsedWindow) else {
            throw AppError.message("空闲释放时间须为 1–300 秒的整数。")
        }
        source.max_active_conversations = parsedLimit
        source.active_conversation_window_seconds = parsedWindow
        return source
    }
    func localGatewayPayload(secret: JSONValue) throws -> JSONValue {
        var local = self
        local.remote_compaction_v2 = nil
        guard case .object(var fields) = try JSONValue.from(local) else { throw AppError.message("来源配置无效。") }
        fields["secret"] = secret
        return .object(fields)
    }
}

struct WeeklyResetEndpoint: Codable, Equatable, Sendable {
    let baseURL: String
    let proxy: ProxyPolicy

    init(_ source: Source) {
        baseURL = source.base_url
        proxy = source.proxy
    }
}

struct AppSettings: Codable, Sendable {
    var sources: [Source] = []
    var mode = "auto"
    var fixed_source_id: String? = nil
    var port = 17863
    var codexHome = ""
    // Optional for backwards-compatible decoding of existing sources.json files.
    var modelCompaction: [ModelCompactionRule]? = nil
    var modelPolicies: [ModelPolicy]? = nil
    var localCodexAppliedModelSettingsRevision: String? = nil
    var officialLowQuotaPercent: Int? = nil
    var officialQuotaRefreshMinutes: Int? = nil
    var autoResetWeeklyAccounts: [String: WeeklyResetEndpoint]? = nil
    var legacyProviderOrigins: [LegacyProviderOrigin]? = nil
    var degradedContextFallback: Bool? = nil
    var loadBalance: Bool? = nil
    var sourceCooldownEnabled: Bool? = nil
    var idleReturnMinutes: Int? = nil
    var conversationStickyMinutes: Int? = nil
    var upstreamAttempts: Int? = nil
    var upstreamRetryDelaySeconds: Int? = nil
    var historyCache: HistoryCacheSettings? = nil
    var sshRemoteProfiles: [SSHRemoteProfile]? = nil
    var autoExportChatbotEnvironment: Bool? = nil
    var lowQuotaPercent: Int { officialLowQuotaPercent ?? 10 }
    var officialQuotaRefreshInterval: Int { max(officialQuotaRefreshMinutes ?? 30, 1) }
    func weeklyResetEnabled(for source: Source) -> Bool {
        guard source.official, let account = source.account_id, !account.isEmpty else { return false }
        return autoResetWeeklyAccounts?[account] == WeeklyResetEndpoint(source)
    }
    var weeklyResetAccountIDs: [String] {
        guard autoResetWeeklyAccounts?.isEmpty == false else { return [] }
        var ids = Set<String>()
        for source in sources {
            guard let account = source.account_id, weeklyResetEnabled(for: source) else { continue }
            ids.insert(account)
        }
        return ids.sorted()
    }

    var loadBalanceEnabled: Bool { loadBalance ?? false }
    var usesSourceCooldown: Bool { sourceCooldownEnabled ?? true }
    var idleReturnDelay: Int { conversationStickyMinutes ?? 5 }
    var upstreamAttemptLimit: Int { min(max(upstreamAttempts ?? 3, 1), 10) }
    var upstreamRetryDelay: Int { min(max(upstreamRetryDelaySeconds ?? 3, 0), 300) }
    var historyCacheSettings: HistoryCacheSettings { historyCache ?? HistoryCacheSettings() }
    var autoExportChatbotEnvironmentEnabled: Bool { autoExportChatbotEnvironment ?? false }
}

struct HistoryCacheSettings: Codable, Equatable, Sendable {
    var enabled = true
    var maxBytes: Int64 = 5_000_000_000
    static func parse(enabled: Bool, gigabytes: String) throws -> Self {
        guard let value = Double(gigabytes.trimmingCharacters(in: .whitespacesAndNewlines)), value.isFinite,
              (0.064...1000).contains(value) else { throw AppError.message("缓存容量须为 0.064–1000 GB。") }
        return Self(enabled: enabled, maxBytes: Int64((value * 1_000_000_000).rounded()))
    }
}

struct LegacyProviderOrigin: Codable, Equatable, Sendable {
    var provider_id: String
    var source_id: String
    var source_identity: String
    var confirmed = true
}

struct ModelCompactionRule: Codable, Equatable, Sendable {
    var model: String
    var auto_compact_token_limit: Int?
    var context_window: Int?

    static func parse(model: String, threshold: String, window: String, defaultWindow: Int? = nil) throws -> Self {
        let name = model.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name.utf8.count <= 256, !name.contains(where: \.isWhitespace) else { throw AppError.message("请填写不含空白的模型 ID。") }
        let rawThreshold = threshold.trimmingCharacters(in: .whitespacesAndNewlines)
        var limit: Int?
        if !rawThreshold.isEmpty {
            guard let value = Int(rawThreshold), (1...1_000_000_000).contains(value) else { throw AppError.message("模型 \(name) 的压缩阈值须为正整数，最大十亿 Token。") }
            limit = value
        }
        let rawWindow = window.trimmingCharacters(in: .whitespacesAndNewlines)
        var context: Int?
        if !rawWindow.isEmpty {
            guard let value = Int(rawWindow), (2...1_000_000_000).contains(value) else { throw AppError.message("模型 \(name) 的最大输入须为至少 2 Token 的整数，最大十亿 Token。") }
            if let defaultWindow, value > defaultWindow { throw AppError.message("模型 \(name) 的最大输入不能超过默认值 \(defaultWindow.formatted()) Token。") }
            context = value
        }
        if let limit, let effectiveWindow = context ?? defaultWindow, limit > effectiveWindow * 9 / 10 {
            throw AppError.message("模型 \(name) 的压缩阈值不能超过最大输入的 90%。")
        }
        return Self(model: name, auto_compact_token_limit: limit, context_window: context)
    }

    static func validate(_ rules: [Self]) throws {
        guard rules.count <= 200, Set(rules.map(\.model)).count == rules.count else { throw AppError.message("模型 ID 不能重复，最多支持 200 条规则。") }
        for rule in rules { _ = try parse(model: rule.model, threshold: rule.auto_compact_token_limit.map(String.init) ?? "", window: rule.context_window.map(String.init) ?? "") }
    }
}
enum AppError: LocalizedError {
    case message(String)
    var errorDescription: String? { switch self { case .message(let text): return text } }
}
struct MetadataStore: Sendable {
    let directory: URL
    var file: URL { directory.appendingPathComponent("sources.json") }
    func load() throws -> AppSettings {
        guard FileManager.default.fileExists(atPath: file.path) else { return AppSettings() }
        return try JSONDecoder().decode(AppSettings.self, from: Data(contentsOf: file))
    }
    func save(_ settings: AppSettings) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: directory.path)
        let data = try JSONEncoder().encode(settings)
        // Set permissions on a private temporary file before atomic rename.
        let temp = directory.appendingPathComponent(".metadata-\(UUID().uuidString)")
        guard FileManager.default.createFile(atPath: temp.path, contents: data, attributes: [.posixPermissions: 0o600]) else { throw AppError.message("无法写入来源设置。") }
        defer { try? FileManager.default.removeItem(at: temp) }
        guard rename(temp.path, file.path) == 0 else { throw AppError.message("无法原子保存来源设置。") }
    }
}
func countLabel(_ value: JSONValue) -> String { value.number.map { Int($0).formatted() } ?? "未知" }
func timestampLabel(_ value: JSONValue) -> String {
    guard let seconds = value.number else { return "未知" }
    return Date(timeIntervalSince1970: seconds).formatted(date: .abbreviated, time: .shortened)
}
func healthLabel(_ value: String?) -> String {
    switch value { case "ready": return "可用"; case "cooldown": return "冷却中"; case "exhausted": return "额度耗尽"; case "auth_required": return "需要登录"; case "proxy_error": return "代理故障"; default: return "等待状态" }
}

extension Source {
    func hasSameOfficialBinding(as other: Source) -> Bool {
        official && other.official && account_id == other.account_id && base_url == other.base_url && proxy == other.proxy
    }
    func matchesOfficialStatus(_ live: JSONValue) -> Bool {
        guard official, let account = account_id, !account.isEmpty else { return false }
        return live["id"].string == id && live["kind"].string == "official" && live["account_id"].string == account
            && live["base_url"].string == base_url && live["proxy"]["mode"].string == proxy.mode
            && live["proxy"]["url"].string == proxy.url
    }

    // Editors may hold a snapshot across an OAuth callback; editable fields never own identity.
    func preservingOfficialIdentity(current: Source?, live: JSONValue) -> Source {
        guard official else { return self }
        var edited = self
        edited.account_id = current?.account_id ?? live["account_id"].string
        return edited
    }
    func sameConfiguration(as other: Source) -> Bool {
        var first = self; var second = other
        first.account_id = nil; second.account_id = nil
        return first == second
    }
}

enum ConfigConnectionPolicy {
    static func requireCurrentPort(saved: Int, live: Double?) throws {
        guard let live, Int(live) == saved else { throw AppError.message("本地端口尚未生效。请重新启动 Codexpress，再预览并接管连接；恢复接管前连接仍可操作。") }
    }
}


enum OfficialCredentialMirror {
    static func requireDurable(_ value: JSONValue?) throws -> JSONValue {
        guard let value, value["access_token"].string?.isEmpty == false,
              value["account_id"].string?.isEmpty == false else { throw AppError.message("官方凭据尚未完整保存，请重新登录。") }
        return value
    }
    static func mergedSources(_ sources: [Source], response: JSONValue, snapshot: CredentialSnapshot) throws -> [Source] {
        var next = sources
        // An IPC result is an update notification only. Its secret may already be superseded.
        for item in response["updated_secrets"].array {
            guard let id = item["source_id"].string, let index = next.firstIndex(where: { $0.id == id && $0.official }) else { continue }
            let durable = try requireDurable(snapshot.load(id))
            next[index].account_id = durable["account_id"].string
        }
        return next
    }
}
