// 交易域组件按文件拆分到 trading/ 目录；此文件保持原有导出路径不变，
// 页面与钩子仍从 "../components/Trading" 导入。
export {
  ACTIVE_STATUS,
  SESSION_TEXT,
  STATUS_TEXT,
  type TapeTick,
} from "./trading/shared";
export { AccountStrip, GatewayStatus, QuoteHeader } from "./trading/header";
export { DepthPanel, TickTape } from "./trading/quotes";
export { TradeTicket } from "./trading/TradeTicket";
export { PositionsTable } from "./trading/PositionsTable";
export type { StopLevelsInput } from "./trading/PositionsTable";
export { TradesTable, OrdersTable } from "./trading/orders";
export { EquityCostPanel, ReconcilePanel } from "./trading/analytics";
