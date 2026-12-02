import SwiftUI

private struct UsageLogFilter: Equatable {
    let criteria: RemoteConsoleUsageFilter
    let targetID: UUID?
    var query: UsageQuery? {
        guard var query = criteria.selection.query else { return nil }
        query.ingress = criteria.ingress
        return query
    }
}

private struct UsageLogRefresh: Equatable {
    let filter: UsageLogFilter
    let active: Bool
    let remoteRefresh: Date?
}

private struct UsageLogSelection: Identifiable {
    let item: UsageItem
    let filter: UsageLogFilter
    var id: String { item.id }
}

struct UsageLogsView: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.windowIsActive) private var windowIsActive
    @Binding var selection: UsageSelection
    let options: JSONValue
    @Binding var ingress: String
    @Binding var status: String
    @Binding var search: String
    var remote: RemoteUserTarget? = nil
    var deviceID: Binding<String>? = nil
    var devices: [RemoteConsoleDevice] = []
    @State private var records: [UsageItem] = []
    @State private var nextCursor: Double?
    @State private var total: Int?
    @State private var activeCount = 0
    @State private var failure: (filter: UsageLogFilter, message: String)?
    @State private var loadedFilter: UsageLogFilter?
    @State private var loadedQuery: UsageQuery?
    @State private var loadedPages = 1
    @State private var moreTask: Task<Void, Never>?
    @State private var selected: UsageLogSelection?
    private var availableOptions: JSONValue {
        if remote != nil { return options }
        return model.cachedUsageAnalytics(filter.query)?.value["options"] ?? options
    }
    private var filter: UsageLogFilter {
        let criteria = RemoteConsoleUsageFilter(selection: selection, device: deviceID?.wrappedValue ?? "", ingress: ingress,
                                               status: status, search: search.trimmingCharacters(in: .whitespacesAndNewlines))
        return UsageLogFilter(criteria: criteria, targetID: remote?.generation)
    }
    private var isActive: Bool { remote == nil ? model.settingsWindowActive : windowIsActive && remote?.current == true }
    private var showsCurrentResults: Bool { loadedFilter == filter && remote?.current != false }
    private var loadError: String? { failure?.filter == filter && remote?.current != false ? failure?.message : nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 15) {
            UsageFilters(selection: $selection, options: availableOptions, sourceTitle: "全部上游", showSourceFilter: remote == nil,
                         deviceID: deviceID, devices: devices)
            HStack(spacing: 9) {
                Picker("入口", selection: $ingress) {
                    Text("全部入口").tag("")
                    if !ingress.isEmpty && !availableOptions["ingresses"].array.compactMap(\.string).contains(ingress) { Text(usageIngressName(ingress)).tag(ingress) }
                    ForEach(availableOptions["ingresses"].array.compactMap(\.string), id: \.self) { Text(usageIngressName($0)).tag($0) }
                }.labelsHidden().frame(width: 142)
                Picker("状态", selection: $status) {
                    Text("全部结果").tag(""); Text("成功").tag("success"); Text("未成功").tag("unsuccessful"); Text("进行中").tag("active")
                }.labelsHidden().frame(width: 132)
                HStack(spacing: 6) {
                    Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                    TextField(remote == nil ? "搜索模型、来源或错误代码" : "搜索请求 ID 或模型", text: $search).textFieldStyle(.plain)
                    if !search.isEmpty {
                        Button { search = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(.secondary) }
                            .buttonStyle(.plain).accessibilityLabel("清除搜索")
                    }
                }.padding(.horizontal, 10).padding(.vertical, 7)
                    .background(AppPalette.card, in: RoundedRectangle(cornerRadius: 7))
                    .overlay(RoundedRectangle(cornerRadius: 7).strokeBorder(AppPalette.border).allowsHitTesting(false))
            }.controlSize(.regular).font(.system(size: 13))
            if let loadError, showsCurrentResults { InfoNote(text: loadError, color: .orange) }
            HStack {
                Text("请求记录").font(.system(size: 13, weight: .semibold))
                Spacer()
                if showsCurrentResults, let total {
                    Text("\(total.formatted()) 次请求" + (activeCount > 0 ? " · \(activeCount.formatted()) 次进行中" : ""))
                        .font(AppTypography.caption).foregroundStyle(.secondary).monospacedDigit()
                }
            }
            ScrollView {
                LazyVStack(spacing: 0) {
                    if !showsCurrentResults {
                        if selection.query == nil {
                            EmptyState("日期范围无效", subtitle: "请在筛选栏调整起止日期。", symbol: "calendar").frame(height: 230)
                        } else if let loadError {
                            EmptyState("暂时无法读取请求", subtitle: loadError, symbol: "exclamationmark.circle").frame(height: 230)
                        } else if remote == nil && !model.running {
                            EmptyState("网关未连接", subtitle: "启动网关后即可读取请求记录。", symbol: "network.slash").frame(height: 230)
                        } else {
                            ProgressView("正在载入请求…").controlSize(.small).frame(maxWidth: .infinity, minHeight: 230)
                        }
                    } else if records.isEmpty {
                        EmptyState("没有匹配的请求", subtitle: "试试更长的时间范围或清除筛选。", symbol: "list.bullet.rectangle").frame(height: 230)
                    }
                    ForEach(showsCurrentResults ? records : []) { item in
                        Button { selected = UsageLogSelection(item: item, filter: filter) } label: { requestRow(item) }.buttonStyle(.plain)
                        if item.id != records.last?.id { Divider().padding(.horizontal, 15) }
                    }
                    if showsCurrentResults && nextCursor != nil {
                        Divider()
                        Button(moreTask == nil ? "载入更多请求" : "正在载入…") {
                            guard moreTask == nil else { return }
                            moreTask = Task { await loadMore() }
                        }
                            .buttonStyle(.link).padding(16).disabled(moreTask != nil || !isActive)
                    }
                }.cardSurface().padding(.bottom, 4)
            }
        }
        .sheet(item: $selected) { session in
            if session.filter == filter, remote?.current != false {
                UsageRequestDetailView(item: session.item, remote: remote, devices: devices)
            }
        }
        .onChange(of: filter) {
            if remote != nil { selected = nil }
            cancelPagination()
        }
        .onChange(of: isActive) { if !isActive { cancelPagination() } }
        .onDisappear { cancelPagination() }
        .task(id: UsageRefreshKey(selection: filter, active: isActive)) {
            guard remote == nil, isActive else { return }
            let requested = filter
            guard model.cachedUsageAnalytics(requested.query) == nil else { return }
            do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
            guard !Task.isCancelled, let query = requested.query else { return }
            _ = try? await model.usageAnalytics(query)
        }
        .task(id: UsageLogRefresh(filter: filter, active: isActive, remoteRefresh: remote?.management.fetchedAt)) {
            guard isActive, !Task.isCancelled else { return }
            let requested = filter
            failure = nil
            guard requested.query != nil else { return }
            do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
            while !Task.isCancelled, remote?.current != false {
                guard let query = requested.query else { break }
                do {
                    let result = try await page(requested, query: query)
                    guard !Task.isCancelled, requested == filter, remote?.current != false else { break }
                    let incoming = pageItems(result)
                    if moreTask == nil || loadedFilter != requested {
                        let preserving = loadedFilter == requested && loadedPages > 1
                        let previous = preserving ? records.filter { (query.from..<query.to).contains($0.value["started_at"].number ?? 0) } : []
                        let merged = usageMergeFirstPage(previous: previous, incoming: incoming, previousCursor: nextCursor, incomingCursor: result["next_cursor"].number, preserving: preserving, capacity: loadedPages * 50)
                        records = merged.records; nextCursor = merged.nextCursor
                        if !merged.preservedHistory { loadedPages = 1 }
                        loadedQuery = query
                    }
                    total = result["total"].number.map { Int($0) }; activeCount = Int(result["active_count"].number ?? 0)
                    loadedFilter = requested; failure = nil
                } catch {
                    guard !Task.isCancelled, requested == filter, remote?.current != false else { break }
                    failure = (requested, error.localizedDescription)
                }
                do { try await Task.sleep(for: .milliseconds(remote == nil ? 1500 : 5000)) } catch { break }
            }
        }
    }
    private func requestRow(_ request: UsageItem) -> some View {
        let item = request.value
        return VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .center, spacing: 10) {
                Circle().fill(statusColor(item)).frame(width: 7, height: 7)
                VStack(alignment: .leading, spacing: 4) {
                    Text(item["model"].string ?? "未知模型").font(.system(size: 13, weight: .semibold)).lineLimit(1)
                    if remote == nil {
                        Text(item["source_name"].string ?? "已移除来源").font(.system(size: 12)).foregroundStyle(.secondary).lineLimit(1)
                    } else if let peer = item["token_details"]["remote_peer_id"].string {
                        Text(usagePeerLabel(peer, devices: devices)).font(.system(size: 12)).foregroundStyle(.secondary).lineLimit(1)
                    }
                }
                Spacer(minLength: 12)
                VStack(alignment: .trailing, spacing: 4) {
                    Text(usageCostMoney(item["cost"])).font(.system(size: 14, weight: .semibold)).monospacedDigit()
                    if item["cost"]["total_usd"].number != nil, item["cost"]["billing_basis"].string != nil {
                        Text(item["cost"]["billing_basis"].string == "upstream_charge" ? "实际扣费" : "参考价估算")
                            .font(.system(size: 11)).foregroundStyle(.secondary)
                    }
                }
                StatusPill(text: usageRequestStatus(item), color: statusColor(item), active: item["active"].bool == true)
                Image(systemName: "chevron.right").font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary)
            }
            HStack(spacing: 14) {
                Text(item["started_at"].number.map { Date(timeIntervalSince1970: $0).formatted(.dateTime.month().day().hour().minute().second()) } ?? "—")
                Text(usageIngressName(item["ingress"].string))
                Text("入 " + usageRequestTokens(item, "input") + " · 出 " + usageRequestTokens(item, "output"))
                Spacer(minLength: 0)
                if remote == nil, let code = item["error_code"].string { Text(code).foregroundStyle(.orange).lineLimit(1).help(code) }
                else if let status = item["http_status"].number { Text("HTTP \(Int(status))") }
                Text(usageSeconds(item["latency_ms"].number)).fixedSize()
            }.font(.system(size: 12)).foregroundStyle(.secondary).monospacedDigit()
        }.padding(18).contentShape(Rectangle())
    }
    private func statusColor(_ item: JSONValue) -> Color {
        item["active"].bool == true ? .accentColor : item["status"].string == "success" ? .green : .orange
    }
    private func page(_ requested: UsageLogFilter, query: UsageQuery, before: Double? = nil) async throws -> JSONValue {
        if let remote {
            var fields = requested.criteria.fields(query)
            if let before { fields["before"] = .number(before) }
            let result = try await remote.call("usage.requests", fields)
            guard case .array = result["records"] else { throw RemoteConsoleError.invalid }
            return result
        }
        return try await model.usageRequests(query, status: requested.criteria.status, search: requested.criteria.search, before: before)
    }
    private func pageItems(_ result: JSONValue) -> [UsageItem] {
        result["records"].array.enumerated().compactMap { index, record in
            guard remote == nil || record["attempt_id"].string != nil else { return nil }
            return UsageItem(record, index: index)
        }
    }
    private func cancelPagination() {
        moreTask?.cancel(); moreTask = nil
    }
    private func loadMore() async {
        let requested = filter
        defer { if !Task.isCancelled { moreTask = nil } }
        guard !Task.isCancelled, isActive, let cursor = nextCursor, let query = loadedQuery, loadedFilter == requested else { return }
        do {
            let result = try await page(requested, query: query, before: cursor)
            guard !Task.isCancelled, remote?.current != false, requested == filter, loadedQuery == query, nextCursor == cursor else { return }
            var seen = Set(records.map(\.id))
            records += pageItems(result).filter { seen.insert($0.id).inserted }
            loadedPages += 1
            nextCursor = result["next_cursor"].number; failure = nil
        } catch {
            if !Task.isCancelled, remote?.current != false, requested == filter { failure = (requested, error.localizedDescription) }
        }
    }
}
