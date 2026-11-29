import XCTest
@testable import Codexpress

@MainActor
final class GatewayIntegrationFilesTests: XCTestCase {
    func testDeviceIdentityAndSidebarDataDoNotCrossTargetsOrUsersOrConsumers() async throws {
        let project = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().resolvingSymlinksInPath()
        let dir = project.appendingPathComponent(".runtime/tmp/integrations-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let bridge = GatewayIntegrationFiles(directory: dir)
        let a = "https://a.example", b = "https://b.example"
        let keyUser1 = "cxr-" + String(repeating: "a", count: 64)
        let keyUser2 = "cxr-" + String(repeating: "b", count: 64)
        let keyOtherHost = "cxr-" + String(repeating: "c", count: 64)
        func record(_ filename: String) throws -> [String: Any] {
            let file = dir.appendingPathComponent(filename)
            let attributes = try FileManager.default.attributesOfItem(atPath: file.path)
            XCTAssertEqual((attributes[.posixPermissions] as? NSNumber)?.intValue, 0o600)
            return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: file)) as? [String: Any])
        }
        let omp = "gateway-integrations.json", cmux = "cmux-gateway.json"

        try bridge.selectRemote(endpoint: a, instanceID: "one", userID: "user-1")
        let issued = await bridge.prepareOMP(endpoint: a, instanceID: "one", userID: "user-1", isRegistered: { _ in true }) { ("device-u1", keyUser1) }
        XCTAssertNil(issued)
        XCTAssertEqual(try record(omp)["device_key"] as? String, keyUser1)
        XCTAssertEqual(try record(omp)["user_id"] as? String, "user-1")

        var userSnapshot = RemoteUserSnapshot(
            instanceID: "one",
            version: "0.4.0",
            user: RemoteUserProfile(
                id: "user-1",
                name: "张三",
                enabled: true,
                expiresAt: nil,
                expired: false,
                limits: RemoteUserLimits(maxConcurrentRequests: 4, rpm: 60, dailyUSD: 10.0, monthlyUSD: 100.0, totalUSD: nil, dailyTokens: nil, monthlyTokens: nil),
                activeRequests: 2,
                totals: RemoteUserTotals(dailyUSD: 1.5, monthlyUSD: 12.0, totalUSD: 30.0, dailyTokens: 1000, monthlyTokens: 8000, totalTokens: 20000),
                dayStart: 1000,
                nextDayStart: 87400,
                monthStart: 0,
                nextMonthStart: 2592000,
                timezoneOffsetMinutes: 480,
                quotaExceededReason: nil
            ),
            loadID: UUID()
        )
        userSnapshot.runtime = .object(["sources": .array([.object(["id": .string("source"), "name": .string("测试来源")])])])
        try bridge.publish(user: userSnapshot, fetchedAt: Date())
        let json = try Data(contentsOf: dir.appendingPathComponent(cmux))
        let payload = String(decoding: json, as: UTF8.self)
        XCTAssertFalse(payload.contains(keyUser1))
        let cmuxDoc = try record(cmux)
        XCTAssertNil(cmuxDoc["device_key"])
        XCTAssertEqual(cmuxDoc["scope"] as? String, "user")
        XCTAssertEqual(cmuxDoc["show_sources"] as? Bool, false)
        XCTAssertNil(cmuxDoc["snapshot"])
        XCTAssertTrue(RemoteMenuUser(userSnapshot).sources.isEmpty)
        XCTAssertFalse(RemoteMenuUser(userSnapshot).showsSources)
        let userField = try XCTUnwrap(cmuxDoc["user"] as? [String: Any])
        XCTAssertEqual(userField["id"] as? String, "user-1")
        XCTAssertEqual(userField["active_requests"] as? Int, 2)

        var status = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(userSnapshot)) as? [String: Any])
        var profile = try XCTUnwrap(status["user"] as? [String: Any])
        profile["show_sources"] = true
        status["user"] = profile
        status["runtime"] = ["sources": [[
            "id": "source", "name": "测试来源", "kind": "official", "health": "ready",
            "proxy": "opaque-fixture", "quota": ["account_id": "opaque-fixture", "windows": [
                ["name": "primary", "used_percent": 12, "token": "opaque-fixture"]
            ]]
        ]]]
        let authorized = try JSONDecoder().decode(RemoteUserSnapshot.self, from: JSONSerialization.data(withJSONObject: status))
        try bridge.publish(user: authorized, fetchedAt: Date())
        let cached = try record(cmux)
        XCTAssertEqual(cached["show_sources"] as? Bool, true)
        let projected = try XCTUnwrap(cached["snapshot"] as? [String: Any])
        let rows = try XCTUnwrap(projected["sources"] as? [[String: Any]])
        XCTAssertEqual(rows.first?["name"] as? String, "测试来源")
        XCTAssertEqual(RemoteMenuUser(authorized).sources.count, 1)
        XCTAssertTrue(RemoteMenuUser(authorized).hasSourceStatus)
        var pending = authorized
        pending.runtime = nil
        XCTAssertTrue(RemoteMenuUser(pending).showsSources)
        XCTAssertFalse(RemoteMenuUser(pending).hasSourceStatus)
        pending.runtime = .object(["sources": .array([])])
        XCTAssertTrue(RemoteMenuUser(pending).hasSourceStatus)
        XCTAssertTrue(RemoteMenuUser(pending).sources.isEmpty)
        XCTAssertFalse(String(decoding: try JSONSerialization.data(withJSONObject: projected), as: UTF8.self).contains("opaque-fixture"))
        try bridge.publish(user: userSnapshot, fetchedAt: Date())
        XCTAssertNil(try record(cmux)["snapshot"])

        // Switching user on the same gateway must not reuse the previous user's OMP key.
        try bridge.selectRemote(endpoint: a, instanceID: "one", userID: "user-2")
        XCTAssertNil(try record(omp)["device_key"])
        let issued2 = await bridge.prepareOMP(endpoint: a, instanceID: "one", userID: "user-2", isRegistered: { _ in true }) { ("device-u2", keyUser2) }
        XCTAssertNil(issued2)
        XCTAssertEqual(try record(omp)["device_key"] as? String, keyUser2)

        // A delayed mint for another target must never overwrite after switching back.
        try bridge.selectRemote(endpoint: b, instanceID: "two", userID: "user-x")
        _ = await bridge.prepareOMP(endpoint: b, instanceID: "two", userID: "user-x", isRegistered: { _ in true }) {
            try bridge.selectRemote(endpoint: a, instanceID: "one", userID: "user-1")
            return ("device-b", keyOtherHost)
        }
        XCTAssertNil(try record(omp)["device_key"])
        let reused = await bridge.prepareOMP(endpoint: a, instanceID: "one", userID: "user-1", isRegistered: { $0 == "device-u1" }) { XCTFail("unexpected second mint"); return ("", "") }
        XCTAssertNil(reused)
        XCTAssertEqual(try record(omp)["device_key"] as? String, keyUser1)

        try bridge.selectLocal()
        XCTAssertNil(try record(omp)["device_key"])
        XCTAssertEqual(try record(cmux)["mode"] as? String, "local")
    }
}
