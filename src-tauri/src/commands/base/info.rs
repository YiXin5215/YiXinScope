//! 基础信息：应用元数据、合约规格与期权定价。

use chrono::NaiveDate;
use serde::Serialize;
use tauri::State;
use yixin_core::RuntimeMetrics;
use yixin_core::{
    HealthCheck, HealthLevel, InstrumentId, InstrumentSpec, OptionType, SystemHealth,
};

use crate::state::AppState;

#[derive(Serialize, ts_rs::TS)]
pub(crate) struct AppInfo {
    version: String,
    root: String,
    config_file: String,
    /// 是否以 `--features ctp` 编译。
    ctp: bool,
    instruments: usize,
    /// 当前可执行文件大小（MB）：报送《程序化功能测试过程记录报告》封面的「包大小」。
    package_size_mb: f64,
    /// App 类型（监管口径）：本系统直连投资者柜台，不做中继。
    app_type: String,
    /// 当前启用账户的 AppID / 经纪商代码 / 交易前置（报送封面用）。
    app_id: String,
    broker_id: String,
    td_front: String,
}

/// 可执行文件大小（MB）；读不到时返回 0。注意 debug 产物与 release 安装包大小不同。
fn package_size_mb() -> f64 {
    std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| meta.len() as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0)
}

#[tauri::command]
pub(crate) fn app_info(state: State<'_, AppState>) -> AppInfo {
    // 报送字段取当前启用的账户；没有启用账户时退到第一个。
    let config = state.config();
    let account = config
        .accounts
        .iter()
        .find(|a| a.enabled)
        .or_else(|| config.accounts.first());
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        root: state.paths.root().display().to_string(),
        config_file: state.paths.app_config_file().display().to_string(),
        ctp: cfg!(feature = "ctp"),
        instruments: state.specs().len(),
        package_size_mb: package_size_mb(),
        app_type: "直连投资者".to_string(),
        app_id: account.map(|a| a.app_id.clone()).unwrap_or_default(),
        broker_id: account.map(|a| a.broker_id.clone()).unwrap_or_default(),
        td_front: account.map(|a| a.td_front.clone()).unwrap_or_default(),
    }
}

/// 已装配的业务模块名：前端据此决定显示哪些页面（装/卸模块只改壳层装配）。
#[tauri::command]
pub(crate) fn list_modules(state: State<'_, AppState>) -> Vec<String> {
    state
        .registry
        .modules()
        .iter()
        .map(|name| name.to_string())
        .collect()
}

#[tauri::command]
pub(crate) fn list_instruments(state: State<'_, AppState>) -> Vec<InstrumentSpec> {
    state.specs().all()
}

/// 按合约代码精确取规格（期权在 UI 侧按需加载，避免一次性下发全部合约）。
#[tauri::command]
pub(crate) fn instrument_spec(
    state: State<'_, AppState>,
    instrument: String,
) -> Option<InstrumentSpec> {
    let id: InstrumentId = instrument.trim().parse().ok()?;
    state.specs().get(&id).cloned()
}

#[derive(Serialize, ts_rs::TS)]
pub(crate) struct OptionGreeks {
    instrument: String,
    option_type: OptionType,
    strike_price: f64,
    underlying: String,
    expiry_date: Option<String>,
    years_to_expiry: f64,
    forward: f64,
    volatility: f64,
    price: f64,
    delta: f64,
    gamma: f64,
    vega: f64,
    theta: f64,
    rho: f64,
}

/// 期权定价与希腊值：给定波动率直接计算；只给市场价则先反解隐含波动率。
#[tauri::command]
pub(crate) fn option_greeks(
    state: State<'_, AppState>,
    instrument: String,
    forward: f64,
    volatility: Option<f64>,
    risk_free_rate: Option<f64>,
    market_price: Option<f64>,
    as_of: Option<String>,
) -> Result<OptionGreeks, String> {
    let id: InstrumentId = instrument
        .trim()
        .parse()
        .map_err(|e| format!("合约代码非法: {e}"))?;
    let specs = state.specs();
    let spec = specs.get(&id).ok_or_else(|| format!("缺少合约规格 {id}"))?;
    let opt = spec
        .option
        .as_ref()
        .ok_or_else(|| format!("{id} 不是期权合约"))?;
    let expiry = opt.expiry_date.ok_or("合约缺少到期日")?;
    let today = match as_of.as_deref() {
        Some(s) if !s.trim().is_empty() => {
            NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").map_err(|e| format!("日期非法: {e}"))?
        }
        _ => chrono::Local::now().date_naive(),
    };
    let t = yixin_core::years_to_expiry(expiry, today);
    let r = risk_free_rate.unwrap_or(0.02);
    let sigma = match volatility {
        Some(v) if v > 0.0 => v,
        _ => {
            let price = market_price.ok_or("需要 volatility 或 market_price 之一")?;
            yixin_core::implied_volatility(price, forward, opt.strike_price, t, r, opt.option_type)
                .ok_or("无法由市场价反解隐含波动率")?
        }
    };
    let g = yixin_core::black76_greeks(forward, opt.strike_price, t, r, sigma, opt.option_type)
        .ok_or("定价参数非法")?;
    Ok(OptionGreeks {
        instrument: id.to_string(),
        option_type: opt.option_type,
        strike_price: opt.strike_price,
        underlying: opt.underlying.to_string(),
        expiry_date: opt.expiry_date.map(|d| d.to_string()),
        years_to_expiry: t,
        forward,
        volatility: sigma,
        price: g.price,
        delta: g.delta,
        gamma: g.gamma,
        vega: g.vega,
        theta: g.theta,
        rho: g.rho,
    })
}

fn fmt_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// 数据目录所在卷的可用字节数（Windows 直接调 kernel32，不引入依赖）。
#[cfg(windows)]
#[allow(unsafe_code)]
fn disk_free_bytes(path: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_available: *mut u64,
            total_bytes: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: 宽字符路径以 NUL 结尾，三个输出指针均指向栈上有效 u64。
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
fn disk_free_bytes(_path: &std::path::Path) -> Option<u64> {
    None
}

/// 系统自检：配置、日历、数据目录、磁盘、CTP 构建、网关与行情新鲜度逐项检查。
#[tauri::command]
pub(crate) fn system_health(state: State<'_, AppState>) -> SystemHealth {
    let mut checks = Vec::new();

    // 配置文件可解析
    let config_path = state.paths.app_config_file();
    checks.push(if !config_path.is_file() {
        HealthCheck {
            name: "配置文件".into(),
            level: HealthLevel::Warn,
            detail: format!("{} 不存在，使用默认配置", config_path.display()),
        }
    } else {
        match yixin_scope_app::AppConfig::load(&config_path) {
            Ok(_) => HealthCheck {
                name: "配置文件".into(),
                level: HealthLevel::Ok,
                detail: config_path.display().to_string(),
            },
            Err(e) => HealthCheck {
                name: "配置文件".into(),
                level: HealthLevel::Error,
                detail: format!("解析失败：{e}"),
            },
        }
    });

    // 交易日历
    checks.push(HealthCheck {
        name: "交易日历".into(),
        level: HealthLevel::Ok,
        detail: format!("已加载 {} 个节假日", state.calendar().holidays.len()),
    });

    // 数据目录可写（建临时文件再删除）
    let data_root = state.hub.data_root();
    let bars_dir = data_root.join("bars");
    let writable = std::fs::create_dir_all(&bars_dir).and_then(|_| {
        let probe = bars_dir.join(".health_probe");
        std::fs::write(&probe, b"ok")?;
        std::fs::remove_file(&probe)
    });
    checks.push(match writable {
        Ok(()) => HealthCheck {
            name: "数据目录可写".into(),
            level: HealthLevel::Ok,
            detail: bars_dir.display().to_string(),
        },
        Err(e) => HealthCheck {
            name: "数据目录可写".into(),
            level: HealthLevel::Error,
            detail: format!(
                "{} 不可写：{e}；请检查目录权限或改用可写的数据目录",
                bars_dir.display()
            ),
        },
    });

    // 磁盘剩余
    checks.push(match disk_free_bytes(&data_root) {
        Some(free) if free < 1024 * 1024 * 1024 => HealthCheck {
            name: "磁盘剩余".into(),
            level: HealthLevel::Error,
            detail: format!("仅剩 {}，不足以存放更多行情", fmt_bytes(free)),
        },
        Some(free) if free < 5 * 1024 * 1024 * 1024 => HealthCheck {
            name: "磁盘剩余".into(),
            level: HealthLevel::Warn,
            detail: format!("仅剩 {}，建议清理历史数据", fmt_bytes(free)),
        },
        Some(free) => HealthCheck {
            name: "磁盘剩余".into(),
            level: HealthLevel::Ok,
            detail: fmt_bytes(free),
        },
        None => HealthCheck {
            name: "磁盘剩余".into(),
            level: HealthLevel::Warn,
            detail: "无法读取磁盘剩余空间".into(),
        },
    });

    // CTP 构建
    checks.push(if cfg!(feature = "ctp") {
        HealthCheck {
            name: "CTP 构建".into(),
            level: HealthLevel::Ok,
            detail: "已启用 ctp feature".into(),
        }
    } else {
        HealthCheck {
            name: "CTP 构建".into(),
            level: HealthLevel::Warn,
            detail: "未启用 ctp feature，仅可模拟盘".into(),
        }
    });

    // 行情网关
    let md_running = state.md.lock().map(|g| g.is_some()).unwrap_or(false);
    checks.push(HealthCheck {
        name: "行情网关".into(),
        level: if md_running {
            HealthLevel::Ok
        } else {
            HealthLevel::Warn
        },
        detail: if md_running {
            "CTP 行情推送中".into()
        } else {
            "未启动行情订阅".into()
        },
    });

    // 交易网关
    let trading = state
        .trading
        .lock()
        .map(|guard| guard.as_ref().map(|s| s.mode().as_str().to_string()))
        .unwrap_or(None);
    checks.push(match trading {
        Some(mode) => HealthCheck {
            name: "交易网关".into(),
            level: HealthLevel::Ok,
            detail: format!("{mode} 会话运行中"),
        },
        None => HealthCheck {
            name: "交易网关".into(),
            level: HealthLevel::Warn,
            detail: "未启动交易会话".into(),
        },
    });

    // 最新 tick 距今秒数
    let age = state
        .last_tick_at
        .lock()
        .ok()
        .and_then(|guard| *guard)
        .map(|ts| (chrono::Local::now().naive_local() - ts).num_seconds());
    checks.push(match age {
        Some(secs) if (0..=60).contains(&secs) => HealthCheck {
            name: "行情新鲜度".into(),
            level: HealthLevel::Ok,
            detail: format!("最新 tick 距今 {secs} 秒"),
        },
        Some(secs) => HealthCheck {
            name: "行情新鲜度".into(),
            level: HealthLevel::Warn,
            detail: format!("最新 tick 距今 {secs} 秒，行情可能断流"),
        },
        None => HealthCheck {
            name: "行情新鲜度".into(),
            level: if md_running {
                HealthLevel::Warn
            } else {
                HealthLevel::Ok
            },
            detail: "尚未收到行情 tick".into(),
        },
    });

    SystemHealth::from_checks(checks)
}

/// 运行指标快照：引擎事件、行情 tick、处理积压、写盘耗时与风控拒绝计数。
#[tauri::command]
pub(crate) fn runtime_metrics(state: State<'_, AppState>) -> RuntimeMetrics {
    state.counters.snapshot()
}
