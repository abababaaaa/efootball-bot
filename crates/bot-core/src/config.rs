//! 配置层 —— 与 `src/EfootballBot/Core/Config/AppConfig.cs` 字段一一对应。
//!
//! 规则（继承正式版 MODULES.md §2.1）：**设置项不许编造**。本文件每个字段都能在
//! AppConfig.cs 找到同名属性；加字段先改 C# 再改这里，或两边同时改。
//! JSON 键名与 C# 一致（PascalCase），这样测试版可以直接读正式版的 `data\config.json`。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const CURRENT_SCHEMA_VERSION: i32 = 3;

// ---------------------------------------------------------------------------
// 枚举（与 C# enum 同名同序，JSON 存字符串）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PadBackendKind {
    Vigem,
    #[default]
    XInputProxy,
}

impl PadBackendKind {
    pub const ALL: [(&'static str, PadBackendKind, &'static str); 2] = [
        (
            "进程内代理",
            PadBackendKind::XInputProxy,
            "游戏进程内代理（默认），不占设备、完全后台",
        ),
        ("ViGEmBus 虚拟手柄", PadBackendKind::Vigem, "传统虚拟手柄驱动"),
    ];

    pub fn normalize(self) -> Self {
        match self {
            Self::Vigem | Self::XInputProxy => self,
        }
    }
}

// ---------------------------------------------------------------------------
// 子配置块（顺序与 AppConfig.cs 一致）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingConfig {
    pub TapHoldMs: i32,
    pub TapGapMs: i32,
    pub DpadHoldMs: i32,
    pub OcrIntervalMs: i32,
    pub PageTimeoutS: i32,
    pub LoadingTimeoutS: i32,
    pub MatchTimeoutMin: i32,
    pub ResultAKeyCount: i32,
    pub HumanJitterMs: i32,
    pub IdleTapMinMs: i32,
    pub IdleTapMaxMs: i32,
    pub HumanPacingEnabled: bool,
}

impl Default for TimingConfig {
    fn default() -> Self {
        Self {
            TapHoldMs: 130,
            TapGapMs: 220,
            DpadHoldMs: 140,
            OcrIntervalMs: 900,
            PageTimeoutS: 45,
            LoadingTimeoutS: 300,
            MatchTimeoutMin: 30,
            ResultAKeyCount: 24,
            HumanJitterMs: 90,
            IdleTapMinMs: 1000,
            IdleTapMaxMs: 4000,
            HumanPacingEnabled: true,
        }
    }
}

/// 对应 C# `TimingConfig.TryParseSeconds`：0.2s ≤ min ≤ max ≤ 30s。
pub fn try_parse_seconds(min_text: &str, max_text: &str) -> Result<(i32, i32), String> {
    let min_sec: f64 = min_text
        .trim()
        .parse()
        .map_err(|_| "请输入有效数字".to_string())?;
    let max_sec: f64 = max_text
        .trim()
        .parse()
        .map_err(|_| "请输入有效数字".to_string())?;
    let min_raw = (min_sec * 1000.0).round() as i32;
    let max_raw = (max_sec * 1000.0).round() as i32;
    if min_raw < 200 {
        return Err("最小不能小于 0.2 秒".into());
    }
    if max_raw > 30000 {
        return Err("最大不能大于 30 秒".into());
    }
    if min_raw > max_raw {
        return Err("最小不能大于最大".into());
    }
    Ok((min_raw, max_raw))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnlimitedOcrConfig {
    pub PreferredProvider: String,
    pub Endpoint: String,
    pub Model: String,
    pub Prompt: String,
    pub TimeoutSeconds: i32,
}

impl Default for UnlimitedOcrConfig {
    fn default() -> Self {
        Self {
            PreferredProvider: "Auto".into(),
            Endpoint: "http://127.0.0.1:10000/v1/chat/completions".into(),
            Model: "Unlimited-OCR".into(),
            Prompt: "document parsing.".into(),
            TimeoutSeconds: 120,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YoloConfig {
    pub Enabled: bool,
    pub ScoreThreshold: f64,
    pub NmsIou: f64,
    pub ClassifyScore: f64,
}

impl Default for YoloConfig {
    fn default() -> Self {
        Self {
            Enabled: true,
            ScoreThreshold: 0.25,
            NmsIou: 0.45,
            ClassifyScore: 0.45,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisionSidecarConfig {
    pub Enabled: bool,
    pub ExePath: String,
    pub ModelsDir: String,
    pub Backend: String,
    pub Fps: i32,
    pub UseForCapture: bool,
    pub Verbose: bool,
    /// 检测阶段的长边上限（像素）。`0` = 按档位默认值。
    ///
    /// 这是 OCR 唯一的「大旋钮」：实测真实游戏画面上
    /// 960→det 110~130ms，800→det 68~83ms，640→det 44~51ms；
    /// rec 只跟文字框数有关，不受它影响。
    /// 默认（精度优先）= 960，提速档 = 800。
    pub DetLimit: i32,
    /// 旧配置兼容字段（已移除 `small` 档，运行时统一使用 `tiny`）。
    pub Tier: String,
}

impl Default for VisionSidecarConfig {
    fn default() -> Self {
        Self {
            Enabled: false,
            ExePath: String::new(),
            ModelsDir: String::new(),
            Backend: "auto".into(),
            Fps: 30,
            UseForCapture: true,
            Verbose: false,
            DetLimit: 960,
            Tier: "tiny".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PadConfig {
    pub Backend: PadBackendKind,
    /// 仅在 ViGEm 争用玩家 1 时允许临时禁用实体手柄。
    pub VigemHidePhysical: bool,
}

impl Default for PadConfig {
    fn default() -> Self {
        Self {
            Backend: PadBackendKind::XInputProxy,
            VigemHidePhysical: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundParkingConfig {
    pub Enabled: bool,
    /// 看门狗巡检间隔（毫秒）。游戏会自己把窗口搬回屏幕、也会自己缩窗，
    /// 看门狗靠这个节奏把它按回去。与正式版 AppConfig.cs `WatchdogIntervalMs = 2500` 一致。
    pub WatchdogIntervalMs: i32,
}

impl Default for BackgroundParkingConfig {
    fn default() -> Self {
        // 与正式版 AppConfig.cs:488 `Enabled { get; set; } = true` 一致：
        // 挂机时默认把游戏窗口移出屏幕，避免服务端行为检测看出窗口摆放。
        Self {
            Enabled: true,
            WatchdogIntervalMs: 2500,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostMatchActivityConfig {
    pub AutoAdvanceWeeklyTasks: bool,
}

impl Default for PostMatchActivityConfig {
    fn default() -> Self {
        Self {
            AutoAdvanceWeeklyTasks: false,
        }
    }
}

/// 完成/异常通知（`AppConfig.cs:613 NotifyConfig`）。
///
/// 默认关闭且 URL 为空 —— 属于用户主动开启的外发行为，绝不自作主张联网。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyConfig {
    pub WebhookUrl: String,
    pub OnStop: bool,
    pub OnError: bool,
    pub OnMatchDone: bool,
    pub OnMaxLevel: bool,
    pub OnWarnLog: bool,
    pub OnRunningSummary: bool,
    pub SummaryIntervalMinutes: i32,
    pub DailySendLimit: i32,
    pub MergeMinutes: i32,
    pub InstanceName: String,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            WebhookUrl: String::new(),
            OnStop: true,
            OnError: true,
            OnMatchDone: true,
            OnMaxLevel: true,
            OnWarnLog: true,
            OnRunningSummary: false,
            SummaryIntervalMinutes: 60,
            DailySendLimit: 50,
            MergeMinutes: 5,
            InstanceName: String::new(),
        }
    }
}

/// 全局热键（`AppConfig.cs:209 HotkeyConfig`）。
///
/// 主热键语义：第一次按 = 暂停，暂停中再按 = 彻底停止；恢复热键从暂停恢复。
/// `Modifiers` 位掩码：Alt=1 / Ctrl=2 / Shift=4 / Win=8。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub VirtualKey: i32,
    pub IsMouse: bool,
    pub Modifiers: i32,
    pub Enabled: bool,
    pub ResumeVirtualKey: i32,
    pub ResumeIsMouse: bool,
    pub ResumeModifiers: i32,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            VirtualKey: 0x51, // Q
            IsMouse: false,
            Modifiers: 2 | 4, // Ctrl + Shift
            Enabled: true,
            ResumeVirtualKey: 0x52, // R
            ResumeIsMouse: false,
            ResumeModifiers: 2 | 4,
        }
    }
}

impl HotkeyConfig {
    /// 把键码 + 修饰键格式化成可读串（对应 C# `SpecDisplay`）。
    pub fn spec_display(code: i32, modifiers: i32, is_mouse: bool) -> String {
        let mut out = String::new();
        if modifiers & 8 != 0 {
            out.push_str("Win+");
        }
        if modifiers & 2 != 0 {
            out.push_str("Ctrl+");
        }
        if modifiers & 4 != 0 {
            out.push_str("Shift+");
        }
        if modifiers & 1 != 0 {
            out.push_str("Alt+");
        }
        if is_mouse {
            out.push_str(&match code {
                1 => "鼠标左键".to_string(),
                2 => "鼠标右键".to_string(),
                4 => "鼠标中键".to_string(),
                5 => "鼠标侧键1".to_string(),
                6 => "鼠标侧键2".to_string(),
                other => format!("鼠标键{other}"),
            });
        } else {
            out.push_str(&key_name(code));
        }
        out
    }

    pub fn display_string(&self) -> String {
        Self::spec_display(self.VirtualKey, self.Modifiers, self.IsMouse)
    }

    pub fn resume_display_string(&self) -> String {
        Self::spec_display(self.ResumeVirtualKey, self.ResumeModifiers, self.ResumeIsMouse)
    }
}

/// 虚拟键码 → 显示名（对应 C# `KeyName`）。
pub fn key_name(vk: i32) -> String {
    match vk {
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x0D => "Enter".into(),
        0x1B => "Esc".into(),
        0x09 => "Tab".into(),
        0x20 => "空格".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        other => format!("0x{:02X}", other),
    }
}

/// 自动更新（`AppConfig.cs:277 UpdateConfig`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// GitHub 仓库 `owner/repo`。
    pub Repository: String,
    /// 主更新源基址（留空 = 用程序内置地址）。
    pub PrimaryBaseUrl: String,
    pub CheckOnStartup: bool,
    pub IncludePrerelease: bool,
    pub AutoDownloadInstall: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            Repository: String::new(),
            PrimaryBaseUrl: String::new(),
            CheckOnStartup: true,
            IncludePrerelease: false,
            AutoDownloadInstall: false,
        }
    }
}

pub const DIFFICULTIES: [&str; 7] = [
    "新手", "业余", "标准", "职业", "顶尖球员", "超级球星", "传奇",
];
pub const EXP_BOOST_LEVELS: [&str; 3] = ["2x", "3x", "4x"];
pub const CONDITION_LEVELS: [&str; 3] = ["普通+", "好+", "杰出"];
pub const EVENT_LEVELS: [&str; 7] = DIFFICULTIES;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MyLeagueConfig {
    pub BuyExpBoost: bool,
    pub ExpBoostLevel: String,
    pub BuyCoachBoost: bool,
    pub BuyConditionBoost: bool,
    pub ConditionLevel: String,
    pub Difficulty: String,
    pub AutoSwapMaxLevel: bool,
    pub AutoSwapEveryMatches: i32,
    pub StopAfterMatches: i32,
    pub StopAfterKeyMatches: i32,
    pub OnlyKeyMatches: bool,
    pub SkipNormalMatchDelaySeconds: i32,
}

impl Default for MyLeagueConfig {
    fn default() -> Self {
        Self {
            BuyExpBoost: false,
            ExpBoostLevel: "2x".into(),
            BuyCoachBoost: false,
            BuyConditionBoost: false,
            ConditionLevel: "普通+".into(),
            Difficulty: "新手".into(),
            AutoSwapMaxLevel: false,
            AutoSwapEveryMatches: 5,
            StopAfterMatches: 0,
            StopAfterKeyMatches: 0,
            OnlyKeyMatches: false,
            SkipNormalMatchDelaySeconds: 15,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeeklyConfig {
    pub EventLevel: String,
    pub StopAfterMatches: i32,
    pub AfterCompleteModule: String,
}

impl Default for WeeklyConfig {
    fn default() -> Self {
        Self {
            EventLevel: "传奇".into(),
            StopAfterMatches: 0,
            AfterCompleteModule: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiLadderConfig {
    pub StopAtDivision: i32,
    pub StopAfterMatches: i32,
}

impl Default for AiLadderConfig {
    fn default() -> Self {
        Self {
            StopAtDivision: 0,
            StopAfterMatches: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StudTrainingConfig {
    pub BuyGoalkeeperCount: i32,
    pub BuyOutfieldCount: i32,
    pub TrainGoalkeepers: bool,
    pub SkillCardCount: i32,
    pub SkillCardAll: bool,
}

impl Default for StudTrainingConfig {
    fn default() -> Self {
        Self {
            BuyGoalkeeperCount: 0,
            BuyOutfieldCount: 1,
            TrainGoalkeepers: false,
            SkillCardCount: 0,
            SkillCardAll: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CnWeeklyConfig {
    pub StopAfterMatches: i32,
    pub Difficulty: String,
    pub AfterCompleteModule: String,
}

impl Default for CnWeeklyConfig {
    fn default() -> Self {
        Self {
            StopAfterMatches: 0,
            Difficulty: "标准".into(),
            AfterCompleteModule: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CnGiftCodeConfig {
    /// 用户当前在礼包码库中勾选待兑换的礼包码列表。
    pub SelectedCodes: Vec<String>,
    /// 用户在本机手动补充的自定义礼包码列表。
    pub CustomCodes: Vec<String>,
    /// 已在本机兑换过（成功或提示已使用）的礼包码记录，仅用于界面标记和「全选未领」。
    pub RedeemedCodes: Vec<String>,
    /// 可选自定义礼包码库 URL（留空则走内置 R2 主源 + GitHub 兜底）。
    pub RemoteUrl: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GamePathsConfig {
    pub IntlSettingsTool: String,
    pub CnSettingsTool: String,
}

impl Default for GamePathsConfig {
    fn default() -> Self {
        Self {
            IntlSettingsTool: String::new(),
            CnSettingsTool: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// 挂机时静音游戏（默认开启，对应正式版 `AppConfig.cs:600 AudioConfig.MuteGame = true`）。
    pub MuteGame: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { MuteGame: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub World: String,
    pub Backdrop: String,
    pub PageTransition: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            World: "Fluent".into(),
            Backdrop: "Acrylic".into(),
            PageTransition: true,
        }
    }
}

/// 训练数据采集：把观察帧按间隔存成 JPG（`<exe>/captures/<日期>/`），供 YOLO 标注训练用。
///
/// 字段名与正式版 `AppConfig.cs:176 FrameDumpConfig` 逐字对齐，配置文件可互读。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrameDumpConfig {
    /// 是否开启自动存帧。
    pub Enabled: bool,
    /// 存帧间隔毫秒（≥2000，过密会产生大量近似重复帧）。
    pub IntervalMs: i32,
}

impl Default for FrameDumpConfig {
    fn default() -> Self {
        Self {
            Enabled: false,
            IntervalMs: 10_000,
        }
    }
}

/// 可疑帧自动收集：判定卡住/低置信度时把当前画面存到 `data/suspicious/<日期>/`，
/// 供用户抽查后补进 OCR 替换表/探针。**只存图，不改任何判定行为。**
///
/// 字段名与正式版 `AppConfig.cs:205 LearningConfig` 逐字对齐。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LearningConfig {
    /// 是否自动收集可疑帧。默认关 —— 需要时在「开发者」页主动开启。
    pub CollectSuspicious: bool,
    /// 同一类问题的转储节流秒数，防同一帧刷屏。
    pub ThrottleSeconds: i32,
}

impl Default for LearningConfig {
    fn default() -> Self {
        Self {
            CollectSuspicious: false,
            ThrottleSeconds: 60,
        }
    }
}

// ---------------------------------------------------------------------------
// 根配置
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub SchemaVersion: i32,
    pub Theme: String,
    pub AutoLaunchGame: bool,
    pub Timing: TimingConfig,
    pub VisionSidecar: VisionSidecarConfig,
    pub Yolo: YoloConfig,
    pub AutoCloseWhenDone: bool,
    pub CloseGameOnComplete: bool,
    pub PostCompletePowerAction: String,
    pub FileLogEnabled: bool,
    pub MaxLogFiles: i32,
    pub LogRetentionDays: i32,
    pub FileLogLevel: String,
    pub ShowRuntimeLog: bool,
    pub RuntimeLogFilter: String,
    pub HistoryLogFilter: String,
    pub Appearance: AppearanceConfig,
    /// 挂机时静音游戏。
    pub Audio: AudioConfig,
    /// 训练数据采集（开发者选项）。
    pub FrameDump: FrameDumpConfig,
    /// 可疑帧自动收集（开发者选项）。
    pub Learning: LearningConfig,
    pub Pad: PadConfig,
    pub MyLeague: MyLeagueConfig,
    pub PostMatchActivity: PostMatchActivityConfig,
    pub Weekly: WeeklyConfig,
    pub AiLadder: AiLadderConfig,
    pub StudTraining: StudTrainingConfig,
    pub CnWeekly: CnWeeklyConfig,
    pub CnMyLeague: MyLeagueConfig,
    pub CnGiftCode: CnGiftCodeConfig,
    pub GamePaths: GamePathsConfig,
    pub BackgroundParking: BackgroundParkingConfig,
    pub DryRun: bool,
    pub Notify: NotifyConfig,
    pub Hotkey: HotkeyConfig,
    pub Update: UpdateConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            SchemaVersion: CURRENT_SCHEMA_VERSION,
            Theme: "Dark".into(),
            AutoLaunchGame: false,
            Timing: TimingConfig::default(),
            VisionSidecar: VisionSidecarConfig::default(),
            Yolo: YoloConfig::default(),
            AutoCloseWhenDone: false,
            CloseGameOnComplete: false,
            PostCompletePowerAction: "none".into(),
            FileLogEnabled: true,
            MaxLogFiles: 10,
            LogRetentionDays: 7,
            FileLogLevel: "Debug".into(),
            ShowRuntimeLog: true,
            RuntimeLogFilter: "All".into(),
            HistoryLogFilter: "All".into(),
            Appearance: AppearanceConfig::default(),
            Audio: AudioConfig::default(),
            FrameDump: FrameDumpConfig::default(),
            Learning: LearningConfig::default(),
            Pad: PadConfig::default(),
            MyLeague: MyLeagueConfig::default(),
            PostMatchActivity: PostMatchActivityConfig::default(),
            Weekly: WeeklyConfig::default(),
            AiLadder: AiLadderConfig::default(),
            StudTraining: StudTrainingConfig::default(),
            CnWeekly: CnWeeklyConfig::default(),
            CnMyLeague: MyLeagueConfig::default(),
            CnGiftCode: CnGiftCodeConfig::default(),
            GamePaths: GamePathsConfig::default(),
            BackgroundParking: BackgroundParkingConfig::default(),
            DryRun: false,
            Notify: NotifyConfig::default(),
            Hotkey: HotkeyConfig::default(),
            Update: UpdateConfig::default(),
        }
    }
}

// 临时文件与目标在同一目录，写入失败时保留原文件。
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(name);
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

/// 一次模块运行的停止条件。两个维度相互独立，0 表示该维度不限。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatchLimits {
    pub matches: u64,
    pub key_matches: u64,
}

impl AppConfig {
    pub fn match_limits(&self, module: &str) -> MatchLimits {
        use crate::catalog::ids;
        let (matches, key_matches) = match module {
            ids::INTL_LEAGUE => (self.MyLeague.StopAfterMatches, self.MyLeague.StopAfterKeyMatches),
            ids::CN_MY_LEAGUE => (self.CnMyLeague.StopAfterMatches, self.CnMyLeague.StopAfterKeyMatches),
            ids::INTL_WEEKLY => (self.Weekly.StopAfterMatches, 0),
            ids::CN_WEEKLY => (self.CnWeekly.StopAfterMatches, 0),
            ids::INTL_LADDER => (self.AiLadder.StopAfterMatches, 0),
            _ => (0, 0),
        };
        MatchLimits {
            matches: matches.max(0) as u64,
            key_matches: key_matches.max(0) as u64,
        }
    }

    pub fn export_sanitized_json(&self) -> std::io::Result<String> {
        use serde_json::Value;
        fn scrub(value: &mut Value) {
            match value {
                Value::Object(map) => {
                    for (key, child) in map {
                        let key = key.to_ascii_lowercase().replace(['_', '-'], "");
                        if ["webhook", "token", "secret", "password", "apikey", "credential",
                            "authorization", "privatekey", "cookie", "endpoint", "baseurl"]
                            .iter().any(|part| key.contains(part))
                        {
                            *child = Value::String(String::new());
                        } else {
                            scrub(child);
                        }
                    }
                }
                Value::Array(items) => items.iter_mut().for_each(scrub),
                _ => {}
            }
        }
        let mut value = serde_json::to_value(self)?;
        scrub(&mut value);
        Ok(serde_json::to_string_pretty(&value)?)
    }

    pub fn import_with_backup(config_path: &Path, incoming_json: &str) -> std::io::Result<Self> {
        use std::{fs, io};
        let mut cfg: Self = serde_json::from_str(incoming_json)?;
        cfg.pad_validate();
        let bytes = serde_json::to_vec_pretty(&cfg)?;
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::read(config_path) {
            Ok(original) => {
                let mut backup = config_path.as_os_str().to_owned();
                backup.push(".bak");
                atomic_write(Path::new(&backup), &original)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        atomic_write(config_path, &bytes)?;
        Ok(cfg)
    }

    /// 配置目录：与正式版同口径（exe 旁 `data\`），但测试版用独立子目录，
    /// 绝不覆盖正式版的 `data\config.json`。
    pub fn beta_data_dir(exe_dir: &Path) -> PathBuf {
        exe_dir.join("data-beta")
    }

    pub fn config_path(exe_dir: &Path) -> PathBuf {
        Self::beta_data_dir(exe_dir).join("config.json")
    }

    /// 对应 C# `AppConfig.Load`：读不到/损坏 → 默认值；损坏文件改名 `.bad` 留档。
    pub fn load(exe_dir: &Path) -> (Self, Option<String>) {
        let path = Self::config_path(exe_dir);
        let mut warning = None;
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<AppConfig>(&text) {
                Ok(mut cfg) => {
                    if !text.contains("\"SchemaVersion\"") {
                        cfg.SchemaVersion = 1;
                    }
                    // 旧版未暴露在 UI 中的默认加载宽限为 120 秒，现统一升级为 300 秒（5 分钟）；
                    // 用户若手工改过其他自定义值则保持不动。
                    if cfg.Timing.LoadingTimeoutS == 120 {
                        cfg.Timing.LoadingTimeoutS = 300;
                    }
                    cfg.Pad.Backend = cfg.Pad.Backend.normalize();
                    cfg.pad_validate();
                    return (cfg, None);
                }
                Err(err) => {
                    let bad = path.with_extension("json.bad");
                    let _ = std::fs::rename(&path, &bad);
                    warning = Some(format!("配置损坏已留档（{err}），本次使用默认值"));
                }
            }
        }
        (Self::default(), warning)
    }

    pub fn save(&self, exe_dir: &Path) -> Result<(), String> {
        let dir = Self::beta_data_dir(exe_dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建配置目录失败：{e}"))?;
        let path = Self::config_path(exe_dir);
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化配置失败：{e}"))?;
        std::fs::write(&tmp, text).map_err(|e| format!("写配置失败：{e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("替换配置失败：{e}"))?;
        Ok(())
    }

    fn pad_validate(&mut self) {
        if self.Timing.IdleTapMinMs > self.Timing.IdleTapMaxMs {
            std::mem::swap(&mut self.Timing.IdleTapMinMs, &mut self.Timing.IdleTapMaxMs);
        }
        if !DIFFICULTIES.contains(&self.MyLeague.Difficulty.as_str()) {
            self.MyLeague.Difficulty = "新手".into();
        }
        if !DIFFICULTIES.contains(&self.CnWeekly.Difficulty.as_str()) {
            self.CnWeekly.Difficulty = "标准".into();
        }
        if !DIFFICULTIES.contains(&self.CnMyLeague.Difficulty.as_str()) {
            self.CnMyLeague.Difficulty = "新手".into();
        }
        if !EVENT_LEVELS.contains(&self.Weekly.EventLevel.as_str()) {
            self.Weekly.EventLevel = "传奇".into();
        }
        if !EXP_BOOST_LEVELS.contains(&self.MyLeague.ExpBoostLevel.as_str()) {
            self.MyLeague.ExpBoostLevel = "2x".into();
        }
        if !CONDITION_LEVELS.contains(&self.MyLeague.ConditionLevel.as_str()) {
            self.MyLeague.ConditionLevel = "普通+".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_defaults_and_safe_export() {
        let mut cfg: AppConfig = serde_json::from_str("{}").unwrap();
        assert!(!cfg.CloseGameOnComplete);
        assert_eq!(cfg.PostCompletePowerAction, "none");
        cfg.Notify.WebhookUrl = "private-token".into();
        cfg.Update.PrimaryBaseUrl = "https://example.org/?token=private-token".into();
        let json = cfg.export_sanitized_json().unwrap();
        assert!(!json.contains("private-token"));
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(back.Notify.WebhookUrl.is_empty());
        assert_eq!(back.Hotkey, cfg.Hotkey);
        assert_eq!(cfg.Notify.WebhookUrl, "private-token");
    }

    #[test]
    fn import_validates_before_backup() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("ebot-import-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("config.json");
        let backup = dir.join("config.json.bak");
        fs::write(&path, "{}").unwrap();
        assert!(AppConfig::import_with_backup(&path, "{").is_err());
        assert!(!backup.exists());
        let cfg = AppConfig::import_with_backup(&path,
            r#"{"CloseGameOnComplete":true,"PostCompletePowerAction":"sleep"}"#).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{}");
        assert!(cfg.CloseGameOnComplete);
        assert_eq!(cfg.PostCompletePowerAction, "sleep");
        assert_eq!(serde_json::from_slice::<AppConfig>(&fs::read(&path).unwrap()).unwrap(), cfg);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn defaults_match_csharp() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.Timing.IdleTapMinMs, 1000);
        assert_eq!(cfg.Timing.IdleTapMaxMs, 4000);
        assert!(cfg.Timing.HumanPacingEnabled);
        assert_eq!(cfg.Pad.Backend, PadBackendKind::XInputProxy);
        assert!(!cfg.Pad.VigemHidePhysical);
        assert_eq!(cfg.MyLeague.Difficulty, "新手");
        assert_eq!(cfg.Weekly.EventLevel, "传奇");
        assert_eq!(cfg.CnWeekly.Difficulty, "标准");
        assert_eq!(cfg.StudTraining.BuyOutfieldCount, 1);
        assert_eq!(cfg.SchemaVersion, CURRENT_SCHEMA_VERSION);
    }

    #[test]
    fn json_roundtrip_preserves_pascal_case_keys() {
        let cfg = AppConfig::default();
        let text = serde_json::to_string(&cfg).unwrap();
        assert!(text.contains("\"IdleTapMinMs\""));
        assert!(text.contains("\"AfterCompleteModule\""));
        let back: AppConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn partial_json_fills_defaults() {
        let text = r#"{"Timing":{"IdleTapMinMs":500},"MyLeague":{"Difficulty":"职业"}}"#;
        let cfg: AppConfig = serde_json::from_str(text).unwrap();
        assert_eq!(cfg.Timing.IdleTapMinMs, 500);
        assert_eq!(cfg.Timing.IdleTapMaxMs, 4000);
        assert_eq!(cfg.MyLeague.Difficulty, "职业");
        assert_eq!(cfg.Weekly.EventLevel, "传奇");
    }

    #[test]
    fn invalid_enums_fall_back() {
        let text = r#"{"Pad":{"Backend":"HIDMaestro"}}"#;
        let cfg: Result<AppConfig, _> = serde_json::from_str(text);
        assert!(cfg.is_err(), "未知枚举值应报错而非静默吞掉");
    }

    #[test]
    fn try_parse_seconds_rules() {
        assert_eq!(try_parse_seconds("1", "4"), Ok((1000, 4000)));
        assert_eq!(try_parse_seconds("0.1", "4").unwrap_err(), "最小不能小于 0.2 秒");
        assert_eq!(try_parse_seconds("1", "31").unwrap_err(), "最大不能大于 30 秒");
        assert_eq!(try_parse_seconds("5", "4").unwrap_err(), "最小不能大于最大");
        assert_eq!(try_parse_seconds("abc", "4").unwrap_err(), "请输入有效数字");
    }

    #[test]
    fn load_missing_returns_default() {
        let dir = std::env::temp_dir().join(format!("beta-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (cfg, warn) = AppConfig::load(&dir);
        assert_eq!(cfg, AppConfig::default());
        assert_eq!(cfg.Timing.LoadingTimeoutS, 300);
        assert!(warn.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_migrates_legacy_loading_timeout_120_to_300_and_preserves_custom() {
        let dir = std::env::temp_dir().join(format!("beta-cfg-loading-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg_path = AppConfig::config_path(&dir);
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();

        std::fs::write(&cfg_path, r#"{"Timing":{"LoadingTimeoutS":120}}"#).unwrap();
        let (cfg, warn) = AppConfig::load(&dir);
        assert!(warn.is_none());
        assert_eq!(cfg.Timing.LoadingTimeoutS, 300);

        std::fs::write(&cfg_path, r#"{"Timing":{"LoadingTimeoutS":180}}"#).unwrap();
        let (cfg_custom, warn2) = AppConfig::load(&dir);
        assert!(warn2.is_none());
        assert_eq!(cfg_custom.Timing.LoadingTimeoutS, 180);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_then_load_roundtrip_in_beta_dir() {
        let dir = std::env::temp_dir().join(format!("beta-cfg-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = AppConfig::default();
        cfg.Timing.IdleTapMinMs = 777;
        cfg.save(&dir).unwrap();
        assert!(dir.join("data-beta").join("config.json").exists());
        let (back, _) = AppConfig::load(&dir);
        assert_eq!(back.Timing.IdleTapMinMs, 777);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_quarantined() {
        let dir = std::env::temp_dir().join(format!("beta-cfg-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("data-beta");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("config.json"), "{ not json").unwrap();
        let (cfg, warn) = AppConfig::load(&dir);
        assert_eq!(cfg, AppConfig::default());
        assert!(warn.is_some());
        assert!(data.join("config.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
