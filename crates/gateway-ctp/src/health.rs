//! 柜台连接健康度：为 UI 与断线降级提供明确状态，而不是只看两个 bool。

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 会话阶段。`Ready` 才允许新开仓。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GatewaySessionState {
    /// 尚未启动。
    Idle,
    /// 已发起连接，等待前置就绪。
    Connecting,
    /// 正在认证。
    Authenticating,
    /// 正在登录。
    LoggingIn,
    /// 已登录，等待结算单确认。
    Settling,
    /// 登录 + 结算确认完成。
    Ready,
    /// 连接断开，SDK 正在自动重连。
    Disconnected,
    /// 主动停止。
    Stopped,
}

impl GatewaySessionState {
    /// 是否可交易（仅 `Ready`）。
    pub fn is_ready(self) -> bool {
        matches!(self, GatewaySessionState::Ready)
    }

    /// 是否处于「连接中」的中间态。
    pub fn is_connecting(self) -> bool {
        matches!(
            self,
            GatewaySessionState::Connecting
                | GatewaySessionState::Authenticating
                | GatewaySessionState::LoggingIn
                | GatewaySessionState::Settling
        )
    }

    /// 面向用户的简短说明。
    pub fn label(self) -> &'static str {
        match self {
            GatewaySessionState::Idle => "未启动",
            GatewaySessionState::Connecting => "连接中",
            GatewaySessionState::Authenticating => "认证中",
            GatewaySessionState::LoggingIn => "登录中",
            GatewaySessionState::Settling => "结算确认中",
            GatewaySessionState::Ready => "已就绪",
            GatewaySessionState::Disconnected => "连接断开",
            GatewaySessionState::Stopped => "已停止",
        }
    }
}

/// 连接事件：监管测试「系统连接异常监测」需要能直接读到
/// 「何时断开、何时重连成功」的时间点，而不是只有一个 `since` 和计数器。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ConnEvent {
    pub ts: NaiveDateTime,
    pub state: GatewaySessionState,
    /// 补充说明（断开原因、登录错误码等）；无则省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 连接事件保留条数：足够覆盖一次盘中多次断线，又不会撑大每秒推送的快照。
pub const CONN_EVENT_CAP: usize = 50;

/// 连接健康度快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct GatewayHealth {
    pub state: GatewaySessionState,
    /// 进入当前状态的时间。
    pub since: NaiveDateTime,
    /// 本次进程内重连次数。
    pub reconnects: u32,
    /// 本次进程内断线次数。
    pub disconnects: u32,
    /// 最近一条柜台回报时间（委托/成交/资金/持仓）。
    pub last_event_ts: Option<NaiveDateTime>,
    /// 最后一次查询成功时间。
    pub last_query_ok_ts: Option<NaiveDateTime>,
    /// 最近一次错误描述。
    pub last_error: Option<String>,
    /// Ready 且查询超时（快照出口处计算，供前端直接读取）。
    pub query_stale: bool,
    /// 连接状态变化历史（新的在后，最多 [`CONN_EVENT_CAP`] 条）。
    pub events: Vec<ConnEvent>,
}

/// `Ready` 状态下两次查询成功回报的最大间隔；超过视为「假在线」：
/// TCP 还在但资金/持仓已停止更新，本地风控口径会失真。
pub const QUERY_STALE_SECS: i64 = 30;

impl Default for GatewayHealth {
    fn default() -> Self {
        GatewayHealth::new()
    }
}

impl GatewayHealth {
    pub fn new() -> Self {
        GatewayHealth {
            state: GatewaySessionState::Idle,
            since: chrono::Local::now().naive_local(),
            reconnects: 0,
            disconnects: 0,
            last_event_ts: None,
            last_query_ok_ts: None,
            last_error: None,
            query_stale: false,
            events: Vec::new(),
        }
    }

    /// 切换状态并维护重连/断线计数。
    ///
    /// 只在状态真正变化时刷新 `since` 并追写一条事件：心跳会反复调
    /// `snapshot()`，若同状态也追写，事件表很快就被重复条目刷满。
    pub fn set_state(&mut self, state: GatewaySessionState, now: NaiveDateTime) {
        if self.state == state {
            return;
        }
        if state == GatewaySessionState::Disconnected {
            self.disconnects += 1;
        } else if state.is_connecting() && self.state == GatewaySessionState::Disconnected {
            // 只有「断开后重新进入连接流程」才算一次重连，首次连接不计。
            self.reconnects += 1;
        }
        self.state = state;
        self.since = now;
        self.push_event(ConnEvent {
            ts: now,
            state,
            detail: None,
        });
    }

    /// 给最近一条事件补充说明（如断开原因、登录错误码）。
    pub fn annotate_last_event(&mut self, detail: impl Into<String>) {
        if let Some(last) = self.events.last_mut() {
            last.detail = Some(detail.into());
        }
    }

    fn push_event(&mut self, event: ConnEvent) {
        self.events.push(event);
        if self.events.len() > CONN_EVENT_CAP {
            self.events.drain(0..self.events.len() - CONN_EVENT_CAP);
        }
    }

    pub fn note_event(&mut self, now: NaiveDateTime) {
        self.last_event_ts = Some(now);
    }

    pub fn note_query_ok(&mut self, now: NaiveDateTime) {
        self.last_query_ok_ts = Some(now);
    }

    pub fn note_error(&mut self, _now: NaiveDateTime, message: impl Into<String>) {
        self.last_error = Some(message.into());
    }

    /// 是否查询超时（假在线）：仅 `Ready` 状态判定；从未成功查询时，
    /// 从进入当前状态起算，给登录后的首轮查询留宽限。
    pub fn query_stale_at(&self, now: NaiveDateTime) -> bool {
        if !self.state.is_ready() {
            return false;
        }
        let base = self.last_query_ok_ts.unwrap_or(self.since);
        (now - base).num_seconds() > QUERY_STALE_SECS
    }

    /// 快照出口处刷新 `query_stale` 标记，前端不必自己做时钟运算。
    pub fn refresh_query_stale(&mut self, now: NaiveDateTime) {
        self.query_stale = self.query_stale_at(now);
    }

    /// 断线降级原因；`None` 表示无需暂停开仓。
    pub fn halt_reason(&self) -> Option<String> {
        match self.state {
            GatewaySessionState::Ready => None,
            GatewaySessionState::Disconnected => Some("柜台连接已断开，暂停开仓".into()),
            GatewaySessionState::Idle | GatewaySessionState::Stopped => {
                Some("柜台未启动，暂停开仓".into())
            }
            other => Some(format!("柜台{}，暂停开仓", other.label())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(sec: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 11, 17)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap()
            + chrono::Duration::seconds(sec as i64)
    }

    #[test]
    fn reconnect_counter_only_on_reconnect() {
        let mut h = GatewayHealth::new();
        h.set_state(GatewaySessionState::Connecting, now(1));
        assert_eq!(h.reconnects, 0, "首次连接不计重连");

        h.set_state(GatewaySessionState::LoggingIn, now(2));
        h.set_state(GatewaySessionState::Ready, now(3));
        assert_eq!(h.reconnects, 0);

        h.set_state(GatewaySessionState::Disconnected, now(4));
        assert_eq!(h.disconnects, 1);
        assert!(h.halt_reason().is_some());

        h.set_state(GatewaySessionState::Connecting, now(5));
        assert_eq!(h.reconnects, 1);
        assert_eq!(h.disconnects, 1);
    }

    #[test]
    fn conn_events_track_state_changes_only() {
        let mut h = GatewayHealth::new();
        h.set_state(GatewaySessionState::Connecting, now(1));
        // 同状态重复上报（心跳路径）不追写事件、不刷新 since。
        h.set_state(GatewaySessionState::Connecting, now(2));
        h.set_state(GatewaySessionState::Ready, now(3));
        assert_eq!(h.events.len(), 2);
        assert_eq!(h.events[0].state, GatewaySessionState::Connecting);
        assert_eq!(h.since, now(3));

        h.set_state(GatewaySessionState::Disconnected, now(4));
        h.annotate_last_event("前置断开（reason=4097）");
        assert_eq!(h.events.len(), 3);
        assert_eq!(h.events[2].state, GatewaySessionState::Disconnected);
        assert_eq!(h.events[2].ts, now(4));
        assert_eq!(
            h.events[2].detail.as_deref(),
            Some("前置断开（reason=4097）")
        );
    }

    #[test]
    fn ready_has_no_halt_reason() {
        let mut h = GatewayHealth::new();
        h.set_state(GatewaySessionState::Ready, now(1));
        assert!(h.halt_reason().is_none());
        assert!(h.state.is_ready());
    }

    #[test]
    fn query_stale_only_when_ready_and_silent() {
        let mut h = GatewayHealth::new();
        h.set_state(GatewaySessionState::Ready, now(0));
        assert!(!h.query_stale_at(now(29)), "宽限期内不算超时");
        assert!(h.query_stale_at(now(31)), "从未查询成功且超宽限期应判超时");

        h.note_query_ok(now(30));
        assert!(!h.query_stale_at(now(59)));
        assert!(h.query_stale_at(now(61)));

        // 非 Ready 状态不判查询超时（断线等由状态机负责）。
        h.set_state(GatewaySessionState::Disconnected, now(61));
        assert!(!h.query_stale_at(now(120)));
    }

    #[test]
    fn error_note_does_not_reset_state_since() {
        let mut h = GatewayHealth::new();
        h.set_state(GatewaySessionState::Ready, now(0));
        h.note_error(now(10), "查询失败");
        assert_eq!(h.since, now(0), "错误回报不应重置状态时间");
        assert!(h.query_stale_at(now(31)), "持续报错不能无限推迟超时判定");
    }
}
