//! 可编辑输入框的注册表。
//!
//! ## 为什么要有这一层
//!
//! `gpui_component` 的 `InputState` 必须用 `&mut Window` 构造，而页面函数
//! （`pages::settings` / `pages::network` / `main.rs::module_settings`）的签名
//! 只有 `(app, cx)`，拿不到 window。所以先在 `ConsoleApp::new` 里一次性把
//! 所有输入框造好、缓存在这里，页面按 key 取用。
//!
//! ## 值怎么回去
//!
//! - `InputEvent::Change` → 解析并写回 `AppConfig`，置 `dirty`，但**不落盘**
//!   （每敲一个字符写一次文件太浪费）；
//! - `InputEvent::Blur` / `PressEnter` → 落盘 + 写日志。
//!
//! 解析失败（比如往「每日上限」里打了字母）时保持原值不动，输入框里的字
//! 仍然留着让用户改，不弹错、不清空。

use bot_core::config::AppConfig;
use gpui_ce_kit as gpui;
use gpui::component::input::{InputEvent, InputState};
use gpui::{AppContext as _, Context, Entity, Subscription, Window};

use crate::ConsoleApp;

/// 每个输入框：配置键 + 占位文案（占位只对 UI-only 的框有意义）。
///
/// 键名尽量与 `AppConfig` 的 JSON 路径一致，方便对照配置文件和正式版。
const SPECS: &[(&str, &str)] = &[
    ("Search", "搜索模块、功能和设置 (Ctrl+K)"),
    // 我的联赛：只打关键比赛时，跳过一场后等多久再重启游戏（秒）
    ("CnMyLeague.SkipNormalMatchDelaySeconds", ""),
    ("MyLeague.SkipNormalMatchDelaySeconds", ""),
    // 比赛中挂机节奏（秒，落到 Timing.IdleTapMinMs / MaxMs）
    ("Timing.IdleTapMinSec", ""),
    ("Timing.IdleTapMaxSec", ""),
    // 通知推送
    ("Notify.WebhookUrl", "https://…"),
    ("Notify.InstanceName", ""),
    ("Notify.MergeMinutes", ""),
    ("Notify.DailySendLimit", ""),
    ("Notify.SummaryIntervalMinutes", ""),
    // 网络监测页的本地筛选（没有配置字段，只影响显示）
    ("Net.MaxLatencyMs", ""),
    ("Net.Filter", ""),
    ("Net.NewTarget", "输入 IP 或域名"),
    // 反馈页的补充说明：只进诊断包，不落配置
    ("Feedback.Note", "（在此输入补充说明）"),
    // 国服礼包码：手动补充临时礼包码
    ("CnGiftCode.ManualCode", "手动输入礼包码，点右侧「添加并勾选」"),
];

/// 纯 UI 状态（不落配置）的键。
fn is_ui_only(key: &str) -> bool {
    key == "Search" || key.starts_with("Net.") || key.starts_with("Feedback.") || key == "CnGiftCode.ManualCode"
}

/// 初始文案：能从配置读就读配置，读不到用这里的默认值。
fn initial(cfg: &AppConfig, key: &str) -> String {
    match key {
        "CnMyLeague.SkipNormalMatchDelaySeconds" => {
            cfg.CnMyLeague.SkipNormalMatchDelaySeconds.to_string()
        }
        "MyLeague.SkipNormalMatchDelaySeconds" => {
            cfg.MyLeague.SkipNormalMatchDelaySeconds.to_string()
        }
        "Timing.IdleTapMinSec" => fmt_secs(cfg.Timing.IdleTapMinMs),
        "Timing.IdleTapMaxSec" => fmt_secs(cfg.Timing.IdleTapMaxMs),
        "Notify.WebhookUrl" => cfg.Notify.WebhookUrl.clone(),
        "Notify.InstanceName" => cfg.Notify.InstanceName.clone(),
        "Notify.MergeMinutes" => cfg.Notify.MergeMinutes.to_string(),
        "Notify.DailySendLimit" => cfg.Notify.DailySendLimit.to_string(),
        "Notify.SummaryIntervalMinutes" => cfg.Notify.SummaryIntervalMinutes.to_string(),
        "Net.MaxLatencyMs" => "150".into(),
        "Net.Filter" => String::new(),
        "Net.NewTarget" => String::new(),
        "Feedback.Note" => String::new(),
        _ => String::new(),
    }
}

fn fmt_secs(ms: i32) -> String {
    let s = ms as f64 / 1000.0;
    if (s - s.round()).abs() < 0.05 {
        format!("{}", s.round() as i32)
    } else {
        format!("{s:.1}")
    }
}

fn fmt_f64(v: f64) -> String {
    if (v - v.round()).abs() < 0.001 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v}")
    }
}

/// 把用户敲的字写回配置。返回 `true` 表示这个键已落到配置（需要 dirty）。
fn apply(cfg: &mut AppConfig, key: &str, raw: &str) -> bool {
    let t = raw.trim();
    match key {
        "CnMyLeague.SkipNormalMatchDelaySeconds" => match t.parse::<i32>() {
            Ok(v) if v >= 0 => {
                cfg.CnMyLeague.SkipNormalMatchDelaySeconds = v.min(600);
                true
            }
            _ => false,
        },
        "MyLeague.SkipNormalMatchDelaySeconds" => match t.parse::<i32>() {
            Ok(v) if v >= 0 => {
                cfg.MyLeague.SkipNormalMatchDelaySeconds = v.min(600);
                true
            }
            _ => false,
        },
        // 节奏是「秒」显示、「毫秒」存储；最小 0.2s、最大 30s 与正式版一致
        "Timing.IdleTapMinSec" => match t.parse::<f64>() {
            Ok(v) => {
                let ms = (v * 1000.0).round() as i32;
                if (200..=30_000).contains(&ms) {
                    cfg.Timing.IdleTapMinMs = ms;
                    true
                } else {
                    false
                }
            }
            _ => false,
        },
        "Timing.IdleTapMaxSec" => match t.parse::<f64>() {
            Ok(v) => {
                let ms = (v * 1000.0).round() as i32;
                if (200..=30_000).contains(&ms) {
                    cfg.Timing.IdleTapMaxMs = ms;
                    true
                } else {
                    false
                }
            }
            _ => false,
        },
        "Notify.WebhookUrl" => {
            cfg.Notify.WebhookUrl = t.to_string();
            true
        }
        "Notify.InstanceName" => {
            cfg.Notify.InstanceName = t.to_string();
            true
        }
        "Notify.MergeMinutes" => match t.parse::<i32>() {
            Ok(v) if (0..=1440).contains(&v) => {
                cfg.Notify.MergeMinutes = v;
                true
            }
            _ => false,
        },
        "Notify.DailySendLimit" => match t.parse::<i32>() {
            Ok(v) if (0..=10_000).contains(&v) => {
                cfg.Notify.DailySendLimit = v;
                true
            }
            _ => false,
        },
        "Notify.SummaryIntervalMinutes" => match t.parse::<i32>() {
            Ok(v) if (1..=1440).contains(&v) => {
                cfg.Notify.SummaryIntervalMinutes = v;
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// 供 `ConsoleApp` 调用的公开入口（`apply` 本身是私有的，别处不该直接用）。
pub(crate) fn apply_public(cfg: &mut AppConfig, key: &str, raw: &str) -> bool {
    apply(cfg, key, raw)
}

/// `HH:mm`（00:00 ~ 23:59）。
fn is_hhmm(t: &str) -> bool {
    let Some((h, m)) = t.split_once(':') else {
        return false;
    };
    match (h.trim().parse::<i32>(), m.trim().parse::<i32>()) {
        (Ok(h), Ok(m)) => (0..=23).contains(&h) && (0..=59).contains(&m),
        _ => false,
    }
}

/// 全部输入框的句柄。生命周期跟随 `ConsoleApp`。
pub struct TextFields {
    items: Vec<(&'static str, Entity<InputState>)>,
    _subs: Vec<Subscription>,
}

impl TextFields {
    pub fn build(cfg: &AppConfig, window: &mut Window, cx: &mut Context<ConsoleApp>) -> Self {
        let mut items = Vec::with_capacity(SPECS.len());
        let mut subs = Vec::with_capacity(SPECS.len());
        for (key, placeholder) in SPECS {
            let start = initial(cfg, key);
            let state = cx.new(|cx| {
                let mut st = InputState::new(window, cx);
                if !start.is_empty() {
                    st = st.default_value(start.clone());
                }
                if !placeholder.is_empty() {
                    st = st.placeholder(*placeholder);
                }
                st
            });
            let k = *key;
            subs.push(cx.subscribe(
                &state,
                move |me: &mut ConsoleApp, state, ev: &InputEvent, cx| match ev {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        if is_ui_only(k) {
                            let has_text = !text.is_empty();
                            me.set_ui_text(k, text, cx);
                            if k == "Search" {
                                if has_text {
                                    me.runs.search_open = true;
                                }
                                me.runs.search_index = 0;
                                me.runs.search_scroll.scroll_to_item(0);
                                cx.notify();
                            }
                        } else if me.apply_text_field(k, &text, cx) {
                            // 改动过就算脏，但先不落盘（等失焦/回车）
                        }
                    }
                    InputEvent::PressEnter { .. } if k == "Search" => me.search_enter(cx),
                    InputEvent::Blur if k == "Search" => {}
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        me.persist_config(cx);
                    }
                    _ => {}
                },
            ));
            items.push((k, state));
        }
        Self {
            items,
            _subs: subs,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Entity<InputState>> {
        self.items.iter().find(|(k, _)| *k == key).map(|(_, e)| e)
    }

    /// 换一个值（外部改了配置后同步显示，比如「恢复默认」）。
    pub fn set(&self, key: &str, value: impl Into<String>, window: &mut Window, cx: &mut gpui::App) {
        if let Some(state) = self.get(key) {
            let v = value.into();
            state.update(cx, |st, cx| st.set_value(v, window, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hhmm_validation() {
        assert!(is_hhmm("09:00"));
        assert!(is_hhmm("23:59"));
        assert!(is_hhmm("0:0"));
        assert!(!is_hhmm("24:00"));
        assert!(!is_hhmm("09:60"));
        assert!(!is_hhmm("0900"));
        assert!(!is_hhmm(""));
    }

    #[test]
    fn seconds_display_rounds_nicely() {
        assert_eq!(fmt_secs(1000), "1");
        assert_eq!(fmt_secs(4000), "4");
        assert_eq!(fmt_secs(1500), "1.5");
    }

    #[test]
    fn apply_rejects_out_of_range() {
        let mut cfg = AppConfig::default();
        // 0.1 秒太小
        assert!(!apply(&mut cfg, "Timing.IdleTapMinSec", "0.1"));
        // 31 秒太大
        assert!(!apply(&mut cfg, "Timing.IdleTapMaxSec", "31"));
        // 正常值
        assert!(apply(&mut cfg, "Timing.IdleTapMinSec", "2"));
        assert_eq!(cfg.Timing.IdleTapMinMs, 2000);
    }

    #[test]
    fn ui_only_keys_never_touch_config() {
        let mut cfg = AppConfig::default();
        assert!(is_ui_only("Net.MaxLatencyMs"));
        assert!(!apply(&mut cfg, "Net.MaxLatencyMs", "200"));
    }
}
