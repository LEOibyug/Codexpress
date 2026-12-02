use codexpress_gateway::{management, model::AppState, routing};
use serde_json::{json, Value};

#[tokio::test]
async fn upstream_retry_settings_default_and_invalid_edits_are_transactional() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().into(), 0, "fixture".into()).unwrap();
    management::dispatch(&state, "sync", json!({"sources":[]}))
        .await
        .unwrap();
    let status = management::dispatch(&state, "status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["upstream_attempts"], 3);
    assert_eq!(status["upstream_retry_delay_seconds"], 3);
    assert_eq!(status["source_cooldown_enabled"], true);
    management::dispatch(
        &state,
        "sync",
        json!({"sources":[],"upstream_attempts":1,"upstream_retry_delay_seconds":0,"source_cooldown_enabled":false}),
    )
    .await
    .unwrap();
    for (key, values) in [
        (
            "upstream_attempts",
            vec![
                json!(0),
                json!(11),
                json!(-1),
                json!(1.5),
                json!("3"),
                json!(null),
            ],
        ),
        (
            "upstream_retry_delay_seconds",
            vec![json!(-1), json!(301), json!(0.5), json!("3"), json!(null)],
        ),
        ("source_cooldown_enabled", vec![json!(1), json!("false"), json!(null)]),
    ] {
        for value in values {
            let mut payload = json!({"sources":[]});
            payload[key] = value;
            assert!(management::dispatch(&state, "sync", payload).await.is_err());
            let status = management::dispatch(&state, "status", json!({}))
                .await
                .unwrap();
            assert_eq!(status["upstream_attempts"], 1);
            assert_eq!(status["upstream_retry_delay_seconds"], 0);
            assert_eq!(status["source_cooldown_enabled"], false);
        }
    }
    management::dispatch(
        &state,
        "sync",
        json!({"sources":[],"upstream_attempts":10,"upstream_retry_delay_seconds":300}),
    )
    .await
    .unwrap();
    let status = management::dispatch(&state, "status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["upstream_attempts"], 10);
    assert_eq!(status["upstream_retry_delay_seconds"], 300);
    // An older client syncing unrelated changes must not undo the operator's choice.
    assert_eq!(status["source_cooldown_enabled"], false);
}

#[tokio::test]
async fn management_sync_is_transactional_and_does_not_expose_secrets_in_status() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().to_owned(), 17863, "local-test-key".into()).unwrap();
    let valid = json!({"id":"source-a","name":"API A","kind":"api","base_url":"https://example.com/v1","enabled":true,"priority":0,"proxy":{"mode":"direct"},"secret":{"api_key":"PRIVATE-API-SECRET"}});
    management::dispatch(
        &state,
        "sync",
        json!({"sources":[valid.clone()],"mode":"auto"}),
    )
    .await
    .unwrap();
    let status = management::dispatch(&state, "status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["sources"][0]["id"], "source-a");
    assert_eq!(status["official_low_quota_percent"], 10);
    assert_eq!(status["idle_return_minutes"], 5);
    assert_eq!(status["load_balance"], false);
    for invalid in [json!(1), json!("false"), json!(null)] {
        assert!(
            management::dispatch(&state, "sync", json!({"sources":[],"load_balance":invalid}))
                .await
                .is_err()
        );
        assert_eq!(state.sources.read().await.len(), 1);
        assert!(!state.settings.read().await.load_balance);
    }
    management::dispatch(
        &state,
        "sync",
        json!({"sources":[valid.clone()],"mode":"auto","load_balance":true}),
    )
    .await
    .unwrap();
    assert_eq!(
        management::dispatch(&state, "status", json!({}))
            .await
            .unwrap()["load_balance"],
        true
    );
    for invalid in [json!(-1), json!(0.5), json!(10081), json!("30")] {
        assert!(management::dispatch(
            &state,
            "sync",
            json!({"sources":[],"idle_return_minutes":invalid})
        )
        .await
        .is_err());
        assert_eq!(state.sources.read().await.len(), 1);
        assert_eq!(state.settings.read().await.idle_return_minutes, 5);
    }
    assert!(management::dispatch(
        &state,
        "sync",
        json!({"sources":[],"official_low_quota_percent":0})
    )
    .await
    .is_err());
    assert_eq!(state.sources.read().await.len(), 1);
    assert!(!status.to_string().contains("PRIVATE-API-SECRET"));
    let mut invalid = valid;
    invalid["proxy"] = json!({"mode":"explicit","url":"http://user:PRIVATE-PROXY@localhost:1"});
    assert!(
        management::dispatch(&state, "sync", json!({"sources":[invalid],"mode":"auto"}))
            .await
            .is_err()
    );
    assert_eq!(state.sources.read().await[0].source.proxy.mode, "direct");
    assert!(!management::dispatch(&state, "credentials", json!({}))
        .await
        .unwrap()
        .to_string()
        .contains("PRIVATE-API-SECRET"));
}

#[tokio::test]
async fn official_refresh_generation_cannot_be_overwritten_by_stale_ui_sync() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().to_owned(), 17863, "local-test-key".into()).unwrap();
    let source = json!({"id":"official-a","name":"Official","kind":"official","base_url":"https://chatgpt.com/backend-api/codex","enabled":true,"priority":0,"proxy":{"mode":"explicit","url":"http://127.0.0.1:7890"},"account_id":"account-fixture","secret":{"access_token":"old-access","refresh_token":"old-refresh"}});
    management::dispatch(
        &state,
        "sync",
        json!({"sources":[source.clone()],"mode":"auto"}),
    )
    .await
    .unwrap();
    state.sources.write().await[0].source.secret =
        json!({"access_token":"new-access","refresh_token":"new-refresh","generation":2});
    let response = management::dispatch(&state, "sync", json!({"sources":[source],"mode":"auto"}))
        .await
        .unwrap();
    assert_eq!(
        response["updated_secrets"][0]["secret"]["refresh_token"],
        "new-refresh"
    );
    assert_eq!(state.sources.read().await[0].source.secret["generation"], 2);
    let mut changed_proxy = source;
    changed_proxy["proxy"] = json!({"mode":"explicit","url":"http://127.0.0.1:7891"});
    changed_proxy["secret"] = json!({});
    changed_proxy["account_id"] = serde_json::Value::Null;
    management::dispatch(&state, "sync", json!({"sources":[changed_proxy]})).await.unwrap();
    assert!(state.sources.read().await[0].source.secret.get("refresh_token").is_none());
    let stored = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|p| std::fs::read(p.unwrap().path()).unwrap())
        .collect::<Vec<_>>();
    for data in stored {
        assert!(!data.windows(11).any(|s| s == b"new-refresh"));
    }
}

#[tokio::test]
async fn changing_api_identity_invalidates_prior_server_state_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().to_owned(), 17863, "local-test-key".into()).unwrap();
    let mut source = json!({"id":"api-a","name":"API","kind":"api","base_url":"https://a.example/v1","enabled":true,"priority":0,"proxy":{"mode":"direct"},"secret":{"api_key":"key-a"}});
    management::dispatch(
        &state,
        "sync",
        json!({"sources":[source.clone()],"mode":"auto"}),
    )
    .await
    .unwrap();
    state
        .bindings
        .lock()
        .await
        .insert("old-response".into(), "api-a".into());
    source["base_url"] = json!("https://b.example/v1");
    management::dispatch(&state, "sync", json!({"sources":[source],"mode":"auto"}))
        .await
        .unwrap();
    assert!(state.bindings.lock().await.get("old-response").is_none());
}

fn official_source(id: &str, account: Option<&str>) -> Value {
    json!({
        "id":id,"name":id,"kind":"official",
        "base_url":"https://chatgpt.com/backend-api/codex","enabled":true,"priority":0,
        "proxy":{"mode":"explicit","url":"http://127.0.0.1:9"},
        "account_id":account,"secret":{"access_token":"fixture","account_id":account}
    })
}

#[tokio::test]
async fn disabling_source_cooldown_releases_timers_but_not_hard_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().into(), 0, "fixture".into()).unwrap();
    let mut sources: Vec<_> = ["http", "proxy", "permanent-proxy", "auth", "quota", "disabled"]
        .into_iter()
        .map(|id| json!({
            "id":id,"name":id,"kind":"api","base_url":"https://example.com/v1",
            "enabled":id != "disabled","priority":0,"secret":{"api_key":"fixture"},
            "proxy":{"mode":"explicit","url":"http://127.0.0.1:9"}
        }))
        .collect();
    sources.push(official_source("official", Some("account-a")));
    let mut payload = json!({"sources":sources,"load_balance":true});
    management::dispatch(&state, "sync", payload.clone()).await.unwrap();
    for (id, status) in [("http", 429), ("proxy", 0), ("permanent-proxy", 0), ("auth", 401)] {
        routing::mark_failure(&state, id, status, None).await;
    }
    // A proxy error without a deadline is not temporary.
    state.sources.write().await[2].cooldown_until = None;
    let quota = state.sources.read().await[4].source.clone();
    routing::mark_rejection(&state, &quota, Some("insufficient_quota"), Some(3600)).await;
    let official = state.sources.read().await[6].source.clone();
    routing::mark_rejection(&state, &official, Some("usage_limit_reached"), None).await;
    routing::mark_failure(&state, &official.id, 0, None).await;
    assert!(routing::candidates(&state, "m", None).await.is_empty());

    payload["source_cooldown_enabled"] = json!(false);
    management::dispatch(&state, "sync", payload.clone()).await.unwrap();
    // A later transient result must not overwrite a permanent restriction.
    routing::mark_failure(&state, "auth", 503, None).await;
    let status = management::status(&state).await.unwrap();
    assert_eq!(status["source_cooldown_enabled"], false);
    for source in &status["sources"].as_array().unwrap()[..2] {
        assert_eq!(source["health"], "ready");
        assert!(source["cooldown_until"].is_null());
        assert!(source["last_error"].is_null());
    }
    assert_eq!(status["sources"][2]["health"], "proxy_error");
    assert_eq!(status["sources"][3]["health"], "auth_required");
    assert_eq!(status["sources"][4]["health"], "exhausted");
    assert!(status["sources"][4]["cooldown_until"].is_u64());
    assert_eq!(status["sources"][6]["health"], "exhausted");
    let candidates = routing::candidates(&state, "m", None).await;
    assert_eq!(candidates.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["http", "proxy"]);
    routing::mark_failure(&state, "http", 401, None).await;
    assert_eq!(management::status(&state).await.unwrap()["sources"][0]["health"], "auth_required");

    payload["source_cooldown_enabled"] = json!(true);
    management::dispatch(&state, "sync", payload).await.unwrap();
    let candidates = routing::candidates(&state, "m", None).await;
    assert_eq!(candidates.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["proxy"]);
    routing::mark_failure(&state, "proxy", 429, None).await;
    assert!(routing::candidates(&state, "m", None).await.is_empty());
}

#[tokio::test]
async fn duplicate_official_accounts_are_rejected_before_any_sync_publication() {
    use std::sync::atomic::Ordering;

    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().into(), 0, "fixture".into()).unwrap();
    let original = official_source("official-a", Some("account-a"));
    let held = json!({"id":"held","name":"Held","kind":"api","base_url":"https://api.example/v1","enabled":true,"priority":1,"proxy":{"mode":"direct"},"secret":{"api_key":"fixture-api"}});
    management::dispatch(&state, "sync", json!({"sources":[original.clone(),held]}))
        .await
        .unwrap();
    let held = state.sources.read().await[1].source.clone();
    let mut lease = state
        .affinity
        .reserve(Some("retained"), &held, false, false, None)
        .unwrap();
    lease.commit().unwrap();
    drop(lease);
    state
        .bindings
        .lock()
        .await
        .insert("response".into(), "held".into());
    let revision = state.routing_revision.load(Ordering::Acquire);
    let budget_revision = management::dispatch(&state, "omp.budgets.revision", json!({})).await.unwrap();

    for account_location in ["metadata", "credential", "both"] {
        let mut duplicate = official_source("official-copy", Some("account-a"));
        duplicate["enabled"] = json!(false);
        duplicate["base_url"] = json!("https://chatgpt.com/backend-api/codex/");
        duplicate["proxy"]["url"] = json!("http://127.0.0.1:10");
        if account_location == "credential" {
            duplicate["account_id"] = Value::Null;
        } else if account_location == "metadata" {
            duplicate["secret"]["account_id"] = Value::Null;
        }
        let result = management::dispatch(
            &state,
            "sync",
            json!({"sources":[original.clone(),duplicate],"load_balance":true,
                "model_compaction":[{"model":"m","auto_compact_token_limit":100,"context_window":1000}]}),
        )
        .await;
        assert!(result.is_err());
        let sources = state.sources.read().await;
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[1].source.id, "held");
        let active: Vec<_> = sources.iter().map(|r| r.source.clone()).collect();
        assert_eq!(
            state.affinity.preferred("retained", &active).as_deref(),
            Some("held")
        );
        assert_eq!(
            state
                .bindings
                .lock()
                .await
                .get("response")
                .map(String::as_str),
            Some("held")
        );
        assert_eq!(state.routing_revision.load(Ordering::Acquire), revision);
        assert_eq!(management::dispatch(&state, "omp.budgets.revision", json!({})).await.unwrap(), budget_revision);
        assert!(!state.settings.read().await.load_balance);
    }
}

#[tokio::test]
async fn official_uniqueness_uses_credentials_preserved_after_stale_ui_sync() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().into(), 0, "fixture".into()).unwrap();
    let original = official_source("official-a", Some("account-a"));
    management::dispatch(&state, "sync", json!({"sources":[original.clone()]}))
        .await
        .unwrap();
    let mut stale = original;
    stale["account_id"] = json!("outdated-metadata");
    stale["secret"]["account_id"] = json!("outdated-secret");
    stale["secret"]["access_token"] = json!("outdated-token");
    let duplicate = official_source("official-copy", Some("account-a"));
    assert!(
        management::dispatch(&state, "sync", json!({"sources":[stale.clone(),duplicate]}))
            .await
            .is_err()
    );
    assert_eq!(state.sources.read().await.len(), 1);
    management::dispatch(&state, "sync", json!({"sources":[stale]}))
        .await
        .unwrap();
    let sources = state.sources.read().await;
    assert_eq!(sources[0].source.account_id.as_deref(), Some("account-a"));
    assert_eq!(sources[0].source.secret["access_token"], "fixture");
}

#[tokio::test]
async fn official_conflicting_or_unidentified_credentials_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().into(), 0, "fixture".into()).unwrap();
    let mut conflicting = official_source("conflicting", Some("account-a"));
    conflicting["secret"]["account_id"] = json!("account-b");
    let unidentified = official_source("unknown", None);
    for invalid in [conflicting, unidentified] {
        assert!(
            management::dispatch(&state, "sync", json!({"sources":[invalid]}))
                .await
                .is_err()
        );
        assert!(state.sources.read().await.is_empty());
    }
}

#[tokio::test]
async fn distinct_official_accounts_and_empty_drafts_do_not_restrict_api_sources() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(dir.path().into(), 0, "fixture".into()).unwrap();
    let first = official_source("official-a", Some("account-a"));
    let mut second = official_source("official-b", Some("account-b"));
    second["account_id"] = Value::Null;
    let mut draft = official_source("draft-a", None);
    draft["secret"] = json!({});
    let mut another_draft = draft.clone();
    another_draft["id"] = json!("draft-b");
    another_draft["account_id"] = json!(" ");
    let api = json!({"id":"api-a","name":"API","kind":"api","account_id":"account-a","base_url":"https://api.example/v1","enabled":true,"priority":1,"proxy":{"mode":"direct"},"secret":{"api_key":"same-api-key","account_id":"unrelated"}});
    let mut another_api = api.clone();
    another_api["id"] = json!("api-b");
    management::dispatch(
        &state,
        "sync",
        json!({"sources":[first,second,draft,another_draft,api,another_api]}),
    )
    .await
    .unwrap();
    let candidates = routing::candidates(&state, "fixture-model", None).await;
    let mut ids: Vec<_> = candidates.iter().map(|source| source.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["api-a", "api-b", "official-a", "official-b"]);
    let sources = state.sources.read().await;
    assert_eq!(sources.len(), 6);
    assert!(sources
        .iter()
        .filter(|r| r.source.id.starts_with("draft-"))
        .all(|r| r.health == "auth_required"));
}
