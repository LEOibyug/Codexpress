import Combine
import CryptoKit
import Foundation
import Darwin

struct RemoteUserLimits: Codable, Equatable {
    let maxConcurrentRequests: Int?
    let rpm: Int?
    let dailyUSD: Double?
    let monthlyUSD: Double?
    let totalUSD: Double?
    let dailyTokens: UInt64?
    let monthlyTokens: UInt64?

    enum CodingKeys: String, CodingKey {
        case maxConcurrentRequests = "max_concurrent_requests"
        case rpm
        case dailyUSD = "daily_usd"
        case monthlyUSD = "monthly_usd"
        case totalUSD = "total_usd"
        case dailyTokens = "daily_tokens"
        case monthlyTokens = "monthly_tokens"
    }
}

struct RemoteUserTotals: Codable, Equatable {
    let dailyUSD: Double
    let monthlyUSD: Double
    let totalUSD: Double
    let dailyTokens: UInt64
    let monthlyTokens: UInt64
    let totalTokens: UInt64

    enum CodingKeys: String, CodingKey {
        case dailyUSD = "daily_usd"
        case monthlyUSD = "monthly_usd"
        case totalUSD = "total_usd"
        case dailyTokens = "daily_tokens"
        case monthlyTokens = "monthly_tokens"
        case totalTokens = "total_tokens"
    }
}

struct RemoteUserProfile: Codable, Equatable {
    let id: String
    let name: String
    let enabled: Bool
    let expiresAt: UInt64?
    let expired: Bool
    let limits: RemoteUserLimits
    let activeRequests: Int
    let totals: RemoteUserTotals
    let dayStart: UInt64
    let nextDayStart: UInt64
    let monthStart: UInt64
    let nextMonthStart: UInt64
    let timezoneOffsetMinutes: Int
    let quotaExceededReason: String?
    let showSources: Bool

    var quotaExceeded: Bool { quotaExceededReason != nil }

    enum CodingKeys: String, CodingKey {
        case id, name, enabled
        case expiresAt = "expires_at"
        case expired, limits
        case activeRequests = "active_requests"
        case totals
        case dayStart = "day_start"
        case nextDayStart = "next_day_start"
        case monthStart = "month_start"
        case nextMonthStart = "next_month_start"
        case timezoneOffsetMinutes = "timezone_offset_minutes"
        case quotaExceededReason = "quota_exceeded"
        case showSources = "show_sources"
    }

    init(
        id: String,
        name: String,
        enabled: Bool,
        expiresAt: UInt64?,
        expired: Bool,
        limits: RemoteUserLimits,
        activeRequests: Int,
        totals: RemoteUserTotals,
        dayStart: UInt64,
        nextDayStart: UInt64,
        monthStart: UInt64,
        nextMonthStart: UInt64,
        timezoneOffsetMinutes: Int,
        quotaExceededReason: String? = nil,
        showSources: Bool = false
    ) {
        self.id = id
        self.name = name
        self.enabled = enabled
        self.expiresAt = expiresAt
        self.expired = expired
        self.limits = limits
        self.activeRequests = activeRequests
        self.totals = totals
        self.dayStart = dayStart
        self.nextDayStart = nextDayStart
        self.monthStart = monthStart
        self.nextMonthStart = nextMonthStart
        self.timezoneOffsetMinutes = timezoneOffsetMinutes
        self.quotaExceededReason = quotaExceededReason
        self.showSources = showSources
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        enabled = try c.decode(Bool.self, forKey: .enabled)
        expiresAt = try c.decodeIfPresent(UInt64.self, forKey: .expiresAt)
        expired = try c.decode(Bool.self, forKey: .expired)
        limits = try c.decode(RemoteUserLimits.self, forKey: .limits)
        activeRequests = try c.decode(Int.self, forKey: .activeRequests)
        totals = try c.decode(RemoteUserTotals.self, forKey: .totals)
        dayStart = try c.decode(UInt64.self, forKey: .dayStart)
        nextDayStart = try c.decode(UInt64.self, forKey: .nextDayStart)
        monthStart = try c.decode(UInt64.self, forKey: .monthStart)
        nextMonthStart = try c.decode(UInt64.self, forKey: .nextMonthStart)
        timezoneOffsetMinutes = try c.decode(Int.self, forKey: .timezoneOffsetMinutes)
        showSources = try c.decodeIfPresent(Bool.self, forKey: .showSources) ?? false
        if let reason = (try? c.decodeIfPresent(String.self, forKey: .quotaExceededReason)) ?? nil {
            quotaExceededReason = reason.isEmpty ? nil : reason
        } else if (try? c.decodeIfPresent(Bool.self, forKey: .quotaExceededReason)) == true {
            quotaExceededReason = "quota_exceeded"
        } else {
            quotaExceededReason = nil
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(name, forKey: .name)
        try c.encode(enabled, forKey: .enabled)
        try c.encodeIfPresent(expiresAt, forKey: .expiresAt)
        try c.encode(expired, forKey: .expired)
        try c.encode(limits, forKey: .limits)
        try c.encode(activeRequests, forKey: .activeRequests)
        try c.encode(totals, forKey: .totals)
        try c.encode(dayStart, forKey: .dayStart)
        try c.encode(nextDayStart, forKey: .nextDayStart)
        try c.encode(monthStart, forKey: .monthStart)
        try c.encode(nextMonthStart, forKey: .nextMonthStart)
        try c.encode(timezoneOffsetMinutes, forKey: .timezoneOffsetMinutes)
        try c.encode(quotaExceededReason, forKey: .quotaExceededReason)
        try c.encode(showSources, forKey: .showSources)
    }
}

struct RemoteUserSnapshot: Codable, Equatable {
    let instanceID: String
    let version: String
    let user: RemoteUserProfile
    // 不上网、不落盘：即使两个地址报告相同实例和用户，也不能互用旧会话状态。
    var loadID: UUID? = nil
    var runtime: JSONValue? = nil
    var visibleRuntime: JSONValue? { user.showSources ? runtime : nil }

    enum CodingKeys: String, CodingKey {
        case instanceID = "instance_id", version, user, runtime
    }
}

private struct RemoteUserStatus: Decodable {
    let instanceID: String
    let protocolVersion: Int
    let scope: String?
    let version: String
    let capabilities: [String]?
    let user: RemoteUserProfile
    let runtime: JSONValue?

    enum CodingKeys: String, CodingKey {
        case instanceID = "instance_id"
        case protocolVersion = "protocol"
        case scope, version, capabilities, user, runtime
    }
}

private struct RemoteManagementError: LocalizedError {
    let message: String
    let invalidatesIdentity: Bool
    var errorDescription: String? { message }
    init(_ message: String, invalidatesIdentity: Bool = false) {
        self.message = message
        self.invalidatesIdentity = invalidatesIdentity
    }
}

struct RemoteManagementFile {
    let directory: URL
    var name = "remote-management.json"
    private var unsafe: RemoteManagementError { RemoteManagementError("无法安全读写远端连接配置。请检查目录权限和文件类型。") }

    // 按目录描述符创建缺少的层级；不通过任何路径分量上的符号链接创建配置。
    private func openDirectory(_ url: URL, create: Bool) throws -> Int32 {
        let flags = O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC
        let existing = open(url.path, flags)
        if existing >= 0 { return existing }
        guard errno == ENOENT else { throw unsafe }
        guard create else { throw CocoaError(.fileReadNoSuchFile) }
        let parent = try openDirectory(url.deletingLastPathComponent(), create: true)
        defer { close(parent) }
        let leaf = url.lastPathComponent
        guard mkdirat(parent, leaf, 0o700) == 0 || errno == EEXIST else { throw unsafe }
        let fd = openat(parent, leaf, flags)
        guard fd >= 0 else { throw unsafe }
        return fd
    }

    private func directoryFD(create: Bool) throws -> Int32 {
        let fd = try openDirectory(directory, create: create)
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == geteuid(),
              !create || info.st_mode & 0o7777 == 0o700 || fchmod(fd, 0o700) == 0 else {
            close(fd); throw unsafe
        }
        return fd
    }

    private func isPrivateFile(_ info: stat) -> Bool {
        (info.st_mode & S_IFMT) == S_IFREG && info.st_mode & 0o7777 == 0o600 && info.st_nlink == 1 && info.st_uid == geteuid()
    }

    func read() throws -> Data {
        let dir = try directoryFD(create: false)
        defer { close(dir) }
        let fd = openat(dir, name, O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC)
        if fd < 0, errno == ENOENT { throw CocoaError(.fileReadNoSuchFile) }
        guard fd >= 0 else { throw unsafe }
        defer { close(fd) }
        var info = stat()
        guard fstat(dir, &info) == 0, info.st_mode & 0o7777 == 0o700,
              fstat(fd, &info) == 0, isPrivateFile(info) else { throw unsafe }
        return try FileHandle(fileDescriptor: fd, closeOnDealloc: false).readToEnd() ?? Data()
    }

    func replace(with data: Data) throws {
        let dir = try directoryFD(create: true)
        defer { close(dir) }
        var info = stat()
        if fstatat(dir, name, &info, AT_SYMLINK_NOFOLLOW) == 0 {
            guard isPrivateFile(info) else { throw unsafe }
        } else if errno != ENOENT { throw unsafe }
        let temp = ".remote-management-\(UUID().uuidString)"
        let fd = openat(dir, temp, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw unsafe }
        defer { close(fd); unlinkat(dir, temp, 0) }
        guard fchmod(fd, 0o600) == 0, fstat(fd, &info) == 0, isPrivateFile(info) else { throw unsafe }
        try FileHandle(fileDescriptor: fd, closeOnDealloc: false).write(contentsOf: data)
        guard fsync(fd) == 0, renameat(dir, temp, dir, name) == 0 else { throw unsafe }
    }
}

private final class RemoteManagementHTTP: NSObject, URLSessionTaskDelegate {
    static let session: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.urlCredentialStorage = nil
        config.httpCookieStorage = nil
        config.httpShouldSetCookies = false
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 15
        config.timeoutIntervalForResource = 30
        return URLSession(configuration: config, delegate: RemoteManagementHTTP(), delegateQueue: nil)
    }()

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

@MainActor
final class RemoteGatewayManagement: ObservableObject {
    @Published private(set) var remoteSelected = false
    @Published private(set) var endpoint = ""
    @Published private(set) var version: String?
    @Published private(set) var userSnapshot: RemoteUserSnapshot?
    @Published private(set) var legacyTokenMigrationRequired = false
    @Published private(set) var capabilities = Set<String>()
    var targetGeneration: UUID { targetID }
    private enum Activity { case idle, refreshing, exclusive }
    @Published private var activity: Activity = .idle
    var busy: Bool { activity != .idle }
    var targetSwitchBlocked: Bool { activity == .exclusive }
    @Published private(set) var message: String?
    @Published private(set) var fetchedAt: Date?
    @Published private(set) var ompMessage: String?

    private static let legacyTokenPrompt = "已保存的旧版管理令牌不再适用于远端模式。请切换为管理员分配的用户密钥（cxu-）重新连接。"

    private struct Profile: Codable {
        let endpoint: String
        let instanceID: String
        let userID: String?
        let token: String
        let binding: String
    }
    private struct Selection: Codable {
        let remoteSelected: Bool
        let profile: Profile?
        var ompIssuanceAttempts: Set<String>?
    }

    private let file: RemoteManagementFile
    private let integrations: GatewayIntegrationFiles
    typealias Transport = @MainActor (URLRequest) async throws -> (Data, URLResponse)
    private let send: Transport
    private var profile: Profile?
    private var ompIssuanceAttempts = Set<String>()
    private var operationID = UUID()
    private var targetID = UUID()
    private var refreshTask: Task<Void, Never>?
    private var monitoring = false
    private var pollTimer: Timer?

    convenience init(directory: URL) {
        self.init(directory: directory) { request in
            try await RemoteManagementHTTP.session.data(for: request)
        }
    }

    init(directory: URL, send: @escaping Transport) {
        self.file = RemoteManagementFile(directory: directory)
        self.integrations = GatewayIntegrationFiles(directory: directory)
        self.send = send
        do {
            let selection = try JSONDecoder().decode(Selection.self, from: file.read())
            if let saved = selection.profile {
                let validBinding = saved.binding == binding(endpoint: saved.endpoint, instance: saved.instanceID, userID: saved.userID)
                    || (saved.userID == nil && saved.binding == legacyBinding(endpoint: saved.endpoint, instance: saved.instanceID))
                guard try Self.root(saved.endpoint).absoluteString == saved.endpoint, !saved.instanceID.isEmpty, validBinding else {
                    throw RemoteManagementError("远端配置无效。")
                }
                profile = saved
                endpoint = saved.endpoint
                ompIssuanceAttempts = selection.ompIssuanceAttempts ?? []
                if !saved.token.hasPrefix("cxu-") {
                    remoteSelected = selection.remoteSelected
                    legacyTokenMigrationRequired = true
                    message = Self.legacyTokenPrompt
                    if remoteSelected {
                        do { try integrations.invalidate() }
                        catch { message = "已保存的旧版管理令牌不再适用，且共享文件无法停用。请检查状态目录权限并更换用户密钥。" }
                    }
                    return
                }
            } else if selection.remoteSelected {
                throw RemoteManagementError("缺少远端配置。")
            }
            remoteSelected = selection.remoteSelected
            ompIssuanceAttempts = selection.ompIssuanceAttempts ?? []
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            // 初次启动不创建连接配置。
        } catch {
            remoteSelected = true
            message = "无法读取远端连接配置。请重新输入用户密钥连接，或手动切换到本地。"
            do { try integrations.invalidate() }
            catch { message = "远端配置和共享文件均不可用。请检查状态目录权限后重新选择网关。" }
            return
        }
        do {
            if remoteSelected, let profile {
                try integrations.selectRemote(endpoint: profile.endpoint, instanceID: profile.instanceID, userID: profile.userID)
            } else {
                try integrations.selectLocal()
            }
        } catch { message = "无法初始化网关共享文件。请检查状态目录权限后重新选择网关。" }
    }

    func startMonitoring() {
        guard !monitoring else { return }
        monitoring = true
        if remoteSelected, !legacyTokenMigrationRequired {
            schedulePolling()
            Task { if monitoring { await refresh() } }
        }
    }

    // Run-loop ticks do not wait for the preceding network request. A slow request is joined, not duplicated.
    private func schedulePolling() {
        guard monitoring, pollTimer == nil, remoteSelected, !legacyTokenMigrationRequired, profile != nil else { return }
        let timer = Timer(timeInterval: 30, repeats: true) { [weak self] _ in
            Task { @MainActor in if let self, self.monitoring { await self.refresh() } }
        }
        RunLoop.main.add(timer, forMode: .common)
        pollTimer = timer
    }

    func stopMonitoring() {
        monitoring = false
        pollTimer?.invalidate(); pollTimer = nil
        supersede()
        activity = .idle
    }

    @discardableResult
    func selectLocal() -> Bool {
        supersede()
        activity = .idle
        do {
            if remoteSelected {
                try invalidateSharedTarget()
                try persist(remote: false, profile: profile)
            }
            remoteSelected = false
            legacyTokenMigrationRequired = false
            pollTimer?.invalidate(); pollTimer = nil
            targetID = UUID()
            userSnapshot = nil
            fetchedAt = nil
            version = nil
            ompMessage = nil
            try integrations.selectLocal()
            message = nil
            return true
        } catch {
            userSnapshot = nil
            version = nil
            message = "连接配置或共享文件保存失败。请检查状态目录权限后重试。"
            return false
        }
    }

    @discardableResult
    func connect(url: String, token: String) async -> Bool {
        await perform(begin()) { id in
            let root = try Self.root(url)
            try Self.validateUserToken(token)
            let status = try await self.load(root, token: token, expectingInstance: nil, expectingUser: nil, id: id)
            try self.check(id)
            let next = Profile(
                endpoint: root.absoluteString,
                instanceID: status.instanceID,
                userID: status.user.id,
                token: token,
                binding: self.binding(endpoint: root.absoluteString, instance: status.instanceID, userID: status.user.id)
            )
            try self.adopt(next)
            try await self.accept(status, id: id)
        }
    }

    @discardableResult
    func selectRemote() async -> Bool {
        if let refreshTask {
            let id = operationID
            await refreshTask.value
            return operationID == id && userSnapshot != nil
        }
        return await restore(begin())
    }

    private func restore(_ operation: UUID, retryOMP: Bool = false) async -> Bool {
        await perform(operation, checkingSelection: true) { id in
            guard let profile = self.profile else { throw RemoteManagementError("请先输入远端地址和用户密钥。") }
            if !profile.token.hasPrefix("cxu-") {
                self.legacyTokenMigrationRequired = true
                if !self.remoteSelected { self.remoteSelected = true }
                try? self.integrations.invalidate()
                throw RemoteManagementError(Self.legacyTokenPrompt)
            }
            let root = try Self.root(profile.endpoint)
            let status = try await self.load(
                root,
                token: profile.token,
                expectingInstance: profile.instanceID,
                expectingUser: profile.userID,
                id: id
            )
            try self.check(id)
            if !self.remoteSelected { try self.adopt(profile) }
            try await self.accept(status, id: id, retryOMP: retryOMP)
        }
    }

    private func adopt(_ next: Profile) throws {
        let changingTarget = !remoteSelected || profile?.binding != next.binding
        if changingTarget { try invalidateSharedTarget() }
        try persist(remote: true, profile: next)
        if changingTarget {
            targetID = UUID()
            userSnapshot = nil
            fetchedAt = nil
            version = nil
            ompMessage = nil
        }
        profile = next
        endpoint = next.endpoint
        remoteSelected = true
        legacyTokenMigrationRequired = false
        schedulePolling()
    }

    private func invalidateSharedTarget() throws {
        capabilities.removeAll()
        try integrations.invalidate()
    }

    func refresh() async {
        if let refreshTask { await refreshTask.value; return }
        guard remoteSelected, profile != nil, !busy else { return }
        let id = begin(.refreshing)
        let task = Task {
            _ = await restore(id)
            if operationID == id { refreshTask = nil }
        }
        refreshTask = task
        await task.value
    }

    func retryOMP() async {
        guard remoteSelected, ompMessage != nil, !busy else { return }
        _ = await restore(begin(), retryOMP: true)
    }

    private func accept(_ status: RemoteUserStatus, id: UUID, retryOMP: Bool = false) async throws {
        try check(id)
        guard let profile, remoteSelected, profile.instanceID == status.instanceID,
              profile.userID == nil || profile.userID == status.user.id else { throw CancellationError() }
        let verified = RemoteUserSnapshot(
            instanceID: status.instanceID,
            version: status.version,
            user: status.user,
            loadID: targetID,
            runtime: status.user.showSources ? status.runtime : nil
        )
        userSnapshot = verified
        capabilities = Set(status.capabilities ?? [])
        version = status.version
        legacyTokenMigrationRequired = false
        let now = Date()
        fetchedAt = now
        do {
            try integrations.selectRemote(endpoint: profile.endpoint, instanceID: profile.instanceID, userID: status.user.id)
        } catch {
            message = "远端状态已更新，但无法保存共享目标。请检查状态目录权限并刷新。"
            return
        }
        do {
            try integrations.publish(user: verified, fetchedAt: now)
        } catch {
            message = "远端状态已更新，但共享快照未更新。请检查状态目录权限并刷新。"
        }
        let root = try Self.root(profile.endpoint)
        if capabilities.contains("apikey.list") {
            let failure = await integrations.selectOMPAPIKey(endpoint: profile.endpoint, instanceID: profile.instanceID,
                                                             userID: status.user.id) {
                try await self.fetchAPIKeys(root, profile: profile, userID: status.user.id)
            } check: { key in
                try self.check(id)
                return try await self.probeOMP(root, key: key)
            }
            try check(id)
            ompMessage = failure
            return
        }
        struct ListedDevice: Decodable { let id: String }
        let failure = await integrations.prepareOMP(endpoint: profile.endpoint, instanceID: profile.instanceID,
                                                    userID: status.user.id, renew: retryOMP) { savedID in
            let devices: [ListedDevice] = try await self.request(root, path: "user/v1/devices", token: profile.token, body: nil, id: id)
            return devices.contains { $0.id == savedID }
        } issue: {
            try self.check(id)
            // Record intent before the non-idempotent POST, even across target switches and restarts.
            if self.ompIssuanceAttempts.insert(profile.binding).inserted {
                do { try self.persist(remote: true, profile: profile) }
                catch { self.ompIssuanceAttempts.remove(profile.binding); throw error }
            } else if !retryOMP { throw RemoteManagementError("需要手动确认后再签发。") }
            self.activity = .exclusive
            struct Device: Decodable { let id: String; let key: String }
            let device: Device = try await self.request(
                root,
                path: "user/v1/devices",
                token: profile.token,
                body: Data(#"{"name":"OMP on Mac"}"#.utf8),
                method: "POST",
                id: id
            )
            try self.check(id)
            guard device.key != profile.token else { throw RemoteManagementError("设备凭据无效。") }
            return (device.id, device.key)
        }
        try check(id)
        ompMessage = failure
    }

    func apiKeys(for target: RemoteUserSnapshot) async throws -> [RemoteUserAPIKey] {
        guard let profile, remoteSelected, target.loadID == targetID,
              target.instanceID == profile.instanceID, userSnapshot?.user.id == target.user.id else { throw CancellationError() }
        let keys = try await fetchAPIKeys(try Self.root(profile.endpoint), profile: profile, userID: target.user.id)
        guard remoteSelected, target.loadID == targetID, self.profile?.binding == profile.binding else { throw CancellationError() }
        return keys
    }

    private func fetchAPIKeys(_ root: URL, profile: Profile, userID: String) async throws -> [RemoteUserAPIKey] {
        struct Bundle: Decodable {
            let instance_id: String
            let user_id: String
            let keys: [RemoteUserAPIKey]
        }
        let bundle: Bundle = try await exchange(root, path: "user/v1/api-keys", token: profile.token, body: nil, method: "GET")
        guard bundle.instance_id == profile.instanceID, bundle.user_id == userID,
              bundle.keys.count <= 100, Set(bundle.keys.map(\.id)).count == bundle.keys.count else {
            throw RemoteManagementError("API 密钥与当前用户或网关不符。")
        }
        return bundle.keys
    }

    private func probeOMP(_ root: URL, key: String) async throws -> Bool {
        let url = root.appendingPathComponent("omp/v1/capabilities")
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        request.httpShouldHandleCookies = false
        request.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization")
        let (data, response) = try await send(request)
        guard let http = response as? HTTPURLResponse, http.url == url else { throw URLError(.badServerResponse) }
        if http.statusCode == 401 || http.statusCode == 403 { return false }
        struct Capabilities: Decodable { let websocket: Bool }
        guard http.statusCode == 200, (try? JSONDecoder().decode(Capabilities.self, from: data)) != nil else {
            throw URLError(.badServerResponse)
        }
        return true
    }

    func ingressKeys(for target: RemoteUserSnapshot) throws -> RemoteIngressKeys {
        guard remoteSelected, target.loadID == targetID, let profile,
              target.instanceID == profile.instanceID,
              profile.userID == nil || profile.userID == target.user.id,
              userSnapshot?.user.id == target.user.id else { throw CancellationError() }
        return RemoteIngressKeys(directory: file.directory, endpoint: profile.endpoint, instance: profile.instanceID, userID: target.user.id)
    }

    /// Calls a user-scoped `/user/v1/operations/{name}` endpoint without sending `revision`.
    func operation(_ name: String, payload: JSONValue = .object([:]), on target: RemoteUserSnapshot) async throws -> JSONValue {
        func matchesTarget() -> Bool {
            remoteSelected && target.loadID == targetID && profile?.instanceID == target.instanceID
                && (profile?.userID == nil || profile?.userID == target.user.id)
                && userSnapshot?.instanceID == target.instanceID
                && userSnapshot?.user.id == target.user.id
        }
        guard matchesTarget(), let profile else { throw RemoteManagementError("远端连接状态已变更，请刷新后重新操作。") }
        guard capabilities.contains(name), !name.isEmpty, name.count <= 64,
              name.utf8.allSatisfy({ (97...122).contains($0) || $0 == 46 || $0 == 95 }) else {
            throw RemoteManagementError("当前网关不支持此操作。")
        }
        let body = try JSONEncoder().encode(JSONValue.object([
            "instance_id": .string(target.instanceID),
            "payload": payload,
        ]))
        try Task.checkCancellation()
        let result: JSONValue
        do {
            result = try await exchange(try Self.root(profile.endpoint), path: "user/v1/operations/\(name)", token: profile.token, body: body, method: "POST")
        } catch {
            guard matchesTarget() else { throw CancellationError() }
            if let failure = error as? RemoteManagementError { throw failure }
            throw RemoteManagementError("未收到网关确认。请先刷新核对结果，不要直接重复提交。")
        }
        guard remoteSelected, targetID == target.loadID, self.profile?.instanceID == target.instanceID,
              self.profile?.userID == nil || self.profile?.userID == target.user.id else { throw CancellationError() }
        if name == "device.issue", result["key"].string == profile.token { throw RemoteManagementError("设备密钥无效。") }
        try Task.checkCancellation()
        return result
    }

    private func supersede() {
        refreshTask?.cancel()
        refreshTask = nil
        operationID = UUID()
    }

    private func begin(_ next: Activity = .exclusive) -> UUID {
        supersede()
        activity = next
        message = nil
        return operationID
    }

    private func perform(_ id: UUID, checkingSelection: Bool = false, _ action: (UUID) async throws -> Void) async -> Bool {
        guard operationID == id else { return false }
        defer { if operationID == id { activity = .idle } }
        do {
            try await action(id)
            return operationID == id
        } catch {
            guard operationID == id else { return false }
            userSnapshot = nil
            version = nil
            let failure = error as? RemoteManagementError
            message = failure?.message ?? "远端操作未完成。请检查连接并刷新。"
            if checkingSelection, remoteSelected, failure?.invalidatesIdentity == true {
                targetID = UUID()
                do { try invalidateSharedTarget() }
                catch { message = "远端身份未通过验证，且共享文件无法停用。请检查状态目录权限并重新连接。" }
            }
            return false
        }
    }

    private func check(_ id: UUID) throws {
        guard id == operationID, !Task.isCancelled else { throw CancellationError() }
    }

    private func legacyBinding(endpoint: String, instance: String) -> String {
        let identity = [file.directory.path, endpoint, instance].joined(separator: "\0")
        return Data(SHA256.hash(data: Data(identity.utf8))).base64EncodedString()
    }

    // 防止只改地址、实例、用户或搬动配置目录后把原密钥交给另一个目标；文件本身依靠所有者权限保护。
    private func binding(endpoint: String, instance: String, userID: String?) -> String {
        let identity = [file.directory.path, endpoint, instance, userID ?? ""].joined(separator: "\0")
        return Data(SHA256.hash(data: Data(identity.utf8))).base64EncodedString()
    }

    private func persist(remote: Bool, profile: Profile?) throws {
        let data = try JSONEncoder().encode(Selection(remoteSelected: remote, profile: profile, ompIssuanceAttempts: ompIssuanceAttempts))
        try file.replace(with: data)
    }

    private static func validateUserToken(_ token: String) throws {
        guard !token.isEmpty, token.utf8.allSatisfy({ (33...126).contains($0) }) else {
            throw RemoteManagementError("请输入有效的用户密钥（cxu-）。")
        }
        if token.hasPrefix("cxr-") {
            throw RemoteManagementError("这是设备推理密钥（cxr-），请输入管理员分配的用户密钥（cxu-）。")
        }
        if !token.hasPrefix("cxu-") {
            throw RemoteManagementError("请使用管理员分配的用户密钥（cxu-）。远端后台管理已迁移至独立 Web 管理台。")
        }
    }

    private static func root(_ text: String) throws -> URL {
        let invalid = RemoteManagementError("请输入 HTTPS 根地址，不含账号、密码、路径、查询参数或片段。")
        guard text.utf8.allSatisfy({ (33...126).contains($0) }), !text.contains("%"), !text.contains("\\"),
              let url = URL(string: text, encodingInvalidCharacters: false),
              var parts = URLComponents(url: url, resolvingAgainstBaseURL: false), parts.scheme?.lowercased() == "https",
              let host = parts.host, !host.isEmpty, parts.user == nil, parts.password == nil,
              parts.query == nil, parts.fragment == nil, parts.path == "" || parts.path == "/" else { throw invalid }
        let authority = text.dropFirst("https://".count).prefix { $0 != "/" }
        if authority.last != "]", let colon = authority.lastIndex(of: ":") {
            let port = authority[authority.index(after: colon)...]
            guard port.utf8.allSatisfy({ (48...57).contains($0) }), let value = Int(port),
                  (1...65535).contains(value), parts.port == value else { throw invalid }
        }
        parts.scheme = "https"
        parts.host = host.lowercased()
        if parts.port == 443 { parts.port = nil }
        parts.path = ""
        guard let root = parts.url else { throw invalid }
        return root
    }

    private func load(_ root: URL, token: String, expectingInstance: String?, expectingUser: String?, id: UUID) async throws -> RemoteUserStatus {
        let status: RemoteUserStatus = try await request(root, path: "user/v1/status", token: token, body: nil, id: id)
        try check(id)
        if expectingInstance == nil, remoteSelected, let profile, profile.endpoint == root.absoluteString,
           profile.instanceID != status.instanceID || (profile.userID != nil && profile.userID != status.user.id) {
            targetID = UUID()
            userSnapshot = nil
            version = nil
            try invalidateSharedTarget()
        }
        guard status.protocolVersion == 1, status.scope == "user" else {
            throw RemoteManagementError("此网关不支持协议 1 的用户态接入。", invalidatesIdentity: true)
        }
        guard !status.version.isEmpty, !status.instanceID.isEmpty, !status.user.id.isEmpty,
              expectingInstance == nil || expectingInstance == status.instanceID,
              expectingUser == nil || expectingUser == status.user.id else {
            throw RemoteManagementError("远端实例或用户身份与已保存配置不符。请核实后重新连接。", invalidatesIdentity: true)
        }
        return status
    }

    private func request<T: Decodable>(_ root: URL, path: String, token: String, body: Data?, method: String = "GET", id: UUID) async throws -> T {
        try check(id)
        let value: T = try await exchange(root, path: path, token: token, body: body, method: method)
        try check(id)
        return value
    }

    private func exchange<T: Decodable>(_ root: URL, path: String, token: String, body: Data?, method: String) async throws -> T {
        try Self.validateUserToken(token)
        var request = URLRequest(url: root.appendingPathComponent(path), cachePolicy: .reloadIgnoringLocalCacheData)
        request.httpMethod = method
        request.httpShouldHandleCookies = false
        request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        if let body {
            request.httpBody = body
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, response) = try await send(request)
        guard let http = response as? HTTPURLResponse, http.url == request.url else { throw RemoteManagementError("远端响应地址无效。", invalidatesIdentity: true) }
        switch http.statusCode {
        case 200: break
        case 300..<400: throw RemoteManagementError("远端返回重定向，已拒绝跟随。请使用最终 HTTPS 根地址。", invalidatesIdentity: true)
        case 401: throw RemoteManagementError("远端拒绝当前用户密钥。请核实用户密钥后重新连接。", invalidatesIdentity: true)
        case 403: throw RemoteManagementError("当前用户账号已停用或已过期，暂无法执行此操作。")
        case 409: throw RemoteManagementError("操作条件已变更或设备数已达上限，请刷新后重试。")
        case 404: throw RemoteManagementError("目标不存在，或当前网关不支持此功能。")
        case 413: throw RemoteManagementError("提交的数据超过网关限制。")
        case 429: throw RemoteManagementError("请求过于频繁，请稍后手动刷新。")
        case 400, 422: throw RemoteManagementError("网关拒绝了输入，请检查填写内容和操作条件。")
        default: throw RemoteManagementError("远端请求失败（HTTP \(http.statusCode)）。请刷新后重试。")
        }
        do { return try JSONDecoder().decode(T.self, from: data) }
        catch { throw RemoteManagementError("远端响应格式不兼容。", invalidatesIdentity: true) }
    }
}
