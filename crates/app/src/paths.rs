//! 工作区路径约定。所有读写都走这里，避免各处硬编码相对路径。

use std::path::{Path, PathBuf};

/// 应用数据根目录：`config/`、`data/`、`strategies/`、`runs/`、`logs/` 都在其下。
#[derive(Debug, Clone)]
pub struct AppPaths {
    root: PathBuf,
}

impl AppPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        AppPaths { root: root.into() }
    }

    /// 依次尝试：环境变量 `YIXIN_ROOT` → 当前目录及其上级（工作区根）
    /// → 可执行文件所在目录及其上级 → 当前目录。
    ///
    /// 注意：`tauri dev` 会把进程工作目录设为 `src-tauri/`，若只判断「当前目录含 `config/`」
    /// 就会在 `src-tauri/` 下另建一份空 `config/` 与 `data/`，表现为「原有数据丢失」。
    pub fn discover() -> Self {
        if let Ok(root) = std::env::var("YIXIN_ROOT") {
            return AppPaths::new(root);
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if let Some(root) = Self::find_workspace_root(&cwd) {
            return AppPaths::new(root);
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if let Some(root) = Self::find_workspace_root(dir) {
                    return AppPaths::new(root);
                }
                if dir.join("config").is_dir() {
                    return AppPaths::new(dir.to_path_buf());
                }
            }
        }
        if cwd.join("config").is_dir() {
            return AppPaths::new(cwd);
        }
        AppPaths::new(cwd)
    }

    /// GUI 根目录：与 [`Self::discover`] 的区别仅在安装形态——源码工作区仍用仓库根，
    /// 安装包首次启动时落到系统共享数据目录。
    pub fn discover_for_gui() -> Self {
        if let Ok(root) = std::env::var("YIXIN_ROOT") {
            return AppPaths::new(root);
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if let Some(root) = Self::find_workspace_root(&cwd) {
            return AppPaths::new(root);
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if let Some(root) = Self::find_workspace_root(dir) {
                    return AppPaths::new(root);
                }
                if dir.join("config").is_dir() {
                    return AppPaths::new(dir.to_path_buf());
                }
            }
        }
        if cwd.join("config").is_dir() {
            return AppPaths::new(cwd);
        }
        AppPaths::new(Self::shared_root())
    }

    /// 安装形态下的共享数据根：Windows 用 `%LOCALAPPDATA%`，其余平台用 XDG/HOME。
    fn shared_root() -> PathBuf {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
            return Self::brand_root(PathBuf::from(dir));
        }
        if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
            return Self::brand_root(PathBuf::from(dir));
        }
        if let Some(home) = std::env::var_os("HOME") {
            return Self::brand_root(PathBuf::from(home).join(".local").join("share"));
        }
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("yixinscope-data")
    }

    /// 品牌目录：默认 `YiXinScope`；若上游旧目录 `YiXinTrader` 已存在而新目录尚未创建，
    /// 则沿用旧目录，保证从上游升级的装机数据仍能读出（对应方案 §7.3「旧数据目录不动」）。
    fn brand_root(base: PathBuf) -> PathBuf {
        let current = base.join("YiXinScope");
        let legacy = base.join("YiXinTrader");
        if !current.exists() && legacy.is_dir() {
            legacy
        } else {
            current
        }
    }

    /// 工作区根判定：同时存在 `crates/` 与 `config/app.toml`，
    /// 避免把 `src-tauri/`（编译后也会生成 `config/`）误认成数据根。
    fn find_workspace_root(start: &Path) -> Option<PathBuf> {
        start
            .ancestors()
            .find(|dir| {
                dir.join("crates").is_dir() && dir.join("config").join("app.toml").is_file()
            })
            .map(Path::to_path_buf)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    /// 数据根目录（BarStore 内部会再拼 `bars/`）。
    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    pub fn bars_dir(&self) -> PathBuf {
        self.data_dir().join("bars")
    }

    pub fn ticks_dir(&self) -> PathBuf {
        self.data_dir().join("ticks")
    }

    /// 订单流水目录：`data/orders/`。
    pub fn orders_dir(&self) -> PathBuf {
        self.data_dir().join("orders")
    }

    /// 持仓快照目录：`data/positions/<账户>/`。
    pub fn positions_dir(&self) -> PathBuf {
        self.data_dir().join("positions")
    }

    /// CTP 流文件目录。
    pub fn flow_dir(&self) -> PathBuf {
        self.root.join("flow")
    }

    /// 控制通道证书目录：`config/tls/`。
    ///
    /// 与配置放在一起，备份配置时顺带把证书一起带走；证书是机器身份的
    /// 一部分，不该跟着数据目录被随手清掉。
    pub fn tls_dir(&self) -> PathBuf {
        self.config_dir().join("tls")
    }

    pub fn strategies_dir(&self) -> PathBuf {
        self.root.join("strategies")
    }

    pub fn runs_dir(&self) -> PathBuf {
        self.root.join("runs")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// 回测报告等导出产物。
    pub fn output_dir(&self) -> PathBuf {
        self.root.join("output")
    }

    /// 共享配置文件：合约、日历等。
    pub fn config_file(&self, name: &str) -> PathBuf {
        self.config_dir().join(name)
    }

    /// 账户配置：`config/app.toml`。
    pub fn app_config_file(&self) -> PathBuf {
        self.config_file("app.toml")
    }

    /// 交易日历文件（节假日 / 休市日列表）。
    pub fn calendar_file(&self) -> PathBuf {
        self.config_dir().join("trading_calendar.toml")
    }

    /// 策略文件：`name` 可带或不带 `.rhai`。
    pub fn strategy_file(&self, name: &str) -> PathBuf {
        if name.ends_with(".rhai") {
            self.strategies_dir().join(name)
        } else {
            self.strategies_dir().join(format!("{name}.rhai"))
        }
    }

    /// 策略版本目录：`versions/<name>/`，保存每次保存的源码快照。
    pub fn strategy_versions_dir(&self, name: &str) -> PathBuf {
        self.root.join("versions").join(name)
    }

    /// 确保可写目录存在。
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for dir in [
            self.config_dir(),
            self.bars_dir(),
            self.ticks_dir(),
            self.orders_dir(),
            self.positions_dir(),
            self.strategies_dir(),
            self.runs_dir(),
            self.logs_dir(),
            self.output_dir(),
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}
