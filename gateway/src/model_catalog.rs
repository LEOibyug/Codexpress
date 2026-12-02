use crate::{
    compaction::ModelCompactionRule,
    model::AppState,
    model_policy::{self, ClientKind},
    users::UserModelRule,
};
use anyhow::{bail, Context, Result};
use axum::{http::{request::Parts, StatusCode}, response::{IntoResponse, Response}, Json};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, future::Future,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path, sync::Arc, time::SystemTime,
};
use sha2::{Digest, Sha256};

pub(crate) fn client(parts: &Parts) -> ClientKind {
    if parts.extensions.get::<crate::omp_ingress::OmpIngress>().is_some() {
        ClientKind::Omp
    } else if parts.extensions.get::<crate::chatbot::ChatbotIngress>().is_some() {
        ClientKind::Chatbot
    } else {
        ClientKind::Codex
    }
}

#[derive(Clone)]
pub(crate) struct ModelClientRejection;

pub(crate) async fn check_client_for_user(
    state: &Arc<AppState>,
    model: &str,
    client: ClientKind,
    user_id: Option<&str>,
) -> Option<Response> {
    let admin_allowed = {
        let policies = state.model_policies.read().await;
        model_policy::client_allowed(&policies, model, client)
    };
    let user_allowed = user_id.is_none_or(|uid| state.users.model_allowed_for_client(uid, model, client));
    (!admin_allowed || !user_allowed).then(|| {
        let message = if !admin_allowed {
            format!("模型 {model} 未向此接入端开放，请在模型设置中启用")
        } else {
            format!("当前用户已在个人模型设置中对当前接入端停用模型 {model}")
        };
        let mut response = (StatusCode::BAD_REQUEST, Json(json!({"error":{
            "type":"invalid_request_error", "code":"model_not_enabled_for_client", "param":"model",
            "message":message
        }}))).into_response();
        response.extensions_mut().insert(ModelClientRejection);
        response
    })
}

// Release the configuration boundary after the HTTP future has been submitted,
// not after upstream headers arrive; saving settings must not wait on a stream.
pub(crate) async fn start_submission<F: Future>(
    guard: tokio::sync::MutexGuard<'_, ()>,
    future: F,
) -> F::Output {
    use std::task::Poll;
    tokio::pin!(future);
    let first = std::future::poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await;
    drop(guard);
    match first {
        Poll::Ready(result) => result,
        Poll::Pending => future.await,
    }
}

pub(crate) fn configuration_revision(
    rules: &[ModelCompactionRule], sources: &[crate::model::SourceRuntime],
    policies: &[crate::model_policy::ModelPolicy], mode: &str, fixed: Option<&str>,
    client_source_ids: &model_policy::ClientSourceIds,
) -> String {
    let mut sources: Vec<_> = sources.iter().map(|runtime| {
        let source = &runtime.source;
        let models: BTreeSet<_> = source.models.iter().collect();
        (source.id.as_str(), json!({"id":source.id,"enabled":source.enabled,"kind":source.kind,"models":models}))
    }).collect();
    sources.sort_unstable_by(|left, right| left.0.cmp(right.0));
    let mut policies: Vec<_> = policies.iter().collect();
    policies.sort_unstable_by(|left, right| left.model.cmp(&right.model));
    let snapshot = json!({"rules":crate::compaction::revision(rules),"sources":sources,"policies":policies,"mode":mode,"fixed":fixed,"client_source_ids":client_source_ids});
    format!("{:x}", Sha256::digest(serde_json::to_vec(&snapshot).expect("JSON catalog configuration")))
}

fn merge_metadata(entries: &mut BTreeMap<String, Value>, mut catalog: Value) {
    let Some(models) = catalog.get_mut("models").and_then(Value::as_array_mut) else { return; };
    for model in models.drain(..) {
        if let Some(id) = model["slug"].as_str() { entries.insert(id.to_owned(), model); }
    }
}

const LOCAL_CAPABILITIES: &str = "model-catalogs/local-capabilities.json";
const MAX_IMPORT_BYTES: usize = 256 * 1024;

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LocalCapabilities {
    models: Vec<LocalCapability>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LocalCapability {
    slug: String,
    max_context_window: i64,
    auto_compact_token_limit: Option<i64>,
}

impl LocalCapabilities {
    fn parse(json: &[u8]) -> Result<Self> {
        if json.len() > MAX_IMPORT_BYTES { bail!("模型能力 JSON 不能超过 256 KiB"); }
        let mut capabilities: Self = serde_json::from_slice(json)
            .map_err(|_| anyhow::anyhow!("模型能力 JSON 格式错误；请只使用 models、slug、max_context_window、auto_compact_token_limit 字段"))?;
        if capabilities.models.len() > 200 { bail!("最多支持导入 200 条模型能力"); }
        capabilities.models.sort_unstable_by(|left, right| left.slug.cmp(&right.slug));
        if capabilities.models.windows(2).any(|entries| entries[0].slug == entries[1].slug) {
            bail!("模型能力包含重复的模型 ID");
        }
        for model in &capabilities.models {
            if model.slug.is_empty() || model.slug.len() > 256
                || model.slug.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                bail!("模型 ID 必须为 1 至 256 字节且不含空白或控制字符");
            }
            if model.slug == crate::images::MODEL { bail!("不支持导入图像模型的文本预算"); }
            crate::compaction::validate_budget(&model.slug, Some(model.max_context_window), model.auto_compact_token_limit)?;
        }
        Ok(capabilities)
    }

    fn load(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path)?.take(MAX_IMPORT_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        Self::parse(&bytes)
    }

    fn save(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("无法确定模型能力目录")?;
        fs::create_dir_all(parent)?;
        let bytes = serde_json::to_vec(self)?;
        let temporary = parent.join(format!(".codexpress-{}.tmp", uuid::Uuid::new_v4()));
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
        // Rename is the commit point; nothing fallible follows it.
        let result = file.write_all(&bytes).and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temporary, path));
        if result.is_err() { let _ = fs::remove_file(&temporary); }
        result?;
        Ok(())
    }

    fn merge(&self, entries: &mut BTreeMap<String, Value>) {
        for model in &self.models {
            let metadata = entries.entry(model.slug.clone())
                .or_insert_with(|| crate::compaction::metadata_for_model(&[], &model.slug));
            let context = metadata["context_window"].as_i64().filter(|n| *n >= 2)
                .unwrap_or(model.max_context_window).min(model.max_context_window);
            metadata["context_window"] = json!(context);
            metadata["max_context_window"] = json!(model.max_context_window);
            metadata["auto_compact_token_limit"] = json!(model.auto_compact_token_limit);
            if let Some(fields) = metadata.as_object_mut() {
                for field in ["default_context_window", "default_max_context_window", "default_auto_compact_token_limit"] {
                    fields.remove(field);
                }
            }
        }
    }
}

// Polls only check cached catalog identities. Local overrides publish explicitly.
pub(crate) struct MetadataCache {
    official_signature: Option<(u64, SystemTime)>,
    google_signature: Option<(u64, SystemTime)>,
    local: LocalCapabilities,
    metadata: Arc<[Value]>,
    pub(crate) revision: String,
}

impl MetadataCache {
    pub(crate) fn open(state_dir: &Path) -> Self {
        let local = LocalCapabilities::load(&state_dir.join(LOCAL_CAPABILITIES)).unwrap_or_default();
        let mut cache = Self {
            official_signature: None,
            google_signature: None,
            local,
            metadata: Arc::from([]),
            revision: String::new(),
        };
        cache.refresh(state_dir);
        cache
    }

    pub(crate) fn refresh(&mut self, state_dir: &Path) {
        self.refresh_from_disk(state_dir, false);
    }

    fn refresh_from_disk(&mut self, state_dir: &Path, force: bool) {
        let google_path = state_dir.join("model-catalogs/google-latest.json");
        let official_path = state_dir.join("model-catalogs/official-latest.json");
        let google_sig = std::fs::metadata(&google_path).ok().and_then(|metadata| {
            Some((metadata.len(), metadata.modified().ok()?))
        });
        let official_sig = std::fs::metadata(&official_path).ok().and_then(|metadata| {
            Some((metadata.len(), metadata.modified().ok()?))
        });
        if !force
            && !self.revision.is_empty()
            && google_sig == self.google_signature
            && official_sig == self.official_signature
        {
            return;
        }
        self.google_signature = google_sig;
        self.official_signature = official_sig;
        let mut entries = BTreeMap::new();
        if let Ok(catalog) = crate::compaction::bundled_catalog() {
            merge_metadata(&mut entries, catalog);
        }
        if google_sig.is_some_and(|(size, _)| size <= 4 * 1024 * 1024) {
            if let Some(mut catalog) = fs::read(google_path).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) {
                if let Some(models) = catalog.get_mut("models").and_then(Value::as_array_mut) {
                    for entry in models {
                        crate::google::normalize_catalog_entry(entry);
                    }
                }
                merge_metadata(&mut entries, catalog);
            }
        }
        if official_sig.is_some_and(|(size, _)| size <= 4 * 1024 * 1024) {
            if let Some(catalog) = fs::read(official_path).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) {
                merge_metadata(&mut entries, catalog);
            }
        }
        self.local.merge(&mut entries);
        let metadata: Vec<_> = entries.into_values().collect();
        let normalized: Vec<_> = metadata.iter().map(|model| {
            normalized_model(model["slug"].as_str().unwrap_or_default(), Some(model), None)
        }).collect();
        self.revision = format!("{:x}", Sha256::digest(serde_json::to_vec(&normalized).expect("JSON model metadata")));
        self.metadata = metadata.into();
    }
}

pub(crate) async fn replace_metadata(state: &Arc<AppState>, payload: Value) -> Result<Value> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        if payload.as_object().is_none_or(|fields| fields.len() != 1) {
            bail!("请提供模型能力 JSON 或指定恢复默认");
        }
        let local = match (payload.get("json"), payload.get("reset")) {
            (Some(Value::String(text)), None) => {
                let local = LocalCapabilities::parse(text.as_bytes())?;
                if local.models.is_empty() { bail!("模型能力必须包含非空 models 列表；清空请使用恢复默认"); }
                local
            }
            (None, Some(Value::Bool(true))) => LocalCapabilities::default(),
            _ => bail!("请提供模型能力 JSON 或指定恢复默认"),
        };
        let count = local.models.len();
        // Serialize writes with catalog readers, including if an IPC caller disconnects.
        let mut cache = state.model_metadata.blocking_write();
        local.save(&state.state_dir.join(LOCAL_CAPABILITIES)).context("无法保存本地模型能力，未更改快照")?;
        cache.local = local;
        cache.refresh_from_disk(&state.state_dir, true);
        Ok(json!({"count":count,"revision":cache.revision}))
    }).await.context("模型能力更新失败")?
}

async fn metadata(state: &Arc<AppState>) -> Arc<[Value]> {
    let mut cache = state.model_metadata.write().await;
    cache.refresh(&state.state_dir);
    cache.metadata.clone()
}

pub(crate) async fn info(state: &Arc<AppState>) -> Value {
    let _sync = state.routing_sync.lock().await;
    let mut names = BTreeSet::new();
    let rules = state.model_compaction.read().await;
    names.extend(state.sources.read().await.iter().flat_map(|runtime| runtime.source.models.iter().cloned()));
    names.extend(state.model_policies.read().await.iter().map(|policy| policy.model.clone()));
    names.extend(rules.iter().filter(|rule| rule.context_window.is_some() || rule.auto_compact_token_limit.is_some()).map(|rule| rule.model.clone()));
    let mut cache = state.model_metadata.write().await;
    cache.refresh(&state.state_dir);
    let metadata = &cache.metadata;
    names.extend(metadata.iter().filter_map(|model| model["slug"].as_str().map(str::to_owned)));
    json!({"models": names.into_iter().map(|id| {
        let mut model = normalized_model(&id, metadata.iter().find(|model| model["slug"] == id), rules.iter().find(|rule| rule.model == id));
        if cache.local.models.binary_search_by(|entry| entry.slug.cmp(&id)).is_ok() {
            model["local_metadata"] = Value::Bool(true);
        }
        model
    }).collect::<Vec<_>>()})
}

fn normalized_model(id: &str, metadata: Option<&Value>, rule: Option<&ModelCompactionRule>) -> Value {
    let mut model = json!({"id":id,"name":id,"object":"model","created":0,"owned_by":"codexpress","auto_compact_token_limit":null});
    if let Some(metadata) = metadata {
        for (target, source) in [("context_window","context_window"),("max_context_window","max_context_window"),
            ("auto_compact_token_limit","auto_compact_token_limit"),("max_output_tokens","max_output_tokens"),
            ("name","display_name"),("kind","kind"),("thinking","thinking"),("cost","cost"),("pricing","pricing"),
            ("supported_reasoning_levels","supported_reasoning_levels"),("experimental_supported_tools","experimental_supported_tools")] {
            if let Some(value) = metadata.get(source) { model[target] = value.clone(); }
        }
        if let Some(input) = metadata["input_modalities"].as_array() {
            model["input"] = Value::Array(input.clone());
        }
        if let Some(levels) = metadata["supported_reasoning_levels"].as_array() {
            let efforts: Vec<_> = levels.iter().filter_map(|level| level.as_str().or_else(|| level["effort"].as_str())).collect();
            model["reasoning"] = json!(!efforts.is_empty());
            if !efforts.is_empty() && model["thinking"]["mode"].as_str().is_none() {
                model["thinking"] = json!({"mode":"effort","efforts":efforts});
            }
        } else if crate::google::is_non_thinking_model(id) {
            model["reasoning"] = json!(false);
            if let Some(obj) = model.as_object_mut() {
                obj.remove("thinking");
            }
        }
    }
    if model.get("cost").is_none_or(Value::is_null) {
        if let Some(cost) = crate::pricing::model_cost(id) { model["cost"] = cost; }
    }
    crate::compaction::apply_budget(&mut model, rule);
    if model.get("auto_compact_token_limit").is_none() { model["auto_compact_token_limit"] = Value::Null; }
    model
}

fn apply_user_budget(model: &mut Value, rule: Option<&UserModelRule>) {
    let Some(rule) = rule else { return };
    if rule.context_window.is_none() && rule.auto_compact_token_limit.is_none() {
        return;
    }
    let server_max = model["max_context_window"]
        .as_i64()
        .or_else(|| model["context_window"].as_i64());
    let effective_window = match (rule.context_window, server_max) {
        (Some(user_window), Some(server_window)) => Some(user_window.min(server_window)),
        (user_window, server_window) => user_window.or(server_window),
    };
    if let Some(window) = effective_window.filter(|_| rule.context_window.is_some()) {
        model["context_window"] = json!(window);
        model["max_context_window"] = json!(window);
    }
    if let Some(user_compact) = rule.auto_compact_token_limit {
        let clamped = effective_window.map_or(user_compact, |w| user_compact.min(w));
        model["auto_compact_token_limit"] = json!(clamped);
    } else if let (Some(existing_compact), Some(window)) = (
        model["auto_compact_token_limit"].as_i64(),
        effective_window,
    ) {
        if existing_compact > window {
            model["auto_compact_token_limit"] = json!(window);
        }
    }
}

pub(crate) struct Catalog {
    names: BTreeSet<String>,
    metadata: Arc<[Value]>,
    rules: Arc<[ModelCompactionRule]>,
    user_rules: Vec<UserModelRule>,
    remote_compaction: BTreeSet<String>,
}

struct CatalogSource {
    id: String,
    kind: String,
    models: Vec<String>,
    unrestricted_models: bool,
}

struct CatalogCandidates {
    sources: Vec<CatalogSource>,
    policies: Arc<[model_policy::ModelPolicy]>,
    rules: Arc<[ModelCompactionRule]>,
    metadata: Arc<[Value]>,
    client_source_ids: Arc<model_policy::ClientSourceIds>,
    discovery_failed: bool,
}

impl CatalogSource {
    fn serves(&self, policies: &[model_policy::ModelPolicy], model: &str) -> bool {
        model_policy::source_allowed(policies, model, &self.id)
            && (self.unrestricted_models || self.models.iter().any(|id| id == model))
    }
}

impl CatalogCandidates {
    fn names_for(&self, client: ClientKind) -> BTreeSet<&str> {
        let sources = || self.sources.iter().filter(|source| self.client_source_ids.allows(client, &source.id));
        let mut names = BTreeSet::new();
        for source in sources() {
            names.extend(source.models.iter().map(String::as_str));
            if source.kind == "official" && source.unrestricted_models {
                names.extend(self.metadata.iter().filter_map(|entry| entry["slug"].as_str()));
            }
        }
        names.extend(self.policies.iter().map(|policy| policy.model.as_str()));
        names.extend(self.rules.iter().filter(|rule| rule.context_window.is_some() || rule.auto_compact_token_limit.is_some()).map(|rule| rule.model.as_str()));
        names.retain(|&model| model != crate::images::MODEL
            && model_policy::client_allowed(&self.policies, model, client)
            && sources().any(|source| source.serves(&self.policies, model)));
        names
    }
}

async fn collect_catalog_candidates(state: &Arc<AppState>, clients: &[ClientKind]) -> CatalogCandidates {
    let (mut sources, policies, rules, client_source_ids) = {
        let _sync = state.routing_sync.lock().await;
        let settings = state.settings.read().await;
        let sources: Vec<CatalogSource> = state.sources.read().await.iter().filter(|runtime| {
            runtime.source.enabled
                && clients.iter().any(|&client| settings.client_source_ids.allows(client, &runtime.source.id))
                && (settings.mode != "fixed" || settings.fixed_source_id.as_ref() == Some(&runtime.source.id))
        }).map(|runtime| CatalogSource {
            id: runtime.source.id.clone(), kind: runtime.source.kind.clone(), models: runtime.source.models.clone(),
            unrestricted_models: runtime.source.models.is_empty(),
        }).collect();
        (sources, state.model_policies.read().await.clone(), state.model_compaction.read().await.clone(), settings.client_source_ids.clone())
    };
    let metadata = metadata(state).await;
    // Reuse the existing on-demand discovery for uncached API sources. Its result
    // belongs to this snapshot, not to the user's saved capability inventory.
    let requests: Vec<_> = sources.iter().enumerate().filter(|(_, source)| {
        source.models.is_empty() && (source.kind != "official" || metadata.is_empty())
    }).map(|(index, source)| (index, source.id.clone())).collect();
    let mut requested = requests.len();
    let mut discovery_succeeded = false;
    let mut queries = futures_util::stream::iter(requests).map(|(index, id)| async move {
        let guard = state.routing_sync.lock().await;
        let allowed = {
            let settings = state.settings.read().await;
            clients.iter().any(|&client| settings.client_source_ids.allows(client, &id))
                && (settings.mode != "fixed" || settings.fixed_source_id.as_deref() == Some(id.as_str()))
        };
        if !allowed { return (index, None); }
        (index, Some(start_submission(guard, crate::discovery::list(state, json!({"source_id":id}))).await))
    }).buffer_unordered(4);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while let Ok(Some((index, result))) = tokio::time::timeout_at(deadline, queries.next()).await {
        match result {
            Some(Ok(mut result)) => {
                discovery_succeeded = true;
                if let Some(models) = result["models"].as_array_mut() {
                    sources[index].models.extend(models.drain(..).filter_map(|value| match value {
                        Value::String(id) => Some(id), _ => None,
                    }));
                }
            }
            None => requested -= 1, // No longer eligible, not an upstream failure.
            Some(Err(_)) => (),
        }
    }
    drop(queries);
    CatalogCandidates {
        sources, policies, rules, metadata, client_source_ids,
        discovery_failed: requested != 0 && !discovery_succeeded,
    }
}

pub(crate) async fn load_for_user(
    state: &Arc<AppState>,
    client: ClientKind,
    user_id: Option<&str>,
) -> anyhow::Result<Catalog> {
    let candidates = collect_catalog_candidates(state, &[client]).await;
    let mut names: BTreeSet<String> = candidates.names_for(client).into_iter().map(str::to_owned).collect();
    let CatalogCandidates { sources, policies, rules, metadata, discovery_failed, .. } = candidates;
    if names.is_empty() && discovery_failed {
        anyhow::bail!("无法获取来源模型列表，请先在来源页刷新或手动填写");
    }
    let user_rules = user_id.map(|uid| state.users.model_rules(uid)).transpose()?.unwrap_or_default();
    names.retain(|model| user_rules.iter().find(|rule| rule.model == *model)
        .is_none_or(|rule| rule.allows_client(client)));
    let remote_compaction = names.iter().filter(|model| {
        sources.iter().any(|source| source.kind != "google" && source.serves(&policies, model))
    }).cloned().collect();
    Ok(Catalog { names, metadata, rules, user_rules, remote_compaction })
}

/// Projects server-enabled models and the selected user's overrides for a trusted remote host.
pub async fn enabled_models_for_user(
    state: &Arc<AppState>,
    user_id: Option<&str>,
) -> anyhow::Result<Vec<Value>> {
    let non_image_clients = [ClientKind::Codex, ClientKind::Omp, ClientKind::Chatbot];
    let candidates = collect_catalog_candidates(state, &non_image_clients).await;
    let user_rules = user_id.map(|uid| state.users.model_rules(uid)).transpose()?.unwrap_or_default();
    let mut names = BTreeMap::<&str, Vec<ClientKind>>::new();
    for client in non_image_clients {
        for model in candidates.names_for(client) {
            names.entry(model).or_default().push(client);
        }
    }
    let mut output = Vec::new();

    for (id, allowed_clients) in names {
        output.push(project_user_model_entry(
            id,
            candidates.metadata.iter().find(|entry| entry["slug"] == id),
            candidates.rules.iter().find(|rule| rule.model == id),
            user_rules.iter().find(|rule| rule.model == id),
            &allowed_clients,
        ));
    }

    let mut image_clients = Vec::new();
    if crate::images::discoverable_for(state, ClientKind::Omp).await {
        image_clients.push(ClientKind::Omp);
    }
    if crate::images::discoverable_for(state, ClientKind::Images).await {
        image_clients.push(ClientKind::Images);
    }
    if !image_clients.is_empty() {
        let mut entry = project_user_model_entry(
            crate::images::MODEL,
            None,
            None,
            user_rules.iter().find(|rule| rule.model == crate::images::MODEL),
            &image_clients,
        );
        entry["name"] = json!("GPT Image 2");
        entry["kind"] = json!("image");
        entry["input"] = json!(["text", "image"]);
        entry["server_max_context_window"] = Value::Null;
        entry["server_default_auto_compact_token_limit"] = Value::Null;
        entry["effective_context_window"] = Value::Null;
        entry["effective_auto_compact_token_limit"] = Value::Null;
        output.push(entry);
    }

    if output.is_empty() && candidates.discovery_failed {
        anyhow::bail!("无法获取来源模型列表，请先在来源页刷新或手动填写");
    }
    Ok(output)
}

fn project_user_model_entry(
    id: &str,
    metadata: Option<&Value>,
    server_rule: Option<&ModelCompactionRule>,
    user_rule: Option<&UserModelRule>,
    allowed_clients: &[ClientKind],
) -> Value {
    let base = normalized_model(id, metadata, server_rule);
    let server_max = base["max_context_window"]
        .as_i64()
        .or_else(|| base["context_window"].as_i64());
    let server_compact = base["auto_compact_token_limit"].as_i64();

    let mut effective = base.clone();
    apply_user_budget(&mut effective, user_rule);
    let effective_window = effective["max_context_window"]
        .as_i64()
        .or_else(|| effective["context_window"].as_i64());
    let effective_compact = effective["auto_compact_token_limit"].as_i64();

    let user_enabled = user_rule.is_none_or(|r| r.enabled);
    let user_clients: Vec<ClientKind> = match user_rule.and_then(|r| r.clients.as_ref()) {
        Some(custom) => allowed_clients
            .iter()
            .copied()
            .filter(|client| custom.contains(client))
            .collect(),
        None => allowed_clients.to_vec(),
    };

    json!({
        "id": id,
        "name": base.get("name").cloned().unwrap_or_else(|| json!(id)),
        "kind": base.get("kind").cloned().unwrap_or(Value::Null),
        "input": base.get("input").cloned().unwrap_or(Value::Null),
        "max_output_tokens": base.get("max_output_tokens").cloned().unwrap_or(Value::Null),
        "reasoning": base.get("reasoning").cloned().unwrap_or(Value::Null),
        "supported_reasoning_levels": base.get("supported_reasoning_levels").cloned().unwrap_or(Value::Null),
        "cost": base.get("cost").cloned().unwrap_or(Value::Null),
        "allowed_clients": allowed_clients,
        "server_max_context_window": server_max,
        "server_default_auto_compact_token_limit": server_compact,
        "user_enabled": user_enabled,
        "user_clients": user_clients,
        "user_clients_inherited": user_rule.is_none_or(|rule| rule.clients.is_none()),
        "user_context_window": user_rule.and_then(|r| r.context_window),
        "user_auto_compact_token_limit": user_rule.and_then(|r| r.auto_compact_token_limit),
        "effective_context_window": effective_window,
        "effective_auto_compact_token_limit": effective_compact,
    })
}

impl Catalog {
    pub(crate) fn codex(self) -> anyhow::Result<Value> {
        if self.names.is_empty() { return Ok(json!({"models":[]})); }
        let mut metadata = self.metadata.to_vec();
        for name in &self.names {
            if !metadata.iter().any(|entry| entry["slug"] == *name) {
                metadata.push(crate::compaction::metadata_for_model(&metadata, name));
            }
        }
        metadata.retain(|entry| entry["slug"].as_str().is_some_and(|id| self.names.contains(id)));
        let rules: Vec<_> = self.rules.iter().filter(|rule| self.names.contains(&rule.model)).cloned().collect();
        let mut doc = crate::compaction::catalog_from_value(json!({"models":metadata}), &toml_edit::DocumentMut::new(), &rules)?;
        if let Some(entries) = doc["models"].as_array_mut() {
            for entry in entries {
                let rule = self.user_rules.iter().find(|rule| entry["slug"] == rule.model);
                apply_user_budget(entry, rule);
            }
        }
        Ok(doc)
    }
    pub(crate) fn models(self) -> Vec<Value> {
        let remote_compaction = self.remote_compaction;
        let metadata = self.metadata;
        let rules = self.rules;
        let user_rules = self.user_rules;
        self.names.into_iter().map(|id| {
            let mut model = normalized_model(&id, metadata.iter().find(|model| model["slug"] == id), rules.iter().find(|rule| rule.model == id));
            apply_user_budget(&mut model, user_rules.iter().find(|rule| rule.model == id));
            if !remote_compaction.contains(&id) {
                model["remote_compaction"] = Value::Bool(false);
            }
            model
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::SourceRuntime, omp_ingress::budgets_revision};

    #[tokio::test]
    async fn local_capabilities_publish_live_and_failed_replacement_keeps_the_snapshot() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let catalogs = dir.path().join("model-catalogs");
        fs::create_dir(&catalogs).unwrap();
        fs::write(catalogs.join("official-latest.json"), br#"{"models":[{"slug":"gpt-6.2-sol","display_name":"Official fixture","context_window":280000,"max_context_window":300000}]}"#).unwrap();
        let state = AppState::new(dir.path().to_owned(), 0, "fixture".into()).unwrap();
        let source = serde_json::from_value(json!({
            "id":"fixture","name":"Fixture","kind":"api","base_url":"http://127.0.0.1:1","enabled":true,
            "priority":1,"proxy":{"mode":"direct"},"models":["gpt-6.2-sol"],"secret":{"api_key":"fixture"}
        })).unwrap();
        state.sources.write().await.push(SourceRuntime::new(source));
        *state.model_compaction.write().await = Arc::from([ModelCompactionRule {
            model: "gpt-6.2-sol".into(), context_window: Some(700000), auto_compact_token_limit: Some(580000),
        }]);
        let baseline = budgets_revision(&state).await;
        let imported = replace_metadata(&state, json!({"json":r#"{"models":[{"slug":"gpt-6.2-sol","max_context_window":600000,"auto_compact_token_limit":400000}]}"#})).await.unwrap();
        let updated = budgets_revision(&state).await;
        assert_ne!(updated, baseline);
        assert_eq!(imported["count"], 1);

        let info_snapshot = info(&state).await;
        let info_model = info_snapshot["models"].as_array().unwrap().iter().find(|model| model["id"] == "gpt-6.2-sol").unwrap();
        assert_eq!(info_model["name"], "Official fixture");
        assert_eq!(info_model["local_metadata"], true);
        assert_eq!(info_model["default_max_context_window"], 600000);
        assert_eq!(info_model["default_auto_compact_token_limit"], 400000);
        let omp_models = load_for_user(&state, ClientKind::Omp, None).await.unwrap().models();
        assert_eq!(omp_models[0]["context_window"], 600000);
        assert_eq!(omp_models[0]["auto_compact_token_limit"], 540000);

        let invalid = json!({"json":r#"{"models":[{"slug":"gpt-6.2-sol","max_context_window":500000},{"slug":"invalid","max_context_window":20,"auto_compact_token_limit":19}]}"#});
        assert!(replace_metadata(&state, invalid).await.is_err());
        assert_eq!(budgets_revision(&state).await, updated);
        assert_eq!(info(&state).await, info_snapshot);
        assert_eq!(MetadataCache::open(dir.path()).revision, imported["revision"].as_str().unwrap());

        replace_metadata(&state, json!({"reset":true})).await.unwrap();
        assert_eq!(budgets_revision(&state).await, baseline);
        assert_eq!(load_for_user(&state, ClientKind::Omp, None).await.unwrap().models()[0]["context_window"], 300000);
    }

    #[tokio::test]
    async fn user_model_rules_filter_and_clamp_budgets_per_user() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let state = AppState::new(dir.path().to_owned(), 0, "fixture".into()).unwrap();
        let source = serde_json::from_value(json!({
            "id":"fixture","name":"Secret Upstream","kind":"api","base_url":"http://127.0.0.1:1","enabled":true,
            "priority":1,"proxy":{"mode":"direct"},"models":["gpt-6.1-sol","gpt-6.2-sol"],"secret":{"api_key":"fixture"}
        })).unwrap();
        state.sources.write().await.push(crate::model::SourceRuntime::new(source));
        *state.model_policies.write().await = Arc::from([
            crate::model_policy::ModelPolicy {
                model: "gpt-6.1-sol".into(),
                source_ids: None,
                clients: vec![ClientKind::Codex, ClientKind::Omp],
            },
            crate::model_policy::ModelPolicy {
                model: "gpt-6.2-sol".into(),
                source_ids: None,
                clients: vec![ClientKind::Omp],
            },
        ]);
        *state.model_compaction.write().await = Arc::from([ModelCompactionRule {
            model: "gpt-6.1-sol".into(),
            context_window: Some(200_000),
            auto_compact_token_limit: Some(150_000),
        }]);
        state.users.sync(crate::users::UserSyncConfig {
            timezone_offset_minutes: 480,
            users: vec![
                crate::users::UserRecord {
                    id: "u1".into(),
                    name: "Alice".into(),
                    enabled: true,
                    expires_at: None,
                    limits: Default::default(),
                    model_rules: vec![
                        UserModelRule {
                            model: "gpt-6.1-sol".into(),
                            enabled: true,
                            clients: None,
                            context_window: Some(180_000),
                            auto_compact_token_limit: Some(175_000),
                        },
                        UserModelRule {
                            model: "gpt-6.2-sol".into(),
                            enabled: false,
                            clients: None,
                            context_window: None,
                            auto_compact_token_limit: None,
                        },
                    ],
                },
                crate::users::UserRecord {
                    id: "u2".into(),
                    name: "Bob".into(),
                    enabled: true,
                    expires_at: None,
                    limits: Default::default(),
                    model_rules: Vec::new(),
                },
            ],
            peer_users: Default::default(),
        }).unwrap();

        let u1_models = load_for_user(&state, ClientKind::Omp, Some("u1")).await.unwrap().models();
        assert_eq!(u1_models.len(), 1);
        assert_eq!(u1_models[0]["id"], "gpt-6.1-sol");
        assert_eq!(u1_models[0]["context_window"], 180_000);
        assert_eq!(u1_models[0]["auto_compact_token_limit"], 175_000);

        let u1_codex = load_for_user(&state, ClientKind::Codex, Some("u1")).await.unwrap().codex().unwrap();
        let u1_entry = u1_codex["models"].as_array().unwrap().iter().find(|m| m["slug"] == "gpt-6.1-sol").unwrap();
        assert_eq!(u1_entry["context_window"], 180_000);
        assert_eq!(u1_entry["max_context_window"], 180_000);
        assert_eq!(u1_entry["auto_compact_token_limit"], 175_000);

        // Bob is unaffected and sees both models with server defaults.
        let u2_models = load_for_user(&state, ClientKind::Omp, Some("u2")).await.unwrap().models();
        assert_eq!(u2_models.len(), 2);

        // Enabled list for u1 never leaks Secret Upstream name and exposes server_max vs user_effective.
        let listed = enabled_models_for_user(&state, Some("u1")).await.unwrap();
        assert!(!serde_json::to_string(&listed).unwrap().contains("Secret Upstream"));
        let entry = listed.iter().find(|m| m["id"] == "gpt-6.1-sol").unwrap();
        assert_eq!(entry["server_max_context_window"], 200_000);
        assert_eq!(entry["effective_context_window"], 180_000);
        assert_eq!(entry["effective_auto_compact_token_limit"], 175_000);

        // Enforcement check rejects disabled model for u1 but allows for u2.
        assert!(check_client_for_user(&state, "gpt-6.2-sol", ClientKind::Omp, Some("u1")).await.is_some());
        assert!(check_client_for_user(&state, "gpt-6.2-sol", ClientKind::Omp, Some("u2")).await.is_none());
    }

    #[tokio::test]
    async fn discovery_only_probes_eligible_sources_and_projects_each_client_separately() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let state = AppState::new(dir.path().into(), 0, "fixture".into()).unwrap();
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = calls.clone();
        let upstream = axum::Router::new().route("/{source}/models", axum::routing::get(
            move |axum::extract::Path(source): axum::extract::Path<String>| {
                observed.lock().unwrap().push(source.clone());
                async move { Json(json!([format!("{source}-model")])) }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let sources: Vec<_> = ["a", "b", "unlisted"].into_iter().map(|id| json!({
            "id":id,"name":id,"kind":"api","base_url":format!("http://{addr}/{id}"),
            "enabled":true,"priority":1,"proxy":{"mode":"direct"},"secret":{"api_key":"fixture"}
        })).collect();
        let mut config = json!({"sources":sources});
        crate::management::dispatch(&state, "sync", config.clone()).await.unwrap();
        let revision = budgets_revision(&state).await;
        config["client_source_ids"] = json!({"codex":["a"], "omp":["b"], "chatbot":[]});
        crate::management::dispatch(&state, "sync", config).await.unwrap();
        assert_ne!(budgets_revision(&state).await, revision);
        let catalog = load_for_user(&state, ClientKind::Omp, None).await.unwrap().models();
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0]["id"], "b-model");
        assert_eq!(*calls.lock().unwrap(), ["b"]);
        calls.lock().unwrap().clear();
        let entries = enabled_models_for_user(&state, None).await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["id"], "a-model");
        assert_eq!(entries[0]["allowed_clients"], json!(["codex"]));
        assert_eq!(entries[1]["id"], "b-model");
        assert_eq!(entries[1]["allowed_clients"], json!(["omp"]));
        let mut calls = calls.lock().unwrap();
        calls.sort();
        assert_eq!(*calls, ["a", "b"]);
        task.abort();
    }
}
