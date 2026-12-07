//! 通知推送 —— 把「挂机跑完 / 出异常」推到用户自己配的 Webhook。
//!
//! 对应 C# `Core/System/Notifier.cs`（164 行）的到达层。分两层：
//!
//! - **本模块（到达层）**：只管把一条消息送到 URL，支持三种形态。
//! - 事件分类 / 合并节流 / 每日配额在调用方（正式版是 `WeChatFeed`），
//!   那部分需要时钟与定时器，放在 host 层更好测。
//!
//! ## 三种投递形态（覆盖绝大多数「一个 URL 搞定」的服务）
//!
//! 1. URL 含 `{title}` / `{body}` / `{instance}` → GET，逐字段 URL 编码替换
//!    （Server酱 `https://sctapi.ftqq.com/KEY.send?title={title}&desp={body}`、PushPlus）。
//! 2. URL 含 `{msg}` → GET，整条消息（`title\nbody`）URL 编码替换（Bark / ntfy / Telegram Bot）。
//! 3. 都不含 → POST JSON `{title, message, instance, error, at}`（飞书 / 钉钉 / 自建）。
//!
//! 另外企业微信群机器人（`qyapi.weixin.qq.com`）单独走一条：
//! 它要 `{"msgtype":"text","text":{"content":…}}`，且成败看 JSON 里的 `errcode`
//! 而不是 HTTP 状态码（HTTP 恒 200）。
//!
//! ## 设计约束
//!
//! 默认关闭、URL 为空；发送失败只返回 `Err`，调用方记日志即可 —— 网络问题绝不允许
//! 影响挂机收尾。

use crate::http::{self, HttpError};

/// 通知事件种类。决定走哪个分类开关（`Test` 永远放行，供设置页「测试发送」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyKind {
    Stop,
    Error,
    MatchDone,
    MaxLevel,
    Warn,
    Summary,
    Test,
}

impl NotifyKind {
    pub fn label(self) -> &'static str {
        match self {
            NotifyKind::Stop => "停止",
            NotifyKind::Error => "错误",
            NotifyKind::MatchDone => "比赛完成",
            NotifyKind::MaxLevel => "球员满级",
            NotifyKind::Warn => "警告",
            NotifyKind::Summary => "运行摘要",
            NotifyKind::Test => "测试",
        }
    }

    /// 是否算「错误类」—— POST JSON 里会带 `error: true`。
    pub fn is_error(self) -> bool {
        matches!(self, NotifyKind::Error | NotifyKind::Warn)
    }
}

/// 一次投递所需的全部信息。由调用方从 `AppConfig.Notify` 映射过来，
/// 这样本模块不依赖 `bot-core`，可以独立单测。
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub url: String,
    pub instance: String,
    /// 分类开关：Stop / Error / MatchDone / MaxLevel / Warn / Summary。
    pub on_stop: bool,
    pub on_error: bool,
    pub on_match_done: bool,
    pub on_max_level: bool,
    pub on_warn_log: bool,
    pub on_running_summary: bool,
}

impl Target {
    pub fn is_enabled(&self, kind: NotifyKind) -> bool {
        match kind {
            NotifyKind::Stop => self.on_stop,
            NotifyKind::Error => self.on_error,
            NotifyKind::MatchDone => self.on_match_done,
            NotifyKind::MaxLevel => self.on_max_level,
            NotifyKind::Warn => self.on_warn_log,
            NotifyKind::Summary => self.on_running_summary,
            NotifyKind::Test => true,
        }
    }

    /// 实例名空则用固定默认，避免消息里出现空方括号。
    pub fn instance_or_default(&self) -> String {
        let t = self.instance.trim();
        if t.is_empty() {
            "eFootballBot".to_string()
        } else {
            t.to_string()
        }
    }
}

/// 投递结果：`Ok(status)` 表示 HTTP 通了（企微还要看 errcode），
/// `Ok(None)` 表示按配置不该发（URL 空 / 分类开关关）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    /// 已发出，带 HTTP 状态码。
    Ok(u32),
    /// 被配置拦住，没发。
    Skipped(&'static str),
}

/// 发一条通知。同步阻塞，调用方自己丢后台线程。
pub fn send(target: &Target, kind: NotifyKind, title: &str, body: &str) -> Result<Sent, HttpError> {
    let url = target.url.trim();
    if url.is_empty() {
        return Ok(Sent::Skipped("未配置 Webhook URL"));
    }
    if !target.is_enabled(kind) {
        return Ok(Sent::Skipped("该类通知已关闭"));
    }

    let instance = target.instance_or_default();

    if is_wecom_url(url) {
        let payload = build_wecom_payload(&instance, title, body, !target.instance.trim().is_empty());
        let resp = http::post(url, "application/json", &payload)?;
        if !resp.ok() {
            return Err(HttpError::Status(resp.status));
        }
        if !is_wecom_ok(&resp.body) {
            // HTTP 200 但 errcode != 0，把原文带出去让用户能查
            return Err(HttpError::BadUrl(format!("企微返回 {}", truncate(&resp.body, 120))));
        }
        return Ok(Sent::Ok(resp.status));
    }

    let text = format!("{title}\n{body}");
    if let Some(get_url) = build_get_url(url, title, body, &instance, &text) {
        let resp = http::get(&get_url, "")?;
        if !resp.ok() {
            return Err(HttpError::Status(resp.status));
        }
        return Ok(Sent::Ok(resp.status));
    }

    let payload = build_json_payload(title, body, &instance, kind);
    let resp = http::post(url, "application/json", &payload)?;
    if !resp.ok() {
        return Err(HttpError::Status(resp.status));
    }
    Ok(Sent::Ok(resp.status))
}

/// 企业微信群机器人地址识别。
pub fn is_wecom_url(url: &str) -> bool {
    url.to_ascii_lowercase().contains("qyapi.weixin.qq.com")
}

/// 企微消息体：`msgtype=text`；设了实例名时加 `[实例] ` 前缀区分多开。
pub fn build_wecom_payload(instance: &str, title: &str, body: &str, has_custom_name: bool) -> String {
    let prefix = if has_custom_name {
        format!("[{instance}] ")
    } else {
        String::new()
    };
    let content = format!("{prefix}{title}\n{body}");
    // serde_json 会把中文原样输出（不转 \uXXXX），日志和抓包都可读。
    serde_json::json!({
        "msgtype": "text",
        "text": { "content": content },
    })
    .to_string()
}

/// 企微返回 `{"errcode":0}` 才算成功（HTTP 恒 200）。
pub fn is_wecom_ok(resp_text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(resp_text)
        .ok()
        .and_then(|v| v.get("errcode").and_then(|e| e.as_i64()))
        .map(|code| code == 0)
        .unwrap_or(false)
}

/// POST JSON 体：`{title, message, instance, error, at}`。
pub fn build_json_payload(title: &str, body: &str, instance: &str, kind: NotifyKind) -> String {
    serde_json::json!({
        "title": title,
        "message": body,
        "instance": instance,
        "error": kind.is_error(),
        "at": now_stamp(),
    })
    .to_string()
}

/// `{title}` / `{body}` / `{instance}` 分字段形态优先于 `{msg}` 整条形态；
/// 都不含则返回 `None`（走 POST JSON）。
pub fn build_get_url(
    url: &str,
    title: &str,
    body: &str,
    instance: &str,
    text: &str,
) -> Option<String> {
    if url.contains("{title}") || url.contains("{body}") || url.contains("{instance}") {
        return Some(
            url.replace("{title}", &url_encode(title))
                .replace("{body}", &url_encode(body))
                .replace("{instance}", &url_encode(instance)),
        );
    }
    if url.contains("{msg}") {
        return Some(url.replace("{msg}", &url_encode(text)));
    }
    None
}

/// 百分号编码。只放行 `A-Za-z0-9-_.~`，其余按 UTF-8 逐字节转 `%XX`。
///
/// 与 `Uri.EscapeDataString` 的差异：它不编码 `!*'()`，我们编码 —— 更严格，
/// 对方解码后结果一致，不会出错。
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `yyyy-MM-dd HH:mm:ss`，不引 chrono：只为了在消息里带个时间戳。
fn now_stamp() -> String {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetLocalTime(t: *mut SystemTime);
        }
        let mut t = SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        unsafe { GetLocalTime(&mut t) };
        return format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            t.year, t.month, t.day, t.hour, t.minute, t.second
        );
    }
    #[cfg(not(windows))]
    {
        "-".to_string()
    }
}

fn truncate(s: &str, max: usize) -> String {
    let one_line = s.replace(['\r', '\n'], " ");
    let t = one_line.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        let cut: String = t.chars().take(max).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(url: &str) -> Target {
        Target {
            url: url.to_string(),
            instance: String::new(),
            on_stop: true,
            on_error: true,
            on_match_done: true,
            on_max_level: true,
            on_warn_log: true,
            on_running_summary: false,
        }
    }

    #[test]
    fn kind_switch_maps_to_config_flags() {
        let t = target("https://x/y");
        assert!(t.is_enabled(NotifyKind::Stop));
        assert!(!t.is_enabled(NotifyKind::Summary));
        // Test 永远放行，否则「测试发送」会被自己的开关挡住。
        assert!(t.is_enabled(NotifyKind::Test));
        let off = Target { on_warn_log: false, ..t };
        assert!(!off.is_enabled(NotifyKind::Warn));
    }

    #[test]
    fn empty_url_and_disabled_kind_are_skipped_not_errors() {
        assert_eq!(
            send(&target(""), NotifyKind::Stop, "t", "b").unwrap(),
            Sent::Skipped("未配置 Webhook URL")
        );
        let t = Target { on_stop: false, ..target("https://x/y") };
        assert_eq!(
            send(&t, NotifyKind::Stop, "t", "b").unwrap(),
            Sent::Skipped("该类通知已关闭")
        );
    }

    #[test]
    fn get_url_prefers_field_placeholders_over_msg() {
        let url = "https://sctapi.ftqq.com/K.send?title={title}&desp={body}&i={instance}";
        let got = build_get_url(url, "标题", "正文", "机器A", "标题\n正文").unwrap();
        assert!(got.contains("title=%E6%A0%87%E9%A2%98"));
        assert!(got.contains("desp=%E6%AD%A3%E6%96%87"));
        assert!(got.contains("i=%E6%9C%BA%E5%99%A8A"));
        assert!(!got.contains('{'));
    }

    #[test]
    fn get_url_falls_back_to_msg_placeholder() {
        let got = build_get_url("https://ntfy.sh/t?m={msg}", "T", "B", "inst", "T\nB").unwrap();
        assert_eq!(got, "https://ntfy.sh/t?m=T%0AB");
    }

    #[test]
    fn plain_url_yields_no_get_form() {
        assert!(build_get_url("https://open.feishu.cn/hook/abc", "T", "B", "i", "T\nB").is_none());
    }

    #[test]
    fn url_encode_escapes_utf8_and_reserved() {
        assert_eq!(url_encode("a b&c=d"), "a%20b%26c%3Dd");
        assert_eq!(url_encode("中文"), "%E4%B8%AD%E6%96%87");
        assert_eq!(url_encode("A-z_0.9~"), "A-z_0.9~");
        // 换行必须编码，否则 GET 请求行会被截断
        assert_eq!(url_encode("a\nb"), "a%0Ab");
    }

    #[test]
    fn json_payload_carries_error_flag() {
        let ok = build_json_payload("标题", "正文", "inst", NotifyKind::MatchDone);
        assert!(ok.contains("\"error\":false"));
        assert!(ok.contains("\"title\":\"标题\""));
        assert!(ok.contains("\"instance\":\"inst\""));
        let bad = build_json_payload("E", "B", "i", NotifyKind::Error);
        assert!(bad.contains("\"error\":true"));
        // Warn 也算错误类（正式版 `kind is Error or Warn`）
        let warn = build_json_payload("W", "B", "i", NotifyKind::Warn);
        assert!(warn.contains("\"error\":true"));
    }

    #[test]
    fn wecom_payload_prefixes_instance_only_when_custom_name() {
        let with = build_wecom_payload("机器A", "标题", "正文", true);
        assert!(with.contains("[机器A] 标题"));
        assert!(with.contains("\"msgtype\":\"text\""));
        let without = build_wecom_payload("eFootballBot", "标题", "正文", false);
        assert!(!without.contains("eFootballBot"));
        assert!(without.contains("标题\\n正文"));
    }

    #[test]
    fn wecom_success_requires_errcode_zero() {
        assert!(is_wecom_ok(r#"{"errcode":0,"errmsg":"ok"}"#));
        assert!(!is_wecom_ok(r#"{"errcode":93000,"errmsg":"invalid webhook url"}"#));
        assert!(!is_wecom_ok("not json"));
        assert!(!is_wecom_ok("{}"));
    }

    #[test]
    fn wecom_url_is_recognised() {
        assert!(is_wecom_url(
            "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc"
        ));
        assert!(is_wecom_url("HTTPS://QYAPI.WEIXIN.QQ.COM/cgi-bin/webhook/send"));
        assert!(!is_wecom_url("https://sctapi.ftqq.com/K.send"));
    }

    #[test]
    fn instance_defaults_when_blank() {
        assert_eq!(Target::default().instance_or_default(), "eFootballBot");
        let t = Target { instance: "   ".into(), ..Target::default() };
        assert_eq!(t.instance_or_default(), "eFootballBot");
    }

    #[test]
    fn truncate_keeps_one_line() {
        assert_eq!(truncate("a\r\nb", 100), "a  b");
        let long = "字".repeat(210);
        let cut = truncate(&long, 200);
        assert!(cut.ends_with('…'));
        assert_eq!(cut.chars().count(), 201);
    }
}
