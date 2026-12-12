use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::sync::{Mutex, RwLock};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProxyPolicy {
    pub mode: String,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(default = "default_show_in_cmux")]
    pub show_in_cmux: bool,
    #[serde(default)]
    pub is_subscription: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_compaction_v2: Option<bool>,
    pub base_url: String,
    pub enabled: bool,
    pub priority: i32,
    #[serde(default)]
    pub max_active_conversations: Option<u32>,
    #[serde(default = "default_active_conversation_window_seconds")]
    pub active_conversation_window_seconds: u64,
    pub proxy: ProxyPolicy,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing)]
    pub secret: Value,
}

fn default_active_conversation_window_seconds() -> u64 {
    15
}

fn default_show_in_cmux() -> bool {
    true
}

impl Source {
    pub fn official_account_id(&self) -> Option<&str> {
        if self.kind != "official" {
            return None;
        }
        self.account_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .or_else(|| {
                self.secret
                    .get("account_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
            })
    }

    pub fn validate_official_account(&self) -> Result<()> {
        if self.kind == "official" {
            let metadata = self
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let credential = self
                .secret
                .get("account_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty());
            if metadata
                .zip(credential)
                .is_some_and(|(metadata, credential)| metadata != credential)
            {
                bail!("官方账号身份不一致，请重新登录");
            }
        }
        Ok(())
    }

    /// Stable across token refresh for an official workspace, but different for
    /// another workspace, API credential or upstream. Used only for routing
    /// consistency; the digest itself is never sent to upstreams or logged.
    pub fn identity(&self) -> String {
        use sha2::{Digest, Sha256};
        let authority = if self.kind == "official" {
            self.official_account_id().unwrap_or("")
        } else {
            self.secret
                .get("api_key")
                .and_then(Value::as_str)
                .unwrap_or("")
        };
        let base_url = if self.kind == "official" {
            self.base_url.trim_end_matches('/')
        } else {
            &self.base_url
        };
        // Keep established account digests unchanged; unidentified sources must
        // not share quota or conversation state before their first login.
        let encoded = if authority.is_empty() {
            serde_json::to_vec(&(&self.kind, base_url, ("source", &self.id)))
        } else {
            serde_json::to_vec(&(&self.kind, base_url, authority))
        }
        .unwrap_or_default();
        format!("{:x}", Sha256::digest(encoded))
    }

    fn has_access_credential(&self) -> bool {
        let field = if self.kind == "official" { "access_token" } else { "api_key" };
        self.secret[field].as_str().is_some_and(|s| !s.is_empty())
    }

    pub(crate) fn has_credentials(&self) -> bool {
        self.has_access_credential()
            || (self.kind == "official"
                && self.secret["refresh_token"].as_str().is_some_and(|s| !s.is_empty()))
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_configuration()?;
        if self.kind != "official" && !self.has_access_credential() {
            bail!("API 来源需要密钥");
        }
        Ok(())
    }

    pub(crate) fn allows_direct(&self) -> bool {
        self.kind != "official" || cfg!(feature = "remote-official-direct")
    }

    pub fn validate_configuration(&self) -> Result<()> {
        if self.id.is_empty()
            || self.id.len() > 128
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || self.name.trim().is_empty()
        {
            bail!("来源的标识和名称不能为空");
        }
        if !["api", "official", "google", "openai"].contains(&self.kind.as_str()) {
            bail!("未知来源类型");
        }
        if self.kind == "google" && self.remote_compaction_v2 == Some(true) {
            bail!("Google AI Studio 来源不支持 V2 压缩");
        }
        if self
            .max_active_conversations
            .is_some_and(|limit| !(1..=1024).contains(&limit))
        {
            bail!("最大活跃对话数须为 1 至 1024，或不设限制");
        }
        if !(1..=300).contains(&self.active_conversation_window_seconds) {
            bail!("对话活跃窗口须为 1 至 300 秒");
        }
        let base =
            url::Url::parse(&self.base_url).map_err(|_| anyhow::anyhow!("来源地址格式错误"))?;
        if !["https", "http"].contains(&base.scheme())
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            bail!("来源地址必须是没有用户名、查询参数或片段的 HTTP(S) 基址");
        }
        if self.kind == "official"
            && self.base_url.trim_end_matches('/') != "https://chatgpt.com/backend-api/codex"
        {
            bail!("官方来源必须使用官方 Codex 地址");
        }
        match self.proxy.mode.as_str() {
            "direct" if !self.allows_direct() => {
                bail!("官方来源不能使用强制直连，请使用系统代理或指定代理")
            }
            "direct" | "system" => {}
            "explicit" => {
                let proxy = self.proxy.url.as_deref().unwrap_or("");
                let parsed =
                    url::Url::parse(proxy).map_err(|_| anyhow::anyhow!("请填写有效的代理地址"))?;
                if !["http", "https", "socks5", "socks5h"].contains(&parsed.scheme())
                    || parsed.host_str().is_none()
                    || parsed.query().is_some()
                    || parsed.fragment().is_some()
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                {
                    bail!("代理地址只支持 HTTP(S) 和 SOCKS5");
                }
            }
            _ => bail!("未知代理策略"),
        }
        Ok(())
    }
}

#[derive(Clone, Serialize)]
pub struct SourceRuntime {
    #[serde(flatten)]
    pub source: Source,
    pub health: String,
    pub cooldown_until: Option<u64>,
    pub last_error: Option<String>,
    pub quota: Value,
    pub credits: Value,
    #[serde(skip)]
    pub health_revision: u64,
    #[serde(skip)]
    pub quota_exhausted: bool,
}

impl SourceRuntime {
    pub fn new(source: Source) -> Self {
        let ready = source.has_access_credential();
        Self {
            source,
            health: if ready { "ready" } else { "auth_required" }.into(),
            cooldown_until: None,
            last_error: None,
            quota: Value::Null,
            credits: Value::Null,
            health_revision: 0,
            quota_exhausted: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RoutingSettings {
    /// Probe in priority order for new/expired conversations. Legacy component
    /// fixtures can opt out; production sync always enables this strategy.
    #[serde(skip, default = "default_strict_priority")]
    pub strict_priority: bool,
    pub mode: String,
    pub fixed_source_id: Option<String>,
    #[serde(default)]
    pub load_balance: bool,
    #[serde(default = "default_enabled")]
    pub source_cooldown_enabled: bool,
    #[serde(default = "default_low_quota")]
    pub official_low_quota_percent: u8,
    #[serde(default)]
    pub auto_reset_weekly_accounts: Vec<String>,
    #[serde(default = "default_enabled")]
    pub degraded_context_fallback: bool,
    #[serde(default = "default_idle_return")]
    pub idle_return_minutes: u32,
    #[serde(default = "default_upstream_attempts")]
    pub upstream_attempts: u8,
    #[serde(default = "default_retry_delay")]
    pub upstream_retry_delay_seconds: u64,
}

impl RoutingSettings {
    pub(crate) fn auto_reset_weekly(&self, source: &Source) -> bool {
        source.official_account_id().is_some_and(|id| {
            self.auto_reset_weekly_accounts.iter().any(|account| account == id)
        })
    }
}
fn default_upstream_attempts() -> u8 {
    3
}
fn default_retry_delay() -> u64 {
    3
}
fn default_idle_return() -> u32 {
    5
}
fn default_strict_priority() -> bool {
    true
}
fn default_enabled() -> bool {
    true
}
fn default_low_quota() -> u8 {
    10
}

pub struct AppState {
    pub routing_revision: AtomicU64,
    pub routing_sync: Mutex<()>,
    pub sources: RwLock<Vec<SourceRuntime>>,
    pub settings: RwLock<RoutingSettings>,
    pub(crate) quota_recovery: crate::official::QuotaRecovery,
    pub(crate) model_compaction: RwLock<Arc<[crate::compaction::ModelCompactionRule]>>,
    pub(crate) model_compaction_revision: RwLock<String>,
    pub(crate) model_metadata: RwLock<crate::model_catalog::MetadataCache>,
    pub(crate) model_policies: RwLock<Arc<[crate::model_policy::ModelPolicy]>>,
    pub(crate) role_capabilities: crate::relay::RoleCapabilities,
    pub(crate) omp_cache_groups: Mutex<crate::omp_ingress::CacheGroups>,
    pub(crate) google_signatures: crate::google::ThoughtSignatures,
    pub bindings: Mutex<HashMap<String, String>>,
    pub(crate) last_pricing_sources: Mutex<Option<Vec<(String, String, bool)>>>,
    pub usage: Arc<crate::usage::UsageStore>,
    retain_remote_errors: AtomicBool,
    pub affinity: Arc<crate::affinity::AffinityStore>,
    pub history: Arc<crate::history::HistoryStore>,
    pub remote: crate::remote::RemoteAccess,
    pub users: crate::users::UserControl,
    pub notifications: crate::notifications::Notifications,
    pub manual_routing: crate::routing::manual::ManualRouting,
    pub balances: crate::balance::BalanceStore,
    pub chatbot: crate::chatbot::ChatbotAccess,
    pub images: crate::images::ImageAccess,
    pub control: crate::control::ControlAccess,
    pub gateway_key: String,
    pub port: u16,
    pub state_dir: PathBuf,
    pub(crate) maintenance: crate::maintenance::Maintenance,
    pub inflight: AtomicUsize,
    pub official_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub official_queries: Mutex<HashMap<String, crate::official::QuerySchedule>>,
    pub config_lock: Mutex<()>,
    credential_store: Option<Arc<dyn crate::credentials::CredentialStore>>,
}

impl AppState {
    pub fn new(state_dir: PathBuf, port: u16, gateway_key: String) -> Result<Arc<Self>> {
        Self::new_with_credential_store(state_dir, port, gateway_key, None)
    }

    pub fn new_with_credential_store(
        state_dir: PathBuf,
        port: u16,
        gateway_key: String,
        credential_store: Option<Arc<dyn crate::credentials::CredentialStore>>,
    ) -> Result<Arc<Self>> {
        let usage = crate::usage::UsageStore::open(&state_dir.join("usage.sqlite"))?;
        let chatbot = crate::chatbot::ChatbotAccess::open(&state_dir, port, &gateway_key)?;
        let images = crate::images::ImageAccess::open(&state_dir, port, &gateway_key, &chatbot)?;
        let control =
            crate::control::ControlAccess::open(&state_dir, port, &gateway_key, &chatbot, &images)?;
        Ok(Arc::new(Self {
            routing_revision: AtomicU64::new(0),
            routing_sync: Mutex::new(()),
            sources: RwLock::new(Vec::new()),
            settings: RwLock::new(RoutingSettings {
                strict_priority: true,
                mode: "auto".into(),
                fixed_source_id: None,
                load_balance: false,
                source_cooldown_enabled: true,
                official_low_quota_percent: 10,
                auto_reset_weekly_accounts: Vec::new(),
                degraded_context_fallback: true,
                idle_return_minutes: default_idle_return(),
                upstream_attempts: default_upstream_attempts(),
                upstream_retry_delay_seconds: default_retry_delay(),
            }),
            quota_recovery: Default::default(),
            model_compaction: RwLock::new(Arc::from([])),
            model_compaction_revision: RwLock::new(crate::model_catalog::configuration_revision(&[], &[], &[], "auto", None)),
            model_metadata: RwLock::new(crate::model_catalog::MetadataCache::open(&state_dir)),
            model_policies: RwLock::new(Arc::from([])),
            role_capabilities: crate::relay::RoleCapabilities::open(
                state_dir.join("source-compatibility.json"),
            ),
            omp_cache_groups: Mutex::new(Default::default()),
            google_signatures: Default::default(),
            bindings: Mutex::new(HashMap::new()),
            last_pricing_sources: Mutex::new(None),
            usage: Arc::new(usage),
            retain_remote_errors: AtomicBool::new(false),
            affinity: crate::affinity::AffinityStore::open(&state_dir.join("affinity.sqlite"))?,
            history: Arc::new(crate::history::HistoryStore::open(
                &state_dir.join("history.sqlite"),
            )?),
            remote: crate::remote::RemoteAccess::open(&state_dir, port)?,
            users: crate::users::UserControl::default(),
            notifications: Default::default(),
            manual_routing: Default::default(),
            balances: Default::default(),
            chatbot,
            images,
            control,
            gateway_key,
            port,
            state_dir,
            maintenance: Default::default(),
            inflight: AtomicUsize::new(0),
            official_locks: Mutex::new(HashMap::new()),
            official_queries: Mutex::new(HashMap::new()),
            config_lock: Mutex::new(()),
            credential_store,
        }))
    }

    pub fn hold_gateway_ingress(&self, hold: bool) {
        self.maintenance.hold_ingress(hold);
    }

    /// Opt in on a managed gateway with a private diagnostic store.
    pub fn enable_remote_error_retention(&self) {
        self.retain_remote_errors.store(true, Ordering::Relaxed);
    }

    pub(crate) fn retains_remote_errors(&self) -> bool {
        self.retain_remote_errors.load(Ordering::Relaxed)
    }

    pub async fn wait_for_gateway_shutdown(&self) {
        self.maintenance.shutdown.notified().await;
    }

    pub fn persist_credential(&self, source_id: &str, secret: &Value) -> Result<()> {
        if let Some(store) = &self.credential_store {
            store.save(source_id, secret)?;
        }
        Ok(())
    }
    pub fn credential_store(&self) -> Result<Arc<dyn crate::credentials::CredentialStore>> {
        self.credential_store
            .clone()
            .ok_or_else(|| anyhow::anyhow!("凭据存储未启用"))
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn official() -> Source {
        serde_json::from_value(json!({
            "id":"official-a","name":"Fixture","kind":"official",
            "base_url":"https://chatgpt.com/backend-api/codex",
            "enabled":true,"priority":1,"proxy":{"mode":"explicit","url":"http://127.0.0.1:1"},
            "account_id":"account-fixture","secret":{"access_token":"fixture"}
        }))
        .unwrap()
    }

    #[test]
    fn official_identity_preserves_existing_accounts_across_token_rotation() {
        let mut source = official();
        let previous = "c9ed5a73f5078f51d4661232eb8ea81523322fa82803070fc8b2d12878e320a3";
        assert_eq!(source.identity(), previous);
        source.secret = json!({"access_token":"rotated","refresh_token":"new"});
        assert_eq!(source.identity(), previous);
    }

    #[test]
    fn official_account_aliases_share_identity_despite_trailing_slashes() {
        let original = official();
        let mut alias = original.clone();
        alias.id = "official-copy".into();
        alias.base_url.push_str("//");
        alias.validate().unwrap();
        assert_eq!(alias.identity(), original.identity());
    }

    #[test]
    fn unidentified_official_sources_never_share_an_account_identity() {
        for empty in [None, Some("".into()), Some(" ".into())] {
            let mut original = official();
            original.account_id = empty;
            let mut other = original.clone();
            other.id = "official-b".into();
            assert_ne!(original.identity(), other.identity());
            let mut known = official();
            known.account_id = Some("official-a".into());
            assert_ne!(original.identity(), known.identity());
        }
    }

    #[test]
    fn proxy_modes_respect_official_direct_feature() {
        let mut off = official();
        off.proxy = ProxyPolicy {
            mode: "system".into(),
            url: None,
        };
        off.validate().unwrap();

        off.proxy.mode = "direct".into();
        assert_eq!(off.validate().is_ok(), cfg!(feature = "remote-official-direct"));

        for (kind, base_url) in [
            ("api", "https://example.com/v1"),
            ("google", "https://generativelanguage.googleapis.com/v1beta"),
            ("openai", "https://api.openai.com/v1"),
        ] {
            let src: Source = serde_json::from_value(json!({
                "id": format!("src-{kind}"),
                "name": kind,
                "kind": kind,
                "base_url": base_url,
                "enabled": true,
                "priority": 0,
                "proxy": { "mode": "system" },
                "secret": { "api_key": "fixture" }
            }))
            .unwrap();
            src.validate().unwrap();
        }
    }
}
