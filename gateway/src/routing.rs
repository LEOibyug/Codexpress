mod health;
pub mod manual;
pub(crate) use health::mark_upstream_failure;
pub use health::{mark_auth_preflight_failure, mark_failure, mark_ready, mark_rejection};
pub(crate) mod priority;

use crate::{model::{now, AppState, Source}, model_policy::{self, ClientKind}};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn notify_quotas(state: &Arc<AppState>, sources: &[crate::model::SourceRuntime]) {
    let mut seen = std::collections::HashSet::new();
    for runtime in sources.iter().filter(|r| r.source.kind == "official") {
        let identity = runtime.source.identity();
        if !seen.insert(identity.clone()) {
            continue;
        }
        let remaining = account_remaining(runtime, sources);
        let exhausted = official_exhausted(runtime, sources);
        if exhausted || remaining.is_some_and(|v| v > 0.0) {
            state
                .notifications
                .quota(&identity, &runtime.source.name, exhausted);
        }
    }
}

pub async fn candidates(state: &Arc<AppState>, model: &str, binding: Option<&str>) -> Vec<Source> {
    candidates_with_session(state, ClientKind::Codex, model, binding, None).await
}
pub async fn candidates_with_session(
    state: &Arc<AppState>,
    _client: ClientKind,
    model: &str,
    binding: Option<&str>,
    session: Option<&str>,
) -> Vec<Source> {
    // An empty model also serves discovery requests, which do not take a
    // conversation slot. Generation always rechecks capacity during reserve.
    candidate_sources(state, model, binding, session, !model.is_empty()).await
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RecoveryWait {
    Ready,
    TimedOut { retry_after: u64 },
    Unavailable,
}

enum RecoveryReadiness {
    Ready,
    Waiting(u64),
    Blocked,
}

#[derive(Clone, Copy)]
pub(crate) struct RecoveryOrigin<'a> {
    pub source_id: &'a str,
    pub identity: Option<&'a str>,
}

/// Wait only for transient admission failures. No inference or health mutation
/// happens here, and no state lock is retained across a timer wait.
pub(crate) async fn wait_for_recovery(
    state: &Arc<AppState>,
    _client: ClientKind,
    model: &str,
    binding: Option<&str>,
    session: Option<&str>,
    origin: Option<RecoveryOrigin<'_>>,
    deadline: tokio::time::Instant,
) -> RecoveryWait {
    loop {
        let snapshot = tokio::time::timeout_at(
            deadline,
            recovery_readiness(state, model, binding, session, origin),
        )
        .await;
        let retry_after = match snapshot {
            Ok(RecoveryReadiness::Ready) => return RecoveryWait::Ready,
            Ok(RecoveryReadiness::Blocked) => return RecoveryWait::Unavailable,
            Ok(RecoveryReadiness::Waiting(seconds)) => seconds,
            Err(_) => return RecoveryWait::TimedOut { retry_after: 1 },
        };
        let timestamp = tokio::time::Instant::now();
        if timestamp >= deadline {
            return RecoveryWait::TimedOut { retry_after };
        }
        tokio::time::sleep_until((timestamp + std::time::Duration::from_millis(250)).min(deadline))
            .await;
    }
}

async fn recovery_readiness(
    state: &Arc<AppState>,
    model: &str,
    binding: Option<&str>,
    session: Option<&str>,
    origin: Option<RecoveryOrigin<'_>>,
) -> RecoveryReadiness {
    let settings = state.settings.read().await.clone();
    let policies = state.model_policies.read().await.clone();
    let runtimes = state.sources.read().await;
    let bound_id = if let Some(binding) = binding {
        match state.bindings.lock().await.get(binding).cloned() {
            Some(id) => Some(id),
            // A confirmed legacy credential can establish the origin of opaque
            // state that has never been observed by this gateway.
            None if origin.is_some() => None,
            None => return RecoveryReadiness::Blocked,
        }
    } else {
        None
    };
    let timestamp = now();
    let mut retry_after: Option<u64> = None;
    for runtime in runtimes.iter() {
        let source = &runtime.source;
        if !source.enabled
            || !source.has_credentials()
            || !model_policy::source_allowed(&policies, model, &source.id)
            || !(model.is_empty()
                || source.models.is_empty()
                || source.models.iter().any(|m| m == model))
            || bound_id.as_ref().is_some_and(|id| id != &source.id)
            || origin.is_some_and(|origin| {
                origin.source_id != source.id
                    || origin
                        .identity
                        .is_some_and(|identity| identity != source.identity())
            })
            || (settings.mode == "fixed" && settings.fixed_source_id.as_ref() != Some(&source.id))
            || official_exhausted(runtime, &runtimes)
        {
            continue;
        }
        let cooling = match runtime.health.as_str() {
            "ready" => 0,
            "cooldown" | "proxy_error" => match runtime.cooldown_until {
                Some(until) => until.saturating_sub(timestamp),
                None => continue,
            },
            _ => continue,
        };
        if cooling == 0 && state.affinity.capacity_available(session, source) {
            return RecoveryReadiness::Ready;
        }
        let seconds = cooling.max(1);
        retry_after = Some(retry_after.map_or(seconds, |previous| previous.min(seconds)));
    }
    retry_after.map_or(RecoveryReadiness::Blocked, RecoveryReadiness::Waiting)
}

/// Revalidate a source for a caller that already owns its capacity lease.
/// Anonymous leases have no reusable session key, so reserving the last slot
/// must not make this request reject its own source during preflight.
pub async fn source_is_eligible(state: &Arc<AppState>, _client: ClientKind, source: &Source, model: &str) -> bool {
    candidate_sources(state, model, None, None, false)
        .await
        .iter()
        .any(|candidate| candidate.id == source.id && candidate.identity() == source.identity())
}

/// Safe metadata for a rejected route, indexed by the current source order.
/// Keep values on this explicit allowlist: source and request strings are private.
pub(crate) async fn rejection_diagnostics(
    state: &Arc<AppState>,
    _client: ClientKind,
    model: &str,
    session: Option<&str>,
) -> Value {
    let settings = state.settings.read().await.clone();
    let runtimes = state.sources.read().await;
    let policies = state.model_policies.read().await.clone();
    let timestamp = now();
    Value::Array(
        runtimes
            .iter()
            .enumerate()
            .map(|(index, runtime)| {
                let source = &runtime.source;
                let health = match runtime.health.as_str() {
                    "ready" => "ready",
                    "cooldown" => "cooldown",
                    "proxy_error" => "proxy_error",
                    "exhausted" => "exhausted",
                    "auth_required" => "auth_required",
                    _ => "unknown",
                };
                json!({
                    "index":index,
                    "enabled":source.enabled,
                    "key_allowed":crate::remote::source_allowed(&source.id),
                    "model_supported":model_policy::source_allowed(&policies, model, &source.id)
                        && (model.is_empty() || source.models.is_empty()
                            || source.models.iter().any(|candidate| candidate == model)),
                    "fixed_selected":settings.mode != "fixed"
                        || settings.fixed_source_id.as_ref() == Some(&source.id),
                    "quota_available":account_remaining(runtime, &runtimes)
                        .is_none_or(|remaining| remaining > 0.0),
                    "capacity_available":state.affinity.capacity_available(session, source),
                    "health":health,
                    "remaining_cooldown_seconds":runtime.cooldown_until
                        .map_or(0, |until| until.saturating_sub(timestamp))
                })
            })
            .collect(),
    )
}

async fn candidate_sources(
    state: &Arc<AppState>,
    model: &str,
    binding: Option<&str>,
    session: Option<&str>,
    check_capacity: bool,
) -> Vec<Source> {
    let settings = state.settings.read().await.clone();
    let policies = state.model_policies.read().await.clone();
    // Identity updates clear bindings while holding sources.write. Read both
    // under the same lock order so an old binding cannot select a new identity.
    let runtimes = state.sources.read().await;
    let bound_id = if let Some(binding) = binding {
        // Unknown server state must never be guessed onto an unrelated source.
        match state.bindings.lock().await.get(binding).cloned() {
            Some(id) => Some(id),
            None => return Vec::new(),
        }
    } else {
        None
    };
    let timestamp = now();
    let mut sources: Vec<_> = runtimes
        .iter()
        .filter(|runtime| {
            let source = &runtime.source;
            source.enabled
                && source.has_credentials()
                && model_policy::source_allowed(&policies, model, &source.id)
                && (model.is_empty()
                    || source.models.is_empty()
                    || source.models.iter().any(|m| m == model))
                && bound_id.as_ref().is_none_or(|id| id == &source.id)
                && (settings.mode != "fixed"
                    || settings.fixed_source_id.as_ref() == Some(&source.id))
                && !official_exhausted(runtime, &runtimes)
                && (!check_capacity || state.affinity.capacity_available(session, source))
                && match runtime.health.as_str() {
                    "ready" => true,
                    "cooldown" | "proxy_error" | "exhausted" => runtime
                        .cooldown_until
                        .is_some_and(|until| until <= timestamp),
                    _ => false,
                }
        })
        .map(|r| r.source.clone())
        .collect();
    model_policy::sort_sources(&policies, model, &mut sources);
    if settings.load_balance && settings.mode == "auto" && binding.is_none()
        && !model_policy::has_custom_sources(&policies, model)
    {
        state.affinity.order_by_load(&mut sources);
    }
    if binding.is_none() {
        if let Some(preferred) = session.and_then(|key| state.affinity.preferred(key, &sources)) {
            sources.sort_by_key(|source| source.id != preferred);
        }
    }
    sources
}

/// Main account windows only. Additional model-specific pools must not disable
/// unrelated models. Unknown does not mean full or exhausted; known stale zero
/// remains blocked until an actual refresh confirms recovery.
pub fn remaining(runtime: &crate::model::SourceRuntime) -> Option<f64> {
    if runtime.source.kind != "official" {
        return None;
    }
    runtime.quota["windows"]
        .as_array()?
        .iter()
        .filter(|window| matches!(window["name"].as_str(), Some("primary" | "secondary")))
        .filter_map(|window| {
            window["used_percent"]
                .as_f64()
                .filter(|used| used.is_finite() && *used >= 0.0)
                .map(|used| (100.0 - used).clamp(0.0, 100.0))
        })
        .min_by(f64::total_cmp)
}
pub fn account_remaining(
    runtime: &crate::model::SourceRuntime,
    sources: &[crate::model::SourceRuntime],
) -> Option<f64> {
    if runtime.source.kind != "official" {
        return None;
    }
    account_windows(runtime, sources)
        .iter()
        .filter_map(|window| window["used_percent"].as_f64())
        .map(|used| (100.0 - used).clamp(0.0, 100.0))
        .min_by(f64::total_cmp)
}

/// Merge per-window observations, not whole snapshots: a newer partial result
/// must not discard another entry's still-valid exhausted weekly window.
pub fn account_quota_snapshot(
    runtime: &crate::model::SourceRuntime,
    sources: &[crate::model::SourceRuntime],
) -> Value {
    let mut quota = runtime.quota.as_object().cloned().unwrap_or_default();
    let mut windows: Vec<_> = runtime.quota["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| !matches!(w["name"].as_str(), Some("primary" | "secondary")))
        .cloned()
        .collect();
    windows.extend(account_windows(runtime, sources));
    quota.insert("windows".into(), Value::Array(windows));
    Value::Object(quota)
}

fn account_windows(
    runtime: &crate::model::SourceRuntime,
    sources: &[crate::model::SourceRuntime],
) -> Vec<Value> {
    let identity = runtime.source.identity();
    ["primary", "secondary"]
        .iter()
        .filter_map(|name| {
            let mut latest: Option<(u64, f64, Value)> = None;
            for candidate in sources.iter().filter(|candidate| {
                candidate.source.kind == "official" && candidate.source.identity() == identity
            }) {
                let Some(windows) = candidate.quota["windows"].as_array() else {
                    continue;
                };
                for window in windows.iter().filter(|window| window["name"] == *name) {
                    let fetched = window["observed_at"]
                        .as_u64()
                        .or_else(|| candidate.quota["fetched_at"].as_u64())
                        .unwrap_or(0);
                    let Some(used) = window["used_percent"]
                        .as_f64()
                        .filter(|used| used.is_finite() && *used >= 0.0)
                    else {
                        continue;
                    };
                    let remaining = (100.0 - used).clamp(0.0, 100.0);
                    if latest.as_ref().is_none_or(|(timestamp, value, _)| {
                        fetched > *timestamp || fetched == *timestamp && remaining < *value
                    }) {
                        let mut observed = window.clone();
                        observed["observed_at"] = json!(fetched);
                        latest = Some((fetched, remaining, observed));
                    }
                }
            }
            latest.map(|(_, _, window)| window)
        })
        .collect()
}

/// Exhausted subscription quota is a hard admission block, unlike a transient
/// cooldown. A stale zero stays blocked until an authenticated refresh recovers.
pub fn official_exhausted(
    runtime: &crate::model::SourceRuntime,
    sources: &[crate::model::SourceRuntime],
) -> bool {
    runtime.source.kind == "official"
        && (account_remaining(runtime, sources).is_some_and(|remaining| remaining <= 0.0)
            || sources.iter().any(|candidate| {
                candidate.source.kind == "official"
                    && candidate.source.identity() == runtime.source.identity()
                    && (candidate.quota_exhausted || candidate.health == "exhausted")
            }))
}

pub async fn reserve(
    state: &Arc<AppState>,
    source: &Source,
    session: Option<&str>,
    continuation: bool,
) -> Option<crate::affinity::RouteLease> {
    reserve_for_model(state, ClientKind::Codex, source, session, continuation, "").await
}

/// A planned return is separate from normal affinity: merely considering a
/// recovered source must not discard the last confirmed route or its context.
pub async fn reserve_idle_return(
    state: &Arc<AppState>,
    _client: ClientKind,
    model: &str,
    session: &str,
) -> Option<(Source, crate::affinity::RouteLease)> {
    let settings = state.settings.read().await.clone();
    let policies = state.model_policies.read().await.clone();
    let custom_sources = model_policy::has_custom_sources(&policies, model);
    if settings.mode != "auto" || (settings.load_balance && !custom_sources) || settings.idle_return_minutes == 0 {
        return None;
    }
    let sources = state.sources.read().await;
    let mut all: Vec<_> = sources.iter().filter(|r| crate::remote::source_allowed(&r.source.id))
        .map(|r| r.source.clone()).collect();
    model_policy::sort_sources(&policies, model, &mut all);
    let preferred = state.affinity.preferred(session, &all)?;
    let from = all.iter().find(|source| source.id == preferred)?;
    let from_rank = all.iter().position(|source| source.id == preferred)?;
    let mut targets: Vec<_> = sources.iter().filter(|runtime| {
        let source = &runtime.source;
        source.enabled
            && source.has_credentials() && model_policy::source_allowed(&policies, model, &source.id)
            && (if custom_sources {
                all.iter().position(|candidate| candidate.id == source.id).is_some_and(|rank| rank < from_rank)
            } else {
                source.priority < from.priority
            })
            && !official_exhausted(runtime, &sources)
            && (model.is_empty() || source.models.is_empty() || source.models.iter().any(|m| m == model))
            && (runtime.health == "ready" || matches!(runtime.health.as_str(), "cooldown" | "proxy_error" | "exhausted")
                && runtime.cooldown_until.is_some_and(|until| until <= now()))
            // Unlike first-time routing, reclaiming a working route requires
            // positive evidence of account recovery, including after restart.
            && (source.kind != "official" || account_remaining(runtime, &sources).is_some_and(|v| v > 0.0))
    }).collect();
    targets.sort_by_key(|runtime| all.iter().position(|source| source.id == runtime.source.id));
    for target in targets {
        let low = account_remaining(target, &sources)
            .is_some_and(|v| v <= f64::from(settings.official_low_quota_percent));
        if let Some(lease) = state.affinity.reserve_idle_return(
            session,
            from,
            &target.source,
            low,
            u64::from(settings.idle_return_minutes) * 60,
        ) {
            return Some((target.source.clone(), lease));
        }
    }
    None
}
pub async fn reserve_for_model(
    state: &Arc<AppState>,
    _client: ClientKind,
    source: &Source,
    session: Option<&str>,
    continuation: bool,
    model: &str,
) -> Option<crate::affinity::RouteLease> {
    reserve_model_with_policy(state, source, session, continuation, model, false).await
}

/// Used for a reconstructed context or probing an unbound upstream ID after
/// explicit rejection. The target still admits a new conversation; this authorizes leaving
/// the prior soft affinity without granting low-quota continuation privileges.
pub async fn reserve_context_handoff_for_model(
    state: &Arc<AppState>,
    _client: ClientKind,
    source: &Source,
    session: Option<&str>,
    model: &str,
) -> Option<crate::affinity::RouteLease> {
    reserve_model_with_policy(state, source, session, false, model, true).await
}

async fn reserve_model_with_policy(
    state: &Arc<AppState>,
    source: &Source,
    session: Option<&str>,
    continuation: bool,
    model: &str,
    allow_handoff: bool,
) -> Option<crate::affinity::RouteLease> {
    let settings = state.settings.read().await.clone();
    if !crate::remote::source_allowed(&source.id) {
        return None;
    }
    let policies = state.model_policies.read().await.clone();
    let sources = state.sources.read().await;
    let runtime = sources.iter().find(|runtime| {
        runtime.source.id == source.id
            && runtime.source.identity() == source.identity()
            && runtime.source.enabled
            && runtime.source.has_credentials()
            && model_policy::source_allowed(&policies, model, &runtime.source.id)
            && (model.is_empty()
                || runtime.source.models.is_empty()
                || runtime.source.models.iter().any(|m| m == model))
    })?;
    let eligible: Vec<_> = sources
        .iter()
        .filter(|runtime| {
            runtime.source.enabled
                && runtime.source.has_credentials()
                && model_policy::source_allowed(&policies, model, &runtime.source.id)
                && (model.is_empty()
                    || runtime.source.models.is_empty()
                    || runtime.source.models.iter().any(|m| m == model))
                && !official_exhausted(runtime, &sources)
                && (runtime.health == "ready"
                    || matches!(
                        runtime.health.as_str(),
                        "cooldown" | "proxy_error" | "exhausted"
                    ) && runtime.cooldown_until.is_some_and(|until| until <= now()))
        })
        .map(|runtime| runtime.source.clone())
        .collect();
    if settings.mode == "fixed" && settings.fixed_source_id.as_ref() != Some(&source.id) {
        return None;
    }
    if !matches!(runtime.health.as_str(), "ready")
        && !matches!(
            runtime.health.as_str(),
            "cooldown" | "proxy_error" | "exhausted"
        )
    {
        return None;
    }
    if runtime.health != "ready" && !runtime.cooldown_until.is_some_and(|until| until <= now()) {
        return None;
    }
    let remaining = account_remaining(runtime, &sources);
    if official_exhausted(runtime, &sources) {
        return None;
    }
    let low =
        remaining.is_some_and(|value| value <= f64::from(settings.official_low_quota_percent));
    state.affinity.reserve(
        session,
        &runtime.source,
        continuation,
        low,
        if !continuation && !allow_handoff && settings.mode == "auto" {
            Some(&eligible)
        } else {
            None
        },
    )
}

pub fn admission(
    state: &Arc<AppState>,
    runtime: &crate::model::SourceRuntime,
    sources: &[crate::model::SourceRuntime],
    threshold: u8,
) -> Value {
    admission_status(state, runtime, sources, threshold, false)
}

pub fn admission_with_settings(
    state: &Arc<AppState>,
    runtime: &crate::model::SourceRuntime,
    sources: &[crate::model::SourceRuntime],
    settings: &crate::model::RoutingSettings,
) -> Value {
    admission_status(
        state,
        runtime,
        sources,
        settings.official_low_quota_percent,
        settings.strict_priority && settings.mode == "auto" && !settings.load_balance,
    )
}

fn admission_status(
    state: &Arc<AppState>,
    runtime: &crate::model::SourceRuntime,
    sources: &[crate::model::SourceRuntime],
    threshold: u8,
    strict: bool,
) -> Value {
    let active = state.affinity.active_count(&runtime.source);
    let protected_active = state.affinity.protected_active_count(&runtime.source);
    let (capacity_active, capacity_available) = state.affinity.capacity_status(&runtime.source);
    let remaining = account_remaining(runtime, sources);
    let note = if !runtime.source.enabled {
        "已停用"
    } else if official_exhausted(runtime, sources) {
        "额度耗尽"
    } else if !runtime.source.has_credentials() {
        if runtime.source.kind == "official" {
            "需要登录"
        } else {
            "缺少密钥"
        }
    } else if strict && !capacity_available {
        "活跃对话已满"
    } else if strict {
        if runtime.health != "ready" || remaining.is_some_and(|value| value <= 0.0) {
            "按优先级重试"
        } else {
            "可接新对话"
        }
    } else if remaining.is_some_and(|value| value <= 0.0) {
        "额度耗尽"
    } else if runtime.health == "auth_required" {
        "需要登录"
    } else if runtime.health != "ready"
        && !runtime.cooldown_until.is_some_and(|until| until <= now())
    {
        "暂停分配"
    } else if !capacity_available {
        "活跃对话已满"
    } else if remaining.is_some_and(|value| value <= f64::from(threshold)) && protected_active > 0 {
        "仅续接已有对话"
    } else {
        "可接新对话"
    };
    json!({"active_conversations":active,"account_active_conversations":protected_active,"capacity_active_conversations":capacity_active,"max_active_conversations":runtime.source.max_active_conversations,"activity_window_seconds":runtime.source.active_conversation_window_seconds,"capacity_available":capacity_available,"remaining_percent":remaining,"accepting_new_conversations":matches!(note,"可接新对话"|"按优先级重试"),"routing_note":note})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SourceRuntime;

    fn recovery_source() -> Source {
        serde_json::from_value(json!({
            "id":"recovery","name":"Fixture","kind":"api",
            "base_url":"http://127.0.0.1:1/v1","enabled":true,"priority":0,
            "proxy":{"mode":"direct"},"secret":{"api_key":"fixture"}
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn remote_takeover_counts_each_active_conversations_own_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().to_owned(), 0, "fixture".into()).unwrap();
        let old = recovery_source();
        let mut target = old.clone();
        target.id = "target".into();
        target.models = vec!["m".into()];
        *state.sources.write().await = vec![SourceRuntime::new(old.clone()), SourceRuntime::new(target)];
        for peer in ["allowed", "denied"] {
            crate::remote::prepare_test_key(&state, peer);
            for model in ["m", "unsupported"] {
                let key = crate::affinity::key(peer, model);
                let mut lease = state.affinity.reserve(Some(&key), &old, false, false, None).unwrap();
                lease.set_remote_turn(peer, model, ClientKind::Omp);
                lease.commit().unwrap();
            }
        }
        state.remote.set_source_ids("denied", Some(Default::default())).unwrap();
        let payload = json!({"source_id":"target"});
        let op = manual::handle(&state, "routing.takeover", payload.clone()).await.unwrap();
        assert_eq!(op["remaining"], 1);
        crate::remote::with_source_key(state.clone(), "denied".into(), async {
            assert!(manual::claim(&state, ClientKind::Omp, "m").await.is_none());
            assert_eq!(state.manual_routing.status(), op);
        }).await;
        state.remote.set_source_ids("allowed", Some(Default::default())).unwrap();
        manual::refresh(&state).await;
        assert!(state.manual_routing.status().is_null());
        let none = manual::handle(&state, "routing.takeover", payload).await.unwrap();
        assert_eq!(none["remaining"], 0);
        assert!(state.manual_routing.status().is_null());
    }

    #[tokio::test]
    async fn model_policy_revocation_blocks_preselected_manual_priority_and_bound_routes() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::new(directory.path().to_owned(), 0, "fixture".into()).unwrap();
        let source = recovery_source();
        *state.sources.write().await = vec![SourceRuntime::new(source.clone())];
        manual::handle(&state, "routing.try", json!({"source_id":source.id})).await.unwrap();
        let trial = manual::claim(&state, ClientKind::Codex, "m").await.unwrap();
        state.bindings.lock().await.insert("opaque-origin".into(), source.id.clone());
        *state.model_policies.write().await = vec![crate::model_policy::ModelPolicy {
            model: "m".into(),
            source_ids: Some(vec!["removed".into()]),
            clients: vec![crate::model_policy::ClientKind::Codex],
        }].into();
        assert!(manual::source_for_trial(&state, ClientKind::Codex, &trial, "m").await.is_none());
        assert!(manual::reserve(&state, ClientKind::Codex, &source, None, "m").await.is_none());
        assert!(!priority::eligible(&state, ClientKind::Codex, &source, "m").await);
        assert!(priority::candidates(&state, ClientKind::Codex, "m", None).await.is_empty());
        assert!(!source_is_eligible(&state, ClientKind::Codex, &source, "m").await);
        assert!(candidates(&state, "m", Some("opaque-origin")).await.is_empty());
    }


    #[tokio::test]
    async fn recovery_wait_rechecks_capacity_without_holding_state_locks() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::new(directory.path().to_owned(), 0, "fixture".into()).unwrap();
        let mut source = recovery_source();
        source.max_active_conversations = Some(1);
        let lease = state
            .affinity
            .reserve(Some("occupied"), &source, false, false, None)
            .unwrap();
        *state.sources.write().await = vec![SourceRuntime::new(source)];
        let copy = state.clone();
        let update = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            let _sources = copy.sources.write().await;
            drop(lease);
        });
        assert_eq!(
            wait_for_recovery(
                &state,
                ClientKind::Codex,
                "m",
                None,
                Some("new"),
                None,
                tokio::time::Instant::now() + std::time::Duration::from_secs(1)
            )
            .await,
            RecoveryWait::Ready
        );
        update.await.unwrap();
    }

    #[tokio::test]
    async fn recovery_wait_respects_terminal_policy_and_bounds_cooldown_and_lock_waits() {
        for case in [
            "disabled",
            "model",
            "model_policy",
            "key_sources",
            "fixed",
            "auth",
            "quota",
            "exhausted",
            "binding",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let state = AppState::new(directory.path().to_owned(), 0, "fixture".into()).unwrap();
            let mut runtime = SourceRuntime::new(recovery_source());
            runtime.health = "cooldown".into();
            runtime.cooldown_until = Some(now() + 60);
            crate::remote::prepare_test_key(&state, "recovery-key");
            match case {
                "disabled" => runtime.source.enabled = false,
                "model" => runtime.source.models = vec!["different".into()],
                "model_policy" => {
                    *state.model_policies.write().await = vec![crate::model_policy::ModelPolicy {
                        model: "m".into(),
                        source_ids: Some(vec!["removed".into()]),
                        clients: vec![crate::model_policy::ClientKind::Codex],
                    }].into();
                }
                "key_sources" => {
                    state.remote.set_source_ids("recovery-key", Some(Default::default())).unwrap();
                }
                "fixed" => {
                    let mut settings = state.settings.write().await;
                    settings.mode = "fixed".into();
                    settings.fixed_source_id = Some("another".into());
                }
                "auth" => runtime.health = "auth_required".into(),
                "quota" => {
                    runtime.source.kind = "official".into();
                    runtime.quota = json!({"windows":[{"name":"primary","used_percent":100}]});
                }
                "exhausted" => runtime.health = "exhausted".into(),
                _ => {}
            }
            *state.sources.write().await = vec![runtime];
            assert_eq!(
                crate::remote::with_source_key(state.clone(), "recovery-key".into(), wait_for_recovery(
                    &state,
                    ClientKind::Codex,
                    "m",
                    (case == "binding").then_some("unknown"),
                    None,
                    (case == "model_policy").then_some(RecoveryOrigin {
                        source_id: "recovery", identity: None,
                    }),
                    tokio::time::Instant::now() + std::time::Duration::from_millis(60)
                ))
                .await,
                RecoveryWait::Unavailable,
                "{case} must not be bypassed by recovery"
            );
        }
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::new(directory.path().to_owned(), 0, "fixture".into()).unwrap();
        let mut runtime = SourceRuntime::new(recovery_source());
        runtime.health = "proxy_error".into();
        runtime.cooldown_until = Some(now() + 60);
        *state.sources.write().await = vec![runtime];
        for duration in [0, 50] {
            assert!(matches!(
                wait_for_recovery(
                    &state,
                    ClientKind::Codex,
                    "m",
                    None,
                    None,
                    None,
                    tokio::time::Instant::now() + std::time::Duration::from_millis(duration)
                )
                .await,
                RecoveryWait::TimedOut { retry_after: 1.. }
            ));
        }
        let _locked = state.sources.write().await;
        let started = tokio::time::Instant::now();
        assert_eq!(
            wait_for_recovery(
                &state,
                ClientKind::Codex,
                "m",
                None,
                None,
                None,
                started + std::time::Duration::from_millis(50)
            )
            .await,
            RecoveryWait::TimedOut { retry_after: 1 }
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[tokio::test]
    async fn rejection_diagnostics_exposes_reasons_without_private_source_data() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::new(
            directory.path().to_owned(),
            0,
            "private-gateway-key-marker".into(),
        )
        .unwrap();
        let source = |index: usize| -> Source {
            serde_json::from_value(json!({
                "id":format!("private-source-marker-{index}"),
                "name":format!("private-name-marker-{index}"),
                "kind":"api",
                "base_url":format!("https://private-url-marker-{index}.invalid/v1"),
                "enabled":true,
                "priority":index,
                "proxy":{"mode":"direct"},
                "secret":{"api_key":"private-api-key-marker"}
            }))
            .unwrap()
        };
        let mut blocked = SourceRuntime::new(source(0));
        blocked.source.enabled = false;
        blocked.source.models = vec!["private-model-marker".into()];
        blocked.source.max_active_conversations = Some(1);
        blocked.health = "cooldown".into();
        blocked.cooldown_until = Some(now() + 300);
        blocked.last_error = Some("private-error-marker".into());
        let _lease = state
            .affinity
            .reserve(
                Some("private-occupied-session-marker"),
                &blocked.source,
                false,
                false,
                None,
            )
            .unwrap();
        let mut exhausted = SourceRuntime::new(source(1));
        exhausted.source.kind = "official".into();
        exhausted.source.base_url = "https://chatgpt.com/backend-api/codex".into();
        exhausted.source.secret = json!({"access_token":"private-access-token-marker"});
        exhausted.health = "exhausted".into();
        exhausted.quota = json!({"windows":[{"name":"primary","used_percent":100}]});
        let mut unknown = SourceRuntime::new(source(2));
        unknown.health = "private-health-marker".into();
        unknown.cooldown_until = Some(now().saturating_sub(1));
        let identities = [
            blocked.source.identity(),
            exhausted.source.identity(),
            unknown.source.identity(),
        ];
        {
            let mut settings = state.settings.write().await;
            settings.mode = "fixed".into();
            settings.fixed_source_id = Some(exhausted.source.id.clone());
        }
        *state.sources.write().await = vec![blocked, exhausted, unknown];

        // Diagnosis must not depend on a binding lookup, even if one is busy.
        let _bindings = state.bindings.lock().await;
        let snapshot = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            rejection_diagnostics(
                &state,
                ClientKind::Codex,
                "private-request-model-marker",
                Some("private-request-session-marker"),
            ),
        )
        .await
        .unwrap();
        let rows = snapshot.as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["index"], 0);
        assert_eq!(rows[0]["enabled"], false);
        assert_eq!(rows[0]["model_supported"], false);
        assert_eq!(rows[0]["fixed_selected"], false);
        assert_eq!(rows[0]["quota_available"], true);
        assert_eq!(rows[0]["capacity_available"], false);
        assert_eq!(rows[0]["health"], "cooldown");
        assert!((1..=300).contains(&rows[0]["remaining_cooldown_seconds"].as_u64().unwrap()));
        assert_eq!(
            rows[1],
            json!({
                "index":1,"enabled":true,"key_allowed":true,"model_supported":true,"fixed_selected":true,
                "quota_available":false,"capacity_available":true,"health":"exhausted",
                "remaining_cooldown_seconds":0
            })
        );
        assert_eq!(rows[2]["health"], "unknown");
        assert_eq!(rows[2]["remaining_cooldown_seconds"], 0);
        let serialized = snapshot.to_string();
        for marker in [
            "private-",
            "https://",
            "api_key",
            "access_token",
            "account_id",
        ] {
            assert!(!serialized.contains(marker), "diagnostic leaked {marker}");
        }
        for identity in identities {
            assert!(!serialized.contains(&identity));
        }
        for row in rows {
            assert_eq!(row.as_object().unwrap().len(), 9);
        }
    }
}
