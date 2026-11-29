//! Per-user quota totals and usage aggregation.
use super::{
    requests::{self, Query, ATTEMPT_ROWS, FILTERS},
    StoreData,
};
use crate::users::{validate_user_id, UserQuotaTotals};
use anyhow::{ensure, Result};
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn quota_totals(
    data: &StoreData,
    user_id: &str,
    day_start: u64,
    month_start: u64,
) -> Result<UserQuotaTotals> {
    validate_user_id(user_id)?;
    let day = day_start.min(i64::MAX as u64) as i64;
    let month = month_start.min(i64::MAX as u64) as i64;
    let totals = data.connection.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN started_at>=?2 THEN COALESCE(json_extract(metadata,'$.cost.total_usd'),0.0) ELSE 0.0 END),0.0),
            COALESCE(SUM(CASE WHEN started_at>=?3 THEN COALESCE(json_extract(metadata,'$.cost.total_usd'),0.0) ELSE 0.0 END),0.0),
            COALESCE(SUM(COALESCE(json_extract(metadata,'$.cost.total_usd'),0.0)),0.0),
            COALESCE(SUM(CASE WHEN started_at>=?2 THEN input_tokens+output_tokens ELSE 0 END),0),
            COALESCE(SUM(CASE WHEN started_at>=?3 THEN input_tokens+output_tokens ELSE 0 END),0),
            COALESCE(SUM(input_tokens+output_tokens),0)
        FROM usage WHERE user_id=?1",
        params![user_id, day, month],
        |row| {
            Ok(UserQuotaTotals {
                daily_usd: row.get(0)?,
                monthly_usd: row.get(1)?,
                total_usd: row.get(2)?,
                daily_tokens: row.get::<_, i64>(3)?.max(0) as u64,
                monthly_tokens: row.get::<_, i64>(4)?.max(0) as u64,
                total_tokens: row.get::<_, i64>(5)?.max(0) as u64,
            })
        },
    )?;
    Ok(totals)
}

#[derive(Default)]
struct UserAggregate {
    user_id: Option<String>,
    user_name: Option<String>,
    requests: u64,
    successes: u64,
    failures: u64,
    active_requests: u64,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    total_tokens: u64,
    total_usd: Option<f64>,
    priced_requests: u64,
    unpriced_requests: u64,
}

pub(super) fn summary(data: &StoreData, payload: &Value) -> Result<Value> {
    let object = payload
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("查询参数必须为对象"))?;
    for key in object.keys() {
        let valid = matches!(
            key.as_str(),
            "from" | "to" | "source_id" | "model" | "ingress" | "status"
        );
        ensure!(valid, "未知查询参数：{key}");
    }
    let query = Query::parse(payload, false)?;
    let bindings = query.bindings();
    let mut rows: BTreeMap<Option<String>, UserAggregate> = BTreeMap::new();
    let sql = format!(
        "WITH attempts AS ({ATTEMPT_ROWS}), filtered AS (SELECT * FROM attempts WHERE {FILTERS})
        SELECT
            user_id,
            (SELECT json_extract(f2.metadata,'$.token_details.remote_user_name')
             FROM filtered f2
             WHERE f2.user_id IS filtered.user_id
               AND json_extract(f2.metadata,'$.token_details.remote_user_name') IS NOT NULL
             ORDER BY f2.attempt DESC LIMIT 1),
            COUNT(*),
            SUM(status='success'),
            SUM(status NOT IN ('success','active')),
            SUM(input_tokens),
            SUM(output_tokens),
            SUM(cached_input_tokens),
            SUM(input_tokens+output_tokens),
            SUM(json_extract(metadata,'$.cost.total_usd')),
            SUM(COALESCE(json_type(metadata,'$.cost.total_usd') IN ('integer','real'),0)),
            SUM(CASE WHEN json_type(metadata,'$.cost.total_usd') IN ('integer','real') THEN 0 ELSE 1 END)
        FROM filtered
        GROUP BY user_id"
    );
    let mut statement = data.connection.prepare(&sql)?;
    for row in statement.query_map(rusqlite::params_from_iter(bindings.iter()), |row| {
        Ok(UserAggregate {
            user_id: row.get::<_, Option<String>>(0)?,
            user_name: row.get::<_, Option<String>>(1)?,
            requests: row.get::<_, i64>(2)?.max(0) as u64,
            successes: row.get::<_, i64>(3)?.max(0) as u64,
            failures: row.get::<_, i64>(4)?.max(0) as u64,
            active_requests: 0,
            input_tokens: row.get::<_, i64>(5)?.max(0) as u64,
            output_tokens: row.get::<_, i64>(6)?.max(0) as u64,
            cached_input_tokens: row.get::<_, i64>(7)?.max(0) as u64,
            total_tokens: row.get::<_, i64>(8)?.max(0) as u64,
            total_usd: row.get::<_, Option<f64>>(9)?,
            priced_requests: row.get::<_, i64>(10)?.max(0) as u64,
            unpriced_requests: row.get::<_, i64>(11)?.max(0) as u64,
        })
    })? {
        let item = row?;
        rows.insert(item.user_id.clone(), item);
    }

    let active = requests::active_records(data, &query)?;
    for record in active.iter().filter(|record| requests::log_matches(&query, record)) {
        let user_id = record["token_details"]["remote_user_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let user_name = record["token_details"]["remote_user_name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let entry = rows.entry(user_id.clone()).or_insert_with(|| UserAggregate {
            user_id,
            user_name: user_name.clone(),
            ..Default::default()
        });
        if user_name.is_some() {
            entry.user_name = user_name;
        }
        let input = record["input_tokens"].as_u64().unwrap_or(0);
        let output = record["output_tokens"].as_u64().unwrap_or(0);
        let cached = record["cached_input_tokens"].as_u64().unwrap_or(0);
        entry.requests = entry.requests.saturating_add(1);
        entry.active_requests = entry.active_requests.saturating_add(1);
        entry.input_tokens = entry.input_tokens.saturating_add(input);
        entry.output_tokens = entry.output_tokens.saturating_add(output);
        entry.cached_input_tokens = entry.cached_input_tokens.saturating_add(cached);
        entry.total_tokens = entry
            .total_tokens
            .saturating_add(input.saturating_add(output));
        if let Some(usd) = record["cost"]["total_usd"].as_f64() {
            entry.total_usd = Some(entry.total_usd.unwrap_or(0.0) + usd);
            entry.priced_requests = entry.priced_requests.saturating_add(1);
        } else {
            entry.unpriced_requests = entry.unpriced_requests.saturating_add(1);
        }
    }

    let mut list: Vec<_> = rows.into_values().collect();
    list.sort_by(|a, b| {
        b.total_usd
            .unwrap_or(-1.0)
            .total_cmp(&a.total_usd.unwrap_or(-1.0))
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            .then_with(|| a.user_id.cmp(&b.user_id))
    });

    let users: Vec<Value> = list
        .into_iter()
        .map(|row| {
            json!({
                "user_id": row.user_id,
                "user_name": row.user_name,
                "requests": row.requests,
                "successes": row.successes,
                "failures": row.failures,
                "active_requests": row.active_requests,
                "input_tokens": row.input_tokens,
                "output_tokens": row.output_tokens,
                "cached_input_tokens": row.cached_input_tokens,
                "total_tokens": row.total_tokens,
                "total_usd": row.total_usd,
                "priced_requests": row.priced_requests,
                "unpriced_requests": row.unpriced_requests,
            })
        })
        .collect();

    Ok(json!({
        "users": users,
        "from": query.from,
        "to": query.to,
        "fetched_at": crate::model::now()
    }))
}
