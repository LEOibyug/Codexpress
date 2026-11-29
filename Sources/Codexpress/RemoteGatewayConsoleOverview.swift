import SwiftUI

struct RemoteConsoleOverview: View {
    @EnvironmentObject private var management: RemoteGatewayManagement
    let target: RemoteUserTarget
    @State private var showingOMP = false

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
            quotaCard
            clientCard
        }
        .sheet(isPresented: $showingOMP) {
            VStack(alignment: .trailing, spacing: 0) {
                OMPSettingsView()
                Button("完成") { showingOMP = false }.keyboardShortcut(.cancelAction).padding()
            }.frame(width: 660, height: 530)
        }
    }

    private var accountCard: some View {
        SettingsCard("账号与限额概览", symbol: "person.text.rectangle", accessory: {
            StatusPill(text: statusBadge.text, color: statusBadge.color, compact: true)
        }) {
            LabeledContent("当前用户", value: user.name)
            LabeledContent("到期时间", value: user.expiresAt.map { timestampLabel(.number(Double($0))) } ?? "长期有效")
            let concLimit = user.limits.maxConcurrentRequests.map(String.init) ?? "不限"
            LabeledContent("在途并发", value: "\(user.activeRequests) / \(concLimit)")
            LabeledContent("每分钟请求上限（RPM）", value: user.limits.rpm.map { "\($0) 次/分" } ?? "不限")
            LabeledContent("配额重置时区", value: remoteTimezoneLabel(user.timezoneOffsetMinutes))
            LabeledContent("下次日重置", value: timestampLabel(.number(Double(user.nextDayStart))))
            LabeledContent("下次月重置", value: timestampLabel(.number(Double(user.nextMonthStart))))
        }
    }

    private var quotaCard: some View {
        SettingsCard("用量与配额进度", symbol: "gauge.with.dots.needle.bottom.50percent") {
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
        SettingsCard("本机客户端接入", symbol: "puzzlepiece.extension") {
            if let ompError = management.ompMessage {
                HStack(alignment: .center, spacing: 10) {
                    InfoNote(text: ompError, symbol: "exclamationmark.triangle", color: .orange)
                    Button("重试 OMP 接入") { Task { await management.retryOMP() } }.disabled(management.busy)
                }
            }
            SettingRow(title: "本机 OMP 扩展", subtitle: "扩展自动使用当前用户的远端设备密钥，无需手动复制。") {
                Button("本机 OMP 接入…") { showingOMP = true }
            }
        }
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
