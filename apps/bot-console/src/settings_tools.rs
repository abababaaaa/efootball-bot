//! 设置页筛选、只看已修改、单项恢复默认与编辑框同步工具。
//!
//! ## 设计约束
//! - 每个可编辑设置项使用强类型叶子字段路径注册，比较与恢复共享同一路径，绝不整组覆盖。
//! - 秘密字段（如 `Notify.WebhookUrl`）只暴露「已配置（已隐藏）/ 未配置」，绝不将明文写入日志、
//!   摘要或筛选匹配索引。
//! - 仅覆盖当前设置页真实存在的配置项（排除手机监控与多账号管理，不编造设置项）。

use bot_core::config::{AppConfig, PadBackendKind};
use gpui_ce_kit as gpui;
use gpui::{Context, Window};

use crate::nav::NavMode;
use crate::ConsoleApp;

/// 设置页子页签索引常量，与 `nav::SETTINGS_TABS` 保持一致。
pub const TAB_DETECT: usize = 0;
pub const TAB_DISPLAY: usize = 1;
pub const TAB_INPUT: usize = 2;
pub const TAB_DAILY: usize = 3;

/// 单条可编辑设置项的元数据与强类型叶子字段操作。
pub struct SettingSpec {
    /// 唯一设置项键（与配置路径或显式子键对应）。
    pub key: &'static str,
    /// 归属设置页子页签索引（0=防检测 / 1=画面与性能 / 2=手柄与输入 / 3=挂机与日志）。
    pub subtab: usize,
    /// 子页签显示名。
    pub tab_label: &'static str,
    /// 分组标题（卡片名）。
    pub group: &'static str,
    /// 界面显示标签。
    pub label: &'static str,
    /// `AppConfig` 字段路径（供搜索与提示）。
    pub field_path: &'static str,
    /// 额外检索关键词（中英文同义词，不含运行时值）。
    pub keywords: &'static [&'static str],
    /// 是否为秘密字段（禁止输出明文，禁止搜索其值）。
    pub sensitive: bool,
    /// 关联的 `text_fields::SPECS` 键（恢复默认或外部改写后强制回填编辑框）。
    pub text_field_key: Option<&'static str>,
    /// 关联的 `ConsoleApp::toggles` 缓存键（恢复默认后同步清理旧缓存）。
    pub toggle_key: Option<&'static str>,
    /// 恢复默认后是否需要重装全局热键钩子。
    pub reload_hotkey: bool,
    /// 单字段与出厂默认配置是否不同。
    pub is_modified: fn(&AppConfig, &AppConfig) -> bool,
    /// 单字段恢复默认（仅修改该设置项对应的叶子字段）。
    pub reset: fn(&mut AppConfig, &AppConfig),
    /// 非秘密字段的安全摘要展示。
    pub summary: fn(&AppConfig) -> String,
}

macro_rules! leaf_spec {
    (
        key: $key:expr,
        subtab: $subtab:expr,
        tab_label: $tab_label:expr,
        group: $group:expr,
        label: $label:expr,
        field_path: $field_path:expr,
        keywords: $keywords:expr,
        sensitive: $sensitive:expr,
        text_field_key: $text_field_key:expr,
        toggle_key: $toggle_key:expr,
        reload_hotkey: $reload_hotkey:expr,
        path: $($field:ident).+,
        summary: $summary:expr $(,)?
    ) => {
        SettingSpec {
            key: $key,
            subtab: $subtab,
            tab_label: $tab_label,
            group: $group,
            label: $label,
            field_path: $field_path,
            keywords: $keywords,
            sensitive: $sensitive,
            text_field_key: $text_field_key,
            toggle_key: $toggle_key,
            reload_hotkey: $reload_hotkey,
            is_modified: |c: &AppConfig, d: &AppConfig| c.$($field).+ != d.$($field).+,
            reset: |c: &mut AppConfig, d: &AppConfig| c.$($field).+ = d.$($field).+.clone(),
            summary: $summary,
        }
    };
}

fn bool_summary(v: bool) -> String {
    if v { "开启".to_string() } else { "关闭".to_string() }
}

/// 与 `AppConfig::export_sanitized_json` 同口径的敏感键名判定。
pub fn is_secret_field_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['_', '-', '.'], "");
    [
        "webhook",
        "token",
        "secret",
        "password",
        "apikey",
        "credential",
        "authorization",
        "privatekey",
        "cookie",
        "endpoint",
        "baseurl",
    ]
    .iter()
    .any(|part| normalized.contains(part))
}

/// 设置页全部可编辑设置项注册表（按子页签与界面展示顺序排列）。
const SPECS: &[SettingSpec] = &[
    // ── 子页签 0：防检测 ────────────────────────────────────────────────
    leaf_spec! {
        key: "BackgroundParking.Enabled",
        subtab: TAB_DETECT,
        tab_label: "防检测",
        group: "防检测保护",
        label: "后台停靠：挂机时把游戏窗口移出屏幕",
        field_path: "BackgroundParking.Enabled",
        keywords: &["后台", "停靠", "移出屏幕", "窗口", "防检测", "parking"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("BackgroundParking.Enabled"),
        reload_hotkey: false,
        path: BackgroundParking.Enabled,
        summary: |c: &AppConfig| bool_summary(c.BackgroundParking.Enabled),
    },
    leaf_spec! {
        key: "Timing.HumanPacingEnabled",
        subtab: TAB_DETECT,
        tab_label: "防检测",
        group: "防检测保护",
        label: "拟人节奏：按键时长与间隔对数正态随机化",
        field_path: "Timing.HumanPacingEnabled",
        keywords: &["拟人", "节奏", "随机", "防检测", "human", "pacing"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Timing.HumanPacingEnabled"),
        reload_hotkey: false,
        path: Timing.HumanPacingEnabled,
        summary: |c: &AppConfig| bool_summary(c.Timing.HumanPacingEnabled),
    },
    leaf_spec! {
        key: "Hotkey.Enabled",
        subtab: TAB_DETECT,
        tab_label: "防检测",
        group: "全局热键",
        label: "启用全局热键",
        field_path: "Hotkey.Enabled",
        keywords: &["热键", "快捷键", "启用", "暂停", "终止", "hotkey"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Hotkey.Enabled"),
        reload_hotkey: true,
        path: Hotkey.Enabled,
        summary: |c: &AppConfig| bool_summary(c.Hotkey.Enabled),
    },
    SettingSpec {
        key: "Hotkey.Primary",
        subtab: TAB_DETECT,
        tab_label: "防检测",
        group: "全局热键",
        label: "暂停/终止热键",
        field_path: "Hotkey.VirtualKey / Modifiers / IsMouse",
        keywords: &["热键", "快捷键", "按键", "录制", "暂停", "终止", "侧键", "hotkey"],
        sensitive: false,
        text_field_key: None,
        toggle_key: None,
        reload_hotkey: true,
        is_modified: |c: &AppConfig, d: &AppConfig| {
            c.Hotkey.VirtualKey != d.Hotkey.VirtualKey
                || c.Hotkey.Modifiers != d.Hotkey.Modifiers
                || c.Hotkey.IsMouse != d.Hotkey.IsMouse
        },
        reset: |c: &mut AppConfig, d: &AppConfig| {
            c.Hotkey.VirtualKey = d.Hotkey.VirtualKey;
            c.Hotkey.Modifiers = d.Hotkey.Modifiers;
            c.Hotkey.IsMouse = d.Hotkey.IsMouse;
        },
        summary: |c: &AppConfig| c.Hotkey.display_string(),
    },
    // ── 子页签 2：手柄与输入 ────────────────────────────────────────────
    leaf_spec! {
        key: "Pad.Backend",
        subtab: TAB_INPUT,
        tab_label: "手柄与输入",
        group: "手柄后端",
        label: "手柄后端",
        field_path: "Pad.Backend",
        keywords: &["手柄", "后端", "代理", "xinput", "vigem", "驱动", "输入", "pad"],
        sensitive: false,
        text_field_key: None,
        toggle_key: None,
        reload_hotkey: false,
        path: Pad.Backend,
        summary: |c: &AppConfig| match c.Pad.Backend {
            PadBackendKind::XInputProxy => "进程内代理".to_string(),
            PadBackendKind::Vigem => "ViGEmBus 虚拟手柄".to_string(),
        },
    },
    leaf_spec! {
        key: "Pad.VigemHidePhysical",
        subtab: TAB_INPUT,
        tab_label: "手柄与输入",
        group: "手柄后端",
        label: "ViGEm 争用玩家 1 时临时禁用实体手柄",
        field_path: "Pad.VigemHidePhysical",
        keywords: &["实体手柄", "玩家1", "禁用", "vigem", "争用", "pad"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Pad.VigemHidePhysical"),
        reload_hotkey: false,
        path: Pad.VigemHidePhysical,
        summary: |c: &AppConfig| bool_summary(c.Pad.VigemHidePhysical),
    },
    // ── 子页签 3：挂机与日志 ────────────────────────────────────────────
    leaf_spec! {
        key: "AutoCloseWhenDone",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "结束行为",
        label: "全部流程完毕后自动关闭程序",
        field_path: "AutoCloseWhenDone",
        keywords: &["结束", "自动关闭", "关闭程序", "退出", "close"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("AutoCloseWhenDone"),
        reload_hotkey: false,
        path: AutoCloseWhenDone,
        summary: |c: &AppConfig| bool_summary(c.AutoCloseWhenDone),
    },
    leaf_spec! {
        key: "CloseGameOnComplete",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "结束行为",
        label: "完成后自动关闭游戏",
        field_path: "CloseGameOnComplete",
        keywords: &["结束", "关闭游戏", "自动关闭", "game", "close"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("CloseGameOnComplete"),
        reload_hotkey: false,
        path: CloseGameOnComplete,
        summary: |c: &AppConfig| bool_summary(c.CloseGameOnComplete),
    },
    leaf_spec! {
        key: "Notify.WebhookUrl",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "Webhook URL",
        field_path: "Notify.WebhookUrl",
        keywords: &["通知", "推送", "webhook", "微信", "企微", "飞书", "钉钉", "server酱", "pushplus"],
        sensitive: true,
        text_field_key: Some("Notify.WebhookUrl"),
        toggle_key: None,
        reload_hotkey: false,
        path: Notify.WebhookUrl,
        summary: |c: &AppConfig| {
            if c.Notify.WebhookUrl.is_empty() {
                "未配置".to_string()
            } else {
                "已配置（已隐藏）".to_string()
            }
        },
    },
    leaf_spec! {
        key: "Notify.InstanceName",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "实例名",
        field_path: "Notify.InstanceName",
        keywords: &["通知", "推送", "实例名", "标识", "instance", "notify"],
        sensitive: false,
        text_field_key: Some("Notify.InstanceName"),
        toggle_key: None,
        reload_hotkey: false,
        path: Notify.InstanceName,
        summary: |c: &AppConfig| {
            if c.Notify.InstanceName.is_empty() {
                "（留空）".to_string()
            } else {
                c.Notify.InstanceName.clone()
            }
        },
    },
    leaf_spec! {
        key: "Notify.OnStop",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "正常停止时通知",
        field_path: "Notify.OnStop",
        keywords: &["通知", "推送", "正常停止", "停止", "notify"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Notify.OnStop"),
        reload_hotkey: false,
        path: Notify.OnStop,
        summary: |c: &AppConfig| bool_summary(c.Notify.OnStop),
    },
    leaf_spec! {
        key: "Notify.OnError",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "异常停止时通知",
        field_path: "Notify.OnError",
        keywords: &["通知", "推送", "异常", "错误", "notify"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Notify.OnError"),
        reload_hotkey: false,
        path: Notify.OnError,
        summary: |c: &AppConfig| bool_summary(c.Notify.OnError),
    },
    leaf_spec! {
        key: "Notify.OnMatchDone",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "比赛完成推送",
        field_path: "Notify.OnMatchDone",
        keywords: &["通知", "推送", "完赛", "比赛完成", "notify"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Notify.OnMatchDone"),
        reload_hotkey: false,
        path: Notify.OnMatchDone,
        summary: |c: &AppConfig| bool_summary(c.Notify.OnMatchDone),
    },
    leaf_spec! {
        key: "Notify.OnMaxLevel",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "球员满级推送",
        field_path: "Notify.OnMaxLevel",
        keywords: &["通知", "推送", "满级", "球员", "notify"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Notify.OnMaxLevel"),
        reload_hotkey: false,
        path: Notify.OnMaxLevel,
        summary: |c: &AppConfig| bool_summary(c.Notify.OnMaxLevel),
    },
    leaf_spec! {
        key: "Notify.OnWarnLog",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "警告/错误日志推送",
        field_path: "Notify.OnWarnLog",
        keywords: &["通知", "推送", "警告", "日志", "warn", "notify"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Notify.OnWarnLog"),
        reload_hotkey: false,
        path: Notify.OnWarnLog,
        summary: |c: &AppConfig| bool_summary(c.Notify.OnWarnLog),
    },
    leaf_spec! {
        key: "Notify.OnRunningSummary",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "运行中定时摘要",
        field_path: "Notify.OnRunningSummary",
        keywords: &["通知", "推送", "摘要", "定时", "summary", "notify"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("Notify.OnRunningSummary"),
        reload_hotkey: false,
        path: Notify.OnRunningSummary,
        summary: |c: &AppConfig| bool_summary(c.Notify.OnRunningSummary),
    },
    leaf_spec! {
        key: "Notify.MergeMinutes",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "合并分钟",
        field_path: "Notify.MergeMinutes",
        keywords: &["通知", "推送", "合并", "节流", "分钟", "merge", "notify"],
        sensitive: false,
        text_field_key: Some("Notify.MergeMinutes"),
        toggle_key: None,
        reload_hotkey: false,
        path: Notify.MergeMinutes,
        summary: |c: &AppConfig| format!("{} 分钟", c.Notify.MergeMinutes),
    },
    leaf_spec! {
        key: "Notify.DailySendLimit",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "每日上限",
        field_path: "Notify.DailySendLimit",
        keywords: &["通知", "推送", "每日", "上限", "额度", "配额", "limit", "notify"],
        sensitive: false,
        text_field_key: Some("Notify.DailySendLimit"),
        toggle_key: None,
        reload_hotkey: false,
        path: Notify.DailySendLimit,
        summary: |c: &AppConfig| format!("{} 条/天", c.Notify.DailySendLimit),
    },
    leaf_spec! {
        key: "Notify.SummaryIntervalMinutes",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "消息通知",
        label: "摘要间隔分钟",
        field_path: "Notify.SummaryIntervalMinutes",
        keywords: &["通知", "推送", "摘要", "间隔", "分钟", "summary", "notify"],
        sensitive: false,
        text_field_key: Some("Notify.SummaryIntervalMinutes"),
        toggle_key: None,
        reload_hotkey: false,
        path: Notify.SummaryIntervalMinutes,
        summary: |c: &AppConfig| format!("{} 分钟", c.Notify.SummaryIntervalMinutes),
    },
    leaf_spec! {
        key: "DryRun",
        subtab: TAB_DAILY,
        tab_label: "挂机与日志",
        group: "影子模式",
        label: "影子模式（不实际按键，只记录「本来会按什么」）",
        field_path: "DryRun",
        keywords: &["影子", "演练", "不按键", "测试", "dryrun", "dry"],
        sensitive: false,
        text_field_key: None,
        toggle_key: Some("DryRun"),
        reload_hotkey: false,
        path: DryRun,
        summary: |c: &AppConfig| bool_summary(c.DryRun),
    },
];

/// 全部设置项规格。
pub fn all_specs() -> &'static [SettingSpec] {
    SPECS
}

/// 按唯一键查找设置项规格。
pub fn find_spec(key: &str) -> Option<&'static SettingSpec> {
    SPECS.iter().find(|s| s.key == key)
}

/// 判断某一项是否相对出厂默认已修改。
pub fn is_item_modified(cfg: &AppConfig, key: &str) -> bool {
    let Some(spec) = find_spec(key) else {
        return false;
    };
    let default_cfg = AppConfig::default();
    (spec.is_modified)(cfg, &default_cfg)
}

/// 统计所有设置页可编辑项中相对默认已修改的数量。
pub fn modified_count(cfg: &AppConfig) -> usize {
    let default_cfg = AppConfig::default();
    SPECS
        .iter()
        .filter(|spec| (spec.is_modified)(cfg, &default_cfg))
        .count()
}

/// 统计指定子页签下已修改的设置项数量。
pub fn modified_count_in_tab(cfg: &AppConfig, subtab: usize) -> usize {
    let default_cfg = AppConfig::default();
    SPECS
        .iter()
        .filter(|spec| spec.subtab == subtab && (spec.is_modified)(cfg, &default_cfg))
        .count()
}

/// 安全摘要：秘密字段永远脱敏，不暴露任何明文片段。
pub fn safe_summary(cfg: &AppConfig, spec: &SettingSpec) -> String {
    if spec.sensitive || is_secret_field_key(spec.key) || is_secret_field_key(spec.field_path) {
        let default_cfg = AppConfig::default();
        if (spec.is_modified)(cfg, &default_cfg) {
            "已配置（已隐藏）".to_string()
        } else {
            "未配置".to_string()
        }
    } else {
        (spec.summary)(cfg)
    }
}

/// 多关键词 AND 匹配（忽略英文大小写，绝不匹配任何设置的运行时值）。
pub fn matches_query(spec: &SettingSpec, query: &str) -> bool {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let hay_tab = spec.tab_label.to_ascii_lowercase();
    let hay_group = spec.group.to_ascii_lowercase();
    let hay_label = spec.label.to_ascii_lowercase();
    let hay_field = spec.field_path.to_ascii_lowercase();
    let hay_key = spec.key.to_ascii_lowercase();
    tokens.iter().all(|tok| {
        hay_tab.contains(tok)
            || hay_group.contains(tok)
            || hay_label.contains(tok)
            || hay_field.contains(tok)
            || hay_key.contains(tok)
            || spec
                .keywords
                .iter()
                .any(|kw| kw.to_ascii_lowercase().contains(tok))
    })
}

/// 画面与性能页（只读说明卡）是否命中关键词筛选（开启「只看已修改」时不显示）。
pub fn matches_display_info(query: &str, only_modified: bool) -> bool {
    if only_modified {
        return false;
    }
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return false;
    }
    const DISPLAY_HINTS: &[&str] = &[
        "画面与性能",
        "画面",
        "性能",
        "捕获与识别",
        "画面捕获",
        "wgc",
        "视觉引擎",
        "视觉",
        "ocr",
        "pp-ocr",
        "yolo",
        "yolo26n",
        "无边框",
    ];
    tokens
        .iter()
        .all(|tok| DISPLAY_HINTS.iter().any(|h| h.contains(tok)))
}

/// 跨子页签筛选设置项（关键词 AND 匹配 + 可选「只看已修改」交集）。
pub fn filter_specs(
    cfg: &AppConfig,
    query: &str,
    only_modified: bool,
) -> Vec<&'static SettingSpec> {
    let default_cfg = AppConfig::default();
    SPECS
        .iter()
        .filter(|spec| {
            if only_modified && !(spec.is_modified)(cfg, &default_cfg) {
                return false;
            }
            matches_query(spec, query)
        })
        .collect()
}

/// 单项恢复默认：仅恢复 `key` 对应的叶子字段，返回 `Some(true)` 表示有实际改动、
/// `Some(false)` 表示原本已是默认（幂等）、`None` 表示未知键。
pub fn reset_single_setting(cfg: &mut AppConfig, key: &str) -> Option<bool> {
    let spec = find_spec(key)?;
    let default_cfg = AppConfig::default();
    if !(spec.is_modified)(cfg, &default_cfg) {
        return Some(false);
    }
    (spec.reset)(cfg, &default_cfg);
    Some(true)
}

/// 设置页筛选与编辑框定向同步 UI 状态（挂在 `ConsoleApp` 上）。
#[derive(Default)]
pub struct SettingsUiState {
    /// 「只看已修改」过滤开关。
    pub only_modified: bool,
    /// 等待在 `render` 中定向回填的 `TextFields` 键队列（避免无条件每帧 `set_value`）。
    pub pending_text_sync: Vec<&'static str>,
    /// 程序定向回填编辑框时的防重入守卫，避免 `set_value` 触发的 `Change` 回写配置或误置脏。
    pub suppress_text_apply: bool,
}

impl SettingsUiState {
    pub fn queue_sync(&mut self, key: &'static str) {
        if !self.pending_text_sync.contains(&key) {
            self.pending_text_sync.push(key);
        }
    }
}

impl ConsoleApp {
    /// 当前设置页筛选关键词。
    pub fn settings_filter_query(&self) -> String {
        self.ui_text_of("Settings.Filter", "")
    }

    /// 是否开启了「只看已修改」。
    pub fn settings_only_modified(&self) -> bool {
        self.settings_tools.only_modified
    }

    /// 当前是否处于筛选或「只看已修改」聚合视图模式。
    pub fn settings_filter_active(&self) -> bool {
        self.settings_tools.only_modified || !self.settings_filter_query().trim().is_empty()
    }

    /// 切换「只看已修改」开关（切换前先冲刷未落盘的编辑框脏数据）。
    pub fn toggle_settings_only_modified(&mut self, cx: &mut Context<Self>) {
        self.persist_config(cx);
        self.settings_tools.only_modified = !self.settings_tools.only_modified;
        cx.notify();
    }

    /// 清空设置页筛选关键词并关闭「只看已修改」，回到原选中子页签。
    pub fn clear_settings_filter(&mut self, cx: &mut Context<Self>) {
        self.persist_config(cx);
        self.settings_tools.only_modified = false;
        self.set_ui_text("Settings.Filter", String::new(), cx);
        self.settings_tools.queue_sync("Settings.Filter");
        cx.notify();
    }

    /// 从跨页筛选结果直接定位到对应设置子页签并退出筛选态。
    pub fn jump_to_setting_tab(&mut self, subtab: usize, cx: &mut Context<Self>) {
        self.persist_config(cx);
        self.settings_tools.only_modified = false;
        self.set_ui_text("Settings.Filter", String::new(), cx);
        self.settings_tools.queue_sync("Settings.Filter");
        self.goto(NavMode::Settings, cx);
        self.set_subtab(subtab, cx);
    }

    /// 排队将某个 `TextFields` 键定向回填为当前配置值（或清空 UI-only 筛选框）。
    pub(crate) fn queue_text_field_sync(&mut self, key: &'static str) {
        self.settings_tools.queue_sync(key);
    }

    /// 单项恢复默认：只改目标叶子字段、同步 `toggles` 缓存与 `TextFields` 编辑框、落盘并按需重载热键。
    pub fn reset_setting_item(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(spec) = find_spec(key) else {
            return;
        };
        let changed = self
            .settings
            .update(cx, |s, cx| {
                let res = s.reset_setting(key);
                if res == Some(true) {
                    cx.notify();
                }
                res
            })
            .unwrap_or(false);

        if let Some(toggle_key) = spec.toggle_key {
            self.toggles.retain(|(k, _)| *k != toggle_key);
        }
        // 即使内存配置原本就等于默认，也强制回填关联编辑框，清掉未提交的非法草稿。
        if let Some(tf_key) = spec.text_field_key {
            self.settings_tools.queue_sync(tf_key);
        }

        if spec.reload_hotkey {
            if key == "Hotkey.Primary" && self.hotkey_capture == Some(false) {
                self.hotkey_capture = None;
            }
            if key == "Hotkey.Enabled" {
                self.hotkey_capture = None;
            }
            if changed {
                self.hotkey_reload(cx);
            }
        }

        // 先落盘：既保存本次重置，也一并保存此前尚未失焦落盘的其它有效文本改动。
        self.persist_config(cx);

        if changed {
            // 严禁在日志中打印秘密字段值，只记录设置项标题。
            self.log(format!("已恢复默认：{}", spec.label));
        }
        cx.notify();
    }

    /// 在 `ConsoleApp::render` 顶部执行：仅当队列非空时定向回填编辑框，不干扰正常打字/IME。
    pub(crate) fn flush_settings_text_sync(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_tools.pending_text_sync.is_empty() {
            return;
        }
        let keys = std::mem::take(&mut self.settings_tools.pending_text_sync);
        let cfg = self.cfg(cx);
        self.settings_tools.suppress_text_apply = true;
        for key in keys {
            if key == "Settings.Filter" {
                let target = self.ui_text_of("Settings.Filter", "");
                self.texts.set_if_diff(key, target, window, cx);
            } else {
                self.texts.sync_key(&cfg, key, window, cx);
            }
        }
        self.settings_tools.suppress_text_apply = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// 构造一份「同组与跨组所有相关字段均为非默认值」的配置，用于严格验证单项恢复隔离性。
    fn all_modified_config() -> AppConfig {
        let mut cfg = AppConfig::default();
        // 防检测组 + 兄弟字段
        cfg.BackgroundParking.Enabled = false;
        cfg.BackgroundParking.WatchdogIntervalMs = 4200;
        cfg.Timing.HumanPacingEnabled = false;
        cfg.Timing.IdleTapMinMs = 1800;
        cfg.Timing.IdleTapMaxMs = 5200;
        cfg.Timing.PageTimeoutS = 60;
        // 全局热键组 + 恢复热键兄弟字段
        cfg.Hotkey.Enabled = false;
        cfg.Hotkey.VirtualKey = 0x79; // F10
        cfg.Hotkey.Modifiers = 1; // Alt
        cfg.Hotkey.IsMouse = true;
        cfg.Hotkey.ResumeVirtualKey = 0x7A; // F11（绝不应被主热键重置覆盖）
        cfg.Hotkey.ResumeModifiers = 8;
        cfg.Hotkey.ResumeIsMouse = true;
        // 手柄与输入组
        cfg.Pad.Backend = PadBackendKind::Vigem;
        cfg.Pad.VigemHidePhysical = true;
        // 结束行为组 + 电源动作兄弟字段
        cfg.AutoCloseWhenDone = true;
        cfg.CloseGameOnComplete = true;
        cfg.PostCompletePowerAction = "sleep".to_string();
        // 消息通知组全部字段
        cfg.Notify.WebhookUrl =
            "https://oapi.dingtalk.com/robot/send?access_token=SUPER_SECRET_TOKEN_9527".to_string();
        cfg.Notify.InstanceName = "主力挂机号".to_string();
        cfg.Notify.OnStop = false;
        cfg.Notify.OnError = false;
        cfg.Notify.OnMatchDone = false;
        cfg.Notify.OnMaxLevel = false;
        cfg.Notify.OnWarnLog = false;
        cfg.Notify.OnRunningSummary = true;
        cfg.Notify.MergeMinutes = 12;
        cfg.Notify.DailySendLimit = 99;
        cfg.Notify.SummaryIntervalMinutes = 15;
        // 影子模式
        cfg.DryRun = true;
        cfg
    }

    #[test]
    fn registry_integrity_and_scope_exclusions() {
        let mut keys = HashSet::new();
        let mut paths = HashSet::new();
        for spec in all_specs() {
            assert!(keys.insert(spec.key), "duplicate setting key: {}", spec.key);
            assert!(
                paths.insert(spec.field_path),
                "duplicate field path: {}",
                spec.field_path
            );
            assert!(
                spec.subtab <= TAB_DAILY,
                "invalid subtab {} for {}",
                spec.subtab,
                spec.key
            );
            if let Some(tf_key) = spec.text_field_key {
                assert!(
                    crate::text_fields::is_config_key(tf_key),
                    "text_field_key {tf_key} must be a config-backed TextFields key"
                );
            }
            // 排除范围：不得出现手机监控、多账号管理相关配置项
            let combined = format!(
                "{} {} {} {}",
                spec.key, spec.group, spec.label, spec.field_path
            )
            .to_ascii_lowercase();
            assert!(!combined.contains("手机监控"));
            assert!(!combined.contains("多账号"));
            assert!(!combined.contains("mobile"));
            assert!(!combined.contains("account"));
        }
    }

    #[test]
    fn default_config_has_zero_modified_items() {
        let cfg = AppConfig::default();
        assert_eq!(modified_count(&cfg), 0);
        for spec in all_specs() {
            assert!(
                !is_item_modified(&cfg, spec.key),
                "default item {} should not be modified",
                spec.key
            );
        }
        assert!(filter_specs(&cfg, "", true).is_empty());
        assert_eq!(filter_specs(&cfg, "", false).len(), all_specs().len());
    }

    #[test]
    fn single_item_reset_isolates_leaf_fields_without_touching_siblings() {
        let base_modified = all_modified_config();
        let defaults = AppConfig::default();
        assert_eq!(modified_count(&base_modified), all_specs().len());

        for spec in all_specs() {
            let mut actual = base_modified.clone();
            let res = reset_single_setting(&mut actual, spec.key);
            assert_eq!(res, Some(true), "expected {} to reset", spec.key);

            let mut expected = base_modified.clone();
            match spec.key {
                "BackgroundParking.Enabled" => {
                    expected.BackgroundParking.Enabled = defaults.BackgroundParking.Enabled;
                }
                "Timing.HumanPacingEnabled" => {
                    expected.Timing.HumanPacingEnabled = defaults.Timing.HumanPacingEnabled;
                }
                "Hotkey.Enabled" => {
                    expected.Hotkey.Enabled = defaults.Hotkey.Enabled;
                }
                "Hotkey.Primary" => {
                    expected.Hotkey.VirtualKey = defaults.Hotkey.VirtualKey;
                    expected.Hotkey.Modifiers = defaults.Hotkey.Modifiers;
                    expected.Hotkey.IsMouse = defaults.Hotkey.IsMouse;
                }
                "Pad.Backend" => {
                    expected.Pad.Backend = defaults.Pad.Backend;
                }
                "Pad.VigemHidePhysical" => {
                    expected.Pad.VigemHidePhysical = defaults.Pad.VigemHidePhysical;
                }
                "AutoCloseWhenDone" => {
                    expected.AutoCloseWhenDone = defaults.AutoCloseWhenDone;
                }
                "CloseGameOnComplete" => {
                    expected.CloseGameOnComplete = defaults.CloseGameOnComplete;
                }
                "Notify.WebhookUrl" => {
                    expected.Notify.WebhookUrl = defaults.Notify.WebhookUrl.clone();
                }
                "Notify.InstanceName" => {
                    expected.Notify.InstanceName = defaults.Notify.InstanceName.clone();
                }
                "Notify.OnStop" => {
                    expected.Notify.OnStop = defaults.Notify.OnStop;
                }
                "Notify.OnError" => {
                    expected.Notify.OnError = defaults.Notify.OnError;
                }
                "Notify.OnMatchDone" => {
                    expected.Notify.OnMatchDone = defaults.Notify.OnMatchDone;
                }
                "Notify.OnMaxLevel" => {
                    expected.Notify.OnMaxLevel = defaults.Notify.OnMaxLevel;
                }
                "Notify.OnWarnLog" => {
                    expected.Notify.OnWarnLog = defaults.Notify.OnWarnLog;
                }
                "Notify.OnRunningSummary" => {
                    expected.Notify.OnRunningSummary = defaults.Notify.OnRunningSummary;
                }
                "Notify.MergeMinutes" => {
                    expected.Notify.MergeMinutes = defaults.Notify.MergeMinutes;
                }
                "Notify.DailySendLimit" => {
                    expected.Notify.DailySendLimit = defaults.Notify.DailySendLimit;
                }
                "Notify.SummaryIntervalMinutes" => {
                    expected.Notify.SummaryIntervalMinutes =
                        defaults.Notify.SummaryIntervalMinutes;
                }
                "DryRun" => {
                    expected.DryRun = defaults.DryRun;
                }
                other => panic!("untested setting key in isolation suite: {other}"),
            }

            // 完整结构对比：任何兄弟字段（如 WatchdogIntervalMs / IdleTapMinMs /
            // ResumeVirtualKey / PostCompletePowerAction / 同组其它 Notify 字段）若被误重置都会失败！
            assert_eq!(
                actual, expected,
                "resetting {} modified sibling or unrelated fields",
                spec.key
            );
            assert!(!is_item_modified(&actual, spec.key));
            assert_eq!(modified_count(&actual), all_specs().len() - 1);

            // 幂等性：再次恢复返回 Some(false) 且配置完全不变
            assert_eq!(reset_single_setting(&mut actual, spec.key), Some(false));
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn unknown_key_reset_is_noop() {
        let mut cfg = all_modified_config();
        let before = cfg.clone();
        assert_eq!(reset_single_setting(&mut cfg, "NonExistent.Field"), None);
        assert_eq!(cfg, before);
    }

    #[test]
    fn cross_tab_search_and_only_modified_intersection() {
        let mut cfg = AppConfig::default();
        cfg.Pad.Backend = PadBackendKind::Vigem;
        cfg.DryRun = true;
        cfg.Notify.MergeMinutes = 15;

        assert_eq!(modified_count(&cfg), 3);
        assert_eq!(modified_count_in_tab(&cfg, TAB_DETECT), 0);
        assert_eq!(modified_count_in_tab(&cfg, TAB_INPUT), 1);
        assert_eq!(modified_count_in_tab(&cfg, TAB_DAILY), 2);

        // 关键词大小写不敏感 + 多词 AND
        let hits = filter_specs(&cfg, "  NOTIFY   merge ", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "Notify.MergeMinutes");

        // 只看已修改：跨子页签返回 3 项
        let mod_hits: Vec<&str> = filter_specs(&cfg, "", true).into_iter().map(|s| s.key).collect();
        assert_eq!(mod_hits, vec!["Pad.Backend", "Notify.MergeMinutes", "DryRun"]);

        // 关键词 + 只看已修改交集
        let inter = filter_specs(&cfg, "手柄", true);
        assert_eq!(inter.len(), 1);
        assert_eq!(inter[0].key, "Pad.Backend");

        // 只看已修改时不应把未修改的项包含进来
        assert!(filter_specs(&cfg, "热键", true).is_empty());
        assert!(!filter_specs(&cfg, "热键", false).is_empty());

        // 画面与性能只读说明在非 only_modified 时可被搜到
        assert!(matches_display_info("WGC 捕获", false));
        assert!(!matches_display_info("WGC 捕获", true));
    }

    #[test]
    fn secret_webhook_is_never_exposed_or_searchable_by_value() {
        let mut cfg = AppConfig::default();
        cfg.Notify.WebhookUrl =
            "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=SECRET_KEY_ABC123".to_string();
        cfg.Notify.InstanceName = "台式机A".to_string();

        let spec = find_spec("Notify.WebhookUrl").expect("webhook spec must exist");
        assert!(spec.sensitive);
        assert!(is_secret_field_key(spec.key));

        // 摘要绝不能包含明文或片段
        let summary = safe_summary(&cfg, spec);
        assert_eq!(summary, "已配置（已隐藏）");
        assert!(!summary.contains("SECRET_KEY"));
        assert!(!summary.contains("qyapi"));
        assert!(!summary.contains("https://"));

        // 用秘密值或片段搜索不得命中任何设置项
        assert!(filter_specs(&cfg, "SECRET_KEY_ABC123", false).is_empty());
        assert!(filter_specs(&cfg, "qyapi.weixin", false).is_empty());
        assert!(filter_specs(&cfg, "SECRET_KEY", true).is_empty());

        // 用元数据关键词仍可正常检索与重置
        let meta_hits = filter_specs(&cfg, "webhook", true);
        assert_eq!(meta_hits.len(), 1);
        assert_eq!(meta_hits[0].key, "Notify.WebhookUrl");

        // 单项重置只清 WebhookUrl，不影响同组 InstanceName
        assert_eq!(reset_single_setting(&mut cfg, "Notify.WebhookUrl"), Some(true));
        assert!(cfg.Notify.WebhookUrl.is_empty());
        assert_eq!(cfg.Notify.InstanceName, "台式机A");
        assert_eq!(safe_summary(&cfg, spec), "未配置");
    }

    #[test]
    fn single_reset_persists_and_roundtrips_with_disk() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ebot-settings-tools-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        let mut cfg = all_modified_config();
        assert_eq!(reset_single_setting(&mut cfg, "Notify.DailySendLimit"), Some(true));
        assert_eq!(
            crate::text_fields::format_config_value(&cfg, "Notify.DailySendLimit").as_deref(),
            Some("50")
        );
        cfg.save(&dir).expect("save config");

        let (reloaded, warning) = AppConfig::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(warning.is_none(), "unexpected reload warning: {warning:?}");
        assert_eq!(reloaded.Notify.DailySendLimit, AppConfig::default().Notify.DailySendLimit);
        assert_eq!(reloaded.Notify.MergeMinutes, 12);
        assert_eq!(reloaded.Notify.InstanceName, "主力挂机号");
        assert_eq!(reloaded.Pad.Backend, PadBackendKind::Vigem);
    }
}
