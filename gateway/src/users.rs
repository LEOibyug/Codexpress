//! Remote per-user usage accounting helpers and quota/concurrency limits.
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use bytes::Bytes;
use http_body::Frame;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    time::{Duration, Instant},
};

const DEFAULT_TIMEZONE_OFFSET_MINUTES: i32 = 480;

fn default_timezone_offset_minutes() -> i32 {
    DEFAULT_TIMEZONE_OFFSET_MINUTES
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserIngress {
    pub user_id: String,
    pub user_name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct UserLimits {
    #[serde(default)]
    pub max_concurrent_requests: Option<u32>,
    #[serde(default)]
    pub rpm: Option<u32>,
    #[serde(default)]
    pub daily_usd: Option<f64>,
    #[serde(default)]
    pub monthly_usd: Option<f64>,
    #[serde(default)]
    pub total_usd: Option<f64>,
    #[serde(default)]
    pub daily_tokens: Option<u64>,
    #[serde(default)]
    pub monthly_tokens: Option<u64>,
}

impl UserLimits {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self
            .max_concurrent_requests
            .is_some_and(|v| !(1..=1024).contains(&v))
        {
            anyhow::bail!("用户最大并发数须为 1 至 1024");
        }
        if self.rpm.is_some_and(|v| !(1..=100_000).contains(&v)) {
            anyhow::bail!("用户每分钟请求上限须为 1 至 100000");
        }
        for (label, value) in [
            ("日金额上限", self.daily_usd),
            ("月金额上限", self.monthly_usd),
            ("总金额上限", self.total_usd),
        ] {
            if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                anyhow::bail!("{label}须为非负有限数字");
            }
        }
        Ok(())
    }

    fn has_spend_limits(&self) -> bool {
        self.daily_usd.is_some()
            || self.monthly_usd.is_some()
            || self.total_usd.is_some()
            || self.daily_tokens.is_some()
            || self.monthly_tokens.is_some()
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserModelRule {
    pub model: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clients: Option<Vec<crate::model_policy::ClientKind>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_token_limit: Option<i64>,
}

impl UserModelRule {
    pub(crate) fn allows_client(&self, client: crate::model_policy::ClientKind) -> bool {
        self.enabled && self.clients.as_ref().is_none_or(|allowed| allowed.contains(&client))
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if self.model.is_empty()
            || self.model.len() > 256
            || self.model.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            anyhow::bail!("模型标识无效");
        }
        if let Some(clients) = &self.clients {
            let mut seen = HashSet::new();
            if clients.iter().any(|client| !seen.insert(*client)) {
                anyhow::bail!("模型接入端不能重复");
            }
        }
        if self
            .context_window
            .is_some_and(|v| !(2..=1_000_000_000).contains(&v))
        {
            anyhow::bail!("用户最大输入须为 2 至 1000000000 Token");
        }
        if self
            .auto_compact_token_limit
            .is_some_and(|v| !(1..=1_000_000_000).contains(&v))
        {
            anyhow::bail!("用户自动压缩阈值须为正整数");
        }
        if let (Some(limit), Some(window)) = (self.auto_compact_token_limit, self.context_window) {
            if limit > window {
                anyhow::bail!("模型 {} 的自动压缩阈值不能超过用户最大输入", self.model);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UserRecord {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub limits: UserLimits,
    #[serde(default)]
    pub model_rules: Vec<UserModelRule>,
}

impl UserRecord {
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_user_id(&self.id)?;
        let trimmed = self.name.trim();
        if trimmed.is_empty()
            || self.name.len() > 256
            || self.name.chars().any(char::is_control)
        {
            anyhow::bail!("用户名称无效");
        }
        self.limits.validate()?;
        if self.model_rules.len() > 200 {
            anyhow::bail!("单用户最多配置 200 条模型覆盖规则");
        }
        let mut seen_models = HashSet::new();
        for rule in &self.model_rules {
            if !seen_models.insert(&rule.model) {
                anyhow::bail!("用户模型规则包含重复的模型标识");
            }
            rule.validate()?;
        }
        Ok(())
    }
}

pub(crate) fn validate_user_id(id: &str) -> anyhow::Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        anyhow::bail!("用户标识无效");
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserSyncConfig {
    #[serde(default = "default_timezone_offset_minutes")]
    pub timezone_offset_minutes: i32,
    #[serde(default)]
    pub users: Vec<UserRecord>,
    #[serde(default)]
    pub peer_users: HashMap<String, String>,
}

impl Default for UserSyncConfig {
    fn default() -> Self {
        Self {
            timezone_offset_minutes: DEFAULT_TIMEZONE_OFFSET_MINUTES,
            users: Vec::new(),
            peer_users: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct UserQuotaTotals {
    pub daily_usd: f64,
    pub monthly_usd: f64,
    pub total_usd: f64,
    pub daily_tokens: u64,
    pub monthly_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct UserQuotaSnapshot {
    pub user_id: String,
    pub name: String,
    pub enabled: bool,
    pub expires_at: Option<u64>,
    pub limits: UserLimits,
    pub active_requests: usize,
    pub totals: UserQuotaTotals,
    pub day_start: u64,
    pub next_day_start: u64,
    pub month_start: u64,
    pub next_month_start: u64,
    pub timezone_offset_minutes: i32,
    pub quota_exceeded: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaRejection {
    pub status: StatusCode,
    pub error_type: &'static str,
    pub code: &'static str,
    pub message: String,
    pub retry_after: Option<u64>,
}

impl QuotaRejection {
    fn forbidden(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            error_type: "permission_error",
            code,
            message: message.into(),
            retry_after: None,
        }
    }

    fn rate_limit(code: &'static str, message: impl Into<String>, retry_after: u64) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            error_type: "rate_limit_error",
            code,
            message: message.into(),
            retry_after: Some(retry_after.max(1)),
        }
    }

    fn quota_exceeded(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            error_type: "insufficient_quota",
            code: "user_quota_exceeded",
            message: message.into(),
            retry_after: None,
        }
    }
}

impl IntoResponse for QuotaRejection {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(json!({
                "error": {
                    "type": self.error_type,
                    "code": self.code,
                    "message": self.message
                }
            })),
        )
            .into_response();
        if let Some(seconds) = self.retry_after {
            if let Ok(value) = HeaderValue::from_str(&seconds.max(1).to_string()) {
                response.headers_mut().insert("retry-after", value);
            }
        }
        response
    }
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = i64::from(month);
    let doy = ((153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5) as u64 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Returns `(day_start, next_day_start, month_start, next_month_start)` in UTC Unix seconds
/// for the given fixed UTC offset in minutes.
pub fn period_bounds(now: u64, offset_minutes: i32) -> (u64, u64, u64, u64) {
    let offset = i64::from(offset_minutes) * 60;
    let local_seconds = (now.min(i64::MAX as u64) as i64).saturating_add(offset);
    let local_day = local_seconds.div_euclid(86_400);
    let day_start = (local_day * 86_400 - offset).max(0) as u64;
    let next_day_start = day_start.saturating_add(86_400);

    let (year, month, _) = civil_from_days(local_day);
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let month_day = days_from_civil(year, month, 1);
    let next_month_day = days_from_civil(next_year, next_month, 1);
    let month_start = (month_day * 86_400 - offset).max(0) as u64;
    let next_month_start = (next_month_day * 86_400 - offset).max(0) as u64;
    (day_start, next_day_start, month_start, next_month_start)
}

#[derive(Clone)]
struct CachedSpend {
    day_start: u64,
    month_start: u64,
    spend_version: u64,
    totals: UserQuotaTotals,
}

struct Inner {
    timezone_offset_minutes: i32,
    users: HashMap<String, UserRecord>,
    peer_users: HashMap<String, String>,
    active_requests: HashMap<String, usize>,
    rpm_windows: HashMap<String, VecDeque<Instant>>,
    spend_cache: HashMap<String, CachedSpend>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            timezone_offset_minutes: DEFAULT_TIMEZONE_OFFSET_MINUTES,
            users: HashMap::new(),
            peer_users: HashMap::new(),
            active_requests: HashMap::new(),
            rpm_windows: HashMap::new(),
            spend_cache: HashMap::new(),
        }
    }
}

pub struct UserControl {
    inner: Arc<Mutex<Inner>>,
}

impl Default for UserControl {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
        }
    }
}

pub struct ConcurrencyGuard {
    user_id: String,
    inner: Weak<Mutex<Inner>>,
}

impl Drop for ConcurrencyGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            if let Ok(mut guard) = inner.lock() {
                if let Some(count) = guard.active_requests.get_mut(&self.user_id) {
                    if *count <= 1 {
                        guard.active_requests.remove(&self.user_id);
                    } else {
                        *count -= 1;
                    }
                }
            }
        }
    }
}

pub struct GuardedBody {
    inner: Body,
    _guard: ConcurrencyGuard,
}

impl http_body::Body for GuardedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

pub fn attach_guard(response: Response, guard: ConcurrencyGuard) -> Response {
    let (parts, body) = response.into_parts();
    Response::from_parts(parts, Body::new(GuardedBody { inner: body, _guard: guard }))
}

fn check_user_active(user: Option<&UserRecord>, now: u64) -> Result<&UserRecord, QuotaRejection> {
    let Some(user) = user else {
        return Err(QuotaRejection::forbidden(
            "user_disabled",
            "当前用户不存在或已被停用",
        ));
    };
    if !user.enabled {
        return Err(QuotaRejection::forbidden(
            "user_disabled",
            "当前用户已被停用",
        ));
    }
    if user.expires_at.is_some_and(|exp| now >= exp) {
        return Err(QuotaRejection::forbidden(
            "user_expired",
            "当前用户已过有效期",
        ));
    }
    Ok(user)
}

fn exceeded_reason(limits: &UserLimits, totals: &UserQuotaTotals) -> Option<&'static str> {
    if limits
        .daily_usd
        .is_some_and(|limit| totals.daily_usd >= limit)
    {
        return Some("daily_usd");
    }
    if limits
        .monthly_usd
        .is_some_and(|limit| totals.monthly_usd >= limit)
    {
        return Some("monthly_usd");
    }
    if limits
        .total_usd
        .is_some_and(|limit| totals.total_usd >= limit)
    {
        return Some("total_usd");
    }
    if limits
        .daily_tokens
        .is_some_and(|limit| totals.daily_tokens >= limit)
    {
        return Some("daily_tokens");
    }
    if limits
        .monthly_tokens
        .is_some_and(|limit| totals.monthly_tokens >= limit)
    {
        return Some("monthly_tokens");
    }
    None
}

fn exceeded_message(reason: &str) -> &'static str {
    match reason {
        "daily_usd" => "已达到当前用户的每日费用上限",
        "monthly_usd" => "已达到当前用户的每月费用上限",
        "total_usd" => "已达到当前用户的总费用上限",
        "daily_tokens" => "已达到当前用户的每日 Token 上限",
        "monthly_tokens" => "已达到当前用户的每月 Token 上限",
        _ => "已达到当前用户的用量上限",
    }
}

fn prune_rpm(window: &mut VecDeque<Instant>, now: Instant) {
    while window
        .front()
        .is_some_and(|ts| now.saturating_duration_since(*ts) >= Duration::from_secs(60))
    {
        window.pop_front();
    }
}

impl UserControl {
    pub fn sync(&self, config: UserSyncConfig) -> anyhow::Result<()> {
        if !(-720..=840).contains(&config.timezone_offset_minutes) {
            anyhow::bail!("时区偏移须在 -720 至 840 分钟之间");
        }
        let mut users = HashMap::with_capacity(config.users.len());
        for mut user in config.users {
            user.validate()?;
            user.name = user.name.trim().to_owned();
            if users.insert(user.id.clone(), user).is_some() {
                anyhow::bail!("存在重复的用户标识");
            }
        }
        for (peer_id, user_id) in &config.peer_users {
            if peer_id.trim().is_empty() {
                anyhow::bail!("设备标识不能为空");
            }
            if !users.contains_key(user_id) {
                anyhow::bail!("设备绑定的用户不存在");
            }
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("用户状态不可用"))?;
        if inner.timezone_offset_minutes != config.timezone_offset_minutes {
            inner.spend_cache.clear();
        } else {
            inner.spend_cache.retain(|id, _| users.contains_key(id));
        }
        inner.rpm_windows.retain(|id, _| users.contains_key(id));
        inner.timezone_offset_minutes = config.timezone_offset_minutes;
        inner.users = users;
        inner.peer_users = config.peer_users;
        Ok(())
    }

    pub fn resolve_peer(&self, peer_id: &str) -> Option<UserIngress> {
        let inner = self.inner.lock().ok()?;
        let user_id = inner.peer_users.get(peer_id)?;
        let user = inner.users.get(user_id)?;
        Some(UserIngress {
            user_id: user.id.clone(),
            user_name: user.name.clone(),
        })
    }

    pub fn model_rules(&self, user_id: &str) -> anyhow::Result<Vec<UserModelRule>> {
        let inner = self.inner
            .lock()
            .map_err(|_| anyhow::anyhow!("用户状态不可用"))?;
        let user = inner.users.get(user_id).ok_or_else(|| anyhow::anyhow!("用户不存在"))?;
        Ok(user.model_rules.clone())
    }

    pub fn model_allowed_for_client(
        &self,
        user_id: &str,
        model: &str,
        client: crate::model_policy::ClientKind,
    ) -> bool {
        self.inner.lock().is_ok_and(|inner| {
            inner.users.get(user_id).is_some_and(|user| {
                user.model_rules.iter().find(|rule| rule.model == model)
                    .is_none_or(|rule| rule.allows_client(client))
            })
        })
    }

    pub fn model_rules_revision(&self, user_id: &str) -> String {
        let mut rules = self.model_rules(user_id).unwrap_or_default();
        if rules.is_empty() {
            return String::new();
        }
        rules.sort_unstable_by(|a, b| a.model.cmp(&b.model));
        let mut hash = Sha256::new();
        hash.update(b"codexpress-user-model-rules-v1");
        hash.update(
            serde_json::to_vec(&rules).expect("serialize user model rules"),
        );
        format!("{:x}", hash.finalize())
    }

    pub fn check_access(&self, user_id: &str, now: u64) -> Result<(), QuotaRejection> {
        let inner = self.inner.lock().map_err(|_| QuotaRejection {
            status: StatusCode::SERVICE_UNAVAILABLE,
            error_type: "server_error",
            code: "user_state_unavailable",
            message: "用户状态暂不可用".into(),
            retry_after: Some(1),
        })?;
        check_user_active(inner.users.get(user_id), now).map(|_| ())
    }

    pub fn admit(
        &self,
        usage: &crate::usage::UsageStore,
        user_id: &str,
        now: u64,
    ) -> Result<ConcurrencyGuard, QuotaRejection> {
        let now_instant = Instant::now();
        let query_bounds = {
            let mut inner = self.inner.lock().map_err(|_| QuotaRejection {
                status: StatusCode::SERVICE_UNAVAILABLE,
                error_type: "server_error",
                code: "user_state_unavailable",
                message: "用户状态暂不可用".into(),
                retry_after: Some(1),
            })?;
            let user = check_user_active(inner.users.get(user_id), now)?.clone();
            let active = inner.active_requests.get(user_id).copied().unwrap_or(0);
            if user
                .limits
                .max_concurrent_requests
                .is_some_and(|limit| active >= limit as usize)
            {
                return Err(QuotaRejection::rate_limit(
                    "user_concurrency_exceeded",
                    "当前用户并发请求已达上限，请稍后重试",
                    1,
                ));
            }
            if let Some(rpm_limit) = user.limits.rpm {
                let window = inner.rpm_windows.entry(user_id.to_owned()).or_default();
                prune_rpm(window, now_instant);
                if window.len() >= rpm_limit as usize {
                    let retry_after = window
                        .front()
                        .map(|oldest| {
                            Duration::from_secs(60)
                                .saturating_sub(now_instant.saturating_duration_since(*oldest))
                                .as_millis()
                                .div_ceil(1000)
                                .max(1) as u64
                        })
                        .unwrap_or(1);
                    return Err(QuotaRejection::rate_limit(
                        "user_rpm_exceeded",
                        "当前用户请求过于频繁，请稍后重试",
                        retry_after,
                    ));
                }
            }
            if !user.limits.has_spend_limits() {
                if user.limits.rpm.is_some() {
                    inner
                        .rpm_windows
                        .entry(user_id.to_owned())
                        .or_default()
                        .push_back(now_instant);
                }
                *inner.active_requests.entry(user_id.to_owned()).or_insert(0) += 1;
                return Ok(ConcurrencyGuard {
                    user_id: user_id.to_owned(),
                    inner: Arc::downgrade(&self.inner),
                });
            }
            let (day_start, _, month_start, _) = period_bounds(now, inner.timezone_offset_minutes);
            let current_version = usage.spend_version();
            if let Some(cached) = inner.spend_cache.get(user_id).filter(|cached| {
                cached.day_start == day_start
                    && cached.month_start == month_start
                    && cached.spend_version == current_version
            }) {
                if let Some(reason) = exceeded_reason(&user.limits, &cached.totals) {
                    return Err(QuotaRejection::quota_exceeded(exceeded_message(reason)));
                }
                if user.limits.rpm.is_some() {
                    inner
                        .rpm_windows
                        .entry(user_id.to_owned())
                        .or_default()
                        .push_back(now_instant);
                }
                *inner.active_requests.entry(user_id.to_owned()).or_insert(0) += 1;
                return Ok(ConcurrencyGuard {
                    user_id: user_id.to_owned(),
                    inner: Arc::downgrade(&self.inner),
                });
            }
            (inner.timezone_offset_minutes, day_start, month_start)
        };

        let (totals, fetched_version) = usage
            .user_quota_totals_versioned(user_id, query_bounds.1, query_bounds.2)
            .map_err(|_| QuotaRejection {
                status: StatusCode::SERVICE_UNAVAILABLE,
                error_type: "server_error",
                code: "usage_store_unavailable",
                message: "无法校验用户用量配额，请稍后重试".into(),
                retry_after: Some(1),
            })?;

        let mut inner = self.inner.lock().map_err(|_| QuotaRejection {
            status: StatusCode::SERVICE_UNAVAILABLE,
            error_type: "server_error",
            code: "user_state_unavailable",
            message: "用户状态暂不可用".into(),
            retry_after: Some(1),
        })?;
        let user = check_user_active(inner.users.get(user_id), now)?.clone();
        if inner.timezone_offset_minutes == query_bounds.0 {
            let should_update = inner.spend_cache.get(user_id).is_none_or(|existing| {
                existing.day_start != query_bounds.1
                    || existing.month_start != query_bounds.2
                    || existing.spend_version <= fetched_version
            });
            if should_update {
                inner.spend_cache.insert(
                    user_id.to_owned(),
                    CachedSpend {
                        day_start: query_bounds.1,
                        month_start: query_bounds.2,
                        spend_version: fetched_version,
                        totals: totals.clone(),
                    },
                );
            }
        }
        let active = inner.active_requests.get(user_id).copied().unwrap_or(0);
        if user
            .limits
            .max_concurrent_requests
            .is_some_and(|limit| active >= limit as usize)
        {
            return Err(QuotaRejection::rate_limit(
                "user_concurrency_exceeded",
                "当前用户并发请求已达上限，请稍后重试",
                1,
            ));
        }
        if let Some(rpm_limit) = user.limits.rpm {
            let window = inner.rpm_windows.entry(user_id.to_owned()).or_default();
            prune_rpm(window, now_instant);
            if window.len() >= rpm_limit as usize {
                let retry_after = window
                    .front()
                    .map(|oldest| {
                        Duration::from_secs(60)
                            .saturating_sub(now_instant.saturating_duration_since(*oldest))
                            .as_millis()
                            .div_ceil(1000)
                            .max(1) as u64
                    })
                    .unwrap_or(1);
                return Err(QuotaRejection::rate_limit(
                    "user_rpm_exceeded",
                    "当前用户请求过于频繁，请稍后重试",
                    retry_after,
                ));
            }
        }
        if let Some(reason) = exceeded_reason(&user.limits, &totals) {
            return Err(QuotaRejection::quota_exceeded(exceeded_message(reason)));
        }
        if user.limits.rpm.is_some() {
            inner
                .rpm_windows
                .entry(user_id.to_owned())
                .or_default()
                .push_back(now_instant);
        }
        *inner.active_requests.entry(user_id.to_owned()).or_insert(0) += 1;
        Ok(ConcurrencyGuard {
            user_id: user_id.to_owned(),
            inner: Arc::downgrade(&self.inner),
        })
    }

    pub fn snapshot(
        &self,
        usage: &crate::usage::UsageStore,
        user_id: &str,
        now: u64,
    ) -> anyhow::Result<Option<UserQuotaSnapshot>> {
        let (user, active, timezone_offset_minutes) = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("用户状态不可用"))?;
            let Some(user) = inner.users.get(user_id).cloned() else {
                return Ok(None);
            };
            let active = inner.active_requests.get(user_id).copied().unwrap_or(0);
            (user, active, inner.timezone_offset_minutes)
        };
        let (day_start, next_day_start, month_start, next_month_start) =
            period_bounds(now, timezone_offset_minutes);
        let totals = usage.user_quota_totals(&user.id, day_start, month_start)?;
        let quota_exceeded = exceeded_reason(&user.limits, &totals).map(str::to_owned);
        Ok(Some(UserQuotaSnapshot {
            user_id: user.id,
            name: user.name,
            enabled: user.enabled,
            expires_at: user.expires_at,
            limits: user.limits,
            active_requests: active,
            totals,
            day_start,
            next_day_start,
            month_start,
            next_month_start,
            timezone_offset_minutes,
            quota_exceeded,
        }))
    }

    pub fn all_snapshots(
        &self,
        usage: &crate::usage::UsageStore,
        now: u64,
    ) -> anyhow::Result<Vec<UserQuotaSnapshot>> {
        let (mut users, active_map, timezone_offset_minutes) = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("用户状态不可用"))?;
            let users: Vec<_> = inner.users.values().cloned().collect();
            let active_map = inner.active_requests.clone();
            (users, active_map, inner.timezone_offset_minutes)
        };
        users.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        let (day_start, next_day_start, month_start, next_month_start) =
            period_bounds(now, timezone_offset_minutes);
        let mut snapshots = Vec::with_capacity(users.len());
        for user in users {
            let totals = usage.user_quota_totals(&user.id, day_start, month_start)?;
            let quota_exceeded = exceeded_reason(&user.limits, &totals).map(str::to_owned);
            let active_requests = active_map.get(&user.id).copied().unwrap_or(0);
            snapshots.push(UserQuotaSnapshot {
                user_id: user.id,
                name: user.name,
                enabled: user.enabled,
                expires_at: user.expires_at,
                limits: user.limits,
                active_requests,
                totals,
                day_start,
                next_day_start,
                month_start,
                next_month_start,
                timezone_offset_minutes,
                quota_exceeded,
            });
        }
        Ok(snapshots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{Ingress, TokenDetails, UsageRecord, UsageStore};

    fn test_user(id: &str, limits: UserLimits) -> UserRecord {
        UserRecord {
            id: id.into(),
            name: format!("User {id}"),
            enabled: true,
            expires_at: None,
            limits,
            model_rules: Vec::new(),
        }
    }

    fn record_cost(store: &UsageStore, attempt_id: &str, user_id: &str, started_at: u64, input: u64, output: u64) {
        let mut record = UsageRecord {
            attempt_id: attempt_id.into(),
            request_id: format!("req-{attempt_id}"),
            ingress: Ingress::Ssh,
            source_id: "src-1".into(),
            source_name: "Source 1".into(),
            model: "gpt-6.1-sol".into(),
            started_at,
            status: "success".into(),
            input_tokens: input,
            output_tokens: output,
            cached_input_tokens: 0,
            token_details: TokenDetails {
                output_available: true,
                remote_user_id: Some(user_id.into()),
                remote_user_name: Some(format!("User {user_id}")),
                ..Default::default()
            },
            complete: true,
            latency_ms: 50,
            first_token_latency_ms: Some(10),
            generation_ms: Some(40),
        };
        record.token_details.source_kind = Some("api".into());
        store.record(record).unwrap();
    }

    #[test]
    fn period_bounds_handles_timezone_day_month_year_and_leap_day() {
        // 2024-02-29 23:59:59 UTC+8 == 2024-02-29 15:59:59 UTC (1709222399)
        let feb29_late = 1_709_222_399;
        let (day_start, next_day, month_start, next_month) = period_bounds(feb29_late, 480);
        // 2024-02-29 00:00:00 +0800 == 2024-02-28 16:00:00 UTC (1709136000)
        assert_eq!(day_start, 1_709_136_000);
        assert_eq!(next_day, 1_709_222_400);
        // 2024-02-01 00:00:00 +0800 == 2024-01-31 16:00:00 UTC (1706716800)
        assert_eq!(month_start, 1_706_716_800);
        // 2024-03-01 00:00:00 +0800 == 2024-02-29 16:00:00 UTC (1709222400)
        assert_eq!(next_month, 1_709_222_400);

        // One second later: 2024-03-01 00:00:00 +0800
        let (d2, _, m2, nm2) = period_bounds(feb29_late + 1, 480);
        assert_eq!(d2, 1_709_222_400);
        assert_eq!(m2, 1_709_222_400);
        // 2024-04-01 00:00:00 +0800 == 2024-03-31 16:00:00 UTC (1711900800)
        assert_eq!(nm2, 1_711_900_800);

        // Year boundary in UTC-5 (-300 min): 2026-12-31 23:00:00 EST == 2027-01-01 04:00:00 UTC (1798776000)
        let ny_eve = 1_798_776_000;
        let (dy, ndy, my, nmy) = period_bounds(ny_eve, -300);
        // 2026-12-31 00:00:00 -0500 == 2026-12-31 05:00:00 UTC (1798693200)
        assert_eq!(dy, 1_798_693_200);
        assert_eq!(ndy, 1_798_779_600);
        // 2026-12-01 00:00:00 -0500 == 2026-12-01 05:00:00 UTC (1796101200)
        assert_eq!(my, 1_796_101_200);
        // 2027-01-01 00:00:00 -0500 == 2027-01-01 05:00:00 UTC (1798779600)
        assert_eq!(nmy, 1_798_779_600);
    }

    #[test]
    fn admit_enforces_enabled_expiry_concurrency_rpm_and_spend_cache_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(&dir.path().join("usage.sqlite")).unwrap();
        let control = UserControl::default();
        let now = 1_709_222_300; // 2024-02-29 in UTC+8

        let mut alice = test_user(
            "alice",
            UserLimits {
                max_concurrent_requests: Some(2),
                rpm: Some(3),
                daily_usd: Some(0.01),
                ..Default::default()
            },
        );
        alice.expires_at = Some(now + 100);
        control
            .sync(UserSyncConfig {
                timezone_offset_minutes: 480,
                users: vec![alice.clone()],
                peer_users: HashMap::from([("peer-1".into(), "alice".into())]),
            })
            .unwrap();

        assert_eq!(
            control.resolve_peer("peer-1"),
            Some(UserIngress {
                user_id: "alice".into(),
                user_name: "User alice".into()
            })
        );

        // Concurrency guard: 2 allowed, 3rd rejected, dropping 1 frees slot.
        let g1 = control.admit(&store, "alice", now).unwrap();
        let g2 = control.admit(&store, "alice", now).unwrap();
        let err = control.admit(&store, "alice", now).err().unwrap();
        assert_eq!(err.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(err.code, "user_concurrency_exceeded");
        assert_eq!(err.retry_after, Some(1));
        drop(g1);

        // 3rd request succeeds within RPM=3, 4th hits RPM limit after releasing concurrency slots.
        let g3 = control.admit(&store, "alice", now).unwrap();
        drop(g2);
        drop(g3);
        let rpm_err = control.admit(&store, "alice", now).err().unwrap();
        assert_eq!(rpm_err.code, "user_rpm_exceeded");
        assert!(rpm_err.retry_after.is_some());

        // Clear RPM window via sync with higher RPM and test daily USD limit + spend_version cache refresh.
        alice.limits.rpm = None;
        control
            .sync(UserSyncConfig {
                timezone_offset_minutes: 480,
                users: vec![alice.clone()],
                peer_users: HashMap::from([("peer-1".into(), "alice".into())]),
            })
            .unwrap();
        // Record 1M input tokens of gpt-6.1-sol -> >= $0.01 (cache invalidates automatically).
        record_cost(&store, "a-1", "alice", now, 1_000_000, 0);
        let quota_err = control.admit(&store, "alice", now).err().unwrap();
        assert_eq!(quota_err.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(quota_err.error_type, "insufficient_quota");
        assert_eq!(quota_err.code, "user_quota_exceeded");
        assert_eq!(quota_err.retry_after, None);

        // Next day resets daily_usd even though total is unchanged.
        let _next_day_guard = control.admit(&store, "alice", now + 200);
        // Wait: alice expires at now + 100! So now + 200 hits expiry (403).
        let exp_err = _next_day_guard.err().unwrap();
        assert_eq!(exp_err.status, StatusCode::FORBIDDEN);
        assert_eq!(exp_err.code, "user_expired");

        // Extend expiry and verify next day passes daily_usd.
        alice.expires_at = None;
        control
            .sync(UserSyncConfig {
                timezone_offset_minutes: 480,
                users: vec![alice.clone()],
                peer_users: HashMap::new(),
            })
            .unwrap();
        let next_day_guard = control.admit(&store, "alice", now + 200).unwrap();
        drop(next_day_guard);

        // Disabled user returns 403 on check_access and admit.
        alice.enabled = false;
        control
            .sync(UserSyncConfig {
                timezone_offset_minutes: 480,
                users: vec![alice],
                peer_users: HashMap::new(),
            })
            .unwrap();
        assert_eq!(
            control.check_access("alice", now).unwrap_err().code,
            "user_disabled"
        );
        assert_eq!(
            control.admit(&store, "alice", now).err().unwrap().code,
            "user_disabled"
        );
    }

    #[test]
    fn user_model_rules_validate_bounds_and_client_visibility() {
        let bad_compact = UserModelRule {
            model: "gpt-6.1-sol".into(),
            enabled: true,
            clients: None,
            context_window: Some(100_000),
            auto_compact_token_limit: Some(100_001),
        };
        assert!(bad_compact.validate().is_err());

        let exact_equal = UserModelRule {
            model: "gpt-6.1-sol".into(),
            enabled: true,
            clients: Some(vec![crate::model_policy::ClientKind::Omp]),
            context_window: Some(100_000),
            auto_compact_token_limit: Some(100_000),
        };
        assert!(exact_equal.validate().is_ok());

        let control = UserControl::default();
        let mut user = test_user("alice", UserLimits::default());
        user.model_rules = vec![
            exact_equal,
            UserModelRule {
                model: "gpt-6.2-sol".into(),
                enabled: false,
                clients: None,
                context_window: None,
                auto_compact_token_limit: None,
            },
        ];
        control
            .sync(UserSyncConfig {
                timezone_offset_minutes: 480,
                users: vec![user],
                peer_users: HashMap::new(),
            })
            .unwrap();

        assert!(control.model_allowed_for_client("alice", "gpt-6.1-sol", crate::model_policy::ClientKind::Omp));
        assert!(!control.model_allowed_for_client("alice", "gpt-6.1-sol", crate::model_policy::ClientKind::Codex));
        assert!(!control.model_allowed_for_client("alice", "gpt-6.2-sol", crate::model_policy::ClientKind::Omp));
        assert!(control.model_allowed_for_client("alice", "unruled-model", crate::model_policy::ClientKind::Codex));
        assert!(!control.model_rules_revision("alice").is_empty());
        assert!(control.model_rules_revision("unknown").is_empty());
    }
}
