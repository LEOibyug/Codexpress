//! Loopback-only subscription image API. Only official sources are eligible;
//! local access keys and upstream OAuth credentials never cross that boundary.
mod payload;
pub(crate) mod native;

use crate::{
    chatbot,
    config::secure_write,
    listener::{Listener, ListenerChange},
    model::{now, AppState, Source, SourceRuntime},
    model_policy::ClientKind,
    transport,
    usage::{diagnostics::Capture, TokenDetails, UsageRecord},
};
use anyhow::{bail, Context, Result};
use axum::{
    body::to_bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Mutex as AsyncMutex;

pub const MODEL: &str = "gpt-image-2";
#[cfg(test)]
#[derive(Clone)]
struct TestTarget(String);
const REQUEST_LIMIT: usize = 64 * 1024 * 1024;
const RESPONSE_LIMIT: usize = 128 * 1024 * 1024;
const ERROR_PROBE_LIMIT: usize = 64 * 1024;
#[derive(Clone, Serialize, Deserialize)]
struct Settings {
    enabled: bool,
    port: u16,
    key: String,
    #[serde(default)]
    source_id: Option<String>,
}
pub struct ImageAccess {
    settings: Mutex<Settings>,
    path: PathBuf,
    listener: AsyncMutex<Option<Listener>>,
}
fn generate_key() -> String {
    format!(
        "cxi-{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
fn validate_key(key: &str) -> Result<()> {
    if !(16..=256).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
        bail!("图片生成 Key 须为 16–256 位不含空白的 ASCII 字符");
    }
    Ok(())
}
impl ImageAccess {
    pub fn open(
        directory: &Path,
        main_port: u16,
        main_key: &str,
        chatbot: &crate::chatbot::ChatbotAccess,
    ) -> Result<Self> {
        let path = directory.join("image-access.json");
        let settings: Settings = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() && meta.len() <= 16 * 1024 => {
                serde_json::from_slice(&std::fs::read(&path)?).context("图片生成接入设置损坏")?
            }
            Ok(_) => bail!("图片生成接入文件无效"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let port = (17866..=17869)
                    .find(|p| *p != main_port && Some(*p) != chatbot.port().ok())
                    .context("没有可用的图片生成默认端口")?;
                let settings = Settings {
                    enabled: true,
                    port,
                    key: generate_key(),
                    source_id: None,
                };
                secure_write(&path, &serde_json::to_vec(&settings)?)?;
                settings
            }
            Err(_) => bail!("无法读取图片生成接入设置"),
        };
        validate_key(&settings.key)?;
        if settings.port == 0 || settings.key == main_key || chatbot.uses_key(&settings.key)? {
            bail!("图片生成接入设置与其他入口冲突");
        }
        Ok(Self {
            settings: Mutex::new(settings),
            path,
            listener: AsyncMutex::new(None),
        })
    }
    fn settings(&self) -> Result<Settings> {
        self.settings
            .lock()
            .map(|s| s.clone())
            .map_err(|_| anyhow::anyhow!("图片生成接入忙碌"))
    }
    pub(crate) fn port(&self) -> Result<u16> {
        Ok(self.settings()?.port)
    }
    pub(crate) fn uses_key(&self, key: &str) -> Result<bool> {
        Ok(self.settings()?.key == key)
    }
    pub fn key(&self) -> Result<Value> {
        Ok(json!({"key":self.settings()?.key}))
    }
    pub async fn status(&self) -> Result<Value> {
        let listener = self.listener.lock().await;
        let s = self.settings()?;
        Ok(
            json!({"enabled":s.enabled,"running":listener.as_ref().is_some_and(Listener::running),"port":s.port,"base_url":format!("http://127.0.0.1:{}/v1",s.port),"key_set":true,"source_id":s.source_id,"model":MODEL}),
        )
    }
}

pub(crate) async fn discoverable_for(state: &Arc<AppState>, client: ClientKind) -> bool {
    discoverable_for_user(state, client, None).await
}

pub(crate) async fn discoverable_for_user(
    state: &Arc<AppState>,
    client: ClientKind,
    user_id: Option<&str>,
) -> bool {
    if user_id.is_some_and(|uid| !state.users.model_allowed_for_client(uid, MODEL, client)) {
        return false;
    }
    let _sync = state.routing_sync.lock().await;
    let Ok(settings) = state.images.settings() else { return false; };
    if !settings.enabled { return false; }
    let routing = state.settings.read().await;
    let policies = state.model_policies.read().await;
    if !crate::model_policy::client_allowed(&policies, MODEL, client) { return false; }
    state.sources.read().await.iter().any(|runtime| {
        let source = &runtime.source;
        source.enabled && source.kind == "official"
            && settings.source_id.as_ref().is_none_or(|id| id == &source.id)
            && routing.client_source_ids.allows(client, &source.id)
            && crate::model_policy::source_allowed(&policies, MODEL, &source.id)
    })
}
async fn select_source(state: &Arc<AppState>, source_id: Option<&str>) -> Result<Option<String>> {
    if let Some(id) = source_id {
        if !state.sources.read().await.iter().any(|r| r.source.id == id && r.source.kind == "official") {
            bail!("请选择已有的官方账号");
        }
    }
    Ok(source_id.map(str::to_owned))
}

pub fn gateway_settings(state: &Arc<AppState>) -> Result<Value> {
    let settings = state.images.settings()?;
    Ok(json!({"enabled":settings.enabled,"source_id":settings.source_id,"model":MODEL}))
}

/// Configure the shared image adapters without opening a local listener or
/// changing its port/key. The public gateway already authenticates ingress.
pub async fn configure_gateway(
    state: &Arc<AppState>,
    enabled: bool,
    source_id: Option<&str>,
) -> Result<Value> {
    let _configuration = state.config_lock.lock().await;
    let _submission = state.routing_sync.lock().await;
    let mut next = state.images.settings()?;
    next.enabled = enabled;
    next.source_id = select_source(state, source_id).await?;
    save_settings(&state.images, next)?;
    gateway_settings(state)
}

fn save_settings(access: &ImageAccess, settings: Settings) -> Result<()> {
    let mut current = access.settings.lock().map_err(|_| anyhow::anyhow!("图片生成接入忙碌"))?;
    secure_write(&access.path, &serde_json::to_vec(&settings)?)?;
    *current = settings;
    Ok(())
}

pub async fn configure(state: &Arc<AppState>, payload: Value) -> Result<Value> {
    let _configuration = state.config_lock.lock().await;
    let mut listener = state.images.listener.lock().await;
    let mut next = state.images.settings()?;
    if let Some(v) = payload.get("enabled") {
        next.enabled = v.as_bool().context("请指定是否启用图片生成")?;
    }
    if let Some(v) = payload.get("port") {
        next.port = v
            .as_u64()
            .filter(|p| (1..=65535).contains(p))
            .context("图片生成端口须为 1–65535")? as u16;
    }
    if next.port == state.port
        || next.port == state.chatbot.port()?
        || next.port == state.control.port()?
    {
        bail!("图片生成端口不能与其他入口相同");
    }
    if payload["regenerate_key"] == true {
        next.key = generate_key();
    } else if let Some(v) = payload.get("key") {
        next.key = v.as_str().context("图片生成 Key 格式无效")?.into();
    }
    validate_key(&next.key)?;
    if next.key == state.gateway_key
        || state.chatbot.uses_key(&next.key)?
        || state.remote.uses_key(&next.key)?
        || state.control.uses_key(&next.key)?
        || state
            .sources
            .read()
            .await
            .iter()
            .any(|r| r.source.secret["api_key"].as_str() == Some(&next.key))
    {
        bail!("请为图片生成使用独立 Key");
    }
    if let Some(v) = payload.get("source_id") {
        let requested = if v.is_null() {
            None
        } else {
            Some(v.as_str().filter(|s| !s.is_empty()).context("官方账号无效")?)
        };
        next.source_id = select_source(state, requested).await?;
    }
    let change = ListenerChange::prepare(listener.as_ref(), next.enabled, std::net::Ipv4Addr::LOCALHOST, next.port)
        .await.context("图片生成端口被占用，请更换端口")?;
    save_settings(&state.images, next)?;
    change.apply(&mut listener, || router(state.clone()));
    drop(listener);
    state.images.status().await
}
pub async fn resume(state: &Arc<AppState>) -> Result<()> {
    configure(state, json!({})).await.map(|_| ())
}
fn error(status: StatusCode, message: &str) -> Response {
    chatbot::error(status, message, None)
}

/// Public representation of the official image moderation rejection.
pub fn moderation_error(status: StatusCode, body: &Value) -> Option<Response> {
    let upstream = &body["error"];
    (status == StatusCode::BAD_REQUEST
        && upstream["code"] == "moderation_blocked"
        && upstream["type"] == "image_generation_user_error")
        .then(|| {
            (status, Json(json!({"error": {
                "type": "image_generation_user_error",
                "code": "moderation_blocked",
                "message": "官方绘图请求被内容安全审核拦截。"
            }}))).into_response()
        })
}

async fn gate(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let s = match state.images.settings() {
        Ok(s) => s,
        Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "图片生成接入不可用"),
    };
    let hosts: Vec<_> = request.headers().get_all(header::HOST).iter().collect();
    if hosts.len() != 1
        || !hosts[0].to_str().ok().is_some_and(|h| {
            [
                format!("127.0.0.1:{}", s.port),
                format!("localhost:{}", s.port),
            ]
            .iter()
            .any(|v| h.eq_ignore_ascii_case(v))
        })
    {
        return error(StatusCode::MISDIRECTED_REQUEST, "图片生成地址与端口不匹配");
    }
    if !s.enabled
        || request
            .headers()
            .get_all(header::AUTHORIZATION)
            .iter()
            .count()
            != 1
        || request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            != Some(&s.key)
    {
        return error(StatusCode::UNAUTHORIZED, "图片生成 API Key 无效");
    }
    next.run(request).await
}
fn inference_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/images/generations", post(generate))
        .route("/images/edits", post(edit))
        .layer(DefaultBodyLimit::max(REQUEST_LIMIT))
}

pub(crate) fn device_router() -> Router<Arc<AppState>> {
    let routes = inference_routes();
    Router::new()
        .nest("/v1", routes.clone())
        .nest("/images/v1", routes.route("/models", get(models)))
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/v1/models", get(models))
        .route("/models", get(models))
        .nest("/v1", inference_routes())
        .merge(inference_routes())
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state.clone(), crate::maintenance::http))
        .layer(middleware::from_fn_with_state(state, gate))
}
async fn models(State(state): State<Arc<AppState>>, request: Request) -> Json<Value> {
    let user_id = crate::remote::public_user(request.extensions()).map(|u| u.user_id.as_str());
    let data = if discoverable_for_user(&state, crate::model_policy::ClientKind::Images, user_id).await {
        vec![json!({"id":MODEL,"object":"model","owned_by":"openai"})]
    } else { Vec::new() };
    Json(json!({"object":"list","data":data}))
}
async fn generate(State(state): State<Arc<AppState>>, request: Request) -> Response {
    handle(state, request, false).await
}
async fn edit(State(state): State<Arc<AppState>>, request: Request) -> Response {
    handle(state, request, true).await
}
fn source_available(runtime: &SourceRuntime) -> bool {
    // Chat quota exhaustion does not establish image quota exhaustion.
    runtime.source.kind == "official"
        && runtime.source.enabled
        && runtime.source.has_credentials()
        && (matches!(runtime.health.as_str(), "ready" | "exhausted")
            || matches!(runtime.health.as_str(), "cooldown" | "proxy_error")
                && runtime.cooldown_until.is_some_and(|until| until <= now()))
}
async fn candidates(state: &Arc<AppState>, client: ClientKind) -> Vec<Source> {
    let _sync = state.routing_sync.lock().await;
    let routing = state.settings.read().await;
    let selected = state.images.settings().ok().and_then(|s| s.source_id);
    let policies = state.model_policies.read().await;
    let sources = state.sources.read().await;
    let mut candidates: Vec<_> = sources
        .iter()
        .filter(|r| source_available(r) && selected.as_ref().is_none_or(|id| *id == r.source.id)
            && routing.client_source_ids.allows(client, &r.source.id)
            && crate::model_policy::source_allowed(&policies, MODEL, &r.source.id))
        .map(|r| r.source.clone())
        .collect();
    crate::model_policy::sort_sources(&policies, MODEL, &mut candidates);
    candidates
}
struct Attempt {
    state: Arc<AppState>,
    record: Option<UsageRecord>,
    started: Instant,
    diagnostic: Capture,
}
impl Attempt {
    fn new(
        state: Arc<AppState>,
        source: &Source,
        request_id: &str,
        ingress: crate::usage::Ingress,
        peer: Option<&str>,
        user: Option<&crate::users::UserIngress>,
    ) -> Self {
        let record = UsageRecord {
            attempt_id: uuid::Uuid::new_v4().to_string(),
            request_id: request_id.into(),
            ingress,
            source_id: source.id.clone(),
            source_name: source.name.clone(),
            model: MODEL.into(),
            started_at: now(),
            status: "connecting".into(),
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            token_details: TokenDetails {
                source_kind: Some("official".into()),
                remote_peer_id: peer.map(str::to_owned),
                remote_user_id: user.map(|u| u.user_id.clone()),
                remote_user_name: user.map(|u| u.user_name.clone()),
                ..Default::default()
            },
            complete: false,
            latency_ms: 0,
            first_token_latency_ms: None,
            generation_ms: None,
        };
        state.inflight.fetch_add(1, Ordering::Relaxed);
        state.usage.start_for_source(&record, source);
        let diagnostic = Capture::for_request(
            &record.attempt_id,
            record.started_at,
            source,
            &state.gateway_key,
            ingress,
            peer.is_some() && !state.retains_remote_errors(),
        );
        Self {
            state,
            record: Some(record),
            started: Instant::now(),
            diagnostic,
        }
    }
    async fn collect_error(&mut self, upstream: &mut reqwest::Response) -> Option<Value> {
        let probe = upstream.status() == StatusCode::BAD_REQUEST;
        let mut prefix = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut received = 0u64;
        let complete = loop {
            if upstream.content_length() == Some(received) {
                break true;
            }
            if self.diagnostic.full() && (!probe || prefix.len() == ERROR_PROBE_LIMIT) {
                break false;
            }
            match tokio::time::timeout_at(deadline, upstream.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    received = received.saturating_add(chunk.len() as u64);
                    self.diagnostic.chunk(&chunk);
                    if probe {
                        let take = chunk.len().min(ERROR_PROBE_LIMIT - prefix.len());
                        prefix.extend_from_slice(&chunk[..take]);
                    }
                }
                Ok(Ok(None)) => break true,
                Ok(Err(_)) => {
                    self.diagnostic
                        .transport("body_transport", "上游错误响应传输中断");
                    break false;
                }
                Err(_) => {
                    self.diagnostic
                        .transport("body_timeout", "上游错误响应尚未完整返回");
                    break false;
                }
            }
        };
        if complete {
            self.diagnostic.complete();
        }
        if probe && complete && received == prefix.len() as u64 {
            return serde_json::from_slice(&prefix).ok();
        }
        None
    }
    fn finish(&mut self, status: &str) {
        if let Some(mut record) = self.record.take() {
            record.status = status.into();
            record.complete = status == "success";
            record.token_details.stream_complete = record.complete;
            record.latency_ms = self.started.elapsed().as_millis() as u64;
            if self.state.usage.diagnostic(&self.diagnostic, true).is_err() {
                eprintln!("图片请求诊断写入失败");
            }
            let _ = self.state.usage.record(record);
            self.state.inflight.fetch_sub(1, Ordering::Relaxed);
        }
    }
}
impl Drop for Attempt {
    fn drop(&mut self) {
        self.finish("interrupted");
    }
}
async fn handle(state: Arc<AppState>, request: Request, edit: bool) -> Response {
    let (parts, body) = request.into_parts();
    let extensions = parts.extensions.clone();
    let mime = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let bytes = match to_bytes(body, REQUEST_LIMIT).await {
        Ok(b) => b,
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "图片请求过大或无法读取"),
    };
    let payload = match payload::adapt(&mime, bytes, edit, extensions).await {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    execute(state, payload, edit, parts, None).await
}

async fn execute(
    state: Arc<AppState>,
    payload: Value,
    edit: bool,
    parts: axum::http::request::Parts,
    native_stream: Option<bool>,
) -> Response {
    let client_kind = if native_stream.is_some() { crate::model_catalog::client(&parts) } else { crate::model_policy::ClientKind::Images };
    let user_id = crate::remote::public_user(&parts.extensions).map(|u| u.user_id.as_str());
    let ingress = if native_stream.is_some() {
        crate::usage::Ingress::from_extensions(&parts.extensions)
    } else {
        crate::usage::Ingress::Image
    };
    if let Some(problem) = crate::model_catalog::check_client_for_user(&state, MODEL, client_kind, user_id).await { return problem; }
    if !state.images.settings().is_ok_and(|settings| settings.enabled) {
        return error(StatusCode::SERVICE_UNAVAILABLE, "图片生成功能已关闭");
    }
    #[cfg(test)]
    let target_override = parts.extensions.get::<TestTarget>().cloned();
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut rate_limited_accounts = HashSet::new();
    state.quota_recovery.wait_idle().await;
    'candidates: for candidate in candidates(&state, client_kind).await {
        if rate_limited_accounts.contains(&candidate.identity()) {
            continue;
        }
        // A preceding account can have been rate-limited while the whitelist changed.
        let guard = state.routing_sync.lock().await;
        if !state.settings.read().await.client_source_ids.allows(client_kind, &candidate.id) { continue; }
        let refresh = crate::official::ensure_access(&state, &candidate.id);
        let source = match crate::model_catalog::start_submission(guard, refresh).await {
            Ok(s) if s.identity() == candidate.identity() => s,
            _ => continue,
        };
        // Recheck the independent selection and enabled switch after OAuth waits.
        {
            let settings = match state.images.settings() {
                Ok(settings) if settings.enabled => settings,
                _ => return error(StatusCode::SERVICE_UNAVAILABLE, "图片生成功能已关闭"),
            };
            let selected = settings.source_id;
            let sources = state.sources.read().await;
            if !sources.iter().any(|r| {
                r.source.id == source.id
                    && source_available(r)
                    && r.source.identity() == source.identity()
                    && r.source.proxy == source.proxy
                    && selected.as_ref().is_none_or(|id| id == &source.id)
            }) {
                continue;
            }
        }
        let client = match transport::client(&source) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let endpoint = format!(
            "{}/images/{}",
            source.base_url.trim_end_matches('/'),
            if edit { "edits" } else { "generations" }
        );
        #[cfg(test)]
        let endpoint = target_override
            .as_ref()
            .map(|target| {
                format!(
                    "{}/images/{}",
                    target.0,
                    if edit { "edits" } else { "generations" }
                )
            })
            .unwrap_or(endpoint);
        let mut headers = axum::http::HeaderMap::new();
        let Some(token) = source.secret["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Ok(auth) = HeaderValue::from_str(&format!("Bearer {token}")) else {
            continue;
        };
        headers.insert(header::AUTHORIZATION, auth);
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        headers.insert("originator", HeaderValue::from_static("codex_cli_rs"));
        headers.insert("version", HeaderValue::from_static(crate::official::CODEX_CLIENT_VERSION));
        headers.insert(
            "x-codex-image-turn-id",
            HeaderValue::from_str(&request_id).unwrap(),
        );
        if native_stream.is_some() {
            if let Some(thread) = parts.headers.get("thread-id") {
                headers.insert("thread-id", thread.clone());
            }
            if let Some(session) = parts.headers.get("session_id") {
                headers.insert("session_id", session.clone());
            }
        }
        if let Some(account) = source
            .account_id
            .as_deref()
            .or_else(|| source.secret["account_id"].as_str())
        {
            let Ok(value) = HeaderValue::from_str(account) else {
                continue;
            };
            headers.insert("chatgpt-account-id", value);
        }
        let mut attempt = Attempt::new(
            state.clone(),
            &source,
            &request_id,
            ingress,
            crate::remote::public_peer(&parts.extensions),
            crate::remote::public_user(&parts.extensions),
        );
        attempt.diagnostic.request(
            ingress.as_str(),
            "POST",
            if edit {
                "/v1/images/edits"
            } else {
                "/v1/images/generations"
            },
            &endpoint,
            &[],
        );
        let _ = state.usage.diagnostic(&attempt.diagnostic, false);
        let (submission, mut lease) = loop {
            state.quota_recovery.wait_idle().await;
            let submission = state.routing_sync.lock().await;
            if let Some(problem) = crate::model_catalog::check_client_for_user(&state, MODEL, client_kind, user_id).await { return problem; }
            let settings = match state.images.settings() {
                Ok(settings) if settings.enabled => settings,
                _ => return error(StatusCode::SERVICE_UNAVAILABLE, "图片生成功能已关闭"),
            };
            let policies = state.model_policies.read().await;
            let routing = state.settings.read().await;
            let sources = state.sources.read().await;
            let still_selected = crate::model_policy::source_allowed(&policies, MODEL, &source.id)
                && routing.client_source_ids.allows(client_kind, &source.id)
                && settings.source_id.as_ref().is_none_or(|id| id == &source.id)
                && sources.iter().any(|runtime| {
                    source_available(runtime) && runtime.source.id == source.id
                        && runtime.source.identity() == source.identity() && runtime.source.proxy == source.proxy
                });
            if !still_selected { continue 'candidates; }
            let Some(lease) = state.affinity.reserve(None, &source, false, false, None) else {
                continue 'candidates;
            };
            if state.quota_recovery.try_admit().is_some() { break (submission, lease); }
        };
        let response = crate::model_catalog::start_submission(submission, client
            .post(endpoint)
            .headers(headers)
            .json(&payload)
            .timeout(Duration::from_secs(300))
            .send())
            .await;
        let mut upstream = match response {
            Ok(r) => r,
            Err(_) => {
                attempt
                    .diagnostic
                    .transport("transport", "官方生图连接中断或超时，结果未知");
                attempt.finish("failed");
                return error(
                    StatusCode::BAD_GATEWAY,
                    "官方生图连接中断或超时，结果未知，请勿自动重试",
                );
            }
        };
        let status = upstream.status();
        attempt
            .diagnostic
            .response(status.as_u16(), upstream.headers());
        let _ = state.usage.diagnostic(&attempt.diagnostic, false);
        if !status.is_success() {
            let feedback = attempt.collect_error(&mut upstream).await;
            attempt.finish("failed");
            if status == StatusCode::TOO_MANY_REQUESTS {
                // Image limits must not change chat routing or its quota snapshot.
                rate_limited_accounts.insert(source.identity());
                continue;
            }
            if let Some(response) = feedback.as_ref().and_then(|body| moderation_error(status, body)) {
                return response;
            }
            return error(
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                match status.as_u16() {
                    401 => "官方生图认证失败，请重新登录该账号",
                    403 => "该账号或工作区未开放生图权限",
                    400 => "官方拒绝生图参数或内容，请调整后重新提交",
                    _ => "官方生图服务返回错误，未自动重试",
                },
            );
        }
        let _ = lease.commit();
        let raw = match transport::read_limited(&mut upstream, RESPONSE_LIMIT).await {
            Ok(raw) => raw,
            Err(_) => {
                attempt
                    .diagnostic
                    .transport("body_transport", "图片响应过大或传输中断，未自动重试");
                attempt.finish("failed");
                return error(
                    StatusCode::BAD_GATEWAY,
                    "图片响应过大或传输中断，未自动重试",
                );
            }
        };
        attempt.diagnostic.complete();
        let result: Value = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(_) => {
                attempt
                    .diagnostic
                    .transport("invalid_response", "官方返回了无法识别的图片响应");
                attempt.finish("failed");
                return error(StatusCode::BAD_GATEWAY, "官方返回了无法识别的图片响应");
            }
        };
        if result.get("error").is_some_and(|error| !error.is_null()) {
            attempt.diagnostic.failed_event(&result);
        }
        let Some(data) = result["data"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 10)
        else {
            attempt
                .diagnostic
                .transport("invalid_response", "官方未返回图片数据");
            attempt.finish("failed");
            return error(StatusCode::BAD_GATEWAY, "官方未返回图片数据");
        };
        if !data
            .iter()
            .all(|v| v["b64_json"].as_str().is_some_and(|s| !s.is_empty()))
        {
            attempt
                .diagnostic
                .transport("invalid_response", "官方未返回可保存的图片内容");
            attempt.finish("failed");
            return error(StatusCode::BAD_GATEWAY, "官方未返回可保存的图片内容");
        }
        if native_stream.is_some() && data.iter().any(|item|
            item["b64_json"].as_str().and_then(native::output_format).is_none()) {
            attempt.finish("failed");
            return error(StatusCode::BAD_GATEWAY, "官方返回了无法识别的图片格式");
        }
        let clean: Vec<Value> = data
            .iter()
            .map(|item| {
                let mut out = json!({"b64_json":item["b64_json"]});
                if native_stream.is_some() {
                    out["output_format"] = json!(native::output_format(item["b64_json"].as_str().expect("validated image")));
                }
                for key in ["generation_id", "revised_prompt"] {
                    if item[key].is_string() {
                        out[key] = item[key].clone();
                    }
                }
                out
            })
            .collect();
        let mut result_out =
            json!({"created":result["created"].as_u64().unwrap_or_else(now),"data":clean});
        for key in ["size", "quality", "background", "usage"] {
            if !result[key].is_null() {
                result_out[key] = result[key].clone();
            }
        }
        if let Some(record) = attempt.record.as_mut() {
            if let Some(usage) = result_out.get("usage") {
                record.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
                record.output_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
                record.cached_input_tokens = usage["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
                record.token_details.output_available = usage["output_tokens"].is_u64();
                record.token_details.cached_input_reported = usage["input_tokens_details"]["cached_tokens"].is_u64();
                record.token_details.reported_total_tokens = usage["total_tokens"].as_u64();
            }
        }
        attempt.finish("success");
        let mut response = match native_stream {
            Some(stream) => native::respond(result_out, &request_id, stream),
            None => Json(result_out).into_response(),
        };
        for (name, value) in [("x-codexpress-source-id", source.id.clone()),
            ("x-codexpress-source-identity", source.identity())] {
            if let Ok(value) = HeaderValue::from_str(&value) { response.headers_mut().insert(name, value); }
        }
        return response;
    }
    if !rate_limited_accounts.is_empty() {
        error(
            StatusCode::TOO_MANY_REQUESTS,
            "官方生图请求已达限制，请稍后再试",
        )
    } else {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "没有可用的官方生图账号，请检查登录、开关、代理及并发限制",
        )
    }
}

#[cfg(test)]
#[path = "images/tests.rs"]
mod tests;
