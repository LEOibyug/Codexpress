import XCTest
@testable import Codexpress

@MainActor
final class RemoteGatewayMenuTests: XCTestCase {
    private func makeSnapshot(
        name: String = "张三",
        enabled: Bool = true,
        expired: Bool = false,
        quotaExceeded: Bool = false,
        timezoneOffsetMinutes: Int = 480
    ) -> RemoteUserSnapshot {
        RemoteUserSnapshot(
            instanceID: "menu-fixture",
            version: "0.4.0",
            user: RemoteUserProfile(
                id: "u1",
                name: name,
                enabled: enabled,
                expiresAt: nil,
                expired: expired,
                limits: RemoteUserLimits(
                    maxConcurrentRequests: 4,
                    rpm: 60,
                    dailyUSD: 10.0,
                    monthlyUSD: 100.0,
                    totalUSD: nil,
                    dailyTokens: 500_000,
                    monthlyTokens: nil
                ),
                activeRequests: 2,
                totals: RemoteUserTotals(
                    dailyUSD: 3.25,
                    monthlyUSD: 28.5,
                    totalUSD: 80.0,
                    dailyTokens: 12000,
                    monthlyTokens: 90000,
                    totalTokens: 250000
                ),
                dayStart: 1000,
                nextDayStart: 87400,
                monthStart: 0,
                nextMonthStart: 2592000,
                timezoneOffsetMinutes: timezoneOffsetMinutes,
                quotaExceededReason: quotaExceeded ? "daily_usd" : nil
            ),
            loadID: UUID()
        )
    }

    func testUserMenuProjectsStatusLimitsAndTimezone() {
        let normal = RemoteMenuUser(makeSnapshot())
        XCTAssertEqual(normal.userName, "张三")
        XCTAssertEqual(normal.statusText, "正常")
        XCTAssertEqual(normal.activeRequests, 2)
        XCTAssertEqual(normal.maxConcurrent, 4)
        XCTAssertEqual(normal.rpm, 60)
        XCTAssertEqual(normal.dailyUSD, 3.25)
        XCTAssertEqual(normal.dailyUSDLimit, 10.0)
        XCTAssertEqual(normal.monthlyUSD, 28.5)
        XCTAssertEqual(normal.monthlyUSDLimit, 100.0)
        XCTAssertEqual(normal.timezoneLabel, "UTC+8")

        XCTAssertEqual(RemoteMenuUser(makeSnapshot(quotaExceeded: true)).statusText, "已超限")
        XCTAssertEqual(RemoteMenuUser(makeSnapshot(expired: true, quotaExceeded: true)).statusText, "已过期")
        XCTAssertEqual(RemoteMenuUser(makeSnapshot(enabled: false, expired: true)).statusText, "已停用")
        XCTAssertEqual(RemoteMenuUser(makeSnapshot(timezoneOffsetMinutes: 0)).timezoneLabel, "UTC")
        XCTAssertEqual(RemoteMenuUser(makeSnapshot(timezoneOffsetMinutes: -480)).timezoneLabel, "UTC-8")
        XCTAssertEqual(RemoteMenuUser(makeSnapshot(timezoneOffsetMinutes: 330)).timezoneLabel, "UTC+5:30")
    }
}
