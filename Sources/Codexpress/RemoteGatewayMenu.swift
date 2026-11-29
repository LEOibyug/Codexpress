import AppKit
import SwiftUI

func remoteTimezoneLabel(_ offsetMinutes: Int) -> String {
    if offsetMinutes == 0 { return "UTC" }
    let sign = offsetMinutes >= 0 ? "+" : "-"
    let absMin = abs(offsetMinutes)
    let hours = absMin / 60
    let mins = absMin % 60
    return mins == 0 ? "UTC\(sign)\(hours)" : String(format: "UTC%@%d:%02d", sign, hours, mins)
}

func remoteMoney(_ amount: Double) -> String {
    let digits = amount != 0 && abs(amount) < 0.01 ? 4 : 2
    return "$" + amount.formatted(.number.locale(Locale(identifier: "en_US_POSIX")).precision(.fractionLength(digits)))
}

struct RemoteMenuUser {
    enum StatusKind {
        case normal, exceeded, expired, disabled
        var color: Color {
            switch self {
            case .normal: AppPalette.accountHealthy
            case .exceeded, .expired: .orange
            case .disabled: .secondary
            }
        }
    }

    let userName: String
    let statusText: String
    let statusKind: StatusKind
    let activeRequests: Int
    let maxConcurrent: Int?
    let rpm: Int?
    let dailyUSD: Double
    let dailyUSDLimit: Double?
    let monthlyUSD: Double
    let monthlyUSDLimit: Double?
    let timezoneLabel: String
    let showsSources: Bool
    let hasSourceStatus: Bool
    let sources: [JSONValue]

    init(_ snapshot: RemoteUserSnapshot) {
        let u = snapshot.user
        userName = u.name
        if !u.enabled {
            statusText = "已停用"
            statusKind = .disabled
        } else if u.expired {
            statusText = "已过期"
            statusKind = .expired
        } else if u.quotaExceeded {
            statusText = "已超限"
            statusKind = .exceeded
        } else {
            statusText = "正常"
            statusKind = .normal
        }
        activeRequests = u.activeRequests
        maxConcurrent = u.limits.maxConcurrentRequests
        rpm = u.limits.rpm
        dailyUSD = u.totals.dailyUSD
        dailyUSDLimit = u.limits.dailyUSD
        monthlyUSD = u.totals.monthlyUSD
        monthlyUSDLimit = u.limits.monthlyUSD
        timezoneLabel = remoteTimezoneLabel(u.timezoneOffsetMinutes)
        showsSources = u.showSources
        let reportedSources = snapshot.visibleRuntime?["sources"]
        if case .array = reportedSources {
            hasSourceStatus = true
        } else {
            hasSourceStatus = false
        }
        sources = (reportedSources?.array ?? []).filter { $0["name"].string != nil }.sorted {
            let lhs = $0["priority"].number ?? 0
            let rhs = $1["priority"].number ?? 0
            if lhs != rhs { return lhs < rhs }
            return ($0["id"].string ?? "") < ($1["id"].string ?? "")
        }
    }
}

struct RemoteGatewayMenuHost: View {
    @EnvironmentObject private var management: RemoteGatewayManagement
    @State private var windowActive = false

    var body: some View {
        let user = management.userSnapshot
            .flatMap { $0.loadID == management.targetGeneration ? $0 : nil }
            .map(RemoteMenuUser.init)
        RemoteGatewayMenu(
            endpoint: management.endpoint,
            user: user,
            fetchedAt: management.fetchedAt,
            busy: management.busy,
            legacyTokenMigrationRequired: management.legacyTokenMigrationRequired,
            message: management.message ?? management.ompMessage,
            refresh: refresh,
            openPage: { page in
                if management.remoteSelected { AppDelegate.current?.showSettings(destination: page) }
            }
        )
        .environment(\.windowIsActive, windowActive)
        .background(WindowOpenRefresh(refresh: refresh, activityChanged: { windowActive = $0 }))
    }

    private func refresh() {
        if !management.legacyTokenMigrationRequired {
            Task { await management.refresh() }
        }
    }
}

struct RemoteGatewayMenu: View {
    let endpoint: String
    let user: RemoteMenuUser?
    let fetchedAt: Date?
    let busy: Bool
    let legacyTokenMigrationRequired: Bool
    let message: String?
    let refresh: () -> Void
    let openPage: (SettingsPage) -> Void

    private var host: String {
        guard let url = URLComponents(string: endpoint), let host = url.host, !host.isEmpty else { return "未配置地址" }
        return url.port.map { "\(host):\($0)" } ?? host
    }

    private var stale: Bool { fetchedAt.map { user == nil || Date().timeIntervalSince($0) > 60 } ?? false }

    var body: some View {
        VStack(alignment: .leading, spacing: 13) {
            HStack(spacing: 9) {
                Image(systemName: "person.crop.circle").font(.system(size: 16, weight: .medium)).foregroundStyle(Color.accentColor)
                    .frame(width: 34, height: 34)
                    .background(Color.accentColor.opacity(0.11), in: RoundedRectangle(cornerRadius: 9))
                VStack(alignment: .leading, spacing: 3) {
                    Text(user?.userName ?? "远端网关").font(AppTypography.sectionTitle)
                    Text(host).font(AppTypography.small).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle).help(host)
                }
                Spacer(minLength: 4)
                if legacyTokenMigrationRequired {
                    StatusPill(text: "需更新密钥", color: .orange, compact: true)
                } else if let user {
                    StatusPill(text: stale ? "待刷新" : user.statusText, color: stale ? .orange : user.statusKind.color, compact: true)
                } else if busy {
                    StatusPill(text: "连接中", color: .accentColor, compact: true)
                } else {
                    StatusPill(text: "未连接", color: .orange, compact: true)
                }
            }

            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 4) {
                    if let user {
                        HStack(spacing: 6) {
                            let conc = user.maxConcurrent.map { "\(user.activeRequests)/\($0)" } ?? "\(user.activeRequests)/不限"
                            Label("并发 \(conc)", systemImage: "bolt.horizontal")
                            if let rpm = user.rpm { Text("· \(rpm) 次/分").foregroundStyle(.secondary) }
                        }.font(AppTypography.caption.weight(.medium)).monospacedDigit()
                    } else {
                        Text(legacyTokenMigrationRequired ? "请切换为用户密钥（cxu-）" : "尚未获取账号状态")
                            .font(AppTypography.caption.weight(.medium))
                    }
                    if let fetchedAt {
                        Text("上次更新 \(fetchedAt.formatted(date: Calendar.current.isDateInToday(fetchedAt) ? .omitted : .abbreviated, time: .standard))")
                            .font(.caption).foregroundStyle(stale ? Color.orange : .secondary)
                    }
                }
                Spacer(minLength: 3)
                Button(action: refresh) { Label("刷新", systemImage: "arrow.clockwise") }
                    .buttonStyle(.bordered).controlSize(.small).disabled(busy || endpoint.isEmpty || legacyTokenMigrationRequired)
                    .help("刷新当前用户配额与设备状态")
            }.padding(10).background(AppPalette.well, in: RoundedRectangle(cornerRadius: 9))

            if let user {
                sourcePool(user)
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("个人配额").font(AppTypography.caption.weight(.semibold))
                        Spacer()
                        Text("重置时区 \(user.timezoneLabel)").font(.caption).foregroundStyle(.secondary)
                    }.padding(.horizontal, 2)
                    VStack(alignment: .leading, spacing: 7) {
                        quotaRow("今日费用", used: user.dailyUSD, limit: user.dailyUSDLimit)
                        Divider()
                        quotaRow("本月费用", used: user.monthlyUSD, limit: user.monthlyUSDLimit)
                    }.padding(11).cardSurface()
                }
            }

            if let message { InfoNote(text: message, color: .orange) }
            Divider()
            HStack(spacing: 12) {
                Button { openPage(.overview) } label: { Label("概览", systemImage: "macwindow") }
                Button { openPage(.models) } label: { Label("模型", systemImage: "cube") }
                Button { openPage(.connections) } label: { Label("客户端接入", systemImage: "cable.connector") }
                Button { openPage(.usage) } label: { Label("我的用量", systemImage: "chart.bar.xaxis") }
                Spacer(minLength: 4)
                Button("退出") { NSApp.terminate(nil) }.keyboardShortcut("q").foregroundStyle(.secondary)
            }.buttonStyle(.borderless).font(AppTypography.small)
        }.padding(16).frame(width: 364).background(.regularMaterial)
    }

    private func quotaRow(_ title: String, used: Double, limit: Double?) -> some View {
        HStack {
            Text(title).foregroundStyle(.secondary)
            Spacer()
            Text("\(remoteMoney(used)) / \(limit.map(remoteMoney) ?? "不限")").monospacedDigit().fontWeight(.medium)
        }.font(AppTypography.small)
    }

    private func sourcePool(_ user: RemoteMenuUser) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("来源池").font(AppTypography.caption.weight(.semibold))
                Spacer()
                if user.sources.count > 4 {
                    Text("显示前 4 / \(user.sources.count) 个")
                        .font(AppTypography.small).foregroundStyle(.secondary)
                }
            }.padding(.horizontal, 2)
            if user.sources.isEmpty {
                Text(!user.showsSources ? "无来源状态权限" : user.hasSourceStatus ? "暂无来源" : "暂无来源状态")
                    .font(AppTypography.small).foregroundStyle(.secondary)
                    .padding(11).frame(maxWidth: .infinity, alignment: .leading).cardSurface()
            } else {
                VStack(spacing: 0) {
                    ForEach(Array(user.sources.prefix(4).enumerated()), id: \.offset) { index, source in
                        if index > 0 { Divider().padding(.leading, 13) }
                        sourceRow(source)
                    }
                }.padding(.horizontal, 11).cardSurface()
            }
        }
    }

    private func sourceRow(_ source: JSONValue) -> some View {
        let enabled = source["enabled"].bool != false
        let health = source["health"].string
        let quota = source["quota"]
        let balance = source["balance"]
        let credits = source["credits"]["available_count"].number
        return HStack(alignment: .top, spacing: 8) {
            ActivityDot(color: enabled && health == "ready" ? .green : .secondary,
                        active: (source["active_requests"].number ?? 0) > 0).padding(.top, 5)
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 5) {
                    Text(source["name"].string ?? "").font(.system(size: 12, weight: .semibold)).lineLimit(1)
                    if quota["stale"].bool == true {
                        Image(systemName: "clock").foregroundStyle(.orange).help("显示上次获取的额度")
                    }
                    Spacer(minLength: 3)
                    Text(enabled ? healthLabel(health) : "已停用").foregroundStyle(.secondary)
                }.font(.system(size: 10))
                if source["kind"].string == "official" && !quota["windows"].array.isEmpty {
                    HStack(alignment: .center, spacing: 8) {
                        MenuSourceQuota(quota: quota)
                        if let credits, credits > 0 {
                            Label(credits.formatted(.number.precision(.fractionLength(0))), systemImage: "ticket")
                                .font(.system(size: 11, weight: .medium)).monospacedDigit()
                                .foregroundStyle(.secondary).help("可用重置卡")
                        }
                    }
                } else if let amount = balance["amount"].number, amount.isFinite, let currency = balance["currency"].string {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text("余额").foregroundStyle(.secondary)
                        Text(balanceMoney(amount, currency: currency))
                            .font(AccountTypography.compactValue).monospacedDigit()
                        if balance["estimated"].bool == true {
                            Image(systemName: "function").foregroundStyle(.secondary).help("动态推算余额")
                        }
                        if balance["stale"].bool == true {
                            Image(systemName: "clock").foregroundStyle(.orange).help("显示上次获取的余额")
                        }
                    }.font(.system(size: 10))
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }.padding(.vertical, 9)
    }
}
