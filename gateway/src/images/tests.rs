use crate::{
    images, management,
    model::{AppState, SourceRuntime},
};
use axum::{
    body::{to_bytes, Body},
    extract::Request,
    http::StatusCode,
    response::Response,
    routing::post,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tower::ServiceExt;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";
async fn setup(
    router: Router,
) -> (
    tempfile::TempDir,
    Arc<AppState>,
    String,
    u16,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let dir = tempfile::tempdir_in(".").unwrap();
    let state = AppState::new(dir.path().into(), 17863, "PRIVATE-NATIVE-KEY".into()).unwrap();
    let source=serde_json::from_value(json!({"id":"official","name":"Official","kind":"official","base_url":"https://chatgpt.com/backend-api/codex","enabled":true,"priority":1,"proxy":{"mode":"explicit","url":proxy},"account_id":"account-fixture","models":["text-model"],"secret":{"access_token":"PRIVATE-OAUTH","expires_at":crate::model::now()+3600}})).unwrap();
    state.sources.write().await.push(SourceRuntime::new(source));
    let status = management::dispatch(&state, "images.status", json!({}))
        .await
        .unwrap();
    let key = management::dispatch(&state, "images.key", json!({}))
        .await
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    (
        dir,
        state,
        key,
        status["port"].as_u64().unwrap() as u16,
        task,
    )
}
fn request(port: u16, key: &str, path: &str, body: Option<Value>) -> Request {
    let mut request = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(path)
        .header("host", format!("127.0.0.1:{port}"))
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(
            body.map(|v| Body::from(v.to_string()))
                .unwrap_or_else(Body::empty),
        )
        .unwrap();
    request
        .extensions_mut()
        .insert(super::TestTarget("http://images.example/codex".into()));
    request
}
async fn public_key(state: &Arc<AppState>) -> String {
    let device = management::dispatch(state, "remote.preview",
        json!({"id":"image-client","name":"Image Client","host":"gw.test","config":""})).await.unwrap();
    state.users.sync(serde_json::from_value(json!({
        "users":[{"id":"image-user","name":"Image User","enabled":true}],
        "peer_users":{"image-client":"image-user"}
    })).unwrap()).unwrap();
    device["key"].as_str().unwrap().to_owned()
}

fn public_request(key: &str, path: &str, payload: Value) -> Request {
    let mut req = request(17863, key, path, Some(payload));
    req.headers_mut().insert("host", "gw.test:17863".parse().unwrap());
    req.extensions_mut().insert(crate::remote::RemoteIngress { peer_id: "image-client".into() });
    req
}
async fn output(response: Response) -> Value {
    serde_json::from_slice(
        &to_bytes(response.into_body(), 128 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()
}
#[tokio::test]
async fn image_gateway_uses_official_oauth_proxy_and_independent_key_without_text_model_filter() {
    let (_dir,state,key,port,task)=setup(Router::new().route("/codex/images/generations",post(|request:Request|async move{
        assert_eq!(request.headers()["authorization"],"Bearer PRIVATE-OAUTH");assert_eq!(request.headers()["chatgpt-account-id"],"account-fixture");assert!(request.headers().contains_key("x-codex-image-turn-id"));
        let value:Value=serde_json::from_slice(&to_bytes(request.into_body(),65536).await.unwrap()).unwrap();assert_eq!(value["model"],"gpt-image-2");assert_eq!(value["prompt"],"fixture");assert!(value.get("output_format").is_none());
        Json(json!({"created":1,"data":[{"b64_json":STANDARD.encode(PNG)}],"private_field":"PRIVATE-OAUTH"}))
    }))).await;
    let api=serde_json::from_value(json!({"id":"api","name":"API","kind":"api","base_url":"http://127.0.0.1:1","enabled":true,"priority":0,"proxy":{"mode":"direct"},"secret":{"api_key":"PRIVATE-UPSTREAM"}})).unwrap();
    state.sources.write().await.push(SourceRuntime::new(api));
    state.settings.write().await.mode = "fixed".into();
    state.settings.write().await.fixed_source_id = Some("api".into());
    let native = images::router(state.clone())
        .oneshot(request(port, "PRIVATE-NATIVE-KEY", "/v1/models", None))
        .await
        .unwrap();
    assert_eq!(native.status(), 401);
    let models = images::router(state.clone())
        .oneshot(request(port, &key, "/v1/models", None))
        .await
        .unwrap();
    assert_eq!(output(models).await["data"][0]["id"], "gpt-image-2");
    let response = images::router(state.clone())
        .oneshot(request(
            port,
            &key,
            "/v1/images/generations",
            Some(json!({"prompt":"fixture","output_format":"png","response_format":"b64_json"})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let result = output(response).await;
    assert_eq!(result["data"][0]["b64_json"], STANDARD.encode(PNG));
    assert!(!result.to_string().contains("PRIVATE"));
    assert_eq!(state.inflight.load(Ordering::Relaxed), 0);
    let usage = state.usage.summary(1).unwrap();
    assert_eq!(usage["recent"][0]["model"], "gpt-image-2");
    assert_eq!(usage["recent"][0]["status"], "success");
    assert_eq!(usage["recent"][0]["output_tokens"], 0);
    let key = public_key(&state).await;
    let response = crate::remote::verified_device_router(state.clone())
        .oneshot(public_request(&key, "/images/v1/images/generations", json!({"prompt":"fixture"})))
        .await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(output(response).await, result);
    let usage = state.usage.summary(1).unwrap();
    assert!(usage["recent"].as_array().unwrap().iter().any(|row|
        row["ingress"] == "image" && row["token_details"]["remote_user_id"] == "image-user"));
    task.abort();
}
#[tokio::test]
async fn edits_accept_sdk_multipart_over_two_megabytes_and_send_inline_codex_json() {
    let (_dir, state, key, port, task) = setup(Router::new().route(
        "/codex/images/edits",
        post(|request: Request| async move {
            assert_eq!(request.headers()["content-type"], "application/json");
            let value: Value = serde_json::from_slice(
                &to_bytes(request.into_body(), 8 * 1024 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert!(value["images"][0]["image_url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,"));
            assert_eq!(value["prompt"], "edit fixture");
            Json(json!({"created":1,"data":[{"b64_json":STANDARD.encode(PNG)}]}))
        }),
    ))
    .await;
    let mut body=b"--fixture\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nedit fixture\r\n--fixture\r\nContent-Disposition: form-data; name=\"image[]\"; filename=\"in.png\"\r\nContent-Type: image/png\r\n\r\n".to_vec();
    body.extend_from_slice(PNG);
    body.resize(body.len() + 3 * 1024 * 1024, 0);
    body.extend_from_slice(b"\r\n--fixture--\r\n");
    let device = management::dispatch(&state, "remote.preview", json!({
        "id":"device-a", "name":"Fixture", "host":"gateway.test", "config":""
    })).await.unwrap();
    state.users.sync(crate::users::UserSyncConfig {
        timezone_offset_minutes: 480,
        users: vec![crate::users::UserRecord {
            id: "user-img".into(),
            name: "Image User".into(),
            enabled: true,
            expires_at: None,
            limits: Default::default(),
            model_rules: Vec::new(),
        }],
        peer_users: std::collections::HashMap::from([("device-a".into(), "user-img".into())]),
    }).unwrap();
    let bytes = bytes::Bytes::from(body);
    for remote in [false, true] {
        let (host, key) = if remote {
            (format!("gateway.test:{}", state.port), device["key"].as_str().unwrap())
        } else { (format!("127.0.0.1:{port}"), key.as_str()) };
        let mut req = Request::builder().method("POST").uri("/v1/images/edits")
            .header("host", host).header("authorization", format!("Bearer {key}"))
            .header("content-type", "multipart/form-data; boundary=fixture")
            .body(Body::from(bytes.clone())).unwrap();
        req.extensions_mut().insert(super::TestTarget("http://images.example/codex".into()));
        let router = if remote {
            req.extensions_mut().insert(crate::remote::RemoteIngress { peer_id: "device-a".into() });
            crate::remote::verified_device_router(state.clone())
        } else { images::router(state.clone()) };
        let result = router.oneshot(req).await.unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        assert_eq!(output(result).await["data"][0]["b64_json"], STANDARD.encode(PNG));
    }
    let usage = state.usage.summary(1).unwrap();
    assert!(usage["recent"].as_array().unwrap().iter().any(|attempt| attempt["ingress"] == "image"
        && attempt["token_details"]["remote_peer_id"] == "device-a"
        && attempt["token_details"]["remote_user_id"] == "user-img"
        && attempt["token_details"]["remote_user_name"] == "Image User"));
    task.abort();
}
#[tokio::test]
async fn invalid_parameters_masks_urls_and_unavailable_accounts_never_generate() {
    let calls = Arc::new(AtomicUsize::new(0));
    let copy = calls.clone();
    let (_dir, state, key, port, task) = setup(Router::new().fallback(move || {
        let count = copy.clone();
        async move {
            count.fetch_add(1, Ordering::Relaxed);
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }))
    .await;
    for body in [
        json!({"prompt":"x","stream":true}),
        json!({"prompt":"x","output_format":"jpeg"}),
        json!({"prompt":"x","mask":"a"}),
        json!({"prompt":"x","n":0}),
        json!({"prompt":"x","size":"1x1"}),
        json!({"prompt":"x","model":"other"}),
        json!({"prompt":"x","model":42}),
    ] {
        let response = images::router(state.clone())
            .oneshot(request(port, &key, "/v1/images/generations", Some(body)))
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
    }
    let response = images::router(state.clone())
        .oneshot(request(
            port,
            &key,
            "/v1/images/edits",
            Some(json!({"prompt":"x","images":[{"image_url":"http://127.0.0.1/private"}]})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let response = images::router(state.clone()).oneshot(request(port, &key, "/v1/images/edits", Some(json!({"prompt":"x","images":[{"image_url":format!("data:image/png;base64,{}",STANDARD.encode(PNG)),"mask":"unsupported"}]})))).await.unwrap();
    assert_eq!(response.status(), 400);
    state.sources.write().await[0].source.enabled = false;
    let response = images::router(state.clone())
        .oneshot(request(
            port,
            &key,
            "/v1/images/generations",
            Some(json!({"prompt":"x"})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    for health in ["auth_required", "cooldown", "proxy_error"] {
        {
            let mut sources = state.sources.write().await;
            sources[0].source.enabled = true;
            sources[0].health = health.into();
            sources[0].cooldown_until = Some(crate::model::now() + 3600);
            sources[0].quota = json!({"windows":[{"used_percent":100}]});
            sources[0].quota_exhausted = true;
        }
        let response = images::router(state.clone())
            .oneshot(request(
                port,
                &key,
                "/v1/images/generations",
                Some(json!({"prompt":"x"})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), 503);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    task.abort();
}

#[tokio::test]
async fn exhausted_chat_quota_allows_images_without_reenabling_chat_or_bypassing_capacity() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let (_dir, state, key, port, task) = setup(Router::new().fallback(move || {
        seen.fetch_add(1, Ordering::Relaxed);
        async { Json(json!({"data":[{"b64_json":STANDARD.encode(PNG)}]})) }
    }))
    .await;
    let reset_at = crate::model::now() + 3600;
    for window in ["primary", "secondary"] {
        {
            let mut sources = state.sources.write().await;
            sources[0].quota = json!({"windows":[{"name":window,"used_percent":100}]});
            sources[0].health = "exhausted".into();
            sources[0].quota_exhausted = true;
            sources[0].cooldown_until = Some(reset_at);
        }
        for (path, body) in [
            ("/v1/images/generations", json!({"prompt":"x"})),
            (
                "/v1/images/edits",
                json!({"prompt":"x","images":[{"image_url":format!("data:image/png;base64,{}",STANDARD.encode(PNG))}]}),
            ),
        ] {
            let response = images::router(state.clone())
                .oneshot(request(port, &key, path, Some(body)))
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    let sources = state.sources.read().await;
    assert!(crate::routing::official_exhausted(&sources[0], &sources));
    assert_eq!(sources[0].health, "exhausted");
    assert_eq!(sources[0].cooldown_until, Some(reset_at));
    drop(sources);
    let source = state.sources.read().await[0].source.clone();
    let _text = state
        .affinity
        .reserve(Some("active-text"), &source, false, false, None)
        .unwrap();
    state.sources.write().await[0]
        .source
        .max_active_conversations = Some(1);
    let response = images::router(state.clone())
        .oneshot(request(
            port,
            &key,
            "/v1/images/generations",
            Some(json!({"prompt":"x"})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    task.abort();
}

#[tokio::test]
async fn image_rate_limits_do_not_exhaust_chat_quota_or_retry_the_same_account() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let (_dir, state, key, port, task) = setup(Router::new().fallback(move || {
        seen.fetch_add(1, Ordering::Relaxed);
        async {
            (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":{"code":"usage_limit_reached","message":"Image generation limit reached"}})))
        }
    }))
    .await;
    let response = images::router(state.clone())
        .oneshot(request(
            port,
            &key,
            "/v1/images/generations",
            Some(json!({"prompt":"x"})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let sources = state.sources.read().await;
    assert_eq!(sources[0].health, "ready");
    assert!(!crate::routing::official_exhausted(&sources[0], &sources));
    task.abort();
}

#[tokio::test]
async fn image_rate_limits_skip_account_aliases_before_trying_another_account() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = seen.clone();
    let (_dir, state, key, port, task) = setup(Router::new().fallback(move |req: Request| {
        let account = req.headers()["chatgpt-account-id"]
            .to_str()
            .unwrap()
            .to_owned();
        captured.lock().unwrap().push(account.clone());
        async move {
            if account == "account-fixture" {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({"error":{"code":"usage_limit_reached"}})),
                )
            } else {
                (
                    StatusCode::OK,
                    Json(json!({"data":[{"b64_json":STANDARD.encode(PNG)}]})),
                )
            }
        }
    }))
    .await;
    {
        let mut sources = state.sources.write().await;
        let mut alias = sources[0].source.clone();
        alias.id = "official-copy".into();
        alias.priority = 2;
        sources.push(SourceRuntime::new(alias));
        let mut other = sources[0].source.clone();
        other.id = "official-b".into();
        other.account_id = Some("account-b".into());
        other.priority = 3;
        sources.push(SourceRuntime::new(other));
    }
    let response = images::router(state.clone())
        .oneshot(request(
            port,
            &key,
            "/v1/images/generations",
            Some(json!({"prompt":"x"})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        output(response).await["data"][0]["b64_json"],
        STANDARD.encode(PNG)
    );
    assert_eq!(*seen.lock().unwrap(), vec!["account-fixture", "account-b"]);
    let sources = state.sources.read().await;
    assert!(sources.iter().all(|runtime| {
        runtime.health == "ready" && !crate::routing::official_exhausted(runtime, &sources)
    }));
    task.abort();
}
#[tokio::test]
async fn server_errors_are_not_retried_and_access_configuration_is_isolated() {
    let calls = Arc::new(AtomicUsize::new(0));
    let copy = calls.clone();
    let (dir, state, key, port, task) = setup(Router::new().route(
        "/codex/images/generations",
        post(move || {
            let count = copy.clone();
            async move {
                count.fetch_add(1, Ordering::Relaxed);
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }),
    ))
    .await;
    let response = images::router(state.clone())
        .oneshot(request(
            port,
            &key,
            "/v1/images/generations",
            Some(json!({"prompt":"x"})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 500);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let chatbot = management::dispatch(&state, "chatbot.key", json!({}))
        .await
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        management::dispatch(&state, "images.configure", json!({"key":chatbot}))
            .await
            .is_err()
    );
    assert!(
        management::dispatch(&state, "chatbot.configure", json!({"key":key}))
            .await
            .is_err()
    );
    let other = management::dispatch(&state, "chatbot.status", json!({}))
        .await
        .unwrap()["port"]
        .as_u64()
        .unwrap();
    assert!(
        management::dispatch(&state, "images.configure", json!({"port":other}))
            .await
            .is_err()
    );
    assert!(
        management::dispatch(&state, "chatbot.configure", json!({"port":port}))
            .await
            .is_err()
    );
    assert!(management::dispatch(
        &state,
        "images.configure",
        json!({"source_id":"not-official"})
    )
    .await
    .is_err());
    assert!(
        !std::fs::read_to_string(dir.path().join("image-access.json"))
            .unwrap()
            .contains("PRIVATE")
    );
    task.abort();
}

#[tokio::test]
async fn official_priority_selection_rate_limit_fallback_and_capacity_reservations() {
    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let limited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = calls.clone();
    let limit = limited.clone();
    let revoke_fallback = Arc::new(std::sync::Mutex::new(None::<Arc<AppState>>));
    let revoke = revoke_fallback.clone();
    let (_dir, state, key, port, task) = setup(Router::new().route(
        "/codex/images/generations",
        post(move |request: Request| {
            let seen = seen.clone();
            let limit = limit.clone();
            let revoke = revoke.clone();
            async move {
                let account = request.headers()["chatgpt-account-id"]
                    .to_str()
                    .unwrap()
                    .to_owned();
                seen.lock().unwrap().push(account.clone());
                if account == "fast" && limit.load(Ordering::Relaxed) {
                    let state = revoke.lock().unwrap().take();
                    if let Some(state) = state {
                        let _guard = state.routing_sync.lock().await;
                        state.remote.set_source_ids("image-key", Some(["fast".into()].into())).unwrap();
                    }
                    return StatusCode::TOO_MANY_REQUESTS.into_response();
                }
                Json(json!({"created":1,"data":[{"b64_json":STANDARD.encode(PNG)}]}))
                    .into_response()
            }
        }),
    ))
    .await;
    let mut fast = state.sources.read().await[0].source.clone();
    fast.id = "fast".into();
    fast.account_id = Some("fast".into());
    fast.priority = 0;
    state.sources.write().await.push(SourceRuntime::new(fast));
    crate::remote::prepare_test_key(&state, "image-key");
    let run = || {
        crate::remote::with_source_key(state.clone(), "image-key".into(), images::router(state.clone()).oneshot(request(
            port,
            &key,
            "/v1/images/generations",
            Some(json!({"prompt":"x"})),
        )))
    };
    assert_eq!(run().await.unwrap().status(), 200);
    assert_eq!(calls.lock().unwrap().as_slice(), ["fast"]);
    state.images.settings.lock().unwrap().source_id = Some("official".into());
    assert_eq!(run().await.unwrap().status(), 200);
    assert_eq!(calls.lock().unwrap().last().unwrap(), "account-fixture");
    state.images.settings.lock().unwrap().source_id = None;
    limited.store(true, Ordering::Relaxed);
    let start = calls.lock().unwrap().len();
    assert_eq!(run().await.unwrap().status(), 200);
    assert_eq!(&calls.lock().unwrap()[start..], ["fast", "account-fixture"]);
    // A restriction saved after submission applies to the 429 fallback as well.
    *revoke_fallback.lock().unwrap() = Some(state.clone());
    let start = calls.lock().unwrap().len();
    assert_eq!(run().await.unwrap().status(), 429);
    assert_eq!(&calls.lock().unwrap()[start..], ["fast"]);
    state.images.settings.lock().unwrap().source_id = Some("official".into());
    assert_eq!(run().await.unwrap().status(), 503);
    assert_eq!(calls.lock().unwrap().len(), start + 1);
    state.images.settings.lock().unwrap().source_id = None;
    state.remote.set_source_ids("image-key", None).unwrap();
    state.sources.write().await[1].source.enabled = false;
    state.sources.write().await[0].quota =
        json!({"windows":[{"name":"primary","used_percent":95}]});
    // Chat quota protection does not gate image generation.
    assert_eq!(run().await.unwrap().status(), 200);
    let source = state.sources.read().await[0].source.clone();
    let _text = state
        .affinity
        .reserve(Some("active-text"), &source, false, false, None)
        .unwrap();
    assert_eq!(run().await.unwrap().status(), 200);
    state.sources.write().await[0]
        .source
        .max_active_conversations = Some(1);
    let start = calls.lock().unwrap().len();
    assert_eq!(run().await.unwrap().status(), 503);
    assert_eq!(calls.lock().unwrap().len(), start);
    task.abort();
}
use axum::response::IntoResponse;

#[tokio::test]
async fn official_image_moderation_is_reported_to_local_clients_and_omp() {
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream_calls = calls.clone();
    let provider = Router::new().route("/codex/images/generations", post(move || {
        let calls = upstream_calls.clone();
        async move {
            calls.fetch_add(1, Ordering::Relaxed);
            (StatusCode::BAD_REQUEST, [("x-private-upstream", "secret")], Json(json!({
                "error": {
                    "type":"image_generation_user_error", "code":"moderation_blocked", "param":null,
                    "message":"Request rejected by the safety system. PRIVATE-OAUTH",
                    "details":{"upstream_token":"PRIVATE-OAUTH"}
                }
            })))
        }
    }));
    let (_dir, state, key, port, task) = setup(provider).await;
    let remote_key = public_key(&state).await;
    let local = images::router(state.clone()).oneshot(request(
        port, &key, "/v1/images/generations", Some(json!({"prompt":"fixture"})),
    )).await.unwrap();
    let omp = crate::remote::verified_device_router(state.clone()).oneshot(public_request(
        &remote_key, "/omp/v1/codex/responses", json!({
            "model":"text-model", "stream":true,
            "input":[{"role":"user","content":[{"type":"input_text","text":"fixture"}]}],
            "tools":[{"type":"image_generation","action":"generate","output_format":"png"}],
            "tool_choice":{"type":"image_generation"}
        }),
    )).await.unwrap();
    for response in [local, omp] {
        assert_eq!(response.status(), 400);
        assert!(!response.headers().contains_key("x-private-upstream"));
        assert_eq!(output(response).await, json!({"error":{
            "type":"image_generation_user_error", "code":"moderation_blocked",
            "message":"官方绘图请求被内容安全审核拦截。"
        }}));
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    task.abort();
}

#[tokio::test]
async fn image_error_feedback_is_saved_without_oauth_or_request_content() {
    let (_dir,state,key,port,task)=setup(Router::new().route("/codex/images/generations",post(||async {
        (StatusCode::BAD_REQUEST,Json(json!({"error":{"message":"invalid request","code":"invalid_image","details":{"reason":"unsupported size","access_token":"PRIVATE-OAUTH"}}})))
    }))).await;
    let response = images::router(state.clone())
        .oneshot(request(
            port,
            &key,
            "/v1/images/generations",
            Some(json!({"prompt":"PRIVATE-IMAGE-PROMPT"})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let record = &state.usage.summary(1).unwrap()["recent"][0];
    let detail = state
        .usage
        .detail(&json!({"attempt_id":record["attempt_id"]}))
        .unwrap();
    assert_eq!(detail["diagnostic"]["ingress"], "image");
    assert_eq!(detail["record"]["ingress"], "image");
    assert_eq!(detail["diagnostic"]["http_status"], 400);
    assert_eq!(detail["diagnostic"]["body_complete"], true);
    assert!(detail["diagnostic"]["body_text"]
        .as_str()
        .unwrap()
        .contains("unsupported size"));
    for private in [
        "PRIVATE-OAUTH",
        "PRIVATE-NATIVE-KEY",
        "PRIVATE-IMAGE-PROMPT",
        &key,
    ] {
        assert!(!detail.to_string().contains(private));
    }

    let remote_key = public_key(&state).await;
    let remote = crate::remote::verified_device_router(state.clone());
    for retain in [false, true] {
        if retain {
            state.enable_remote_error_retention();
        }
        let response = remote.clone().oneshot(public_request(&remote_key, "/omp/v1/codex/responses", json!({
            "model":"text-model", "stream":true,
            "input":[{"role":"user","content":[{"type":"input_text","text":"PRIVATE-IMAGE-PROMPT"}]}],
            "tools":[{"type":"image_generation","action":"generate","output_format":"png"}],
            "tool_choice":{"type":"image_generation"}
        }))).await.unwrap();
        assert_eq!(response.status(), 400);
        let usage = state.usage.summary(1).unwrap();
        let attempt_id = &usage["recent"][0]["attempt_id"];
        let detail = state.usage.detail(&json!({"attempt_id":attempt_id})).unwrap();
        assert_eq!(detail["record"]["ingress"], "omp");
        let diagnostic = &detail["diagnostic"];
        assert_eq!(diagnostic["http_status"], 400);
        if retain {
            assert_eq!(diagnostic["body_complete"], true);
            let feedback: Value = serde_json::from_str(diagnostic["body_text"].as_str().unwrap()).unwrap();
            assert_eq!(feedback["error"]["code"], "invalid_image");
            assert_eq!(feedback["error"]["details"]["reason"], "unsupported size");
            assert_eq!(feedback["error"]["details"]["access_token"], "[已隐藏]");
        } else {
            assert_eq!(diagnostic["body_text"], "");
        }
        for private in ["PRIVATE-OAUTH", "PRIVATE-IMAGE-PROMPT", &remote_key] {
            assert!(!detail.to_string().contains(private));
        }
    }
    task.abort();
}

#[tokio::test]
async fn shared_omp_key_generates_and_edits_native_formats_with_image_usage_despite_exhausted_chat() {
    const FULL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=";
    const FULL_WEBP: &str = "UklGRiIAAABXRUJQVlA4IBYAAAAwAQCdASoBAAEADsD+JaQAA3AAAAAA";
    let threads = Arc::new(std::sync::Mutex::new(Vec::new()));
    let upstream_threads = threads.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let (_dir, state, image_key, _, task) = setup(Router::new().fallback(move |request: Request| {
        let calls = seen.clone();
        let threads = upstream_threads.clone();
        async move {
            calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(request.headers()["authorization"], "Bearer PRIVATE-OAUTH");
            let thread = request.headers()["thread-id"].to_str().unwrap().to_owned();
            assert_eq!(request.headers()["session_id"], "parent-cache");
            assert_ne!(thread, "parent-cache");
            threads.lock().unwrap().push(thread);
            let edit = request.uri().path().ends_with("/edits");
            let value: Value = serde_json::from_slice(&to_bytes(request.into_body(), 16 * 1024 * 1024).await.unwrap()).unwrap();
            assert_eq!(value["model"], "gpt-image-2");
            assert_eq!(value["prompt"], "draw fixture");
            if edit {
                assert_eq!(value["images"].as_array().unwrap().len(), 2);
                let large = value["images"][0]["image_url"].as_str().unwrap().split_once(',').unwrap().1;
                assert!(STANDARD.decode(large).unwrap().len() > 2 * 1024 * 1024);
                assert_eq!(value["images"][1]["image_url"], format!("data:image/png;base64,{FULL_PNG}"));
            } else {
                assert!(value.get("images").is_none());
            }
            let encoded = if value["output_format"] == "webp" && edit { FULL_WEBP } else { FULL_PNG };
            Json(json!({"created":7,"data":[{"b64_json":encoded,"revised_prompt":"draw fixture"}],
                "usage":{"input_tokens":12,"output_tokens":34,"total_tokens":46,
                    "input_tokens_details":{"image_tokens":8,"text_tokens":4}},
                "private_field":"PRIVATE-OAUTH"}))
        }
    })).await;
    {
        let mut sources = state.sources.write().await;
        sources[0].health = "exhausted".into();
        sources[0].quota_exhausted = true;
        sources[0].quota = json!({"windows":[{"name":"primary","used_percent":100}]});
        sources[0].cooldown_until = Some(crate::model::now() + 3600);
    }
    let key = state.chatbot.key().unwrap()["key"].as_str().unwrap().to_owned();
    let port = state.chatbot.port().unwrap();
    *state.model_policies.write().await = serde_json::from_value::<Vec<crate::model_policy::ModelPolicy>>(json!([
        {"model":"text-model","source_ids":[],"clients":[]},
        {"model":"gpt-image-2","source_ids":["official"],"clients":["omp"]}
    ])).unwrap().into();
    let image_port = state.images.port().unwrap();
    let hidden = images::router(state.clone()).oneshot(request(image_port, &image_key, "/v1/models", None)).await.unwrap();
    assert_eq!(output(hidden).await["data"], json!([]));
    let forbidden = images::router(state.clone()).oneshot(request(image_port, &image_key,
        "/v1/images/generations", Some(json!({"prompt":"not submitted"})))).await.unwrap();
    assert_eq!(forbidden.status(), StatusCode::BAD_REQUEST);
    assert_eq!(output(forbidden).await["error"]["code"], "model_not_enabled_for_client");
    let mut large = PNG.to_vec();
    large.resize(2 * 1024 * 1024 + 1, 0);
    let remote_key = public_key(&state).await;
    state.enable_remote_error_retention();
    for (edit, stream, format, path, remote) in [
        (false, true, "png", "/omp/v1/responses", false),
        (true, false, "png", "/omp/v1/responses", false),
        (false, false, "webp", "/omp/v1/codex/responses", false),
        (true, true, "webp", "/omp/v1/codex/responses", false),
        (true, false, "webp", "/omp/v1/codex/responses", false),
        (true, true, "webp", "/omp/v1/codex/responses", true),
    ] {
        let actual_format = if format == "webp" && edit { "webp" } else { "png" };
        let encoded = if actual_format == "webp" { FULL_WEBP } else { FULL_PNG };
        let mut content = vec![json!({"type":"input_text","text":"draw fixture"})];
        if edit {
            content.push(json!({"type":"input_image","image_url":format!("data:image/png;base64,{}", STANDARD.encode(&large))}));
            content.push(json!({"type":"input_image","image_url":format!("data:image/png;base64,{FULL_PNG}")}));
        }
        let body = json!({"model":"text-model","store":false,"stream":stream,
            "tools":[{"type":"image_generation","action":if edit {"edit"} else {"generate"},"output_format":format,"size":"1024x1024"}],
            "tool_choice":{"type":"image_generation"},"input":[{"role":"user","content":content}],
            "client_metadata":{"codexpress_session_id":"image-real-session"}});
        let (router, mut req) = if remote {
            (crate::remote::verified_device_router(state.clone()), public_request(&remote_key, path, body.clone()))
        } else {
            (crate::chatbot::router(state.clone()), request(port, &key, path, Some(body.clone())))
        };
        req.headers_mut().insert("session_id", "parent-cache".parse().unwrap());
        let response = router.oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["x-codexpress-source-id"], state.sources.read().await[0].source.id);
        assert_eq!(response.headers()["x-codexpress-source-identity"], state.sources.read().await[0].source.identity());
        let result = if stream {
            assert_eq!(response.headers()["content-type"], "text/event-stream");
            let text = String::from_utf8(to_bytes(response.into_body(), 1024 * 1024).await.unwrap().to_vec()).unwrap();
            let events: Vec<Value> = text.lines().filter_map(|line| line.strip_prefix("data: "))
                .filter(|data| *data != "[DONE]").map(|data| serde_json::from_str(data).unwrap()).collect();
            assert_eq!(events[0]["type"], "response.output_item.done");
            assert_eq!(events[0]["item"]["result"], encoded);
            assert_eq!(events[1]["type"], "response.completed");
            events[1]["response"].clone()
        } else { output(response).await };
        assert_eq!(result["model"], "gpt-image-2");
        assert_eq!(result["tools"][0]["model"], "gpt-image-2");
        assert_eq!(result["output"][0]["type"], "image_generation_call");
        assert_eq!(result["output"][0]["result"], encoded);
        assert_eq!(result["output"][0]["output_format"], actual_format);
        assert_eq!(result["usage"]["input_tokens_details"]["image_tokens"], 8);
        assert!(!result.to_string().contains("PRIVATE"));
        let wrong_key = crate::chatbot::router(state.clone())
            .oneshot(request(port, &image_key, "/omp/v1/responses", Some(body))).await.unwrap();
        assert_eq!(wrong_key.status(), 401);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 6);
    {
        let threads = threads.lock().unwrap();
        assert_eq!(threads.len(), 6);
        assert!(threads[..5].iter().all(|thread| thread == &threads[0]));
        assert_ne!(threads[5], threads[0]);
    }
    let sources = state.sources.read().await;
    assert_eq!(sources[0].health, "exhausted");
    assert!(sources[0].quota_exhausted);
    drop(sources);
    let usage = state.usage.summary(1).unwrap();
    assert_eq!(usage["recent"][0]["model"], "gpt-image-2");
    assert!(usage["recent"].as_array().unwrap().iter().all(|record| record["ingress"] == "omp"));
    let detail = state.usage.detail(&json!({"attempt_id":usage["recent"][0]["attempt_id"]})).unwrap();
    assert_eq!(detail["diagnostic"]["ingress"], "omp");
    assert_eq!(detail["diagnostic"]["body_text"], "");
    assert_eq!(usage["recent"][0]["input_tokens"], 12);
    assert_eq!(usage["recent"][0]["output_tokens"], 34);
    assert_eq!(state.inflight.load(Ordering::Relaxed), 0);
    task.abort();
}

#[tokio::test]
async fn native_images_share_validation_switch_selection_and_isolated_rate_limits() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let (_dir, state, _, _, task) = setup(Router::new().fallback(move || {
        seen.fetch_add(1, Ordering::Relaxed);
        async { (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":{"code":"usage_limit_reached"}}))) }
    })).await;
    let key = state.chatbot.key().unwrap()["key"].as_str().unwrap().to_owned();
    let port = state.chatbot.port().unwrap();
    let body = json!({"model":"text-model","stream":true,
        "tools":[{"type":"image_generation","action":"generate","output_format":"png"}],
        "tool_choice":{"type":"image_generation"},
        "input":[{"role":"user","content":[{"type":"input_text","text":"draw"}]}]});
    let router = crate::chatbot::router(state.clone());
    for (policy, expected) in [
        (json!({"model":"gpt-image-2","clients":["images"]}), StatusCode::BAD_REQUEST),
        (json!({"model":"gpt-image-2","clients":["omp"],"source_ids":[]}), StatusCode::SERVICE_UNAVAILABLE),
    ] {
        *state.model_policies.write().await = serde_json::from_value::<Vec<crate::model_policy::ModelPolicy>>(json!([policy])).unwrap().into();
        let response = router.clone().oneshot(request(port, &key, "/omp/v1/responses", Some(body.clone()))).await.unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::BAD_REQUEST {
            assert_eq!(output(response).await["error"]["code"], "model_not_enabled_for_client");
        }
        let binding = management::dispatch(&state, "omp.binding", json!({})).await.unwrap();
        assert!(!binding["models"].as_array().unwrap().iter().any(|model| model["id"] == "gpt-image-2"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
    *state.model_policies.write().await = Arc::from([]);
    crate::remote::prepare_test_key(&state, "omp-key");
    state.remote.set_source_ids("omp-key", Some(Default::default())).unwrap();
    let blocked = crate::remote::with_source_key(state.clone(), "omp-key".into(),
        router.clone().oneshot(request(port, &key, "/omp/v1/responses", Some(body.clone())))).await.unwrap();
    assert_eq!(blocked.status(), 503);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let entries = crate::remote::with_source_key(state.clone(), "omp-key".into(),
        crate::model_catalog::enabled_models_for_user(&state, None)).await.unwrap();
    assert!(!entries.iter().any(|entry| entry["id"] == images::MODEL));
    let limited = router.clone().oneshot(request(port, &key, "/omp/v1/responses", Some(body.clone()))).await.unwrap();
    assert_eq!(limited.status(), 429);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(state.sources.read().await[0].health, "ready");
    assert!(!state.sources.read().await[0].quota_exhausted);
    for invalid in [
        { let mut value = body.clone(); value["tools"][0]["output_format"] = json!("gif"); value },
        { let mut value = body.clone(); value["tools"][0]["action"] = json!("edit"); value },
        { let mut value = body.clone(); value["input"][0]["content"].as_array_mut().unwrap()
            .push(json!({"type":"input_image","image_url":"https://example.invalid/image.png"})); value },
    ] {
        let response = router.clone().oneshot(request(port, &key, "/omp/v1/responses", Some(invalid))).await.unwrap();
        assert_eq!(response.status(), 400);
    }
    state.images.settings.lock().unwrap().source_id = Some("missing".into());
    let unavailable = router.clone().oneshot(request(port, &key, "/omp/v1/responses", Some(body.clone()))).await.unwrap();
    assert_eq!(unavailable.status(), 503);
    let before = crate::omp_ingress::budgets_revision(&state).await;
    let listener_before = state.images.status().await.unwrap();
    assert!(images::configure_gateway(&state, false, Some("missing")).await.is_err());
    assert_eq!(state.images.settings().unwrap().source_id.as_deref(), Some("missing"));
    assert_eq!(images::configure_gateway(&state, false, Some("official")).await.unwrap(),
        json!({"enabled":false,"source_id":"official","model":"gpt-image-2"}));
    assert_ne!(crate::omp_ingress::budgets_revision(&state).await, before);
    let listener_after = state.images.status().await.unwrap();
    assert_eq!(listener_before["port"], listener_after["port"]);
    assert_eq!(listener_before["running"], listener_after["running"]);
    let saved: Value = serde_json::from_slice(&std::fs::read(&state.images.path).unwrap()).unwrap();
    assert_eq!(saved["source_id"], "official");
    assert_eq!(saved["enabled"], false);
    let disabled = router.oneshot(request(port, &key, "/omp/v1/responses", Some(body))).await.unwrap();
    assert_eq!(disabled.status(), 503);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    task.abort();
}
