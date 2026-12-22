//! 在线历史行情拉取：新浪（主）、东方财富（辅）。
//!
//! 数据源分工与实测约束（2026-11）：
//! - 新浪 `InnerFuturesNewService`：日线全历史（连续 `RB0` 与具体合约 `RB2601` 均可），
//!   1 分钟仅最近几个交易日（固定约 1000 根，`count` 参数不生效）；返回 JSONP 需剥离。
//! - 东财 `push2` clist：合约清单可用（fs=m:{交易所编码}）；`push2his` K 线在部分
//!   网络环境下会被对端重置，必须运行时探测，失败时向上层返回明确错误以便降级。
//! - 深度分钟历史受源覆盖限制，超出部分需离线 CSV 导入。
//! - 价格按合约 `tick_size` 整数化；分钟 bar 夜盘归属复用 `TradingCalendar::trading_day_of`。

use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime};
use serde_json::Value;
use yixin_core::{Bar, InstrumentId, Price, TradingCalendar};

use crate::dto::ContractRow;
use crate::error::{AppError, AppResult};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

const SINA_API: &str =
    "https://stock2.finance.sina.com.cn/futures/api/jsonp.php/var%20_q=/InnerFuturesNewService.";

/// 东财期货各交易所市场编码（clist / kline 的 secid 前缀）。
pub fn eastmoney_market(exchange: &str) -> Option<u32> {
    match exchange {
        "SHFE" => Some(113),
        "DCE" => Some(114),
        "CZCE" => Some(115),
        "CFFEX" => Some(8),
        "INE" => Some(142),
        "GFEX" => Some(225),
        _ => None,
    }
}

/// 带超时与 UA 的 GET，响应体按 UTF-8 宽容解码。
fn http_get(url: &str) -> AppResult<String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .build();
    let resp = agent
        .get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| AppError::External(format!("请求失败 {url}: {e}")))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .read_to_end(&mut bytes)
        .map_err(|e| AppError::External(format!("读取响应失败 {url}: {e}")))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 东财接口复用同一个 Agent（连接池 + keep-alive）。
///
/// 东财风控会对短时间内频繁新建的裸请求直接断连（表现为「查询一次后一直失败」），
/// 复用连接并补齐浏览器常见请求头可以显著降低触发概率。
fn eastmoney_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(15))
            .build()
    })
}

fn eastmoney_get(url: &str) -> AppResult<String> {
    let resp = eastmoney_agent()
        .get(url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "*/*")
        .set("Accept-Language", "zh-CN,zh;q=0.9")
        .set("Referer", "https://quote.eastmoney.com/")
        .call()
        .map_err(|e| AppError::External(format!("请求失败 {url}: {e}")))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .read_to_end(&mut bytes)
        .map_err(|e| AppError::External(format!("读取响应失败 {url}: {e}")))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 东财请求重试：对端偶发断连时退避重试，避免一次抖动导致整次查询失败。
fn eastmoney_get_retry(url: &str) -> AppResult<String> {
    let mut last = None;
    for attempt in 0..3u64 {
        match eastmoney_get(url) {
            Ok(text) => return Ok(text),
            Err(e) => {
                last = Some(e);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(400 * (attempt + 1)));
                }
            }
        }
    }
    Err(last.expect("至少尝试过一次"))
}

/// 剥离 JSONP 包装：取第一个 `(` 与最后一个 `)` 之间的内容。
fn strip_jsonp(text: &str) -> &str {
    match (text.find('('), text.rfind(')')) {
        (Some(a), Some(b)) if b > a => text[a + 1..b].trim(),
        _ => text.trim(),
    }
}

/// 解析 JSONP 正文；新浪错误返回 `{"__ERROR":..,"__ERRORMSG":..}`，转成明确错误。
fn parse_jsonp(text: &str, source: &str) -> AppResult<Value> {
    let body = strip_jsonp(text);
    let v: Value = serde_json::from_str(body)
        .map_err(|e| AppError::Parse(format!("{source} 返回非法 JSON: {e}")))?;
    if let Some(msg) = v.get("__ERRORMSG").and_then(|m| m.as_str()) {
        return Err(AppError::External(format!("{source} 返回错误: {msg}")));
    }
    Ok(v)
}

fn parse_num(v: &Value, field: &str, idx: usize) -> AppResult<f64> {
    v.get(field)
        .and_then(|x| x.as_str())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .ok_or_else(|| AppError::Parse(format!("第 {} 条记录 {field} 不是数字", idx + 1)))
}

#[allow(clippy::too_many_arguments)]
fn bar_from(
    id: &InstrumentId,
    trading_day: NaiveDate,
    dt: NaiveDateTime,
    o: f64,
    h: f64,
    l: f64,
    c: f64,
    vol: i64,
    oi: i64,
    tick: f64,
) -> Bar {
    Bar::new(
        id.clone(),
        trading_day,
        dt,
        Price::from_f64(o, tick),
        Price::from_f64(h, tick),
        Price::from_f64(l, tick),
        Price::from_f64(c, tick),
        vol,
        oi,
    )
}

/* ------------------------------ 新浪 ------------------------------ */

/// 新浪合约代码：具体合约大写（`rb2601` → `RB2601`），主力连续为品种+0（`rb` → `RB0`）。
/// 郑商所本地用 3 位年月（`TA701`），新浪要求 4 位（`TA2701`），此处自动补全年份。
pub fn sina_symbol(id: &InstrumentId) -> String {
    if id.is_continuous() {
        return format!("{}0", id.product().to_ascii_uppercase());
    }
    let symbol = id.symbol().to_ascii_uppercase();
    if id.exchange() == "CZCE" {
        if let Some(full) = czce_full_year(&symbol, &id.product().to_ascii_uppercase()) {
            return full;
        }
    }
    symbol
}

/// 把郑商所 3 位年月（`TA701`）补成距当前年份最近的 4 位年份（`TA2701`）。
fn czce_full_year(symbol: &str, product: &str) -> Option<String> {
    let month = symbol.strip_prefix(product)?;
    if month.len() != 3 || !month.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let year_digit: i32 = month[..1].parse().ok()?;
    let current = Local::now().year();
    let decade = current / 10 * 10;
    let year = [decade - 10, decade, decade + 10]
        .into_iter()
        .map(|d| d + year_digit)
        .min_by_key(|y| (y - current).abs())?;
    Some(format!("{product}{:02}{}", year % 100, &month[1..]))
}

/// 新浪日线全历史：`getDailyKLine?symbol=RB2601`。
pub fn sina_daily_bars(id: &InstrumentId, tick: f64) -> AppResult<Vec<Bar>> {
    let url = format!("{}getDailyKLine?symbol={}", SINA_API, sina_symbol(id));
    let text = http_get(&url)?;
    parse_sina_daily(&text, id, tick)
}

/// 解析新浪日线 JSONP 响应（公开以供单测注入，不触网）。
pub fn parse_sina_daily(text: &str, id: &InstrumentId, tick: f64) -> AppResult<Vec<Bar>> {
    let json = parse_jsonp(text, "新浪日线")?;
    let arr = json
        .as_array()
        .ok_or_else(|| AppError::Parse("新浪日线返回的不是数组".into()))?;
    let mut out = Vec::with_capacity(arr.len());
    for (i, row) in arr.iter().enumerate() {
        let d = row
            .get("d")
            .and_then(|x| x.as_str())
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .ok_or_else(|| AppError::Parse(format!("新浪日线第 {i} 条日期非法")))?;
        let dt = d.and_hms_opt(15, 0, 0).expect("15:00 合法");
        let oi = row
            .get("p")
            .and_then(|x| x.as_str())
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        out.push(bar_from(
            id,
            d,
            dt,
            parse_num(row, "o", i)?,
            parse_num(row, "h", i)?,
            parse_num(row, "l", i)?,
            parse_num(row, "c", i)?,
            parse_num(row, "v", i)? as i64,
            oi,
            tick,
        ));
    }
    Ok(out)
}

/// 新浪 1 分钟（仅最近几个交易日，约 1000 根）：`getFewMinLine?type=1`。
pub fn sina_minute_bars(
    id: &InstrumentId,
    tick: f64,
    cal: &TradingCalendar,
) -> AppResult<Vec<Bar>> {
    let url = format!(
        "{}getFewMinLine?symbol={}&type=1&count=2000",
        SINA_API,
        sina_symbol(id)
    );
    let text = http_get(&url)?;
    parse_sina_minute(&text, id, tick, cal)
}

/// 解析新浪 1 分钟 JSONP 响应（公开以供单测注入，不触网）。
pub fn parse_sina_minute(
    text: &str,
    id: &InstrumentId,
    tick: f64,
    cal: &TradingCalendar,
) -> AppResult<Vec<Bar>> {
    let json = parse_jsonp(text, "新浪分钟")?;
    let arr = match json.as_array() {
        Some(arr) => arr,
        None if json.is_null() => {
            return Err(AppError::Parse(format!(
                "新浪没有 {} 的 1 分钟数据（代码可能不受支持）",
                sina_symbol(id)
            )));
        }
        None => return Err(AppError::Parse("新浪分钟返回的不是数组".into())),
    };
    let mut out = Vec::with_capacity(arr.len());
    for (i, row) in arr.iter().enumerate() {
        let d = row
            .get("d")
            .and_then(|x| x.as_str())
            .and_then(|s| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok())
            .ok_or_else(|| AppError::Parse(format!("新浪分钟第 {i} 条时间非法")))?;
        let oi = row
            .get("p")
            .and_then(|x| x.as_str())
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        out.push(bar_from(
            id,
            cal.trading_day_of(d),
            d,
            parse_num(row, "o", i)?,
            parse_num(row, "h", i)?,
            parse_num(row, "l", i)?,
            parse_num(row, "c", i)?,
            parse_num(row, "v", i)? as i64,
            oi,
            tick,
        ));
    }
    Ok(out)
}

/* ------------------------------ 东方财富 ------------------------------ */

/// 东财 secid：具体合约 `{market}.{symbol}`，主力连续 `{market}.{品种}m`。
pub fn eastmoney_secid(id: &InstrumentId) -> AppResult<String> {
    let market = eastmoney_market(id.exchange())
        .ok_or_else(|| AppError::Invalid(format!("东财不支持交易所 {}", id.exchange())))?;
    let symbol = if id.is_continuous() {
        format!("{}m", id.product().to_ascii_lowercase())
    } else {
        id.symbol().to_string()
    };
    Ok(format!("{market}.{symbol}"))
}

/// 东财 1 分钟补缺：`push2his` kline，klt=1。部分网络环境对端重置连接，错误向上抛。
pub fn eastmoney_minute_bars(
    id: &InstrumentId,
    tick: f64,
    cal: &TradingCalendar,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> AppResult<Vec<Bar>> {
    let secid = eastmoney_secid(id)?;
    let beg = start
        .map(|d| d.format("%Y%m%d").to_string())
        .unwrap_or_else(|| "0".into());
    let url = format!(
        "https://push2his.eastmoney.com/api/qt/stock/kline/get?secid={secid}\
         &klt=1&fqt=0&fields1=f1,f2,f3,f4,f5,f6&fields2=f51,f52,f53,f54,f55,f56\
         &beg={beg}&end=20500000&lmt=1000000"
    );
    let text = eastmoney_get_retry(&url)?;
    parse_eastmoney_minute(&text, id, tick, cal, start, end)
}

/// 解析东财分钟 K 线响应（公开以供单测注入，不触网）。
///
/// 字段顺序（fields2=f51..f56）：`日期 时间,开,收,高,低,量`。
pub fn parse_eastmoney_minute(
    text: &str,
    id: &InstrumentId,
    tick: f64,
    cal: &TradingCalendar,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> AppResult<Vec<Bar>> {
    let json: Value = serde_json::from_str(text.trim())
        .map_err(|e| AppError::Parse(format!("东财分钟返回非法 JSON: {e}")))?;
    if json.get("data").map(|d| d.is_null()).unwrap_or(true) {
        return Err(AppError::External(format!(
            "东财没有 {} 的 1 分钟数据（或 secid 不被支持）",
            eastmoney_secid(id)?
        )));
    }
    let klines = json["data"]["klines"]
        .as_array()
        .ok_or_else(|| AppError::Parse("东财分钟 klines 字段缺失".into()))?;
    let mut out = Vec::with_capacity(klines.len());
    for (i, row) in klines.iter().enumerate() {
        let raw = row
            .as_str()
            .ok_or_else(|| AppError::Parse(format!("东财分钟第 {i} 条不是字符串")))?;
        let parts: Vec<&str> = raw.split(',').collect();
        if parts.len() < 6 {
            return Err(AppError::Parse(format!("东财分钟第 {i} 条字段不足")));
        }
        let dt = NaiveDateTime::parse_from_str(parts[0], "%Y-%m-%d %H:%M")
            .map_err(|_| AppError::Parse(format!("东财分钟第 {i} 条时间非法: {}", parts[0])))?;
        let trading_day = cal.trading_day_of(dt);
        // 区间按交易日过滤：夜盘 bar 归属次一交易日，与缺口统计口径一致。
        if let Some(s) = start {
            if trading_day < s {
                continue;
            }
        }
        if let Some(e) = end {
            if trading_day > e {
                continue;
            }
        }
        let num = |k: usize| -> AppResult<f64> {
            parts[k]
                .trim()
                .parse::<f64>()
                .map_err(|_| AppError::Parse(format!("东财分钟第 {i} 条第 {k} 列不是数字")))
        };
        out.push(bar_from(
            id,
            trading_day,
            dt,
            num(1)?,
            num(3)?,
            num(4)?,
            num(2)?,
            num(5)? as i64,
            0, // 东财 K 线接口不返回持仓量
            tick,
        ));
    }
    Ok(out)
}

/// 东财合约清单：`push2` clist，`fs=m:{market}`，自动翻页。
pub fn eastmoney_contracts(exchange: &str) -> AppResult<Vec<ContractRow>> {
    let market = eastmoney_market(exchange)
        .ok_or_else(|| AppError::Invalid(format!("东财不支持交易所 {exchange}")))?;
    let mut out = Vec::new();
    let mut pn = 1usize;
    const PAGE_SIZE: usize = 1000;
    loop {
        let url = format!(
            "https://push2.eastmoney.com/api/qt/clist/get?pn={pn}&pz={PAGE_SIZE}&fs=m:{market}\
             &fields=f12,f14"
        );
        let text = eastmoney_get_retry(&url)?;
        let json: Value = serde_json::from_str(text.trim())
            .map_err(|e| AppError::Parse(format!("东财合约清单返回非法 JSON: {e}")))?;
        let total = json["data"]["total"].as_u64().unwrap_or(0) as usize;
        let diff = json
            .pointer("/data/diff")
            .ok_or_else(|| AppError::External(format!("东财没有交易所 {exchange} 的合约清单")))?;
        let rows: Vec<&Value> = match diff {
            Value::Array(arr) => arr.iter().collect(),
            Value::Object(map) => {
                // diff 是以序号字符串为键的对象；按数值排序保持服务端顺序。
                let mut kv: Vec<(usize, &Value)> = map
                    .iter()
                    .filter_map(|(k, v)| k.parse::<usize>().ok().map(|i| (i, v)))
                    .collect();
                kv.sort_by_key(|(i, _)| *i);
                kv.into_iter().map(|(_, v)| v).collect()
            }
            _ => Vec::new(),
        };
        let collected = rows.len();
        for row in rows {
            let code = row.get("f12").and_then(|x| x.as_str()).unwrap_or("");
            if code.is_empty() {
                continue;
            }
            out.push(ContractRow {
                exchange: exchange.to_string(),
                code: code.to_string(),
                instrument: InstrumentId::new(exchange, code).to_string(),
                name: row
                    .get("f14")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
        // 不满一页说明已到末尾；total 仅在服务端返回有效值时作为结束依据。
        if (total > 0 && out.len() >= total) || collected < PAGE_SIZE || pn > 20 {
            break;
        }
        pn += 1;
    }
    Ok(out)
}

/// 解析东财合约清单响应（公开以供单测注入，不触网）。
pub fn parse_eastmoney_contracts(text: &str, exchange: &str) -> AppResult<Vec<ContractRow>> {
    let json: Value = serde_json::from_str(text.trim())
        .map_err(|e| AppError::Parse(format!("东财合约清单返回非法 JSON: {e}")))?;
    let diff = json
        .pointer("/data/diff")
        .ok_or_else(|| AppError::External(format!("东财没有交易所 {exchange} 的合约清单")))?;
    let rows: Vec<&Value> = match diff {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(map) => {
            let mut kv: Vec<(usize, &Value)> = map
                .iter()
                .filter_map(|(k, v)| k.parse::<usize>().ok().map(|i| (i, v)))
                .collect();
            kv.sort_by_key(|(i, _)| *i);
            kv.into_iter().map(|(_, v)| v).collect()
        }
        _ => Vec::new(),
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let code = row.get("f12").and_then(|x| x.as_str()).unwrap_or("");
        if code.is_empty() {
            continue;
        }
        out.push(ContractRow {
            exchange: exchange.to_string(),
            code: code.to_string(),
            instrument: InstrumentId::new(exchange, code).to_string(),
            name: row
                .get("f14")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        });
    }
    Ok(out)
}

/* ------------------------------ 测试 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    fn tick() -> f64 {
        1.0
    }

    const SINA_DAILY: &str = r#"/*<script>location.href='//sina.com';</script>*/
var _q=([{"d":"2025-01-16","o":"3340.000","h":"3376.000","l":"3322.000","c":"3369.000","v":"546","p":"361","s":"3348.000"},{"d":"2025-01-17","o":"3364.000","h":"3380.000","l":"3350.000","c":"3372.000","v":"640","p":"400","s":"3366.000"}]);"#;

    const SINA_MINUTE: &str = r#"/*<script>location.href='//sina.com';</script>*/
var _q=([{"d":"2026-11-13 22:00:00","o":"3032.000","h":"3032.000","l":"3031.000","c":"3032.000","v":"436","p":"1626089"},{"d":"2026-11-16 09:01:00","o":"3040.000","h":"3041.000","l":"3038.000","c":"3039.000","v":"512","p":"1627000"}]);"#;

    #[test]
    fn sina_symbol_builds_continuous_and_contract() {
        let c: InstrumentId = "rb".parse().unwrap();
        assert_eq!(sina_symbol(&c), "RB0");
        let n: InstrumentId = "rb2601".parse().unwrap();
        assert_eq!(sina_symbol(&n), "RB2601");
        let czce: InstrumentId = "TA601".parse().unwrap();
        // 郑商所本地 3 位年月在请求新浪时补成 4 位。
        assert_eq!(sina_symbol(&czce), "TA2601");
    }

    #[test]
    fn sina_daily_parse_and_bar_values() {
        let id: InstrumentId = "rb2601".parse().unwrap();
        let bars = parse_sina_daily(SINA_DAILY, &id, tick()).unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].open.ticks(), 3340);
        assert_eq!(bars[0].close.ticks(), 3369);
        assert_eq!(bars[0].volume, 546);
        assert_eq!(bars[0].open_interest, 361);
        assert_eq!(bars[1].trading_day.to_string(), "2025-01-17");
    }

    #[test]
    fn sina_minute_night_belongs_to_next_trading_day() {
        let id: InstrumentId = "rb2601".parse().unwrap();
        let cal = TradingCalendar::default();
        let bars = parse_sina_minute(SINA_MINUTE, &id, tick(), &cal).unwrap();
        assert_eq!(bars.len(), 2);
        // 周四夜盘 21:00（2026-11-13 是周五？验证归属逻辑本身）→ 下一个交易日
        assert_eq!(bars[0].trading_day.to_string(), "2026-11-16");
        assert_eq!(bars[1].dt.to_string(), "2026-11-16 09:01:00");
        assert_eq!(bars[1].trading_day.to_string(), "2026-11-16");
    }

    const EM_KLINE: &str = r#"{"rc":0,"rt":6,"svr":1,"lt":1,"full":1,"data":{"code":"rb2601","market":113,"count":3,"klines":["2026-11-16 09:00,3757.0,3758.0,3760.0,3756.0,120","2026-11-16 09:01,3758.0,3759.0,3761.0,3757.0,80","2026-11-16 21:00,3770.0,3771.0,3772.0,3769.0,66"]}}"#;

    #[test]
    fn eastmoney_minute_parse_maps_open_close_high_low() {
        let id: InstrumentId = "rb2601".parse().unwrap();
        let cal = TradingCalendar::default();
        let bars = parse_eastmoney_minute(EM_KLINE, &id, tick(), &cal, None, None).unwrap();
        assert_eq!(bars.len(), 3);
        // f52 开、f53 收、f54 高、f55 低
        assert_eq!(bars[0].open.ticks(), 3757);
        assert_eq!(bars[0].close.ticks(), 3758);
        assert_eq!(bars[0].high.ticks(), 3760);
        assert_eq!(bars[0].low.ticks(), 3756);
        assert_eq!(bars[0].volume, 120);
        // 夜盘 21:00 → 次日交易日
        assert_eq!(bars[2].trading_day.to_string(), "2026-11-17");
    }

    #[test]
    fn eastmoney_minute_filters_by_date_range() {
        let id: InstrumentId = "rb2601".parse().unwrap();
        let cal = TradingCalendar::default();
        let start = NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        let bars = parse_eastmoney_minute(EM_KLINE, &id, tick(), &cal, Some(start), None).unwrap();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].dt.hour(), 21);
    }

    #[test]
    fn eastmoney_contracts_parse_object_diff() {
        let json = r#"{"rc":0,"data":{"total":3,"diff":{"0":{"f12":"ad2612","f14":"铸造铝2612"},"1":{"f12":"rb2601","f14":"螺纹钢2601"},"2":{"f12":"rb2605","f14":"螺纹钢2605"}}}}"#;
        let rows = parse_eastmoney_contracts(json, "SHFE").unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].code, "ad2612");
        assert_eq!(rows[0].name, "铸造铝2612");
        assert_eq!(rows[1].exchange, "SHFE");
    }

    #[test]
    fn eastmoney_secid_builds_contract_and_continuous() {
        let n: InstrumentId = "rb2601".parse().unwrap();
        assert_eq!(eastmoney_secid(&n).unwrap(), "113.rb2601");
        let c: InstrumentId = "rb".parse().unwrap();
        assert_eq!(eastmoney_secid(&c).unwrap(), "113.rbm");
    }

    #[test]
    fn eastmoney_market_codes_cover_all_exchanges() {
        for ex in ["SHFE", "DCE", "CZCE", "CFFEX", "INE", "GFEX"] {
            assert!(eastmoney_market(ex).is_some(), "{ex} 缺少市场编码");
        }
        assert!(eastmoney_market("UNKNOWN").is_none());
    }

    #[test]
    fn sina_error_jsonp_becomes_clear_error() {
        let err = r#"/*<script>location.href='//sina.com';</script>*/
var _q=({"__ERROR":3,"__ERRORMSG":"Service not found"});"#;
        let e = parse_jsonp(err, "新浪").unwrap_err();
        assert!(e.to_string().contains("Service not found"));
    }
}
