//! 用量统计只读聚合接口（`/api/v1/usage/overview`）。

use axum::{
    extract::{Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use tauri::Manager;

use crate::app_config::AppType;
use crate::database::Database;
use crate::services::usage_stats::{
    DailyStats, LogFilters, ModelStats, ProviderStats, UsageSummary, UsageSummaryByApp,
};
use crate::settings::{get_settings, AppSettings};
use crate::store::AppState;

use super::config::now_millis;
use super::LanCompanionManager;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageOverviewQuery {
    pub start_date: Option<i64>,
    pub end_date: Option<i64>,
    pub app_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanRequestLogItem {
    pub request_id: String,
    pub app_type: String,
    pub provider_name: String,
    pub model: String,
    pub status_code: u16,
    pub latency_ms: u64,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_creation_tokens: u32,
    pub cache_read_tokens: u32,
    pub total_cost_usd: String,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanUsageOverview {
    pub generated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_date: Option<String>,
    pub currency: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange_rates: Option<BTreeMap<String, f64>>,
    pub summary: UsageSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub visible_apps: Vec<String>,
    pub by_app: Vec<UsageSummaryByApp>,
    pub trends: Vec<DailyStats>,
    pub providers: Vec<ProviderStats>,
    pub models: Vec<ModelStats>,
    pub recent_logs: Vec<LanRequestLogItem>,
}

pub fn aggregate_summaries(items: &[UsageSummary]) -> UsageSummary {
    let mut total_requests = 0u64;
    let mut success_count = 0.0f64;
    let mut total_cost = 0.0f64;
    let mut input = 0u64;
    let mut output = 0u64;
    let mut cache_create = 0u64;
    let mut cache_read = 0u64;

    for s in items {
        total_requests += s.total_requests;
        success_count += (s.total_requests as f64) * (s.success_rate as f64) / 100.0;
        if let Ok(c) = s.total_cost.parse::<f64>() {
            if c.is_finite() {
                total_cost += c;
            }
        }
        input += s.total_input_tokens;
        output += s.total_output_tokens;
        cache_create += s.total_cache_creation_tokens;
        cache_read += s.total_cache_read_tokens;
    }

    let real_total = input + output + cache_create + cache_read;
    let cacheable = input + cache_create + cache_read;
    let hit_rate = if cacheable > 0 {
        cache_read as f64 / cacheable as f64
    } else {
        0.0
    };
    let success_rate = if total_requests > 0 {
        ((success_count.round() / total_requests as f64) * 100.0) as f32
    } else {
        0.0
    };

    UsageSummary {
        total_requests,
        total_cost: format!("{total_cost:.6}"),
        total_input_tokens: input,
        total_output_tokens: output,
        total_cache_creation_tokens: cache_create,
        total_cache_read_tokens: cache_read,
        success_rate,
        real_total_tokens: real_total,
        cache_hit_rate: hit_rate,
    }
}

/// Returns ordered visible app IDs matching desktop `UsageDashboard.tsx` (`KNOWN_APP_TYPES`).
/// `claude-desktop` folds into `claude` and takes the earlier rank when visible.
pub fn ordered_visible_usage_apps(settings: &AppSettings) -> Vec<String> {
    const CANDIDATES: [AppType; 17] = [
        AppType::Claude,
        AppType::Codex,
        AppType::Gemini,
        AppType::GrokBuild,
        AppType::OpenCode,
        AppType::Pi,
        AppType::Mcode,
        AppType::Kimi,
        AppType::Dsh,
        AppType::Agy,
        AppType::Omp,
        AppType::Copilot,
        AppType::WorkBuddy,
        AppType::Codebuddy,
        AppType::ZCode,
        AppType::Qoder,
        AppType::StepCode,
    ];
    let visible = settings.visible_apps.clone().unwrap_or_default();
    let ordered = AppType::ordered(settings.app_order.as_deref());
    let rank: HashMap<AppType, usize> = ordered
        .into_iter()
        .enumerate()
        .map(|(i, a)| (a, i))
        .collect();

    let mut items: Vec<(usize, usize, String)> = CANDIDATES
        .into_iter()
        .enumerate()
        .filter_map(|(idx, app)| {
            let source_apps: &[AppType] = if app == AppType::Claude {
                &[AppType::Claude, AppType::ClaudeDesktop]
            } else {
                std::slice::from_ref(&app)
            };
            let min_rank = source_apps
                .iter()
                .filter(|id| visible.is_visible(id))
                .map(|id| rank.get(id).copied().unwrap_or(usize::MAX))
                .min()?;
            Some((min_rank, idx, app.as_str().to_string()))
        })
        .collect();
    items.sort_by_key(|(r, idx, _)| (*r, *idx));
    items.into_iter().map(|(_, _, id)| id).collect()
}

pub fn query_usage_overview_blocking(
    db: &Database,
    start_date: Option<i64>,
    end_date: Option<i64>,
    app_type: Option<&str>,
) -> Result<LanUsageOverview, String> {
    let settings = get_settings();
    let visible_apps = ordered_visible_usage_apps(&settings);
    let usage_display = settings.usage_display.unwrap_or_default();
    let currency = usage_display
        .currency
        .clone()
        .unwrap_or_else(|| "USD".to_string());
    let exchange_rates = {
        let mut merged = BTreeMap::new();
        for (k, v) in usage_display.auto_exchange_rates {
            merged.insert(k, v);
        }
        for (k, v) in usage_display.exchange_rates {
            merged.insert(k, v);
        }
        (!merged.is_empty()).then_some(merged)
    };

    let clean_app = app_type
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all");

    let first_date = db
        .get_first_usage_date(None, None, None)
        .map_err(|e| e.to_string())?;

    let by_app = db
        .get_usage_summary_by_app(start_date, end_date, None, None)
        .map_err(|e| e.to_string())?;

    let summary = if let Some(app) = clean_app {
        by_app
            .iter()
            .find(|row| row.app_type == app)
            .map(|row| row.summary.clone())
            .unwrap_or_else(|| aggregate_summaries(&[]))
    } else {
        let all_summaries: Vec<UsageSummary> = by_app.iter().map(|r| r.summary.clone()).collect();
        aggregate_summaries(&all_summaries)
    };

    let trends = db
        .get_daily_trends(start_date, end_date, clean_app, None, None)
        .map_err(|e| e.to_string())?;

    let providers = db
        .get_provider_stats(start_date, end_date, clean_app, None, None)
        .map_err(|e| e.to_string())?;

    let models = db
        .get_model_stats(start_date, end_date, clean_app, None, None)
        .map_err(|e| e.to_string())?;

    let filters = LogFilters {
        app_type: clean_app.map(str::to_string),
        start_date,
        end_date,
        ..Default::default()
    };
    let logs = db
        .get_request_logs(&filters, 1, 30)
        .map_err(|e| e.to_string())?;

    let recent_logs = logs
        .data
        .into_iter()
        .map(|row| LanRequestLogItem {
            request_id: row.request_id,
            app_type: row.app_type,
            provider_name: row.provider_name.unwrap_or(row.provider_id),
            model: row.model,
            status_code: row.status_code,
            latency_ms: row.latency_ms,
            input_tokens: row.fresh_input_tokens,
            output_tokens: row.output_tokens,
            cache_creation_tokens: row.cache_creation_tokens,
            cache_read_tokens: row.cache_read_tokens,
            total_cost_usd: row.total_cost_usd,
            created_at: row.created_at,
            error_message: row
                .error_message
                .map(|m| m.lines().next().unwrap_or(&m).chars().take(120).collect()),
        })
        .collect();

    Ok(LanUsageOverview {
        generated_at: now_millis(),
        first_date,
        currency,
        exchange_rates,
        summary,
        visible_apps,
        by_app,
        trends,
        providers,
        models,
        recent_logs,
    })
}

pub async fn get_usage_overview(
    State(manager): State<LanCompanionManager>,
    Query(query): Query<UsageOverviewQuery>,
) -> Result<(StatusCode, Json<LanUsageOverview>), (StatusCode, String)> {
    let Some(app) = manager.app_handle() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "App state unavailable".to_string(),
        ));
    };
    let Some(state) = app.try_state::<AppState>() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Database unavailable".to_string(),
        ));
    };
    let db = state.db.clone();
    let result = tokio::task::spawn_blocking(move || {
        query_usage_overview_blocking(
            &db,
            query.start_date,
            query.end_date,
            query.app_type.as_deref(),
        )
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok((StatusCode::OK, Json(result)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::VisibleApps;

    #[test]
    fn ordered_visible_usage_apps_respects_order_and_folds_claude_desktop() {
        let mut settings = AppSettings::default();
        settings.app_order = Some(vec![
            "kimi".to_string(),
            "claude-desktop".to_string(),
            "codex".to_string(),
            "claude".to_string(),
        ]);
        let mut vis = VisibleApps::default();
        vis.claude = false;
        vis.claude_desktop = true;
        vis.codex = true;
        vis.kimi = true;
        vis.gemini = false;
        settings.visible_apps = Some(vis);

        let apps = ordered_visible_usage_apps(&settings);
        let kimi_pos = apps.iter().position(|a| a == "kimi").unwrap();
        let claude_pos = apps.iter().position(|a| a == "claude").unwrap();
        let codex_pos = apps.iter().position(|a| a == "codex").unwrap();
        assert!(kimi_pos < claude_pos && claude_pos < codex_pos);
        assert!(!apps.iter().any(|a| a == "claude-desktop"));
        assert!(!apps.iter().any(|a| a == "gemini"));
    }

    #[test]
    fn usage_overview_serializes_visible_apps_camel_case() {
        let ov = LanUsageOverview {
            generated_at: 1,
            first_date: None,
            currency: "USD".to_string(),
            exchange_rates: None,
            summary: aggregate_summaries(&[]),
            visible_apps: vec!["claude".to_string(), "codex".to_string()],
            by_app: Vec::new(),
            trends: Vec::new(),
            providers: Vec::new(),
            models: Vec::new(),
            recent_logs: Vec::new(),
        };
        let v = serde_json::to_value(&ov).unwrap();
        assert_eq!(
            v["visibleApps"],
            serde_json::json!(["claude", "codex"])
        );
    }
}
