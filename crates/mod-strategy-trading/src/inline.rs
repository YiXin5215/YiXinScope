//! 未保存脚本的临时编译：M5「一键回测 / 一键回放」共用。
//!
//! 编辑器里的内容不落盘：直接以源码构造脚本策略，标签统一加「未保存」后缀，
//! 回测报告与实例面板都能看出跑的不是磁盘版本。

use std::collections::HashMap;

use yixin_scope_app::dto::StrategyRef;
use yixin_scope_app::error::AppResult;
use yixin_core::ParamValue;
use yixin_strategy::{ScriptStrategy, Strategy};

/// 按请求里的策略来源用源码临时编译脚本策略。
///
/// 参数与回测同一口径（含文本参数），不做数字过滤；合约由请求里的 instrument 决定并强制注入，
/// 避免临时脚本沿用源码里的默认合约。语法/初始化错误原样返回，由前端按编译错误展示行列号。
pub fn compile(
    strategy: &StrategyRef,
    source: &str,
    instrument: &str,
    params: &HashMap<String, ParamValue>,
) -> AppResult<Box<dyn Strategy>> {
    let label = match strategy {
        StrategyRef::Script { name } => name.as_str(),
        _ => "临时脚本",
    };
    let mut effective = params.clone();
    // 合约为空时保留脚本自己的默认值，避免把空合约注入成下单标的。
    if !instrument.trim().is_empty() {
        effective.insert(
            "instrument".to_string(),
            ParamValue::Text(instrument.to_string()),
        );
    }
    Ok(Box::new(ScriptStrategy::new(
        format!("{label}（未保存）"),
        source,
        effective,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(name: &str) -> StrategyRef {
        StrategyRef::Script {
            name: name.to_string(),
        }
    }

    /// 标签带「未保存」后缀：回测报告与实例面板据此提示跑的不是磁盘版本。
    /// 文本参数与数字参数一起编译，不能被「数字过滤」丢掉。
    #[test]
    fn compile_marks_unsaved_and_accepts_typed_params() {
        let mut params = HashMap::new();
        params.insert("symbol".to_string(), ParamValue::Text("DCE.i".into()));
        params.insert("fast".to_string(), ParamValue::Number(8.0));
        let source = r#"let params = #{ symbol: "SHFE.rb", fast: 5 }; fn on_init(ctx) {}"#;
        let strategy = compile(&script("demo"), source, "SHFE.rb2601", &params).unwrap();
        assert_eq!(strategy.name(), "demo（未保存）");
    }

    /// 语法错误在编译期暴露（不进入回测循环），错误文本非空可展示给用户。
    #[test]
    fn compile_surfaces_syntax_error() {
        // `Box<dyn Strategy>` 不实现 Debug，这里手动解包。
        let e = match compile(
            &script("bad"),
            "fn on_bar(ctx) { let x = ; }",
            "SHFE.rb2601",
            &HashMap::new(),
        ) {
            Ok(_) => panic!("语法错误必须编译失败"),
            Err(e) => e,
        };
        assert!(!e.to_string().is_empty());
    }
}
