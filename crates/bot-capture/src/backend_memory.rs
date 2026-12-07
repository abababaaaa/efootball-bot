//! 记住本机上一次验证可用的捕获后端（`data/capture-backend.json`，原子写）。
//!
//! 照 `src/EfootballBot/Core/Capture/CaptureBackendMemory.cs` 逐条移植。
//!
//! ## 为什么需要这个文件
//!
//! 正式版原文：「虚拟显示器/无头显卡/远程会话机器上，硬件 WGC 会话建立后永远无帧，
//! 旧流程每次启动都要把『重建×6 → WARP×2 → 熔断』的探测链完整撞一遍（实测约 64s）
//! 才轮到 GDI。熔断判定结果落盘后，下次启动直接用已验证的后端，启动耗时从 1 分钟降到秒级。」
//!
//! ## 为什么判定会过期
//!
//! 正式版原文（2026-11-19 反馈包 R6）：「降级判定一旦落盘就永久生效——显卡驱动修好、
//! 远程会话结束后，机器仍被一直锁在 GDI PrintWindow 上。而 GDI 在全屏 D3D 游戏里会
//! 成片返回陈旧帧，一旦画面停更，下游的『画面变没变』判断（输入活性、页面识别）
//! 全部失效且无从察觉。**记忆只该加速启动，不该永久钉死后端。**」
//!
//! 所以 GDI 判定有 7 天有效期 + 最多复用 20 次，任一触发就强制重探。
//! WGC / WARP 是「已验证能出帧」的后端，不需要衰减。
//!
//! ## 为什么不用 serde
//!
//! 这个文件只有四个字段，为它拉一个 JSON 依赖不值当；而且手写解析能把「文件被手改成
//! 半截」这类情况当**损坏**处理（返回 None 走完整探测链），而不是抛一个要到上层去兜的错。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 捕获后端种类（与 `Capturer` 的变体一一对应，`Warp` 是 WGC 的软渲染模式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackendKind {
    /// 硬件设备 WGC（大多数机器的最优解）。
    Wgc,
    /// WARP 软渲染设备 WGC（虚拟显示器/远程会话兼容模式）。
    Warp,
    /// GDI PrintWindow 兜底（无 D3D 依赖）。
    Gdi,
}

impl CaptureBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureBackendKind::Wgc => "wgc",
            CaptureBackendKind::Warp => "warp",
            CaptureBackendKind::Gdi => "gdi",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().trim_matches('"') {
            "wgc" => Some(CaptureBackendKind::Wgc),
            "warp" => Some(CaptureBackendKind::Warp),
            "gdi" => Some(CaptureBackendKind::Gdi),
            _ => None,
        }
    }
}

/// GDI 判定的有效期：超过这个时间就强制重新探测一次。
pub const REPROBE_AFTER_SECS: u64 = 7 * 24 * 3600;

/// 同一个 GDI 判定最多直接复用多少次（老机器不会永久跳过探测）。
pub const MAX_HITS: i32 = 20;

/// 落盘的一条判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: CaptureBackendKind,
    /// UNIX 秒。判定**第一次**成立的时刻（同一后端再次确认不刷新它）。
    pub at_secs: u64,
    pub reason: Option<String>,
    /// 这份判定被直接复用（消费）过多少次。
    pub hits: i32,
}

/// 这条判定是否该作废重探。只对 GDI 生效。
pub fn should_reprobe(entry: &Entry, now_secs: u64) -> bool {
    if entry.kind != CaptureBackendKind::Gdi {
        return false;
    }
    let expired = now_secs.saturating_sub(entry.at_secs) > REPROBE_AFTER_SECS;
    expired || entry.hits >= MAX_HITS
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 默认路径：`<data_dir>/capture-backend.json`。
#[allow(dead_code)]
pub fn default_path(data_dir: &Path) -> PathBuf {
    data_dir.join("capture-backend.json")
}

/// 读取上次判定。文件缺失/损坏/内容非法返回 None（走完整探测链）。
pub fn load(path: &Path) -> Option<Entry> {
    let text = std::fs::read_to_string(path).ok()?;
    // 结构完整性：正式版走 JsonSerializer，文件被写一半（断电/手改）会直接抛异常返回 null。
    // 手写解析必须自己把这一层补上 —— 不然 `{"kind":"gdi"` 这种截断文本也能"读出"一条
    // kind=gdi、at=0 的判定，机器会被永久锁在 GDI 上，正是这个文件存在的那个坑。
    if !json_looks_complete(&text) {
        return None;
    }
    let kind = CaptureBackendKind::parse(&json_string_field(&text, "kind")?)?;
    let at_secs = json_number_field(&text, "at")?.max(0) as u64;
    let reason = json_string_field(&text, "reason");
    let hits = json_number_field(&text, "hits").unwrap_or(0).max(0) as i32;
    Some(Entry {
        kind,
        at_secs,
        reason,
        hits,
    })
}

/// 粗校验：首尾配对的花括号 + 至少一个字段分隔的冒号。
///
/// 不做完整 JSON 解析 —— 这个文件只有四个扁平字段，而完整解析器要处理嵌套/转义边界。
/// 只要能把「截断」「不是 JSON」「空文件」挡在外面就够：这几种都会让机器停在错误的
/// 后端判定上，比走完整探测链（慢 1 分钟）代价大得多。
fn json_looks_complete(text: &str) -> bool {
    let t = text.trim();
    t.starts_with('{') && t.ends_with('}') && t.len() >= 8 && t.contains(':')
}

/// 写入判定（原子写：tmp + rename）。失败静默——记忆只是加速，不是正确性依赖。
///
/// **同一后端的再次确认不刷新判定时间与命中数**：抓帧服务每次出帧成功都会 Save 一次，
/// 若这里刷成「刚刚」，衰减（`REPROBE_AFTER_SECS` / `MAX_HITS`）就永远差一点点、永不触发。
/// 判定时间代表「这个后端是唯一可用结论」第一次成立的时刻，那才是该过期的东西。
pub fn save(path: &Path, kind: CaptureBackendKind, reason: &str, now_secs: u64) {
    let prev = load(path);
    let same = prev
        .as_ref()
        .map(|p| p.kind == kind)
        .unwrap_or(false);
    let (at, hits) = match (&prev, same) {
        (Some(p), true) => (p.at_secs, p.hits),
        _ => (now_secs, 0),
    };
    save_state(path, kind, reason, at, hits);
}

/// 消费一次记忆（仅 GDI 计数；写回失败静默）。
///
/// 不能借 `save` 把时间刷成「刚刚」——那样衰减永不触发，所以单独走 `save_state`。
pub fn note_hit(path: &Path, now_secs: u64) {
    let Some(entry) = load(path) else { return };
    if entry.kind != CaptureBackendKind::Gdi {
        return;
    }
    let reason = entry.reason.clone().unwrap_or_default();
    save_state(path, entry.kind, &reason, entry.at_secs, entry.hits + 1);
    let _ = now_secs;
}

fn save_state(
    path: &Path,
    kind: CaptureBackendKind,
    reason: &str,
    at_secs: u64,
    hits: i32,
) {
    let body = format!(
        "{{\"kind\":\"{}\",\"reason\":{},\"at\":{},\"hits\":{}}}",
        kind.as_str(),
        escape_json(reason),
        at_secs,
        hits
    );
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, body.as_bytes()).is_err() {
        return;
    }
    // 同卷 rename 才原子：游戏随时可能读这个文件，写一半的半截 JSON 会被当损坏。
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn escape_json(s: &str) -> String {
    if s.is_empty() {
        return "null".to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 从扁平 JSON 里取字符串字段（`"reason": null` 返回 None）。
fn json_string_field(text: &str, key: &str) -> Option<String> {
    let raw = json_raw_field(text, key)?;
    let raw = raw.trim();
    if raw == "null" {
        return None;
    }
    if !raw.starts_with('"') || !raw.ends_with('"') || raw.len() < 2 {
        return None;
    }
    let inner = &raw[1..raw.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Ok(code) = u32::from_str_radix(&hex, 16) {
                    if let Some(ch) = char::from_u32(code) {
                        out.push(ch);
                    }
                }
            }
            Some(other) => out.push(other),
            None => break,
        }
    }
    Some(out)
}

fn json_number_field(text: &str, key: &str) -> Option<i64> {
    let raw = json_raw_field(text, key)?;
    let raw = raw.trim();
    if raw == "null" {
        return None;
    }
    // 只吃整数字面量，小数/科学计数法一律当损坏。
    if !raw.chars().all(|c| c.is_ascii_digit() || c == '-') || raw.is_empty() {
        return None;
    }
    raw.parse().ok()
}

/// 取 `"key":` 到下一个逗号/右花括号之间的原文（够用于本文件的扁平结构）。
fn json_raw_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)?;
    let after = &text[pos + needle.len()..];
    let colon = after.find(':')?;
    let rest = &after[colon + 1..];
    let end = rest
        .find(|c| c == ',' || c == '}')
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_file(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("bot-capture-backend-{name}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn missing_file_means_no_memory() {
        let p = tmp_file("missing");
        assert!(load(&p).is_none());
    }

    #[test]
    fn save_then_load_round_trips_every_field() {
        let p = tmp_file("roundtrip");
        save(&p, CaptureBackendKind::Gdi, "WGC 熔断降级", 1_700_000_000);
        let e = load(&p).expect("刚写完必须读得回来");
        assert_eq!(e.kind, CaptureBackendKind::Gdi);
        assert_eq!(e.at_secs, 1_700_000_000);
        assert_eq!(e.reason.as_deref(), Some("WGC 熔断降级"));
        assert_eq!(e.hits, 0);
        let _ = std::fs::remove_file(&p);
    }

    /// 同一后端再次确认不能刷新判定时间 —— 否则衰减永不触发。
    #[test]
    fn saving_the_same_backend_keeps_the_original_timestamp() {
        let p = tmp_file("sticky");
        save(&p, CaptureBackendKind::Gdi, "第一次", 1_700_000_000);
        save(&p, CaptureBackendKind::Gdi, "第二次", 1_800_000_000);
        let e = load(&p).unwrap();
        assert_eq!(e.at_secs, 1_700_000_000, "判定时间必须保持第一次成立的时刻");
        assert_eq!(e.reason.as_deref(), Some("第二次"), "理由可以更新");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn switching_backend_resets_the_counter_and_timestamp() {
        let p = tmp_file("switch");
        save(&p, CaptureBackendKind::Gdi, "gdi", 1_700_000_000);
        note_hit(&p, 1_700_000_001);
        save(&p, CaptureBackendKind::Wgc, "wgc 又出帧了", 1_800_000_000);
        let e = load(&p).unwrap();
        assert_eq!(e.kind, CaptureBackendKind::Wgc);
        assert_eq!(e.hits, 0);
        assert_eq!(e.at_secs, 1_800_000_000);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn gdi_expires_after_seven_days_or_twenty_hits() {
        let base = Entry {
            kind: CaptureBackendKind::Gdi,
            at_secs: 1_700_000_000,
            reason: None,
            hits: 0,
        };
        assert!(!should_reprobe(&base, 1_700_000_000));
        assert!(!should_reprobe(&base, 1_700_000_000 + REPROBE_AFTER_SECS));
        assert!(should_reprobe(&base, 1_700_000_000 + REPROBE_AFTER_SECS + 1));

        let used = Entry { hits: MAX_HITS, ..base.clone() };
        assert!(should_reprobe(&used, 1_700_000_000), "复用满 20 次也要重探");
    }

    /// WGC / WARP 是已证实能出帧的后端，不衰减。
    #[test]
    fn wgc_and_warp_never_expire() {
        let e = Entry {
            kind: CaptureBackendKind::Warp,
            at_secs: 0,
            reason: None,
            hits: 0,
        };
        assert!(!should_reprobe(&e, 10 * 365 * 24 * 3600));
    }

    #[test]
    fn note_hit_only_counts_for_gdi() {
        let p = tmp_file("hits");
        save(&p, CaptureBackendKind::Warp, "warp", 1_700_000_000);
        note_hit(&p, 1_700_000_001);
        assert_eq!(load(&p).unwrap().hits, 0, "WGC/WARP 不该被计数");

        save(&p, CaptureBackendKind::Gdi, "gdi", 1_700_000_000);
        note_hit(&p, 1_700_000_001);
        note_hit(&p, 1_700_000_002);
        let e = load(&p).unwrap();
        assert_eq!(e.hits, 2);
        assert_eq!(e.at_secs, 1_700_000_000, "计数不能顺手刷新时间");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn corrupt_file_is_treated_as_no_memory() {
        let p = tmp_file("corrupt");
        std::fs::write(&p, "{\"kind\":\"gdi\"").unwrap();
        assert!(load(&p).is_none());
        std::fs::write(&p, "{\"kind\":\"nonsense\",\"at\":1}").unwrap();
        assert!(load(&p).is_none());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn reason_is_escaped_so_quotes_do_not_break_the_file() {
        let p = tmp_file("escape");
        save(&p, CaptureBackendKind::Gdi, "他说\"GDI 出帧正常\"\n换行", 1_700_000_000);
        let e = load(&p).expect("转义后仍要能读回来");
        assert_eq!(e.reason.as_deref(), Some("他说\"GDI 出帧正常\"\n换行"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn empty_reason_becomes_null() {
        let p = tmp_file("nullreason");
        save(&p, CaptureBackendKind::Gdi, "", 1_700_000_000);
        assert!(load(&p).unwrap().reason.is_none());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn kind_parsing_rejects_unknown_names() {
        assert_eq!(CaptureBackendKind::parse("gdi"), Some(CaptureBackendKind::Gdi));
        assert_eq!(CaptureBackendKind::parse("\"warp\""), Some(CaptureBackendKind::Warp));
        assert_eq!(CaptureBackendKind::parse("hidmaestro"), None);
    }
}
