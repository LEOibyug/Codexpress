import SwiftUI

struct RemoteConsoleSources: View {
    let snapshot: RemoteUserSnapshot
    @State private var search = ""

    var body: some View {
        let projection = RemoteMenuUser(snapshot)
        if projection.hasSourceStatus {
            if projection.sources.isEmpty {
                EmptyState("暂无来源", subtitle: "网关未列出此账号可查看的来源。", symbol: "server.rack")
            } else {
                let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
                let visible = projection.sources.filter { query.isEmpty || $0["name"].string?.localizedCaseInsensitiveContains(query) == true }
                HStack {
                    TextField("搜索来源名称", text: $search).settingsField().frame(maxWidth: 270)
                    Spacer()
                    StatusPill(text: "只读", compact: true)
                }
                if visible.isEmpty {
                    EmptyState("未找到来源", subtitle: "试试其他名称。", symbol: "magnifyingglass") {
                        Button("清除搜索") { search = "" }
                    }
                } else {
                    LazyVStack(spacing: 0) {
                        ForEach(visible.indices, id: \.self) { index in
                            if index > 0 { Divider() }
                            RemoteSourceStatusRow(source: visible[index]).padding(16)
                        }
                    }.cardSurface()
                }
            }
        } else {
            InfoNote(text: "当前账号没有可查看的来源状态。")
        }
    }
}

struct RemoteSourceStatusRow: View {
    let source: JSONValue

    private var kindLabel: String? {
        switch source["kind"].string {
        case "official": "官方账号"
        case "api": "Responses API"
        case "openai": "OpenAI API Platform"
        case "google": "Google AI Studio"
        case let other: other
        }
    }

    var body: some View {
        let quota = source["quota"], balance = source["balance"], admission = source["admission"]
        let disabled = source["enabled"].bool == false
        let health = source["health"].string
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                Image(systemName: "server.rack").foregroundStyle(.secondary)
                Text(source["name"].string ?? "名称未提供").font(AppTypography.sectionTitle)
                if let kindLabel { Text(kindLabel).font(AppTypography.caption).foregroundStyle(.secondary) }
                Spacer()
                if let active = source["active_requests"].number { Text("在途 \(active.formatted())").monospacedDigit() }
                StatusPill(text: disabled ? "已停用" : healthLabel(health),
                           color: !disabled && health == "ready" ? AppPalette.accountHealthy : .secondary,
                           active: (source["active_requests"].number ?? 0) > 0)
            }
            if !quota["windows"].array.isEmpty {
                HStack {
                    MenuSourceQuota(quota: quota)
                    if quota["stale"].bool == true { Text("上次获取的额度").foregroundStyle(.orange) }
                }
            }
            if let amount = balance["amount"].number, let currency = balance["currency"].string {
                HStack {
                    Text("余额 \(balanceMoney(amount, currency: currency))").monospacedDigit()
                    if balance["estimated"].bool == true { Text("估算").foregroundStyle(.secondary) }
                    if balance["stale"].bool == true { Text("上次获取的余额").foregroundStyle(.orange) }
                }
            }
            if let count = source["credits"]["available_count"].number {
                Label("可用重置卡 \(count.formatted())", systemImage: "ticket").foregroundStyle(.secondary)
            }
            if let accepting = admission["accepting_new_conversations"].bool {
                Text(accepting ? "可接收新对话" : "不接收新对话").foregroundStyle(.secondary)
            }
        }.font(AppTypography.caption)
    }
}
