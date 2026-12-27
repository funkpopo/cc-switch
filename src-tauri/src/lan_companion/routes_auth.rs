//! 授权中心只读账号与额度聚合接口（`/api/v1/auth/overview` & `/api/v1/auth/refresh`）。
//!
//! 严格只读：不暴露任何 OAuth Token / Refresh Token / API Key / 本地路径，
//! 也不提供任何增删改或切号能力。Antigravity 非当前登录账号绝不启动 `agy` CLI。

use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

use crate::app_config::AppType;
use crate::commands::{
    AgyAccountState, ClaudeAccountState, CodebuddyAccountState, CodexOAuthState,
    CopilotAuthState, QoderAuthState, StepCodeAccountState, WorkBuddyAccountState, XaiOAuthState,
};
use crate::provider::PaceWindow;
use crate::proxy::providers::copilot_auth::CopilotUsageResponse;
use crate::services::codebuddy_account::CodebuddyQuota;
use crate::services::dsh_account::DshAccountStatus;
use crate::services::kimi_oauth::KimiOAuthManager;
use crate::services::subscription::{CredentialStatus, QuotaTier, SubscriptionQuota};
use crate::services::workbuddy_account::quota::{QuotaUnavailable, WorkBuddyQuota};
use crate::settings::{get_settings, AppSettings};
use crate::store::AppState;

use super::config::now_millis;
use super::LanCompanionManager;

const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const WARN_BELOW_PERCENT: f64 = 20.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanAuthOverview {
    pub generated_at: i64,
    pub quota_display: String,
    pub show_quota_pace: bool,
    pub manual_only: bool,
    pub refreshing: bool,
    pub sections: Vec<LanAuthSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanAuthSection {
    pub target: String,
    pub name: String,
    pub icon: String,
    pub accounts: Vec<LanAuthAccount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanAuthAccount {
    pub id: String,
    pub login: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    pub domain: String,
    pub is_default: bool,
    pub requires_reauth: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queried_at: Option<i64>,
    /// "ok" | "loading" | "idle" | "failed" | "note"
    pub quota_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<String>,
    #[serde(default)]
    pub rows: Vec<LanQuotaRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanQuotaRow {
    pub key: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_seconds: Option<u64>,
    pub warn: bool,
    pub exhausted: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AuthRefreshRequest {
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedQuotaEntry {
    pub updated_at: Instant,
    pub queried_at_ms: Option<i64>,
    pub quota_status: String,
    pub badge: Option<String>,
    pub note: Option<String>,
    pub error: Option<String>,
    pub extras: Vec<String>,
    pub rows: Vec<LanQuotaRow>,
}

impl CachedQuotaEntry {
    fn from_subscription(quota: &SubscriptionQuota) -> Self {
        if matches!(quota.credential_status, CredentialStatus::NotFound) {
            return Self {
                updated_at: Instant::now(),
                queried_at_ms: quota.queried_at,
                quota_status: "idle".to_string(),
                badge: quota.plan_name.clone(),
                note: quota.credential_message.clone(),
                error: None,
                extras: Vec::new(),
                rows: Vec::new(),
            };
        }
        if !quota.success {
            let reason = quota
                .error
                .clone()
                .or_else(|| quota.credential_message.clone())
                .unwrap_or_else(|| "Query failed".to_string());
            return Self {
                updated_at: Instant::now(),
                queried_at_ms: quota.queried_at,
                quota_status: "failed".to_string(),
                badge: quota.plan_name.clone(),
                note: None,
                error: Some(sanitize_error(&reason)),
                extras: Vec::new(),
                rows: Vec::new(),
            };
        }

        let mut rows: Vec<LanQuotaRow> = quota.tiers.iter().map(tier_to_row).collect();
        let mut extras = Vec::new();
        if let Some(extra) = &quota.extra_usage {
            if extra.is_enabled {
                let currency = extra.currency.as_deref().unwrap_or("USD");
                match (extra.used_credits, extra.monthly_limit) {
                    (Some(used), Some(limit)) => {
                        extras.push(format!("Extra {used:.2} / {limit:.2} {currency}"));
                    }
                    (Some(used), None) => {
                        extras.push(format!("Extra {used:.2} {currency}"));
                    }
                    _ => {}
                }
            }
        }
        if let Some(bal) = quota.credits_balance {
            extras.push(format!("Credits ${bal:.2}"));
        }
        if let Some(rc) = &quota.reset_credits {
            let n = rc.expires_at.len();
            if n > 0 {
                extras.push(format!("{n} resets"));
            }
        }
        if rows.is_empty() && !extras.is_empty() {
            let first = extras.remove(0);
            rows.push(LanQuotaRow {
                key: "extra".to_string(),
                label: "Credits".to_string(),
                used_percent: None,
                left_percent: None,
                value_text: Some(first),
                resets_at: None,
                window_seconds: None,
                warn: false,
                exhausted: false,
            });
        }
        let status = if rows.is_empty() { "note" } else { "ok" };
        Self {
            updated_at: Instant::now(),
            queried_at_ms: quota.queried_at.or_else(|| Some(now_millis())),
            quota_status: status.to_string(),
            badge: quota.plan_name.clone(),
            note: if rows.is_empty() {
                Some("No quota tiers".to_string())
            } else {
                None
            },
            error: None,
            extras,
            rows,
        }
    }

    fn from_copilot(resp: &CopilotUsageResponse) -> Self {
        let mut rows = Vec::new();
        let reset = if resp.quota_reset_date.trim().is_empty() {
            None
        } else {
            Some(resp.quota_reset_date.clone())
        };
        let items = [
            ("premium", "Premium", &resp.quota_snapshots.premium_interactions),
            ("chat", "Chat", &resp.quota_snapshots.chat),
            ("completions", "Completions", &resp.quota_snapshots.completions),
        ];
        for (key, label, d) in items {
            if d.has_quota == Some(false) {
                continue;
            }
            if d.unlimited {
                rows.push(LanQuotaRow {
                    key: key.to_string(),
                    label: label.to_string(),
                    used_percent: None,
                    left_percent: None,
                    value_text: Some("Unlimited".to_string()),
                    resets_at: reset.clone(),
                    window_seconds: Some(30 * 24 * 3600),
                    warn: false,
                    exhausted: false,
                });
            } else {
                let left = d.percent_remaining.clamp(0.0, 100.0);
                let used = (100.0 - left).clamp(0.0, 100.0);
                rows.push(LanQuotaRow {
                    key: key.to_string(),
                    label: label.to_string(),
                    used_percent: Some(used),
                    left_percent: Some(left),
                    value_text: Some(format!("{}/{}", d.remaining, d.entitlement)),
                    resets_at: reset.clone(),
                    window_seconds: Some(30 * 24 * 3600),
                    warn: left > 0.0 && left < WARN_BELOW_PERCENT,
                    exhausted: left <= 0.0,
                });
            }
        }
        let badge = resp
            .access_type_sku
            .as_deref()
            .and_then(|sku| {
                if sku.contains("free") {
                    Some("Free")
                } else if sku.contains("max") {
                    Some("Max")
                } else if sku.contains("pro_plus") || sku.contains("pro+") {
                    Some("Pro+")
                } else if sku.contains("pro") {
                    Some("Pro")
                } else {
                    None
                }
            })
            .map(str::to_string)
            .or_else(|| {
                let p = resp.copilot_plan.trim();
                (!p.is_empty()).then(|| p.to_string())
            });
        Self {
            updated_at: Instant::now(),
            queried_at_ms: Some(now_millis()),
            quota_status: if rows.is_empty() { "note" } else { "ok" }.to_string(),
            badge,
            note: None,
            error: None,
            extras: Vec::new(),
            rows,
        }
    }

    fn from_credits(
        plan_name: Option<String>,
        total: f64,
        remaining: f64,
        used: f64,
        unlimited: bool,
        queried_at: Option<i64>,
        expiries: Option<Vec<crate::services::workbuddy_account::quota::WorkBuddyCreditExpiry>>,
        error: Option<String>,
        note: Option<String>,
    ) -> Self {
        if let Some(err) = error {
            return Self {
                updated_at: Instant::now(),
                queried_at_ms: queried_at,
                quota_status: "failed".to_string(),
                badge: plan_name,
                note: None,
                error: Some(sanitize_error(&err)),
                extras: Vec::new(),
                rows: Vec::new(),
            };
        }
        if total <= 0.0 && !unlimited && note.is_some() {
            return Self {
                updated_at: Instant::now(),
                queried_at_ms: queried_at,
                quota_status: "note".to_string(),
                badge: plan_name,
                note,
                error: None,
                extras: Vec::new(),
                rows: Vec::new(),
            };
        }
        let mut rows = Vec::new();
        if unlimited {
            rows.push(LanQuotaRow {
                key: "credits".to_string(),
                label: "Credits".to_string(),
                used_percent: None,
                left_percent: None,
                value_text: Some(format!("Used {used:.0} · ∞")),
                resets_at: None,
                window_seconds: None,
                warn: false,
                exhausted: false,
            });
        } else if total > 0.0 {
            let left = ((remaining / total) * 100.0).clamp(0.0, 100.0);
            let used_pct = (100.0 - left).clamp(0.0, 100.0);
            let earliest_exp = expiries
                .as_ref()
                .and_then(|list| list.iter().filter_map(|e| e.expires_at).next())
                .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms).map(|d| d.to_rfc3339()));
            rows.push(LanQuotaRow {
                key: "credits".to_string(),
                label: "Credits".to_string(),
                used_percent: Some(used_pct),
                left_percent: Some(left),
                value_text: Some(format!("{remaining:.0} / {total:.0}")),
                resets_at: earliest_exp,
                window_seconds: None,
                warn: left > 0.0 && left < WARN_BELOW_PERCENT,
                exhausted: left <= 0.0,
            });
        }
        let mut extras = Vec::new();
        if let Some(list) = expiries {
            for item in list.into_iter().take(2) {
                if let Some(ms) = item.expires_at {
                    if let Some(dt) = chrono::DateTime::from_timestamp_millis(ms) {
                        extras.push(format!("{:.0} exp {}", item.credits, dt.format("%m-%d")));
                    }
                }
            }
        }
        Self {
            updated_at: Instant::now(),
            queried_at_ms: queried_at.or_else(|| Some(now_millis())),
            quota_status: if rows.is_empty() { "note" } else { "ok" }.to_string(),
            badge: plan_name,
            note,
            error: None,
            extras,
            rows,
        }
    }

    fn from_dsh(status: &DshAccountStatus) -> Self {
        let mut rows = Vec::new();
        for (i, w) in status.wallets.iter().enumerate() {
            rows.push(LanQuotaRow {
                key: format!("wallet_{i}"),
                label: "Balance".to_string(),
                used_percent: None,
                left_percent: None,
                value_text: Some(format!("{} {}", w.balance, w.currency)),
                resets_at: None,
                window_seconds: None,
                warn: false,
                exhausted: false,
            });
        }
        for (i, w) in status.bonus_wallets.iter().enumerate() {
            rows.push(LanQuotaRow {
                key: format!("bonus_{i}"),
                label: "Bonus".to_string(),
                used_percent: None,
                left_percent: None,
                value_text: Some(format!("{} {}", w.balance, w.currency)),
                resets_at: None,
                window_seconds: None,
                warn: false,
                exhausted: false,
            });
        }
        let quota_status = if let Some(ref _e) = status.error {
            if rows.is_empty() { "failed" } else { "ok" }
        } else if !status.queried {
            "idle"
        } else if rows.is_empty() {
            "note"
        } else {
            "ok"
        };
        Self {
            updated_at: Instant::now(),
            queried_at_ms: status.queried.then(now_millis),
            quota_status: quota_status.to_string(),
            badge: None,
            note: if status.queried && rows.is_empty() && status.error.is_none() {
                Some("No balance".to_string())
            } else {
                None
            },
            error: status.error.as_deref().map(sanitize_error),
            extras: Vec::new(),
            rows,
        }
    }
}

fn tier_to_row(tier: &QuotaTier) -> LanQuotaRow {
    let used = tier.utilization.clamp(0.0, 100.0);
    let left = (100.0 - used).clamp(0.0, 100.0);
    let window_seconds = match tier.pace_window {
        PaceWindow::Seconds(s) => Some(s),
        PaceWindow::Unknown => None,
        PaceWindow::ByTier => default_window_seconds(&tier.name),
    };
    let value_text = match (tier.used_value_usd, tier.max_value_usd) {
        (Some(u), Some(m)) => Some(format!("${u:.2} / ${m:.2}")),
        _ => None,
    };
    LanQuotaRow {
        key: tier.name.clone(),
        label: short_tier_label(&tier.name),
        used_percent: Some(used),
        left_percent: Some(left),
        value_text,
        resets_at: tier.resets_at.clone(),
        window_seconds,
        warn: left > 0.0 && left < WARN_BELOW_PERCENT,
        exhausted: left <= 0.0,
    }
}

fn short_tier_label(name: &str) -> String {
    match name {
        "five_hour" => "5h".to_string(),
        "seven_day" => "7d".to_string(),
        "seven_day_opus" => "Opus 7d".to_string(),
        "seven_day_sonnet" => "Sonnet 7d".to_string(),
        "seven_day_fable" => "Fable 7d".to_string(),
        "thirty_day" => "30d".to_string(),
        "monthly" => "30d".to_string(),
        "kimi_monthly_total" => "Mo total".to_string(),
        "kimi_monthly_code" => "Mo code".to_string(),
        "agy_gemini_five_hour" => "Gemini 5h".to_string(),
        "agy_gemini_weekly" => "Gemini 7d".to_string(),
        "agy_third_party_five_hour" => "Claude 5h".to_string(),
        "agy_third_party_weekly" => "Claude 7d".to_string(),
        "agy_argon_weekly" => "Argon 7d".to_string(),
        other => other
            .replace("seven_day_", "7d ")
            .replace("five_hour_", "5h ")
            .replace('_', " "),
    }
}

fn default_window_seconds(name: &str) -> Option<u64> {
    if name.contains("five_hour") {
        Some(5 * 3600)
    } else if name.contains("seven_day") || name.contains("weekly") {
        Some(7 * 24 * 3600)
    } else if name.contains("thirty_day") || name.contains("monthly") {
        Some(30 * 24 * 3600)
    } else {
        None
    }
}

fn sanitize_error(raw: &str) -> String {
    let trimmed = raw.trim();
    let single_line = trimmed.lines().next().unwrap_or(trimmed);
    single_line.chars().take(160).collect()
}

struct SectionMeta {
    target: &'static str,
    name: &'static str,
    icon: &'static str,
    apps: &'static [AppType],
    available: bool,
}

fn ordered_visible_sections(settings: &AppSettings) -> Vec<SectionMeta> {
    let all = vec![
        SectionMeta {
            target: "claude_official",
            name: "Claude",
            icon: "claude",
            apps: &[AppType::Claude],
            available: true,
        },
        SectionMeta {
            target: "github_copilot",
            name: "GitHub Copilot",
            icon: "githubcopilot",
            apps: &[
                AppType::Copilot,
                AppType::Claude,
                AppType::ClaudeDesktop,
                AppType::Codex,
            ],
            available: true,
        },
        SectionMeta {
            target: "codex_oauth",
            name: "ChatGPT",
            icon: "openai",
            apps: &[AppType::Codex, AppType::Claude, AppType::ClaudeDesktop],
            available: true,
        },
        SectionMeta {
            target: "xai_oauth",
            name: "xAI",
            icon: "xai",
            apps: &[
                AppType::GrokBuild,
                AppType::Claude,
                AppType::ClaudeDesktop,
                AppType::Codex,
            ],
            available: true,
        },
        SectionMeta {
            target: "kimi_oauth",
            name: "Kimi Code",
            icon: "kimi",
            apps: &[AppType::Kimi],
            available: true,
        },
        SectionMeta {
            target: "dsh_account",
            name: "DeepSeek Harness",
            icon: "deepseek",
            apps: &[AppType::Dsh],
            available: true,
        },
        SectionMeta {
            target: "agy_oauth",
            name: "Antigravity",
            icon: "antigravity",
            apps: &[AppType::Agy],
            available: cfg!(any(target_os = "macos", target_os = "windows")),
        },
        SectionMeta {
            target: "workbuddy_account",
            name: "WorkBuddy",
            icon: "workbuddy",
            apps: &[AppType::WorkBuddy],
            available: true,
        },
        SectionMeta {
            target: "codebuddy_oauth",
            name: "CodeBuddy",
            icon: "codebuddy",
            apps: &[AppType::Codebuddy],
            available: true,
        },
        SectionMeta {
            target: "qoder_oauth",
            name: "Qoder",
            icon: "qoder",
            apps: &[AppType::Qoder],
            available: true,
        },
        SectionMeta {
            target: "stepcode_oauth",
            name: "Step Code",
            icon: "stepfun",
            apps: &[AppType::StepCode],
            available: true,
        },
    ];

    let visible_apps = settings.visible_apps.clone().unwrap_or_default();
    let ordered_apps = AppType::ordered(settings.app_order.as_deref());
    let app_rank: HashMap<AppType, usize> = ordered_apps
        .into_iter()
        .enumerate()
        .map(|(i, a)| (a, i))
        .collect();

    let mut eligible: Vec<(usize, SectionMeta)> = all
        .into_iter()
        .filter(|s| s.available)
        .filter_map(|s| {
            let shown: Vec<&AppType> = s
                .apps
                .iter()
                .filter(|app| visible_apps.is_visible(app))
                .collect();
            if shown.is_empty() {
                return None;
            }
            let pos = shown
                .into_iter()
                .map(|app| app_rank.get(app).copied().unwrap_or(usize::MAX))
                .min()
                .unwrap_or(usize::MAX);
            Some((pos, s))
        })
        .collect();

    eligible.sort_by_key(|(pos, _)| *pos);
    let mut sections: Vec<SectionMeta> = eligible.into_iter().map(|(_, s)| s).collect();

    if let Some(custom) = &settings.auth_section_order {
        if !custom.is_empty() {
            let custom_rank: HashMap<&str, usize> = custom
                .iter()
                .enumerate()
                .map(|(i, id)| (id.as_str(), i))
                .collect();
            let mut indexed: Vec<(usize, usize, SectionMeta)> = sections
                .into_iter()
                .enumerate()
                .map(|(idx, s)| {
                    let rank = custom_rank.get(s.target).copied().unwrap_or(usize::MAX);
                    (rank, idx, s)
                })
                .collect();
            indexed.sort_by_key(|(r, idx, _)| (*r, *idx));
            sections = indexed.into_iter().map(|(_, _, s)| s).collect();
        }
    }

    let hidden: HashSet<&str> = settings
        .hidden_auth_sections
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(String::as_str)
        .collect();
    sections.retain(|s| !hidden.contains(s.target));
    sections
}

fn format_claude_badge(plan: Option<&str>, tier: Option<&str>) -> Option<String> {
    if let Some(t) = tier {
        if t.contains("20x") {
            return Some("Max 20x".to_string());
        }
        if t.contains("5x") {
            return Some("Max 5x".to_string());
        }
    }
    plan.map(|p| {
        let mut chars = p.chars();
        match chars.next() {
            Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
            None => String::new(),
        }
    })
    .filter(|s| !s.is_empty())
}

fn apply_cached(account: &mut LanAuthAccount, cached: Option<CachedQuotaEntry>, manual_only: bool) {
    if let Some(entry) = cached {
        account.queried_at = entry.queried_at_ms;
        account.quota_status = entry.quota_status;
        if account.badge.is_none() {
            account.badge = entry.badge;
        }
        account.note = entry.note;
        account.error = entry.error;
        account.extras = entry.extras;
        account.rows = entry.rows;
    } else if manual_only {
        account.quota_status = "idle".to_string();
        account.note = Some("Tap refresh to check quota".to_string());
    } else {
        account.quota_status = "idle".to_string();
    }
}

pub async fn build_auth_overview(
    app: &AppHandle,
    manager: &LanCompanionManager,
) -> LanAuthOverview {
    let settings = get_settings();
    let manual_only = settings.official_quota_manual_only;
    let quota_display = settings
        .quota_display
        .clone()
        .unwrap_or_else(|| "left".to_string());
    let show_quota_pace = settings.quota_pace_display.as_deref() != Some("off")
        && settings.quota_pace_display.as_deref() != Some("tray");

    let app_state = app.try_state::<AppState>();
    let section_metas = ordered_visible_sections(&settings);
    let mut sections = Vec::new();
    let mut stale_keys: Vec<(String, String, bool)> = Vec::new();

    for meta in section_metas {
        let mut accounts = Vec::new();
        match meta.target {
            "claude_official" => {
                if let Some(state) = app.try_state::<ClaudeAccountState>() {
                    for acc in state.0.list().await {
                        let cached = app_state
                            .as_ref()
                            .and_then(|s| {
                                s.usage_cache
                                    .with_claude_account(&acc.id, CachedQuotaEntry::from_subscription)
                            })
                            .or_else(|| manager.get_cached_quota("claude_official", &acc.id));
                        let mut item = LanAuthAccount {
                            id: acc.id.clone(),
                            login: acc.label(),
                            badge: format_claude_badge(
                                acc.plan.as_deref(),
                                acc.rate_limit_tier.as_deref(),
                            ),
                            domain: "claude.ai".to_string(),
                            is_default: false,
                            requires_reauth: acc.requires_reauth,
                            expires_at: acc.login_expires_at,
                            queried_at: None,
                            quota_status: "idle".to_string(),
                            note: None,
                            error: None,
                            extras: Vec::new(),
                            rows: Vec::new(),
                        };
                        let is_stale = cached
                            .as_ref()
                            .map(|c| c.updated_at.elapsed() >= CACHE_TTL)
                            .unwrap_or(true);
                        apply_cached(&mut item, cached, manual_only);
                        if is_stale {
                            stale_keys.push((meta.target.to_string(), acc.id, false));
                        }
                        accounts.push(item);
                    }
                }
            }
            "github_copilot" => {
                if let Some(state) = app.try_state::<CopilotAuthState>() {
                    let status = state.0.read().await.get_status().await;
                    let default_id = status.default_account_id;
                    for acc in status.accounts {
                        let cached = manager.get_cached_quota("github_copilot", &acc.id);
                        let is_stale = cached
                            .as_ref()
                            .map(|c| c.updated_at.elapsed() >= CACHE_TTL)
                            .unwrap_or(true);
                        let mut item = LanAuthAccount {
                            id: acc.id.clone(),
                            login: acc.login,
                            badge: None,
                            domain: acc.github_domain,
                            is_default: default_id.as_deref() == Some(acc.id.as_str()),
                            requires_reauth: acc.reauth_required,
                            expires_at: None,
                            queried_at: None,
                            quota_status: "idle".to_string(),
                            note: None,
                            error: None,
                            extras: Vec::new(),
                            rows: Vec::new(),
                        };
                        apply_cached(&mut item, cached, manual_only);
                        if is_stale {
                            stale_keys.push((meta.target.to_string(), acc.id, item.is_default));
                        }
                        accounts.push(item);
                    }
                }
            }
            "codex_oauth" => {
                if let Some(state) = app.try_state::<CodexOAuthState>() {
                    let status = state.0.get_status().await;
                    let default_id = status.default_account_id;
                    for acc in status.accounts {
                        let cached = app_state
                            .as_ref()
                            .and_then(|s| {
                                s.usage_cache
                                    .with_codex_oauth(&acc.id, CachedQuotaEntry::from_subscription)
                            })
                            .or_else(|| manager.get_cached_quota("codex_oauth", &acc.id));
                        let is_stale = cached
                            .as_ref()
                            .map(|c| c.updated_at.elapsed() >= CACHE_TTL)
                            .unwrap_or(true);
                        let mut item = LanAuthAccount {
                            id: acc.id.clone(),
                            login: acc.login,
                            badge: None,
                            domain: acc.github_domain,
                            is_default: default_id.as_deref() == Some(acc.id.as_str()),
                            requires_reauth: acc.reauth_required,
                            expires_at: None,
                            queried_at: None,
                            quota_status: "idle".to_string(),
                            note: None,
                            error: None,
                            extras: Vec::new(),
                            rows: Vec::new(),
                        };
                        apply_cached(&mut item, cached, manual_only);
                        if is_stale {
                            stale_keys.push((meta.target.to_string(), acc.id, item.is_default));
                        }
                        accounts.push(item);
                    }
                }
            }
            "xai_oauth" => {
                if let Some(state) = app.try_state::<XaiOAuthState>() {
                    let status = state.0.read().await.get_status().await;
                    let default_id = status.default_account_id;
                    for acc in status.accounts {
                        let cached = app_state
                            .as_ref()
                            .and_then(|s| {
                                s.usage_cache
                                    .with_xai_account(&acc.id, CachedQuotaEntry::from_subscription)
                            })
                            .or_else(|| manager.get_cached_quota("xai_oauth", &acc.id));
                        let is_stale = cached
                            .as_ref()
                            .map(|c| c.updated_at.elapsed() >= CACHE_TTL)
                            .unwrap_or(true);
                        let mut item = LanAuthAccount {
                            id: acc.id.clone(),
                            login: acc.login,
                            badge: None,
                            domain: acc.github_domain,
                            is_default: default_id.as_deref() == Some(acc.id.as_str()),
                            requires_reauth: acc.requires_reauth,
                            expires_at: None,
                            queried_at: None,
                            quota_status: "idle".to_string(),
                            note: None,
                            error: None,
                            extras: Vec::new(),
                            rows: Vec::new(),
                        };
                        apply_cached(&mut item, cached, manual_only);
                        if is_stale {
                            stale_keys.push((meta.target.to_string(), acc.id, item.is_default));
                        }
                        accounts.push(item);
                    }
                }
            }
            "kimi_oauth" => {
                if let Some(state) = app.try_state::<KimiOAuthManager>() {
                    if let Ok(status) = state.status(false).await {
                        let current = status.current_account_id;
                        for acc in status.accounts {
                            let cached = app_state
                                .as_ref()
                                .and_then(|s| {
                                    s.usage_cache
                                        .with_kimi_account(&acc.id, CachedQuotaEntry::from_subscription)
                                })
                                .or_else(|| manager.get_cached_quota("kimi_oauth", &acc.id));
                            let is_stale = cached
                                .as_ref()
                                .map(|c| c.updated_at.elapsed() >= CACHE_TTL)
                                .unwrap_or(true);
                            let region_str = format!("{:?}", acc.region);
                            let mut item = LanAuthAccount {
                                id: acc.id.clone(),
                                login: acc.nickname.unwrap_or(acc.name),
                                badge: None,
                                domain: region_str,
                                is_default: current.as_deref() == Some(acc.id.as_str()),
                                requires_reauth: !acc.authenticated,
                                expires_at: acc.expires_at,
                                queried_at: None,
                                quota_status: "idle".to_string(),
                                note: None,
                                error: acc.error.as_deref().map(sanitize_error),
                                extras: Vec::new(),
                                rows: Vec::new(),
                            };
                            apply_cached(&mut item, cached, manual_only);
                            if is_stale {
                                stale_keys.push((meta.target.to_string(), acc.id, item.is_default));
                            }
                            accounts.push(item);
                        }
                    }
                }
            }
            "dsh_account" => {
                let cached = manager.get_cached_quota("dsh_account", "default");
                let status = if let Some(entry) = cached {
                    // Use local login info without blocking on network.
                    match crate::services::dsh_account::status(false).await {
                        Ok(local) if local.signed_in => {
                            let login = local
                                .profile
                                .as_ref()
                                .and_then(|p| p.name.clone().or_else(|| p.contact.clone()))
                                .unwrap_or_else(|| "DeepSeek".to_string());
                            let mut item = LanAuthAccount {
                                id: "default".to_string(),
                                login,
                                badge: None,
                                domain: local.issuer.unwrap_or_else(|| "platform.deepseek.com".to_string()),
                                is_default: true,
                                requires_reauth: local.expired,
                                expires_at: None,
                                queried_at: None,
                                quota_status: "idle".to_string(),
                                note: None,
                                error: None,
                                extras: Vec::new(),
                                rows: Vec::new(),
                            };
                            let stale = entry.updated_at.elapsed() >= CACHE_TTL;
                            apply_cached(&mut item, Some(entry), manual_only);
                            if stale {
                                stale_keys.push(("dsh_account".to_string(), "default".to_string(), true));
                            }
                            Some(item)
                        }
                        _ => None,
                    }
                } else {
                    match crate::services::dsh_account::status(false).await {
                        Ok(local) if local.signed_in => {
                            let login = local
                                .profile
                                .as_ref()
                                .and_then(|p| p.name.clone().or_else(|| p.contact.clone()))
                                .unwrap_or_else(|| "DeepSeek".to_string());
                            let mut item = LanAuthAccount {
                                id: "default".to_string(),
                                login,
                                badge: None,
                                domain: local.issuer.unwrap_or_else(|| "platform.deepseek.com".to_string()),
                                is_default: true,
                                requires_reauth: local.expired,
                                expires_at: None,
                                queried_at: None,
                                quota_status: "idle".to_string(),
                                note: None,
                                error: None,
                                extras: Vec::new(),
                                rows: Vec::new(),
                            };
                            apply_cached(&mut item, None, manual_only);
                            stale_keys.push(("dsh_account".to_string(), "default".to_string(), true));
                            Some(item)
                        }
                        _ => None,
                    }
                };
                if let Some(item) = status {
                    accounts.push(item);
                }
            }
            "agy_oauth" => {
                if let Some(state) = app.try_state::<AgyAccountState>() {
                    if let Ok(status) = state.0.status().await {
                        let current = status.current_account_id;
                        for acc in status.accounts {
                            let is_default = current.as_deref() == Some(acc.id.as_str());
                            let saved = if let Some(s) = app_state.as_ref() {
                                s.usage_cache
                                    .with_agy_account(&acc.id, CachedQuotaEntry::from_subscription)
                            } else {
                                None
                            };
                            let cached = match saved {
                                Some(c) => Some(c),
                                None => state
                                    .0
                                    .last_quota(&acc.id)
                                    .await
                                    .map(|q| CachedQuotaEntry::from_subscription(&q)),
                            };
                            let mut item = LanAuthAccount {
                                id: acc.id.clone(),
                                login: acc.label(),
                                badge: None,
                                domain: "google.com".to_string(),
                                is_default,
                                requires_reauth: acc.requires_reauth,
                                expires_at: None,
                                queried_at: None,
                                quota_status: "idle".to_string(),
                                note: None,
                                error: None,
                                extras: Vec::new(),
                                rows: Vec::new(),
                            };
                            apply_cached(&mut item, cached, manual_only);
                            if !is_default && item.rows.is_empty() && item.error.is_none() {
                                item.quota_status = "note".to_string();
                                item.note = Some("No cached snapshot (inactive account)".to_string());
                            }
                            // Only active account may be queried in background (never spawn CLI for inactive).
                            accounts.push(item);
                        }
                    }
                }
            }
            "workbuddy_account" => {
                if let Some(state) = app.try_state::<WorkBuddyAccountState>() {
                    let edition = crate::workbuddy_config::current_edition();
                    let mgr = Arc::clone(&state.0);
                    let res = tokio::task::spawn_blocking(move || mgr.status_for(edition)).await;
                    if let Ok(Ok(status)) = res {
                        let current = status.current_account_id;
                        for acc in status.accounts {
                            let is_default = current.as_deref() == Some(acc.id.as_str());
                            let cached = manager.get_cached_quota("workbuddy_account", &acc.id);
                            let is_stale = cached
                                .as_ref()
                                .map(|c| c.updated_at.elapsed() >= CACHE_TTL)
                                .unwrap_or(true);
                            let mut item = LanAuthAccount {
                                id: acc.id.clone(),
                                login: acc.label(),
                                badge: acc.plan.or(acc.kind),
                                domain: acc.edition.auth_domain().to_string(),
                                is_default,
                                requires_reauth: acc.expired,
                                expires_at: None,
                                queried_at: None,
                                quota_status: "idle".to_string(),
                                note: None,
                                error: None,
                                extras: Vec::new(),
                                rows: Vec::new(),
                            };
                            apply_cached(&mut item, cached, manual_only);
                            if is_stale && is_default {
                                stale_keys.push((meta.target.to_string(), acc.id, true));
                            }
                            accounts.push(item);
                        }
                    }
                }
            }
            "codebuddy_oauth" => {
                if let Some(state) = app.try_state::<CodebuddyAccountState>() {
                    if let Ok(status) = state.0.status().await {
                        let current = status.current_account_id;
                        for acc in status.accounts {
                            let is_default = current.as_deref() == Some(acc.id.as_str());
                            let cached = manager.get_cached_quota("codebuddy_oauth", &acc.id);
                            let is_stale = cached
                                .as_ref()
                                .map(|c| c.updated_at.elapsed() >= CACHE_TTL)
                                .unwrap_or(true);
                            let mut item = LanAuthAccount {
                                id: acc.id.clone(),
                                login: acc.label(),
                                badge: None,
                                domain: acc.domain.unwrap_or_default(),
                                is_default,
                                requires_reauth: acc.expired,
                                expires_at: None,
                                queried_at: None,
                                quota_status: "idle".to_string(),
                                note: None,
                                error: None,
                                extras: Vec::new(),
                                rows: Vec::new(),
                            };
                            apply_cached(&mut item, cached, manual_only);
                            if is_stale {
                                stale_keys.push((meta.target.to_string(), acc.id, is_default));
                            }
                            accounts.push(item);
                        }
                    }
                }
            }
            "qoder_oauth" => {
                if let Some(state) = app.try_state::<QoderAuthState>() {
                    if let Ok(status) = crate::commands::get_qoder_status_readonly(&state).await {
                        for acc in status.accounts {
                            let badge = acc.plan().map(str::to_string);
                            let login = acc
                                .profile
                                .username
                                .or(acc.profile.email)
                                .unwrap_or_else(|| "Qoder".to_string());
                            accounts.push(LanAuthAccount {
                                id: acc.id,
                                login,
                                badge,
                                domain: "qoder".to_string(),
                                is_default: acc.is_current,
                                requires_reauth: false,
                                expires_at: None,
                                queried_at: None,
                                quota_status: "note".to_string(),
                                note: Some("Plan only".to_string()),
                                error: None,
                                extras: Vec::new(),
                                rows: Vec::new(),
                            });
                        }
                    }
                }
            }
            "stepcode_oauth" => {
                if let Some(state) = app.try_state::<StepCodeAccountState>() {
                    if let Ok(status) = state.0.status().await {
                        let current = status.current_account_id;
                        for acc in status.accounts {
                            let is_default = current.as_deref() == Some(acc.id.as_str());
                            let cached = manager.get_cached_quota("stepcode_oauth", &acc.id);
                            let is_stale = cached
                                .as_ref()
                                .map(|c| c.updated_at.elapsed() >= CACHE_TTL)
                                .unwrap_or(true);
                            let mut item = LanAuthAccount {
                                id: acc.id.clone(),
                                login: acc.login,
                                badge: Some(acc.profile.clone()),
                                domain: acc.profile,
                                is_default,
                                requires_reauth: acc.requires_reauth,
                                expires_at: None,
                                queried_at: None,
                                quota_status: "idle".to_string(),
                                note: None,
                                error: None,
                                extras: Vec::new(),
                                rows: Vec::new(),
                            };
                            apply_cached(&mut item, cached, manual_only);
                            if is_stale {
                                stale_keys.push((meta.target.to_string(), acc.id, is_default));
                            }
                            accounts.push(item);
                        }
                    }
                }
            }
            _ => {}
        }

        sections.push(LanAuthSection {
            target: meta.target.to_string(),
            name: meta.name.to_string(),
            icon: meta.icon.to_string(),
            accounts,
        });
    }

    // Trigger non-blocking background refresh for stale entries when auto-query is allowed.
    if !manual_only && !stale_keys.is_empty() && manager.try_begin_background_refresh() {
        let app_clone = app.clone();
        let mgr_clone = manager.clone();
        tokio::spawn(async move {
            for (target, account_id, is_default) in stale_keys {
                refresh_one(&app_clone, &mgr_clone, &target, &account_id, is_default, false).await;
            }
            mgr_clone.finish_background_refresh();
            super::notify_auth_updated();
        });
    }

    LanAuthOverview {
        generated_at: now_millis(),
        quota_display,
        show_quota_pace,
        manual_only,
        refreshing: manager.is_refreshing(),
        sections,
    }
}

async fn refresh_one(
    app: &AppHandle,
    manager: &LanCompanionManager,
    target: &str,
    account_id: &str,
    is_default: bool,
    force: bool,
) {
    let app_state = app.try_state::<AppState>();
    let entry: Option<CachedQuotaEntry> = match target {
        "claude_official" => {
            match crate::services::subscription::get_claude_account_quota(
                crate::config::get_app_config_dir(),
                account_id.to_string(),
            )
            .await
            {
                Ok(q) => {
                    if let Some(s) = &app_state {
                        s.usage_cache
                            .put_claude_account(account_id.to_string(), q.quota.clone());
                    }
                    Some(CachedQuotaEntry::from_subscription(&q.quota))
                }
                Err(err) => Some(CachedQuotaEntry {
                    updated_at: Instant::now(),
                    queried_at_ms: Some(now_millis()),
                    quota_status: "failed".to_string(),
                    badge: None,
                    note: None,
                    error: Some(sanitize_error(&err)),
                    extras: Vec::new(),
                    rows: Vec::new(),
                }),
            }
        }
        "github_copilot" => {
            if let Some(state) = app.try_state::<CopilotAuthState>() {
                let res = state
                    .0
                    .read()
                    .await
                    .fetch_usage_for_account(account_id)
                    .await;
                match res {
                    Ok(usage) => Some(CachedQuotaEntry::from_copilot(&usage)),
                    Err(err) => Some(CachedQuotaEntry {
                        updated_at: Instant::now(),
                        queried_at_ms: Some(now_millis()),
                        quota_status: "failed".to_string(),
                        badge: None,
                        note: None,
                        error: Some(sanitize_error(&err.to_string())),
                        extras: Vec::new(),
                        rows: Vec::new(),
                    }),
                }
            } else {
                None
            }
        }
        "codex_oauth" => {
            if let Some(state) = app.try_state::<CodexOAuthState>() {
                match crate::query_codex_oauth_quota_for(
                    &state.0, account_id,
                )
                .await
                {
                    Ok(q) => {
                        if let Some(s) = &app_state {
                            s.usage_cache.put_codex_oauth(account_id.to_string(), q.clone());
                        }
                        Some(CachedQuotaEntry::from_subscription(&q))
                    }
                    Err(err) => Some(CachedQuotaEntry {
                        updated_at: Instant::now(),
                        queried_at_ms: Some(now_millis()),
                        quota_status: "failed".to_string(),
                        badge: None,
                        note: None,
                        error: Some(sanitize_error(&err)),
                        extras: Vec::new(),
                        rows: Vec::new(),
                    }),
                }
            } else {
                None
            }
        }
        "xai_oauth" => {
            if let Some(state) = app.try_state::<XaiOAuthState>() {
                match crate::query_xai_oauth_quota_for(
                    &state,
                    Some(account_id.to_string()),
                    true,
                )
                .await
                {
                    Ok(q) => {
                        if let Some(s) = &app_state {
                            s.usage_cache.put_xai_account(account_id.to_string(), q.clone());
                        }
                        Some(CachedQuotaEntry::from_subscription(&q))
                    }
                    Err(err) => Some(CachedQuotaEntry {
                        updated_at: Instant::now(),
                        queried_at_ms: Some(now_millis()),
                        quota_status: "failed".to_string(),
                        badge: None,
                        note: None,
                        error: Some(sanitize_error(&err)),
                        extras: Vec::new(),
                        rows: Vec::new(),
                    }),
                }
            } else {
                None
            }
        }
        "kimi_oauth" => {
            if let Some(state) = app.try_state::<KimiOAuthManager>() {
                match state.quota(account_id).await {
                    Ok(q) => {
                        if let Some(s) = &app_state {
                            s.usage_cache.put_kimi_account(account_id.to_string(), q.clone());
                        }
                        Some(CachedQuotaEntry::from_subscription(&q))
                    }
                    Err(err) => Some(CachedQuotaEntry {
                        updated_at: Instant::now(),
                        queried_at_ms: Some(now_millis()),
                        quota_status: "failed".to_string(),
                        badge: None,
                        note: None,
                        error: Some(sanitize_error(&err)),
                        extras: Vec::new(),
                        rows: Vec::new(),
                    }),
                }
            } else {
                None
            }
        }
        "dsh_account" => match crate::services::dsh_account::status(true).await {
            Ok(status) => Some(CachedQuotaEntry::from_dsh(&status)),
            Err(err) => Some(CachedQuotaEntry {
                updated_at: Instant::now(),
                queried_at_ms: Some(now_millis()),
                quota_status: "failed".to_string(),
                badge: None,
                note: None,
                error: Some(sanitize_error(&err)),
                extras: Vec::new(),
                rows: Vec::new(),
            }),
        },
        "agy_oauth" => {
            if let Some(state) = app.try_state::<AgyAccountState>() {
                // Only spawn `agy` CLI for the currently signed-in account.
                if is_default && force {
                    match crate::commands::agy_quota(
                        &state.0,
                        Some(account_id),
                        Duration::from_secs(5 * 60),
                        false,
                    )
                    .await
                    {
                        Ok(q) => {
                            if let Some(s) = &app_state {
                                s.usage_cache
                                    .put_agy_account(account_id.to_string(), q.clone());
                            }
                            Some(CachedQuotaEntry::from_subscription(&q))
                        }
                        Err(err) => Some(CachedQuotaEntry {
                            updated_at: Instant::now(),
                            queried_at_ms: Some(now_millis()),
                            quota_status: "failed".to_string(),
                            badge: None,
                            note: None,
                            error: Some(sanitize_error(&err)),
                            extras: Vec::new(),
                            rows: Vec::new(),
                        }),
                    }
                } else {
                    state
                        .0
                        .last_quota(account_id)
                        .await
                        .map(|q| CachedQuotaEntry::from_subscription(&q))
                }
            } else {
                None
            }
        }
        "workbuddy_account" => {
            if let Some(state) = app.try_state::<WorkBuddyAccountState>() {
                match crate::services::workbuddy_account::account_quota(
                    Arc::clone(&state.0),
                    account_id.to_string(),
                    force,
                )
                .await
                {
                    Ok(WorkBuddyQuota {
                        snapshot,
                        unavailable,
                        error,
                        ..
                    }) => {
                        if let Some(snap) = snapshot {
                            Some(CachedQuotaEntry::from_credits(
                                snap.plan_name,
                                snap.total,
                                snap.remaining,
                                snap.used,
                                snap.unlimited,
                                Some(snap.queried_at),
                                snap.expiries,
                                None,
                                unavailable.map(|u| match u {
                                    QuotaUnavailable::NotRunning => "WorkBuddy not running".to_string(),
                                    QuotaUnavailable::NotCurrent => "Cached snapshot".to_string(),
                                    QuotaUnavailable::NotSignedIn => "Not signed in".to_string(),
                                    QuotaUnavailable::Failed => error.unwrap_or_default(),
                                }),
                            ))
                        } else {
                            Some(CachedQuotaEntry::from_credits(
                                None,
                                0.0,
                                0.0,
                                0.0,
                                false,
                                None,
                                None,
                                error,
                                Some("No snapshot".to_string()),
                            ))
                        }
                    }
                    Err(err) => Some(CachedQuotaEntry {
                        updated_at: Instant::now(),
                        queried_at_ms: Some(now_millis()),
                        quota_status: "failed".to_string(),
                        badge: None,
                        note: None,
                        error: Some(sanitize_error(&err.to_string())),
                        extras: Vec::new(),
                        rows: Vec::new(),
                    }),
                }
            } else {
                None
            }
        }
        "codebuddy_oauth" => {
            if let Some(state) = app.try_state::<CodebuddyAccountState>() {
                let lang = get_settings().language.unwrap_or_else(|| "zh".to_string());
                match state.0.quota(account_id, &lang, force).await {
                    Ok(CodebuddyQuota {
                        success,
                        plan_name,
                        total,
                        remaining,
                        used,
                        unlimited,
                        expiries,
                        error,
                        queried_at,
                        ..
                    }) => Some(CachedQuotaEntry::from_credits(
                        plan_name,
                        total,
                        remaining,
                        used,
                        unlimited,
                        queried_at,
                        expiries,
                        if success { None } else { error },
                        None,
                    )),
                    Err(err) => Some(CachedQuotaEntry {
                        updated_at: Instant::now(),
                        queried_at_ms: Some(now_millis()),
                        quota_status: "failed".to_string(),
                        badge: None,
                        note: None,
                        error: Some(sanitize_error(&err.to_string())),
                        extras: Vec::new(),
                        rows: Vec::new(),
                    }),
                }
            } else {
                None
            }
        }
        "stepcode_oauth" => {
            if let Some(state) = app.try_state::<StepCodeAccountState>() {
                match state.0.quota(account_id, force).await {
                    Ok(q) => Some(CachedQuotaEntry::from_subscription(&q)),
                    Err(err) => Some(CachedQuotaEntry {
                        updated_at: Instant::now(),
                        queried_at_ms: Some(now_millis()),
                        quota_status: "failed".to_string(),
                        badge: None,
                        note: None,
                        error: Some(sanitize_error(&err.to_string())),
                        extras: Vec::new(),
                        rows: Vec::new(),
                    }),
                }
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some(item) = entry {
        manager.put_cached_quota(target, account_id, item);
    }
}

pub async fn get_auth_overview(
    State(manager): State<LanCompanionManager>,
) -> Result<Json<LanAuthOverview>, StatusCode> {
    let Some(app) = manager.app_handle() else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    Ok(Json(build_auth_overview(&app, &manager).await))
}

pub async fn post_auth_refresh(
    State(manager): State<LanCompanionManager>,
    req: Option<Json<AuthRefreshRequest>>,
) -> Result<Json<LanAuthOverview>, StatusCode> {
    let Some(app) = manager.app_handle() else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    let body = req.map(|Json(b)| b).unwrap_or_default();
    let overview = build_auth_overview(&app, &manager).await;

    for section in &overview.sections {
        if let Some(filter_target) = body.target.as_deref() {
            if section.target != filter_target {
                continue;
            }
        }
        for acc in &section.accounts {
            if let Some(filter_acc) = body.account_id.as_deref() {
                if acc.id != filter_acc {
                    continue;
                }
            }
            refresh_one(
                &app,
                &manager,
                &section.target,
                &acc.id,
                acc.is_default,
                true,
            )
            .await;
        }
    }

    super::notify_auth_updated();
    Ok(Json(build_auth_overview(&app, &manager).await))
}
