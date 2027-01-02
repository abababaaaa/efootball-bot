//! 国服「我的联赛」状态机（`CnMyLeagueScenario.cs` 的逐条移植）。
//!
//! ## 为什么不能和国际服共用一个状态机
//!
//! 国服客户端是手游移植的触屏前端，和国际服至少四处结构性不同，任何一处按国际服
//! 的写法走都会卡死：
//!
//! 1. **主页是页签 + 大卡**（推荐 / 比赛 / 签约 / 商店），我的联赛是「比赛」页签下的
//!    一张卡。国际服的主菜单是「下×5 → 磁贴定位 → 左×6 → 右×offset」的磁贴行，
//!    两种版式互不通用。国服的主页导航是固定边：
//!    上×2（进页签行）→ 左×4（回最左「推荐」）→ 右（「比赛」页签）→ 下（落天梯巅峰赛卡）
//!    → 右（我的联赛卡）→ A。
//! 2. **关键比赛有前置预告弹窗**，按钮是「确定 / 取消」而不是 OK，且**选中态是青色**
//!    （白色 255 只是按钮底色）。共享 `PopupBrain` 的「白底 = 焦点」规则在这里判反了，
//!    A 每轮都落在下方的「取消」上 —— 实机 2026-11-11 16:20:32 起连 60+ 轮零场次。
//! 3. **难度页有两个版本**：2026-10-18 旧版（无底行「取消/确认」，A = 勾选、RT = 确定）
//!    与 2026-11-04 起的新版（国际服同款底行，确认钮 = A 焦点）。只写一套配方必有一种
//!    版本开不了赛。
//! 4. **确认键印的是 RT**（2026-11-25 客户改版），A 退成兜底，网页层页面还要后台鼠标。
//!    这套阶梯在 [`crate::cn_advance`] 里，本模块只负责「什么时候按」。
//!
//! ## 反判据：天梯巅峰赛的兜底不能抢走联赛主页
//!
//! `PeakLadderBrain` 的「前往比赛 + 比赛记录」兜底与国服我的联赛主页**同构**（国服
//! 联赛主页的赛程入口就叫「比赛记录」，国际服才是「比赛记录 / 赛季纪录」两个词）。
//! 不分青红皂白地把它当天梯残留页 B 退，就是 2026-10-17 实机那次「进主页即被退回、
//! 永远开不了赛」。所以残留页判定必须先过 [`has_peak_ladder_evidence`]（「本周可参赛
//! 场次」或任意位置的「天梯巅峰赛」字样）。

use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;
use bot_vision::OcrResult;

use crate::cn_advance;
use crate::{check_stop, ModuleContext, Scenario, StepOutcome};

/// 引擎一拍的实际节流间隔（`OcrIntervalMs` 默认 900ms）。
const POLL_MS: u32 = 900;
const fn frames(ms: u32) -> u32 {
    ms.div_ceil(POLL_MS)
}

/// 主页导航连续失败几次后暂停。
const MAX_HOME_ATTEMPTS: u32 = 4;
/// 残留页 B 退连续失败几次后暂停。
const MAX_ESCAPE_ATTEMPTS: u32 = 6;
/// 卡死时的暂停时长（正式版 `return 8000`）。
const STUCK_PAUSE_MS: u32 = 8000;
/// 主页导航的等待时长（正式版 `return 3200`）。
const HOME_NAV_WAIT_MS: u32 = 3200;
/// 残留页 B 退的等待时长（正式版 `return 2400`）。
const BACK_WAIT_MS: u32 = 2400;
/// 关键比赛弹窗每一招的等待时长（正式版 `return 2600`）。
const POPUP_WAIT_MS: u32 = 2600;
/// 关键比赛弹窗的阶梯长度：九轮全败就停止并提示手动开赛，绝不无限空按。
pub const KEY_MATCH_ROUNDS: u32 = 9;
/// 旧版难度页在无进展时最多试几轮（正式版 `_diffAttempts > 6`）。
const MAX_LEGACY_DIFF_ATTEMPTS: u32 = 6;
/// 新版难度页最多试几轮（正式版 `_diffRound > 9`）。
const MAX_MODERN_DIFF_ROUNDS: u32 = 9;
/// 新版难度页的 B 逃生轮次（正式版 `DifficultyLegPlan` 返回 null 的两轮）。
const MODERN_DIFF_BACK_ROUNDS: [u32; 2] = [4, 7];
/// 确认页连续多少轮无进展就 B 退出自愈（正式版 `streak >= 12 && (streak - 12) % 5 == 0`）。
const STUCK_CONFIRM_STREAK: u32 = 12;

/// 国服主页导航序列：上×2 归位页签行 → 左×4 回最左「推荐」→ 右进「比赛」页签
/// → 下（落中列「天梯巅峰赛」卡）→ 右（到右列上「我的联赛」卡）→ A。
pub const HOME_NAV: [ActionKind; 10] = [
    ActionKind::Up,
    ActionKind::Up,
    ActionKind::Left,
    ActionKind::Left,
    ActionKind::Left,
    ActionKind::Left,
    ActionKind::Right,
    ActionKind::Down,
    ActionKind::Right,
    ActionKind::Confirm,
];

/// 是否处于国服「我的联赛」主页（左上「前往比赛」+ 赛程表/兑换积分/赛季纪录/我的联赛积分，且非天梯页）。
pub fn is_cn_myleague_home(ocr: &OcrResult) -> bool {
    ocr.contains("前往比赛")
        && !has_peak_ladder_evidence(ocr)
        && (ocr.contains("赛程表")
            || ocr.contains("兑换积分")
            || ocr.contains("赛季纪录")
            || ocr.contains("我的联赛积分"))
}

/// 当前帧是否属于本模块的难度选择页（兼容 OCR 拆词「选择」「赛事等级」及关键比赛受限难度页）。
pub fn is_difficulty_page(ctx: &ModuleContext<'_>) -> bool {
    ctx.screen == Screen::DifficultyPage
        || ctx.ocr.joined_contains("选择赛事等级")
        || ctx.ocr.joined_contains("选择比赛难度")
        || ctx.ocr.joined_contains("赛事等级选项已受到限制")
}

/// 画面背景/正文是否包含国服「我的联赛」专属证据（用于区分半透明难度页与周活动残留难度页）。
fn has_league_overlay_evidence(ocr: &OcrResult) -> bool {
    ocr.joined_contains_any(&[
        "我的联赛", "赛程表", "兑换积分", "赛季纪录",
        "可赚取的我",
    ])
}

/// 画面是否包含周活动专属证据（用于识别从周活动残留难度页启动我的联赛的场景）。
fn has_weekly_event_evidence(ocr: &OcrResult) -> bool {
    ocr.joined_contains_any(&[
        "总活动积分",
        "胜场积分",
        "球员加分",
        "主要奖励",
        "通关奖励",
        "挑战清单",
        "晋级之路",
        "活动加成",
        "活动设置",
        "巡回活动",
    ])
}

/// 在我的联赛主页左上区域定位「前往比赛」按钮中心（找不到时返回 `None`，由调用方回退实机验证兜底坐标）。
fn find_go_match_point(ocr: &OcrResult) -> Option<(f64, f64)> {
    let mut best: Option<&bot_vision::OcrWord> = None;
    for w in &ocr.words {
        if w.x >= 0.45 || w.y >= 0.55 {
            continue;
        }
        if !w.norm().contains("前往比赛") {
            continue;
        }
        if best.is_none_or(|b| w.text.chars().count() < b.text.chars().count()) {
            best = Some(w);
        }
    }
    best.map(|w| (w.x, w.y))
}

/// 国服天梯巅峰赛的页级判据。只用于「别的模块残留页」，**不含主页底部那张卡**
/// （主界面底部「天梯巅峰赛」在 y≈0.79，天梯选择页的「天梯巅峰赛-手动/教练」在 y≈0.605，
/// 教练主页标题「教练天梯巅峰赛」在 y≈0.093 —— 三处都含这四个字，不能只看词存不存在）。
pub fn is_peak_ladder_mode_select(ocr: &OcrResult) -> bool {
    ocr.joined_contains("剩余时间") && ocr.contains("天梯巅峰赛")
}

/// 天梯活动主页：只认「前往比赛 + 比赛记录」，且必须另有天梯专属证据。
///
/// 缺了后面那半条判据，国服我的联赛主页（同样有「前往比赛」「比赛记录」）会被抢判成
/// 天梯主页并 B 退出去。
pub fn is_peak_ladder_activity_home(ocr: &OcrResult) -> bool {
    ocr.contains("前往比赛") && ocr.contains("比赛记录") && has_peak_ladder_evidence(ocr)
}

/// 参赛模式选择弹窗（「请选择参赛模式」/「单场比赛 + 连续比赛」）。
pub fn is_peak_ladder_mode_dialog(ocr: &OcrResult) -> bool {
    ocr.joined_contains("请选择参赛模式") || (ocr.contains("单场比赛") && ocr.contains("连续比赛"))
}

/// 帧内是否有天梯巅峰赛专属证据。
///
/// 照 C# `HasPeakLadderEvidence`：场次行「本周可参赛场次」或任意位置的「天梯巅峰赛」字样。
/// 二者皆无时，`PeakLadderBrain` 的 `ActivityHome` 只可能来自「前往比赛 + 比赛记录」兜底 ——
/// 那组词与国服我的联赛主页无法区分，不构成天梯证据。
pub fn has_peak_ladder_evidence(ocr: &OcrResult) -> bool {
    ocr.joined_contains("本周可参赛场次") || ocr.contains("天梯巅峰赛")
}

/// 当前帧是否国服主页（顶部页签行「推荐 / 签约 / 商店」同时可读）。
///
/// 用页签行而不是「有我的联赛卡」：后者在联赛主页、赛程表、赛后小结上都读得到。
pub fn is_cn_home(ocr: &OcrResult) -> bool {
    bot_vision::has_top_tabs(ocr)
}

/// 国服「关键比赛」预告弹窗判定（实机 2026-11-11 帧）。
///
/// 正文固定两段：「即将进行的是关键比赛」/「下一场比赛有固定的赛事等级。你将获得额外的
/// 我的联赛积分和经验值。」；按钮是「确定 / 取消」。主页与赛程表从不出现这两句，
/// 固定文案即可安全区分；整句漏读时用「关键比赛 + 中部有确定/取消 按钮词」兜底。
pub fn is_key_match_popup(ocr: &OcrResult) -> bool {
    if ocr.joined_contains_any(&[
        "选择赛事等级",
        "选择比赛难度",
        "你的赛事等级选项已受到限制",
        "赛事等级选项已受到限制",
    ]) || detect_difficulty_options(ocr).len() >= 2
    {
        return false;
    }
    if !ocr.joined_contains("关键比赛") && !ocr.joined_contains("重要比赛") {
        return false;
    }
    if ocr.joined_contains_any(&["即将进行的是关键比赛", "下一场比赛有固定的赛事等级"])
    {
        return true;
    }
    ocr.words.iter().any(|w| {
        w.y > 0.30
            && w.y < 0.92
            && w.x > 0.10
            && w.x < 0.90
            && (w.norm().contains("确定") || w.norm().contains("取消"))
    })
}

/// 弹窗「确定」按钮词（按钮带 y 0.30~0.92、x 0.10~0.90；同词多枚取字高最大者）。
pub fn find_key_match_confirm_word(ocr: &OcrResult) -> Option<(f64, f64)> {
    let mut best: Option<&bot_vision::OcrWord> = None;
    for w in &ocr.words {
        if !(w.y > 0.30 && w.y < 0.92 && w.x > 0.10 && w.x < 0.90) {
            continue;
        }
        let t = w.norm();
        let hit = t.contains("确定") || t.contains("確認") || t.contains("确认") || t.eq("OK");
        if !hit {
            continue;
        }
        if best.is_none_or(|b| w.h > b.h) {
            best = Some(w);
        }
    }
    best.map(|w| (w.x, w.y))
}

/// 难度页所有可读档位，按画面自上而下排序。
///
/// 关键比赛的受限难度页只出现高档位若干项（实机 P1：仅「超级球星 + 传奇」两项），
/// 所以落位一律按**当帧实际项数**算，不能写死七档。
pub fn detect_difficulty_options(ocr: &OcrResult) -> Vec<String> {
    const LEVELS: [&str; 7] = ["新手", "业余", "标准", "职业", "顶尖球员", "超级球星", "传奇"];
    let mut found: Vec<(String, f64)> = Vec::new();
    for name in LEVELS {
        if let Some(w) = ocr.words.iter().find(|w| w.norm().contains(name)) {
            found.push((name.to_string(), w.y));
        }
    }
    found.sort_by(|a, b| a.1.total_cmp(&b.1));
    found.into_iter().map(|(n, _)| n).collect()
}

/// 某个难度词在 OCR 里的 (中心 x, 中心 y, 宽, 高)。
fn level_word(ocr: &OcrResult, name: &str) -> Option<(f64, f64, f64, f64)> {
    ocr.words
        .iter()
        .find(|w| w.norm().contains(name))
        .map(|w| (w.x, w.y, w.w, w.h))
}

/// 蓝像素计数（共享给两套勾选探针）。
///
/// `xa..xb` / `ya..yb` 是归一化窗口，步进 2px（与正式版一致：4K 帧也不至于跑几十万次）。
fn count_blue(bgra: &[u8], w: u32, h: u32, xa: f64, xb: f64, ya: f64, yb: f64) -> u32 {
    let w = w as i64;
    let h = h as i64;
    let x0 = ((xa * w as f64) as i64).clamp(0, w);
    let x1 = ((xb * w as f64) as i64).clamp(0, w);
    let y0 = ((ya * h as f64) as i64).clamp(0, h);
    let y1 = ((yb * h as f64) as i64).clamp(0, h);
    let mut n = 0u32;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let i = ((y * w + x) * 4) as usize;
            if i + 3 < bgra.len() {
                let (b, g, r) = (bgra[i], bgra[i + 1], bgra[i + 2]);
                if b > 120 && b > g.saturating_add(40) && b > r.saturating_add(40) {
                    n += 1;
                }
            }
            x += 2;
        }
        y += 2;
    }
    n
}

/// 检测当前光标行的难度（难度词左右两侧 ±0.06 窗的蓝像素数，最大且 ≥20 才算）。
///
/// 旧版难度页专用：新版底行结构用 [`detect_checked_difficulty`]。
pub fn detect_selected_difficulty(
    frame: Option<(&[u8], u32, u32)>,
    ocr: &OcrResult,
) -> Option<String> {
    let (bgra, w, h) = frame?;
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let (mut best, mut best_blue) = (None::<String>, 0u32);
    for name in ["新手", "业余", "标准", "职业", "顶尖球员", "超级球星", "传奇"] {
        let Some((cx, cy, cw, _)) = level_word(ocr, name) else {
            continue;
        };
        let mut blue = 0u32;
        // 词左窗 + 词右窗
        blue += count_blue(bgra, w, h, cx - cw / 2.0 - 0.06, cx - cw / 2.0, cy - 0.03, cy + 0.03);
        blue += count_blue(bgra, w, h, cx + cw / 2.0, cx + cw / 2.0 + 0.06, cy - 0.03, cy + 0.03);
        if blue > best_blue {
            best_blue = blue;
            best = Some(name.to_string());
        }
    }
    if best_blue >= 20 {
        best
    } else {
        None
    }
}

/// 检测难度页当前勾选（✓）的档位 —— 新版难度页专用。
///
/// 校准窗（两张实机帧锁定回归）：x = 词左缘 `[-0.034, -0.004]`（只含勾图标；卡左边线在
/// -0.05 开外）、y = 词中心 ±0.016（勾与词同高；框横边线在 ±0.029）。实测勾行 22~24 票、
/// 其余行全 0，阈值取 12。
///
/// 为什么不用宽窗：宽窗会把光标行的蓝框描边一起扫进来，是否入带随捕获宽度漂移
/// （实机 2026-10-20 两帧：1280 宽帧光标行 0 票判定正确，1227 宽帧光标行 68 票压过
/// 勾行 22 票 —— 同一会话判定在勾行/光标行之间来回抖的根源）。
pub fn detect_checked_difficulty(
    frame: Option<(&[u8], u32, u32)>,
    ocr: &OcrResult,
) -> Option<String> {
    let (bgra, w, h) = frame?;
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let (mut best, mut best_blue) = (None::<String>, 0u32);
    for name in ["新手", "业余", "标准", "职业", "顶尖球员", "超级球星", "传奇"] {
        let Some((cx, cy, cw, _)) = level_word(ocr, name) else {
            continue;
        };
        let blue = count_blue(
            bgra,
            w,
            h,
            cx - cw / 2.0 - 0.034,
            cx - cw / 2.0 - 0.004,
            cy - 0.016,
            cy + 0.016,
        );
        if blue > best_blue {
            best_blue = blue;
            best = Some(name.to_string());
        }
    }
    if best_blue >= 12 {
        best
    } else {
        None
    }
}

/// 关键比赛：难度由游戏指定（受限页只出高档位），按默认直接确认，绝不导航改选。
pub fn respect_game_difficulty(next_match_is_key: bool, ocr: &OcrResult) -> bool {
    next_match_is_key || ocr.joined_contains("关键比赛")
}

/// 新版难度页的底行结构证据：「取消」「确认」两词同在页面底部（y > 0.85）且页内读出难度名。
///
/// 难度词证据是为了挡住兑换积分弹窗 / 购买弹窗（它们同样含「取消 + 确认」）——
/// 购买弹窗另有结构词分类器前置拦截，这里是双保险。
pub fn has_bottom_confirm_row(ocr: &OcrResult) -> bool {
    if !ocr.contains("取消") || !ocr.contains("确认") {
        return false;
    }
    let bottom = ocr
        .words
        .iter()
        .any(|w| (w.norm().contains("取消") || w.norm().contains("确认")) && w.y > 0.85);
    bottom && !detect_difficulty_options(ocr).is_empty()
}

/// 新版难度页的一条「确认腿」：先饱和上移到顶、再落到目标行、再右移到确认钮。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DifficultyLeg {
    pub up_first: bool,
    pub downs: u32,
    pub rights: u32,
}

/// 新版难度页的落位计划（round 自 1 起）。
///
/// - **第 1 轮只按确认**：对话框打开时光标可能直接落在「确认」上 —— 光标位置是游戏记忆的，
///   并非恒在列表第 1 行。确认已聚焦时一次就开赛；落在列表行上按确认是空操作，无副作用
///   （2026-10-21 实机视频）。
/// - 第 2 轮起重试腿：上×9 饱和回顶 → 下×10 饱和落底行 → 右×N（取消 → 确认）；
///   偶数轮右×2 防吞键。
/// - 第 4 / 7 轮返回 `None` = B 逃生（关对话框回主页重进，光标复位）。
/// - 超过 9 轮由调用方停止挂机（弹窗遮挡类，按腿无解）。
pub fn difficulty_leg_plan(round: u32) -> Option<DifficultyLeg> {
    if MODERN_DIFF_BACK_ROUNDS.contains(&round) {
        return None;
    }
    if round > MAX_MODERN_DIFF_ROUNDS {
        return None;
    }
    if round == 1 {
        return Some(DifficultyLeg { up_first: false, downs: 0, rights: 0 });
    }
    Some(DifficultyLeg {
        up_first: true,
        downs: 10,
        rights: if round.is_multiple_of(2) { 2 } else { 1 },
    })
}

/// 旧版难度页的落位规划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyDifficultyPlan {
    /// 饱和上移行数（一律取难度表长度：列表到头即停、不回绕）。
    pub up_strokes: u32,
    /// 落位后下移行数（按**难度表行号**而不是当帧检出的子集 —— 漏读一行就会错位一行）。
    pub down_strokes: u32,
    /// 落位后是否还需要按一次勾选。
    pub check_first: bool,
    pub summary: String,
}

/// 旧版难度页落位规划（纯函数）。
///
/// 光标起始位置未知 → 一律「上×难度表长度」饱和归位首行（列表到头即停，与全库饱和归位
/// 约定一致），再按难度表行号下移落位。目标名不在难度表 → `None`（绝不导航）。
pub fn plan_legacy_difficulty(selected: Option<&str>, wanted: &str) -> Option<LegacyDifficultyPlan> {
    const LEVELS: [&str; 7] = ["新手", "业余", "标准", "职业", "顶尖球员", "超级球星", "传奇"];
    let to = LEVELS.iter().position(|x| *x == wanted)?;
    let check = selected.is_some_and(|s| s != wanted && LEVELS.contains(&s));
    let summary = match selected {
        Some(s) if check => format!("{s} → {wanted}（第 {} 行）", to + 1),
        Some(s) if s == wanted => format!("已是 {wanted}（第 {} 行），落位后确认", to + 1),
        Some(s) => format!("当前 {s} 不在难度表，落位 {wanted}（第 {} 行）后确认", to + 1),
        None => format!("当前难度未读出，落位 {wanted}（第 {} 行）后确认", to + 1),
    };
    Some(LegacyDifficultyPlan {
        up_strokes: LEVELS.len() as u32,
        down_strokes: to as u32,
        check_first: check,
        summary,
    })
}

/// 国服我的联赛的当前阶段（只用于诊断输出，决策以 OCR 为准）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CnMlPhase {
    Home,
    /// 主页导航进联赛的途中。
    Navigating,
    /// 关键比赛弹窗。
    KeyMatchPopup,
    /// 起始页（底栏印 RT 下一步）。
    StartPage,
    /// 难度页。
    Difficulty,
    InMatch,
    Result,
    Done,
}

pub struct CnMyLeague {
    phase: CnMlPhase,
    queue: crate::GuardedQueue,
    queue_screen: Screen,
    cooldown: u32,
    effects: Vec<SideEffect>,
    /// 主页导航连败次数。
    home_attempts: u32,
    /// 联赛主页点「前往比赛」的连续尝试次数（独立于 `ctx.streak`，避免把等待/队列拍算成失败）。
    league_enter_attempts: u32,
    /// 本会话是否已进入过我的联赛主页（用于区分「从联赛主页点出的难度页」与「周活动残留难度页」）。
    seen_league_home: bool,
    /// 残留页 B 退连败次数。
    escape_attempts: u32,
    /// 旧版难度页的确认次数。
    diff_attempts: u32,
    /// 新版难度页的轮次。
    diff_round: u32,
    /// 关键比赛弹窗的阶梯轮次。
    key_match_rounds: u32,
    /// 本场是否关键比赛（难度页用来决定「不改选」）。
    next_match_is_key: bool,
    normal_since: Option<std::time::Instant>,
    skips: u8,
    failures: u8,
    swap_test: bool,
    swap: Option<Box<crate::myleague::MyLeague>>,
    last_swap: Option<u64>,
    /// 联赛物品购买子流程（默认空目标，由 `apply_config` 注入 `CnMyLeague` 勾选配置）。
    purchase: crate::purchase::ItemPurchase,
}

impl Default for CnMyLeague {
    fn default() -> Self {
        Self::new()
    }
}

impl CnMyLeague {
    pub fn for_swap_test() -> Self {
        Self { swap_test: true, ..Self::new() }
    }

    pub fn new() -> Self {
        Self {
            phase: CnMlPhase::Home,
            queue: crate::GuardedQueue::new(),
            queue_screen: Screen::Unknown,
            cooldown: 0,
            effects: Vec::new(),
            home_attempts: 0,
            league_enter_attempts: 0,
            seen_league_home: false,
            escape_attempts: 0,
            diff_attempts: 0,
            diff_round: 0,
            key_match_rounds: 0,
            next_match_is_key: false,
            normal_since: None,
            skips: 0,
            failures: 0,
            swap_test: false,
            swap: None,
            last_swap: None,
            purchase: crate::purchase::ItemPurchase::new(Vec::new()).with_cn_click_nav(true),
        }
    }

    pub fn phase(&self) -> CnMlPhase {
        self.phase
    }

    pub fn key_match_rounds(&self) -> u32 {
        self.key_match_rounds
    }

    fn log(&mut self, level: &'static str, text: impl Into<String>) {
        self.effects.push(SideEffect::Log { level, text: text.into() });
    }

    fn info(&mut self, text: impl Into<String>) {
        self.log("Info", text);
    }

    fn warn(&mut self, text: impl Into<String>) {
        self.log("Warn", text);
    }

    /// 压入一串按键并立即吐第一枚。
    ///
    /// 冷却 = 等待拍数 + 键数：等待是从**最后一枚键发完**才开始算的，否则一段 10 枚键的
    /// 导航会在第 2 枚之后就开始倒计时，最后那枚 A 之后的 3 秒缩水成 1 秒，页面还没变
    /// 就重发一次。
    fn begin(&mut self, seq: &[ActionKind], wait_ms: u32) -> StepOutcome {
        self.queue.replace_on(self.queue_screen, seq.iter().copied());
        self.cooldown = frames(wait_ms);
        self.next()
    }

    fn begin_one(&mut self, action: ActionKind, wait_ms: u32) -> StepOutcome {
        self.begin(&[action], wait_ms)
    }

    fn wait(&mut self, ms: u32) -> StepOutcome {
        self.cooldown = frames(ms);
        StepOutcome::Wait
    }

    fn next(&mut self) -> StepOutcome {
        match self.queue.peek_for(self.queue_screen) {
            Some(a) => StepOutcome::Act(a),
            None => StepOutcome::Wait,
        }
    }

    /// 队列优先 / 冷却递减。`None` = 本拍可以继续走业务判定。
    fn gate(&mut self) -> Option<StepOutcome> {
        if let Some(action) = self.queue.peek_for(self.queue_screen) {
            return Some(StepOutcome::Act(action));
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return Some(StepOutcome::Wait);
        }
        None
    }

    /// 国服「进入 / 确认」：走 RT → A → 后台鼠标的国服阶梯。
    ///
    /// `fallback` 是 OCR 定位不到按钮时的版面落点，`what` 只用于日志。
    fn confirm_like(
        &mut self,
        ctx: &ModuleContext<'_>,
        what: &str,
        fallback: Option<(f64, f64)>,
    ) -> StepOutcome {
        cn_advance::advance(ctx, what, fallback, &[], &mut self.effects)
    }

    /// 关键比赛弹窗的九轮阶梯。
    ///
    /// 实机证据：A 直接按在「取消」上、弹窗关掉回主页，B 退出联赛重进后焦点回默认位仍是
    /// 取消 —— 所以单靠 A/B 永远过不去，必须**换输入方式与焦点位置**：
    /// ①RT（2026-11-25 改版后弹窗底栏确认键也印 RT，先试它）②上×1+A（把光标挪到上方
    /// 「确定」）③直接 A（不挪光标，原样再试）④鼠标点「确定」（网页层只吃鼠标的先例）
    /// ⑤下×1+A（反向布局兜底）⑥上×2+A（三键布局饱和到最上）⑦B 关弹窗 ⑧B×2 退出联赛
    /// 由主页重进 ⑨九轮全败 → 停止并提示手动开赛，绝不无限空按。
    fn key_match_ladder(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        self.key_match_rounds += 1;
        let round = self.key_match_rounds;
        self.phase = CnMlPhase::KeyMatchPopup;
        match round {
            1 => {
                self.warn("关键比赛弹窗 ①：按底栏所印的 RT（国服改版后确认键）");
                self.begin_one(ActionKind::Next, POPUP_WAIT_MS)
            }
            2 => {
                self.warn("关键比赛弹窗 ②：RT 未推进，上×1 把光标挪到上方「确定」→ A");
                self.begin(&[ActionKind::Up, ActionKind::Confirm], POPUP_WAIT_MS)
            }
            3 => {
                self.warn("关键比赛弹窗 ③：直接 A（不挪光标，原样再试）");
                self.begin_one(ActionKind::Confirm, POPUP_WAIT_MS)
            }
            4 => {
                let (nx, ny) = find_key_match_confirm_word(ctx.ocr).unwrap_or((0.5, 0.59));
                self.warn(format!(
                    "关键比赛弹窗 ④：RT/A 未推进，改鼠标点确定按钮（{nx:.3},{ny:.3}）；\
                     鼠标点击需本程序以管理员运行才被国服接收"
                ));
                self.effects.push(SideEffect::Click { x: nx, y: ny, hold_ms: 70, foreground: false });
                self.wait(POPUP_WAIT_MS)
            }
            5 => {
                self.warn("关键比赛弹窗 ⑤：下×1+A（反向布局兜底：确定在下、取消在上）");
                self.begin(&[ActionKind::Down, ActionKind::Confirm], POPUP_WAIT_MS)
            }
            6 => {
                self.warn("关键比赛弹窗 ⑥：上×2+A（三键布局饱和推到最上）");
                self.begin(
                    &[ActionKind::Up, ActionKind::Up, ActionKind::Confirm],
                    POPUP_WAIT_MS,
                )
            }
            7 => {
                self.warn("关键比赛弹窗 ⑦：B 收掉弹窗回主页，重新前往比赛");
                self.begin_one(ActionKind::Back, POPUP_WAIT_MS)
            }
            8 => {
                self.warn("关键比赛弹窗 ⑧：B×2 退出联赛由主页重进（光标回默认位）");
                self.begin(&[ActionKind::Back, ActionKind::Back], HOME_NAV_WAIT_MS)
            }
            _ => {
                self.log(
                    "Error",
                    "关键比赛弹窗：RT/上移+A/A/鼠标/下移+B 重进全部无效（9 轮），停止挂机 —— \
                     关键比赛弹窗只吃某一种输入，请在游戏里手动点一次「确定」开赛后重新开始挂机",
                );
                // 正式版这里是 `StopWithError`；模块层用 `Error` 表达「停下来并说明原因」。
                StepOutcome::Error("国服关键比赛弹窗点不动，请手动开赛后重新开始挂机".into())
            }
        }
    }

    /// 主页导航进我的联赛。
    fn home_nav(&mut self) -> StepOutcome {
        self.home_attempts += 1;
        if self.home_attempts > MAX_HOME_ATTEMPTS {
            self.home_attempts = 0;
            self.warn("主页导航多轮未进入我的联赛，暂停 8s 后重试（若反复出现请回报日志）");
            return self.wait(STUCK_PAUSE_MS);
        }
        self.phase = CnMlPhase::Navigating;
        self.info(
            "主页导航：上×2 左×4 归位推荐 → 右进比赛页签 → 下（落天梯巅峰赛）→ 右 → A 进我的联赛",
        );
        self.begin(&HOME_NAV, HOME_NAV_WAIT_MS)
    }

    /// 其他模块残留页：B 退回主页。
    fn escape_residual(&mut self, what: &str) -> StepOutcome {
        self.escape_attempts += 1;
        if self.escape_attempts > MAX_ESCAPE_ATTEMPTS {
            self.escape_attempts = 0;
            self.warn("残留页面多次未退出，暂停 8s 后重试（若反复出现请回报日志）");
            return self.wait(STUCK_PAUSE_MS);
        }
        self.info(format!("其他模块残留页面（{what}），B 退回主页"));
        self.begin_one(ActionKind::Back, BACK_WAIT_MS)
    }

    /// 旧版难度页：（2026-10-18 版）A = 勾选、RT = 确定，没有底行「取消/确认」。
    fn legacy_difficulty(&mut self, ctx: &ModuleContext<'_>, streak: u32) -> StepOutcome {
        self.phase = CnMlPhase::Difficulty;
        if streak < 1 {
            self.diff_attempts = 0;
        self.diff_round = 0;
            self.diff_round = 0;
            return self.wait(800);
        }
        self.diff_attempts += 1;
        if self.diff_attempts > MAX_LEGACY_DIFF_ATTEMPTS {
            self.warn("难度页多次确认未生效，B 返回主页重走「前往比赛」");
            self.diff_attempts = 0;
        self.diff_round = 0;
            return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
        }
        if respect_game_difficulty(self.next_match_is_key, ctx.ocr) {
            self.info("关键比赛：难度由游戏指定，直接确认开赛（不改选）");
            return self.confirm_like(ctx, "难度页确认", None);
        }
        let selected = detect_selected_difficulty(ctx.frame, ctx.ocr);
        let Some(plan) = plan_legacy_difficulty(selected.as_deref(), &ctx.config.difficulty) else {
            self.warn(format!(
                "难度「{}」不在难度表，按游戏默认确认开赛",
                ctx.config.difficulty
            ));
            return self.confirm_like(ctx, "难度页确认", None);
        };
        self.info(format!(
            "难度页：{}：上×{} 归位 → 下×{}{} → 确认（RT 优先、A 兜底）",
            plan.summary,
            plan.up_strokes,
            plan.down_strokes,
            if plan.check_first { " → 勾选" } else { "" }
        ));
        let mut seq: Vec<ActionKind> = Vec::new();
        for _ in 0..plan.up_strokes {
            seq.push(ActionKind::Up);
        }
        for _ in 0..plan.down_strokes {
            seq.push(ActionKind::Down);
        }
        if plan.check_first {
            seq.push(ActionKind::Confirm);
        }
        seq.push(ActionKind::Confirm);
        self.begin(&seq, 3500)
    }

    /// 新版难度页（国际服同款底行「取消 | 确认」）。
    fn modern_difficulty(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        self.phase = CnMlPhase::Difficulty;
        let wanted = ctx.config.difficulty.clone();
        if !respect_game_difficulty(self.next_match_is_key, ctx.ocr) {
            if let Some(checked) = detect_checked_difficulty(ctx.frame, ctx.ocr) {
                if checked != wanted {
                    self.warn(format!(
                        "注意：蓝勾在「{checked}」而配置要「{wanted}」—— 新式难度页列表按确认不改选，按当前勾选确认"
                    ));
                }
            }
        }
        self.diff_round += 1;
        let round = self.diff_round;
        if round > MAX_MODERN_DIFF_ROUNDS {
            self.log(
                "Error",
                "新式难度页连续 9 轮确认无效（疑似有识别不到的弹窗遮挡），停止挂机",
            );
            return StepOutcome::Error("难度页反复确认无效，请手动查看游戏画面是否有弹窗".into());
        }
        let Some(leg) = difficulty_leg_plan(round) else {
            self.warn(format!("新式难度页第 {round} 轮仍未确认：B 退出对话框重进（光标复位）"));
            return self.begin_one(ActionKind::Back, 3500);
        };
        let desc = if leg.downs == 0 && leg.rights == 0 {
            "只按 RT（国服改版后底行确认键印 RT；不生效逐轮退阶到 A、鼠标点确认）".to_string()
        } else {
            format!(
                "{}下×{} 右×{} → RT（不生效退阶 A、鼠标）",
                if leg.up_first { "上×9 " } else { "" },
                leg.downs,
                leg.rights
            )
        };
        self.info(format!("新式难度页第 {round} 轮确认：{desc}"));
        let mut seq: Vec<ActionKind> = Vec::new();
        if leg.up_first {
            for _ in 0..9 {
                seq.push(ActionKind::Up);
            }
        }
        for _ in 0..leg.downs {
            seq.push(ActionKind::Down);
        }
        for _ in 0..leg.rights {
            seq.push(ActionKind::Right);
        }
        if seq.is_empty() {
            // 第 1 轮：只按确认（正式版 `Downs: 0, Rights: 0` 时 desc 写「只按 RT」）。
            self.begin_one(ActionKind::Next, 3500)
        } else {
            seq.push(ActionKind::Next);
            self.begin(&seq, 3500)
        }
    }

    /// 当前难度页是否归属本模块（而非周活动残留难度页）。
    fn is_own_difficulty_page(&self, ctx: &ModuleContext<'_>) -> bool {
        if !is_difficulty_page(ctx) {
            return false;
        }
        if self.seen_league_home || has_league_overlay_evidence(ctx.ocr) {
            return true;
        }
        !has_weekly_event_evidence(ctx.ocr)
    }

    /// 判定当前帧是不是「别的模块的残留页」，返回可读名。
    fn residual_name(&self, ctx: &ModuleContext<'_>) -> Option<String> {
        if self.is_own_difficulty_page(ctx) || is_cn_myleague_home(ctx.ocr) {
            return None;
        }
        if is_peak_ladder_mode_select(ctx.ocr) {
            return Some("天梯选择页".into());
        }
        if is_peak_ladder_activity_home(ctx.ocr) {
            return Some("天梯活动主页".into());
        }
        if is_peak_ladder_mode_dialog(ctx.ocr) {
            return Some("天梯参赛模式弹窗".into());
        }
        let cw = crate::cn_weekly_brain::classify_with_frame(ctx.ocr, ctx.frame);
        if cw != crate::cn_weekly_brain::CwScreen::None {
            return Some(format!("国服周活动·{}", cw.label()));
        }
        let wk = crate::weekly_brain::classify(ctx.ocr, ctx.frame);
        if wk != crate::weekly_brain::WkScreen::None {
            return Some(format!("周活动·{}", wk.label()));
        }
        None
    }
}

impl Scenario for CnMyLeague {
    fn handles_item_prompts(&self) -> bool {
        self.purchase.phase() == crate::purchase::PurchasePhase::Buying
    }

    fn on_page_change(&mut self, page: Screen) {
        self.queue.clear();
        self.cooldown = 0;
        if let Some(swap) = &mut self.swap {
            swap.invalidate_plan();
        }
        self.purchase.on_page_change(page);
    }

    fn invalidate_plan(&mut self) {
        self.queue.clear();
        self.cooldown = 0;
        self.purchase.invalidate_plan();
        if let Some(swap) = &mut self.swap {
            swap.invalidate_plan();
        }
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.queue.on_receipt(action, receipt);
        self.purchase.on_action_receipt(action, receipt);
        if let Some(swap) = &mut self.swap {
            swap.on_action_receipt(action, receipt);
        }
    }

    fn id(&self) -> &'static str {
        if self.swap_test { bot_core::catalog::ids::CN_SWAP_TEST } else { bot_core::catalog::ids::CN_MY_LEAGUE }
    }

    fn in_match(&self) -> bool {
        self.phase == CnMlPhase::InMatch
    }

    fn apply_config(&mut self, cfg: &crate::ModuleConfig) {
        self.purchase = crate::purchase::ItemPurchase::from_config(cfg).with_cn_click_nav(true);
    }

    fn reset(&mut self) {
        let targets = self.purchase.targets().to_vec();
        *self = if self.swap_test { Self::for_swap_test() } else { Self::new() };
        self.purchase = crate::purchase::ItemPurchase::new(targets).with_cn_click_nav(true);
    }

    fn on_game_restarted(&mut self, success: bool) {
        self.failures = if success { 0 } else { self.failures.saturating_add(1) };
        self.normal_since = None;
        self.queue.clear();
        self.cooldown = 0;
        self.purchase.reset_after_match();
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        let mut out = self.purchase.take_effects();
        out.extend(std::mem::take(&mut self.effects));
        out
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.phase == CnMlPhase::Done {
            return StepOutcome::Done("国服我的联赛已完成".into());
        }

        if let Some(reason) = check_stop(ctx) {
            self.phase = CnMlPhase::Done;
            return StepOutcome::Done(reason);
        }

        let key_popup = !is_difficulty_page(ctx)
            && (ctx.screen == Screen::KeyMatchDialog || is_key_match_popup(ctx.ocr));
        let navigating = self.phase == CnMlPhase::Navigating;
        if self.queue_screen != ctx.screen || ctx.screen.is_in_match_like()
            || matches!(ctx.screen, Screen::FullTime | Screen::CnMatchPause)
            || crate::is_cn_skip_confirm_dialog(ctx.ocr) || ctx.ocr.contains("对局获胜")
            || key_popup != (self.phase == CnMlPhase::KeyMatchPopup)
            || (navigating && (is_cn_myleague_home(ctx.ocr) || ctx.screen.is_popup_like()
                || matches!(ctx.screen, Screen::DifficultyPage | Screen::MatchStartPage)))
        {
            self.queue.clear();
            self.cooldown = 0;
            if navigating || self.phase == CnMlPhase::KeyMatchPopup {
                self.phase = CnMlPhase::Home;
            }
        }
        self.queue_screen = ctx.screen;

        // 比赛中：右上角「跳过比赛」横幅亮绿勾且非庆祝「累计进球」时按 Start（Menu）唤出跳过确认；
        // A 是传球、鼠标会落到球场，绝不能发 Confirm。
        if self.swap_test && matches!(ctx.screen, Screen::InMatch | Screen::DifficultyPage | Screen::MatchStartPage | Screen::KeyMatchDialog) {
            return StepOutcome::Done("换人测试停止，请先返回我的联赛主页".into());
        }
        if ctx.screen == Screen::InMatch {
            self.phase = CnMlPhase::InMatch;
            self.next_match_is_key |= ctx.ocr.joined_contains_any(&["关键比赛", "重要比赛"]);
            if ctx.config.only_key_matches && !self.next_match_is_key
                && self.failures < 3 && self.skips < 30 && !self.swap_test {
                let start = self.normal_since.get_or_insert_with(std::time::Instant::now);
                if start.elapsed().as_secs() >= ctx.config.skip_normal_match_delay_s.min(300) {
                    self.skips += 1;
                    self.next_match_is_key = true; // 重启回调前禁止重复请求
                    self.info("只打关键比赛：重启游戏跳过国服普通场");
                    self.effects.push(SideEffect::RestartGame);
                    return StepOutcome::Wait;
                }
            }
            if crate::can_skip_cn_match(ctx.ocr, ctx.frame) {
                return StepOutcome::Act(ActionKind::Start);
            }
            if crate::is_in_match_cutscene_skip_for(ctx.ocr, ctx.frame, true) {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Yield;
        }

        if self.swap.is_some() || (is_cn_myleague_home(ctx.ocr)
            && (self.swap_test || (ctx.config.auto_swap_every_matches > 0
                && ctx.matches_done % ctx.config.auto_swap_every_matches == 0
                && self.last_swap != Some(ctx.matches_done)))) {
            let swap = self.swap.get_or_insert_with(|| Box::new(crate::myleague::MyLeague::for_swap_test()));
            let result = swap.step_swap(ctx);
            self.effects.extend(swap.take_effects());
            match result {
                Some(StepOutcome::Done(_)) | None => {
                    self.swap = None;
                    self.last_swap = Some(ctx.matches_done);
                    if self.swap_test {
                        return StepOutcome::Done("国服换人巡检已停止".into());
                    }
                    return StepOutcome::Wait;
                }
                Some(out) => return out,
            }
        }

        // 国服赛中暂停 / 跳过确认 / 「对局获胜」横幅：
        // - 「确认跳过」默认焦点在「关闭」，必须上移+A；
        // - 「对局获胜」只能按确认继续（按 B 会退回暂停菜单死循环）；
        // - 普通暂停选单按 B 回到比赛。
        if ctx.screen == Screen::CnMatchPause
            || crate::is_cn_skip_confirm_dialog(ctx.ocr)
            || ctx.ocr.contains("对局获胜")
        {
            if crate::is_cn_skip_confirm_dialog(ctx.ocr) {
                return crate::step_cn_skip_confirm_dialog(ctx, &mut self.effects);
            }
            if ctx.ocr.contains("对局获胜") {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Act(ActionKind::Back);
        }

        if ctx.screen == Screen::MatchStartPage {
            self.queue.clear();
            self.cooldown = 0;
            self.key_match_rounds = 0;
            self.phase = CnMlPhase::StartPage;
            return self.confirm_like(ctx, "起始页", Some((0.880, 0.920)));
        }

        // 完赛回到联赛菜单后复位道具核验，下一场重新检查加成道具
        if matches!(self.phase, CnMlPhase::InMatch | CnMlPhase::Result)
            && matches!(ctx.screen, Screen::MainMenu | Screen::LeaguePage)
        {
            self.phase = CnMlPhase::Home;
            self.normal_since = None;
            self.next_match_is_key = false;
            self.purchase.reset_after_match();
        }

        if key_popup {
            self.next_match_is_key = true;
        }
        // 只有当前弹窗自身的操作可以在弹窗上续发。
        if let Some(out) = self.gate() {
            return out;
        }
        if key_popup {
            return self.key_match_ladder(ctx);
        }
        // 已进入比赛流程（难度页 / 起始页 / 比赛 / 终场）= 弹窗这一关过去了：阶梯清零。
        let in_launch_chain = ctx.screen == Screen::FullTime
            || ctx.screen == Screen::InMatch
            || is_difficulty_page(ctx)
            || ctx.ocr.contains("开始比赛")
            || ctx.ocr.contains("開始比賽");
        if in_launch_chain {
            self.key_match_rounds = 0;
            self.league_enter_attempts = 0;
        }

        // ---- ② 主页：饱和归位导航进我的联赛 ----
        if is_cn_home(ctx.ocr) || ctx.screen == Screen::MainMenu && ctx.ocr.contains("推荐") {
            self.phase = CnMlPhase::Home;
            self.league_enter_attempts = 0;
            self.seen_league_home = false;
            return self.home_nav();
        }

        // ---- ②b 起始页：底栏印「RT 下一步」，先于残留页/主页，防止背景词干扰 ----
        if ctx.ocr.contains("开始比赛") || ctx.ocr.contains("開始比賽") {
            self.home_attempts = 0;
            self.escape_attempts = 0;
            self.phase = CnMlPhase::StartPage;
            return self.confirm_like(ctx, "起始页", Some((0.850, 0.920)));
        }

        // ---- ②c 难度页：半透明盖在联赛主页上，必须先于残留页与购买/主页判定 ----
        // 否则背景透出的「前往比赛 + 赛程表」叠加前景「选择赛事等级 + 确认」会被
        // `weekly_brain::classify` 误判为「周活动·入场弹窗」并按 B 退回主页形成死循环；
        // 但若未见过联赛主页且带有周活动专属词（周活动残留难度页），仍交由残留页按 B 退回。
        if self.is_own_difficulty_page(ctx) {
            self.home_attempts = 0;
            self.escape_attempts = 0;
            if has_bottom_confirm_row(ctx.ocr) {
                return self.modern_difficulty(ctx);
            }
            return self.legacy_difficulty(ctx, ctx.streak);
        }
        self.diff_attempts = 0;
        self.diff_round = 0;

        // ---- ③ 其他模块残留页：B 退回主页 ----
        if let Some(what) = self.residual_name(ctx) {
            self.league_enter_attempts = 0;
            return self.escape_residual(&what);
        }
        // 离开主页 / 残留页（已进联赛或过场）：两个预算复位，下次回主页从零计。
        self.home_attempts = 0;
        self.escape_attempts = 0;

        // ---- ③b 联赛物品购买（继承自正式版 `MyLeagueScenario`，配置勾选时介入）----
        if is_cn_myleague_home(ctx.ocr) {
            self.seen_league_home = true;
        }
        // 任务级前瞻守卫：已达到本轮目标场次上限时不再新开商店购买流程。
        let at_match_limit = ctx.config.stop_after_matches > 0
            && ctx.matches_done >= ctx.config.stop_after_matches;
        if !(at_match_limit && self.purchase.phase() == crate::purchase::PurchasePhase::Idle) {
            if let Some(out) = self.purchase.step_with_context(
                ctx.screen,
                ctx.ocr,
                ctx.frame,
                ctx.dets,
                ctx.known_points,
            ) {
                return out;
            }
        }

        // ---- ③c 我的联赛主页：优先后台点击「前往比赛」，失败再回退 7 键手柄归位 ----
        if is_cn_myleague_home(ctx.ocr) {
            self.phase = CnMlPhase::Home;
            self.seen_league_home = true;
            self.league_enter_attempts = self.league_enter_attempts.saturating_add(1);
            match self.league_enter_attempts {
                1 | 2 => {
                    let (mut nx, mut ny) = find_go_match_point(ctx.ocr).unwrap_or((0.130, 0.240));
                    if !ctx.dets.is_empty() {
                        let scene = ctx.ui_scene();
                        let seed = (self.league_enter_attempts as u64).wrapping_mul(37)
                            ^ ctx.matches_done.wrapping_mul(131)
                            ^ (ctx.streak as u64);
                        (nx, ny) = scene.human_click_near(nx, ny, 0.14, 0.06, seed);
                    }
                    self.info(format!(
                        "我的联赛主页：后台点击「前往比赛」（第 {} 次，{nx:.3},{ny:.3}）",
                        self.league_enter_attempts
                    ));
                    self.effects.push(SideEffect::Click {
                        x: nx,
                        y: ny,
                        hold_ms: 70,
                        foreground: false,
                    });
                    return self.wait(BACK_WAIT_MS);
                }
                3 => {
                    self.info("我的联赛主页：点击未切页，回退饱和归位左上角「前往比赛」（动作：🎮↑↑↑←←←A）");
                    return self.begin(
                        &[
                            ActionKind::Up,
                            ActionKind::Up,
                            ActionKind::Up,
                            ActionKind::Left,
                            ActionKind::Left,
                            ActionKind::Left,
                            ActionKind::Confirm,
                        ],
                        3200,
                    );
                }
                _ => {
                    return self.confirm_like(ctx, "我的联赛·前往比赛", Some((0.130, 0.240)));
                }
            }
        }
        self.league_enter_attempts = 0;

        // ---- ⑥ 终场 / 赛后小结：国服键序推进一步 ----
        if ctx.screen == Screen::FullTime {
            self.phase = CnMlPhase::Result;
            self.key_match_rounds = 0;
            self.next_match_is_key = false;
            return self.confirm_like(ctx, "赛后小结", None);
        }

        // ---- ⑦ 死页逃生：同一确认页连续 12 轮画面仍不动 → B 退出自愈 ----
        if ctx.screen == Screen::HasConfirm
            && ctx.streak >= STUCK_CONFIRM_STREAK
            && (ctx.streak - STUCK_CONFIRM_STREAK) % 5 == 0
        {
            self.warn("确认页国服键序（RT/A/鼠标）均无进展，B 退出自愈");
            return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
        }

        // ---- ⑧ 其余页面：有推进词才走国服阶梯，认不出的画面交给通用兜底 ----
        let looks_advanceable = cn_advance::ocr_contains_any(ctx.ocr, &cn_advance::ADVANCE_WORDS)
            || cn_advance::ocr_contains_any(ctx.ocr, &cn_advance::ENTER_WORDS);
        if looks_advanceable {
            return self.confirm_like(ctx, "联赛页面", None);
        }
        crate::advance(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModuleConfig;
    use bot_vision::{OcrResult, OcrWord};

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.1, 0.02)
    }

    fn ocr(words: Vec<OcrWord>) -> OcrResult {
        OcrResult { words, ..Default::default() }
    }

    fn plain(texts: &[&str]) -> OcrResult {
        OcrResult {
            words: texts.iter().map(|t| word(t, 0.5, 0.5)).collect(),
            ..Default::default()
        }
    }

    fn ctx<'a>(o: &'a OcrResult, screen: Screen) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr: o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: ModuleConfig::default(),
        }
    }

    /// 跑到真的发出一个动作（跳过「阶段切换那一拍只 wait」的空拍）。
    fn run(m: &mut CnMyLeague, c: &ModuleContext<'_>) -> StepOutcome {
        for _ in 0..40 {
            let out = m.step(c);
            if !matches!(out, StepOutcome::Wait) {
                return out;
            }
        }
        StepOutcome::Wait
    }

    #[test]
    fn cn_swap_test_stops_before_launch() {
        let mut m = CnMyLeague::for_swap_test();
        m.reset();
        assert_eq!(m.id(), bot_core::catalog::ids::CN_SWAP_TEST);
        let o = plain(&["开始比赛"]);
        assert!(matches!(m.step(&ctx(&o, Screen::MatchStartPage)), StepOutcome::Done(_)));
    }

    #[test]
    fn cn_skip_protects_key_matches() {
        let o = plain(&["比赛中"]);
        let mut c = ctx(&o, Screen::InMatch);
        c.config.only_key_matches = true;
        c.config.skip_normal_match_delay_s = 0;
        let mut m = CnMyLeague::new();
        m.next_match_is_key = true;
        m.step(&c);
        m.step(&c);
        assert!(!m.take_effects().contains(&SideEffect::RestartGame));
        m.next_match_is_key = false;
        m.step(&c);
        m.step(&c);
        assert_eq!(m.take_effects().iter().filter(|e| **e == SideEffect::RestartGame).count(), 1);
    }

    #[test]
    fn the_module_id_is_the_cn_league() {
        assert_eq!(CnMyLeague::new().id(), bot_core::catalog::ids::CN_MY_LEAGUE);
    }

    #[test]
    fn key_match_popup_body_is_recognised() {
        assert!(is_key_match_popup(&plain(&["即将进行的是关键比赛"])));
        // 第二段正文单独一句不含「关键比赛」，但实机弹窗两句同屏，
        // 所以按「关键比赛 + 第二段」组合断言（C# 的第一道门也要求「关键比赛」在场）。
        assert!(is_key_match_popup(&plain(&[
            "关键比赛",
            "下一场比赛有固定的赛事等级"
        ])));
        // 只有标题 + 按钮词也认（整句漏读时的兜底）
        assert!(is_key_match_popup(&ocr(vec![
            word("关键比赛", 0.5, 0.20),
            word("取消", 0.5, 0.60),
        ])));
        // 只有「关键比赛」一词（赛程表上的标签）不算弹窗
        assert!(!is_key_match_popup(&plain(&["关键比赛"])));
    }

    #[test]
    fn the_first_key_match_round_tries_rt() {
        let o = plain(&["即将进行的是关键比赛"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut m = CnMyLeague::new();
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Next));
        assert_eq!(m.key_match_rounds(), 1);
        assert_eq!(m.phase(), CnMlPhase::KeyMatchPopup);
    }

    #[test]
    fn the_fourth_key_match_round_clicks_the_confirm_button() {
        let o = plain(&["即将进行的是关键比赛"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut m = CnMyLeague::new();
        // 前三轮：RT / 上+A / A
        for _ in 0..3 {
            m.queue.clear();
            m.cooldown = 0;
            m.step(&c);
        }
        m.queue.clear();
        m.cooldown = 0;
        assert_eq!(m.step(&c), StepOutcome::Wait);
        let effects = m.take_effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, SideEffect::Click { hold_ms: 70, foreground: false, .. })),
            "第 4 轮必须落一次后台鼠标点击，实际 {effects:?}"
        );
    }

    #[test]
    fn the_key_match_ladder_gives_up_after_nine_rounds() {
        let o = plain(&["即将进行的是关键比赛"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut m = CnMyLeague::new();
        let mut last = StepOutcome::Wait;
        for _ in 0..KEY_MATCH_ROUNDS {
            m.queue.clear();
            m.cooldown = 0;
            last = m.step(&c);
        }
        match last {
            StepOutcome::Error(e) => assert!(e.contains("手动开赛"), "错误文案要告诉用户怎么办，实际 {e}"),
            other => panic!("第 9 轮应当 Error，实际 {other:?}"),
        }
    }

    #[test]
    fn the_cn_home_is_recognised_by_its_top_tabs() {
        let o = ocr(vec![
            word("推荐", 0.25, 0.06),
            word("签约", 0.45, 0.06),
            word("商店", 0.65, 0.06),
        ]);
        assert!(is_cn_home(&o));
        assert!(!is_cn_home(&plain(&["前往比赛"])), "联赛主页不是主页");
    }

    #[test]
    fn arriving_early_invalidates_the_home_sequence() {
        let mut m = CnMyLeague::new();
        m.home_nav();
        assert!(!m.queue.is_empty());
        let entry = ocr(vec![word("选择赛事等级", 0.5, 0.10)]);
        let _ = m.step(&ctx(&entry, Screen::InMatch));
        assert!(m.queue.is_empty());
        assert_eq!(m.cooldown, 0);
    }

    #[test]
    fn deferred_exit_retries_both_backs() {
        let mut m = CnMyLeague::new();
        let o = plain(&[]);
        let c = ctx(&o, Screen::MainMenu);
        m.queue_screen = c.screen;
        m.begin(&[ActionKind::Back; 2], 100);
        m.on_action_receipt(ActionKind::Back, bot_engine::ActionReceipt::Deferred);
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Back));
        m.on_action_receipt(ActionKind::Back, bot_engine::ActionReceipt::Sent);
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Back));
        m.reset();
        assert!(m.queue.is_empty());
    }

    #[test]
    fn home_navigation_queues_the_documented_sequence() {
        let o = ocr(vec![
            word("推荐", 0.25, 0.06),
            word("签约", 0.45, 0.06),
            word("商店", 0.65, 0.06),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnMyLeague::new();
        let mut seq = Vec::new();
        seq.push(m.step(&c));
        while !m.queue.is_empty() {
            seq.push(m.next());
        }
        let acts: Vec<ActionKind> = seq
            .into_iter()
            .filter_map(|s| match s {
                StepOutcome::Act(a) => Some(a),
                _ => None,
            })
            .collect();
        assert_eq!(
            acts,
            vec![
                ActionKind::Up,
                ActionKind::Up,
                ActionKind::Left,
                ActionKind::Left,
                ActionKind::Left,
                ActionKind::Left,
                ActionKind::Right,
                ActionKind::Down,
                ActionKind::Right,
                ActionKind::Confirm,
            ],
            "主页导航必须逐键对齐正式版"
        );
    }

    #[test]
    fn a_peak_ladder_page_is_a_residual_page() {
        let o = plain(&["剩余时间", "天梯巅峰赛"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnMyLeague::new();
        assert_eq!(run(&mut m, &c), StepOutcome::Act(ActionKind::Back));
    }

    #[test]
    fn a_league_home_that_merely_has_a_match_log_is_not_residual() {
        // 国服联赛主页的赛程入口就叫「比赛记录」—— 与天梯「前往比赛+比赛记录」兜底同构。
        // 没有天梯专属证据时绝不能判成残留页（2026-10-17 实机：进主页即被 B 退回）。
        let o = plain(&["前往比赛", "比赛记录"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnMyLeague::new();
        assert_ne!(run(&mut m, &c), StepOutcome::Act(ActionKind::Back));
    }

    #[test]
    fn the_difficulty_leg_plan_matches_the_official_recipe() {
        assert_eq!(
            difficulty_leg_plan(1),
            Some(DifficultyLeg { up_first: false, downs: 0, rights: 0 })
        );
        assert_eq!(
            difficulty_leg_plan(2),
            Some(DifficultyLeg { up_first: true, downs: 10, rights: 2 })
        );
        assert_eq!(
            difficulty_leg_plan(3),
            Some(DifficultyLeg { up_first: true, downs: 10, rights: 1 })
        );
        assert_eq!(difficulty_leg_plan(4), None, "第 4 轮是 B 逃生轮");
        assert_eq!(difficulty_leg_plan(7), None, "第 7 轮是 B 逃生轮");
        assert_eq!(difficulty_leg_plan(10), None, "超过 9 轮无解");
    }

    #[test]
    fn the_legacy_plan_lands_on_the_target_row() {
        let plan = plan_legacy_difficulty(Some("新手"), "传奇").expect("传奇在难度表里");
        assert_eq!(plan.up_strokes, 7, "饱和上移按难度表长度");
        assert_eq!(plan.down_strokes, 6, "传奇是第 7 行");
        assert!(plan.check_first, "从别档改选要先勾一次");
        // 已在目标档：只落位，不再勾
        let same = plan_legacy_difficulty(Some("传奇"), "传奇").unwrap();
        assert!(!same.check_first);
        // 配置值非法：绝不导航
        assert!(plan_legacy_difficulty(Some("新手"), "不存在的档位").is_none());
    }

    #[test]
    fn a_bottom_confirm_row_needs_difficulty_words() {
        let with = ocr(vec![
            word("选择赛事等级", 0.18, 0.11),
            word("新手", 0.10, 0.30),
            word("取消", 0.30, 0.93),
            word("确认", 0.66, 0.93),
        ]);
        assert!(has_bottom_confirm_row(&with));
        // 只有取消+确认但没有难度名：兑换积分 / 购买弹窗，不是难度页
        let without = ocr(vec![
            word("取消", 0.30, 0.50),
            word("确认", 0.66, 0.50),
        ]);
        assert!(!has_bottom_confirm_row(&without));
    }

    #[test]
    fn the_modern_difficulty_page_only_presses_rt_on_the_first_round() {
        let o = ocr(vec![
            word("选择赛事等级", 0.18, 0.11),
            word("新手", 0.10, 0.30),
            word("取消", 0.30, 0.93),
            word("确认", 0.66, 0.93),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnMyLeague::new();
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Next));
        assert_eq!(m.phase(), CnMlPhase::Difficulty);
    }

    #[test]
    fn a_stuck_confirm_page_backs_out_after_twelve_rounds() {
        let o = plain(&["确认"]);
        let mut cfg = ModuleConfig::default();
        cfg.difficulty = "标准".into();
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::HasConfirm,
            ocr: &o,
            streak: STUCK_CONFIRM_STREAK,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: cfg,
        };
        let mut m = CnMyLeague::new();
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Back));
    }

    #[test]
    fn a_match_in_progress_only_advances_with_rt() {
        let o = plain(&["下一步"]);
        let c = ctx(&o, Screen::InMatch);
        let mut m = CnMyLeague::new();
        assert_eq!(m.step(&c), StepOutcome::Yield, "比赛中没有「跳过比赛」就不按");
        assert!(m.in_match());
    }

    #[test]
    fn reset_forgets_every_budget() {
        let o = plain(&["即将进行的是关键比赛"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut m = CnMyLeague::new();
        m.step(&c);
        assert_eq!(m.key_match_rounds(), 1);
        m.reset();
        assert_eq!(m.key_match_rounds(), 0);
        assert_eq!(m.phase(), CnMlPhase::Home);
    }

    #[test]
    fn skip_match_uses_start_and_pause_guards_victory_banner() {
        let mut m = CnMyLeague::new();
        // 比赛中出现「跳过比赛」且无「累计进球」→ Start（Menu 键）
        let o_skip = plain(&["跳过比赛"]);
        assert_eq!(
            m.step(&ctx(&o_skip, Screen::InMatch)),
            StepOutcome::Act(ActionKind::Start)
        );
        // 进球庆祝「累计进球」同屏时禁止误触 Start
        let o_goal = plain(&["跳过比赛", "累计进球"]);
        assert_eq!(m.step(&ctx(&o_goal, Screen::InMatch)), StepOutcome::Yield);
        // 「确认跳过」→ UpConfirm；「对局获胜」→ Confirm（绝不按 Back）
        let o_confirm_skip = plain(&["确认跳过", "关闭"]);
        assert_eq!(
            m.step(&ctx(&o_confirm_skip, Screen::CnMatchPause)),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        let o_victory = plain(&["对局获胜"]);
        assert_eq!(
            m.step(&ctx(&o_victory, Screen::CnMatchPause)),
            StepOutcome::Act(ActionKind::Confirm)
        );
    }

    #[test]
    fn difficulty_overlay_beats_weekly_entry_popup() {
        // 实机 2026-12-15 反馈包复现：半透明「选择赛事等级」盖在我的联赛主页上，
        // 透出「前往比赛」「赛程表」，叠加前景「选择赛事等级」「确认」曾被 weekly_brain 误判为「周活动·入场弹窗」按 B 退回。
        let o = ocr(vec![
            word("选择赛事等级", 0.18, 0.11),
            word("选择符合你技术水平的难度级别", 0.30, 0.17),
            word("前往比赛", 0.13, 0.24),
            word("赛程表", 0.13, 0.45),
            word("我的联赛积分", 0.72, 0.12),
            word("新手", 0.10, 0.30),
            word("超级球星", 0.10, 0.60),
            word("取消", 0.30, 0.93),
            word("确认", 0.66, 0.93),
        ]);
        let c = ctx(&o, Screen::DifficultyPage);
        let mut m = CnMyLeague::new();
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Next));
        assert_eq!(m.phase(), CnMlPhase::Difficulty);
        // 即使 Screen 尚未识别成 DifficultyPage（如 MainMenu/HasConfirm），同样必须走难度页而不是 B 退回
        let mut m2 = CnMyLeague::new();
        assert_eq!(m2.step(&ctx(&o, Screen::MainMenu)), StepOutcome::Act(ActionKind::Next));
        assert_eq!(m2.phase(), CnMlPhase::Difficulty);
    }

    #[test]
    fn difficulty_split_ocr_words_and_purchase_priority() {
        // OCR 把「选择赛事等级」拆成两个词，且开启自动买经验加成时，仍必须优先走难度页而非购买或 B 退回。
        let o = ocr(vec![
            word("选择", 0.15, 0.11),
            word("赛事等级", 0.23, 0.11),
            word("前往比赛", 0.13, 0.24),
            word("赛程表", 0.13, 0.45),
            word("超级球星", 0.10, 0.60),
            word("取消", 0.30, 0.93),
            word("确认", 0.66, 0.93),
        ]);
        let mut cfg = ModuleConfig::default();
        cfg.buy_exp_boost = true;
        cfg.exp_boost_level = "4x".into();
        let mut m = CnMyLeague::new();
        m.apply_config(&cfg);
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::DifficultyPage,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[],
            config: cfg,
        };
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Next));
        assert_eq!(m.phase(), CnMlPhase::Difficulty);
    }

    #[test]
    fn league_home_clicks_go_match_first_then_falls_back_to_dpad() {
        let o = ocr(vec![
            word("前往比赛", 0.14, 0.25),
            word("赛程表", 0.14, 0.48),
            word("兑换积分", 0.42, 0.48),
        ]);
        let c = ctx(&o, Screen::LeaguePage);
        let mut m = CnMyLeague::new();

        // 第 1 次：优先后台点击 OCR 定位到的「前往比赛」
        assert_eq!(m.step(&c), StepOutcome::Wait);
        let fx1 = m.take_effects();
        assert!(fx1.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, foreground: false, .. }
            if (*x - 0.14).abs() < 1e-6 && (*y - 0.25).abs() < 1e-6
        )));

        // 第 2 次：再次后台点击
        m.cooldown = 0;
        assert_eq!(m.step(&c), StepOutcome::Wait);
        let fx2 = m.take_effects();
        assert!(fx2.iter().any(|e| matches!(e, SideEffect::Click { foreground: false, .. })));

        // 第 3 次：回退原 7 键手柄归位（首键为 Up）
        m.cooldown = 0;
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Up));
    }

    #[test]
    fn weekly_residual_difficulty_still_backs_out() {
        // 若启动我的联赛时恰好停在周活动的难度页（含周活动特征词、无联赛背景词且未进过联赛主页），
        // 必须识别为残留页按 B 退回，绝不能误开周活动比赛。
        let o = ocr(vec![
            word("选择赛事等级", 0.18, 0.11),
            word("新手", 0.10, 0.30),
            word("超级球星", 0.10, 0.60),
            word("总活动积分", 0.72, 0.25),
            word("主要奖励", 0.72, 0.55),
        ]);
        let mut m = CnMyLeague::new();
        assert_eq!(
            m.step(&ctx(&o, Screen::DifficultyPage)),
            StepOutcome::Act(ActionKind::Back)
        );
    }

    #[test]
    fn restricted_difficulty_page_is_not_key_match_popup() {
        let popup = ocr(vec![
            word("即将进行的是关键比赛", 0.50, 0.42),
            word("确定", 0.50, 0.59),
            word("取消", 0.50, 0.68),
        ]);
        let restricted = ocr(vec![
            word("选择赛事等级", 0.18, 0.11),
            word("即将进行的是关键比赛", 0.28, 0.22),
            word("你的赛事等级选项已受到限制", 0.28, 0.27),
            word("超级球星", 0.14, 0.42),
            word("传奇", 0.14, 0.52),
            word("取消", 0.40, 0.90),
            word("确认", 0.60, 0.90),
        ]);
        assert!(is_key_match_popup(&popup));
        assert!(!is_key_match_popup(&restricted));

        let mut m = CnMyLeague::new();
        assert_eq!(m.step(&ctx(&popup, Screen::KeyMatchDialog)), StepOutcome::Act(ActionKind::Next));
        assert_eq!(m.key_match_rounds(), 1);
        m.queue.clear();
        m.cooldown = 0;

        // 即使上游误传 KeyMatchDialog，受限难度页也必须走难度页而非弹窗第 ② 轮
        assert_eq!(m.step(&ctx(&restricted, Screen::KeyMatchDialog)), StepOutcome::Act(ActionKind::Next));
        assert_eq!(m.phase(), CnMlPhase::Difficulty);
        assert_eq!(m.key_match_rounds(), 0);
    }

    #[test]
    fn key_match_rounds_survive_b_back_to_league_home() {
        let popup = ocr(vec![
            word("即将进行的是关键比赛", 0.50, 0.42),
            word("确定", 0.50, 0.59),
            word("取消", 0.50, 0.68),
        ]);
        let home = ocr(vec![word("前往比赛", 0.14, 0.25), word("赛程表", 0.14, 0.48)]);
        let mut m = CnMyLeague::new();
        for _ in 0..7 {
            m.queue.clear();
            m.cooldown = 0;
            let _ = m.step(&ctx(&popup, Screen::KeyMatchDialog));
        }
        assert_eq!(m.key_match_rounds(), 7);
        m.queue.clear();
        m.cooldown = 0;
        let _ = m.step(&ctx(&home, Screen::LeaguePage));
        assert_eq!(m.key_match_rounds(), 7, "回主页重试不得清零弹窗轮次，避免第 ⑦/⑧ 轮死循环");
    }

    #[test]
    fn modern_difficulty_resets_round_after_leaving_page() {
        let diff = ocr(vec![
            word("选择赛事等级", 0.18, 0.11),
            word("新手", 0.14, 0.30),
            word("传奇", 0.14, 0.52),
            word("取消", 0.40, 0.90),
            word("确认", 0.60, 0.90),
        ]);
        let home = ocr(vec![word("前往比赛", 0.14, 0.25), word("赛程表", 0.14, 0.48)]);
        let mut m = CnMyLeague::new();
        m.seen_league_home = true;
        for _ in 0..5 {
            m.queue.clear();
            m.cooldown = 0;
            let _ = m.step(&ctx(&diff, Screen::DifficultyPage));
        }
        assert!(m.diff_round >= 5);
        m.queue.clear();
        m.cooldown = 0;
        let _ = m.step(&ctx(&home, Screen::LeaguePage));
        assert_eq!(m.diff_round, 0);
    }

    #[test]
    fn fulltime_stats_page_never_clicks_highlights_or_team_name() {
        // 实机 2027-01-02 13:30:39（133039_dump.png）端到端回归：
        // 全场统计页同时出现队名 BANGKOK UNITED（y≈0.557）、底栏 [Y 精彩回放] 与被拆词的 [RT 下一步]。
        let o = ocr(vec![
            OcrWord::new("全场", 0.500, 0.080, 0.08, 0.03),
            OcrWord::new("BANGKOK UNITED", 0.320, 0.557, 0.22, 0.03),
            OcrWord::new("Y", 0.390, 0.925, 0.03, 0.03),
            OcrWord::new("精彩回放", 0.500, 0.925, 0.16, 0.03),
            OcrWord::new("RT", 0.800, 0.925, 0.04, 0.03),
            OcrWord::new("下一", 0.870, 0.925, 0.05, 0.03),
            OcrWord::new("步", 0.920, 0.925, 0.03, 0.03),
        ]);
        let mut m = CnMyLeague::new();
        for streak in [3u32, 4u32] {
            let mut c = ctx(&o, Screen::FullTime);
            c.streak = streak;
            assert_eq!(m.step(&c), StepOutcome::Wait);
            let effects = m.take_effects();
            let click = effects.iter().find_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((*x, *y)),
                _ => None,
            });
            let (x, y) = click.expect("第 3/4 轮必须发出鼠标点击");
            assert!(
                !(0.35..=0.65).contains(&x),
                "第 {streak} 轮绝不能点中 [Y 精彩回放]（x={x:.3}, y={y:.3}）"
            );
            assert!(
                (y - 0.557).abs() > 0.10,
                "第 {streak} 轮绝不能误中队名 BANGKOK UNITED（x={x:.3}, y={y:.3}）"
            );
            assert!(
                x >= 0.78 && y >= 0.88,
                "第 {streak} 轮应安全落在右下角下一步区域，实际 ({x:.3}, {y:.3})"
            );
        }

        // 若单框 "RT 下一步 >" 完整可读，第 3 轮应直接点在右侧按钮位置而非队名或回放
        let o_intact = ocr(vec![
            OcrWord::new("全场", 0.500, 0.080, 0.08, 0.03),
            OcrWord::new("BANGKOK UNITED", 0.320, 0.557, 0.22, 0.03),
            OcrWord::new("Y", 0.390, 0.925, 0.03, 0.03),
            OcrWord::new("精彩回放", 0.500, 0.925, 0.16, 0.03),
            OcrWord::new("RT 下一步 >", 0.890, 0.925, 0.14, 0.03),
        ]);
        let mut m2 = CnMyLeague::new();
        let mut c3 = ctx(&o_intact, Screen::FullTime);
        c3.streak = 3;
        assert_eq!(m2.step(&c3), StepOutcome::Wait);
        let fx = m2.take_effects();
        let (x, y) = fx
            .iter()
            .find_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .expect("第 3 轮必须发出鼠标点击");
        assert!((x - 0.890).abs() < 1e-6 && (y - 0.925).abs() < 1e-6);
    }
}
