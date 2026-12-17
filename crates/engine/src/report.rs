//! 回测 HTML 报告：自包含单文件，内嵌 SVG 图表，不依赖外部资源。
//!
//! 供 CLI `yixin-scope report`、Tauri `export_report` 与前端“导出报告”按钮共用。

use std::fmt::Write as _;
use std::path::Path;

use crate::config::{BacktestResult, EquityPoint};
use crate::metrics::Metrics;

/// 报告头部的元信息（回测请求侧已知的信息）。
#[derive(Debug, Clone, Default)]
pub struct ReportMeta {
    pub title: String,
    pub instrument: String,
    pub period: String,
    pub strategy: String,
    pub initial_balance: f64,
    /// 展示成交价用的最小变动价位。
    pub tick_size: f64,
    pub parameters: Vec<(String, String)>,
    pub assumptions: Vec<String>,
    /// 脚本策略的源码 sha256；内置策略为 `None`。
    pub source_hash: Option<String>,
}

impl ReportMeta {
    pub fn title_or_default(&self) -> String {
        if self.title.trim().is_empty() {
            format!("回测报告 · {}", self.instrument)
        } else {
            self.title.clone()
        }
    }
}

/// 渲染完整 HTML。
pub fn render_html(result: &BacktestResult, meta: &ReportMeta) -> String {
    let m = &result.metrics;
    let mut html = String::with_capacity(64 * 1024);
    let equity_svg = equity_chart(&result.equity);
    let drawdown_svg = drawdown_chart(&result.equity);
    let monthly_svg = monthly_chart(&m.monthly_returns);

    html.push_str("<!DOCTYPE html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\">");
    html.push_str("<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">");
    let _ = write!(html, "<title>{}</title>", escape(&meta.title_or_default()));
    html.push_str(STYLE);
    html.push_str("</head><body><main>");
    let _ = write!(
        html,
        "<header><p class=\"eyebrow\">YIXIN BACKTEST</p><h1>{}</h1>\
         <p class=\"sub\">{} · {} · 策略 <b>{}</b></p></header>",
        escape(&meta.title_or_default()),
        escape(&meta.instrument),
        escape(&meta.period),
        escape(&meta.strategy)
    );

    html.push_str("<section class=\"cards\">");
    card(
        &mut html,
        "总收益",
        fmt_pct(m.total_return_pct),
        tone(m.total_return_pct),
    );
    card(
        &mut html,
        "年化收益",
        fmt_pct(m.annualized_return_pct),
        tone(m.annualized_return_pct),
    );
    card(&mut html, "最大回撤", fmt_pct(m.max_drawdown_pct), "neg");
    card(&mut html, "夏普", fmt_opt(m.sharpe), "neutral");
    card(&mut html, "Sortino", fmt_opt(m.sortino), "neutral");
    card(&mut html, "Calmar", fmt_opt(m.calmar), "neutral");
    html.push_str("</section>");

    html.push_str("<section class=\"grid\">");
    html.push_str("<div class=\"panel\"><h2>权益曲线</h2>");
    html.push_str(&equity_svg);
    html.push_str("</div>");
    html.push_str("<div class=\"panel\"><h2>回撤曲线</h2>");
    html.push_str(&drawdown_svg);
    html.push_str("</div>");
    html.push_str("</section>");

    if !m.monthly_returns.is_empty() {
        html.push_str("<section class=\"panel\"><h2>月度收益</h2>");
        html.push_str(&monthly_svg);
        html.push_str("<table class=\"months\"><thead><tr>");
        for h in ["月份", "收益额", "收益率", "月末权益"] {
            let _ = write!(html, "<th>{h}</th>");
        }
        html.push_str("</tr></thead><tbody>");
        for r in &m.monthly_returns {
            let _ = write!(
                html,
                "<tr><td>{}</td><td class=\"{}\">{:.2}</td><td class=\"{}\">{}</td><td>{:.2}</td></tr>",
                escape(&r.month),
                tone(r.pnl),
                r.pnl,
                tone(r.pnl),
                fmt_pct(r.return_pct),
                r.equity_end
            );
        }
        html.push_str("</tbody></table></div>");
    }

    if !m.attribution.is_empty() {
        html.push_str(
            "<section class=\"panel\"><h2>分品种归因</h2><table class=\"trades\"><thead><tr>",
        );
        for h in [
            "品种",
            "已实现盈亏",
            "手续费",
            "净贡献",
            "贡献占比",
            "平仓笔数",
            "胜率",
            "盈利因子",
        ] {
            let _ = write!(html, "<th>{h}</th>");
        }
        html.push_str("</tr></thead><tbody>");
        for a in &m.attribution {
            let _ = write!(
                html,
                "<tr><td>{}</td><td class=\"{}\">{:.2}</td><td>{:.2}</td><td class=\"{}\">{:.2}</td>\
                 <td>{:.2}%</td><td>{}</td><td>{:.1}%</td><td>{}</td></tr>",
                escape(&a.instrument),
                tone(a.realized_pnl),
                a.realized_pnl,
                a.fees,
                tone(a.net),
                a.net,
                a.contribution_pct,
                a.trade_count,
                a.win_rate,
                fmt_opt(a.profit_factor)
            );
        }
        html.push_str("</tbody></table></section>");
    }

    html.push_str("<section class=\"panel\"><h2>绩效明细</h2><table class=\"kv\"><tbody>");
    for (k, v) in metric_rows(m) {
        let _ = write!(
            html,
            "<tr><td>{}</td><td>{}</td></tr>",
            escape(&k),
            escape(&v)
        );
    }
    html.push_str("</tbody></table></section>");

    if let Some(ci) = &result.confidence {
        html.push_str("<section class=\"panel\"><h2>置信区间</h2><table class=\"kv\"><tbody>");
        let _ = write!(
            html,
            "<tr><td>Sharpe（95% CI）</td><td>{:.2} ~ {:.2}</td></tr>\
             <tr><td>年化收益（95% CI）</td><td>{:.2}% ~ {:.2}%</td></tr>\
             <tr><td>方法</td><td>block bootstrap（块长 {}，重采样 {} 次，种子 {}）</td></tr>",
            ci.sharpe_low,
            ci.sharpe_high,
            ci.annual_return_low,
            ci.annual_return_high,
            ci.block_len,
            ci.samples,
            ci.seed
        );
        html.push_str("</tbody></table></section>");
    }

    if let Some(mc) = &result.monte_carlo {
        html.push_str(
            "<section class=\"panel\"><h2>蒙特卡洛鲁棒性检验</h2><table class=\"kv\"><tbody>",
        );
        let _ = write!(
            html,
            "<tr><td>终值 P5 / P50 / P95</td><td>{:.2} / {:.2} / {:.2}</td></tr>\
             <tr><td>最大回撤 P5 / P50 / P95</td><td>{:.2}% / {:.2}% / {:.2}%</td></tr>\
             <tr><td>破产概率</td><td>{:.1}%（阈值 {:.2}）</td></tr>\
             <tr><td>方法</td><td>block bootstrap（块长 {}，重采样 {} 次，种子 {}）</td></tr>",
            mc.terminal_p5,
            mc.terminal_p50,
            mc.terminal_p95,
            mc.max_drawdown_p5,
            mc.max_drawdown_p50,
            mc.max_drawdown_p95,
            mc.ruin_probability * 100.0,
            mc.ruin_threshold,
            mc.block_len,
            mc.samples,
            mc.seed
        );
        html.push_str("</tbody></table></section>");
    }

    html.push_str("<section class=\"panel\"><h2>成交明细（最新 50 笔）</h2><table class=\"trades\"><thead><tr>");
    for h in [
        "时间",
        "合约",
        "方向",
        "开平",
        "手数",
        "价格",
        "平仓盈亏",
        "手续费",
    ] {
        let _ = write!(html, "<th>{h}</th>");
    }
    html.push_str("</tr></thead><tbody>");
    let start = result.trades.len().saturating_sub(50);
    let tick_size = if meta.tick_size > 0.0 {
        meta.tick_size
    } else {
        1.0
    };
    for t in &result.trades[start..] {
        let pnl = t.realized_pnl.yuan();
        let _ = write!(
            html,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{:.2}</td>\
             <td class=\"{}\">{:.2}</td><td>{:.2}</td></tr>",
            t.ts.format("%Y-%m-%d %H:%M"),
            escape(&t.instrument.to_string()),
            match t.direction {
                yixin_core::Direction::Buy => "买",
                yixin_core::Direction::Sell => "卖",
            },
            if t.offset.is_close() { "平" } else { "开" },
            t.qty,
            t.price.to_f64(tick_size),
            tone(pnl),
            pnl,
            t.commission.yuan()
        );
    }
    html.push_str("</tbody></table>");
    if result.trades.is_empty() {
        html.push_str("<p class=\"empty\">回测区间内没有成交。</p>");
    }
    html.push_str("</section>");

    if !result.risk_rejects.is_empty() {
        html.push_str(
            "<section class=\"panel\"><h2>风控拒单</h2><table class=\"trades\"><thead><tr>",
        );
        html.push_str("<th>时间</th><th>合约</th><th>原因</th></tr></thead><tbody>");
        for r in result.risk_rejects.iter().take(50) {
            let _ = write!(
                html,
                "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                r.ts.format("%Y-%m-%d %H:%M"),
                escape(&r.instrument),
                escape(&r.reason)
            );
        }
        html.push_str("</tbody></table></section>");
    }

    html.push_str("<section class=\"panel\"><h2>回测假设与口径</h2><ul class=\"notes\">");
    for note in &meta.assumptions {
        let _ = write!(html, "<li>{}</li>", escape(note));
    }
    html.push_str("</ul>");
    if !meta.parameters.is_empty() {
        html.push_str("<h3>参数</h3><table class=\"kv\"><tbody>");
        for (k, v) in &meta.parameters {
            let _ = write!(
                html,
                "<tr><td>{}</td><td>{}</td></tr>",
                escape(k),
                escape(v)
            );
        }
        html.push_str("</tbody></table>");
    }
    html.push_str("</section>");

    let _ = write!(
        html,
        "<footer>初始资金 {:.2} · 期末权益 {:.2} · {} 个交易日 · {} 根 bar",
        meta.initial_balance, m.final_equity, m.trading_days, m.bars
    );
    if let Some(hash) = &meta.source_hash {
        let _ = write!(html, " · 源码 sha256 {}", escape(hash));
    }
    html.push_str("</footer>");
    html.push_str("</main></body></html>");
    html
}

/// 写入文件，自动创建父目录。
pub fn write_html(
    path: impl AsRef<Path>,
    result: &BacktestResult,
    meta: &ReportMeta,
) -> std::io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, render_html(result, meta))
}

fn metric_rows(m: &Metrics) -> Vec<(String, String)> {
    vec![
        ("胜率".into(), fmt_pct(m.win_rate_pct)),
        ("盈亏比".into(), fmt_opt(m.payoff_ratio)),
        ("盈利因子".into(), fmt_opt(m.profit_factor)),
        ("恢复因子".into(), fmt_opt(m.recovery_factor)),
        ("交易笔数".into(), m.trade_count.to_string()),
        (
            "盈利 / 亏损笔数".into(),
            format!("{} / {}", m.win_count, m.loss_count),
        ),
        ("平均单笔盈亏".into(), format!("{:.2}", m.avg_trade_pnl)),
        ("最大单笔盈利".into(), format!("{:.2}", m.best_trade)),
        ("最大单笔亏损".into(), format!("{:.2}", m.worst_trade)),
        (
            "最长连胜 / 连亏".into(),
            format!("{} / {}", m.max_consecutive_wins, m.max_consecutive_losses),
        ),
        (
            "最大回撤金额".into(),
            format!("{:.2}", m.max_drawdown_amount),
        ),
        (
            "最大回撤持续".into(),
            format!("{} 根 bar", m.max_drawdown_days),
        ),
        ("平均保证金占用".into(), fmt_pct(m.exposure_pct)),
        ("手续费合计".into(), format!("{:.2}", m.commission_total)),
        ("滑点合计".into(), format!("{:.2}", m.slippage_total)),
        ("换手额".into(), format!("{:.2}", m.turnover)),
        ("手续费率".into(), format!("{:.4}%", m.fee_ratio_pct)),
        ("滑点率".into(), format!("{:.4}%", m.slippage_ratio_pct)),
    ]
}

fn card(html: &mut String, label: &str, value: String, cls: &str) {
    let _ = write!(
        html,
        "<div class=\"card\"><span>{}</span><strong class=\"{}\">{}</strong></div>",
        escape(label),
        cls,
        escape(&value)
    );
}

fn tone(v: f64) -> &'static str {
    if v > 0.0 {
        "pos"
    } else if v < 0.0 {
        "neg"
    } else {
        "neutral"
    }
}

fn fmt_pct(v: f64) -> String {
    format!("{v:.2}%")
}

fn fmt_opt(v: Option<f64>) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{x:.2}"),
        Some(_) => "∞".into(),
        None => "—".into(),
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 把权益序列映射到 SVG 坐标。
fn series_points(points: &[EquityPoint], width: f64, height: f64) -> (Vec<(f64, f64)>, f64, f64) {
    let n = points.len();
    if n == 0 {
        return (Vec::new(), 0.0, 0.0);
    }
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in points {
        lo = lo.min(p.equity);
        hi = hi.max(p.equity);
    }
    if (hi - lo).abs() < 1e-9 {
        hi += 1.0;
        lo -= 1.0;
    }
    let pad = (hi - lo) * 0.08;
    let (lo, hi) = (lo - pad, hi + pad);
    let xs = |i: usize| {
        if n <= 1 {
            width / 2.0
        } else {
            i as f64 / (n - 1) as f64 * width
        }
    };
    let ys = |v: f64| height - (v - lo) / (hi - lo) * height;
    let pts = points
        .iter()
        .enumerate()
        .map(|(i, p)| (xs(i), ys(p.equity)))
        .collect();
    (pts, lo, hi)
}

fn equity_chart(points: &[EquityPoint]) -> String {
    let (w, h) = (720.0, 240.0);
    let (pts, lo, hi) = series_points(points, w, h);
    if pts.is_empty() {
        return "<p class=\"empty\">无权益数据</p>".into();
    }
    let line = pts
        .iter()
        .map(|(x, y)| format!("{x:.1},{y:.1}"))
        .collect::<Vec<_>>()
        .join(" ");
    let last = pts[pts.len() - 1];
    let area = format!("0,{h:.0} {line} {},{}", last.0, h);
    let mut out = String::new();
    let _ = write!(
        out,
        "<svg viewBox=\"0 0 {w} {h}\" preserveAspectRatio=\"none\" class=\"chart\">\
         <defs><linearGradient id=\"eq\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"1\">\
         <stop offset=\"0%\" stop-color=\"#22c55e\" stop-opacity=\".35\"/>\
         <stop offset=\"100%\" stop-color=\"#22c55e\" stop-opacity=\"0\"/></linearGradient></defs>\
         <path d=\"M {area} Z\" fill=\"url(#eq)\"/>\
         <polyline points=\"{line}\" fill=\"none\" stroke=\"#22c55e\" stroke-width=\"2\"/>"
    );
    let _ = write!(
        out,
        "<text x=\"4\" y=\"12\" class=\"axis\">{hi:.0}</text>\
         <text x=\"4\" y=\"{:.0}\" class=\"axis\">{lo:.0}</text></svg>",
        h - 4.0
    );
    out
}

fn drawdown_chart(points: &[EquityPoint]) -> String {
    let (w, h) = (720.0, 180.0);
    if points.is_empty() {
        return "<p class=\"empty\">无回撤数据</p>".into();
    }
    let mut peak = f64::NEG_INFINITY;
    let mut dd = Vec::with_capacity(points.len());
    let mut worst: f64 = 0.0;
    for p in points {
        peak = peak.max(p.equity);
        let v = if peak > 0.0 {
            (p.equity / peak - 1.0) * 100.0
        } else {
            0.0
        };
        worst = worst.min(v);
        dd.push(v);
    }
    if worst >= 0.0 {
        worst = -1.0;
    }
    let n = dd.len();
    let line = dd
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = if n <= 1 {
                w / 2.0
            } else {
                i as f64 / (n - 1) as f64 * w
            };
            let y = -v / worst.abs() * h;
            format!("{x:.1},{y:.1}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    let area = format!("0,0 {line} {w},0");
    let mut out = String::new();
    let _ = write!(
        out,
        "<svg viewBox=\"0 0 {w} {h}\" preserveAspectRatio=\"none\" class=\"chart\">\
         <path d=\"M {area} Z\" fill=\"#ef444455\"/>\
         <polyline points=\"{line}\" fill=\"none\" stroke=\"#ef4444\" stroke-width=\"1.5\"/>\
         <text x=\"4\" y=\"12\" class=\"axis\">0%</text>\
         <text x=\"4\" y=\"{:.0}\" class=\"axis\">{worst:.2}%</text></svg>",
        h - 4.0
    );
    out
}

fn monthly_chart(months: &[crate::metrics::MonthlyReturn]) -> String {
    if months.is_empty() {
        return "<p class=\"empty\">无月度数据</p>".into();
    }
    let (w, h) = (720.0, 160.0);
    let n = months.len();
    let max_abs = months
        .iter()
        .map(|m| m.return_pct.abs())
        .fold(0.0f64, f64::max)
        .max(1.0);
    let slot = w / n as f64;
    let bar_w = (slot * 0.62).max(2.0);
    let zero = h / 2.0;
    let mut out = String::new();
    let _ = write!(
        out,
        "<svg viewBox=\"0 0 {w} {h}\" preserveAspectRatio=\"none\" class=\"chart\">\
         <line x1=\"0\" y1=\"{zero}\" x2=\"{w}\" y2=\"{zero}\" stroke=\"#ffffff22\"/>"
    );
    for (i, m) in months.iter().enumerate() {
        let x = i as f64 * slot + (slot - bar_w) / 2.0;
        let hgt = (m.return_pct.abs() / max_abs * (h / 2.0 - 6.0)).max(0.5);
        let (y, color) = if m.return_pct >= 0.0 {
            (zero - hgt, "#22c55e")
        } else {
            (zero, "#ef4444")
        };
        let _ = write!(
            out,
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{bar_w:.1}\" height=\"{hgt:.1}\" rx=\"1.5\" fill=\"{color}\"><title>{} {:.2}%</title></rect>",
            escape(&m.month),
            m.return_pct
        );
    }
    out.push_str("</svg>");
    out
}

const STYLE: &str = r#"<style>
:root{color-scheme:dark}
*{box-sizing:border-box}
body{margin:0;background:#0b0e14;color:#e6e9ef;font-family:"Segoe UI",system-ui,-apple-system,"Microsoft YaHei",sans-serif}
main{max-width:1180px;margin:0 auto;padding:36px 24px 64px}
header{margin-bottom:26px}
.eyebrow{letter-spacing:.22em;font-size:11px;color:#7c8798;margin:0 0 6px}
h1{font-size:26px;margin:0 0 8px;font-weight:650}
h2{font-size:15px;margin:0 0 14px;font-weight:600;color:#c8cfdb}
.sub{margin:0;color:#98a3b3;font-size:13px}
.cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));gap:12px;margin-bottom:18px}
.card{background:#121722;border:1px solid #1e2634;border-radius:10px;padding:14px 16px;display:flex;flex-direction:column;gap:8px}
.card span{font-size:12px;color:#8a95a7}
.card strong{font-size:22px;font-weight:650;font-variant-numeric:tabular-nums}
.pos{color:#22c55e}.neg{color:#ef4444}.neutral{color:#e6e9ef}
.grid{display:grid;grid-template-columns:1fr;gap:14px;margin-bottom:14px}
.panel{background:#121722;border:1px solid #1e2634;border-radius:10px;padding:18px;margin-bottom:14px;overflow:auto}
.chart{width:100%;height:auto;display:block}
.axis{fill:#6b7688;font-size:10px}
table{width:100%;border-collapse:collapse;font-size:12.5px;font-variant-numeric:tabular-nums}
th{text-align:left;color:#8a95a7;font-weight:500;padding:7px 10px;border-bottom:1px solid #1e2634;position:sticky;top:0;background:#121722}
td{padding:7px 10px;border-bottom:1px solid #171d28;white-space:nowrap}
.months{margin-top:12px}
.kv td:first-child{color:#8a95a7;width:42%}
.trades td,.trades th{font-size:12px}
.empty{color:#6b7688;font-size:13px}
.notes{color:#98a3b3;font-size:13px;line-height:1.8;margin:0;padding-left:18px}
h3{font-size:13px;color:#c8cfdb;margin:18px 0 8px}
footer{margin-top:26px;color:#66707f;font-size:12px;text-align:center}
</style>"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DailyEquity, EquityPoint};
    use chrono::NaiveDate;
    use yixin_core::{Account, Money};

    fn point(day: u32, equity: f64) -> EquityPoint {
        let d = NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        EquityPoint {
            dt: d.and_hms_opt(15, 0, 0).unwrap(),
            trading_day: d,
            equity,
            balance: equity,
            unrealized: 0.0,
            margin: 0.0,
            available: equity,
        }
    }

    fn result() -> BacktestResult {
        let equity = vec![point(10, 100.0), point(11, 130.0), point(12, 110.0)];
        let daily = vec![
            DailyEquity {
                trading_day: NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
                equity: 100.0,
                pnl: 0.0,
                commission: 0.0,
                trade_count: 0,
            },
            DailyEquity {
                trading_day: NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
                equity: 130.0,
                pnl: 30.0,
                commission: 0.0,
                trade_count: 1,
            },
            DailyEquity {
                trading_day: NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
                equity: 110.0,
                pnl: -20.0,
                commission: 0.0,
                trade_count: 1,
            },
        ];
        let metrics = Metrics::compute(
            Money::from_yuan(100.0),
            &equity,
            &daily,
            &[],
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
        );
        BacktestResult {
            metrics,
            equity,
            daily,
            trades: Vec::new(),
            orders: Vec::new(),
            logs: Vec::new(),
            risk_rejects: Vec::new(),
            final_account: Account::new(Money::from_yuan(110.0)),
            bars_processed: 3,
            confidence: None,
            monte_carlo: None,
        }
    }

    #[test]
    fn html_contains_core_sections_and_escapes() {
        let html = render_html(
            &result(),
            &ReportMeta {
                instrument: "rb2601".into(),
                period: "2026-11-10 ~ 2026-11-12".into(),
                strategy: "ma_cross <x>".into(),
                initial_balance: 100.0,
                ..ReportMeta::default()
            },
        );
        assert!(html.contains("权益曲线"));
        assert!(html.contains("回撤曲线"));
        assert!(html.contains("绩效明细"));
        assert!(html.contains("月度收益"));
        assert!(html.contains("2026-11"));
        assert!(html.contains("ma_cross &lt;x&gt;"));
        assert!(!html.contains("ma_cross <x>"));
    }
}
