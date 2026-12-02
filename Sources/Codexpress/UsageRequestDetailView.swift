import SwiftUI
import AppKit

struct UsageRequestDetailView: View {
    let item: UsageItem
    var remote: RemoteUserTarget? = nil
    var devices: [RemoteConsoleDevice] = []
    @EnvironmentObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @Environment(\.windowIsActive) private var windowIsActive
    @State private var detail: JSONValue = .null
    @State private var bodyText = ""
    @State private var nextOffset: Double?
    @State private var loadError: String?
    @State private var loading = false
    @State private var copying = false
    @State private var copied = false
    @State private var selectedID: String?
    @State private var copyTask: Task<Void, Never>?
    @State private var isVisible = false
    private var attemptID: String { selectedID ?? item.id }
    private var isActive: Bool { remote == nil ? model.settingsWindowActive : windowIsActive && remote?.current == true }
    private var record: JSONValue {
        guard remote?.current != false else { return .null }
        return detail["record"] == .null ? item.value : detail["record"]
    }
    private var diagnostic: JSONValue { remote == nil ? detail["diagnostic"] : .null }
    private var failed: Bool { ["failed", "interrupted"].contains(record["status"].string ?? "") }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            PageHeading("请求详情", subtitle: record["model"].string ?? "未知模型") {
                if remote == nil, failed {
                    Button(copied ? "已复制" : "复制错误反馈") { copyTask?.cancel(); copyTask = Task { await copyFeedback() } }
                        .disabled(loading || copying || detail == .null)
                }
                Button("完成") { dismiss() }.keyboardShortcut(.defaultAction).buttonStyle(.borderedProminent)
            }
            if let loadError, remote?.current != false { InfoNote(text: loadError, color: .orange) }
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    metadata
                    tokenAndPricing
                    if remote == nil, failed { errorFeedback }
                    if diagnostic != .null {
                        VStack(alignment: .leading, spacing: 13) {
                            DisclosureGroup("响应头") { codeBlock(usagePrettyJSON(diagnostic["response_headers"])) }
                            if !diagnostic["adapted_parameters"].array.isEmpty {
                                DisclosureGroup("参数调整") { codeBlock(usagePrettyJSON(diagnostic["adapted_parameters"])) }
                            }
                        }.font(.system(size: 13)).padding(18).cardSurface()
                    }
                    if remote == nil, !detail["related"].array.isEmpty { relatedAttempts }
                }.padding(.bottom, 4)
            }
        }.padding(24).frame(minWidth: 760, idealWidth: 820, maxWidth: 980, minHeight: 660, idealHeight: 760, maxHeight: 900)
        .onAppear { isVisible = true }
        .onDisappear { isVisible = false; copyTask?.cancel(); copyTask = nil }
        .task(id: UsageRefreshKey(selection: attemptID, active: isActive)) {
            guard isActive else { return }
            copyTask?.cancel()
            await load()
            let id = attemptID
            while !Task.isCancelled, remote?.current != false, id == attemptID, detail != .null,
                  record["cost"]["billing_basis"].string != "upstream_charge",
                  record["active"].bool == true || (record["status"].string == "success"
                    && record["token_details"]["source_kind"].string == "api"
                    && Date().timeIntervalSince1970 - (record["started_at"].number ?? 0)
                        - (record["latency_ms"].number ?? 0) / 1000 < 600) {
                do { try await Task.sleep(for: .seconds(3)) } catch { break }
                guard !Task.isCancelled, remote?.current != false, id == attemptID else { break }
                // Keep body pagination, selections and error text intact.
                if let next = try? await requestDetail(id, recordOnly: true),
                   !Task.isCancelled, remote?.current != false, id == attemptID, case .object(var fields) = detail {
                    fields["record"] = next["record"]
                    detail = .object(fields)
                }
            }
        }
    }
    private var metadata: some View {
        VStack(alignment: .leading, spacing: 13) {
            HStack {
                Text(remote == nil ? record["source_name"].string ?? "已移除来源" : "执行信息").font(.system(size: 14, weight: .semibold))
                Spacer()
                StatusPill(text: usageRequestStatus(record), color: record["status"].string == "success" ? .green : record["active"].bool == true ? .accentColor : .orange)
            }
            Grid(alignment: .leading, horizontalSpacing: 28, verticalSpacing: 10) {
                GridRow { field("时间", record["started_at"].number.map { Date(timeIntervalSince1970: $0).formatted(date: .numeric, time: .standard) } ?? "—"); field("入口", usageIngressName(record["ingress"].string ?? diagnostic["ingress"].string)) }
                GridRow { field("HTTP 状态", (record["http_status"].number ?? diagnostic["http_status"].number).map { String(Int($0)) } ?? "—"); field("请求耗时", usageSeconds(record["latency_ms"].number)) }
                GridRow { field("输入 / 输出", usageRequestTokens(record, "input") + " / " + usageRequestTokens(record, "output")); field("首 Token", usageSeconds(record["first_token_latency_ms"].number)) }
                GridRow { field("费用", usageCostMoney(record["cost"])); field(outputRateLabel, outputRate) }
            }
            if let remote, remote.current {
                Divider()
                if let peer = record["token_details"]["remote_peer_id"].string {
                    detailRow(remote.management.capabilities.contains("apikey.list") ? "API 密钥" : "设备", usagePeerLabel(peer, devices: devices, includingID: true))
                }
                if let requestID = record["request_id"].string { detailRow("请求 ID", requestID) }
                detailRow("尝试 ID", attemptID)
            }
            if let path = diagnostic["path"].string {
                Divider()
                Text((diagnostic["method"].string ?? "POST") + " " + path).font(.system(size: 12, design: .monospaced)).textSelection(.enabled)
            }
            if let url = diagnostic["upstream_url"].string { Text(url).font(.system(size: 12, design: .monospaced)).foregroundStyle(.secondary).textSelection(.enabled).fixedSize(horizontal: false, vertical: true) }
        }.padding(18).cardSurface()
    }
    private var outputRateLabel: String {
        record["output_tps"].number != nil && record["generation_tps"].number == nil ? "输出速度 · 按总耗时" : "生成速度"
    }
    private var outputRate: String {
        record["output_tps"].number.map { usageRate($0, estimated: record["token_details"]["output_estimated"].bool == true) + " TPS" } ?? "—"
    }
    private var tokenAndPricing: some View {
        let tokens = record["token_details"], cost = record["cost"]
        return DisclosureGroup("Token 与计价") {
            VStack(alignment: .leading, spacing: 11) {
                detailRow("输入 Token", usageRequestTokens(record, "input", unavailable: "未报告"))
                detailRow("输出 Token", usageRequestTokens(record, "output", unavailable: "未报告"))
                detailRow("输入输出比", usageInputOutputRatio(tokens["input_available"].bool == false ? nil : record["input_tokens"].number, tokens["output_available"].bool == false ? nil : record["output_tokens"].number, estimated: tokens["input_estimated"].bool == true || tokens["output_estimated"].bool == true))
                detailRow("缓存读取", tokens["cached_input_reported"].bool != false ? record["cached_input_tokens"].number.map { usageCount($0) } ?? "未报告" : "未报告")
                detailRow("缓存写入", tokens["cache_write_input_tokens"].number.map { usageCount($0) } ?? "未报告")
                detailRow("推理 Token", tokens["reasoning_output_tokens"].number.map { usageCount($0) } ?? "未报告")
                if remote == nil { detailRow("上游报告总量", tokens["reported_total_tokens"].number.map { usageCount($0) } ?? "未报告") }
                if let complete = record["complete"].bool { detailRow("计数状态", complete ? "完整" : "未完整报告") }
                if record["generation_tps"].number != nil { detailRow("生成耗时", usageSeconds(record["generation_ms"].number)) }
                Divider()
                if cost == .null { Text(remote == nil ? "此记录未保存计价详情。" : "远端未返回此请求的计价详情。").foregroundStyle(.secondary) }
                else {
                    if remote == nil || cost["status"].string != nil { detailRow("计价状态", usageCostStatus(cost)) }
                    if remote == nil || cost["billing_basis"].string != nil {
                        detailRow("计价依据", remote != nil && cost["billing_basis"].string == "upstream_charge" ? "上游实际扣费" : usageBillingBasis(cost))
                    }
                    if cost["billing_basis"].string == "upstream_charge" {
                        detailRow("实际扣费", usageCostMoney(cost))
                        if remote == nil, let id = cost["upstream_record_id"].string { detailRow("账单记录", id) }
                    } else {
                        if remote == nil { detailRow("计价模型", cost["price_model"].string ?? "—") }
                        if let tier = cost["service_tier"].string ?? tokens["service_tier"].string { detailRow("计费模式", tier) }
                        detailRow("非缓存输入", usageMoney(cost["input_usd"].number))
                        detailRow("缓存读取", usageMoney(cost["cached_input_usd"].number))
                        detailRow("缓存写入", usageMoney(cost["cache_write_usd"].number))
                        detailRow("输出", usageMoney(cost["output_usd"].number))
                        detailRow("合计", usageMoney(cost["total_usd"].number))
                        detailRow("缓存节省", usageMoney(cost["cache_savings_usd"].number))
                        if cost["rates"] != .null {
                            Text("每百万 Token").font(.system(size: 12)).foregroundStyle(.secondary).padding(.top, 3)
                            detailRow("输入 / 缓存 / 输出", usageMoney(cost["rates"]["input"].number, estimated: false) + " / " + usageMoney(cost["rates"]["cached_input"].number, estimated: false) + " / " + usageMoney(cost["rates"]["output"].number, estimated: false))
                        }
                        if cost["long_context_waived"].bool == true { detailRow("长上下文", "已免加价") }
                        else if cost["long_context"].bool == true { detailRow("长上下文", "已按长上下文价格折算") }
                        if remote == nil, let revision = cost["revision"].string { detailRow("价格版本", revision) }
                    }
                }
            }.padding(.top, 13)
        }.font(.system(size: 13)).padding(18).cardSurface()
    }
    private func detailRow(_ title: String, _ value: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 18) {
            Text(title).foregroundStyle(.secondary)
            Spacer(minLength: 8)
            Text(value).monospacedDigit().multilineTextAlignment(.trailing).textSelection(.enabled)
        }
    }
    private func field(_ name: String, _ value: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text(name).font(.system(size: 12)).foregroundStyle(.secondary).frame(width: 78, alignment: .leading)
            Text(value).font(.system(size: 13)).monospacedDigit().textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }
    }
    private var errorFeedback: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack { Text("错误反馈").font(.system(size: 14, weight: .semibold)); Spacer(); if loading { ProgressView().controlSize(.small) } }
            if diagnostic == .null {
                Text(loading ? "正在读取…" : "未保存错误详情").font(.system(size: 13)).foregroundStyle(.secondary)
            } else {
                if let message = diagnostic["error_message"].string, !message.isEmpty { Text(message).font(.system(size: 12)).textSelection(.enabled).fixedSize(horizontal: false, vertical: true) }
                HStack(spacing: 14) {
                    if let kind = diagnostic["error_kind"].string { Text(kind) }
                    if let code = diagnostic["error_code"].string { Text("代码 " + code) }
                    if let param = diagnostic["error_param"].string { Text("参数 " + param) }
                }.font(.system(size: 12, design: .monospaced)).foregroundStyle(.secondary).textSelection(.enabled)
                if let error = diagnostic["body_decode_error"].string { InfoNote(text: error, color: .orange) }
                else if diagnostic["body_evicted"].bool == true {
                    InfoNote(text: "错误正文已过期或已清理。")
                } else if !bodyText.isEmpty {
                    ScrollView { codeBlock(bodyText) }
                        .frame(height: min(280, max(70, CGFloat(bodyText.split(separator: "\n", omittingEmptySubsequences: false).count) * 17 + 24)))
                }
                else if !loading { Text("上游未返回错误正文。").font(.system(size: 13)).foregroundStyle(.secondary) }
                if diagnostic["body_truncated"].bool == true { InfoNote(text: "上游错误正文超过保存上限，已保留前 " + byteCount(diagnostic["body_saved_bytes"].number) + "。", color: .orange) }
                if diagnostic["body_complete"].bool == false && diagnostic["body_truncated"].bool != true && diagnostic["body_evicted"].bool != true { InfoNote(text: "连接结束前未收到完整错误正文。", color: .orange) }
                if nextOffset != nil {
                    HStack { Text("已读取 " + byteCount(Double(bodyText.utf8.count)) + " / " + byteCount(diagnostic["body_saved_bytes"].number)).foregroundStyle(.secondary); Spacer(); Button("读取更多") { Task { await loadMore() } }.disabled(loading || copying) }.font(.system(size: 12))
                }
            }
        }.padding(18).cardSurface()
    }
    private var relatedAttempts: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("相关尝试").font(.system(size: 14, weight: .semibold))
            ForEach(Array(detail["related"].array.enumerated()), id: \.offset) { _, related in
                if let id = related["attempt_id"].string {
                    Button { selectedID = id } label: {
                        HStack { Text(related["source_name"].string ?? "已移除来源"); Text(related["model"].string ?? "").foregroundStyle(.secondary); Spacer(); Text(usageRequestStatus(related)); Image(systemName: "chevron.right").foregroundStyle(.tertiary) }.font(.system(size: 13)).contentShape(Rectangle())
                    }.buttonStyle(.plain)
                }
            }
        }.padding(18).cardSurface()
    }
    private func codeBlock(_ text: String) -> some View {
        Text(text).font(.system(size: 12, design: .monospaced)).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading).padding(12).background(AppPalette.well, in: RoundedRectangle(cornerRadius: 7)).fixedSize(horizontal: false, vertical: true)
    }
    private func byteCount(_ value: Double?) -> String { value.map { ByteCountFormatter.string(fromByteCount: Int64($0), countStyle: .file) } ?? "—" }
    private func requestDetail(_ id: String, recordOnly: Bool = false) async throws -> JSONValue {
        if let remote {
            let result = try await remote.call("usage.detail", ["attempt_id": .string(id)])
            guard result["record"]["attempt_id"].string == id else { throw AppError.message("远端未返回这次请求的详情。") }
            return .object(["record": result["record"]])
        }
        return try await model.usageDetail(attemptID: id, recordOnly: recordOnly)
    }
    private func load() async {
        let id = attemptID
        loading = true; copied = false; bodyText = ""; nextOffset = nil; detail = .null; loadError = nil
        defer { if !Task.isCancelled, id == attemptID { loading = false } }
        do {
            let result = try await requestDetail(id)
            guard !Task.isCancelled, remote?.current != false, id == attemptID else { return }
            detail = result
            if remote == nil { bodyText = result["diagnostic"]["body_text"].string ?? ""; nextOffset = result["diagnostic"]["body_next_offset"].number }
        } catch { if !Task.isCancelled, remote?.current != false, id == attemptID { loadError = error.localizedDescription } }
    }
    @discardableResult private func loadMore() async -> Bool {
        guard remote == nil, !Task.isCancelled, isVisible else { return false }
        guard let offset = nextOffset else { return true }
        let id = attemptID
        loading = true; defer { if id == attemptID { loading = false } }
        do {
            let result = try await model.usageDetail(attemptID: id, bodyOffset: offset)
            guard !Task.isCancelled, id == attemptID else { return false }
            let next = result["diagnostic"]["body_next_offset"].number
            guard next == nil || next! > offset else { loadError = "读取错误正文失败，请关闭详情后重试。"; return false }
            bodyText += result["diagnostic"]["body_text"].string ?? ""; nextOffset = next
            return true
        } catch { if id == attemptID { loadError = error.localizedDescription }; return false }
    }
    private func copyFeedback() async {
        let id = attemptID
        guard remote == nil, !Task.isCancelled, isVisible else { return }
        copying = true; defer { copying = false }
        while nextOffset != nil {
            guard !Task.isCancelled, isVisible, id == attemptID else { return }
            if !(await loadMore()) { return }
        }
        guard !Task.isCancelled, isVisible, id == attemptID, detail != .null else { return }
        let startedAt = Date(timeIntervalSince1970: record["started_at"].number ?? 0)
        var values: [String] = ["Codexpress 错误反馈"]
        values.append("时间：" + startedAt.formatted(date: .numeric, time: .standard))
        values.append("来源：" + (record["source_name"].string ?? "—"))
        values.append("模型：" + (record["model"].string ?? "—"))
        values.append("状态：" + usageRequestStatus(record))
        values.append("入口：" + usageIngressName(record["ingress"].string ?? diagnostic["ingress"].string))
        if diagnostic != .null {
            let httpStatus = diagnostic["http_status"].number.map { String(Int($0)) } ?? "—"
            values.append("HTTP：" + httpStatus)
            values.append("上游：" + (diagnostic["upstream_url"].string ?? "—"))
            values.append("错误：" + (diagnostic["error_message"].string ?? "—"))
            values.append("代码：" + (diagnostic["error_code"].string ?? "—"))
            values.append("响应头：\n" + usagePrettyJSON(diagnostic["response_headers"]))
            values.append("参数调整：\n" + usagePrettyJSON(diagnostic["adapted_parameters"]))
            values.append("错误正文：\n" + bodyText)
            if diagnostic["body_truncated"].bool == true { values.append("正文超过保存上限，已截断。") }
            if diagnostic["body_evicted"].bool == true { values.append("错误正文已清理。") }
        } else { values.append("此记录未保存错误详情。") }
        if let error = diagnostic["body_decode_error"].string { values.append(error) }
        guard !Task.isCancelled, isVisible, id == attemptID else { return }
        NSPasteboard.general.clearContents(); NSPasteboard.general.setString(values.joined(separator: "\n"), forType: .string); copied = true
    }
}

func usageRequestTokens(_ record: JSONValue, _ kind: String, unavailable: String = "—") -> String {
    let details = record["token_details"]
    guard details["\(kind)_available"].bool != false, let count = record["\(kind)_tokens"].number else { return unavailable }
    return usageCount(count, estimated: details["\(kind)_estimated"].bool == true)
}

func usagePeerLabel(_ id: String, devices: [RemoteConsoleDevice], includingID: Bool = false) -> String {
    guard let name = devices.first(where: { $0.id.caseInsensitiveCompare(id) == .orderedSame })?.name, !name.isEmpty else { return id }
    return includingID ? "\(name) · \(id)" : name
}
