//! Explicit source takeover, bounded by capacity and remaining conversations.
use crate::{
    model::{AppState, Source, SourceRuntime},
    model_policy::{self, ClientKind, ModelPolicy},
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(crate) struct Trial {
    id: String,
    pub source_id: String,
    identity: String,
    started: bool,
    // Remote takeovers drain authorized traffic. Local probes can wait for
    // the first request even when the source pool is currently idle.
    remaining: Option<usize>,
}

impl Trial {
    fn public(&self) -> Value {
        let mut result = json!({"id":self.id,"source_id":self.source_id});
        if let Some(count) = self.remaining {
            result["remaining"] = json!(count);
        }
        result
    }
}

// This is a pool-wide check, including when called from a different device's
// request. Never consult the caller's task-local key for another conversation.
fn remaining(
    state: &AppState,
    target: &Source,
    sources: &[SourceRuntime],
    policies: &[ModelPolicy],
) -> usize {
    state
        .affinity
        .remote_turns(&target.id, sources)
        .iter()
        .filter(|turn| {
            state
                .remote
                .source_ids(&turn.peer)
                .is_ok_and(|ids| ids.is_none_or(|ids| ids.contains(&target.id)))
                && (target.models.is_empty() || target.models.contains(&turn.model))
                && model_policy::policy(policies, &turn.model).is_none_or(|policy| {
                    policy.clients.contains(&turn.client)
                        && policy
                            .source_ids
                            .as_ref()
                            .is_none_or(|ids| ids.contains(&target.id))
                })
                && state.users.resolve_peer(&turn.peer).is_none_or(|user| {
                    state
                        .users
                        .check_access(&user.user_id, crate::model::now())
                        .is_ok()
                        && state.users.model_allowed_for_client(
                            &user.user_id,
                            &turn.model,
                            turn.client,
                        )
                })
        })
        .count()
}

pub async fn refresh(state: &AppState) {
    let policies = state.model_policies.read().await.clone();
    let sources = state.sources.read().await;
    state.manual_routing.refresh(state, &sources, &policies);
}

#[derive(Default)]
pub struct ManualRouting {
    pending: Mutex<Option<Trial>>,
}

impl ManualRouting {
    pub(crate) fn retain_sources(&self, sources: &[crate::model::SourceRuntime]) {
        if let Ok(mut pending) = self.pending.lock() {
            if pending.as_ref().is_some_and(|trial| {
                !sources.iter().any(|runtime| {
                    runtime.source.id == trial.source_id
                        && runtime.source.identity() == trial.identity
                        && runtime.source.enabled
                        && runtime.source.has_credentials()
                })
            }) {
                *pending = None;
            }
        }
    }
    pub fn status(&self) -> Value {
        self.pending
            .lock()
            .ok()
            .and_then(|pending| pending.as_ref().map(Trial::public))
            .unwrap_or(Value::Null)
    }

    pub(crate) fn stop(&self, trial: &Trial) -> bool {
        // A single rejected or interrupted remote conversation must not
        // cancel other eligible handoffs. Explicit cancellation uses its ID.
        if trial.remaining.is_some() {
            return false;
        }
        let Ok(mut pending) = self.pending.lock() else {
            return false;
        };
        if pending
            .as_ref()
            .is_some_and(|current| current.id == trial.id)
        {
            *pending = None;
            return true;
        }
        false
    }

    pub(crate) fn refresh(
        &self,
        state: &AppState,
        sources: &[SourceRuntime],
        policies: &[ModelPolicy],
    ) {
        let Ok(mut pending) = self.pending.lock() else {
            return;
        };
        let Some(trial) = pending.as_mut() else {
            return;
        };
        let source = sources.iter().find(|runtime| {
            runtime.source.id == trial.source_id
                && runtime.source.identity() == trial.identity
                && runtime.source.enabled
                && runtime.source.has_credentials()
                && !super::official_exhausted(runtime, sources)
        });
        if source.is_none_or(|runtime| {
            if let Some(count) = &mut trial.remaining {
                *count = remaining(state, &runtime.source, sources, policies);
                return *count == 0;
            }
            trial.started
                && (!state.affinity.capacity_status(&runtime.source).1
                    || !state
                        .affinity
                        .has_other_conversations(&runtime.source.id, sources))
        }) {
            *pending = None;
        }
    }

    fn claim(
        &self,
        model: &str,
        sources: &[SourceRuntime],
        policies: &[ModelPolicy],
    ) -> Option<Trial> {
        let mut pending = self.pending.lock().ok()?;
        let trial = pending.as_mut()?;
        let source = &sources
            .iter()
            .find(|r| r.source.id == trial.source_id)?
            .source;
        if !model_policy::source_allowed(policies, model, &source.id)
            || (!source.models.is_empty() && !source.models.iter().any(|m| m == model))
        {
            return None;
        }
        trial.started = true;
        Some(trial.clone())
    }
}

pub(crate) async fn claim(
    state: &Arc<AppState>,
    _client: ClientKind,
    model: &str,
) -> Option<Trial> {
    let _routing_sync = state.routing_sync.lock().await;
    let policies = state.model_policies.read().await.clone();
    let sources = state.sources.read().await;
    state.manual_routing.refresh(state, &sources, &policies);
    state.manual_routing.claim(model, &sources, &policies)
}

pub(crate) async fn handle(state: &Arc<AppState>, op: &str, payload: Value) -> Result<Value> {
    if op == "routing.cancel" {
        let id = payload["id"].as_str().context("缺少抢占操作标识")?;
        let mut pending = state
            .manual_routing
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!("无法停止来源抢占"))?;
        if pending.as_ref().is_some_and(|trial| trial.id == id) {
            *pending = None;
            return Ok(json!({"cancelled":true}));
        }
        return Ok(json!({"cancelled":false}));
    }
    let id = payload["source_id"].as_str().context("请选择来源")?;
    if op == "routing.recover" {
        let mut sources = state.sources.write().await;
        if sources
            .iter()
            .find(|r| r.source.id == id)
            .is_some_and(|runtime| super::official_exhausted(runtime, &sources))
        {
            bail!("官方额度已耗尽，请刷新额度并确认恢复后再使用");
        }
        let runtime = sources
            .iter_mut()
            .find(|r| r.source.id == id)
            .context("来源已被移除")?;
        if !runtime.source.enabled {
            bail!("请先启用此来源");
        }
        if !matches!(runtime.health.as_str(), "cooldown" | "proxy_error") {
            bail!("此来源不处于临时冷却状态");
        }
        runtime.health = "ready".into();
        runtime.cooldown_until = None;
        runtime.last_error = None;
        runtime.health_revision = runtime.health_revision.wrapping_add(1);
        return Ok(json!({"recovered":true}));
    }
    let policies = state.model_policies.read().await.clone();
    let sources = state.sources.read().await;
    let runtime = sources
        .iter()
        .find(|r| r.source.id == id)
        .context("来源已被移除")?;
    let source = &runtime.source;
    if !source.enabled {
        bail!("请先启用此来源");
    }
    if !source.has_credentials() {
        bail!("请先登录或填写此来源的密钥");
    }
    if super::official_exhausted(runtime, &sources) {
        bail!("官方额度已耗尽，请刷新额度并确认恢复后再使用");
    }
    let remaining = if op == "routing.takeover" {
        let count = remaining(state, source, &sources, &policies);
        if count == 0 {
            return Ok(json!({"source_id":id,"remaining":0}));
        }
        Some(count)
    } else {
        None
    };
    let trial = Trial {
        remaining,
        id: uuid::Uuid::new_v4().to_string(),
        source_id: id.into(),
        identity: source.identity(),
        started: false,
    };
    let response = trial.public();
    *state
        .manual_routing
        .pending
        .lock()
        .map_err(|_| anyhow::anyhow!("无法开始来源抢占"))? = Some(trial);
    Ok(response)
}

pub(crate) async fn source_for_trial(
    state: &Arc<AppState>,
    _client: ClientKind,
    trial: &Trial,
    model: &str,
) -> Option<Source> {
    let policies = state.model_policies.read().await.clone();
    let sources = state.sources.read().await;
    sources
        .iter()
        .find(|r| {
            r.source.id == trial.source_id
                && r.source.identity() == trial.identity
                && r.source.enabled
                && model_policy::source_allowed(&policies, model, &r.source.id)
                && !super::official_exhausted(r, &sources)
                && r.source.has_credentials()
                && (r.source.models.is_empty() || r.source.models.iter().any(|m| m == model))
        })
        .map(|r| r.source.clone())
}

pub(crate) async fn reserve(
    state: &Arc<AppState>,
    _client: ClientKind,
    source: &Source,
    session: Option<&str>,
    model: &str,
) -> Option<crate::affinity::RouteLease> {
    let policies = state.model_policies.read().await.clone();
    let sources = state.sources.read().await;
    let runtime = sources.iter().find(|r| {
        r.source.id == source.id
            && r.source.identity() == source.identity()
            && r.source.enabled
            && r.source.has_credentials()
            && model_policy::source_allowed(&policies, model, &r.source.id)
            && !super::official_exhausted(r, &sources)
            && (r.source.models.is_empty() || r.source.models.iter().any(|m| m == model))
    })?;
    // Explicit probes bypass cooldown and soft affinity. Exhausted official
    // quota and concurrent conversation limits remain hard admission blocks.
    state
        .affinity
        .reserve(session, &runtime.source, false, false, None)
}
