import CryptoKit
import Foundation

struct RemoteUserAPIKey: Decodable, Identifiable {
    let id: String
    let name: String
    let key: String
}

/// Local IPC by atomic file replacement. cmux never opens the file that carries the OMP device key.
@MainActor
final class GatewayIntegrationFiles {
    private struct Target: Codable, Equatable {
        let endpoint: String
        let instanceID: String
        var userID: String?
    }
    private struct Device: Codable {
        let target: Target
        let id: String
        let key: String
    }
    private let directory: URL
    private var target: Target?
    private var generation = UUID()
    private var issuing: UUID?
    private var preferredAPIKeyID: String?

    init(directory: URL) { self.directory = directory }

    private func file(_ name: String) -> RemoteManagementFile {
        RemoteManagementFile(directory: directory, name: name)
    }

    private func write(_ fields: [String: Any], to name: String) throws {
        var document = fields
        document["version"] = 1
        try file(name).replace(with: JSONSerialization.data(withJSONObject: document))
    }

    private static let ompFile = "gateway-integrations.json"
    private static let cmuxFile = "cmux-gateway.json"

    private func reset() {
        target = nil
        generation = UUID()
        issuing = nil
        preferredAPIKeyID = nil
    }

    func invalidate() throws {
        reset()
        // Attempt both even if one consumer has a damaged file.
        let omp = Result { try write(["mode": "unavailable"], to: Self.ompFile) }
        try write(["mode": "unavailable"], to: Self.cmuxFile)
        try omp.get()
    }

    func selectLocal() throws {
        try select(["mode": "local"], target: nil)
    }

    func selectRemote(endpoint: String, instanceID: String, userID: String? = nil) throws {
        let next = Target(endpoint: endpoint, instanceID: instanceID, userID: userID)
        guard next != target else { return }
        try select(fields(next), target: next)
    }

    private func select(_ fields: [String: Any], target next: Target?) throws {
        do {
            try invalidate()
            try write(fields, to: Self.ompFile)
            try write(fields, to: Self.cmuxFile)
            target = next
        } catch {
            try? invalidate()
            throw error
        }
    }

    private func fields(_ target: Target) -> [String: Any] {
        var doc: [String: Any] = ["mode": "remote", "endpoint": target.endpoint, "instance_id": target.instanceID]
        if let userID = target.userID, !userID.isEmpty {
            doc["user_id"] = userID
        }
        return doc
    }

    private func deviceFile(_ target: Target) -> RemoteManagementFile {
        file("omp-device-\(fingerprint(target)).json")
    }

    private func fingerprint(_ target: Target) -> String {
        let identity = Data((target.endpoint + "\0" + target.instanceID + "\0" + (target.userID ?? "")).utf8)
        return SHA256.hash(data: identity).map { String(format: "%02x", $0) }.joined()
    }

    private func validKey(_ key: String) -> Bool {
        key.hasPrefix("cxr-") && key.utf8.count == 68 && key.utf8.dropFirst(4).allSatisfy { (48...57).contains($0) || (97...102).contains($0) || (65...70).contains($0) }
    }

    private func device(for target: Target) throws -> Device? {
        do {
            let device = try JSONDecoder().decode(Device.self, from: deviceFile(target).read())
            guard device.target == target, !device.id.isEmpty, validKey(device.key) else { throw CocoaError(.fileReadCorruptFile) }
            return device
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile { return nil }
    }

    func selectOMPAPIKey(endpoint: String, instanceID: String, userID: String,
                         load: () async throws -> [RemoteUserAPIKey],
                         check: (String) async throws -> Bool) async -> String? {
        let requested = Target(endpoint: endpoint, instanceID: instanceID, userID: userID)
        guard requested == target else { return nil }
        let ticket = generation
        let preference = file("omp-api-key-preference-\(fingerprint(requested)).json")
        let preferred = preferredAPIKeyID ?? (try? JSONDecoder().decode(String.self, from: preference.read()))
            ?? (try? device(for: requested))?.id
        func current() -> Bool { generation == ticket && target == requested && !Task.isCancelled }
        do {
            let keys = try await load()
            guard current() else { return nil }
            let ordered = keys.filter { $0.id == preferred } + keys.filter { $0.id != preferred }
            for item in ordered {
                guard validKey(item.key) else { continue }
                let usable = try await check(item.key)
                guard current() else { return nil }
                guard usable else { continue }
                var publication = fields(requested)
                publication["device_key"] = item.key  // Keep the OMP 0.1.16 publication compatible.
                if preferred != item.id { try preference.replace(with: JSONEncoder().encode(item.id)) }
                try write(publication, to: Self.ompFile)
                preferredAPIKeyID = item.id
                return nil
            }
            try write(fields(requested), to: Self.ompFile)
            return "当前用户没有可用的 API 密钥。请在「API 密钥」中检查或创建密钥。"
        } catch {
            guard current() else { return nil }
            do { try write(fields(requested), to: Self.ompFile) }
            catch { return "无法更新本机 OMP 授权，请检查状态目录权限。" }
            return "暂时无法核验当前用户的 API 密钥，请检查远端连接后刷新。"
        }
    }

    /// The only non-idempotent request here is `issue`. Never retry it in this operation.
    func prepareOMP(endpoint: String, instanceID: String, userID: String? = nil, renew: Bool = false,
                    isRegistered: (String) async throws -> Bool,
                    issue: () async throws -> (id: String, key: String)) async -> String? {
        let requested = Target(endpoint: endpoint, instanceID: instanceID, userID: userID)
        guard requested == target, issuing == nil else { return nil }
        let ticket = generation
        issuing = ticket
        defer { if issuing == ticket { issuing = nil } }
        let issuanceFailure = "OMP 设备凭证未就绪。若签发结果未知，请先核对我的设备后再试。"
        var failure = issuanceFailure
        do {
            let credential: Device
            let saved = try device(for: requested)
            failure = "无法核验 OMP 设备授权，请检查远端连接后刷新。"
            let registered: Bool
            if let saved { registered = try await isRegistered(saved.id) }
            else { registered = false }
            guard generation == ticket, target == requested, !Task.isCancelled else { return nil }
            if let saved, registered {
                credential = saved
            } else {
                if saved != nil {
                    try write(fields(requested), to: Self.ompFile)
                    guard renew else { return "原 OMP 设备已不在当前用户名下。请选择「重试 OMP 接入」重新授权。" }
                }
                failure = issuanceFailure
                let response = try await issue()
                guard generation == ticket, target == requested, !Task.isCancelled else { return nil }
                guard !response.id.isEmpty, validKey(response.key) else { throw CocoaError(.fileReadCorruptFile) }
                credential = Device(target: requested, id: response.id, key: response.key)
                try deviceFile(requested).replace(with: JSONEncoder().encode(credential))
            }
            var omp = fields(requested)
            omp["device_key"] = credential.key
            try write(omp, to: Self.ompFile)
            return nil
        } catch {
            guard generation == ticket, !Task.isCancelled else { return nil }
            do { try write(fields(requested), to: Self.ompFile) }
            catch { return "无法停用本机 OMP 设备凭证，请检查状态目录权限后刷新。" }
            return failure
        }
    }

    func publish(user snapshot: RemoteUserSnapshot, fetchedAt: Date) throws {
        guard let target, target.instanceID == snapshot.instanceID,
              target.userID == nil || target.userID == snapshot.user.id else { return }
        let user = snapshot.user
        var limits: [String: Any] = [:]
        if let v = user.limits.maxConcurrentRequests { limits["max_concurrent_requests"] = v }
        if let v = user.limits.rpm { limits["rpm"] = v }
        if let v = user.limits.dailyUSD { limits["daily_usd"] = v }
        if let v = user.limits.monthlyUSD { limits["monthly_usd"] = v }
        if let v = user.limits.totalUSD { limits["total_usd"] = v }
        if let v = user.limits.dailyTokens { limits["daily_tokens"] = v }
        if let v = user.limits.monthlyTokens { limits["monthly_tokens"] = v }

        var userInfo: [String: Any] = [
            "id": user.id,
            "name": user.name,
            "enabled": user.enabled,
            "expired": user.expired,
            "active_requests": user.activeRequests,
            "timezone_offset_minutes": user.timezoneOffsetMinutes,
            "quota_exceeded": user.quotaExceeded,
            "day_start": user.dayStart,
            "next_day_start": user.nextDayStart,
            "month_start": user.monthStart,
            "next_month_start": user.nextMonthStart,
            "limits": limits,
            "totals": [
                "daily_usd": user.totals.dailyUSD,
                "monthly_usd": user.totals.monthlyUSD,
                "total_usd": user.totals.totalUSD,
                "daily_tokens": user.totals.dailyTokens,
                "monthly_tokens": user.totals.monthlyTokens,
                "total_tokens": user.totals.totalTokens,
            ],
        ]
        if let expiresAt = user.expiresAt { userInfo["expires_at"] = expiresAt }
        if let reason = user.quotaExceededReason { userInfo["quota_exceeded_reason"] = reason }

        var envelope = fields(target)
        envelope["scope"] = "user"
        envelope["show_sources"] = user.showSources
        envelope["user"] = userInfo
        envelope["fetched_at"] = fetchedAt.timeIntervalSince1970
        if let runtime = snapshot.visibleRuntime, case .object = runtime {
            envelope["snapshot"] = Self.projectRuntime(runtime)
        }
        try write(envelope, to: Self.cmuxFile)
    }

    private static func projectRuntime(_ runtime: JSONValue) -> [String: Any] {
        var snapshot = scalars(runtime, strings: ["mode", "fixed_source_id"], numbers: ["inflight"], flags: ["running"])
        snapshot["sources"] = runtime["sources"].array.compactMap { source -> [String: Any]? in
            guard source["id"].string != nil, source["name"].string != nil else { return nil }
            var row = scalars(source, strings: ["id", "name", "kind", "health"],
                              numbers: ["priority", "active_requests", "cooldown_until"], flags: ["enabled", "show_in_cmux"])
            if case .object = source["quota"] {
                var quota = scalars(source["quota"], numbers: ["fetched_at"], flags: ["stale"])
                quota["windows"] = source["quota"]["windows"].array.compactMap { window -> [String: Any]? in
                    guard let name = window["name"].string, ["primary", "secondary"].contains(name) else { return nil }
                    return scalars(window, strings: ["name"], numbers: ["used_percent", "reset_at", "window_seconds", "ref_cost"])
                }
                row["quota"] = quota
            }
            for (key, metric) in [
                ("balance", scalars(source["balance"], strings: ["status", "currency", "scope"], numbers: ["amount", "checked_at", "updated_at", "unknown_spend_requests"], flags: ["stale", "estimated"])),
                ("credits", scalars(source["credits"], numbers: ["available_count", "fetched_at"], flags: ["stale"])),
                ("admission", scalars(source["admission"], numbers: ["remaining_percent", "active_conversations", "account_active_conversations", "capacity_active_conversations", "max_active_conversations"], flags: ["capacity_available", "accepting_new_conversations"]))
            ] where !metric.isEmpty { row[key] = metric }
            return row
        }
        return snapshot
    }

    private static func scalars(_ value: JSONValue, strings: [String] = [], numbers: [String] = [], flags: [String] = []) -> [String: Any] {
        var fields: [String: Any] = [:]
        for key in strings { fields[key] = value[key].string }
        for key in numbers { fields[key] = value[key].number }
        for key in flags { fields[key] = value[key].bool }
        return fields
    }
}
