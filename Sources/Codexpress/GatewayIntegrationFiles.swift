import CryptoKit
import Foundation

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
        let identity = Data((target.endpoint + "\0" + target.instanceID + "\0" + (target.userID ?? "")).utf8)
        let hash = SHA256.hash(data: identity).map { String(format: "%02x", $0) }.joined()
        return file("omp-device-\(hash).json")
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

    /// The only non-idempotent request here is `issue`. Never retry it in this operation.
    func prepareOMP(endpoint: String, instanceID: String, userID: String? = nil, issue: () async throws -> (id: String, key: String)) async -> String? {
        let requested = Target(endpoint: endpoint, instanceID: instanceID, userID: userID)
        guard requested == target, issuing == nil else { return nil }
        let ticket = generation
        issuing = ticket
        defer { if issuing == ticket { issuing = nil } }
        do {
            let credential: Device
            if let saved = try device(for: requested) { credential = saved }
            else {
                let response = try await issue()
                guard generation == ticket, target == requested else { return nil }
                guard !response.id.isEmpty, validKey(response.key) else { throw CocoaError(.fileReadCorruptFile) }
                credential = Device(target: requested, id: response.id, key: response.key)
                try deviceFile(requested).replace(with: JSONEncoder().encode(credential))
            }
            var omp = fields(requested)
            omp["device_key"] = credential.key
            try write(omp, to: Self.ompFile)
            return nil
        } catch {
            guard generation == ticket else { return nil }
            return "OMP 设备凭证未就绪。若签发结果未知，请先核对我的设备后再试。"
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
        envelope["user"] = userInfo
        envelope["fetched_at"] = fetchedAt.timeIntervalSince1970
        try write(envelope, to: Self.cmuxFile)
    }
}
