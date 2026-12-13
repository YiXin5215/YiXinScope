//! CTP 流目录命名：账户名 → ASCII 安全且稳定的目录名。
//!
//! SDK 按本地代码页打开路径，中文账户名可能打不开流目录（表现为登录长时间
//! 无响应），因此目录名必须只含 ASCII。多账户下同一实现同时服务壳层
//! （`flow/td/<tag>`）与多账户会话（合规日志目录、行情流目录），避免两处
//! 各写一份导致目录错位。

/// 账户名对应的流目录名：ASCII 安全名 + 稳定哈希后缀。
///
/// 非 ASCII 字符会被压成 `_`（“宏源” → “__”），多个中文账户会落到同一个
/// 目录上，CTP 会把别的账户的流文件重放进当前会话（旧行情/旧回报）。
/// 因此追加账户名的哈希后缀，保证每个账户独占一份流目录。
pub fn flow_tag(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = if safe.is_empty() { "default" } else { &safe };
    format!("{safe}-{:08x}", name_hash(name))
}

/// 行情前置对应的流目录名：同一前置组共用一个目录，避免每个账户各建一份。
pub fn front_tag(fronts: &[String]) -> String {
    let first = fronts.first().map(String::as_str).unwrap_or("md");
    let safe: String = first
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let key = fronts.join(",");
    let safe = if safe.is_empty() { "md" } else { &safe };
    format!("{safe}-{:08x}", name_hash(&key))
}

/// FNV-1a：稳定、无依赖，同一账户名永远得到同一个后缀。
fn name_hash(name: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_tag_is_ascii_and_stable() {
        let a = flow_tag("宏源期货-1080");
        assert_eq!(a, flow_tag("宏源期货-1080"));
        assert!(a.is_ascii(), "流目录名必须是 ASCII：{a}");
        assert_ne!(a, flow_tag("宏源期货-1081"), "不同账户不能共用流目录");
        assert_eq!(flow_tag(""), "default-811c9dc5");
        assert!(flow_tag("sim-1").starts_with("sim-1-"));
    }

    #[test]
    fn front_tag_groups_by_front_list() {
        let a = vec!["tcp://1.2.3.4:10211".to_string()];
        let b = vec!["tcp://5.6.7.8:10211".to_string()];
        assert_eq!(front_tag(&a), front_tag(&a));
        assert_ne!(front_tag(&a), front_tag(&b));
        assert!(front_tag(&a).is_ascii());
    }
}
