//! `BacktestEngine` 的log、flush_strategy_logs职责。

use super::*;

impl BacktestEngine {
    pub(super) fn log(&mut self, level: &str, ts: NaiveDateTime, message: impl Into<String>) {
        let message = message.into();
        match level {
            "ERROR" => tracing::error!(%ts, "{}", message),
            "WARN" => tracing::warn!(%ts, "{}", message),
            _ => tracing::debug!(%ts, "{}", message),
        }
        self.logs.push(LogEntry {
            ts,
            level: level.to_string(),
            message,
        });
    }

    pub(super) fn flush_strategy_logs(&mut self) {
        let logs = self.ctx.take_logs();
        let ts = self.ctx.now();
        for m in logs {
            self.log("INFO", ts, m);
        }
    }
}
