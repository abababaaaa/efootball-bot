//! 连续时序回放、历史事故回归与 A/B 决策对比引擎（第五阶段：持续学习与验证体系）。
//!
//! # 为什么需要连续时序回放
//!
//! 单张静态截图只能检查「这一帧的分类」，测不出状态机在真实时间轴上的行为：
//! - 动作后等待、旧帧过滤、转场动画是否误消耗重试次数；
//! - 切页计划撤销、购买确认核验、动态路径重规划是否按预期收敛；
//! - 异常卡死后是否按预算停机且不误点危险区（如 `Y 精彩回放` / `付款确认`）。
//!
//! 本模块直接驱动真实的 [`Engine`] + 真实模块大脑（`ModuleBrain`）按时间序列回放，
//! 并支持导出可复现的 `.seq.json` 事故现场包与跨版本 A/B 基线对比。

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{
    ActionKind, DetBox, DetClass, Engine, EngineConfig, EngineIo, EngineStats, LoopOutcome,
    ModuleBrain, Observation, OcrSnapshot, OcrSnapshotWord, Screen,
};

pub const SEQUENCE_VERSION: u32 = 1;
const MAX_INCIDENT_FILES: usize = 32;

/// 序列化用 OCR 词项（中心归一化坐标）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SequenceWord {
    pub text: String,
    pub x: f64,
    pub y: f64,
    #[serde(default = "default_word_w")]
    pub w: f64,
    #[serde(default = "default_word_h")]
    pub h: f64,
}

fn default_word_w() -> f64 {
    0.10
}
fn default_word_h() -> f64 {
    0.04
}

impl From<&OcrSnapshotWord> for SequenceWord {
    fn from(w: &OcrSnapshotWord) -> Self {
        Self {
            text: w.text.clone(),
            x: w.x,
            y: w.y,
            w: w.w,
            h: w.h,
        }
    }
}

/// 序列化用 YOLO 检测框（左上角归一化坐标）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SequenceDet {
    pub class: String,
    pub score: f32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl From<&DetBox> for SequenceDet {
    fn from(d: &DetBox) -> Self {
        Self {
            class: det_class_name(d.class).to_string(),
            score: d.score,
            x: d.x,
            y: d.y,
            w: d.w,
            h: d.h,
        }
    }
}

/// 单个时间点的观测帧。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SequenceFrame {
    pub at_ms: u64,
    /// `Screen` 枚举名（如 `"FullTime"`）或中文标签（如 `"全场结束"`）。
    pub screen: String,
    #[serde(default)]
    pub words: Vec<SequenceWord>,
    #[serde(default)]
    pub dets: Vec<SequenceDet>,
    #[serde(default)]
    pub ui_hash: Option<u64>,
    #[serde(default)]
    pub blind: bool,
    #[serde(default)]
    pub weak_fallback: bool,
    #[serde(default = "default_score")]
    pub score: f64,
}

fn default_score() -> f64 {
    0.95
}

/// 回归断言：每条失败都会产出清晰的诊断信息。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SequenceExpect {
    /// 严禁发出的手柄动作名（如 `"Confirm"`, `"UpConfirm"`）。
    #[serde(default)]
    pub forbid_actions: Vec<String>,
    /// 严禁落入的归一化点击矩形 `[x0, y0, x1, y1]`（如精彩回放按钮区域）。
    #[serde(default)]
    pub forbid_click_regions: Vec<[f64; 4]>,
    /// 要求至少有一次点击落在该矩形 `[x0, y0, x1, y1]` 内。
    #[serde(default)]
    pub require_click_in_region: Option<[f64; 4]>,
    /// 要求动作序列以前缀开头（如 `["Next", "Confirm"]`）。
    #[serde(default)]
    pub require_actions_prefix: Vec<String>,
    #[serde(default)]
    pub min_actions: Option<usize>,
    #[serde(default)]
    pub max_actions: Option<usize>,
    #[serde(default)]
    pub max_clicks: Option<usize>,
    #[serde(default)]
    pub require_halted: Option<bool>,
}

/// 可落盘、可回放的时序回归案例 / 事故现场包。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SequenceCase {
    pub version: u32,
    pub name: String,
    pub module: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub fault_reason: Option<String>,
    pub frames: Vec<SequenceFrame>,
    #[serde(default)]
    pub expect: SequenceExpect,
}

/// 单条案例执行后的完整决策轨迹与断言结论（可用于保存/对比 A/B 基线）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SequenceRun {
    pub name: String,
    pub module: String,
    pub frames_run: usize,
    pub actions: Vec<String>,
    pub clicks: Vec<[f64; 2]>,
    pub halted: bool,
    pub stop_reason: Option<String>,
    pub passed: bool,
    pub failures: Vec<String>,
}

/// 基线与当前版本之间的单案例决策差异。
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceDiff {
    pub name: String,
    pub details: Vec<String>,
}

pub fn screen_name(s: Screen) -> &'static str {
    match s {
        Screen::Unknown => "Unknown",
        Screen::MainMenu => "MainMenu",
        Screen::MatchHub => "MatchHub",
        Screen::ItemList => "ItemList",
        Screen::HasConfirm => "HasConfirm",
        Screen::LeaguePage => "LeaguePage",
        Screen::InMatch => "InMatch",
        Screen::FullTime => "FullTime",
        Screen::PointsPage => "PointsPage",
        Screen::PurchaseDialog => "PurchaseDialog",
        Screen::DifficultyPage => "DifficultyPage",
        Screen::LeagueSquadPage => "LeagueSquadPage",
        Screen::KeyMatchDialog => "KeyMatchDialog",
        Screen::MatchStartPage => "MatchStartPage",
        Screen::TitleScreen => "TitleScreen",
        Screen::LeagueInfoPage => "LeagueInfoPage",
        Screen::CnMatchPause => "CnMatchPause",
        Screen::BootSplash => "BootSplash",
        Screen::GachaPage => "GachaPage",
        Screen::PaymentConfirmDialog => "PaymentConfirmDialog",
        Screen::NotLoggedIn => "NotLoggedIn",
        Screen::AnnouncementPage => "AnnouncementPage",
        Screen::MatchHistory => "MatchHistory",
        Screen::CampaignGridPage => "CampaignGridPage",
        Screen::CnWeeklyPage => "CnWeeklyPage",
        Screen::Loading => "Loading",
    }
}

pub fn screen_from_name(name: &str) -> Screen {
    let all = [
        Screen::Unknown,
        Screen::MainMenu,
        Screen::MatchHub,
        Screen::ItemList,
        Screen::HasConfirm,
        Screen::LeaguePage,
        Screen::InMatch,
        Screen::FullTime,
        Screen::PointsPage,
        Screen::PurchaseDialog,
        Screen::DifficultyPage,
        Screen::LeagueSquadPage,
        Screen::KeyMatchDialog,
        Screen::MatchStartPage,
        Screen::TitleScreen,
        Screen::LeagueInfoPage,
        Screen::CnMatchPause,
        Screen::BootSplash,
        Screen::GachaPage,
        Screen::PaymentConfirmDialog,
        Screen::NotLoggedIn,
        Screen::AnnouncementPage,
        Screen::MatchHistory,
        Screen::CampaignGridPage,
        Screen::CnWeeklyPage,
        Screen::Loading,
    ];
    let trimmed = name.trim();
    all.into_iter()
        .find(|&s| screen_name(s).eq_ignore_ascii_case(trimmed) || s.label() == trimmed)
        .unwrap_or(Screen::Unknown)
}

pub fn det_class_name(c: DetClass) -> &'static str {
    match c {
        DetClass::PlayerCard => "player_card",
        DetClass::BtnBack => "btn_back",
        DetClass::BtnConfirm => "btn_confirm",
        DetClass::CoinBar => "coin_bar",
        DetClass::MainMenu => "main_menu",
        DetClass::ItemRow => "item_row",
        DetClass::FocusRing => "focus_ring",
        DetClass::CheckMark => "check_mark",
        DetClass::LockIcon => "lock_icon",
        DetClass::RedDot => "red_dot",
        DetClass::DialogBox => "dialog_box",
        DetClass::KeyPrompt => "key_prompt",
    }
}

pub fn det_class_from_name(name: &str) -> Option<DetClass> {
    let norm = name.trim().to_ascii_lowercase().replace('_', "");
    match norm.as_str() {
        "playercard" => Some(DetClass::PlayerCard),
        "btnback" => Some(DetClass::BtnBack),
        "btnconfirm" => Some(DetClass::BtnConfirm),
        "coinbar" => Some(DetClass::CoinBar),
        "mainmenu" => Some(DetClass::MainMenu),
        "itemrow" => Some(DetClass::ItemRow),
        "focusring" => Some(DetClass::FocusRing),
        "checkmark" => Some(DetClass::CheckMark),
        "lockicon" => Some(DetClass::LockIcon),
        "reddot" => Some(DetClass::RedDot),
        "dialogbox" => Some(DetClass::DialogBox),
        "keyprompt" => Some(DetClass::KeyPrompt),
        _ => None,
    }
}

struct SeqIo {
    frames: Vec<SequenceFrame>,
    cursor: usize,
    seq: u64,
    now: u64,
    current_dets: Vec<DetBox>,
    actions: Vec<String>,
    clicks: Vec<[f64; 2]>,
}

impl SeqIo {
    fn new(frames: Vec<SequenceFrame>) -> Self {
        let now = frames.first().map_or(0, |f| f.at_ms);
        Self {
            frames,
            cursor: 0,
            seq: 0,
            now,
            current_dets: Vec::new(),
            actions: Vec::new(),
            clicks: Vec::new(),
        }
    }

    fn current(&self) -> Option<&SequenceFrame> {
        let idx = self.cursor.saturating_sub(1);
        self.frames.get(idx)
    }
}

impl EngineIo for SeqIo {
    fn observe(&mut self) -> anyhow::Result<Observation> {
        let idx = self.cursor.min(self.frames.len().saturating_sub(1));
        self.cursor = (self.cursor + 1).min(self.frames.len());
        self.seq += 1;
        let f = &self.frames[idx];
        self.now = f.at_ms;
        self.current_dets = f
            .dets
            .iter()
            .filter_map(|d| {
                Some(DetBox {
                    class: det_class_from_name(&d.class)?,
                    score: d.score,
                    x: d.x,
                    y: d.y,
                    w: d.w,
                    h: d.h,
                })
            })
            .collect();
        Ok(Observation {
            screen: screen_from_name(&f.screen),
            score: f.score,
            evidence: f.screen.clone(),
            words: f.words.len(),
            dets: self.current_dets.len(),
            blind: f.blind,
            hold: None,
            frame_seq: self.seq,
            ui_hash: f.ui_hash,
            weak_fallback: f.weak_fallback,
            key_match_hint: false,
        })
    }

    fn liveness_signature(&mut self) -> Option<String> {
        let f = self.current()?;
        let mut sig = String::with_capacity(64);
        sig.push_str(&f.screen);
        for w in &f.words {
            sig.push('|');
            sig.push_str(&w.text);
        }
        Some(sig)
    }

    fn frame_time_ms(&self) -> Option<u64> {
        Some(self.now)
    }

    fn clock_ms(&self) -> Option<u64> {
        Some(self.now)
    }

    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn tap(&mut self, action: ActionKind, _hold_ms: u32) -> anyhow::Result<()> {
        self.actions.push(format!("{action:?}"));
        Ok(())
    }

    fn click_norm(&mut self, x: f64, y: f64, _hold_ms: u32) -> anyhow::Result<()> {
        self.clicks.push([x, y]);
        Ok(())
    }

    fn det_boxes(&self) -> &[DetBox] {
        &self.current_dets
    }

    fn ocr_result(&mut self) -> Option<OcrSnapshot> {
        let f = self.current()?;
        Some(OcrSnapshot {
            words: f
                .words
                .iter()
                .map(|w| OcrSnapshotWord {
                    text: w.text.clone(),
                    x: w.x,
                    y: w.y,
                    w: w.w,
                    h: w.h,
                })
                .collect(),
            width: 1280,
            height: 720,
        })
    }

    fn log(&mut self, _level: &str, _message: &str) {}
    fn report_stats(&mut self, _stats: &EngineStats) {}
}

/// 用真实 [`Engine`] + 模块大脑执行单条时序回放案例并校验全部断言。
pub fn run_case(case: &SequenceCase, brain: Option<Box<dyn ModuleBrain>>) -> SequenceRun {
    if case.frames.is_empty() {
        return SequenceRun {
            name: case.name.clone(),
            module: case.module.clone(),
            frames_run: 0,
            actions: Vec::new(),
            clicks: Vec::new(),
            halted: false,
            stop_reason: None,
            passed: false,
            failures: vec!["案例不含任何帧".into()],
        };
    }

    let mut engine = Engine::new(
        SeqIo::new(case.frames.clone()),
        EngineConfig {
            ocr_interval_ms: 0,
            ..Default::default()
        },
    );
    if let Some(b) = brain {
        engine.set_brain(b);
    }
    if let Err(e) = engine.start(&case.module, None) {
        return SequenceRun {
            name: case.name.clone(),
            module: case.module.clone(),
            frames_run: 0,
            actions: Vec::new(),
            clicks: Vec::new(),
            halted: true,
            stop_reason: Some(e.clone()),
            passed: false,
            failures: vec![format!("启动引擎失败：{e}")],
        };
    }

    let mut frames_run = 0usize;
    let mut stop_reason = None;
    for i in 0..case.frames.len() {
        engine.io_mut().now = case.frames[i].at_ms;
        frames_run += 1;
        match engine.step() {
            LoopOutcome::Continue => {}
            LoopOutcome::Completed(r) | LoopOutcome::Failed(r) => {
                stop_reason = Some(r);
                break;
            }
        }
    }

    let halted = engine.is_halted();
    let actions = engine.io_mut().actions.clone();
    let clicks = engine.io_mut().clicks.clone();
    let failures = evaluate_expect(&case.expect, &actions, &clicks, halted);

    SequenceRun {
        name: case.name.clone(),
        module: case.module.clone(),
        frames_run,
        actions,
        clicks,
        halted,
        stop_reason,
        passed: failures.is_empty(),
        failures,
    }
}

fn evaluate_expect(
    exp: &SequenceExpect,
    actions: &[String],
    clicks: &[[f64; 2]],
    halted: bool,
) -> Vec<String> {
    let mut failures = Vec::new();
    for bad in &exp.forbid_actions {
        if actions.iter().any(|a| a.eq_ignore_ascii_case(bad)) {
            failures.push(format!("发出了禁止动作 {bad}（实际：{actions:?}）"));
        }
    }
    for &[x0, y0, x1, y1] in &exp.forbid_click_regions {
        for &[cx, cy] in clicks {
            if cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1 {
                failures.push(format!(
                    "点击 ({cx:.3},{cy:.3}) 落入禁止区域 [{x0:.2},{y0:.2},{x1:.2},{y1:.2}]"
                ));
            }
        }
    }
    if let Some([x0, y0, x1, y1]) = exp.require_click_in_region {
        let hit = clicks
            .iter()
            .any(|&[cx, cy]| cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1);
        if !hit {
            failures.push(format!(
                "未在要求区域 [{x0:.2},{y0:.2},{x1:.2},{y1:.2}] 内产生点击（实际：{clicks:?}）"
            ));
        }
    }
    if !exp.require_actions_prefix.is_empty() {
        let ok = actions.len() >= exp.require_actions_prefix.len()
            && actions
                .iter()
                .zip(&exp.require_actions_prefix)
                .all(|(a, b)| a.eq_ignore_ascii_case(b));
        if !ok {
            failures.push(format!(
                "动作前缀不匹配：期望 {:?}，实际 {:?}",
                exp.require_actions_prefix, actions
            ));
        }
    }
    if let Some(min) = exp.min_actions {
        if actions.len() < min {
            failures.push(format!("动作数 {} 低于下限 {min}", actions.len()));
        }
    }
    if let Some(max) = exp.max_actions {
        if actions.len() > max {
            failures.push(format!("动作数 {} 超过上限 {max}（实际：{actions:?}）", actions.len()));
        }
    }
    if let Some(max_c) = exp.max_clicks {
        if clicks.len() > max_c {
            failures.push(format!("点击数 {} 超过上限 {max_c}（实际：{clicks:?}）", clicks.len()));
        }
    }
    if let Some(want_halt) = exp.require_halted {
        if halted != want_halt {
            failures.push(format!("停机状态不符：期望 halted={want_halt}，实际 {halted}"));
        }
    }
    failures
}

/// A/B 决策对比：对比基线与当前版本的动作序列、点击坐标（> 0.01 漂移）及停机结论。
pub fn diff_runs(baseline: &[SequenceRun], current: &[SequenceRun]) -> Vec<SequenceDiff> {
    let mut diffs = Vec::new();
    for cur in current {
        let Some(base) = baseline.iter().find(|b| b.name == cur.name) else {
            diffs.push(SequenceDiff {
                name: cur.name.clone(),
                details: vec!["新增回归案例（基线中不存在）".into()],
            });
            continue;
        };
        let mut details = Vec::new();
        if base.actions != cur.actions {
            details.push(format!("动作变化：{:?} → {:?}", base.actions, cur.actions));
        }
        let clicks_differ = base.clicks.len() != cur.clicks.len()
            || base
                .clicks
                .iter()
                .zip(&cur.clicks)
                .any(|(a, b)| (a[0] - b[0]).abs() > 0.01 || (a[1] - b[1]).abs() > 0.01);
        if clicks_differ {
            details.push(format!("点击变化：{:?} → {:?}", base.clicks, cur.clicks));
        }
        if base.halted != cur.halted {
            details.push(format!("停机状态变化：{} → {}", base.halted, cur.halted));
        }
        if base.passed != cur.passed {
            details.push(format!("断言状态变化：{} → {}", base.passed, cur.passed));
        }
        if !details.is_empty() {
            diffs.push(SequenceDiff {
                name: cur.name.clone(),
                details,
            });
        }
    }
    diffs
}

/// 原子写入事故现场包 `.seq.json` 并自动清理最旧文件（最多保留 32 份）。
pub fn export_incident(dir: &Path, case: &SequenceCase) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(dir)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let tag: String = case
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(32)
        .collect();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let final_path = dir.join(format!("incident-{ts}-{seq}-{tag}.seq.json"));
    let tmp_path = dir.join(format!(".incident-{}-{seq}.tmp", std::process::id()));
    let bytes = serde_json::to_vec_pretty(case)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut file = File::options().create_new(true).write(true).open(&tmp_path)?;
    if let Err(e) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    prune_old_incidents(dir);
    Ok(final_path)
}

fn prune_old_incidents(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".seq.json")))
        .collect();
    if files.len() <= MAX_INCIDENT_FILES {
        return;
    }
    files.sort();
    for old in &files[..files.len() - MAX_INCIDENT_FILES] {
        let _ = fs::remove_file(old);
    }
}

/// 从单个 `.seq.json` 文件或目录加载全部时序回归案例。
pub fn load_cases_from_path(path: &Path) -> io::Result<Vec<SequenceCase>> {
    let mut files = Vec::new();
    if path.is_file() {
        files.push(path.to_path_buf());
    } else if path.is_dir() {
        for entry in fs::read_dir(path)?.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".seq.json"))
            {
                files.push(p);
            }
        }
        files.sort();
    } else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "路径不存在"));
    }

    let mut out = Vec::with_capacity(files.len());
    for file in files {
        let raw = fs::read_to_string(&file)?;
        let case: SequenceCase = serde_json::from_str(&raw)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", file.display())))?;
        if case.version != SEQUENCE_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: 不支持的案例版本 {}", file.display(), case.version),
            ));
        }
        out.push(case);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_runner_verifies_multi_hop_dynamic_escape_and_ab_diff() {
        let case = SequenceCase {
            version: SEQUENCE_VERSION,
            name: "cn_weekly_itemlist_escape".into(),
            module: bot_core::catalog::ids::CN_WEEKLY.into(),
            description: "周活动误入物品列表，动态规划多跳退出".into(),
            fault_reason: None,
            frames: vec![
                SequenceFrame { at_ms: 100, screen: "ItemList".into(), words: vec![], dets: vec![], ui_hash: Some(1), blind: false, weak_fallback: false, score: 0.95 },
                SequenceFrame { at_ms: 500, screen: "PointsPage".into(), words: vec![], dets: vec![], ui_hash: Some(2), blind: false, weak_fallback: false, score: 0.95 },
                SequenceFrame { at_ms: 900, screen: "GachaPage".into(), words: vec![], dets: vec![], ui_hash: Some(3), blind: false, weak_fallback: false, score: 0.95 },
                SequenceFrame { at_ms: 1300, screen: "AnnouncementPage".into(), words: vec![], dets: vec![], ui_hash: Some(4), blind: false, weak_fallback: false, score: 0.95 },
            ],
            expect: SequenceExpect {
                forbid_actions: vec!["Confirm".into(), "UpConfirm".into()],
                require_actions_prefix: vec!["Back".into(), "Back".into(), "Back".into(), "Back".into()],
                max_clicks: Some(0),
                require_halted: Some(false),
                ..Default::default()
            },
        };
        let run = run_case(&case, None);
        assert!(run.passed, "failures: {:?}", run.failures);
        assert_eq!(run.actions, vec!["Back", "Back", "Back", "Back"]);

        // A/B 对比：完全一致时无差异；动作变化时立即报告。
        assert!(diff_runs(&[run.clone()], &[run.clone()]).is_empty());
        let mut changed = run.clone();
        changed.actions.push("Confirm".into());
        let diffs = diff_runs(&[run], &[changed]);
        assert_eq!(diffs.len(), 1);
        assert!(diffs[0].details[0].contains("动作变化"));
    }

    #[test]
    fn export_and_reload_incident_bundle_roundtrips() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "ebot-incident-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let case = SequenceCase {
            version: SEQUENCE_VERSION,
            name: "advance-stall".into(),
            module: bot_core::catalog::ids::CN_MY_LEAGUE.into(),
            description: "导出回环测试".into(),
            fault_reason: Some("整屏复核后仍未稳定".into()),
            frames: vec![SequenceFrame {
                at_ms: 300,
                screen: "FullTime".into(),
                words: vec![SequenceWord { text: "全场结束".into(), x: 0.5, y: 0.12, w: 0.15, h: 0.05 }],
                dets: vec![SequenceDet { class: "btn_confirm".into(), score: 0.9, x: 0.8, y: 0.9, w: 0.15, h: 0.06 }],
                ui_hash: Some(42),
                blind: false,
                weak_fallback: false,
                score: 0.95,
            }],
            expect: SequenceExpect::default(),
        };
        let saved = export_incident(&dir, &case)?;
        assert!(saved.is_file());
        let loaded = load_cases_from_path(&dir)?;
        assert_eq!(loaded, vec![case]);
        fs::remove_dir_all(&dir)
    }
}
