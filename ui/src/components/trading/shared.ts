import type { GatewaySessionState } from "../../types";

export const STATUS_TEXT: Record<string, string> = {
  pending: "待提交",
  submitted: "已提交",
  accepted: "已报",
  partially_filled: "部分成交",
  filled: "已成交",
  canceled: "已撤",
  rejected: "拒单",
  unknown: "未知",
};

export const ACTIVE_STATUS = new Set(["pending", "submitted", "accepted", "partially_filled"]);

export const offsetText: Record<string, string> = {
  open: "开仓",
  close: "平仓",
  close_today: "平今",
  close_yesterday: "平昨",
};

export interface TapeTick {
  dt: string;
  price: number;
  volume: number;
  dir: number;
}

export const toneOf = (v: number | null) => (v === null || v === 0 ? "" : v > 0 ? "up" : "down");

/** 柜台会话状态的中文标签。 */
export const SESSION_TEXT: Record<GatewaySessionState, string> = {
  idle: "未启动",
  connecting: "连接中",
  authenticating: "认证中",
  logging_in: "登录中",
  settling: "结算确认中",
  ready: "已就绪",
  disconnected: "已断开",
  stopped: "已停止",
};

export const sessionTone = (state: GatewaySessionState) =>
  state === "ready"
    ? "ok"
    : state === "disconnected" || state === "stopped" || state === "idle"
      ? "bad"
      : "warn";
