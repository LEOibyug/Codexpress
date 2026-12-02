import SwiftUI

struct RemoteConsoleOverview: View {
    @EnvironmentObject private var management: RemoteGatewayManagement
    let target: RemoteUserTarget

    private var user: RemoteUserProfile { target.snapshot.user }

    private var statusBadge: (text: String, color: Color) {
        if !user.enabled { return ("已停用", .secondary) }
        if user.expired { return ("已过期", .orange) }
        if user.quotaExceeded { return ("已超限", .orange) }
        return ("正常", AppPalette.accountHealthy)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: AppMetrics.sectionSpacing) {
            accountCard
            HStack(spacing: 14) {
                OverviewMetric(title: "今日费用", symbol: "dollarsign.circle", value: remoteMoney(user.totals.dailyUSD),
                               detail: user.limits.dailyUSD.map { "每日限额 \(remoteMoney($0))" } ?? "无每日费用上限")
                OverviewMetric(title: "今日 Token", symbol: "number", value: usageCount(Double(user.totals.dailyTokens)),
                               detail: user.limits.dailyTokens.map { "每日上限 \(usageCount(Double($0)))" } ?? "无每日 Token 上限")
                OverviewMetric(title: "进行中的请求", symbol: "waveform.path", value: user.activeRequests.formatted(),
                               detail: user.limits.maxConcurrentRequests.map { "并发上限 \($0.formatted())" } ?? "无并发上限")
            }
            if case .object = target.snapshot.visibleRuntime { sourceCard }
            quotaCard
            clientCard
        }
    }

    private var accountCard: some View {
        SettingsCard("网关账号", subtitle: target.endpoint, symbol: "person.text.rectangle", accessory: {
            StatusPill(text: statusBadge.text, color: statusBadge.color, compact: true)
        }) {
            LabeledContent("当前用户", value: user.name)
            LabeledContent("到期时间", value: user.expiresAt.map { timestampLabel(.number(Double($0))) } ?? "长期有效")
            LabeledContent("每分钟请求上限（RPM）", value: user.limits.rpm.map { "\($0) 次/分" } ?? "不限")
            LabeledContent("配额重置时区", value: remoteTimezoneLabel(user.timezoneOffsetMinutes))
            LabeledContent("下次日重置", value: timestampLabel(.number(Double(user.nextDayStart))))
            LabeledContent("下次月重置", value: timestampLabel(.number(Double(user.nextMonthStart))))
        }
    }

    private var sourceCard: some View {
        let projection = RemoteMenuUser(target.snapshot)
        return SettingsCard("来源状态", symbol: "server.rack", accessory: {
            Button("查看来源池") { navigate(.sources) }
        }) {
            if !projection.hasSourceStatus {
                Text("网关尚未提供来源状态。").foregroundStyle(.secondary)
            } else if projection.sources.isEmpty {
                Text("暂无来源").foregroundStyle(.secondary)
            } else {
                ForEach(0..<min(4, projection.sources.count), id: \.self) { index in
                    if index > 0 { Divider() }
                    RemoteSourceStatusRow(source: projection.sources[index])
                }
            }
        }
    }

    private var quotaCard: some View {
        SettingsCard("用量与配额进度", symbol: "gauge.with.dots.needle.bottom.50percent", accessory: {
            if management.capabilities.contains("usage.analytics") { Button("查看用量") { navigate(.usage) } }
        }) {
            usdRow("今日费用", used: user.totals.dailyUSD, limit: user.limits.dailyUSD)
            Divider()
            usdRow("本月费用", used: user.totals.monthlyUSD, limit: user.limits.monthlyUSD)
            Divider()
            usdRow("累计费用", used: user.totals.totalUSD, limit: user.limits.totalUSD)
            Divider()
            tokenRow("今日 Token", used: user.totals.dailyTokens, limit: user.limits.dailyTokens)
            Divider()
            tokenRow("本月 Token", used: user.totals.monthlyTokens, limit: user.limits.monthlyTokens)
            Divider()
            LabeledContent("累计总 Token", value: usageCount(Double(user.totals.totalTokens)))
        }
    }

    private var clientCard: some View {
        SettingsCard("客户端与服务", symbol: "point.3.connected.trianglepath.dotted", accessory: {
            if management.capabilities.contains("apikey.list") || management.capabilities.contains("device.list") {
                Button("查看接入") { navigate(.connections) }
            }
        }) {
            if let ompError = management.ompMessage {
                HStack(alignment: .center, spacing: 10) {
                    InfoNote(text: ompError, symbol: "exclamationmark.triangle", color: .orange)
                    Button("重试 OMP 接入") { Task { await management.retryOMP() } }.disabled(management.busy)
                }
            }
            RemoteOMPSetupRow(subtitle: management.capabilities.contains("apikey.list")
                ? "扩展自动使用当前用户的有效 API 密钥。"
                : "扩展自动连接当前用户对应的网关配置。")
        }
    }

    private func navigate(_ page: SettingsPage) {
        NotificationCenter.default.post(name: .codexpressNavigate, object: page)
    }

    private func usdRow(_ title: String, used: Double, limit: Double?) -> some View {
        progressRow(title, valueText: "\(remoteMoney(used)) / \(limit.map(remoteMoney) ?? "不限")", ratio: limit.flatMap { $0 > 0 ? used / $0 : nil })
    }

    private func tokenRow(_ title: String, used: UInt64, limit: UInt64?) -> some View {
        let usedText = usageCount(Double(used))
        let limitText = limit.map { usageCount(Double($0)) } ?? "不限"
        return progressRow(title, valueText: "\(usedText) / \(limitText)", ratio: limit.flatMap { $0 > 0 ? Double(used) / Double($0) : nil })
    }

    private func progressRow(_ title: String, valueText: String, ratio: Double?) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(title)
                Spacer()
                Text(valueText).monospacedDigit().foregroundStyle(.secondary)
            }
            if let ratio {
                let clamped = min(max(ratio, 0), 1)
                let color: Color = ratio >= 1 ? .red : ratio >= 0.8 ? .orange : .accentColor
                ProgressView(value: clamped).tint(color)
            }
        }
    }
}
