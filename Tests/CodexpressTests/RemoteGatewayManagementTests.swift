import CryptoKit
import XCTest
import Darwin
@testable import Codexpress

@MainActor
final class RemoteGatewayManagementTests: XCTestCase {
    private struct Reply {
        let code: Int
        let json: String
        init(_ json: String, code: Int = 200) { self.code = code; self.json = json }
    }

    private static func statusReply(
        instanceID: String = "server-one",
        userID: String = "user-1",
        userName: String = "张三",
        activeRequests: Int = 1,
        quotaExceeded: String? = nil,
        showSources: Bool = false,
        capabilities: [String] = ["user.status", "device.list", "device.issue", "device.revoke", "usage.analytics", "usage.requests", "usage.detail"]
    ) -> Reply {
        let caps = capabilities.map { "\"\($0)\"" }.joined(separator: ",")
        let quotaExceededJSON = quotaExceeded.map { "\"\($0)\"" } ?? "null"
        return Reply("""
        {
          "instance_id": "\(instanceID)",
          "protocol": 1,
          "scope": "user",
          "version": "0.4.1",
          "capabilities": [\(caps)],
          "user": {
            "id": "\(userID)",
            "name": "\(userName)",
            "enabled": true,
            "show_sources": \(showSources),
            "expires_at": null,
            "expired": false,
            "limits": {
              "max_concurrent_requests": 4,
              "rpm": 60,
              "daily_usd": 10.0,
              "monthly_usd": 100.0,
              "total_usd": null,
              "daily_tokens": 500000,
              "monthly_tokens": null
            },
            "active_requests": \(activeRequests),
            "totals": {
              "daily_usd": 1.25,
              "monthly_usd": 10.5,
              "total_usd": 20.0,
              "daily_tokens": 2500,
              "monthly_tokens": 15000,
              "total_tokens": 30000
            },
            "day_start": 1000,
            "next_day_start": 87400,
            "month_start": 0,
            "next_month_start": 2592000,
            "timezone_offset_minutes": 480,
            "quota_exceeded": \(quotaExceededJSON)
          }
        }
        """)
    }

    private static let status = statusReply()
    private static let deviceA = Reply("{\"id\":\"mac-1\",\"key\":\"cxr-\(String(repeating: "a", count: 64))\"}")
    private static let deviceB = Reply("{\"id\":\"mac-2\",\"key\":\"cxr-\(String(repeating: "b", count: 64))\"}")
    private static let listedA = Reply(#"[{"id":"mac-1","name":"OMP on Mac"}]"#)
    private static let listedB = Reply(#"[{"id":"mac-2","name":"OMP on Mac"}]"#)

    private func shared(_ directory: URL, _ name: String) throws -> JSONValue {
        try JSONDecoder().decode(JSONValue.self, from: Data(contentsOf: directory.appendingPathComponent(name)))
    }

    @MainActor private final class Peer {
        var replies: [Reply] = []
        var requests: [URLRequest] = []
        var beforeReply: ((URLRequest) async -> Void)?

        func manager(_ directory: URL) -> RemoteGatewayManagement {
            RemoteGatewayManagement(directory: directory) { request in
                self.requests.append(request)
                guard !self.replies.isEmpty else { XCTFail("意外的远端请求：\(request.url?.path ?? "")"); throw URLError(.badServerResponse) }
                let reply = self.replies.removeFirst()
                if let hook = self.beforeReply { await hook(request) }
                let url = try XCTUnwrap(request.url)
                let response = try XCTUnwrap(HTTPURLResponse(url: url, statusCode: reply.code, httpVersion: "HTTP/1.1", headerFields: nil))
                return (Data(reply.json.utf8), response)
            }
        }
    }

    private func directory() throws -> URL {
        let project = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().resolvingSymlinksInPath()
        let dir = project.appendingPathComponent(".runtime/tmp/remote-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        addTeardownBlock { try FileManager.default.removeItem(at: dir) }
        return dir
    }

    func testVerifiedProfileRotationAndOfflineSelectionSurviveRestartWithoutCallingAdminAPI() async throws {
        let dir = try directory(), peer = Peer(), fm = FileManager.default
        let local = dir.appendingPathComponent("sources.json"), profile = dir.appendingPathComponent("remote-management.json")
        let sentinel = try JSONEncoder().encode(AppSettings())
        try sentinel.write(to: local)
        let manager = peer.manager(dir)

        peer.replies = [Self.status, Self.deviceA]
        let first = await manager.connect(url: "HTTPS://Alpha.Example:443/", token: "cxu-first-user-token")
        XCTAssertTrue(first)
        XCTAssertEqual(manager.endpoint, "https://alpha.example")
        XCTAssertEqual(manager.version, "0.4.1")
        XCTAssertEqual(manager.userSnapshot?.user.id, "user-1")
        XCTAssertEqual(manager.userSnapshot?.user.quotaExceeded, false)
        XCTAssertNil(manager.userSnapshot?.user.quotaExceededReason)

        peer.replies = [Self.statusReply(quotaExceeded: "daily_usd"), Self.listedA]
        await manager.refresh()
        XCTAssertEqual(manager.userSnapshot?.user.quotaExceeded, true)
        XCTAssertEqual(manager.userSnapshot?.user.quotaExceededReason, "daily_usd")
        XCTAssertFalse(manager.legacyTokenMigrationRequired)
        XCTAssertFalse(peer.requests.contains { $0.url?.path.contains("/admin/v1") == true })

        let original = try Data(contentsOf: profile)
        for (url, mode) in [(dir, 0o700), (profile, 0o600)] {
            let attrs = try fm.attributesOfItem(atPath: url.path)
            XCTAssertEqual((attrs[.posixPermissions] as? NSNumber)?.intValue, mode)
            XCTAssertEqual((attrs[.ownerAccountID] as? NSNumber)?.uint32Value, geteuid())
        }

        peer.replies = [Reply("test-sensitive-server-error", code: 401)]
        let rejected = await manager.connect(url: "https://beta.example", token: "cxu-invalid-token")
        XCTAssertFalse(rejected)
        XCTAssertFalse(manager.message?.contains("test-sensitive-server-error") ?? true)
        XCTAssertEqual(peer.requests.last?.value(forHTTPHeaderField: "Authorization"), "Bearer cxu-invalid-token")
        XCTAssertEqual(manager.endpoint, "https://alpha.example")
        XCTAssertTrue(manager.remoteSelected)
        XCTAssertNil(manager.userSnapshot)
        XCTAssertEqual(try Data(contentsOf: profile), original)

        peer.replies = [Self.status, Self.deviceA]
        let rotated = await manager.connect(url: "https://beta.example", token: "cxu-second-user-token")
        XCTAssertTrue(rotated)
        XCTAssertNil(manager.message)

        let resumed = peer.manager(dir)
        XCTAssertTrue(resumed.remoteSelected)
        XCTAssertNil(resumed.userSnapshot)
        let unverified = try shared(dir, "gateway-integrations.json")
        XCTAssertEqual(unverified["endpoint"].string, "https://beta.example")
        XCTAssertNil(unverified["device_key"].string)

        peer.replies = [Self.status, Self.listedA]
        await resumed.refresh()
        XCTAssertNotNil(resumed.userSnapshot)
        XCTAssertEqual(try shared(dir, "gateway-integrations.json")["device_key"].string, "cxr-" + String(repeating: "a", count: 64))
        XCTAssertEqual(peer.requests.last?.url?.host, "beta.example")
        XCTAssertEqual(peer.requests.last?.value(forHTTPHeaderField: "Authorization"), "Bearer cxu-second-user-token")

        // Mismatched instance_id invalidates target & integrations.
        peer.replies = [Self.statusReply(instanceID: "replacement")]
        await resumed.refresh()
        XCTAssertTrue(resumed.remoteSelected)
        XCTAssertNil(resumed.userSnapshot)
        XCTAssertEqual(peer.requests.last?.url?.path, "/user/v1/status")
        XCTAssertEqual(try shared(dir, "gateway-integrations.json")["mode"].string, "unavailable")
        XCTAssertEqual(try shared(dir, "cmux-gateway.json")["mode"].string, "unavailable")

        resumed.selectLocal()
        let restarted = peer.manager(dir)
        let count = peer.requests.count
        XCTAssertFalse(restarted.remoteSelected)
        await restarted.refresh()
        XCTAssertEqual(peer.requests.count, count)
        XCTAssertEqual(restarted.endpoint, "https://beta.example")

        peer.replies = [Self.status, Self.listedA]
        let selected = await restarted.selectRemote()
        XCTAssertTrue(selected)
        XCTAssertEqual(try Data(contentsOf: local), sentinel)
        XCTAssertEqual(try shared(dir, "cmux-gateway.json")["scope"].string, "user")
        XCTAssertEqual(try shared(dir, "cmux-gateway.json")["user"]["id"].string, "user-1")
        XCTAssertNil(try shared(dir, "cmux-gateway.json")["device_key"].string)
        XCTAssertFalse(try String(contentsOf: profile, encoding: .utf8).contains("cxu-first-user-token"))

        let model = AppModel(stateDirectory: dir)
        XCTAssertTrue(model.gatewayManagement.remoteSelected)
        await model.start()
        XCTAssertFalse(model.running)
        XCTAssertFalse(fm.fileExists(atPath: dir.appendingPathComponent("gateway-runtime").path))
        XCTAssertFalse(fm.fileExists(atPath: dir.appendingPathComponent("control.sock").path))
    }

    func testOperationsCallUserEndpointWithoutRevisionAndNeverCrossTargetsOrUsers() async throws {
        let dir = try directory(), peer = Peer(), manager = peer.manager(dir)
        peer.replies = [Self.status, Self.deviceA]
        let connected = await manager.connect(url: "https://alpha.example", token: "cxu-user1-token")
        XCTAssertTrue(connected)
        let snapUser1 = try XCTUnwrap(manager.userSnapshot)

        peer.replies = [Reply(#"{"id":"issued-1","key":"cxr-\#(String(repeating: "d", count: 64))"}"#)]
        let opResult = try await manager.operation("device.issue", payload: .object(["name": .string("laptop")]), on: snapUser1)
        XCTAssertEqual(opResult["id"].string, "issued-1")
        let opReq = try XCTUnwrap(peer.requests.last)
        XCTAssertEqual(opReq.url?.path, "/user/v1/operations/device.issue")
        XCTAssertEqual(opReq.value(forHTTPHeaderField: "Authorization"), "Bearer cxu-user1-token")
        let opBody = try JSONDecoder().decode(JSONValue.self, from: XCTUnwrap(opReq.httpBody))
        XCTAssertEqual(opBody["instance_id"].string, "server-one")
        XCTAssertNil(opBody["revision"].string)
        XCTAssertEqual(opBody["payload"], .object(["name": .string("laptop")]))

        // Switching to user-2 on the same gateway must issue a separate OMP key and reject stale user-1 target operations.
        peer.replies = [Self.statusReply(userID: "user-2", userName: "李四"), Self.deviceB]
        let switched = await manager.connect(url: "https://alpha.example", token: "cxu-user2-token")
        XCTAssertTrue(switched)
        XCTAssertEqual(try shared(dir, "gateway-integrations.json")["device_key"].string, "cxr-" + String(repeating: "b", count: 64))
        XCTAssertEqual(try shared(dir, "cmux-gateway.json")["user"]["id"].string, "user-2")

        let count = peer.requests.count
        do {
            _ = try await manager.operation("device.list", on: snapUser1)
            XCTFail("切换用户后不应允许旧用户快照继续执行操作")
        } catch {
            XCTAssertEqual(peer.requests.count, count)
        }
    }

    func testKeySourceEditorUsesKeyIDAndPreservesUnrestrictedAndEmptyScopes() async throws {
        let dir = try directory(), peer = Peer(), manager = peer.manager(dir)
        let capabilities = ["apikey.list", "apikey.sources.get", "apikey.sources.save"]
        let bundle = Reply(#"{"instance_id":"server-one","user_id":"user-1","keys":[]}"#)
        peer.replies = [Self.statusReply(showSources: true, capabilities: capabilities), bundle]
        let connected = await manager.connect(url: "https://gateway.example", token: "cxu-fixture-user")
        XCTAssertTrue(connected)
        let target = RemoteUserTarget(manager, try XCTUnwrap(manager.userSnapshot))
        func payload(_ operation: String) throws -> JSONValue {
            let request = try XCTUnwrap(peer.requests.last)
            XCTAssertEqual(request.url?.path, "/user/v1/operations/\(operation)")
            return try JSONDecoder().decode(JSONValue.self, from: XCTUnwrap(request.httpBody))["payload"]
        }

        let cases: [(String, Set<String>?, JSONValue)] = [
            ("null", nil, .null), ("[]", [], .array([])), (#"["s1"]"#, ["s1"], .array([.string("s1")])),
        ]
        for (encoded, ids, wire) in cases {
            let key = UUID(), id = JSONValue.string(key.uuidString.lowercased())
            peer.replies = [Reply(#"{"allowed_source_ids":\#(encoded),"sources":[{"id":"s1","name":"工作账号"}]}"#), Reply(#"{"saved":true}"#)]
            let scope = try await target.keySources(for: key)
            XCTAssertEqual(scope.allowedSourceIDs, ids)
            XCTAssertEqual(scope.sources.map(\.name), ["工作账号"])
            XCTAssertEqual(try payload("apikey.sources.get"), .object(["id": id]))
            try await target.saveKeySources(ids, for: key)
            XCTAssertEqual(try payload("apikey.sources.save"), .object(["id": id, "allowed_source_ids": wire]))
        }

        // A status refresh can withdraw visibility while an editor is waiting for its source list.
        peer.replies = [Reply(#"{"allowed_source_ids":[],"sources":[{"id":"s1","name":"工作账号"}]}"#),
                        Self.statusReply(showSources: false, capabilities: capabilities), bundle]
        peer.beforeReply = { _ in
            peer.beforeReply = nil
            await manager.refresh()
        }
        do {
            _ = try await target.keySources(for: UUID())
            XCTFail("来源可见性已撤销，不应再展示延迟返回的列表")
        } catch is CancellationError {}
        XCTAssertFalse(target.canEditKeySources)
        let count = peer.requests.count
        do {
            try await target.saveKeySources(nil, for: UUID())
            XCTFail("不可见时不应修改密钥范围")
        } catch is CancellationError {}
        XCTAssertEqual(peer.requests.count, count)
    }

    func testRejectsNonUserTokensAndFlagsLegacyAdminProfileWithoutNetworkCall() async throws {
        let dir = try directory(), peer = Peer(), fm = FileManager.default
        let manager = peer.manager(dir)

        for badToken in ["legacy-admin-secret", "cxp-panel-secret", "cxr-" + String(repeating: "a", count: 64)] {
            let ok = await manager.connect(url: "https://gateway.example", token: badToken)
            XCTAssertFalse(ok)
            XCTAssertNotNil(manager.message)
        }
        XCTAssertTrue(peer.requests.isEmpty)

        // Simulate a legacy remote-management.json created with an admin token (userID absent, non-cxu token).
        let legacyEndpoint = "https://legacy.example"
        let legacyInstance = "legacy-instance"
        let legacyBindingData = Data([dir.path, legacyEndpoint, legacyInstance].joined(separator: "\0").utf8)
        let legacyBinding = Data(SHA256.hash(data: legacyBindingData)).base64EncodedString()
        let legacyJSON = """
        {
          "remoteSelected": true,
          "profile": {
            "endpoint": "\(legacyEndpoint)",
            "instanceID": "\(legacyInstance)",
            "token": "old-admin-token",
            "binding": "\(legacyBinding)"
          }
        }
        """
        let profileFile = dir.appendingPathComponent("remote-management.json")
        try Data(legacyJSON.utf8).write(to: profileFile)
        try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: profileFile.path)

        let migrated = peer.manager(dir)
        XCTAssertTrue(migrated.remoteSelected)
        XCTAssertTrue(migrated.legacyTokenMigrationRequired)
        XCTAssertEqual(migrated.endpoint, legacyEndpoint)
        XCTAssertNotNil(migrated.message)
        XCTAssertEqual(try shared(dir, "gateway-integrations.json")["mode"].string, "unavailable")
        XCTAssertEqual(try shared(dir, "cmux-gateway.json")["mode"].string, "unavailable")

        await migrated.refresh()
        XCTAssertTrue(peer.requests.isEmpty, "旧版管理令牌不应发往服务端")

        peer.replies = [Self.status, Self.deviceA]
        let reconnected = await migrated.connect(url: legacyEndpoint, token: "cxu-migrated-user-token")
        XCTAssertTrue(reconnected)
        XCTAssertFalse(migrated.legacyTokenMigrationRequired)
        XCTAssertNil(migrated.message)
        XCTAssertEqual(try shared(dir, "gateway-integrations.json")["device_key"].string, "cxr-" + String(repeating: "a", count: 64))
    }

    func testRejectsInvalidRootsAndIncompatibleServersBeforeCommitting() async throws {
        let dir = try directory(), peer = Peer()
        let manager = peer.manager(dir)
        for url in ["http://gateway.example", "https://u:p@gateway.example", "https://gateway.example/user", "https://gateway.example?", "https://gateway.example/#fragment", "https://gateway.example/%2e", "https://gateway.example:0", "https://gateway.example:65536", "https://gateway.example:999999999999999999999", "https://gateway.example:", "https://gateway.example\\@other.example"] {
            let ok = await manager.connect(url: url, token: "cxu-valid-token")
            XCTAssertFalse(ok, url)
        }
        let invalidToken = await manager.connect(url: "https://gateway.example", token: "cxu-a\r\nb")
        XCTAssertFalse(invalidToken)
        XCTAssertTrue(peer.requests.isEmpty)

        for response in [
            Reply(#"{"instance_id":"one","protocol":2,"scope":"user","version":"1","user":{"id":"u","name":"n","enabled":true,"expired":false,"limits":{},"active_requests":0,"totals":{"daily_usd":0,"monthly_usd":0,"total_usd":0,"daily_tokens":0,"monthly_tokens":0,"total_tokens":0},"day_start":0,"next_day_start":1,"month_start":0,"next_month_start":1,"timezone_offset_minutes":480,"quota_exceeded":null}}"#),
            Reply(#"{"instance_id":"one","protocol":1,"scope":"admin","version":"1","user":{"id":"u","name":"n","enabled":true,"expired":false,"limits":{},"active_requests":0,"totals":{"daily_usd":0,"monthly_usd":0,"total_usd":0,"daily_tokens":0,"monthly_tokens":0,"total_tokens":0},"day_start":0,"next_day_start":1,"month_start":0,"next_month_start":1,"timezone_offset_minutes":480,"quota_exceeded":null}}"#),
            Reply("redacted", code: 307),
        ] {
            peer.replies = [response]
            let ok = await manager.connect(url: "https://gateway.example", token: "cxu-valid-token")
            XCTAssertFalse(ok)
            XCTAssertEqual(peer.requests.last?.url?.path, "/user/v1/status")
        }
        XCTAssertNil(manager.userSnapshot)
        XCTAssertEqual(manager.endpoint, "")
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent("remote-management.json").path))
        XCTAssertEqual(try shared(dir, "gateway-integrations.json")["mode"].string, "local")
    }

    func testUnknownDeviceIssuanceIsOnlyRetriedOnExplicitRequest() async throws {
        let dir = try directory(), peer = Peer()
        let manager = peer.manager(dir)
        peer.replies = [Self.status, Reply("private server detail", code: 503)]
        let selected = await manager.connect(url: "https://gateway.example", token: "cxu-fixture-user")
        XCTAssertTrue(selected, "设备签发失败不代表用户状态读取失败")
        XCTAssertNotNil(manager.ompMessage)
        XCTAssertNil(try shared(dir, "gateway-integrations.json")["device_key"].string)

        peer.replies = [Self.status]
        await manager.refresh()
        XCTAssertNotNil(manager.ompMessage)
        let restarted = peer.manager(dir)
        peer.replies = [Self.status]
        await restarted.refresh()
        XCTAssertNotNil(restarted.ompMessage)
        XCTAssertEqual(peer.requests.filter { $0.httpMethod == "POST" }.count, 1)

        peer.replies = [Self.status, Self.deviceA]
        await restarted.retryOMP()
        XCTAssertNil(restarted.ompMessage)
        let issued = try XCTUnwrap(peer.requests.last)
        XCTAssertEqual(issued.httpMethod, "POST")
        XCTAssertEqual(issued.url?.absoluteString, "https://gateway.example/user/v1/devices")
        XCTAssertEqual(issued.value(forHTTPHeaderField: "Authorization"), "Bearer cxu-fixture-user")
        let body = try JSONDecoder().decode(JSONValue.self, from: XCTUnwrap(issued.httpBody))
        XCTAssertEqual(body, .object(["name": .string("OMP on Mac")]))
        XCTAssertEqual(try shared(dir, "gateway-integrations.json")["device_key"].string, "cxr-" + String(repeating: "a", count: 64))
    }

    func testMissingOMPDeviceStopsPublishingUntilExplicitRenewal() async throws {
        let directory = try directory(), peer = Peer(), manager = peer.manager(directory)
        let marker = "gateway-integrations.json"
        peer.replies = [Self.status, Self.deviceA]
        let connected = await manager.connect(url: "https://gateway.example", token: "cxu-fixture-user")
        XCTAssertTrue(connected)
        XCTAssertNotNil(try shared(directory, marker)["device_key"].string)

        peer.replies = [Self.status, Reply("private error", code: 503)]
        await manager.refresh()
        XCTAssertNil(try shared(directory, marker)["device_key"].string)
        XCTAssertTrue(manager.ompMessage?.contains("核验") == true)
        XCTAssertNotNil(manager.userSnapshot)

        peer.replies = [Self.status, Self.listedA]
        await manager.refresh()
        XCTAssertNotNil(try shared(directory, marker)["device_key"].string)
        XCTAssertNil(manager.ompMessage)

        peer.replies = [Self.status, Self.listedB]
        await manager.refresh()
        XCTAssertEqual(try shared(directory, marker)["mode"].string, "remote")
        XCTAssertNil(try shared(directory, marker)["device_key"].string)
        XCTAssertTrue(manager.ompMessage?.contains("不在当前用户名下") == true)
        XCTAssertEqual(peer.requests.filter { $0.httpMethod == "POST" }.count, 1)

        peer.replies = [Self.status, Reply("[]"), Self.deviceB]
        await manager.retryOMP()
        XCTAssertNil(manager.ompMessage)
        XCTAssertEqual(try shared(directory, marker)["device_key"].string, "cxr-" + String(repeating: "b", count: 64))
        XCTAssertEqual(peer.requests.filter { $0.httpMethod == "POST" }.count, 2)

        let restarted = peer.manager(directory)
        peer.replies = [Self.status, Self.listedB]
        await restarted.refresh()
        XCTAssertNil(restarted.ompMessage)
        XCTAssertNotNil(try shared(directory, marker)["device_key"].string)
        XCTAssertEqual(peer.requests.filter { $0.httpMethod == "POST" }.count, 2)
    }

    func testUserAPIKeysKeepPreferredAndRotateAfterRevocationOrRejection() async throws {
        let directory = try directory(), peer = Peer(), manager = peer.manager(directory)
        let first = "cxr-" + String(repeating: "a", count: 64)
        let second = "cxr-" + String(repeating: "b", count: 64)
        let marker = "gateway-integrations.json"
        let status = Self.statusReply(capabilities: ["apikey.list", "apikey.issue", "apikey.revoke"])
        let capability = Reply(#"{"websocket":false,"remote_compaction_v2":null}"#)
        func bundle(_ keys: [String], user: String = "user-1") -> Reply {
            let rows = keys.map { key in
                ["id": key == first ? "a" : "b", "name": "Fixture", "key": key]
            }
            let data = try! JSONSerialization.data(withJSONObject: ["instance_id": "server-one", "user_id": user, "keys": rows])
            return Reply(String(decoding: data, as: UTF8.self))
        }
        peer.replies = [status, bundle([first, second]), capability]
        let connected = await manager.connect(url: "https://gateway.example", token: "cxu-fixture-user")
        XCTAssertTrue(connected)
        XCTAssertEqual(try shared(directory, marker)["device_key"].string, first)

        peer.replies = [status, bundle([second, first]), capability]
        await manager.refresh()
        XCTAssertEqual(peer.requests.last?.value(forHTTPHeaderField: "Authorization"), "Bearer \(first)")

        peer.replies = [status, bundle([first, second]), Reply("", code: 401), capability]
        await manager.refresh()
        XCTAssertEqual(try shared(directory, marker)["device_key"].string, second)

        let restarted = peer.manager(directory)
        peer.replies = [status, bundle([first, second]), capability]
        await restarted.refresh()
        XCTAssertEqual(peer.requests.last?.value(forHTTPHeaderField: "Authorization"), "Bearer \(second)")

        peer.replies = [status, bundle([first]), capability]
        await restarted.refresh()
        XCTAssertEqual(try shared(directory, marker)["device_key"].string, first)

        peer.replies = [status, bundle([second], user: "other-user")]
        await restarted.refresh()
        XCTAssertNil(try shared(directory, marker)["device_key"].string)
        XCTAssertEqual(peer.requests.last?.url?.path, "/user/v1/api-keys")
        XCTAssertTrue(peer.requests.allSatisfy { $0.httpMethod == "GET" })
    }

    func testChangedBindingAndLinksCannotRestoreOrReplaceCredentials() async throws {
        let dir = try directory(), peer = Peer(), fm = FileManager.default
        let manager = peer.manager(dir)
        peer.replies = [Self.status, Self.deviceA]
        await manager.connect(url: "https://alpha.example", token: "cxu-fixture-secret")
        let file = dir.appendingPathComponent("remote-management.json"), saved = try Data(contentsOf: file)
        let count = peer.requests.count
        let altered = try XCTUnwrap(String(data: saved, encoding: .utf8)).replacingOccurrences(of: "alpha.example", with: "other.example")
        try Data(altered.utf8).write(to: file)
        try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
        let changed = peer.manager(dir)
        XCTAssertTrue(changed.remoteSelected)
        await changed.refresh()
        XCTAssertEqual(changed.endpoint, "")
        XCTAssertNil(changed.userSnapshot)
        XCTAssertEqual(peer.requests.count, count)
        XCTAssertEqual(try shared(dir, "gateway-integrations.json")["mode"].string, "unavailable")
        XCTAssertEqual(try shared(dir, "cmux-gateway.json")["mode"].string, "unavailable")

        try saved.write(to: file)
        try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
        let alias = dir.appendingPathComponent("alias", isDirectory: true)
        try fm.createSymbolicLink(at: alias, withDestinationURL: dir)
        let linkedDirectory = peer.manager(alias)
        linkedDirectory.selectLocal()
        XCTAssertNotNil(linkedDirectory.message)
        XCTAssertEqual(try Data(contentsOf: file), saved)
        let backup = dir.appendingPathComponent("original")
        try fm.moveItem(at: file, to: backup)
        for hardLink in [false, true] {
            if hardLink { try fm.linkItem(at: backup, to: file) }
            else { try fm.createSymbolicLink(at: file, withDestinationURL: backup) }
            let linked = peer.manager(dir)
            XCTAssertNil(linked.userSnapshot)
            XCTAssertEqual(linked.endpoint, "")
            linked.selectLocal()
            XCTAssertNotNil(linked.message)
            XCTAssertEqual(try Data(contentsOf: backup), saved)
            try fm.removeItem(at: file)
        }
        try fm.moveItem(at: backup, to: file)
        try fm.setAttributes([.posixPermissions: 0o644], ofItemAtPath: file.path)
        let exposed = peer.manager(dir)
        await exposed.refresh()
        XCTAssertNil(exposed.userSnapshot)
        XCTAssertEqual(peer.requests.count, count)
    }
}
