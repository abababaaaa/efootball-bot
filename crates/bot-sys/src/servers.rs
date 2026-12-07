//! 内置 155 台 eFootball 服务器清单（与正式版 `efootball-servers.json` / ETK 同源）+
//! 地区中文化 + IP 归属查询 + 自定义目标持久化。

use std::path::Path;

/// 一条服务器测速目标。
#[derive(Debug, Clone)]
pub struct ServerEntry {
    pub label: String,
    pub ip: String,
    pub port: u16,
    /// 显示类型：「游戏服」/「更新服」/「候选服」/「自定义」
    pub kind: String,
    /// `true` = 走 ICMP Ping（游戏服 UDP 端口）；`false` = 走 TCP 建连（更新服/候选服）
    pub use_icmp: bool,
}

const RAW_SERVERS_JSON: &str = include_str!("../assets/efootball-servers.json");

fn country_zh(code: &str) -> &str {
    match code.to_ascii_uppercase().as_str() {
        "AE" => "阿联酋",
        "AR" => "阿根廷",
        "AU" => "澳大利亚",
        "BE" => "比利时",
        "BR" => "巴西",
        "CA" => "加拿大",
        "CH" => "瑞士",
        "CL" => "智利",
        "DE" => "德国",
        "ES" => "西班牙",
        "FI" => "芬兰",
        "FR" => "法国",
        "GB" => "英国",
        "GR" => "希腊",
        "HK" => "中国香港",
        "ID" => "印度尼西亚",
        "IL" => "以色列",
        "IN" => "印度",
        "IT" => "意大利",
        "JP" => "日本",
        "KR" => "韩国",
        "MX" => "墨西哥",
        "MY" => "马来西亚",
        "NG" => "尼日利亚",
        "NL" => "荷兰",
        "OM" => "阿曼",
        "PE" => "秘鲁",
        "PL" => "波兰",
        "QA" => "卡塔尔",
        "SA" => "沙特",
        "SG" => "新加坡",
        "TH" => "泰国",
        "TR" => "土耳其",
        "TW" => "中国台湾",
        "US" => "美国",
        "ZA" => "南非",
        "UPDATE" => "仅更新",
        _ => code,
    }
}

fn city_zh(city: &str) -> &str {
    match city {
        "Dubai" => "迪拜",
        "Buenos Aires" => "布宜诺斯艾利斯",
        "Melbourne" => "墨尔本",
        "Sydney" => "悉尼",
        "Brussels" => "布鲁塞尔",
        "Sao Paulo" => "圣保罗",
        "Montreal" => "蒙特利尔",
        "Toronto" => "多伦多",
        "Zurich" => "苏黎世",
        "Santiago" => "圣地亚哥",
        "Berlin" => "柏林",
        "Frankfurt am Main" => "法兰克福",
        "Hamburg" => "汉堡",
        "Madrid" => "马德里",
        "Helsinki" => "赫尔辛基",
        "Paris" => "巴黎",
        "London" => "伦敦",
        "Athens" => "雅典",
        "Hong Kong" => "香港",
        "Jakarta" => "雅加达",
        "Petah Tikva" => "佩塔提克瓦",
        "Tel Aviv" => "特拉维夫",
        "Delhi" => "德里",
        "Kolkata" => "加尔各答",
        "Mumbai" => "孟买",
        "Milan" => "米兰",
        "Torino" => "都灵",
        "Osaka" => "大阪",
        "Tokyo" => "东京",
        "Seoul" => "首尔",
        "Queretaro" => "克雷塔罗",
        "Kuala Lumpur" => "吉隆坡",
        "Lagos" => "拉各斯",
        "Amsterdam" => "阿姆斯特丹",
        "Muscat" => "马斯喀特",
        "Lima" => "利马",
        "Warsaw" => "华沙",
        "Doha" => "多哈",
        "Dammam" => "达曼",
        "Singapore" => "新加坡",
        "Bangkok" => "曼谷",
        "Istanbul" => "伊斯坦布尔",
        "Taipei" => "台北",
        "Ashburn" => "阿什本",
        "Columbus" => "哥伦布",
        "Council Bluffs" => "康瑟尔布拉夫斯",
        "Dallas" => "达拉斯",
        "Las Vegas" => "拉斯维加斯",
        "Los Angeles" => "洛杉矶",
        "Moncks Corner" => "蒙克斯科纳",
        "Salt Lake City" => "盐湖城",
        "The Dalles" => "达尔斯",
        "Johannesburg" => "约翰内斯堡",
        "Anycast" => "任意播",
        _ => city,
    }
}

fn localize_label(country: &str, region: &str) -> String {
    let c = country_zh(country.trim());
    let r = city_zh(region.trim());
    if r.is_empty() {
        c.to_string()
    } else if c.is_empty() {
        r.to_string()
    } else {
        format!("{c}·{r}")
    }
}

/// 加载全部内置 eFootball 服务器清单（155 台，按原顺序并全局缓存一次）。
pub fn seed_servers() -> &'static [ServerEntry] {
    static CACHE: std::sync::OnceLock<Vec<ServerEntry>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut out = Vec::new();
        let Ok(serde_json::Value::Array(arr)) = serde_json::from_str(RAW_SERVERS_JSON) else {
            return out;
        };
        let mut seen = std::collections::HashSet::new();
        for item in arr {
            let Some(ip) = item.get("ip").and_then(|v| v.as_str()).map(str::trim) else {
                continue;
            };
            if ip.is_empty() {
                continue;
            }
            let port = item
                .get("port")
                .and_then(|v| v.as_u64())
                .map(|p| p as u16)
                .filter(|&p| p > 0)
                .unwrap_or(443);
            if !seen.insert((ip.to_string(), port)) {
                continue;
            }
            let typ = item.get("type").and_then(|v| v.as_str()).unwrap_or("game");
            let country = item.get("country").and_then(|v| v.as_str()).unwrap_or("");
            let region = item.get("region").and_then(|v| v.as_str()).unwrap_or("");
            let method = item.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let kind = match typ {
                "update" => "更新服",
                "game-candidate" => "候选服",
                _ => "游戏服",
            };
            let is_tcp = method.to_ascii_lowercase().starts_with("tcp:")
                || port == 443
                || port == 80;
            let label = if typ == "update" {
                "CloudFront 更新".to_string()
            } else {
                let l = localize_label(country, region);
                if l.is_empty() {
                    ip.to_string()
                } else {
                    l
                }
            };
            out.push(ServerEntry {
                label,
                ip: ip.to_string(),
                port,
                kind: kind.to_string(),
                use_icmp: !is_tcp,
            });
        }
        out
    })
}

/// 按 IP 查内置归属地（先精确匹配，再按 `/24` 网段匹配，供游戏内监控显示对局区服）。
pub fn region_for_ip(ip: &str) -> Option<String> {
    let ip = ip.trim();
    if ip.is_empty() {
        return None;
    }
    let list = seed_servers();
    if let Some(hit) = list.iter().find(|s| s.ip == ip) {
        return Some(hit.label.clone());
    }
    // /24 前缀匹配
    let prefix = ip.rsplit_once('.').map(|(p, _)| p)?;
    list.iter()
        .find(|s| s.ip.rsplit_once('.').map(|(p, _)| p) == Some(prefix))
        .map(|s| format!("{}（同网段）", s.label))
}

/// 从 JSON 文件读取用户手工添加的自定义测速目标（`["1.2.3.4", "example.com"]`）。
pub fn load_custom_targets(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

/// 保存用户手工添加的自定义测速目标。
pub fn save_custom_targets(path: &Path, items: &[String]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(items) {
        let _ = std::fs::write(path, json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_full_155_servers() {
        let list = seed_servers();
        assert!(list.len() >= 150, "expected >=150 servers, got {}", list.len());
        assert_eq!(region_for_ip("35.221.126.142").as_deref(), Some("日本·东京"));
    }
}
