//! 风控告警 webhook 外发。
//!
//! risk crate 只做纯评估，不负担通知出口；本模块在 app 层消费
//! [`RiskAlert`]，用后台线程 + 有界队列把告警 POST 到 webhook。
//!
//! 硬约束：**绝不阻塞事件泵线程**。入口 [`WebhookNotifier::dispatch`] 只做
//! 级别过滤、冷却去重与 `try_send`，网络 I/O 全部在后台线程完成。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::NaiveDateTime;
use crossbeam_channel::{Sender, TrySendError, bounded};
use yixin_scope_risk::{AlertCode, AlertLevel, RiskAlert};

use crate::config::NotifyConfig;

/// 有界队列容量：告警是低频事件，堆积到这个量说明 webhook 长时间不可用，
/// 丢弃新告警比拖垮会话更安全。
const QUEUE_CAPACITY: usize = 256;

/// 单次 webhook 请求的整体超时（含连接、发送与读响应）。
///
/// 不设超时时网络卡住会让发送线程永久挂起，队列堆满后所有后续告警都被丢弃。
const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// webhook 发送器。
pub struct WebhookNotifier {
    min_level: AlertLevel,
    cooldown: Duration,
    account: String,
    tx: Sender<String>,
    last_sent: Mutex<HashMap<AlertCode, NaiveDateTime>>,
}

impl WebhookNotifier {
    /// 按配置创建；未启用或地址为空时返回 `None`（调用方无需分支）。
    pub fn new(config: &NotifyConfig, account: impl Into<String>) -> Option<Self> {
        if !config.enabled || config.webhook_url.trim().is_empty() {
            return None;
        }
        let url = config.webhook_url.trim().to_string();
        let min_level = parse_level(&config.min_level);
        let cooldown = Duration::from_secs(config.cooldown_secs.max(0) as u64);
        Self::with_sink(min_level, cooldown, account, move |body| {
            post_json(&url, &body)
        })
    }

    /// 可注入发送端（测试用；生产走 [`Self::new`] 的 HTTP 实现）。
    fn with_sink(
        min_level: AlertLevel,
        cooldown: Duration,
        account: impl Into<String>,
        sink: impl Fn(String) + Send + 'static,
    ) -> Option<Self> {
        let (tx, rx) = bounded::<String>(QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("risk-notify".into())
            .spawn(move || {
                for body in rx {
                    sink(body);
                }
            })
            .ok()?;
        Some(WebhookNotifier {
            min_level,
            cooldown,
            account: account.into(),
            tx,
            last_sent: Mutex::new(HashMap::new()),
        })
    }

    /// 尝试外发一条告警：级别不足或处于冷却窗口时静默丢弃。
    ///
    /// 只做 `try_send`，队列满时记录告警并丢弃——绝不阻塞调用线程。
    pub fn dispatch(&self, alert: &RiskAlert) {
        if alert.level < self.min_level {
            return;
        }
        {
            let mut last = self.last_sent.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = last.get(&alert.code) {
                // chrono Duration 与 std Duration 互转：冷却单位是秒，精度足够。
                let elapsed = alert.ts.signed_duration_since(*prev).num_seconds().max(0) as u64;
                if Duration::from_secs(elapsed) < self.cooldown {
                    return;
                }
            }
            last.insert(alert.code, alert.ts);
        }
        let body = payload(alert, &self.account);
        match self.tx.try_send(body) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                if let Some(counters) = yixin_core::global_counters() {
                    counters.inc_webhook_dropped();
                }
                tracing::warn!(code = ?alert.code, "告警外发队列已满，丢弃本条告警");
            }
            Err(TrySendError::Disconnected(_)) => {
                if let Some(counters) = yixin_core::global_counters() {
                    counters.inc_webhook_dropped();
                }
                tracing::warn!("告警外发线程已退出，后续告警不再外发");
            }
        }
    }
}

fn parse_level(raw: &str) -> AlertLevel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" => AlertLevel::Critical,
        "info" => AlertLevel::Info,
        _ => AlertLevel::Warning,
    }
}

/// 告警 JSON：时间、级别、code、账户、指标说明与建议动作。
fn payload(alert: &RiskAlert, account: &str) -> String {
    let level = serde_json::to_value(alert.level).unwrap_or_default();
    let code = serde_json::to_value(alert.code).unwrap_or_default();
    serde_json::json!({
        "ts": alert.ts.format("%Y-%m-%d %H:%M:%S").to_string(),
        "level": level,
        "code": code,
        "account": account,
        "message": alert.message,
        "action": suggested_action(alert),
    })
    .to_string()
}

/// 建议动作：critical 一律提示人工介入并停止开仓。
fn suggested_action(alert: &RiskAlert) -> &'static str {
    match alert.level {
        AlertLevel::Critical => "立即人工核查并停止开仓",
        AlertLevel::Warning => "关注风险指标变化",
        AlertLevel::Info => "仅提示",
    }
}

/// POST JSON 到 webhook：整体超时，失败重试一次后落日志并计数。
fn post_json(url: &str, body: &str) {
    let send = || {
        ureq::post(url)
            .timeout(WEBHOOK_TIMEOUT)
            .set("Content-Type", "application/json")
            .send_string(body)
    };
    if let Err(first) = send() {
        tracing::warn!(error = %first, "告警 webhook 发送失败，重试一次");
        if let Err(second) = send() {
            if let Some(counters) = yixin_core::global_counters() {
                counters.inc_webhook_failures();
            }
            tracing::error!(error = %second, "告警 webhook 重试仍失败，已放弃");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use std::sync::Arc;

    fn ts(sec: i64) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 24)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            + chrono::Duration::seconds(sec)
    }

    fn alert(level: AlertLevel, code: AlertCode, at: i64) -> RiskAlert {
        RiskAlert {
            ts: ts(at),
            level,
            code,
            message: "测试告警".into(),
        }
    }

    fn notifier(min: AlertLevel, cooldown_secs: u64) -> (WebhookNotifier, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = {
            let seen = seen.clone();
            move |body: String| seen.lock().unwrap().push(body)
        };
        let n = WebhookNotifier::with_sink(min, Duration::from_secs(cooldown_secs), "sim", sink)
            .unwrap();
        (n, seen)
    }

    /// 等待后台线程把队列里的消息处理完。
    fn drain(seen: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        for _ in 0..100 {
            if !seen.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(20));
        seen.lock().unwrap().clone()
    }

    #[test]
    fn filters_below_min_level() {
        let (n, seen) = notifier(AlertLevel::Critical, 0);
        n.dispatch(&alert(AlertLevel::Warning, AlertCode::DailyLossWarning, 0));
        n.dispatch(&alert(
            AlertLevel::Critical,
            AlertCode::MarginUsageCritical,
            0,
        ));
        let got = drain(&seen);
        assert_eq!(got.len(), 1, "warning 级别不应外发");
        assert!(got[0].contains("margin_usage_critical"));
        assert!(got[0].contains("\"account\":\"sim\""));
    }

    #[test]
    fn same_code_is_cooled_down() {
        let (n, seen) = notifier(AlertLevel::Warning, 300);
        n.dispatch(&alert(
            AlertLevel::Warning,
            AlertCode::MarginUsageWarning,
            0,
        ));
        // 冷却窗口内重复告警不外发。
        n.dispatch(&alert(
            AlertLevel::Warning,
            AlertCode::MarginUsageWarning,
            10,
        ));
        // 超出冷却窗口后重新外发。
        n.dispatch(&alert(
            AlertLevel::Warning,
            AlertCode::MarginUsageWarning,
            400,
        ));
        let got = drain(&seen);
        assert_eq!(got.len(), 2, "冷却期内只外发一次");
    }

    #[test]
    fn disabled_config_builds_none() {
        assert!(WebhookNotifier::new(&NotifyConfig::default(), "sim").is_none());
        let enabled = NotifyConfig {
            enabled: true,
            webhook_url: "http://127.0.0.1:1/hook".into(),
            ..NotifyConfig::default()
        };
        assert!(WebhookNotifier::new(&enabled, "sim").is_some());
    }
}
