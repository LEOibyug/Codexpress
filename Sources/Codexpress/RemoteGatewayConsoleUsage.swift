import SwiftUI

struct RemoteConsoleUsageFilter: Equatable {
    var selection = UsageSelection()
    var device = ""
    var ingress = ""
    var status = ""
    var search = ""

    func fields(_ query: UsageQuery) -> [String: JSONValue] {
        var fields = query.payload
        fields.removeValue(forKey: "source_id")
        for (key, value) in [("remote_peer_id", device), ("ingress", ingress), ("status", status), ("search", search.trimmingCharacters(in: .whitespacesAndNewlines))] where !value.isEmpty {
            fields[key] = .string(value)
        }
        return fields
    }
}

private struct RemoteAnalyticsKey: Equatable {
    let query: UsageQuery.CacheKey
    let device: String
    let status: String
    let search: String
    let refreshID: Int
}

private struct RemoteAnalyticsResult {
    let key: RemoteAnalyticsKey
    let snapshot: UsageAnalyticsSnapshot
}

struct RemoteConsoleUsage: View {
    let target: RemoteUserTarget
    @Environment(\.windowIsActive) private var active
    @EnvironmentObject private var management: RemoteGatewayManagement
    @State private var filter = RemoteConsoleUsageFilter()
    @State private var showingLogs = false
    @State private var showMoreFilters = false
    @State private var period = UsageActivityPeriod.month
    @State private var summary: RemoteAnalyticsResult?
    @State private var activity: RemoteAnalyticsResult?
    @State private var devices: [RemoteConsoleDevice] = []
    @State private var deviceError: String?
    @State private var summaryError: String?
    @State private var activityError: String?
    @State private var refreshID = 0

    private var query: UsageQuery? {
        guard var query = filter.selection.query else { return nil }
        query.ingress = filter.ingress
        return query
    }
    private var activityQuery: UsageQuery? {
        guard let query else { return nil }
        var span = UsageQuery.last(days: period.days, now: Date(timeIntervalSince1970: query.to - 1), modelID: query.modelID)
        span.ingress = query.ingress
        return span
    }
    private func key(_ query: UsageQuery?) -> RemoteAnalyticsKey? {
        query.map { RemoteAnalyticsKey(query: $0.cacheKey, device: filter.device, status: filter.status, search: filter.search.trimmingCharacters(in: .whitespacesAndNewlines), refreshID: refreshID) }
    }
    private var snapshot: UsageAnalyticsSnapshot? { summary?.key == key(query) ? summary?.snapshot : nil }
    private var activitySnapshot: UsageAnalyticsSnapshot? {
        key(activityQuery) == key(query) ? snapshot : activity?.key == key(activityQuery) ? activity?.snapshot : nil
    }

    private var deviceFilter: Binding<String>? {
        management.capabilities.contains("apikey.list") || management.capabilities.contains("device.list") ? $filter.device : nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: AppMetrics.sectionSpacing) {
            UsagePageHeading(showingLogs: $showingLogs)
            if let message = management.message { InfoNote(text: message, color: .orange) }
            if let deviceError { InfoNote(text: deviceError, color: .orange) }
            if showingLogs {
                UsageLogsView(selection: $filter.selection, options: snapshot?.value["options"] ?? .null,
                              ingress: $filter.ingress, status: $filter.status, search: $filter.search,
                              remote: target, deviceID: deviceFilter, devices: devices)
            } else { overview }
        }
        .settingsPage()
        .task(id: UsageRefreshKey(selection: key(query), active: active)) { await refresh(activityOnly: false) }
        .task(id: UsageRefreshKey(selection: management.fetchedAt, active: active)) {
            guard active else { return }
            guard deviceFilter != nil else { devices = []; filter.device = ""; deviceError = nil; return }
            do {
                let op = management.capabilities.contains("apikey.list") ? "apikey.list" : "device.list"
                let list = try remoteConsoleDecode([RemoteConsoleDevice].self, await target.call(op))
                guard !Task.isCancelled, target.current else { return }
                devices = list; deviceError = nil
            } catch {
                guard !Task.isCancelled, target.current else { return }
                deviceError = "密钥列表未能更新，仍可查看个人用量。"
            }
        }
    }

    private var overview: some View {
        VStack(alignment: .leading, spacing: 16) {
            UsageFilters(selection: $filter.selection, options: snapshot?.value["options"] ?? .null,
                         showSourceFilter: false, deviceID: deviceFilter, devices: devices)
            DisclosureGroup(isExpanded: $showMoreFilters) {
                HStack {
                    Picker("入口", selection: $filter.ingress) {
                        Text("全部入口").tag("")
                        ForEach(["native", "ssh", "omp", "chatbot", "image", "unknown"], id: \.self) { Text(usageIngressName($0)).tag($0) }
                    }
                    Picker("结果", selection: $filter.status) {
                        Text("全部结果").tag(""); Text("成功").tag("success"); Text("未成功").tag("unsuccessful"); Text("进行中").tag("active")
                    }
                    TextField("请求 ID 或模型", text: $filter.search).settingsField()
                }.padding(.top, 5)
            } label: {
                Text(filter.ingress.isEmpty && filter.status.isEmpty && filter.search.isEmpty ? "更多筛选" : "更多筛选 · 已启用").font(AppTypography.caption)
            }
            if query == nil { InfoNote(text: "请选择不超过 366 天的有效日期范围。", color: .orange) }
            else {
                if let summaryError { retryNote(summaryError) }
                if let snapshot {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 16) {
                            let groups = snapshot.value["groups"].array
                            UsageSummaryCard(groups: groups)
                            UsageBreakdown(groups: groups, allowSourceGrouping: false) {
                                UsagePerformanceMetrics(data: snapshot.value)
                            }
                            if let activitySnapshot {
                                UsageActivityChart(days: usageActivityDays(activitySnapshot.daily, query: activitySnapshot.query), period: $period)
                            } else if activityError == nil { ProgressView("正在读取活跃度…").controlSize(.small) }
                            if let activityError { retryNote(activityError) }
                            UsageTrendChart(days: snapshot.daily, intraday: snapshot.query.isIntraday)
                            Text("更新于 " + snapshot.updatedAt.formatted(date: .omitted, time: .standard))
                                .font(AppTypography.small).foregroundStyle(.secondary).monospacedDigit().frame(maxWidth: .infinity, alignment: .trailing)
                        }.padding(.bottom, 4)
                    }
                } else if summaryError == nil { ProgressView("正在读取个人用量…") }
            }
        }
        .task(id: UsageRefreshKey(selection: key(activityQuery) == key(query) ? nil : key(activityQuery), active: active)) {
            activityError = nil
            if key(activityQuery) != key(query) { await refresh(activityOnly: true) }
        }
    }

    private func retryNote(_ message: String) -> some View {
        HStack {
            InfoNote(text: message, color: .orange)
            Button("重试") { refreshID += 1 }.buttonStyle(.link)
        }
    }

    private func refresh(activityOnly: Bool) async {
        guard active else { return }
        let requested = filter
        let requestedKey = key(activityOnly ? activityQuery : query)
        if activityOnly { activityError = nil } else { summaryError = nil }
        guard let requestedKey else { return }
        do { try await Task.sleep(for: .milliseconds(200)) } catch { return }
        while !Task.isCancelled, target.current {
            guard let query = activityOnly ? activityQuery : self.query, key(query) == requestedKey else { return }
            do {
                let value = try await target.call("usage.analytics", requested.fields(query))
                guard !Task.isCancelled, target.current, key(activityOnly ? activityQuery : self.query) == requestedKey else { return }
                guard case .array = value["groups"], case .array = value["daily"] else { throw RemoteConsoleError.invalid }
                let result = RemoteAnalyticsResult(key: requestedKey, snapshot: .init(query: query, value: value))
                if activityOnly { activity = result; activityError = nil } else { summary = result; summaryError = nil }
            } catch {
                guard !Task.isCancelled, target.current else { return }
                if activityOnly { activityError = "活跃度未能更新。" } else { summaryError = "个人用量未能更新。" }
            }
            do { try await Task.sleep(for: .seconds(activityOnly ? 30 : 15)) } catch { return }
        }
    }
}
