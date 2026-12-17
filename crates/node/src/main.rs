//! `yixin-scope-node`：一台机器一个进程，独占一条公网出口。
//!
//! 只做柜台代理——登录、报单、撤单、回报转发、行情订阅；策略、风控、
//! 账本留在主控。这样多机部署时每台机器有自己的出口 IP，柜台与监管看到的是
//! 多个独立终端，而不是「同一台机器上开了十几个账户」。
//!
//! 用法：
//!
//! ```text
//! yixin-scope-node --node-id n1            # 用自动发现的数据根
//! yixin-scope-node --node-id n1 --root D:\YiXinScope
//! yixin-scope-node certs --root D:\YiXinScope --san 203.0.113.7   # 生成控制通道证书
//! ```

mod account;
mod md;
mod push;
mod server;

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use yixin_scope_app::AppPaths;
use yixin_scope_app::config::AppConfig;
use yixin_scope_app::load_calendar;
use yixin_core::SpecSource;
use yixin_data::InstrumentSpecs;

use crate::server::NodeServer;

#[derive(Parser, Debug)]
#[command(name = "yixin-scope-node", about = "易信交易节点：在本机代理柜台连接")]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// 数据根目录（含 `config/`、`data/`、`flow/`）；省略时自动发现。
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    /// 本节点标识，必须与 `config/app.toml` 里 `[[nodes]]` 的 id 一致。
    #[arg(long)]
    node_id: Option<String>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// 生成控制通道的自签证书（CA + 节点证书 + 主控证书）。
    Certs {
        /// 额外写进节点证书 SAN 的名字或 IP（可重复）；回环与 `yixin-scope-node` 默认已有。
        #[arg(long = "san")]
        sans: Vec<String>,
    },
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    init_tracing();
    let paths = match &args.root {
        Some(root) => AppPaths::new(root.clone()),
        None => AppPaths::discover(),
    };
    if let Some(Command::Certs { sans }) = args.command {
        return gen_certs(&paths, &sans);
    }
    paths
        .ensure_dirs()
        .map_err(|e| anyhow::anyhow!("无法创建数据目录 {}：{e}", paths.root().display()))?;
    let config = AppConfig::load_or_default(paths.app_config_file())?;
    let node_id = args
        .node_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow::anyhow!("未指定 --node-id"))?;
    let node = config.node(node_id).ok_or_else(|| {
        let known: Vec<&str> = config.nodes.iter().map(|n| n.id.as_str()).collect();
        anyhow::anyhow!(
            "配置里没有 id 为「{}」的节点（已有：{}）",
            node_id,
            if known.is_empty() {
                "无".to_string()
            } else {
                known.join(", ")
            }
        )
    })?;
    if !node.enabled {
        anyhow::bail!("节点「{}」在配置里未启用", node.id);
    }
    let specs = InstrumentSpecs::load_or_builtin(paths.config_file("instruments.toml"))?;
    let specs: Arc<dyn SpecSource> = Arc::new(specs);
    let calendar = load_calendar(paths.calendar_file())?;
    tracing::info!(
        node = %node.id,
        root = %paths.root().display(),
        "启动交易节点"
    );
    NodeServer::new(node, &config, &paths, specs, calendar)?.run()
}

/// 生成控制通道证书。
///
/// 已有证书时拒绝覆盖：换一套证书意味着所有节点与主控都要同时换，
/// 顺手覆盖只会让在跑的连接在下一次重连时集体握手失败。
fn gen_certs(paths: &AppPaths, sans: &[String]) -> anyhow::Result<()> {
    let dir = paths.tls_dir();
    let ca = dir.join(yixin_scope_tls::CA_PEM);
    if ca.exists() {
        anyhow::bail!(
            "{} 已存在；要换一套证书请先手动删除该目录（所有节点与主控需同步更换）",
            ca.display()
        );
    }
    yixin_scope_tls::generate(&dir, sans)?;
    println!("证书目录：{}", dir.display());
    for name in [
        yixin_scope_tls::CA_PEM,
        yixin_scope_tls::SERVER_PEM,
        yixin_scope_tls::SERVER_KEY_PEM,
        yixin_scope_tls::CLIENT_PEM,
        yixin_scope_tls::CLIENT_KEY_PEM,
    ] {
        println!("  {name}");
    }
    println!("把整个目录复制到每台节点与主控，并在 [[nodes]] 里设置 tls = true。");
    Ok(())
}

/// 日志走 stderr：节点通常由服务管理器托管，stdout 留给可能的管道消费。
fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("yixin_scope_node=info,yixin_scope_gateway_ctp=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
