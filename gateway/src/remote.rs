//! Shared local/SSH inference ingress; management stays on the private Unix socket.
pub use crate::model_catalog::enabled_models_for_user;
use crate::{config::secure_write, model::AppState};
use anyhow::{bail, Context, Result};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::get,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashSet},
    future::Future,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex},
};
use toml_edit::{value, DocumentMut, Item, Table};

pub const CATALOG_FILE: &str = ".codexpress-model-catalog.json";
#[derive(Deserialize)]
pub struct RemotePreview {
    id: String,
    name: String,
    host: String,
    config: String,
    #[serde(default)]
    aliases: bool,
    #[serde(default)]
    codex_home: Option<String>,
    #[serde(default)]
    model_compaction: Vec<crate::compaction::ModelCompactionRule>,
    #[serde(default)]
    compaction_base: Option<String>,
    #[serde(default)]
    catalog: Option<Value>,
    #[serde(skip)]
    pub(crate) excluded_models: std::collections::HashSet<String>,
}

pub fn compaction_source(config: &str) -> Result<Value> {
    let doc = config
        .parse::<DocumentMut>()
        .map_err(|_| anyhow::anyhow!("远端配置不是有效 TOML"))?;
    let path = doc
        .get("model_catalog_json")
        .map(|item| {
            item.as_str()
                .context("远端 model_catalog_json 须为路径字符串")
        })
        .transpose()?;
    Ok(json!({"catalog_path":path}))
}

fn prepare_compaction(
    after: &str,
    preview: &RemotePreview,
) -> Result<(String, Value, &'static str)> {
    crate::compaction::validate(&preview.model_compaction)?;
    let has_rules = preview.model_compaction.iter().any(|rule| rule.context_window.is_some() || rule.auto_compact_token_limit.is_some());
    if !has_rules && preview.compaction_base.is_none() {
        return Ok((after.into(), Value::Null, "keep"));
    }
    let base = preview
        .compaction_base
        .as_ref()
        .unwrap_or(&preview.config)
        .parse::<DocumentMut>()
        .map_err(|_| anyhow::anyhow!("远端原模型设置不是有效 TOML"))?;
    let mut doc = after.parse::<DocumentMut>()?;
    if !has_rules {
        for key in crate::compaction::MANAGED_KEYS {
            match base.get(key) {
                Some(item) => doc[key] = item.clone(),
                None => {
                    doc.remove(key);
                }
            }
        }
        return Ok((doc.to_string(), Value::Null, "restore"));
    }
    let home = preview.codex_home.as_ref().context("缺少远端 Codex 目录")?;
    let path = Path::new(home);
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        bail!("远端 Codex 目录须为绝对路径");
    }
    let source = match &preview.catalog {
        Some(catalog) => catalog.clone(),
        None => crate::compaction::bundled_catalog()?,
    };
    let mut catalog = crate::compaction::catalog_from_value(source, &base, &preview.model_compaction)?;
    crate::model_policy::filter_codex_catalog(&mut catalog, &preview.excluded_models);
    let exported = serde_json::to_string_pretty(&catalog)?;
    if exported.len() > 4 * 1024 * 1024 {
        bail!("生成的远端模型目录超过 4 MiB，请减少模型规则");
    }
    doc["model_catalog_json"] = value(
        path.join(CATALOG_FILE)
            .to_str()
            .context("远端模型目录路径无效")?,
    );
    doc.remove("model_auto_compact_token_limit");
    doc.remove("model_context_window");
    Ok((doc.to_string(), json!(exported), "write"))
}

#[derive(Clone, Serialize, Deserialize)]
struct Peer {
    id: String,
    name: String,
    host: String,
    key: String,
    #[serde(default)]
    accepted_hosts: Vec<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    allowed_source_ids: Option<Arc<BTreeSet<String>>>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Settings {
    enabled: bool,
    port: u16,
    peers: Vec<Peer>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 17863,
            peers: vec![],
        }
    }
}
#[derive(Clone)]
pub struct RemoteIngress {
    pub peer_id: String,
}

#[derive(Clone, Copy)]
pub(crate) struct PublicDevice;

pub(crate) fn public_peer(extensions: &http::Extensions) -> Option<&str> {
    extensions.get::<PublicDevice>()?;
    extensions.get::<RemoteIngress>().map(|peer| peer.peer_id.as_str())
}

pub(crate) fn public_user(extensions: &http::Extensions) -> Option<&crate::users::UserIngress> {
    extensions.get::<PublicDevice>()?;
    extensions.get::<crate::users::UserIngress>()
}
type AllowedSourceIds = Option<Arc<BTreeSet<String>>>;

// Dispatch and retry futures run in the verified request's task. Read the
// current policy at selection and submission, not just at authentication.
struct SourceKey {
    state: Arc<AppState>,
    peer_id: String,
    cached: RefCell<Option<(u64, AllowedSourceIds)>>,
}

impl SourceKey {
    fn read<T>(&self, f: impl FnOnce(&AllowedSourceIds) -> T) -> T {
        let remote = &self.state.remote;
        let revision = remote.revision.load(Ordering::Acquire);
        let mut cache = self.cached.borrow_mut();
        if let Some((seen, ids)) = cache.as_ref() {
            if *seen == revision { return f(ids); }
        }
        // Never widen the scope on revocation or unreadable private state.
        let ids = remote.source_ids(&self.peer_id).unwrap_or_else(|_| Some(Default::default()));
        f(&cache.insert((revision, ids)).1)
    }
}

tokio::task_local! { static SOURCE_KEY: SourceKey; }

pub(crate) async fn with_source_key<F: Future>(state: Arc<AppState>, peer_id: String, future: F) -> F::Output {
    SOURCE_KEY.scope(SourceKey { state, peer_id, cached: RefCell::new(None) }, future).await
}

pub(crate) fn scoped_source_ids() -> AllowedSourceIds {
    SOURCE_KEY.try_with(|key| key.read(Clone::clone)).ok().flatten()
}

pub(crate) fn source_allowed(id: &str) -> bool {
    SOURCE_KEY.try_with(|key| key.read(|ids| ids.as_ref().is_none_or(|ids| ids.contains(id)))).unwrap_or(true)
}

#[cfg(test)]
pub(crate) fn prepare_test_key(state: &AppState, id: &str) {
    state.remote.prepare(serde_json::from_value(json!({"id":id,"name":id,"host":"localhost","config":""})).unwrap()).unwrap();
}

pub struct RemoteAccess {
    settings: Mutex<Settings>,
    revision: AtomicU64,
    path: PathBuf,
}
impl RemoteAccess {
    pub fn open(directory: &Path, port: u16) -> Result<Self> {
        let path = directory.join("remote-access.json");
        let mut settings: Settings = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() && meta.len() <= 1024 * 1024 => {
                serde_json::from_slice(&std::fs::read(&path)?).context("远端接入设置损坏")?
            }
            Ok(_) => bail!("远端接入设置文件无效"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(_) => bail!("无法读取远端接入设置"),
        };
        for peer in &mut settings.peers {
            peer.port.get_or_insert(settings.port);
        }
        settings.enabled = true;
        settings.port = port;
        Ok(Self {
            revision: AtomicU64::new(0),
            settings: Mutex::new(settings),
            path,
        })
    }
    pub fn peer(&self, headers: &HeaderMap) -> Option<String> {
        let token = headers
            .get("authorization")?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        let mut hosts = headers.get_all("host").iter();
        let host = hosts.next()?.to_str().ok()?;
        if hosts.next().is_some() || headers.contains_key("origin") {
            return None;
        }
        let settings = self.settings.lock().ok()?;
        if !settings.enabled {
            return None;
        }
        settings
            .peers
            .iter()
            .find(|p| {
                p.key == token
                    && std::iter::once(&p.host)
                        .chain(&p.accepted_hosts)
                        .any(|name| authority(name, settings.port).eq_ignore_ascii_case(host))
            })
            .map(|p| p.id.clone())
    }
    fn persist(&self, current: &mut Settings, next: Settings) -> Result<()> {
        let bytes = serde_json::to_vec(&next)?;
        if bytes.len() > 1024 * 1024 { bail!("远端接入设置超过大小限制"); }
        secure_write(&self.path, &bytes)?;
        *current = next;
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub fn source_ids(&self, id: &str) -> Result<Option<Arc<BTreeSet<String>>>> {
        let current = self.settings.lock().map_err(|_| anyhow::anyhow!("远端入口忙碌"))?;
        let peer = current.peers.iter().find(|p| p.id == id).context("API Key 不存在")?;
        Ok(peer.allowed_source_ids.clone())
    }

    pub fn set_source_ids(&self, id: &str, ids: Option<BTreeSet<String>>) -> Result<()> {
        if ids.as_ref().is_some_and(|ids| ids.len() > 200 || ids.iter().any(|s| s.is_empty() || s.len() > 256)) {
            bail!("允许的来源无效");
        }
        let mut current = self.settings.lock().map_err(|_| anyhow::anyhow!("远端入口忙碌"))?;
        let index = current.peers.iter().position(|p| p.id == id).context("API Key 不存在")?;
        if current.peers[index].allowed_source_ids.as_deref() == ids.as_ref() { return Ok(()); }
        let mut next = current.clone();
        next.peers[index].allowed_source_ids = ids.map(Arc::new);
        self.persist(&mut current, next)?;
        Ok(())
    }

    pub(crate) fn retain_sources(&self, ids: &HashSet<String>) -> Result<()> {
        let mut current = self.settings.lock().map_err(|_| anyhow::anyhow!("远端入口忙碌"))?;
        if !current.peers.iter().filter_map(|p| p.allowed_source_ids.as_ref()).any(|set| set.iter().any(|id| !ids.contains(id))) { return Ok(()); }
        let mut next = current.clone();
        for allowed in next.peers.iter_mut().filter_map(|p| p.allowed_source_ids.as_mut()) {
            if allowed.iter().any(|id| !ids.contains(id)) { Arc::make_mut(allowed).retain(|id| ids.contains(id)); }
        }
        self.persist(&mut current, next)
    }

    pub(crate) fn uses_key(&self, key: &str) -> Result<bool> {
        Ok(self
            .settings
            .lock()
            .map_err(|_| anyhow::anyhow!("远端接入忙碌"))?
            .peers
            .iter()
            .any(|p| p.key == key))
    }
    pub async fn status(&self) -> Result<Value> {
        let settings = self
            .settings
            .lock()
            .map_err(|_| anyhow::anyhow!("远端入口忙碌"))?;
        Ok(
            json!({"enabled":true,"running":true,"shared":true,"port":settings.port,"previous_port":settings.peers.iter().find_map(|p|p.port.filter(|port|*port!=settings.port)),"peers":settings.peers.iter().map(|p|json!({"id":p.id,"name":p.name,"host":p.host,"port":p.port})).collect::<Vec<_>>()}),
        )
    }
    pub fn prepare(&self, preview: RemotePreview) -> Result<Value> {
        let RemotePreview {
            id,
            name,
            host,
            config,
            aliases: alias,
            ..
        } = &preview;
        if id.is_empty()
            || id.len() > 128
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || name.trim().is_empty()
            || name.len() > 256
        {
            bail!("远端机器标识或名称无效");
        }
        validate_host(host)?;
        let mut current = self
            .settings
            .lock()
            .map_err(|_| anyhow::anyhow!("远端入口忙碌"))?;
        let mut next = current.clone();
        let key = next
            .peers
            .iter()
            .find(|p| p.id == *id)
            .map(|p| p.key.clone())
            .unwrap_or_else(|| {
                format!(
                    "cxr-{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                )
            });
        let base_url = format!("http://{}/v1", authority(host, next.port));
        let (after, aliases) = render_config(config, &base_url, &key, *alias)?;
        let (after, catalog, catalog_action) = prepare_compaction(&after, &preview)?;
        let mut accepted_hosts = next
            .peers
            .iter()
            .find(|p| p.id == *id)
            .map(|p| {
                let mut names = p.accepted_hosts.clone();
                names.push(p.host.clone());
                names
            })
            .unwrap_or_default();
        accepted_hosts.retain(|name| name != host);
        accepted_hosts.sort();
        accepted_hosts.dedup();
        if accepted_hosts.len() > 16 {
            bail!("此机器累计地址过多，请撤销旧 Key 后重新配置");
        }
        let allowed_source_ids = next.peers.iter().find(|p| p.id == *id).and_then(|p| p.allowed_source_ids.clone());
        next.peers.retain(|p| p.id != *id);
        if next.peers.len() >= 100 {
            bail!("最多支持100台远端机器");
        }
        next.peers.push(Peer {
            id: id.clone(),
            name: name.clone(),
            host: host.clone(),
            key: key.clone(),
            accepted_hosts,
            allowed_source_ids,
            port: Some(next.port),
        });
        self.persist(&mut current, next)?;
        // Private IPC only. UI displays summary, never after/key/config.
        Ok(
            json!({"base_url":base_url,"key":key,"config":after,"catalog":catalog,"catalog_action":catalog_action,"model_limits":preview.model_compaction,"aliases":aliases,"provider":"codexpress","summary":format!("model_provider = codexpress\nbase_url = {base_url}\nAPI Key = 已设置（独立远端凭据）\n认证方式 = 来源池")}),
        )
    }
    pub async fn revoke(&self, id: &str) -> Result<Value> {
        {
            let mut current = self
                .settings
                .lock()
                .map_err(|_| anyhow::anyhow!("远端入口忙碌"))?;
            let mut next = current.clone();
            next.peers.retain(|p| p.id != id);
            self.persist(&mut current, next)?;
        }
        self.status().await
    }
}
pub fn validate_host(host: &str) -> Result<()> {
    if host.is_empty()
        || host.len() > 253
        || host
            .chars()
            .any(|c| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-' | ':'))
        || host.starts_with('-')
    {
        bail!("请填写远端可访问的本机 IP 或主机名，不含协议和端口");
    }
    let url =
        url::Url::parse(&format!("http://{}/", authority(host, 17864))).context("本机地址无效")?;
    if url.host_str().is_none() {
        bail!("本机地址无效");
    }
    Ok(())
}
fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

async fn gate(State(state): State<Arc<AppState>>, mut request: Request, next: Next) -> Response {
    if let Some(peer_id) = state.remote.peer(request.headers()) {
        request.extensions_mut().insert(RemoteIngress { peer_id: peer_id.clone() });
        return with_source_key(state, peer_id, next.run(request)).await;
    } else if !request
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|peer| peer.0.ip().is_loopback())
    {
        // A forged localhost Host or X-Forwarded-For must never make a remote
        // socket eligible to use the local gateway/legacy credentials.
        return (StatusCode::UNAUTHORIZED, "远端网关认证失败").into_response();
    }
    next.run(request).await
}
use axum::response::IntoResponse;
pub fn router(state: Arc<AppState>) -> axum::Router {
    crate::relay::router(state.clone())
        .route(
            "/v1/remote-check",
            get(|request: Request| async move {
                if request.extensions().get::<RemoteIngress>().is_none() {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({"service":"codexpress","mode":"pool","version":1})).into_response()
            }),
        )
        .layer(middleware::from_fn_with_state(state.clone(), crate::maintenance::http))
        .layer(middleware::from_fn_with_state(state, gate))
}

/// In-process inference only. A TLS front end must first check the public
/// authority and insert the device extension; there is no local-key fallback.
pub fn verified_device_router(state: Arc<AppState>) -> axum::Router {
    let adapters = crate::chatbot::device_router()
        .merge(crate::images::device_router())
        .with_state(state.clone());
    crate::relay::router(state.clone())
        .merge(adapters)
        .route("/v1/remote-check", get(|| async { Json(json!({"service":"codexpress","mode":"pool","version":1})) }))
        .layer(middleware::from_fn_with_state(state.clone(), crate::maintenance::http))
        .route_layer(middleware::from_fn_with_state(state, |State(state): State<Arc<AppState>>, mut request: Request, next: Next| async move {
            let peer_id = {
                let peer = request.extensions().get::<RemoteIngress>();
                if request.headers().get_all("authorization").iter().count() != 1
                    || peer.is_none_or(|p| state.remote.peer(request.headers()).as_ref() != Some(&p.peer_id))
                {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                peer.expect("checked peer").peer_id.clone()
            };
            request.extensions_mut().insert(PublicDevice);
            let resolved = state
                .users
                .resolve_peer(&peer_id)
                .or_else(|| request.extensions().get::<crate::users::UserIngress>().cloned());
            if let Some(user) = resolved {
                request.extensions_mut().insert(user.clone());
                let now = crate::model::now();
                if request.method() == axum::http::Method::POST {
                    let guard = match state.users.admit(&state.usage, &user.user_id, now) {
                        Ok(guard) => guard,
                        Err(rejection) => return rejection.into_response(),
                    };
                    let response = with_source_key(state, peer_id, next.run(request)).await;
                    return crate::users::attach_guard(response, guard);
                } else if let Err(rejection) = state.users.check_access(&user.user_id, now) {
                    return rejection.into_response();
                }
            }
            with_source_key(state, peer_id, next.run(request)).await
        }))
}

pub fn render_config(
    before: &str,
    base: &str,
    key: &str,
    aliases: bool,
) -> Result<(String, Vec<String>)> {
    if before.len() > 8 * 1024 * 1024 {
        bail!("远端配置过大");
    }
    let mut doc = before
        .parse::<DocumentMut>()
        .map_err(|_| anyhow::anyhow!("远端配置不是有效TOML，未修改"))?;
    // External profiles cannot be fetched implicitly; require an explicit root.
    if doc.get("profile").is_some() {
        bail!("远端已选择 profile，请先取消该档案或直接编辑档案后重试");
    }
    let mut provider = Table::new();
    provider["name"] = value("Codexpress");
    provider["base_url"] = value(base);
    provider["wire_api"] = value("responses");
    provider["experimental_bearer_token"] = value(key);
    provider["requires_openai_auth"] = value(false);
    provider["supports_websockets"] = value(false);
    let mut changed = vec![];
    if let Some(providers) = doc
        .get_mut("model_providers")
        .and_then(Item::as_table_like_mut)
    {
        if aliases {
            for (id, item) in providers.iter_mut() {
                if !["openai", "ollama", "lmstudio", "codexpress"].contains(&id.get()) {
                    *item = Item::Table(provider.clone());
                    changed.push(id.to_owned());
                }
            }
        }
    }
    doc["model_provider"] = value("codexpress");
    for name in ["openai_base_url", "chatgpt_base_url", "forced_login_method"] {
        doc.remove(name);
    }
    if doc.get("model_providers").is_none() {
        doc["model_providers"] = Item::Table(Table::new());
    }
    let table = doc
        .get_mut("model_providers")
        .and_then(Item::as_table_like_mut)
        .context("远端供应商配置格式无效")?;
    table.insert("codexpress", Item::Table(provider));
    Ok((doc.to_string(), changed))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_preserves_tools_limits_and_auth_is_explicit_without_touching_files() {
        let before="model='m'\nmodel_auto_compact_token_limit=180000\nforced_login_method='chatgpt'\n[mcp_servers.test]\ncommand='test'\n[model_providers.old]\nbase_url='https://old.example/v1'\n";
        let (rendered, aliases) = render_config(
            before,
            "http://192.168.1.4:17864/v1",
            "remote-fixture",
            true,
        )
        .unwrap();
        let doc = rendered.parse::<DocumentMut>().unwrap();
        assert_eq!(doc["model"].as_str(), Some("m"));
        assert_eq!(doc["mcp_servers"]["test"]["command"].as_str(), Some("test"));
        assert_eq!(
            doc["model_auto_compact_token_limit"].as_integer(),
            Some(180000)
        );
        assert!(doc.get("forced_login_method").is_none());
        assert_eq!(
            doc["model_providers"]["old"]["requires_openai_auth"].as_bool(),
            Some(false)
        );
        assert_eq!(aliases, vec!["old"]);
        assert!(render_config("profile='work'", "x", "x", false).is_err());
        assert!(validate_host("127.0.0.1; touch /tmp/x").is_err());
        assert!(validate_host("https://example.com").is_err());
        assert!(validate_host("192.168.1.4").is_ok());
    }

    #[tokio::test]
    async fn verified_device_router_filters_and_enforces_personal_model_rules() {
        use axum::body::Body;
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().to_owned(), 17863, "fixture-local".into()).unwrap();
        let model = "gpt-6.1-sol";
        let source = serde_json::from_value(json!({
            "id":"fixture","name":"Fixture","kind":"api","base_url":"http://127.0.0.1:1","enabled":true,
            "priority":1,"proxy":{"mode":"direct"},"models":[model],"secret":{"api_key":"fixture"}
        })).unwrap();
        state.sources.write().await.push(crate::model::SourceRuntime::new(source));

        let device = crate::management::dispatch(&state, "remote.preview",
            json!({"id":"peer-a","name":"Mac A","host":"gw.test","config":""}))
            .await.unwrap();
        let key = device["key"].as_str().unwrap();
        let app = verified_device_router(state.clone());
        let request = |path: &str, body: Option<Value>| {
            let mut request = axum::http::Request::builder()
                .uri(path)
                .method(if body.is_some() { "POST" } else { "GET" })
                .header("host", "gw.test:17863")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
                .unwrap();
            request.extensions_mut().insert(RemoteIngress { peer_id: "peer-a".into() });
            app.clone().oneshot(request)
        };
        async fn json_body(response: Response) -> Value {
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
        }

        let unbound_models = json_body(request("/omp/v1/models", None).await.unwrap()).await;
        let unbound_revision = json_body(request("/omp/v1/budgets/revision", None).await.unwrap()).await;
        let config = serde_json::from_value(json!({
            "users":[{"id":"alice","name":"Alice","enabled":true,"model_rules":[
                {"model":model,"enabled":false},
                {"model":crate::images::MODEL,"enabled":false}
            ]}],
            "peer_users":{"peer-a":"alice"}
        })).unwrap();
        state.users.sync(config).unwrap();

        assert_eq!(unbound_models["data"][0]["id"], model);
        for (path, field) in [("/v1/models", "models"), ("/omp/v1/models", "data"), ("/chat/v1/models", "data")] {
            let response = request(path, None).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(json_body(response).await[field], json!([]), "{path}");
        }
        for (path, payload) in [
            ("/v1/responses", Some(json!({"model":model,"input":"hello"}))),
            ("/omp/v1/responses/compact", Some(json!({"model":model,"input":[]}))),
            ("/chat/v1/chat/completions", Some(json!({"model":model,"messages":[{"role":"user","content":"hello"}]}))),
            ("/v1/images/generations", Some(json!({"model":crate::images::MODEL,"prompt":"fixture"}))),
            ("/omp/v1/capabilities?model=gpt-6.1-sol", None),
        ] {
            let response = request(path, payload).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(json_body(response).await["error"]["code"], "model_not_enabled_for_client", "{path}");
        }

        let personal_revision = json_body(request("/omp/v1/budgets/revision", None).await.unwrap()).await;
        assert_ne!(personal_revision, unbound_revision);
        state.users.sync(Default::default()).unwrap();
        assert_eq!(json_body(request("/omp/v1/budgets/revision", None).await.unwrap()).await, unbound_revision);
        assert_eq!(json_body(request("/omp/v1/models", None).await.unwrap()).await, unbound_models);
    }

    #[tokio::test]
    async fn verified_device_router_enforces_user_limits_and_records_usage() {
        use axum::routing::post;
        use http_body_util::BodyExt;
        use tokio::sync::Notify;
        use tower::ServiceExt;

        let hold = Arc::new(Notify::new());
        let hold_stream = hold.clone();
        let upstream = axum::Router::new().route(
            "/v1/responses",
            post(move |Json(body): Json<Value>| {
                let hold_stream = hold_stream.clone();
                async move {
                    if body["stream"] == true {
                        let hold_this = body["input"] == "hold";
                        let stream = async_stream::stream! {
                            yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                                b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n"
                            ));
                            if hold_this {
                                hold_stream.notified().await;
                                yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                                    b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n"
                                ));
                            } else {
                                yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                                    b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1000000,\"output_tokens\":0}}}\n\n"
                                ));
                            }
                        };
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from_stream(stream))
                            .unwrap();
                    }
                    Json(json!({
                        "id": "resp_1",
                        "object": "response",
                        "model": "gpt-6.1-sol",
                        "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "ok"}]}],
                        "usage": {"input_tokens": 1_000_000, "output_tokens": 0}
                    }))
                    .into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().to_owned(), 17863, "local-key".into()).unwrap();
        crate::management::dispatch(
            &state,
            "sync",
            json!({
                "sources": [{
                    "id": "src-1",
                    "name": "API 1",
                    "kind": "api",
                    "base_url": format!("http://{upstream_addr}/v1"),
                    "enabled": true,
                    "priority": 0,
                    "proxy": {"mode": "direct"},
                    "models": ["gpt-6.1-sol"],
                    "secret": {"api_key": "up-key"}
                }],
                "mode": "auto"
            }),
        )
        .await
        .unwrap();
        let dev_a = crate::management::dispatch(
            &state,
            "remote.preview",
            json!({"id":"peer-a","name":"Mac A","host":"gw.test","config":""}),
        )
        .await
        .unwrap();
        let dev_b = crate::management::dispatch(
            &state,
            "remote.preview",
            json!({"id":"peer-b","name":"Mac B","host":"gw.test","config":""}),
        )
        .await
        .unwrap();
        let key_a = dev_a["key"].as_str().unwrap().to_owned();
        let key_b = dev_b["key"].as_str().unwrap().to_owned();

        state
            .users
            .sync(crate::users::UserSyncConfig {
                timezone_offset_minutes: 480,
                users: vec![crate::users::UserRecord {
                    id: "user-alice".into(),
                    name: "Alice".into(),
                    enabled: true,
                    expires_at: None,
                    limits: crate::users::UserLimits {
                        max_concurrent_requests: Some(1),
                        daily_usd: Some(0.01),
                        ..Default::default()
                    },
                    model_rules: Vec::new(),
                }],
                peer_users: std::collections::HashMap::from([("peer-a".into(), "user-alice".into())]),
            })
            .unwrap();

        let make_req = |method: &str, uri: &str, peer_id: &str, key: &str, body: Option<Value>| {
            let mut req = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "gw.test:17863")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(match body {
                    Some(v) => axum::body::Body::from(v.to_string()),
                    None => axum::body::Body::empty(),
                })
                .unwrap();
            req.extensions_mut().insert(RemoteIngress { peer_id: peer_id.into() });
            req
        };

        // 1. SSE stream holds concurrency slot until body finishes/drops.
        let sse_resp = verified_device_router(state.clone())
            .oneshot(make_req(
                "POST",
                "/v1/responses",
                "peer-a",
                &key_a,
                Some(json!({"model":"gpt-6.1-sol","stream":true,"input":"hold"})),
            ))
            .await
            .unwrap();
        assert_eq!(sse_resp.status(), StatusCode::OK);
        let concurrent_err = verified_device_router(state.clone())
            .oneshot(make_req(
                "POST",
                "/v1/responses",
                "peer-a",
                &key_a,
                Some(json!({"model":"gpt-6.1-sol","stream":false,"input":"hi"})),
            ))
            .await
            .unwrap();
        assert_eq!(concurrent_err.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(concurrent_err.headers().get("retry-after").unwrap(), "1");
        let err_json: Value = serde_json::from_slice(&concurrent_err.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(err_json["error"]["code"], "user_concurrency_exceeded");

        // Unbound peer-b is completely unaffected.
        let unbound = verified_device_router(state.clone())
            .oneshot(make_req(
                "POST",
                "/v1/responses",
                "peer-b",
                &key_b,
                Some(json!({"model":"gpt-6.1-sol","stream":false,"input":"hi"})),
            ))
            .await
            .unwrap();
        assert_eq!(unbound.status(), StatusCode::OK);

        // Finish SSE stream -> concurrency slot is released.
        hold.notify_one();
        let _ = sse_resp.into_body().collect().await.unwrap();

        // 2. Non-stream request via Chatbot + OMP records user_id and pushes spend over $0.01.
        let chat_ok = verified_device_router(state.clone())
            .oneshot(make_req(
                "POST",
                "/v1/chat/completions",
                "peer-a",
                &key_a,
                Some(json!({"model":"gpt-6.1-sol","stream":false,"messages":[{"role":"user","content":"hi"}]})),
            ))
            .await
            .unwrap();
        assert_eq!(chat_ok.status(), StatusCode::OK);
        let _ = chat_ok.into_body().collect().await.unwrap();

        // 3. Budget exceeded -> POST fails with 429 user_quota_exceeded and NO retry-after; GET /v1/models still 200.
        let budget_err = verified_device_router(state.clone())
            .oneshot(make_req(
                "POST",
                "/omp/v1/responses",
                "peer-a",
                &key_a,
                Some(json!({"model":"gpt-6.1-sol","stream":false,"input":"hi"})),
            ))
            .await
            .unwrap();
        assert_eq!(budget_err.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(budget_err.headers().get("retry-after").is_none());
        let budget_json: Value = serde_json::from_slice(&budget_err.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(budget_json["error"]["code"], "user_quota_exceeded");

        let models_ok = verified_device_router(state.clone())
            .oneshot(make_req("GET", "/v1/models", "peer-a", &key_a, None))
            .await
            .unwrap();
        assert_eq!(models_ok.status(), StatusCode::OK);

        // 4. Disabled user -> GET /v1/models returns 403.
        state
            .users
            .sync(crate::users::UserSyncConfig {
                timezone_offset_minutes: 480,
                users: vec![crate::users::UserRecord {
                    id: "user-alice".into(),
                    name: "Alice".into(),
                    enabled: false,
                    expires_at: None,
                    limits: Default::default(),
                    model_rules: Vec::new(),
                }],
                peer_users: std::collections::HashMap::from([("peer-a".into(), "user-alice".into())]),
            })
            .unwrap();
        let disabled_get = verified_device_router(state.clone())
            .oneshot(make_req("GET", "/v1/models", "peer-a", &key_a, None))
            .await
            .unwrap();
        assert_eq!(disabled_get.status(), StatusCode::FORBIDDEN);

        // Verify recorded usage has Alice's user_id & user_name.
        let now = crate::model::now();
        let alice_logs = state
            .usage
            .requests(&json!({"from":now.saturating_sub(60),"to":now+60,"remote_user_id":"user-alice"}))
            .unwrap();
        assert_eq!(alice_logs["total"], 2);
        assert_eq!(alice_logs["records"][0]["token_details"]["remote_user_id"], "user-alice");
        assert_eq!(alice_logs["records"][0]["token_details"]["remote_user_name"], "Alice");

        upstream_task.abort();
    }
}
