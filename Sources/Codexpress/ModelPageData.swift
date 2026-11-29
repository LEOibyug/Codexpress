import Foundation

/// A read-only projection for the shared model settings view.
@MainActor struct ModelPageData {
    enum Backend {
        case local(AppModel)
    }

    let backend: Backend
    let settings: AppSettings
    let sources: [Source]
    let configuredModelIDs: Set<String>
    let modelInformation: [String: JSONValue]
    let running: Bool
    let busy: Bool
    let metadataLoadFailed: Bool
    let modelInformationRefreshing: Bool
    let modelInformationError: String?
    let refreshingModels: Set<String>
    let metadataNotice: String? = nil
    let canStageMetadata = true
    let canDiscover = true
    let syncNote: String

    init(local: AppModel) {
        backend = .local(local)
        settings = local.settings
        sources = local.sources
        configuredModelIDs = Set(local.configuredModelIDs)
        modelInformation = local.modelInformation
        running = local.running
        busy = local.busy
        metadataLoadFailed = local.metadataLoadFailed
        modelInformationRefreshing = local.modelInformationRefreshing
        modelInformationError = local.modelInformationError
        refreshingModels = local.refreshingModels
        let localCodex = local.connectionMode == "official" ? "" : "本地 Codex 在「接入」中手动同步；"
        syncNote = "OMP 自动同步；\(localCodex)远端 Codex 在「远端 SSH」中预览并应用；聊天客户端请刷新模型列表。"
    }

    var editsDisabled: Bool { busy || metadataLoadFailed }

    func setEnabled(_ ids: [String], on source: String? = nil, enabled: Bool) throws {
        switch backend {
        case let .local(local):
            if let source { try local.setProviderModelsEnabled(sourceID: source, modelIDs: ids, enabled: enabled) }
            else { try local.setModelsEnabled(ids, enabled: enabled) }
        }
    }

    func saveModelSettings(model id: String, policy: ModelPolicy?, compaction: ModelCompactionRule?) async throws {
        switch backend {
        case let .local(local): try await local.saveModelSettings(model: id, policy: policy, compaction: compaction)
        }
    }
}
