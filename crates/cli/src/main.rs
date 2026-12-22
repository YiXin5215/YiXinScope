//! 命令行入口：无 UI 也能完成「数据 → 回测 → 优化 → 策略管理 → 回放」全链路。
//!
//! 共享子命令由 `yixin-cli` 提供；本文件保留二进制名、简介与多账户专属命令（`accounts` / `session`）。

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use yixin_cli::{Ctx, Product, SharedCommand};

#[derive(Debug, Parser)]
#[command(
    name = "yixin-scope",
    version,
    about = "YiXinScope · Rust 期货量化工具（数据/回测/优化/策略/回放）"
)]
struct Cli {
    /// 工作区根目录（含 config/data/strategies）。
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    #[command(flatten)]
    Shared(SharedCommand),
    /// 多账户配置概览（不带子命令等同 `status`）。
    Accounts {
        #[command(subcommand)]
        action: Option<AccountsCommand>,
    },
    /// 会话冒烟：解析账户启动参数并校验前置/凭据，不连接柜台。
    Session {
        #[command(subcommand)]
        action: SessionCommand,
    },
}
#[derive(Debug, Subcommand)]
enum AccountsCommand {
    /// 列出账户的启用状态、前置、录制选择与风控口径。
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// 校验指定账户能否启动会话（配置级冒烟，不连接柜台）。
    Connect {
        #[arg(long)]
        account: String,
        /// 驱动周期，仅回显（实盘会话由界面/配置决定）。
        #[arg(long, default_value = "1m")]
        period: String,
        #[arg(long)]
        json: bool,
    },
}
fn main() -> Result<()> {
    yixin_cli::init_tracing();
    let cli = Cli::parse();
    let ctx = Ctx::new(cli.root, Product::Scope)?;
    match cli.command {
        Command::Shared(cmd) => yixin_cli::run(&ctx, cmd),
        Command::Accounts { action } => cmd_accounts(&ctx, action),
        Command::Session { action } => match action {
            SessionCommand::Connect {
                account,
                period,
                json,
            } => cmd_session_connect(&ctx, &account, &period, json),
        },
    }
}
fn cmd_accounts(ctx: &Ctx, action: Option<AccountsCommand>) -> Result<()> {
    let json = matches!(action, Some(AccountsCommand::Status { json: true }));
    let cfg = &ctx.config;
    // 默认账户口径与壳层一致：显式配置优先，否则取第一个启用账户。
    let default_name = cfg.multi_account.default_account.clone().or_else(|| {
        cfg.accounts
            .iter()
            .find(|a| a.enabled)
            .map(|a| a.name.clone())
    });
    if json {
        let rows = cfg
            .accounts
            .iter()
            .map(|acc| {
                let risk = cfg.live_risk_for(Some(&acc.name));
                serde_json::json!({
                    "name": acc.name,
                    "enabled": acc.enabled,
                    "broker_id": acc.broker_id,
                    "user_id": acc.user_id,
                    "md_front": acc.md_front,
                    "td_front": acc.td_front,
                    "production_mode": acc.production_mode,
                    "record_market_data": acc.record_market_data,
                    "color": acc.color,
                    "risk_override": acc.risk.is_some(),
                    "max_daily_loss": risk.max_daily_loss,
                })
            })
            .collect::<Vec<_>>();
        return print_json(&serde_json::json!({
            "multi_account": {
                "enabled": cfg.multi_account.enabled,
                "default_account": default_name,
                "md_credential_account": cfg.multi_account.md_credential_account,
                "stale_quote_secs": cfg.multi_account.stale_quote_secs,
                "stale_action": cfg.multi_account.stale_action,
                "tick_queue": cfg.multi_account.tick_queue,
            },
            "accounts": rows,
        }));
    }
    if cfg.accounts.is_empty() {
        println!("未配置任何账户（config/app.toml 的 [[accounts]]）");
        return Ok(());
    }
    for acc in &cfg.accounts {
        println!(
            "{} {:<10} {:<4} 录制:{} {} 风控:{:<4} md={} td={}",
            if default_name.as_deref() == Some(acc.name.as_str()) {
                "*"
            } else {
                " "
            },
            acc.name,
            if acc.enabled { "启用" } else { "停用" },
            if acc.record_market_data { "开" } else { "关" },
            if acc.production_mode {
                "实盘"
            } else {
                "仿真"
            },
            if acc.risk.is_some() {
                "覆盖"
            } else {
                "继承"
            },
            or_dash(&acc.md_front),
            or_dash(&acc.td_front),
        );
    }
    println!(
        "\n多账户: {} | 默认账户: {} | 行情凭据: {}",
        if cfg.multi_account.enabled {
            "启用"
        } else {
            "关闭"
        },
        default_name.as_deref().unwrap_or("未设置"),
        cfg.multi_account
            .md_credential_account
            .as_deref()
            .unwrap_or("自动（组内首个）"),
    );
    println!(
        "断流判定: {}s → {} | 每账户行情队列: {}",
        cfg.multi_account.stale_quote_secs,
        match cfg.multi_account.stale_action() {
            yixin_scope_app::config::StaleAction::Alert => "仅告警",
            yixin_scope_app::config::StaleAction::BlockOpen => "禁止开仓",
            yixin_scope_app::config::StaleAction::Halt => "熔断会话",
        },
        cfg.multi_account.tick_queue,
    );
    Ok(())
}

/// 会话冒烟：校验账户是否具备启动条件（凭据/前置），不建立柜台连接。
fn cmd_session_connect(ctx: &Ctx, account: &str, period: &str, json: bool) -> Result<()> {
    let cfg = &ctx.config;
    let acc = cfg
        .accounts
        .iter()
        .find(|a| a.name == account)
        .with_context(|| {
            let mut names = cfg
                .accounts
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>();
            if names.is_empty() {
                format!("账户 {account} 不存在：配置里没有任何 [[accounts]]")
            } else {
                names.sort();
                format!("账户 {account} 不存在；已配置：{}", names.join(", "))
            }
        })?;
    let risk = cfg.live_risk_for(Some(account));
    let mut missing = Vec::new();
    if acc.broker_id.trim().is_empty() {
        missing.push("broker_id");
    }
    if acc.user_id.trim().is_empty() {
        missing.push("user_id");
    }
    if acc.effective_password().is_empty() {
        missing.push("password 或 password_env");
    }
    if acc.md_front.trim().is_empty() {
        missing.push("md_front");
    }
    if acc.td_front.trim().is_empty() {
        missing.push("td_front");
    }
    if json {
        print_json(&serde_json::json!({
            "account": acc.name,
            "enabled": acc.enabled,
            "period": period,
            "broker_id": acc.broker_id,
            "user_id": acc.user_id,
            "md_front": acc.md_front,
            "td_front": acc.td_front,
            "production_mode": acc.production_mode,
            "record_market_data": acc.record_market_data,
            "risk_override": acc.risk.is_some(),
            "max_daily_loss": risk.max_daily_loss,
            "missing": missing,
        }))?;
    } else {
        println!(
            "账户 {}（{}） 柜台 broker_id={} user_id={}",
            acc.name,
            if acc.enabled { "启用" } else { "禁用" },
            or_dash(&acc.broker_id),
            or_dash(&acc.user_id),
        );
        println!(
            "  前置: md={} td={} | 录制行情: {} | 实盘前置: {}",
            or_dash(&acc.md_front),
            or_dash(&acc.td_front),
            if acc.record_market_data { "开" } else { "关" },
            if acc.production_mode { "是" } else { "否" },
        );
        println!(
            "  风控: {}（单日亏损上限 {:.0} 元） | 驱动周期: {period}",
            if acc.risk.is_some() {
                "账户覆盖"
            } else {
                "继承全局"
            },
            risk.max_daily_loss,
        );
    }
    if !acc.enabled {
        bail!("账户 {account} 已禁用（accounts.enabled = false），不会参与行情分组与交易");
    }
    if !missing.is_empty() {
        bail!("账户 {account} 配置不完整，缺少：{}", missing.join("、"));
    }
    println!("冒烟通过：配置完整，可参与共享行情分组；本命令不建立柜台连接。");
    Ok(())
}

fn or_dash(value: &str) -> &str {
    if value.trim().is_empty() {
        "—"
    } else {
        value
    }
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
