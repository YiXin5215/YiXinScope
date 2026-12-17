//! P2-7：把全部 wire 类型导出为 `ui/src/types/<Name>.ts`（ts-rs 生成）。
//!
//! 运行方式（MSVC 工具链由 rust-toolchain.toml 保证）：
//! `cargo test --manifest-path src-tauri/Cargo.toml export_bindings`
//!
//! 新增/删除 wire 类型时同步本清单与 `ui/src/types/index.ts` barrel。

#[cfg(test)]
mod tests {
    use ts_rs::{Config, TS};

    /// 62 个 wire 类型，按 crate 分组；每个类型调用 `export()` 生成同名 .ts。
    macro_rules! export_all {
        ($cfg:expr; $($ty:ty),+ $(,)?) => {
            $(
                <$ty>::export(&$cfg).unwrap_or_else(|e| {
                    panic!("导出 {} 失败: {e}", stringify!($ty))
                });
            )+
        };
    }

    #[test]
    fn export_bindings() {
        let cfg = Config::new()
            .with_large_int("number") // i64/u64 → number（Money 单位为分）
            .with_out_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../ui/src/types"));

        // yixin-core（16）
        export_all! { cfg;
            yixin_core::Money,
            yixin_core::Price,
            yixin_core::CommissionRate,
            yixin_core::OptionType,
            yixin_core::OptionSpec,
            yixin_core::InstrumentSpec,
            yixin_core::Side,
            yixin_core::Direction,
            yixin_core::Offset,
            yixin_core::OrderType,
            yixin_core::OrderStatus,
            yixin_core::OrderRequest,
            yixin_core::Order,
            yixin_core::Trade,
            yixin_core::Account,
            yixin_core::Position,
            yixin_core::HealthLevel,
            yixin_core::HealthCheck,
            yixin_core::SystemHealth,
            yixin_core::RuntimeMetrics,
            yixin_core::DepthLevel,
            yixin_core::Tick,
            yixin_core::AccountId,
            yixin_core::GlobalOrderId,
            yixin_core::AllocationPolicy,
            yixin_core::AccountWeight,
            yixin_core::AccountQty,
            yixin_core::GroupOrderRequest,
        }

        // yixin-scope-risk（5）
        export_all! { cfg;
            yixin_scope_risk::limits::RiskLimits,
            yixin_scope_risk::monitor::AlertLevel,
            yixin_scope_risk::monitor::AlertCode,
            yixin_scope_risk::monitor::RiskAlert,
            yixin_scope_risk::monitor::MonitorLimits,
            yixin_scope_risk::monitor::GroupBudget,
            yixin_scope_risk::stats::RiskStats,
            yixin_scope_risk::stats::InstrumentStats,
            yixin_scope_risk::PortfolioVar,
        }

        // yixin-data（4）
        export_all! { cfg;
            yixin_data::store::Gap,
            yixin_data::quality::Severity,
            yixin_data::quality::QualityIssue,
            yixin_data::quality::QualityReport,
        }

        // yixin-scope-engine（15）
        export_all! { cfg;
            yixin_scope_engine::EquityPoint,
            yixin_scope_engine::DailyEquity,
            yixin_scope_engine::LogEntry,
            yixin_scope_engine::RiskRejectRecord,
            yixin_scope_engine::BacktestResult,
            yixin_scope_engine::Metrics,
            yixin_scope_engine::MonthlyReturn,
            yixin_scope_engine::InstrumentAttribution,
            yixin_scope_engine::live::EquitySample,
            yixin_scope_engine::ProductContribution,
            yixin_scope_engine::CostBreakdown,
            yixin_scope_engine::PositionStopView,
            yixin_scope_engine::LiveSnapshot,
            yixin_scope_engine::PortfolioGreeks,
            yixin_scope_engine::StrategyInstanceView,
            yixin_scope_engine::CancelScope,
            yixin_scope_engine::BatchCancelReport,
            yixin_scope_engine::StopLevels,
            yixin_scope_engine::StopRules,
            yixin_scope_engine::OptResult,
            yixin_scope_engine::ParamGrid,
            yixin_scope_engine::AxisSensitivity,
            yixin_scope_engine::SensitivityPoint,
            yixin_scope_engine::AlgoKind,
            yixin_scope_engine::AlgoRequest,
            yixin_scope_engine::AlgoView,
            yixin_scope_engine::AlgoStatus,
            yixin_scope_engine::BootstrapCI,
            yixin_scope_engine::MonteCarloConfig,
            yixin_scope_engine::MonteCarloStats,
        }

        // yixin-scope-app（21）
        export_all! { cfg;
            yixin_scope_app::BacktestRequest,
            yixin_scope_app::SessionRequest,
            yixin_scope_app::StrategyRef,
            yixin_scope_app::StrategyInstanceSpec,
            yixin_scope_app::ScriptParamSpec,
            yixin_scope_app::OptimizeRequest,
            yixin_scope_app::OptimizeResponse,
            yixin_scope_app::DataResponse,
            yixin_scope_app::SinaUpdate,
            yixin_scope_app::ContractRow,
            yixin_scope_app::DatasetDetail,
            yixin_scope_app::DatasetQualitySummary,
            yixin_scope_app::StoreQualityReport,
            yixin_scope_app::DatasetReadiness,
            yixin_scope_app::TickDayInfo,
            yixin_scope_app::DeleteReport,
            yixin_scope_app::ClearReport,
            yixin_scope_app::ExportReport,
            yixin_scope_app::StrategyInfo,
            yixin_scope_app::AppConfig,
            yixin_scope_app::AccountConfig,
            // 交易节点：AppConfig.nodes 引用了它，必须一并导出
            yixin_scope_app::NodeConfig,
            yixin_scope_app::MultiAccountConfig,
            yixin_scope_app::GlobalRiskConfig,
            yixin_scope_app::RiskOverride,
            yixin_scope_app::NotifyConfig,
            yixin_scope_app::GroupOrderState,
            yixin_scope_app::RejectSource,
            yixin_scope_app::RejectedAccount,
            yixin_scope_app::GroupChildOrder,
            yixin_scope_app::GroupProgress,
            yixin_scope_app::GroupResult,
        }

        // yixin-scope-mod-strategy-trading（9）
        export_all! { cfg;
            yixin_scope_mod_strategy_trading::StoredPositionSnapshot,
            yixin_scope_mod_strategy_trading::DiffKind,
            yixin_scope_mod_strategy_trading::PositionDiff,
            yixin_scope_mod_strategy_trading::OrderDiff,
            yixin_scope_mod_strategy_trading::ReconcileReport,
            yixin_scope_mod_strategy_trading::OrderEvent,
            yixin_scope_mod_strategy_trading::JournalArchive,
            yixin_scope_mod_strategy_trading::ComplianceKind,
            yixin_scope_mod_strategy_trading::ComplianceEntry,
        }

        // yixin-scope-mod-multi-account（15）：会话视图、行情分组诊断与群组/聚合/全局风控视图
        export_all! { cfg;
            yixin_scope_mod_multi_account::TradingSnapshot,
            yixin_scope_mod_multi_account::TradingPoll,
            yixin_scope_mod_multi_account::AccountSessionState,
            yixin_scope_mod_multi_account::SessionSummary,
            yixin_scope_mod_multi_account::MdGroupInfo,
            yixin_scope_mod_multi_account::StopReport,
            yixin_scope_mod_multi_account::GroupCancelReport,
            yixin_scope_mod_multi_account::AggregateSnapshot,
            yixin_scope_mod_multi_account::AccountAggregate,
            yixin_scope_mod_multi_account::GlobalRiskLimits,
            yixin_scope_mod_multi_account::GlobalExposure,
            yixin_scope_mod_multi_account::GlobalRiskTrip,
            yixin_scope_mod_multi_account::GroupBudgetUsage,
            yixin_scope_mod_multi_account::GlobalRiskStatus,
            yixin_scope_mod_multi_account::GlobalFlattenReport,
        }

        // gateway-ctp（3）
        export_all! { cfg;
            yixin_scope_gateway_ctp::GatewaySessionState,
            yixin_scope_gateway_ctp::ConnEvent,
            yixin_scope_gateway_ctp::GatewayHealth,
            yixin_scope_gateway_ctp::TdSnapshot,
        }

        // src-tauri（15，commands 子模块私有但条目在 commands 根 re-export）
        export_all! { cfg;
            crate::commands::AppInfo,
            crate::commands::OptionGreeks,
            crate::commands::ProductView,
            crate::commands::MarketBar,
            crate::commands::MarketView,
            crate::commands::MarketQuote,
            crate::commands::MdTick,
            crate::commands::PriceLevel,
            crate::commands::MdBar,
            crate::commands::MdStatus,
            crate::commands::AccountInfo,
            crate::commands::CloseReport,
            crate::commands::ManualOrder,
            crate::commands::DataChanged,
            // 群组下单入参（前端群组面板构造请求）
            crate::commands::GroupOrderInput,
            // M1 策略模板批量应用（同参数套用到多账户）
            crate::commands::TemplateApplyInput,
            crate::commands::TemplateApplyReport,
            crate::commands::TemplateApplied,
            // 多账户会话事件（前端账户面板消费）
            crate::sink::SessionSnapshotEvent,
            crate::sink::SessionErrorEvent,
            crate::sink::SessionStateEvent,
            crate::sink::SessionStoppedEvent,
        }
    }
}
