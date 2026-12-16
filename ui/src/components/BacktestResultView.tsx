import { money, num, pct, signed, yuan } from "../format";
import type { BacktestResult, InstrumentSpec } from "../types";
import { Card, Empty, Sparkline, Stat } from "../ui";

/** 回测结果展示：绩效、权益曲线、月度收益、成交明细与风控拒单。 */
export function BacktestResultView({
  result,
  instruments = [],
}: {
  result: BacktestResult;
  /** 行情数据模块的合约规格：用于在代码后展示名称。 */
  instruments?: InstrumentSpec[];
}) {
  const m = result.metrics;
  const nameById = new Map(instruments.map((s) => [s.id, s.name]));

  return (
    <>
      <Card title="绩效概览" subtitle={`${result.bars_processed} 根 bar`}>
        <div className="grid cols-3">
          <Stat
            label="总收益"
            value={pct(m.total_return_pct)}
            tone={m.total_return_pct >= 0 ? "up" : "down"}
          />
          <Stat
            label="年化收益"
            value={pct(m.annualized_return_pct)}
            tone={m.annualized_return_pct >= 0 ? "up" : "down"}
          />
          <Stat label="最大回撤" value={pct(m.max_drawdown_pct)} tone="down" />
          <Stat label="夏普" value={num(m.sharpe)} />
          <Stat label="索提诺" value={num(m.sortino)} />
          <Stat label="卡玛" value={num(m.calmar)} />
        </div>
        <div className="hr" />
        <div className="grid cols-3">
          <Stat label="期末权益" value={`${yuan(m.final_equity)} 元`} />
          <Stat label="成交笔数" value={m.trade_count} />
          <Stat label="胜率" value={pct(m.win_rate_pct)} />
          <Stat label="盈亏比" value={num(m.payoff_ratio)} />
          <Stat label="盈利因子" value={num(m.profit_factor)} />
          <Stat label="恢复因子" value={num(m.recovery_factor)} />
          <Stat label="平均单笔" value={`${num(m.avg_trade_pnl)} 元`} />
          <Stat label="最大连亏" value={`${m.max_consecutive_losses} 笔`} />
          <Stat label="保证金占用" value={pct(m.exposure_pct)} />
          <Stat label="手续费" value={`${yuan(m.commission_total)} 元`} />
          <Stat label="滑点成本" value={`${yuan(m.slippage_total)} 元`} />
          <Stat label="最大单笔盈利" value={`${num(m.best_trade)} 元`} />
        </div>
      </Card>

      {result.confidence && (
        <Card
          title="置信区间"
          subtitle={`block bootstrap · 块长 ${result.confidence.block_len} · 重采样 ${result.confidence.samples} 次 · 种子 ${result.confidence.seed}`}
        >
          <div className="grid cols-3">
            <Stat
              label="Sharpe 95% CI"
              value={`${num(result.confidence.sharpe_low)} ~ ${num(result.confidence.sharpe_high)}`}
            />
            <Stat
              label="年化收益 95% CI"
              value={`${pct(result.confidence.annual_return_low)} ~ ${pct(result.confidence.annual_return_high)}`}
            />
            <Stat label="置信水平" value={pct(result.confidence.confidence * 100)} />
          </div>
        </Card>
      )}

      {result.monte_carlo && (
        <Card
          title="蒙特卡洛鲁棒性检验"
          subtitle={`block bootstrap · 块长 ${result.monte_carlo.block_len} · ${result.monte_carlo.samples} 次 · 种子 ${result.monte_carlo.seed}`}
        >
          <div className="grid cols-3">
            <Stat
              label="终值 P5"
              value={`${yuan(result.monte_carlo.terminal_p5)} 元`}
              tone={result.monte_carlo.terminal_p5 >= result.monte_carlo.ruin_threshold ? "up" : "down"}
            />
            <Stat label="终值 P50" value={`${yuan(result.monte_carlo.terminal_p50)} 元`} />
            <Stat
              label="终值 P95"
              value={`${yuan(result.monte_carlo.terminal_p95)} 元`}
              tone="up"
            />
            <Stat label="回撤 P5" value={pct(result.monte_carlo.max_drawdown_p5)} />
            <Stat label="回撤 P50" value={pct(result.monte_carlo.max_drawdown_p50)} tone="down" />
            <Stat label="回撤 P95" value={pct(result.monte_carlo.max_drawdown_p95)} tone="down" />
            <Stat label="破产概率" value={pct(result.monte_carlo.ruin_probability * 100)} tone="down" />
            <Stat label="破产阈值" value={`${yuan(result.monte_carlo.ruin_threshold)} 元`} />
            <Stat label="参与成交" value={`${result.monte_carlo.trade_count} 笔`} />
          </div>
        </Card>
      )}

      <Card title="权益曲线" subtitle="逐 bar 动态权益">
        <Sparkline values={result.equity.map((p) => p.equity)} />
      </Card>

      {m.monthly_returns.length > 0 && (
        <Card title="月度收益" subtitle={`${m.monthly_returns.length} 个月`}>
          <div className="scroll">
            <table>
              <thead>
                <tr>
                  <th scope="col">月份</th>
                  <th scope="col">收益额</th>
                  <th scope="col">收益率</th>
                  <th scope="col">月末权益</th>
                </tr>
              </thead>
              <tbody>
                {m.monthly_returns.map((r) => (
                  <tr key={r.month}>
                    <td className="mono">{r.month}</td>
                    <td className={r.pnl >= 0 ? "up" : "down"}>{signed(r.pnl)}</td>
                    <td className={r.return_pct >= 0 ? "up" : "down"}>{pct(r.return_pct)}</td>
                    <td>{yuan(r.equity_end)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Card>
      )}

      {m.attribution.length > 0 && (
        <Card title="分品种归因" subtitle={`${m.attribution.length} 个品种`}>
          <div className="scroll">
            <table>
              <thead>
                <tr>
                  <th scope="col">品种</th>
                  <th scope="col">已实现盈亏</th>
                  <th scope="col">手续费</th>
                  <th scope="col">净贡献</th>
                  <th scope="col">贡献占比</th>
                  <th scope="col">平仓笔数</th>
                  <th scope="col">胜率</th>
                  <th scope="col">盈利因子</th>
                </tr>
              </thead>
              <tbody>
                {m.attribution.map((a) => (
                  <tr key={a.instrument}>
                    <td className="mono">{a.instrument}</td>
                    <td className={a.realized_pnl >= 0 ? "up" : "down"}>{signed(a.realized_pnl)}</td>
                    <td>{yuan(a.fees)}</td>
                    <td className={a.net >= 0 ? "up" : "down"}>{signed(a.net)}</td>
                    <td>{pct(a.contribution_pct)}</td>
                    <td>{a.trade_count}</td>
                    <td>{pct(a.win_rate)}</td>
                    <td>{num(a.profit_factor)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Card>
      )}

      <Card title="成交明细" subtitle={`共 ${result.trades.length} 笔，显示最近 40 笔`}>
        {result.trades.length === 0 ? (
          <Empty text="该区间没有触发交易" />
        ) : (
          <div className="scroll">
            <table>
              <thead>
                <tr>
                  <th scope="col">时间</th>
                  <th scope="col">合约</th>
                  <th scope="col">方向</th>
                  <th scope="col">开平</th>
                  <th scope="col">价格</th>
                  <th scope="col">手数</th>
                  <th scope="col">手续费</th>
                  <th scope="col">平仓盈亏</th>
                </tr>
              </thead>
              <tbody>
                {result.trades.slice(-40).map((t) => (
                  <tr key={t.id}>
                    <td className="mono">{t.ts}</td>
                    <td>
                      <span className="mono">{t.instrument}</span>
                      {nameById.get(t.instrument) && (
                        <span className="muted small"> · {nameById.get(t.instrument)}</span>
                      )}
                    </td>
                    <td className={t.direction === "buy" ? "up" : "down"}>
                      {t.direction === "buy" ? "买" : "卖"}
                    </td>
                    <td>{t.offset}</td>
                    <td>{num(t.price, 2)}</td>
                    <td>{t.qty}</td>
                    <td>{money(t.commission)}</td>
                    <td className={t.realized_pnl >= 0 ? "up" : "down"}>
                      {signed(t.realized_pnl / 100)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>

      {result.risk_rejects.length > 0 && (
        <Card title="风控拒单" subtitle={`${result.risk_rejects.length} 条`}>
          <div className="scroll">
            <table>
              <thead>
                <tr>
                  <th scope="col">时间</th>
                  <th scope="col">合约</th>
                  <th scope="col">原因</th>
                </tr>
              </thead>
              <tbody>
                {result.risk_rejects.map((r, i) => (
                  <tr key={i}>
                    <td className="mono">{r.ts}</td>
                    <td>
                      <span className="mono">{r.instrument}</span>
                      {nameById.get(r.instrument) && (
                        <span className="muted small"> · {nameById.get(r.instrument)}</span>
                      )}
                    </td>
                    <td>{r.reason}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Card>
      )}
    </>
  );
}
