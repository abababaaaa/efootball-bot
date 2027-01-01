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
    // 设置页筛选框（纯 UI 状态，不落配置）
    ("Settings.Filter", "筛选设置项（名称、分组、字段名）"),
    // 我的联赛：只打关键比赛时，跳过一场后等多久再重启游戏（秒）
    ("CnMyLeague.SkipNormalMatchDelaySeconds", ""),
    ("MyLeague.SkipNormalMatchDelaySeconds", ""),
    // 比赛中挂机节奏（秒，落到 Timing.IdleTapMinMs / MaxMs）
    ("Timing.IdleTapMinSec", ""),
    ("Timing.IdleTapMaxSec", ""),
    ("StudTraining.BuyGoalkeeperCount", "输入 0–999"),
    ("StudTraining.BuyOutfieldCount", "输入 0–999"),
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
    // 国服礼包码：手动补充临时礼包码
    ("CnGiftCode.ManualCode", "手动输入礼包码，点右侧「添加并勾选」"),
];

/// 纯 UI 状态（不落配置）的键。
fn is_ui_only(key: &str) -> bool {
    key == "Search"
        || key == "Settings.Filter"
        || key.starts_with("Net.")
        || key == "CnGiftCode.ManualCode"
}

/// 是否为绑定到 `AppConfig` 字段的编辑框键。
pub(crate) fn is_config_key(key: &str) -> bool {
    SPECS.iter().any(|(k, _)| *k == key) && !is_ui_only(key)
}

/// 把 `AppConfig` 当前值格式化为编辑框显示文案（纯 UI 键或未知键返回 `None`）。
pub(crate) fn format_config_value(cfg: &AppConfig, key: &str) -> Option<String> {
    if !is_config_key(key) {
        return None;
    }
    Some(initial(cfg, key))
}

/// 初始文案：能从配置读就读配置，读不到用这里的默认值。
fn initial(cfg: &AppConfig, key: &str) -> String {
    match key {
        "StudTraining.BuyGoalkeeperCount" => cfg.StudTraining.BuyGoalkeeperCount.to_string(),
        "StudTraining.BuyOutfieldCount" => cfg.StudTraining.BuyOutfieldCount.to_string(),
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
        "StudTraining.BuyGoalkeeperCount" | "StudTraining.BuyOutfieldCount" => {
            if !t.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            let Ok(value) = t.parse::<i32>() else {
                return false;
            };
            if value > 999 {
                return false;
            }
            if key == "StudTraining.BuyGoalkeeperCount" {
                cfg.StudTraining.BuyGoalkeeperCount = value;
            } else {
                cfg.StudTraining.BuyOutfieldCount = value;
            }
            true
        }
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
                    // 数量只在提交时写入，避免溢出或非法草稿留下有效前缀。
                    InputEvent::Change if k.starts_with("StudTraining.Buy") => {}
                    InputEvent::Change => {
                        if me.settings_tools.suppress_text_apply {
                            return;
                        }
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
                            } else if k == "Settings.Filter" {
                                // 切换筛选视图前先落盘未失焦的配置编辑，避免被过滤隐藏后丢失改动。
                                me.persist_config(cx);
                                cx.notify();
                            }
                        } else if me.apply_text_field(k, &text, cx) {
                            // 改动过就算脏，但先不落盘（等失焦/回车）
                        }
                    }
                    InputEvent::PressEnter { .. } if k == "Search" => me.search_enter(cx),
                    InputEvent::Blur | InputEvent::PressEnter { .. } if is_ui_only(k) => {}
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        let text = state.read(cx).value().to_string();
                        if !me.apply_text_field(k, &text, cx) {
                            // 失焦/回车时若仍为非法草稿，回填当前有效配置值，保证编辑框与存盘一致。
                            me.queue_text_field_sync(k);
                            cx.notify();
                        }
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

    /// 仅当当前显示文本与目标值不同时才回填，避免无意义重绘和光标跳动。
    pub fn set_if_diff(
        &self,
        key: &str,
        value: impl Into<String>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        if let Some(state) = self.get(key) {
            let v = value.into();
            if state.read(cx).value().to_string() != v {
                state.update(cx, |st, cx| st.set_value(v, window, cx));
            }
        }
    }

    /// 按当前配置定向回填单个配置编辑框（恢复默认或失焦纠正非法草稿时调用）。
    pub(crate) fn sync_key(
        &self,
        cfg: &AppConfig,
        key: &str,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        if let Some(val) = format_config_value(cfg, key) {
            self.set_if_diff(key, val, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stud_counts_validate_and_round_trip() {
        let mut cfg = AppConfig::default();
        cfg.StudTraining.BuyGoalkeeperCount = 1;
        cfg.StudTraining.BuyOutfieldCount = 2;
        for (key, old) in [
            ("StudTraining.BuyGoalkeeperCount", "1"),
            ("StudTraining.BuyOutfieldCount", "2"),
        ] {
            assert_eq!(format_config_value(&cfg, key).as_deref(), Some(old));
            for raw in ["", " ", "-1", "+3", "1.5", "3a", "1000", "2147483648"] {
                assert!(!apply(&mut cfg, key, raw));
                assert_eq!(initial(&cfg, key), old);
            }
            for raw in ["0", "42", "999"] {
                assert!(apply(&mut cfg, key, raw));
                assert_eq!(initial(&cfg, key), raw);
            }
        }
    }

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
        assert!(is_ui_only("Settings.Filter"));
        assert!(!is_config_key("Settings.Filter"));
        assert_eq!(format_config_value(&cfg, "Settings.Filter"), None);
        assert!(!apply(&mut cfg, "Net.MaxLatencyMs", "200"));
        assert!(!apply(&mut cfg, "Settings.Filter", "热键"));
    }

    #[test]
    fn format_config_value_syncs_and_prevents_false_dirty() {
        let mut cfg = AppConfig::default();
        let mut dirty = false;

        // 相同值重复写回不置脏
        assert_eq!(
            crate::settings::apply_text_to_config(&mut cfg, &mut dirty, "Notify.DailySendLimit", "50"),
            (true, false)
        );
        assert!(!dirty);

        // 合法新值写回并置脏
        assert_eq!(
            crate::settings::apply_text_to_config(&mut cfg, &mut dirty, "Notify.DailySendLimit", "120"),
            (true, true)
        );
        assert!(dirty);
        assert_eq!(cfg.Notify.DailySendLimit, 120);
        assert_eq!(
            format_config_value(&cfg, "Notify.DailySendLimit").as_deref(),
            Some("120")
        );

        // 非法草稿不污染配置，格式化仍返回有效配置值用于回填
        dirty = false;
        assert_eq!(
            crate::settings::apply_text_to_config(&mut cfg, &mut dirty, "Notify.DailySendLimit", "abc"),
            (false, false)
        );
        assert!(!dirty);
        assert_eq!(cfg.Notify.DailySendLimit, 120);
        assert_eq!(
            format_config_value(&cfg, "Notify.DailySendLimit").as_deref(),
            Some("120")
        );

        // 单项恢复默认后格式化值同步回到出厂默认
        assert_eq!(
            crate::settings_tools::reset_single_setting(&mut cfg, "Notify.DailySendLimit"),
            Some(true)
        );
        assert_eq!(
            format_config_value(&cfg, "Notify.DailySendLimit").as_deref(),
            Some("50")
        );
    }
}
