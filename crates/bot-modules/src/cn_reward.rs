//! 国服周活动「活动内升级奖励」两页 + 两个领取结果弹窗。对应正式版
//! `Scenarios/CnWeekly/CnWeeklyBrain.SquadReward.cs` + `CnWeeklyScenario.SquadReward.cs`。
//!
//! # 这三类页面为什么要单独一份
//!
//! 正式版注释原话（2026-11-25 国服实机，用户流程）：
//!
//! > 赛后「活动内升级奖励」链：阵容奖励（六卡评级选组）→ 特殊奖励（等级数字选最小）
//! > → 两个领取结果弹窗。这三类页面与阶段无关（赛后可能落在 Flow 或 LaunchReady），
//! > 且底栏只有「RT 下一步」，交给阶段分派会被当普通确认页直接跳过 →
//! > **在阶段分派之前一律先接住**。
//!
//! 不接住的后果不是「少拿一个奖励」，是「整场白打」：
//!
//! * 阵容奖励页 / 特殊奖励页落到通用「下一步」→ 一个奖励都选不到；
//! * 结果弹窗背景是活动主页（`前往比赛`/`通关奖励` 都能读到）→ 被判成主页按 A
//!   前往比赛，**弹窗永远关不掉**；
//! * 更糟的一次（2026-11-25 实机）：单卡版特殊奖励页判不出来 → 共享层当
//!   `LeagueInfoPage` → 鼠标在下一步上空点**三千多次、卡了近两个小时**。
//!
//! # 三条硬规则（不许简化）
//!
//! 1. **页级硬上限 25 轮**：无论哪一环失败，本页累计 25 轮还没离开就打 Error
//!    并按 B 脱身，交给外层重新进活动 —— 绝不允许在同一页无限打转。
//! 2. **评级优先读颜色，不是读字形**：实机标定 A=青(16,229,247)/B=绿(14,230,35)/
//!    C=黄绿(222,231,15)/D=橙(254,194,21)，四者色相相隔很远；OCR 常把单字母读丢
//!    或读成符号。颜色读不出才退回 OCR 单字母。
//! 3. **同分/同数保留下标小的**（= 前锋 > 中场 > 后场）：只在**严格**更优时才换。

use bot_vision::region::{count_blue_ref, to_reference};
use bot_vision::OcrResult;

use bot_engine::{ActionKind, SideEffect};
use crate::{ModuleContext, StepOutcome};

// ===========================================================================
// 常量（全部来自 1280×720 实机帧标定，与正式版逐值一致）
// ===========================================================================

/// 三块面板中心 X 的兜底几何（实机帧标定：三块面板 120..447 / 495..805 / 828..1158）。
pub const REWARD_PANEL_X: [f64; 3] = [0.2215, 0.508, 0.776];
/// 面板标题行的 Y 兜底（「前锋捆绑包」/「前锋球员等级提升」中心 y≈0.271）。
pub const REWARD_TITLE_Y: f64 = 0.271;
/// 评级字母所在的行（y≈0.710）与左右两卡的横向偏移（相对面板中心）。
pub const GRADE_Y: f64 = 0.710;
pub const GRADE_LEFT_DX: f64 = -0.059;
pub const GRADE_RIGHT_DX: f64 = 0.060;
/// 评级字母白名单（卡底右下角那枚大字；S 目前未在实机出现，预留）。
pub const GRADE_LETTERS: &str = "ABCDS";
/// 特殊奖励里「不选」的等级上限（用户 2026-11-25：大于 40 的一律不选）。
pub const LEVEL_REWARD_MAX_SELECTABLE: i64 = 40;
/// 「已选」蓝底判定阈值（蓝底帧该区域约 1700+ 命中，白底约 0）。
pub const CHOSEN_BLUE_REF: i32 = 300;
/// 本页累计多少轮还没离开就按 B 脱身（正式版 25 轮 ≈ 40 秒）。
pub const PAGE_ROUND_LIMIT: u32 = 25;
/// 选卡阶段最多重认几拍（三拍仍读不全时，仅在确认可选按钮中择一；无可选证据则保留现场暂停）。
pub const PICK_READ_TRIES: u32 = 3;

// ===========================================================================
// 数据类型
// ===========================================================================

/// 三块面板（UI 从左到右固定顺序，也是同分时的优先级：前锋 > 中场 > 后场）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewardSlot {
    Forward = 0,
    Midfield = 1,
    Backfield = 2,
}

impl RewardSlot {
    pub fn from_index(i: usize) -> Self {
        match i {
            1 => Self::Midfield,
            2 => Self::Backfield,
            _ => Self::Forward,
        }
    }

    /// 面板中文名（日志用）。
    pub fn name(self) -> &'static str {
        match self {
            Self::Forward => "前锋",
            Self::Midfield => "中场",
            Self::Backfield => "后场",
        }
    }
}

/// 一块面板的定位结果：标题词中心 + 是否来自 OCR。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RewardPanel {
    pub x: f64,
    pub y: f64,
    pub from_ocr: bool,
}

/// 选择结论（纯数据，供场景层点击与验证）。
#[derive(Debug, Clone, PartialEq)]
pub struct RewardChoice {
    /// 选中的面板。
    pub slot: RewardSlot,
    /// 该面板中心的归一化 X（验证「已选」蓝底用）。
    pub panel_x: f64,
    /// 鼠标点击点（面板标题词中心）。
    pub click_x: f64,
    pub click_y: f64,
    /// 用于比较的数值：阵容奖励 = 两卡评级之和，特殊奖励 = 面板上的等级数字 / 球员总评。
    pub value: i64,
    /// 六卡/三卡明细（写日志用，现场据此核对读得对不对）。
    pub detail: String,
    /// 是否所有参与比较的字段都读全了（false = 有字读不出，结论仍可用但需留意）。
    pub complete: bool,
}

// ===========================================================================
// 两页的界面判定
// ===========================================================================

/// 统计含某词的**词**数（等价 C# `MergedWords.Count(w => w.NormText.Contains(..))`）。
///
/// 这里刻意用 `ocr.words` 而不是 `ocr.lines()`：三块面板的标题「前锋捆绑包 / 中场捆绑包 /
/// 后场捆绑包」处在同一行（y 都是 0.271），按行合并后只会数出 1 条 —— 那 `bundles >= 2`
/// 这条判据就永远不成立。C# 的 `MergedWords` 里同一行的词虽然被拼进一条 NormText，
/// 但三块面板的标题之间有十几个字符的间隔，实际是三条；用词数最接近原意。
fn merged_word_count(ocr: &OcrResult, keyword: &str) -> usize {
    ocr.words
        .iter()
        .filter(|w| {
            let t = w.norm();
            t.norm().contains(keyword)
        })
        .count()
}

/// 阵容奖励面板标题关键词（旧版「xx捆绑包」，新版晋级之路改名「xx晋级包 / xx组合包」）。
const SQUAD_BUNDLE_KEYWORDS: [&str; 3] = ["捆绑包", "晋级包", "组合包"];

fn bundle_word_count(ocr: &OcrResult) -> usize {
    ocr.words
        .iter()
        .filter(|w| {
            let t = w.norm();
            let s = t.norm();
            SQUAD_BUNDLE_KEYWORDS.iter().any(|kw| s.contains(kw))
        })
        .count()
}

/// 「阵容奖励」选择页：固定词 阵容奖励 / 阵容强化奖励 + 三块面板标题「xx 捆绑包 / 晋级包 / 组合包」。
///
/// 不用卡名（奥利·沃特金斯…）、不用球员评分数字 —— 那些每周轮换（可变内容禁令）。
pub fn is_squad_reward_pick(ocr: &OcrResult) -> bool {
    let bundles = bundle_word_count(ocr);
    if bundles >= 2 {
        return true;
    }
    let title = ocr.joined_contains_any(&["阵容奖励", "阵容强化奖励"]);
    title
        && (bundles >= 1
            || (ocr.joined_contains("前锋") && ocr.joined_contains("中场"))
            || (ocr.joined_contains("中场") && ocr.joined_contains("后场")))
}

/// 「特殊奖励」选择页：固定词 特殊奖励 / 等级强化奖励 + 卡面「球员等级提升（至 N 级）」。
///
/// 与「阵容奖励」页互斥（那页没有「等级提升」，这页没有「捆绑包」），不会互相误判。
///
/// ★ 单卡版（同一页的另一套奖励）：标题仍是「特殊奖励」，三块面板标题写成
/// 「前场球员 / 中场球员 / 后场球员」（不是「xx 球员等级提升」），每块只印一张球员卡。
/// 旧判据只认「等级提升」→ 这页判 None → 被共享层当 `LeagueInfoPage`，
/// 鼠标在下一步上空点三千多次、整场卡死（用户 2026-11-25 实机）。
/// 新版晋级之路「增能教练」三选一页（「增能教练」/「选择一个增能教练加入球队」）。
pub fn is_booster_coach_pick(ocr: &OcrResult) -> bool {
    if ocr.joined_contains_any(&["前往比赛", "通关奖励"]) {
        return false;
    }
    ocr.joined_contains("选择一个增能教练")
        || (ocr.joined_contains("增能教练") && ocr.joined_contains("加入球队"))
        || (ocr.joined_contains("增能教练") && ocr.joined_contains("下一步"))
}

const GENERIC_THREE_PICK_EXCLUDE: [&str; 12] = [
    "前往比赛",
    "通关奖励",
    "活动说明",
    "活动时间",
    "活动类型",
    "挑战清单",
    "对阵电脑",
    "对阵玩家",
    "活动设置",
    "比赛历史",
    "使用物品",
    "消耗我的联赛积分",
];

fn is_excluded_reward_page(ocr: &OcrResult) -> bool {
    ocr.joined_contains_any(&GENERIC_THREE_PICK_EXCLUDE)
}

/// 通用赛后三选一保底识别（应对后续文案/标题/卡片结构改动）：
/// 排除活动主页/说明/列表/购买弹窗及六卡捆绑包后，若卡片按钮带（y 0.64~0.80）出现 ≥2 枚
/// 「选择 / 已选择 / 已选」按钮，或底栏同时出现「选择一个…」与「下一步」，即认作三选一奖励页。
pub fn is_generic_three_pick(ocr: &OcrResult) -> bool {
    if is_excluded_reward_page(ocr) || bundle_word_count(ocr) >= 1 {
        return false;
    }
    let pick_buttons = ocr
        .words
        .iter()
        .filter(|w| {
            let cy = w.center_y();
            if !(0.64..=0.80).contains(&cy) {
                return false;
            }
            let t = w.norm();
            matches!(t.norm(), "选择" | "已选择" | "已选")
        })
        .count();
    if pick_buttons >= 2 {
        return true;
    }
    ocr.joined_contains("选择一个") && ocr.joined_contains("下一步")
}

pub fn is_level_reward_pick(ocr: &OcrResult) -> bool {
    if is_booster_coach_pick(ocr) {
        return true;
    }
    // 新版晋级之路「超级球员」单卡三选一（「选择一个超级球员加入球队」，按总评最高且同分选左）
    // 以及「增幅道具」三选一（排除主页「前往比赛/通关奖励」里的「超级球员x1 / 增幅道具x1」字样）
    if !ocr.joined_contains("前往比赛") && !ocr.joined_contains("通关奖励") {
        if ocr.joined_contains("选择一个超级球员")
            || (ocr.joined_contains("超级球员") && ocr.joined_contains("加入球队"))
            || (ocr.joined_contains("超级球员") && ocr.joined_contains("下一步"))
            || ocr.joined_contains("选择一个增幅道具")
            || (ocr.joined_contains("增幅道具") && ocr.joined_contains("下一步"))
        {
            return true;
        }
    }
    let title = ocr.joined_contains_any(&["特殊奖励", "等级强化奖励"]);
    if !title {
        return is_generic_three_pick(ocr);
    }
    if merged_word_count(ocr, "等级提升") >= 1 {
        return true;
    }
    // 单卡版：≥2 块「xx球员」面板标题（y 0.18~0.35）+ 底栏「选择一个阵容强化奖励」，
    // 且没有「捆绑包/晋级包/组合包」（有则是六卡版，归 is_squad_reward_pick）。
    // 与引擎 classify.rs 对齐：局部漏读时「特殊奖励/等级强化奖励 + 下一步 / 位置组合」（非排除页且无捆绑包）也认作特殊奖励页。
    let has_bundle = bundle_word_count(ocr) >= 1;
    if !has_bundle
        && !is_excluded_reward_page(ocr)
        && (ocr.joined_contains("下一步")
            || (ocr.joined_contains("前锋") && ocr.joined_contains("中场"))
            || (ocr.joined_contains("前场") && ocr.joined_contains("中场"))
            || (ocr.joined_contains("中场") && ocr.joined_contains("后场")))
    {
        return true;
    }
    let player_panels = ocr
        .words
        .iter()
        .filter(|w| {
            let cy = w.center_y();
            cy > 0.18 && cy < 0.35 && w.norm().norm().contains("球员")
        })
        .count();
    (!has_bundle && player_panels >= 2 && ocr.joined_contains("阵容强化奖励"))
        || is_generic_three_pick(ocr)
}

/// 选完两页奖励后连弹的两个领取结果弹窗：
/// ①「新球员加入！/二位球员已经加入你的挑战阵容」②「奖励已发放至收件箱」+ 金币。
///
/// 两者都是单键「确定」，背景是活动主页（`前往比赛`/`通关奖励` 都能读到）——
/// 不先认出来会被主页分支按 A 前往比赛，弹窗永远关不掉。
pub fn is_reward_result_popup(ocr: &OcrResult) -> bool {
    let title = ocr.joined_contains_any(&[
        "新球员加入", "加入你的挑战阵容", "加入你的阵容",
        "已发放至收件箱", "奖励已发放", "道具已发放",
    ]);
    if !title {
        return false;
    }
    // 弹窗按钮在下半屏；上方的页眉/说明不算。
    // 只认「整词 2~4 字的确定/确认」——合并长行（`确定奖励累计领取210次`）不算，
    // 那条正是把落点拖到 x=0.716 的事故源。
    for w in &ocr.words {
        if w.center_y() < 0.55 {
            continue;
        }
        let t = w.norm();
        let t = t.norm();
        let n = t.chars().count();
        if (2..=4).contains(&n)
            && (t.starts_with("确定") || t.starts_with("确认") || t.starts_with("確定"))
        {
            return true;
        }
        if t.eq_ignore_ascii_case("ok") {
            return true;
        }
    }
    false
}

/// 「奖励已发放至收件箱」版弹窗（「确定」比「新球员加入」高 0.08）。
pub fn reward_popup_is_inbox(ocr: &OcrResult) -> bool {
    ocr.joined_contains_any(&["收件箱", "已发放"])
}

/// 结果弹窗的按钮行兜底坐标（两版不同）。
pub const INBOX_OK: (f64, f64) = (0.500, 0.794);
pub const NEW_PLAYER_OK: (f64, f64) = (0.500, 0.877);
/// 结果弹窗的推进词表。
pub const POPUP_OK_WORDS: [&str; 5] = ["确定", "確認", "确认", "確定", "OK"];

/// 按弹窗版本挑按钮行兜底。
pub fn reward_popup_button_row(ocr: &OcrResult) -> (f64, f64) {
    if reward_popup_is_inbox(ocr) {
        INBOX_OK
    } else {
        NEW_PLAYER_OK
    }
}

// ===========================================================================
// 面板定位
// ===========================================================================

/// 三块面板的标题位置。优先用 OCR 读到的标题词（含「前锋/中场/后场」前缀即按名归位），
/// 读不到的那块退回固定几何 —— 两页布局一致，固定几何与 OCR 值只差几个千分点。
///
/// `title_keyword`：阵容奖励页用「捆绑包」，特殊奖励页用「球员」。
pub fn panels(ocr: &OcrResult, title_keyword: &str) -> [RewardPanel; 3] {
    let mut found: [Option<(f64, f64)>; 3] = [None, None, None];
    for w in &ocr.words {
        let cy = w.center_y();
        if cy < 0.18 || cy > 0.35 {
            continue; // 标题行（卡底「提升至 N 级」在 0.65，不吃）
        }
        let t = w.norm();
        let t = t.norm();
        let matched = if title_keyword == "捆绑包" {
            SQUAD_BUNDLE_KEYWORDS.iter().any(|kw| t.contains(kw))
        } else {
            t.contains(title_keyword)
        };
        if !matched {
            continue;
        }
        let slot = if t.contains("前锋") || t.contains("前场") {
            0
        } else if t.contains("中场") {
            1
        } else if t.contains("后场") || t.contains("后卫") {
            2
        } else {
            continue;
        };
        if found[slot].is_none() {
            found[slot] = Some((w.x, w.y));
        }
    }
    let mut out = [RewardPanel {
        x: 0.0,
        y: REWARD_TITLE_Y,
        from_ocr: false,
    }; 3];
    for s in 0..3 {
        out[s] = match found[s] {
            Some((x, y)) => RewardPanel {
                x,
                y,
                from_ocr: true,
            },
            None => RewardPanel {
                x: REWARD_PANEL_X[s],
                y: REWARD_TITLE_Y,
                from_ocr: false,
            },
        };
    }
    out
}

// ===========================================================================
// 评级字母（阵容奖励）
// ===========================================================================

/// 评级字母 → 分数（求和用：A=4 B=3 C=2 D=1 S=5）。未知字母记 0。
pub fn grade_score(grade: Option<char>) -> i64 {
    match grade {
        Some('S') => 5,
        Some('A') => 4,
        Some('B') => 3,
        Some('C') => 2,
        Some('D') => 1,
        _ => 0,
    }
}

/// 色相分段（实机帧标定，段间留空档拒噪声）：
/// D 橙 28~52 / C 黄绿 52~92 / B 绿 108~156 / A 青 168~208。
fn hue_class(r: i32, g: i32, b: i32) -> Option<char> {
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let d = (mx - mn) as f64;
    if d <= 0.0 {
        return None;
    }
    let mut h = if mx == r {
        60.0 * (((g - b) as f64 / d) % 6.0)
    } else if mx == g {
        60.0 * ((b - r) as f64 / d + 2.0)
    } else {
        60.0 * ((r - g) as f64 / d + 4.0)
    };
    if h < 0.0 {
        h += 360.0;
    }
    if (28.0..52.0).contains(&h) {
        Some('D')
    } else if (52.0..92.0).contains(&h) {
        Some('C')
    } else if (108.0..156.0).contains(&h) {
        Some('B')
    } else if (168.0..208.0).contains(&h) {
        Some('A')
    } else {
        None
    }
}

/// 区域主色 → 评级字母（只在字母窗口内找高饱和像素，背景白/深蓝都被饱和度筛掉）。
///
/// 窗口 = `cx±0.030` / `cy±0.022`；字母笔画在 1280×720 上约 300~460 像素，
/// 换算到基准分辨率后低于 60 视为噪声。
pub fn grade_by_color(frame: (&[u8], u32, u32), cx: f64, cy: f64) -> Option<char> {
    let (bgra, w, h) = frame;
    if w < 100 || h < 100 || bgra.len() < (w * h * 4) as usize {
        return None;
    }
    let x0 = ((w as f64 * (cx - 0.030)) as i64).max(0) as u32;
    let x1 = ((w as f64 * (cx + 0.030)) as i64).min(w as i64) as u32;
    let y0 = ((h as f64 * (cy - 0.022)) as i64).max(0) as u32;
    let y1 = ((h as f64 * (cy + 0.022)) as i64).min(h as i64) as u32;
    // 下标：0=D 1=C 2=B 3=A
    let mut counts = [0i32; 4];
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            let mx = r.max(g).max(b);
            if mx < 120 {
                continue; // 太暗：黑描边/暗背景
            }
            let mn = r.min(g).min(b);
            if ((mx - mn) as f64) < mx as f64 * 0.55 {
                continue; // 低饱和：白底、灰影、深蓝底都不算
            }
            match hue_class(r, g, b) {
                Some('D') => counts[0] += 1,
                Some('C') => counts[1] += 1,
                Some('B') => counts[2] += 1,
                Some('A') => counts[3] += 1,
                _ => {}
            }
        }
    }
    let mut best = None;
    let mut best_count = 0;
    for (k, &c) in counts.iter().enumerate() {
        if c > best_count {
            best = Some(k);
            best_count = c;
        }
    }
    let best = best?;
    let letters = ['D', 'C', 'B', 'A'];
    if to_reference(best_count, w, h) >= 60 {
        Some(letters[best])
    } else {
        None
    }
}

/// OCR 兜底：字母行（y 0.64~0.78）里离期望 X 最近的单字母词。
pub fn read_grade_word(ocr: &OcrResult, cx: f64) -> Option<char> {
    let mut best: Option<char> = None;
    let mut best_dx = 0.035;
    for w in &ocr.words {
        let cy = w.center_y();
        if !(0.64..=0.78).contains(&cy) {
            continue;
        }
        let t = w.norm();
        let t = t.norm().trim().to_uppercase();
        let mut cs = t.chars();
        let (Some(c), None) = (cs.next(), cs.next()) else {
            continue;
        };
        if !GRADE_LETTERS.contains(c) {
            continue;
        }
        let dx = (w.x - cx).abs();
        if dx >= best_dx {
            continue;
        }
        best_dx = dx;
        best = Some(c);
    }
    best
}

/// 整行兜底：字母行里读到 6 枚单字母时，按 X 从左到右两两分组
/// （不依赖面板几何，窗口比例/分辨率变化导致期望 X 偏移时仍能读全六卡）。
pub fn read_grade_row(ocr: &OcrResult) -> Option<[Option<char>; 6]> {
    let mut row: Vec<(f64, char)> = Vec::new();
    for w in &ocr.words {
        let cy = w.center_y();
        if !(0.64..=0.78).contains(&cy) {
            continue;
        }
        let t = w.norm();
        let t = t.norm().trim().to_uppercase();
        let mut cs = t.chars();
        let (Some(c), None) = (cs.next(), cs.next()) else {
            continue;
        };
        if !GRADE_LETTERS.contains(c) {
            continue;
        }
        row.push((w.x, c));
    }
    if row.len() != 6 {
        return None; // 多/少都不猜：数量不对说明读到别的单字母了
    }
    row.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = [None; 6];
    for (i, (_, c)) in row.iter().enumerate() {
        out[i] = Some(*c);
    }
    Some(out)
}

/// 读一块面板里第 index 张卡（0=左 1=右）的评级字母。**颜色优先**，读不出才用 OCR 单字母。
pub fn read_grade(
    ocr: &OcrResult,
    frame: Option<(&[u8], u32, u32)>,
    panel_x: f64,
    index: usize,
) -> Option<char> {
    let cx = panel_x + if index == 0 { GRADE_LEFT_DX } else { GRADE_RIGHT_DX };
    if let Some(f) = frame {
        if let Some(g) = grade_by_color(f, cx, GRADE_Y) {
            return Some(g);
        }
    }
    read_grade_word(ocr, cx)
}

// ===========================================================================
// 阵容奖励决策
// ===========================================================================

/// 阵容奖励决策：六卡评级两两求和 → 选分最高的一组；同分按 前锋 > 中场 > 后场。
///
/// 只有一块面板两张卡都读全才参与「完整」比较；都不完整时退一步用已读出的评级相加
/// （`complete=false`）；全读不出返回 None（调用方按重试处理，**不盲点**）。
pub fn plan_squad_reward(ocr: &OcrResult, frame: Option<(&[u8], u32, u32)>) -> Option<RewardChoice> {
    let panels = panels(ocr, "捆绑包");
    let disabled: [bool; 3] = std::array::from_fn(|s| is_slot_disabled(ocr, panels[s].x));
    let row = read_grade_row(ocr); // 六枚单字母可读时按 X 两两分组，作为期望位置读不出时的兜底
    let mut scores = [0i64; 3];
    let mut complete = [false; 3];
    let mut desc: [String; 3] = std::array::from_fn(|_| String::new());
    for s in 0..3 {
        let l = read_grade(ocr, frame, panels[s].x, 0).or_else(|| row.and_then(|r| r[s * 2]));
        let r = read_grade(ocr, frame, panels[s].x, 1).or_else(|| row.and_then(|r| r[s * 2 + 1]));
        scores[s] = grade_score(l) + grade_score(r);
        complete[s] = l.is_some() && r.is_some();
        desc[s] = format!(
            "{} {}+{}={}{}",
            RewardSlot::from_index(s).name(),
            l.map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
            r.map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
            scores[s],
            if disabled[s] { "[禁用]" } else { "" }
        );
    }
    let mut pick: Option<usize> = None;
    let mut all_complete = false;
    for pass in 0..2 {
        if pick.is_some() {
            break;
        }
        let need_complete = pass == 0;
        for s in 0..3 {
            if disabled[s] {
                continue;
            }
            if need_complete && !complete[s] {
                continue;
            }
            if !need_complete && scores[s] <= 0 {
                continue;
            }
            // 严格大于才换：同分保留下标小的 = 前锋 > 中场 > 后场
            match pick {
                None => pick = Some(s),
                Some(p) if scores[s] > scores[p] => pick = Some(s),
                _ => {}
            }
        }
        if pick.is_some() {
            all_complete = need_complete;
        }
    }
    let pick = pick?;
    let p = panels[pick];
    Some(RewardChoice {
        slot: RewardSlot::from_index(pick),
        panel_x: p.x,
        click_x: p.x,
        click_y: p.y,
        value: scores[pick],
        detail: desc.join(" | "),
        complete: all_complete,
    })
}

// ===========================================================================
// 等级数字 / 球员总评（特殊奖励）
// ===========================================================================

/// 从文本里抽第一个 1~3 位正整数（等价 C# 的 `Regex.Match(@"(\d{1,3})")`）。
fn first_positive_int(text: &str) -> Option<i64> {
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            cur.push(c);
            if cur.len() == 3 {
                break;
            }
        } else if !cur.is_empty() {
            break;
        }
    }
    if cur.is_empty() {
        return None;
    }
    cur.parse::<i64>().ok().filter(|v| *v > 0)
}

/// 词文本是否整个就是 2~3 位整数（等价 C# 的 `Regex.Match(@"^(\d{2,3})$")`）。
fn whole_int(text: &str) -> Option<i64> {
    let t = text.trim();
    if !(2..=3).contains(&t.chars().count()) || !t.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse::<i64>().ok()
}

/// 读一块面板卡底的「球员等级提升至 N 级」里的 N。
///
/// 只在该面板 `x±0.13`、y 0.60~0.70 的带内找数字词（面板间距 0.286，不会串门）；
/// 词可能被 OCR 拆成「球员等级提升至」+「26级」，也可能并成一整行，两种都能取到。
pub fn read_level_number(ocr: &OcrResult, panel_x: f64) -> Option<i64> {
    let mut best: Option<i64> = None;
    let mut best_dx = f64::MAX;
    for w in &ocr.words {
        let cy = w.center_y();
        if !(0.60..=0.70).contains(&cy) {
            continue;
        }
        let dx = (w.x - panel_x).abs();
        if dx > 0.13 {
            continue;
        }
        let t = w.norm();
        let Some(v) = first_positive_int(t.norm()) else {
            continue;
        };
        if dx >= best_dx {
            continue;
        }
        best_dx = dx;
        best = Some(v);
    }
    best
}

/// 读一块面板里那张卡的**球员总评**（单卡版「特殊奖励」：卡面左上角那枚 2 位数，实机 84/80/81）。
///
/// 窗口取 `panelX±0.09` / y 0.35~0.46（实机帧：84 @(0.190,0.397)、80 @(0.468,0.397)、
/// 81 @(0.746,0.397)，面板中心 0.221/0.499/0.777，横向偏移恒为 -0.031，不会串门）。
/// 只认 40~110 的整数，别把评级/星级当总评。
pub fn read_card_rating(ocr: &OcrResult, panel_x: f64) -> Option<i64> {
    let mut best: Option<i64> = None;
    let mut best_dx = f64::MAX;
    for w in &ocr.words {
        let cy = w.center_y();
        if !(0.35..=0.46).contains(&cy) {
            continue;
        }
        let dx = (w.x - panel_x).abs();
        if dx > 0.09 {
            continue;
        }
        let t = w.norm();
        let Some(v) = whole_int(t.norm()) else {
            continue;
        };
        if !(40..=110).contains(&v) {
            continue;
        }
        if dx >= best_dx {
            continue;
        }
        best_dx = dx;
        best = Some(v);
    }
    best
}

/// 统计单卡面板上方（`y ∈ [0.235, 0.335]`）金色技能框像素数（换算到 1280×720 基准）。
///
/// 实机 2026-12-06「超级球员」页：2 个黄框的金色像素约是 1 个黄框的 2 倍；
/// 当球员总评数字读不出时，用黄框数量兜底（严格多出 25% 才换，同数量保留最左）。
fn count_gold_badge_ref(frame: Option<(&[u8], u32, u32)>, panel_x: f64) -> i32 {
    let Some((bgra, w, h)) = frame else {
        return 0;
    };
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return 0;
    }
    let x0 = ((w as f64 * (panel_x - 0.080)) as i64).max(0) as u32;
    let x1 = ((w as f64 * (panel_x + 0.080)) as i64).min(w as i64) as u32;
    let y0 = ((h as f64 * 0.235) as i64).max(0) as u32;
    let y1 = ((h as f64 * 0.335) as i64).min(h as i64) as u32;
    let mut hits = 0i32;
    for y in y0..y1 {
        let row = (y * w) as usize * 4;
        for x in x0..x1 {
            let i = row + (x as usize) * 4;
            let b = bgra[i] as i32;
            let g = bgra[i + 1] as i32;
            let r = bgra[i + 2] as i32;
            if r >= 150 && g >= 110 && b <= 95 && (r - b) >= 75 && (g - b) >= 40 {
                hits += 1;
            }
        }
    }
    to_reference(hits, w, h)
}

/// 增能教练三选一决策（实机 2026-12-06）：
/// 1. 读每张卡中部绿色熟练度数字（`y ∈ [0.47, 0.59]`，`40..=110`），取每卡最大值；
/// 2. 读每张卡下方加成条（`y ∈ [0.57, 0.77]`，`+1 / +2` 求和）；
/// 3. 选数字最高的；数字一样选加成总和最多的；还一样在并列项里随机选一张。
pub fn plan_booster_coach_reward(ocr: &OcrResult) -> Option<RewardChoice> {
    let disabled: [bool; 3] = std::array::from_fn(|s| is_slot_disabled(ocr, REWARD_PANEL_X[s]));
    let mut max_nums = [0i64; 3];
    let mut boosts = [0i64; 3];
    let mut desc: [String; 3] = std::array::from_fn(|_| String::new());

    for s in 0..3 {
        let px = REWARD_PANEL_X[s];
        let mut best_num = 0i64;
        let mut boost_sum = 0i64;
        for w in &ocr.words {
            if (w.x - px).abs() > 0.145 {
                continue;
            }
            let cy = w.center_y();
            let t = w.norm();
            let raw = t.norm().trim();
            // 熟练度大数字（y 0.47~0.59，40..=110）
            if (0.47..=0.59).contains(&cy) {
                if let Some(v) = whole_int(raw) {
                    if (40..=110).contains(&v) && v > best_num {
                        best_num = v;
                    }
                }
            }
            // 下方加成条（y 0.57~0.77）：识别 "+1" / "+2" 等
            if (0.57..=0.77).contains(&cy) {
                if let Some(rest) = raw.strip_prefix('+') {
                    if let Some(v) = whole_int(rest) {
                        if (1..=10).contains(&v) {
                            boost_sum += v;
                        }
                    }
                } else if let Some(pos) = raw.rfind('+') {
                    if let Some(v) = whole_int(&raw[pos + 1..]) {
                        if (1..=10).contains(&v) {
                            boost_sum += v;
                        }
                    }
                }
            }
        }
        max_nums[s] = best_num;
        boosts[s] = boost_sum;
        desc[s] = format!(
            "{} {}(+{}){}",
            RewardSlot::from_index(s).name(),
            if best_num > 0 {
                best_num.to_string()
            } else {
                "?".into()
            },
            boost_sum,
            if disabled[s] { "[禁用]" } else { "" }
        );
    }

    let enabled: Vec<usize> = (0..3).filter(|&s| !disabled[s]).collect();
    if enabled.is_empty() || enabled.iter().all(|&s| max_nums[s] == 0 && boosts[s] == 0) {
        return None;
    }

    let best_key = enabled
        .iter()
        .map(|&s| (max_nums[s], boosts[s]))
        .max()
        .unwrap_or((0, 0));
    let tied: Vec<usize> = enabled
        .into_iter()
        .filter(|&s| (max_nums[s], boosts[s]) == best_key)
        .collect();
    let pick = if tied.len() == 1 {
        tied[0]
    } else {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as usize)
            .unwrap_or(0);
        tied[seed % tied.len()]
    };

    Some(RewardChoice {
        slot: RewardSlot::from_index(pick),
        panel_x: REWARD_PANEL_X[pick],
        click_x: REWARD_PANEL_X[pick],
        click_y: REWARD_TITLE_Y,
        value: max_nums[pick],
        detail: format!("{}（增能教练）", desc.join(" | ")),
        complete: (0..3).filter(|&s| !disabled[s]).all(|s| max_nums[s] > 0),
    })
}

/// 特殊奖励 / 超级球员决策（向后兼容无帧签名）。
pub fn plan_level_reward(ocr: &OcrResult, max_selectable: i64) -> Option<RewardChoice> {
    plan_level_reward_with_frame(ocr, None, max_selectable)
}

/// 特殊奖励 / 超级球员决策，三种形态：
///
/// 1. 卡底有「球员等级提升至 N 级」→ N > 40 的一律不选，剩下的选 N 最小的；
///    同数 前锋 > 中场 > 后场。
/// 2. 单卡版（卡底没印等级、只印球员总评，含「超级球员」）→ **选总评最高的**；同分选最左。
/// 3. 总评数字读不出时 → 看卡面上方金色技能框数量（像素越多框越多，>25% 才换；同数量选最左）。
pub fn plan_level_reward_with_frame(
    ocr: &OcrResult,
    frame: Option<(&[u8], u32, u32)>,
    max_selectable: i64,
) -> Option<RewardChoice> {
    // 两形态的面板标题都含「球员」（「前锋球员等级提升」/「前场球员」），用同一个关键词定位
    let panels = panels(ocr, "球员");
    let disabled: [bool; 3] = std::array::from_fn(|s| is_slot_disabled(ocr, panels[s].x));
    let mut nums: [Option<i64>; 3] = [None; 3];
    for s in 0..3 {
        nums[s] = read_level_number(ocr, panels[s].x);
    }

    // ---- 形态 A：等级数字 ----
    if nums.iter().any(|n| n.is_some()) {
        let mut desc: [String; 3] = std::array::from_fn(|_| String::new());
        for s in 0..3 {
            desc[s] = format!(
                "{} {}级{}",
                RewardSlot::from_index(s).name(),
                nums[s].map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                if disabled[s] { "[禁用]" } else { "" }
            );
        }
        let mut pick: Option<usize> = None;
        for s in 0..3 {
            if disabled[s] {
                continue;
            }
            let Some(v) = nums[s] else { continue };
            if v > max_selectable {
                continue;
            }
            // 严格小于才换：同数保留下标小的 = 前锋 > 中场 > 后场
            match pick {
                None => pick = Some(s),
                Some(p) if v < nums[p].unwrap_or(i64::MAX) => pick = Some(s),
                _ => {}
            }
        }
        let pick = pick?;
        let p = panels[pick];
        return Some(RewardChoice {
            slot: RewardSlot::from_index(pick),
            panel_x: p.x,
            click_x: p.x,
            click_y: p.y,
            value: nums[pick].unwrap_or(0),
            detail: desc.join(" | "),
            complete: (0..3).filter(|&s| !disabled[s]).all(|s| nums[s].is_some()),
        });
    }

    // ---- 形态 B：单卡版按球员总评 ----
    let mut ratings: [Option<i64>; 3] = [None; 3];
    for s in 0..3 {
        ratings[s] = read_card_rating(ocr, panels[s].x);
    }
    let mut desc: [String; 3] = std::array::from_fn(|_| String::new());
    for s in 0..3 {
        desc[s] = format!(
            "{} 总评{}{}",
            RewardSlot::from_index(s).name(),
            ratings[s].map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
            if disabled[s] { "[禁用]" } else { "" }
        );
    }
    let mut pick: Option<usize> = None;
    for s in 0..3 {
        if disabled[s] {
            continue;
        }
        let Some(v) = ratings[s] else { continue };
        // 严格大于才换：同分保留下标小的 = 前锋 > 中场 > 后场
        match pick {
            None => pick = Some(s),
            Some(p) if v > ratings[p].unwrap_or(i64::MIN) => pick = Some(s),
            _ => {}
        }
    }
    if let Some(pick) = pick {
        let p = panels[pick];
        return Some(RewardChoice {
            slot: RewardSlot::from_index(pick),
            panel_x: p.x,
            click_x: p.x,
            click_y: p.y,
            value: ratings[pick].unwrap_or(0),
            detail: format!("{}（卡面总评）", desc.join(" | ")),
            complete: (0..3)
                .filter(|&s| !disabled[s])
                .all(|s| ratings[s].is_some()),
        });
    }

    // ---- 形态 C：总评数字读不出 → 看卡面上方金色技能框数量（黄框多的优先，同数量选最左）----
    let golds: [i32; 3] = std::array::from_fn(|s| count_gold_badge_ref(frame, panels[s].x));
    let mut best: Option<(usize, i32)> = None;
    for s in 0..3 {
        if disabled[s] || golds[s] < 80 {
            continue;
        }
        match best {
            None => best = Some((s, golds[s])),
            Some((_, best_gold)) if golds[s] * 100 > best_gold * 125 => {
                best = Some((s, golds[s]));
            }
            _ => {}
        }
    }
    let (best_slot, best_gold) = best?;
    let p = panels[best_slot];
    Some(RewardChoice {
        slot: RewardSlot::from_index(best_slot),
        panel_x: p.x,
        click_x: p.x,
        click_y: p.y,
        value: best_gold as i64,
        detail: format!(
            "左黄框{} | 中黄框{} | 右黄框{}（金色技能框兜底）",
            golds[0], golds[1], golds[2]
        ),
        complete: true,
    })
}

/// 右下角「RT 下一步」按钮纯背景区激活蓝色阈值（未选时为灰底 0 命中，选中后高亮蓝 > 500）。
pub const RT_NEXT_BLUE_REF: i32 = 120;

/// 卡片底部「选择」按钮的默认 Y 坐标（1280×720 实机 2026-12-14：y≈0.722）。
pub const PICK_BUTTON_Y: f64 = 0.722;

/// 明确表示该奖励槽位禁用/不可选的文案关键词。
///
/// 不包含「已选择 / 已选」（选中态）以及「等级 / 球员 / 特殊奖励」等正常标题词。
const SLOT_DISABLED_KEYWORDS: [&str; 10] = [
    "不可选",
    "无法选择",
    "已拥有",
    "已满",
    "已领取",
    "禁用",
    "未解锁",
    "已达上限",
    "暂不可用",
    "无法领取",
];

/// 判断指定槽位列附近是否存在明确的禁用/不可选文案。
///
/// 仅检查该槽位卡片列范围内（`x ∈ panel_x ± 0.13`，`y ∈ [0.18, 0.82]`），
/// 避开顶部页标题与底部提示/操作栏，防止误伤正常标题文案或串门到相邻槽位。
pub fn is_slot_disabled(ocr: &OcrResult, panel_x: f64) -> bool {
    ocr.words.iter().any(|w| {
        let cy = w.center_y();
        if !(0.18..=0.82).contains(&cy) {
            return false;
        }
        if (w.x - panel_x).abs() > 0.13 {
            return false;
        }
        let t = w.norm();
        let s = t.norm();
        SLOT_DISABLED_KEYWORDS.iter().any(|kw| s.contains(kw))
    })
}

/// 在指定面板附近查找明确可点击的新「选择」按钮中心。
///
/// 与 `pick_button_for_slot` 的区别：
/// - 仅接受精确的「选择」，不接受「已选择 / 已选」；
/// - 若该槽位存在禁用/不可选文案（`is_slot_disabled`），一律返回 `None`。
pub fn selectable_button_for_slot(ocr: &OcrResult, panel_x: f64) -> Option<(f64, f64)> {
    if is_slot_disabled(ocr, panel_x) {
        return None;
    }
    let mut best: Option<(f64, f64)> = None;
    let mut best_dx = 0.13;
    for w in &ocr.words {
        let cy = w.center_y();
        if !(0.64..=0.80).contains(&cy) {
            continue;
        }
        let t = w.norm();
        if t.norm() != "选择" {
            continue;
        }
        let dx = (w.x - panel_x).abs();
        if dx < best_dx {
            best_dx = dx;
            best = Some((w.x, cy));
        }
    }
    best
}

/// 在指定面板附近查找 OCR 读到的「选择 / 已选择 / 已选」按钮中心。
pub fn pick_button_for_slot(ocr: &OcrResult, panel_x: f64) -> Option<(f64, f64)> {
    let mut best: Option<(f64, f64)> = None;
    let mut best_dx = 0.13;
    for w in &ocr.words {
        let cy = w.center_y();
        if !(0.64..=0.80).contains(&cy) {
            continue;
        }
        let t = w.norm();
        if !matches!(t.norm(), "选择" | "已选择" | "已选") {
            continue;
        }
        let dx = (w.x - panel_x).abs();
        if dx < best_dx {
            best_dx = dx;
            best = Some((w.x, cy));
        }
    }
    best
}

/// 该面板是否已选中：
/// 1. 传统形态：目标面板中上部由白 (255,255,255) 变成深蓝 (0,0,151)（区域 y 0.28~0.33）；
/// 2. 改版兜底：若**其它两块面板均未呈深蓝选中态**，且右下角「RT 下一步」按钮背景区
///    （x 0.797~0.867, y 0.914~0.953）由灰变亮蓝，也视为已选中（防止其它卡已选而目标卡点击被吞时误判）。
pub fn is_reward_chosen(frame: Option<(&[u8], u32, u32)>, panel_x: f64) -> bool {
    let Some((bgra, w, h)) = frame else {
        return false;
    };
    if w < 100 || h < 100 {
        return false;
    }
    let card_blue = count_blue_ref(bgra, w, h, panel_x - 0.10, panel_x + 0.10, 0.280, 0.330);
    if card_blue >= CHOSEN_BLUE_REF {
        return true;
    }
    let other_card_chosen = REWARD_PANEL_X
        .iter()
        .copied()
        .filter(|&ox| (ox - panel_x).abs() > 0.12)
        .any(|ox| count_blue_ref(bgra, w, h, ox - 0.10, ox + 0.10, 0.280, 0.330) >= CHOSEN_BLUE_REF);
    if other_card_chosen {
        return false;
    }
    let rt_blue = count_blue_ref(bgra, w, h, 0.797, 0.867, 0.914, 0.953);
    rt_blue >= RT_NEXT_BLUE_REF
}

/// 兜底结论（固定选前锋，供旧测试兼容）。
pub fn fallback_choice() -> RewardChoice {
    RewardChoice {
        slot: RewardSlot::Forward,
        panel_x: REWARD_PANEL_X[0],
        click_x: REWARD_PANEL_X[0],
        click_y: REWARD_TITLE_Y,
        value: 0,
        detail: "评级/等级未读出（按优先级兜底选前锋）".into(),
        complete: false,
    }
}

/// 随机三选一保底结论：当奖励页改版或字段读不出时，在左/中/右三张卡中随机选一张，
/// 优先点卡片底部的「选择」按钮（若 OCR 读到），否则点面板标题位置。
pub fn random_fallback_choice_with_seed(ocr: &OcrResult, seed: usize) -> RewardChoice {
    let idx = seed % 3;
    let slot = RewardSlot::from_index(idx);
    let panel_x = REWARD_PANEL_X[idx];
    let (click_x, click_y) =
        pick_button_for_slot(ocr, panel_x).unwrap_or((panel_x, REWARD_TITLE_Y));
    RewardChoice {
        slot,
        panel_x,
        click_x,
        click_y,
        value: 0,
        detail: format!("三选一随机保底（{}）", slot.name()),
        complete: false,
    }
}

/// 连续读不出评分/等级时，只在存在 OCR 确认「选择」按钮且未禁用的槽位中
/// 按确定顺序（前锋 → 中场 → 后场）选出首个；点击坐标严格采用 OCR 确认按钮坐标，
/// 绝不使用 `REWARD_TITLE_Y` 标题兜底坐标。
pub fn confirmed_fallback_choice(ocr: &OcrResult, page: RewardPage) -> Option<RewardChoice> {
    let panel_xs: [f64; 3] = match page {
        RewardPage::SquadPick => panels(ocr, "捆绑包").map(|p| p.x),
        RewardPage::LevelPick if is_booster_coach_pick(ocr) => REWARD_PANEL_X,
        RewardPage::LevelPick => panels(ocr, "球员").map(|p| p.x),
        _ => REWARD_PANEL_X,
    };
    for (idx, &panel_x) in panel_xs.iter().enumerate() {
        if let Some((click_x, click_y)) = selectable_button_for_slot(ocr, panel_x) {
            let slot = RewardSlot::from_index(idx);
            return Some(RewardChoice {
                slot,
                panel_x,
                click_x,
                click_y,
                value: 0,
                detail: format!("确认可选按钮保底（{}）", slot.name()),
                complete: false,
            });
        }
    }
    None
}

/// 运行期随机三选一保底结论（保留公开接口兼容，正式 `RewardState::pick_step` 不再调用）。
pub fn random_fallback_choice(ocr: &OcrResult) -> RewardChoice {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.subsec_nanos() as usize) ^ (d.as_secs() as usize))
        .unwrap_or(0);
    random_fallback_choice_with_seed(ocr, seed)
}

// ===========================================================================
// 派发：这三页在阶段分派之前先接住
// ===========================================================================

/// 赛后「活动内升级奖励」链上的四类页面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewardPage {
    /// 阵容奖励：六卡评级两两求和，选分最高的一组。
    SquadPick,
    /// 特殊奖励：等级 N>40 不选，剩下的选 N 最小。
    LevelPick,
    /// 领取结果弹窗（「新球员加入」/「奖励已发放至收件箱」）。
    ResultPopup,
    /// 「重新挑战」消耗资金确认弹窗。
    RechallengeConfirm,
}

impl RewardPage {
    fn tag(self) -> &'static str {
        match self {
            Self::SquadPick => "阵容奖励",
            Self::LevelPick => "特殊奖励",
            Self::ResultPopup => "奖励领取弹窗",
            Self::RechallengeConfirm => "重新挑战确认",
        }
    }

    fn log_tag(self) -> String {
        format!("[国服周活动] {}", self.tag())
    }

    /// 「读不全」时日志里说读的是什么。
    fn read_target(self) -> &'static str {
        match self {
            Self::SquadPick => "六卡评级",
            _ => "三个等级数字",
        }
    }

    /// 结论日志里 value 的含义。
    fn value_label(self) -> &'static str {
        match self {
            Self::SquadPick => "评级和",
            _ => "等级",
        }
    }
}

/// 这三页的识别（顺序即优先级，见模块文档）。
///
/// 顺序是有讲究的：`RechallengeConfirm` 会盖在挑战卡页上，须先认；
/// `ResultPopup` 的背景就是活动主页（`前往比赛`/`通关奖励` 都在），
/// 不先认出来就会被主页分支按 A 前往比赛，弹窗永远关不掉。
pub fn classify(ocr: &OcrResult) -> Option<RewardPage> {
    // 「消耗资金」是这枚弹窗独有的副文案（可按它命中）
    if ocr.joined_contains("消耗资金") {
        return Some(RewardPage::RechallengeConfirm);
    }
    if is_squad_reward_pick(ocr) {
        return Some(RewardPage::SquadPick);
    }
    if is_level_reward_pick(ocr) {
        return Some(RewardPage::LevelPick);
    }
    if is_reward_result_popup(ocr) {
        return Some(RewardPage::ResultPopup);
    }
    None
}

fn log_info(text: String) -> SideEffect {
    SideEffect::Log {
        level: "Info",
        text,
    }
}

fn log_warn(text: String) -> SideEffect {
    SideEffect::Log {
        level: "Warn",
        text,
    }
}

fn log_err(text: String) -> SideEffect {
    SideEffect::Log {
        level: "Error",
        text,
    }
}

fn click_effect(x: f64, y: f64) -> SideEffect {
    SideEffect::Click {
        x,
        y,
        hold_ms: 0,
        foreground: false,
    }
}

/// 这两页 + 弹窗的状态机（对应 C# `RewardPickStepAsync` / `RewardResultPopupStepAsync`）。
///
/// 生命周期由 `CnModule` 持有；`step` 返回 `None` 表示「这一帧不归我」，
/// 调用方继续走原来的阶段分派。
pub struct RewardState {
    /// 当前处在哪一页（换页要整体复位）。
    screen: Option<RewardPage>,
    /// 0 = 选卡，1 = 等卡面变蓝，2 = 下一步，3 = 手柄兜底。
    stage: u8,
    /// 本阶段已重试次数。
    tries: u32,
    /// 本页累计轮数（跨阶段，防原地空点）。
    page_rounds: u32,
    /// 已定的选择。
    choice: Option<RewardChoice>,
    /// 阶段 2 的「下一步」是否已发过（只发一次）。
    advance_sent: bool,
    /// 手柄兜底待发序列（左×3 + 右×slot + A）。
    pad_queue: Vec<ActionKind>,
    /// 「重新挑战」确认弹窗连续出现几次（不设上限就是无限按 A —— 与「不许原地空点」
    /// 的原则冲突：万一那枚弹窗其实是别的东西，A 会一直按在一个不推进的按钮上）。
    rechallenge_clicks: u32,
    /// 连续未命中奖励页的帧数（连续 ≥2 帧离开奖励页后复位 `screen/tries/paused_no_evidence`，
    /// 既容忍单帧 OCR 闪烁，又避免下一次弹窗或奖励页继承上一次的状态）。
    miss_streak: u8,
    /// 连续 `PICK_READ_TRIES` 拍仍读不全且无任何确认可选证据（空白/全禁用/弹窗遮挡/改版布局）时
    /// 进入保留现场暂停态：不随机点、不点标题、不触发 `PAGE_ROUND_LIMIT` 的 Back 脱身，
    /// 离开奖励页连续 ≥2 帧后由 `reset()` 自动解除。
    paused_no_evidence: bool,
}

/// 「重新挑战」确认弹窗最多连点几次，超过就按 B 脱身交给外层重进活动。
pub const RECHALLENGE_CLICK_LIMIT: u32 = 6;

impl Default for RewardState {
    fn default() -> Self {
        Self::new()
    }
}

impl RewardState {
    pub fn new() -> Self {
        Self {
            screen: None,
            stage: 0,
            tries: 0,
            page_rounds: 0,
            choice: None,
            advance_sent: false,
            pad_queue: Vec::new(),
            rechallenge_clicks: 0,
            miss_streak: 0,
            paused_no_evidence: false,
        }
    }

    /// 复位（换页、按 B 脱身、模块 reset 都调它）。
    ///
    /// **两页连播：上一页的选择结论绝不能带到下一页**——否则阵容奖励选完的
    /// 「后场」会被特殊奖励页当成已定结论，直接点错面板。
    pub fn reset(&mut self) {
        self.screen = None;
        self.stage = 0;
        self.tries = 0;
        self.page_rounds = 0;
        self.choice = None;
        self.advance_sent = false;
        self.pad_queue.clear();
        self.rechallenge_clicks = 0;
        self.miss_streak = 0;
        self.paused_no_evidence = false;
    }

    pub(crate) fn invalidate_plan(&mut self) {
        // 保留本页尝试次数和已经发出的推进记录。
        self.choice = None;
        self.pad_queue.clear();
        if !self.advance_sent {
            self.stage = 0;
        }
    }

    pub fn current(&self) -> Option<RewardPage> {
        self.screen
    }

    /// 这一帧要不要接住：接住则返回本帧的动作，不接住返回 `None`。
    pub fn step(
        &mut self,
        ctx: &ModuleContext<'_>,
        effects: &mut Vec<SideEffect>,
    ) -> Option<StepOutcome> {
        let Some(page) = classify(ctx.ocr) else {
            if self.screen.is_some() {
                self.miss_streak = self.miss_streak.saturating_add(1);
                if self.miss_streak >= 2 {
                    self.reset();
                }
            }
            return None;
        };
        self.miss_streak = 0;

        // 「重新挑战」消耗资金确认弹窗：默认焦点已经在这枚推进键上，
        // **直接确认，绝不上移**——上移只会循环到「取消」，白耗一次重试机会。
        if page == RewardPage::RechallengeConfirm {
            let keep = self.rechallenge_clicks;
            self.reset();
            // reset 会把计数器归零，这里把「这一页已经按了几次」接回来
            self.rechallenge_clicks = keep.saturating_add(1);
            if self.rechallenge_clicks > RECHALLENGE_CLICK_LIMIT {
                let n = self.rechallenge_clicks;
                self.reset();
                effects.push(log_err(format!(
                    "{}：连按 {n} 次「资金」都没关掉（默认焦点可能已被移走），按 B 脱身交给外层重进活动",
                    page.log_tag()
                )));
                return Some(StepOutcome::Act(ActionKind::Back));
            }
            effects.push(log_info(format!(
                "{}：默认焦点已在「资金」上，直接确认（绝不上移，否则会循环到「取消」）",
                page.log_tag()
            )));
            return Some(StepOutcome::Act(ActionKind::Confirm));
        }
        // 离开这枚弹窗后计数器归零，下一轮重新计。
        self.rechallenge_clicks = 0;

        if self.screen != Some(page) {
            self.screen = Some(page);
            self.stage = 0;
            self.tries = 0;
            self.page_rounds = 0;
            self.choice = None;
            self.advance_sent = false;
            self.pad_queue.clear();
            self.paused_no_evidence = false;
        }

        // 无可选证据暂停态：保留现场，不累加轮数、不触发 Back 脱身、不再重复刷日志，
        // 直到离开该奖励页连续 ≥2 帧后由 `reset()` 自动解除。
        if self.paused_no_evidence {
            return Some(StepOutcome::Wait);
        }

        self.page_rounds = self.page_rounds.saturating_add(1);
        if self.page_rounds > PAGE_ROUND_LIMIT {
            self.reset();
            effects.push(log_err(format!(
                "{}：本页累计 {} 轮仍未离开（选择/推进都没被游戏接受），按 B 尝试脱身，交给外层重进活动（不再原地空点）",
                page.log_tag(),
                PAGE_ROUND_LIMIT
            )));
            return Some(StepOutcome::Act(ActionKind::Back));
        }

        match page {
            RewardPage::SquadPick | RewardPage::LevelPick => Some(self.pick_step(page, ctx, effects)),
            RewardPage::ResultPopup => Some(self.popup_step(ctx, effects)),
            RewardPage::RechallengeConfirm => unreachable!("已在上方处理"),
        }
    }

    fn pick_step(
        &mut self,
        page: RewardPage,
        ctx: &ModuleContext<'_>,
        effects: &mut Vec<SideEffect>,
    ) -> StepOutcome {
        let tag = page.log_tag();
        match self.stage {
            // ---- 阶段 0：读评级/等级 → 点面板标题 ----
            0 => {
                let choice = match page {
                    RewardPage::SquadPick => plan_squad_reward(ctx.ocr, ctx.frame),
                    _ if is_booster_coach_pick(ctx.ocr) => plan_booster_coach_reward(ctx.ocr),
                    _ => plan_level_reward_with_frame(
                        ctx.ocr,
                        ctx.frame,
                        LEVEL_REWARD_MAX_SELECTABLE,
                    ),
                };
                let (choice, from_confirmed_fallback) = match choice {
                    Some(c) => (c, false),
                    None => {
                        self.tries = self.tries.saturating_add(1);
                        if self.tries < PICK_READ_TRIES {
                            effects.push(log_warn(format!(
                                "{}：{}尚未读全，再认一拍（第 {} 次）",
                                tag,
                                page.read_target(),
                                self.tries
                            )));
                            return StepOutcome::Wait;
                        }
                        if let Some(fallback) = confirmed_fallback_choice(ctx.ocr, page) {
                            effects.push(log_warn(format!(
                                "{}：{} 拍仍未读全，仅在确认可选槽位中按顺序选 {}，点击 OCR 确认「选择」按钮 ({:.3},{:.3})",
                                tag,
                                PICK_READ_TRIES,
                                fallback.slot.name(),
                                fallback.click_x,
                                fallback.click_y
                            )));
                            (fallback, true)
                        } else {
                            self.paused_no_evidence = true;
                            effects.push(log_err(format!(
                                "{}：{} 拍仍未读全且无可选证据（空白/全禁用/弹窗遮挡/改版布局，未读到确认「选择」按钮），保留现场并暂停点击（不随机盲点、不按 B 脱身）",
                                tag, PICK_READ_TRIES
                            )));
                            return StepOutcome::Wait;
                        }
                    }
                };
                if from_confirmed_fallback {
                    effects.push(log_info(format!(
                        "{}：{} → 选 {}，鼠标点确认选择按钮 ({:.3},{:.3})",
                        tag,
                        choice.detail,
                        choice.slot.name(),
                        choice.click_x,
                        choice.click_y
                    )));
                } else {
                    if !choice.complete {
                        effects.push(log_warn(format!(
                            "{}：有字段未读出（{}），按已读到的结论选 {}",
                            tag,
                            choice.detail,
                            choice.slot.name()
                        )));
                    }
                    effects.push(log_info(format!(
                        "{}：{} → 选 {}（{} {}），鼠标点面板标题 ({:.3},{:.3})",
                        tag,
                        choice.detail,
                        choice.slot.name(),
                        page.value_label(),
                        choice.value,
                        choice.click_x,
                        choice.click_y
                    )));
                }
                effects.push(click_effect(choice.click_x, choice.click_y));
                self.choice = Some(choice);
                self.stage = 1;
                self.tries = 0;
                StepOutcome::Wait
            }

            // ---- 阶段 1：等卡面变蓝，失败改点球员卡本体 ----
            1 => {
                let Some(pick) = self.choice.clone() else {
                    self.stage = 0;
                    return StepOutcome::Wait;
                };
                if is_reward_chosen(ctx.frame, pick.panel_x) {
                    effects.push(log_info(format!(
                        "{}：{} 已选中（卡面变蓝+勾），下一拍 RT 下一步",
                        tag,
                        pick.slot.name()
                    )));
                    self.stage = 2;
                    self.tries = 0;
                    return StepOutcome::Wait;
                }
                self.tries = self.tries.saturating_add(1);
                if self.tries <= 2 {
                    // 第 1 次重试点卡片中部（0.50）；第 2 次重试优先点新版卡片底部「选择」按钮
                    // （OCR 命中则取其中心，否则取标定坐标 0.722）。
                    let (cx, cy) = if self.tries == 1 {
                        (pick.panel_x, 0.50)
                    } else {
                        pick_button_for_slot(ctx.ocr, pick.panel_x)
                            .unwrap_or((pick.panel_x, PICK_BUTTON_Y))
                    };
                    effects.push(log_warn(format!(
                        "{}：卡面还没变蓝，改点卡片/选择按钮 ({:.3},{:.3})（{}/2）",
                        tag, cx, cy, self.tries
                    )));
                    effects.push(click_effect(cx, cy));
                    return StepOutcome::Wait;
                }
                if self.tries == 3 {
                    let slot = pick.slot as usize;
                    let mut q = vec![ActionKind::Left; 3];
                    q.extend(std::iter::repeat(ActionKind::Right).take(slot));
                    q.push(ActionKind::Confirm);
                    self.pad_queue = q;
                    self.stage = 3;
                    self.tries = 0;
                    effects.push(log_warn(format!(
                        "{}：两次点卡都没选中 {}，转手柄兜底（左×3 + 右×{} + A 确认）",
                        tag,
                        pick.slot.name(),
                        slot
                    )));
                    return StepOutcome::Wait;
                }
                effects.push(log_err(format!(
                    "{}：三次都未能选中 {}，放弃本页选择直接下一步",
                    tag,
                    pick.slot.name()
                )));
                self.stage = 2;
                self.tries = 0;
                StepOutcome::Wait
            }

            // ---- 阶段 3：手柄兜底逐拍发 ----
            3 => {
                let Some(pick) = self.choice.clone() else {
                    self.stage = 0;
                    return StepOutcome::Wait;
                };
                if is_reward_chosen(ctx.frame, pick.panel_x) {
                    effects.push(log_info(format!(
                        "{}：{} 已选中（手柄兜底生效），下一拍 RT 下一步",
                        tag,
                        pick.slot.name()
                    )));
                    self.stage = 2;
                    self.tries = 0;
                    self.pad_queue.clear();
                    return StepOutcome::Wait;
                }
                if self.pad_queue.is_empty() {
                    // 兜底走完仍没选上：别在本页继续磨，直接推进下一步（外层会重进活动）
                    effects.push(log_err(format!(
                        "{}：手柄兜底也没能选中 {}，放弃本页选择直接下一步",
                        tag,
                        pick.slot.name()
                    )));
                    self.stage = 2;
                    self.tries = 0;
                    return StepOutcome::Wait;
                }
                let action = self.pad_queue.remove(0);
                StepOutcome::Act(action)
            }

            // ---- 阶段 2：推进下一步（后台鼠标优先 → RT 交替兜底，跳过对三选一页无效的 A）----
            _ => {
                self.tries = self.tries.saturating_add(1);
                if self.tries > 6 {
                    effects.push(log_warn(format!(
                        "{}：已选中但推进 6 轮未离开本页（推进键被吞），重新识别一次",
                        tag
                    )));
                    self.stage = 0;
                    self.tries = 0;
                    self.choice = None;
                    self.advance_sent = false;
                    return StepOutcome::Wait;
                }
                self.advance_sent = true;
                let attempt = self.tries;
                if attempt % 2 == 1 {
                    let pt = crate::cn_advance::locate_click_point_with_frame(
                        ctx.ocr,
                        Some((0.878, 0.936)),
                        &["下一步", "确定", "确认"],
                        ctx.frame,
                        attempt,
                    );
                    effects.push(log_info(format!(
                        "{}下一步：第{attempt}轮·后台鼠标({} {:.3},{:.3})",
                        tag, pt.where_, pt.x, pt.y
                    )));
                    effects.push(click_effect(pt.x, pt.y));
                    StepOutcome::Wait
                } else {
                    effects.push(log_info(format!(
                        "{}下一步：第{attempt}轮·RT 兜底",
                        tag
                    )));
                    StepOutcome::Act(ActionKind::Next)
                }
            }
        }
    }

    /// 结果弹窗（「新球员加入！/ 奖励已发放至收件箱」）：
    /// 实机确认手柄 RT / A 均无效，直接从第 1 轮起用后台鼠标点击「确定」：
    /// 第 1 轮 OCR 按钮 → 第 2 轮预设按钮行 → 第 3 轮另一版按钮行 → 第 4 轮 B 兜底，四档循环。
    fn popup_step(
        &mut self,
        ctx: &ModuleContext<'_>,
        effects: &mut Vec<SideEffect>,
    ) -> StepOutcome {
        let tag = RewardPage::ResultPopup.log_tag();
        self.tries = self.tries.saturating_add(1);
        let attempt = self.tries;
        let inbox = reward_popup_is_inbox(ctx.ocr);
        let row = reward_popup_button_row(ctx.ocr);

        match (attempt - 1) % 4 {
            0 => {
                let pt = crate::cn_advance::locate_click_point_with_frame(
                    ctx.ocr,
                    Some(row),
                    POPUP_OK_WORDS.as_slice(),
                    ctx.frame,
                    attempt,
                );
                let text = format!(
                    "{}：第{attempt}轮·后台鼠标({} {:.3},{:.3})",
                    tag, pt.where_, pt.x, pt.y
                );
                crate::steplog::push(effects, attempt, attempt <= 4, text);
                effects.push(click_effect(pt.x, pt.y));
                StepOutcome::Wait
            }
            1 => {
                let text = format!(
                    "{}：第{attempt}轮·后台鼠标(弹窗按钮行 {:.3},{:.3})",
                    tag, row.0, row.1
                );
                crate::steplog::push(effects, attempt, attempt <= 4, text);
                effects.push(click_effect(row.0, row.1));
                StepOutcome::Wait
            }
            2 => {
                // 两版弹窗的「确定」差 0.08：用另一版的按钮行互为保险。
                let alt = if inbox { NEW_PLAYER_OK } else { INBOX_OK };
                let text = format!(
                    "{}：第{attempt}轮·后台鼠标(另一版按钮行 {:.3},{:.3})",
                    tag, alt.0, alt.1
                );
                crate::steplog::push(effects, attempt, attempt <= 4, text);
                effects.push(click_effect(alt.0, alt.1));
                StepOutcome::Wait
            }
            _ => {
                crate::steplog::push_with(
                    effects,
                    "Warn",
                    format!("{tag}：{attempt} 轮鼠标点不掉这个弹窗，按 B 退回上层菜单重来"),
                );
                StepOutcome::Act(ActionKind::Back)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::{OcrResult, OcrWord};

    fn ocr(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.06, 0.03))
                .collect(),
            ..Default::default()
        }
    }

    /// 造一帧：默认白底，`paint` 里给出矩形与颜色。
    fn frame(w: u32, h: u32, rects: &[(f64, f64, f64, f64, (u8, u8, u8))]) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for i in (0..(w * h) as usize).step_by(4) {
            buf[i * 4] = 255;
            buf[i * 4 + 1] = 255;
            buf[i * 4 + 2] = 255;
            buf[i * 4 + 3] = 255;
        }
        for (x0, x1, y0, y1, (b, g, r)) in rects {
            let ys = (h as f64 * y0) as u32;
            let ye = (h as f64 * y1) as u32;
            let xs = (w as f64 * x0) as u32;
            let xe = (w as f64 * x1) as u32;
            for y in ys..ye {
                for x in xs..xe {
                    let i = ((y * w + x) * 4) as usize;
                    buf[i] = *b;
                    buf[i + 1] = *g;
                    buf[i + 2] = *r;
                }
            }
        }
        buf
    }

    // ---------------- 界面判定 ----------------

    #[test]
    fn two_bundles_alone_identify_the_squad_pick_page() {
        let o = ocr(&[("前锋捆绑包", 0.2215, 0.271), ("中场捆绑包", 0.508, 0.271)]);
        assert!(is_squad_reward_pick(&o));
    }

    #[test]
    fn one_bundle_needs_the_title() {
        let only_bundle = ocr(&[("前锋捆绑包", 0.2215, 0.271)]);
        assert!(!is_squad_reward_pick(&only_bundle));
        let with_title = ocr(&[("前锋捆绑包", 0.2215, 0.271), ("阵容奖励", 0.5, 0.12)]);
        assert!(is_squad_reward_pick(&with_title));
    }

    #[test]
    fn level_pick_recognises_the_level_text_form() {
        let o = ocr(&[("特殊奖励", 0.5, 0.12), ("前锋球员等级提升", 0.2215, 0.271)]);
        assert!(is_level_reward_pick(&o));
    }

    #[test]
    fn level_pick_recognises_the_single_card_form() {
        // 2026-11-25 实机：标题「特殊奖励」+ 三块「xx球员」+ 底栏「选择一个阵容强化奖励」，
        // 一个「等级提升」都没有。旧判据在这里返回 false，直接导致整场卡死。
        let o = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前场球员", 0.2215, 0.271),
            ("中场球员", 0.508, 0.271),
            ("后场球员", 0.776, 0.271),
            ("选择一个阵容强化奖励", 0.5, 0.93),
        ]);
        assert!(is_level_reward_pick(&o));
    }

    #[test]
    fn two_pages_are_mutually_exclusive() {
        // 有「捆绑包」的六卡版绝不能被当成特殊奖励页
        let o = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
            ("阵容强化奖励", 0.5, 0.93),
        ]);
        assert!(is_squad_reward_pick(&o));
        assert!(!is_level_reward_pick(&o));
    }

    #[test]
    fn result_popup_needs_a_short_ok_button() {
        let o = ocr(&[("奖励已发放至收件箱", 0.5, 0.40), ("确定", 0.50, 0.794)]);
        assert!(is_reward_result_popup(&o));
        assert!(reward_popup_is_inbox(&o));
        assert_eq!(reward_popup_button_row(&o), INBOX_OK);
    }

    #[test]
    fn merged_long_row_is_not_a_popup_button() {
        // 事故坐标：弹窗自己的「确定」与右侧「奖励累计领取2/10次」被合成一条长行，
        // 中心 x=0.716 —— 它不是按钮，不能当「确定」证据。
        let o = ocr(&[
            ("奖励已发放至收件箱", 0.5, 0.40),
            ("确定奖励累计领取210次", 0.716, 0.794),
        ]);
        assert!(!is_reward_result_popup(&o));
    }

    #[test]
    fn new_player_popup_uses_the_lower_button_row() {
        let o = ocr(&[("新球员加入", 0.5, 0.40), ("确定", 0.50, 0.877)]);
        assert!(is_reward_result_popup(&o));
        assert!(!reward_popup_is_inbox(&o));
        assert_eq!(reward_popup_button_row(&o), NEW_PLAYER_OK);
    }

    #[test]
    fn page_without_a_title_is_not_a_popup() {
        let o = ocr(&[("确定", 0.50, 0.794)]);
        assert!(!is_reward_result_popup(&o));
    }

    // ---------------- 面板定位 ----------------

    #[test]
    fn panels_prefer_ocr_positions_and_fall_back_per_slot() {
        let o = ocr(&[("前锋捆绑包", 0.240, 0.265), ("前锋球员包", 0.500, 0.271)]);
        let p = panels(&o, "捆绑包");
        assert!(p[0].from_ocr && (p[0].x - 0.240).abs() < 1e-9);
        // 「前锋球员包」不含「捆绑包」→ 三块面板都没定位到；但标题词里的槽位也不该串门
        assert!(!p[1].from_ocr && (p[1].x - REWARD_PANEL_X[1]).abs() < 1e-9);
        assert!(!p[2].from_ocr && (p[2].x - REWARD_PANEL_X[2]).abs() < 1e-9);
    }

    #[test]
    fn panels_route_by_the_slot_prefix() {
        let o = ocr(&[
            ("中场捆绑包", 0.520, 0.275),
            ("后场捆绑包", 0.790, 0.268),
        ]);
        let p = panels(&o, "捆绑包");
        assert_eq!(p[1].x, 0.520);
        assert_eq!(p[2].x, 0.790);
        assert!(!p[0].from_ocr);
    }

    // ---------------- 评级 ----------------

    #[test]
    fn grade_score_matches_the_priority_table() {
        assert_eq!(grade_score(Some('S')), 5);
        assert_eq!(grade_score(Some('A')), 4);
        assert_eq!(grade_score(Some('D')), 1);
        assert_eq!(grade_score(None), 0);
        assert_eq!(grade_score(Some('Z')), 0);
    }

    #[test]
    fn grade_colours_are_recognised_from_pixels() {
        // 实机标定（R,G,B）：A=青(16,229,247) B=绿(14,230,35) C=黄绿(222,231,15) D=橙(254,194,21)
        for (rgb, want) in [
            ((16u8, 229u8, 247u8), 'A'),
            ((14, 230, 35), 'B'),
            ((222, 231, 15), 'C'),
            ((254, 194, 21), 'D'),
        ] {
            let (r, g, b) = rgb;
            let f = frame(1280, 720, &[(0.10, 0.20, 0.70, 0.72, (b, g, r))]);
            // 面板中心 0.15 + 左卡偏移 -0.059 → 期望 x≈0.091；窗口 ±0.030 覆盖 0.061~0.121
            let got = grade_by_color((&f, 1280, 720), 0.091, GRADE_Y);
            assert_eq!(got, Some(want), "rgb=({r},{g},{b})");
        }
    }

    #[test]
    fn white_and_dark_areas_do_not_produce_a_grade() {
        let white = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (255, 255, 255))]);
        let dark = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (10, 10, 10))]);
        assert_eq!(grade_by_color((&white, 1280, 720), 0.091, GRADE_Y), None);
        assert_eq!(grade_by_color((&dark, 1280, 720), 0.091, GRADE_Y), None);
    }

    #[test]
    fn grade_ocr_fallback_prefers_the_nearest_letter() {
        let o = ocr(&[
            ("A", 0.150, 0.710),
            ("B", 0.210, 0.710),
            ("C", 0.500, 0.710),
        ]);
        assert_eq!(read_grade_word(&o, 0.160), Some('A'));
        assert_eq!(read_grade_word(&o, 0.215), Some('B'));
        // 离得太远（> 0.035）不猜
        assert_eq!(read_grade_word(&o, 0.900), None);
    }

    #[test]
    fn grade_row_needs_exactly_six_letters() {
        let five = ocr(&[
            ("A", 0.10, 0.71),
            ("B", 0.16, 0.71),
            ("C", 0.38, 0.71),
            ("D", 0.44, 0.71),
        ]);
        assert!(read_grade_row(&five).is_none());
        let six = ocr(&[
            ("C", 0.16, 0.71),
            ("A", 0.10, 0.71),
            ("D", 0.44, 0.71),
            ("B", 0.38, 0.71),
            ("A", 0.66, 0.71),
            ("A", 0.72, 0.71),
        ]);
        let row = read_grade_row(&six).expect("六枚字母应能读出");
        assert_eq!(row[0], Some('A'));
        assert_eq!(row[1], Some('C'));
        assert_eq!(row[2], Some('B'));
        assert_eq!(row[3], Some('D'));
    }

    // ---------------- 阵容奖励决策 ----------------

    #[test]
    fn squad_pick_takes_the_highest_pair_sum() {
        // 前锋 A+B=7 / 中场 D+D=2 / 后场 S+A=9 → 选后场
        let o = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
            ("后场捆绑包", 0.776, 0.271),
            ("A", 0.2215 - 0.059, 0.710),
            ("B", 0.2215 + 0.060, 0.710),
            ("D", 0.508 - 0.059, 0.710),
            ("D", 0.508 + 0.060, 0.710),
            ("S", 0.776 - 0.059, 0.710),
            ("A", 0.776 + 0.060, 0.710),
        ]);
        let c = plan_squad_reward(&o, None).expect("应能读全六卡");
        assert_eq!(c.slot, RewardSlot::Backfield);
        assert_eq!(c.value, 9);
        assert!(c.complete);
    }

    #[test]
    fn squad_pick_keeps_forward_on_a_tie() {
        // 三组同分：前锋 A+B=7 / 中场 A+B=7 / 后场 S+C=7 → 保留下标小的 = 前锋
        let o = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
            ("后场捆绑包", 0.776, 0.271),
            ("A", 0.2215 - 0.059, 0.710),
            ("B", 0.2215 + 0.060, 0.710),
            ("A", 0.508 - 0.059, 0.710),
            ("B", 0.508 + 0.060, 0.710),
            ("S", 0.776 - 0.059, 0.710),
            ("C", 0.776 + 0.060, 0.710),
        ]);
        let c = plan_squad_reward(&o, None).expect("应能读全六卡");
        assert_eq!(c.value, 7);
        assert_eq!(c.slot, RewardSlot::Forward);
    }

    #[test]
    fn squad_pick_returns_none_when_nothing_is_readable() {
        let o = ocr(&[("阵容奖励", 0.5, 0.12), ("前锋捆绑包", 0.2215, 0.271)]);
        assert!(plan_squad_reward(&o, None).is_none());
    }

    // ---------------- 等级奖励决策 ----------------

    #[test]
    fn level_pick_skips_levels_above_forty_and_takes_the_smallest() {
        let o = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前锋球员等级提升至", 0.2215, 0.271),
            ("50级", 0.2215, 0.650),
            ("中场球员等级提升至", 0.508, 0.271),
            ("26级", 0.508, 0.650),
            ("后场球员等级提升至", 0.776, 0.271),
            ("31级", 0.776, 0.650),
        ]);
        let c = plan_level_reward(&o, LEVEL_REWARD_MAX_SELECTABLE).expect("应能读到三个等级");
        assert_eq!(c.slot, RewardSlot::Midfield);
        assert_eq!(c.value, 26);
        assert!(c.complete);
    }

    #[test]
    fn level_pick_takes_the_smallest_among_equal_ones_by_priority() {
        let o = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前锋球员等级提升至", 0.2215, 0.271),
            ("30级", 0.2215, 0.650),
            ("中场球员等级提升至", 0.508, 0.271),
            ("30级", 0.508, 0.650),
        ]);
        let c = plan_level_reward(&o, LEVEL_REWARD_MAX_SELECTABLE).expect("同数应选前锋");
        assert_eq!(c.slot, RewardSlot::Forward);
    }

    #[test]
    fn level_pick_falls_back_to_card_rating_on_the_single_card_form() {
        // 单卡版：卡底没有等级数字，只有卡面左上角的总评 84 / 80 / 81 → 选 84（前锋）
        let o = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前场球员", 0.2215, 0.271),
            ("中场球员", 0.508, 0.271),
            ("后场球员", 0.776, 0.271),
            ("84", 0.190, 0.397),
            ("80", 0.468, 0.397),
            ("81", 0.746, 0.397),
        ]);
        let c = plan_level_reward(&o, LEVEL_REWARD_MAX_SELECTABLE).expect("应能读到总评");
        assert_eq!(c.slot, RewardSlot::Forward);
        assert_eq!(c.value, 84);
        assert!(c.detail.contains("卡面总评"));
    }

    #[test]
    fn card_rating_window_rejects_non_ratings() {
        let o = ocr(&[
            ("9", 0.190, 0.397),  // 一位数不是总评
            ("900", 0.500, 0.397), // 900 超范围
        ]);
        assert_eq!(read_card_rating(&o, 0.2215), None);
    }

    #[test]
    fn level_pick_returns_none_when_every_slot_exceeds_the_cap() {
        let o = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前锋球员等级提升至", 0.2215, 0.271),
            ("60级", 0.2215, 0.650),
        ]);
        assert!(plan_level_reward(&o, LEVEL_REWARD_MAX_SELECTABLE).is_none());
    }

    // ---------------- 选中态 / 兜底 ----------------

    #[test]
    fn chosen_state_reads_the_blue_panel() {
        let blue = frame(1280, 720, &[(0.10, 0.32, 0.280, 0.330, (151, 0, 0))]);
        let white = frame(1280, 720, &[(0.10, 0.32, 0.280, 0.330, (255, 255, 255))]);
        assert!(is_reward_chosen(Some((&blue, 1280, 720)), 0.2215));
        assert!(!is_reward_chosen(Some((&white, 1280, 720)), 0.2215));
        assert!(!is_reward_chosen(None, 0.2215));
    }

    #[test]
    fn fallback_choice_always_points_at_the_forward_panel() {
        let c = fallback_choice();
        assert_eq!(c.slot, RewardSlot::Forward);
        assert_eq!(c.click_x, REWARD_PANEL_X[0]);
        assert_eq!(c.click_y, REWARD_TITLE_Y);
        assert!(!c.complete);
    }

    // ---------------- 派发与状态机 ----------------

    fn state_ctx<'a>(o: &'a OcrResult, frame: Option<(&'a [u8], u32, u32)>) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: bot_engine::Screen::HasConfirm,
            ocr: o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame,
            dets: &[], config: crate::ModuleConfig::default(),
        }
    }

    #[test]
    fn classify_follows_the_csharp_priority_order() {
        // 消耗资金（重新挑战）优先于一切：它会盖在挑战卡页上
        let rech = ocr(&[
            ("重新挑战", 0.5, 0.35),
            ("消耗资金可重新挑战当前关卡", 0.5, 0.45),
            ("完成挑战", 0.5, 0.80),
        ]);
        assert_eq!(classify(&rech), Some(RewardPage::RechallengeConfirm));

        // 结果弹窗要先于「活动主页」被判出来，不然会被按 A 前往比赛
        let popup = ocr(&[
            ("奖励已发放至收件箱", 0.50, 0.40),
            ("前往比赛", 0.10, 0.24),
            ("确定", 0.50, 0.794),
        ]);
        assert_eq!(classify(&popup), Some(RewardPage::ResultPopup));

        // 空白页不接
        assert_eq!(classify(&OcrResult::empty()), None);
    }

    #[test]
    fn pick_page_clicks_the_panel_title_then_waits_for_blue() {
        let o = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
            ("后场捆绑包", 0.776, 0.271),
            ("A", 0.1625, 0.710),
            ("B", 0.2815, 0.710),
            ("D", 0.449, 0.710),
            ("C", 0.568, 0.710),
            ("S", 0.717, 0.710),
            ("A", 0.836, 0.710),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&o, None);
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        let clicks: Vec<(f64, f64)> = eff
            .iter()
            .filter_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(clicks.len(), 1);
        assert!((clicks[0].0 - 0.776).abs() < 1e-9);
        assert!((clicks[0].1 - REWARD_TITLE_Y).abs() < 1e-9);
    }

    #[test]
    fn unreadable_pick_page_retries_then_falls_back() {
        // 面板标题在、评级一个都读不出，但存在确认「选择」按钮 → 前两拍 Wait（再认一拍），
        // 第三拍仅在确认可选槽位中按确定顺序点击 OCR 确认的「选择」按钮（绝不点 REWARD_TITLE_Y）。
        let o = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
            ("选择", 0.222, 0.722),
            ("选择", 0.508, 0.724),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&o, None);
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        let clicks: Vec<(f64, f64)> = eff
            .iter()
            .filter_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(clicks.len(), 1, "第三拍应仅点击确认可选按钮一次");
        assert!((clicks[0].0 - 0.222).abs() < 1e-9);
        assert!((clicks[0].1 - 0.722).abs() < 1e-9);
        assert!((clicks[0].1 - REWARD_TITLE_Y).abs() > 0.1, "绝不能回退点击面板标题 Y");
        assert!(eff.iter().any(|e| match e {
            SideEffect::Log { level, text } => *level == "Warn" && text.contains("确认可选槽位"),
            _ => false,
        }));
    }

    #[test]
    fn round_limit_escapes_instead_of_spinning_forever() {
        // 2026-11-25 现场：同一页有效点击推进 25 轮仍未离开（被游戏吞掉）。这里必须 25 轮就按 B。
        let o = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
            ("选择", 0.222, 0.722),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&o, None);
        let mut back = 0;
        for _ in 0..40 {
            if st.step(&ctx, &mut eff) == Some(StepOutcome::Act(ActionKind::Back)) {
                back += 1;
                break;
            }
        }
        assert_eq!(back, 1, "超过 25 轮必须按 B 脱身");
        assert!(eff.iter().any(|e| match e {
            SideEffect::Log { level, text } => *level == "Error" && text.contains("轮仍未离开"),
            _ => false,
        }));
    }

    #[test]
    fn popup_alternate_row_swaps_the_two_versions_instead_of_shifting_down() {
        // 第 3 + 2 = 5 轮是 AltButtonRow：必须是**另一版**的按钮行，
        // 而不是「当前行 +0.08」（+0.08 会跑到屏幕外）。
        let o = ocr(&[
            ("奖励已发放至收件箱", 0.50, 0.40),
            ("确定", 0.50, 0.794),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: bot_engine::Screen::CnWeeklyPage,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: crate::ModuleConfig::default(),
        };
        // 第 1 轮直接后台鼠标点 OCR「确定」；第 2 轮点本版按钮行；第 3 轮点另一版按钮行；第 4 轮 B 兜底。
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Act(ActionKind::Back)));
        let clicks: Vec<(f64, f64)> = eff
            .iter()
            .filter_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(clicks.len(), 3);
        // 第 3 轮（clicks[2]）：inbox 版 → 备用行取「新球员加入」那版 (0.500, 0.877)
        assert!((clicks[2].0 - NEW_PLAYER_OK.0).abs() < 1e-9);
        assert!((clicks[2].1 - NEW_PLAYER_OK.1).abs() < 1e-9);
    }

    #[test]
    fn rechallenge_confirm_never_moves_the_focus_up() {
        let o = ocr(&[
            ("重新挑战", 0.5, 0.35),
            ("消耗资金可重新挑战当前关卡", 0.5, 0.45),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&o, None);
        assert_eq!(
            st.step(&ctx, &mut eff),
            Some(StepOutcome::Act(ActionKind::Confirm))
        );
        assert!(
            !eff.iter().any(|e| matches!(e, SideEffect::Click { .. })),
            "这枚弹窗绝不能用鼠标，也不许上移"
        );
    }

    #[test]
    fn a_stuck_rechallenge_dialog_also_escapes_eventually() {
        let o = ocr(&[
            ("重新挑战", 0.5, 0.35),
            ("消耗资金可重新挑战当前关卡", 0.5, 0.45),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&o, None);
        let mut confirms = 0;
        let mut back = false;
        for _ in 0..12 {
            match st.step(&ctx, &mut eff) {
                Some(StepOutcome::Act(ActionKind::Confirm)) => confirms += 1,
                Some(StepOutcome::Act(ActionKind::Back)) => {
                    back = true;
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(confirms, RECHALLENGE_CLICK_LIMIT);
        assert!(back, "连按上限后必须按 B，不许无限按 A");
    }

    #[test]
    fn generic_three_pick_recognizes_unknown_variants_and_rejects_non_reward_pages() {
        // 未知改版三选一：仅有 3 个「选择」按钮
        let by_buttons = ocr(&[
            ("神秘强化", 0.13, 0.11),
            ("选择", 0.22, 0.72),
            ("选择", 0.50, 0.72),
            ("选择", 0.78, 0.72),
            ("RT", 0.89, 0.93),
            ("下一步", 0.93, 0.93),
        ]);
        assert!(is_generic_three_pick(&by_buttons));
        assert!(is_level_reward_pick(&by_buttons));
        assert_eq!(classify(&by_buttons), Some(RewardPage::LevelPick));

        // 未知改版三选一：底部「选择一个…」+「下一步」
        let by_prompt = ocr(&[
            ("全新奖励", 0.13, 0.11),
            ("选择一个战术强化", 0.50, 0.83),
            ("下一步", 0.93, 0.93),
        ]);
        assert!(is_generic_three_pick(&by_prompt));
        assert_eq!(classify(&by_prompt), Some(RewardPage::LevelPick));

        // 活动主页或含捆绑包不得误命中通用三选一
        let home = ocr(&[
            ("前往比赛", 0.15, 0.25),
            ("选择一个", 0.50, 0.83),
            ("下一步", 0.93, 0.93),
        ]);
        assert!(!is_generic_three_pick(&home));

        let bundle = ocr(&[
            ("前锋捆绑包", 0.22, 0.27),
            ("选择一个阵容强化奖励", 0.50, 0.83),
            ("下一步", 0.93, 0.93),
        ]);
        assert!(!is_generic_three_pick(&bundle));
        assert!(!is_level_reward_pick(&bundle));
    }

    #[test]
    fn random_fallback_covers_all_three_slots_and_clicks_pick_button_when_present() {
        let o = ocr(&[
            ("选择", 0.222, 0.722),
            ("选择", 0.500, 0.722),
            ("选择", 0.778, 0.722),
        ]);
        let c0 = random_fallback_choice_with_seed(&o, 0);
        let c1 = random_fallback_choice_with_seed(&o, 1);
        let c2 = random_fallback_choice_with_seed(&o, 2);
        assert_eq!(c0.slot, RewardSlot::Forward);
        assert_eq!(c1.slot, RewardSlot::Midfield);
        assert_eq!(c2.slot, RewardSlot::Backfield);
        assert!((c1.click_x - 0.500).abs() < 0.01);
        assert!((c1.click_y - 0.722).abs() < 0.01);
    }

    #[test]
    fn chosen_state_also_accepts_active_blue_rt_next_button() {
        // 卡顶仍是白底，但右下角 RT 下一步已变成高亮蓝
        let rt_blue = frame(
            1280,
            720,
            &[
                (0.10, 0.32, 0.280, 0.330, (255, 255, 255)),
                (0.797, 0.867, 0.914, 0.953, (220, 40, 10)),
            ],
        );
        // 未选中时卡顶白底 + RT 按钮暗灰
        let rt_gray = frame(
            1280,
            720,
            &[
                (0.10, 0.32, 0.280, 0.330, (255, 255, 255)),
                (0.797, 0.867, 0.914, 0.953, (65, 60, 60)),
            ],
        );
        assert!(is_reward_chosen(Some((&rt_blue, 1280, 720)), 0.2215));
        assert!(!is_reward_chosen(Some((&rt_gray, 1280, 720)), 0.2215));

        // 另一张卡（中场 0.508）呈深蓝选中态且 RT 变蓝时，检查前锋（0.2215）必须返回 false，
        // 不能因为全局 RT 变蓝就误把别张卡的选中当成本目标卡已选中。
        let other_chosen = frame(
            1280,
            720,
            &[
                (0.40, 0.61, 0.280, 0.330, (151, 0, 0)),
                (0.797, 0.867, 0.914, 0.953, (220, 40, 10)),
            ],
        );
        assert!(!is_reward_chosen(Some((&other_chosen, 1280, 720)), 0.2215));
        assert!(is_reward_chosen(Some((&other_chosen, 1280, 720)), 0.508));
    }

    #[test]
    fn partial_ocr_special_reward_and_next_stays_aligned_with_engine() {
        // 仅读出「特殊奖励 + 下一步」或「特殊奖励 + 前场/中场」时，模块层与引擎 classify.rs 保持一致。
        let partial = ocr(&[("特殊奖励", 0.13, 0.11), ("下一步", 0.93, 0.93)]);
        assert!(is_level_reward_pick(&partial));
        assert_eq!(classify(&partial), Some(RewardPage::LevelPick));

        let positions = ocr(&[
            ("特殊奖励", 0.13, 0.11),
            ("前场球员", 0.22, 0.27),
            ("中场球员", 0.50, 0.27),
        ]);
        assert!(is_level_reward_pick(&positions));
        assert_eq!(classify(&positions), Some(RewardPage::LevelPick));
    }

    #[test]
    fn popup_retries_reset_after_leaving_dialog() {
        let popup = ocr(&[("新球员加入！", 0.50, 0.16), ("确定", 0.50, 0.74)]);
        let home = ocr(&[("前往比赛", 0.15, 0.25), ("活动设置", 0.15, 0.40)]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx_popup = state_ctx(&popup, None);
        let ctx_home = state_ctx(&home, None);

        // 连续 3 次弹窗点击并离开（≥2 帧非奖励页复位）
        for _ in 0..3 {
            assert_eq!(st.step(&ctx_popup, &mut eff), Some(StepOutcome::Wait));
            assert_eq!(st.step(&ctx_home, &mut eff), None);
            assert_eq!(st.step(&ctx_home, &mut eff), None);
        }
        // 第 4 次新弹窗必须重新从第 1 轮鼠标点「确定」开始，绝不能继承计数直接按 B
        eff.clear();
        assert_eq!(st.step(&ctx_popup, &mut eff), Some(StepOutcome::Wait));
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { .. })));
    }

    // ---------------- 可选性分离 & 无证据保留现场暂停 ----------------

    #[test]
    fn slot_disabled_and_selectable_button_helpers() {
        // 正常标题文案不误伤为禁用；禁用文案在卡片列内触发，且禁止 selectable_button_for_slot
        let o = ocr(&[
            ("特殊奖励", 0.22, 0.11), // 页眉
            ("前锋球员等级提升", 0.2215, 0.271),
            ("选择", 0.222, 0.722),
            ("中场球员", 0.508, 0.271),
            ("已拥有", 0.508, 0.550),
            ("选择", 0.508, 0.722), // 即使有选择按钮，因已禁用也不可选
            ("后场球员", 0.776, 0.271),
            ("已选择", 0.776, 0.722), // 已选中文案不是禁用，但也不是新的可点「选择」按钮
        ]);
        assert!(!is_slot_disabled(&o, REWARD_PANEL_X[0]));
        assert_eq!(
            selectable_button_for_slot(&o, REWARD_PANEL_X[0]),
            Some((0.222, 0.722))
        );

        assert!(is_slot_disabled(&o, REWARD_PANEL_X[1]));
        assert_eq!(selectable_button_for_slot(&o, REWARD_PANEL_X[1]), None);

        assert!(!is_slot_disabled(&o, REWARD_PANEL_X[2]));
        assert_eq!(selectable_button_for_slot(&o, REWARD_PANEL_X[2]), None);

        // 顶部页眉（y < 0.18）或底部提示栏（y > 0.82）的禁用词不得误伤卡片槽位
        let outside = ocr(&[
            ("已领取", 0.2215, 0.10),
            ("不可选", 0.2215, 0.88),
            ("选择", 0.222, 0.722),
        ]);
        assert!(!is_slot_disabled(&outside, REWARD_PANEL_X[0]));
        assert_eq!(
            selectable_button_for_slot(&outside, REWARD_PANEL_X[0]),
            Some((0.222, 0.722))
        );
    }

    #[test]
    fn disabled_cards_are_skipped_in_planners_and_fallback() {
        // 1. 阵容奖励：前锋 S+A=9 但带「不可选」，必须跳过并选中场 B+C=5
        let squad = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("不可选", 0.2215, 0.520),
            ("中场捆绑包", 0.508, 0.271),
            ("后场捆绑包", 0.776, 0.271),
            ("S", 0.2215 - 0.059, 0.710),
            ("A", 0.2215 + 0.060, 0.710),
            ("B", 0.508 - 0.059, 0.710),
            ("C", 0.508 + 0.060, 0.710),
            ("D", 0.776 - 0.059, 0.710),
            ("D", 0.776 + 0.060, 0.710),
        ]);
        let c = plan_squad_reward(&squad, None).expect("应跳过禁用高分槽选中场");
        assert_eq!(c.slot, RewardSlot::Midfield);
        assert_eq!(c.value, 5);

        // 2. 增能教练：前锋 98(+2) 带「已拥有」，必须跳过选后场 85(+1)
        let coach = ocr(&[
            ("选择一个增能教练加入球队", 0.50, 0.85),
            ("98", 0.2215, 0.52),
            ("+2", 0.2215, 0.65),
            ("已拥有", 0.2215, 0.42),
            ("80", 0.508, 0.52),
            ("85", 0.776, 0.52),
            ("+1", 0.776, 0.65),
        ]);
        let c = plan_booster_coach_reward(&coach).expect("应跳过已拥有教练选后场");
        assert_eq!(c.slot, RewardSlot::Backfield);
        assert_eq!(c.value, 85);

        // 3. 等级奖励形态 A：前锋 15级（最低）但「已满」，必须跳过选中场 28级
        let level_a = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前锋球员等级提升至", 0.2215, 0.271),
            ("15级", 0.2215, 0.650),
            ("已满", 0.2215, 0.500),
            ("中场球员等级提升至", 0.508, 0.271),
            ("28级", 0.508, 0.650),
            ("后场球员等级提升至", 0.776, 0.271),
            ("35级", 0.776, 0.650),
        ]);
        let c = plan_level_reward(&level_a, LEVEL_REWARD_MAX_SELECTABLE).expect("应跳过已满槽");
        assert_eq!(c.slot, RewardSlot::Midfield);
        assert_eq!(c.value, 28);

        // 4. 等级奖励形态 B（单卡总评）：前锋 96 但「未解锁」，必须跳过选后场 84
        let level_b = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前场球员", 0.2215, 0.271),
            ("未解锁", 0.2215, 0.550),
            ("中场球员", 0.508, 0.271),
            ("后场球员", 0.776, 0.271),
            ("96", 0.190, 0.397),
            ("80", 0.468, 0.397),
            ("84", 0.746, 0.397),
        ]);
        let c = plan_level_reward(&level_b, LEVEL_REWARD_MAX_SELECTABLE).expect("应跳过未解锁槽");
        assert_eq!(c.slot, RewardSlot::Backfield);
        assert_eq!(c.value, 84);

        // 5. 等级奖励形态 C（金色技能框兜底）：前锋黄框多但「禁用」，必须跳过选中场
        let gold_frame = frame(
            1280,
            720,
            &[
                (0.16, 0.28, 0.24, 0.32, (20, 180, 230)), // 前锋大块金色
                (0.47, 0.54, 0.25, 0.31, (20, 180, 230)), // 中场金色
            ],
        );
        let level_c = ocr(&[
            ("特殊奖励", 0.5, 0.12),
            ("前场球员", 0.2215, 0.271),
            ("禁用", 0.2215, 0.520),
            ("中场球员", 0.508, 0.271),
            ("后场球员", 0.776, 0.271),
        ]);
        let c = plan_level_reward_with_frame(
            &level_c,
            Some((&gold_frame, 1280, 720)),
            LEVEL_REWARD_MAX_SELECTABLE,
        )
        .expect("应跳过禁用槽选中场黄框");
        assert_eq!(c.slot, RewardSlot::Midfield);

        // 6. 读不全兜底：前锋带「已领取」且有「选择」，中场是「已选择」，仅后场确认可选 → 选后场按钮
        let fallback_ocr = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("已领取", 0.2215, 0.500),
            ("选择", 0.222, 0.722),
            ("中场捆绑包", 0.508, 0.271),
            ("已选择", 0.508, 0.722),
            ("后场捆绑包", 0.776, 0.271),
            ("选择", 0.775, 0.728),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&fallback_ocr, None);
        for _ in 0..PICK_READ_TRIES {
            assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        }
        let clicks: Vec<(f64, f64)> = eff
            .iter()
            .filter_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(clicks, vec![(0.775, 0.728)], "兜底绝不能选禁用卡或已选卡");

        // 7. 全禁用（即使每个槽都有「选择」按钮）：任何 planner 都不选，兜底也不选，进入暂停态
        let all_disabled = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("不可选", 0.2215, 0.500),
            ("选择", 0.222, 0.722),
            ("中场捆绑包", 0.508, 0.271),
            ("已满", 0.508, 0.500),
            ("选择", 0.508, 0.722),
            ("后场捆绑包", 0.776, 0.271),
            ("无法选择", 0.776, 0.500),
            ("选择", 0.776, 0.722),
        ]);
        assert!(plan_squad_reward(&all_disabled, None).is_none());
        assert!(confirmed_fallback_choice(&all_disabled, RewardPage::SquadPick).is_none());
        let mut st_all = RewardState::new();
        let mut eff_all = Vec::new();
        let ctx_all = state_ctx(&all_disabled, None);
        for _ in 0..(PAGE_ROUND_LIMIT + 5) {
            assert_eq!(st_all.step(&ctx_all, &mut eff_all), Some(StepOutcome::Wait));
        }
        assert!(!eff_all.iter().any(|e| matches!(e, SideEffect::Click { .. })));
        assert!(st_all.paused_no_evidence);
    }

    #[test]
    fn blank_reward_page_pauses_without_clicking_or_back_past_round_limit() {
        // 卡片区域空白（仅识别到奖励页壳子，连续 >=3 拍无任何选择按钮）
        let blank = ocr(&[("特殊奖励", 0.13, 0.11), ("下一步", 0.93, 0.93)]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&blank, None);

        for _ in 0..(PAGE_ROUND_LIMIT + 15) {
            assert_eq!(
                st.step(&ctx, &mut eff),
                Some(StepOutcome::Wait),
                "无可选证据暂停态下即使超过 PAGE_ROUND_LIMIT 也绝不能发 Act/Back"
            );
        }

        assert!(
            !eff.iter().any(|e| matches!(e, SideEffect::Click { .. })),
            "空白奖励页不得发出任何 Click"
        );
        let pause_errors: Vec<&str> = eff
            .iter()
            .filter_map(|e| match e {
                SideEffect::Log { level, text }
                    if *level == "Error" && text.contains("暂停") && text.contains("无可选证据") =>
                {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            pause_errors.len(),
            1,
            "进入无可选证据暂停态时应只打一次 Error 日志"
        );
    }

    #[test]
    fn partial_text_only_clicks_confirmed_selectable_button_not_title() {
        // 仅读出部分文字且只有中场槽位有确认「选择」按钮（前锋为「已选」，后场缺失）
        let partial = ocr(&[
            ("特殊奖励", 0.13, 0.11),
            ("前场球员", 0.2215, 0.271),
            ("已选", 0.222, 0.722),
            ("中场球员", 0.508, 0.271),
            ("选择", 0.505, 0.726),
            ("后场球员", 0.776, 0.271),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&partial, None);

        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        assert!(
            !eff.iter().any(|e| matches!(e, SideEffect::Click { .. })),
            "前两拍必须等待重识别，不得点击"
        );

        assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        let clicks: Vec<(f64, f64)> = eff
            .iter()
            .filter_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(clicks, vec![(0.505, 0.726)]);
        assert!((clicks[0].1 - REWARD_TITLE_Y).abs() > 0.1);
        assert!(eff.iter().any(|e| match e {
            SideEffect::Log { level, text } => *level == "Warn" && text.contains("中场"),
            _ => false,
        }));
    }

    #[test]
    fn popup_occlusion_or_layout_change_with_titles_only_preserves_scene() {
        // 弹窗遮挡/改版布局：仅有面板标题、无评级也无「选择」按钮 → 绝不点标题、保留现场
        let occluded = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
            ("后场捆绑包", 0.776, 0.271),
            ("网络波动提示", 0.500, 0.500),
        ]);
        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx = state_ctx(&occluded, None);

        for _ in 0..(PAGE_ROUND_LIMIT + 10) {
            assert_eq!(st.step(&ctx, &mut eff), Some(StepOutcome::Wait));
        }

        assert!(
            !eff.iter().any(|e| matches!(e, SideEffect::Click { .. })),
            "无「选择」按钮时绝不能盲点标题坐标 REWARD_TITLE_Y"
        );
        let err_count = eff
            .iter()
            .filter(|e| matches!(e, SideEffect::Log { level: "Error", .. }))
            .count();
        assert_eq!(err_count, 1, "只应在进入暂停态时记录一次 Error 日志");
    }

    #[test]
    fn pause_clears_after_leaving_reward_page_for_two_frames_and_resumes() {
        let occluded = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
        ]);
        let home = ocr(&[("前往比赛", 0.15, 0.25), ("活动设置", 0.15, 0.40)]);
        let readable = ocr(&[
            ("前锋捆绑包", 0.2215, 0.271),
            ("中场捆绑包", 0.508, 0.271),
            ("后场捆绑包", 0.776, 0.271),
            ("A", 0.1625, 0.710),
            ("B", 0.2815, 0.710),
            ("D", 0.449, 0.710),
            ("C", 0.568, 0.710),
            ("S", 0.717, 0.710),
            ("A", 0.836, 0.710),
        ]);

        let mut st = RewardState::new();
        let mut eff = Vec::new();
        let ctx_occ = state_ctx(&occluded, None);
        let ctx_home = state_ctx(&home, None);
        let ctx_ok = state_ctx(&readable, None);

        // 连续 3 拍进入暂停态
        for _ in 0..PICK_READ_TRIES {
            assert_eq!(st.step(&ctx_occ, &mut eff), Some(StepOutcome::Wait));
        }
        assert!(st.paused_no_evidence);

        // 单帧离开（OCR 闪烁）不复位暂停态
        assert_eq!(st.step(&ctx_home, &mut eff), None);
        assert!(st.paused_no_evidence);
        eff.clear();
        assert_eq!(st.step(&ctx_occ, &mut eff), Some(StepOutcome::Wait));
        assert!(eff.is_empty(), "单帧闪烁后回到原页应继续静默暂停");

        // 连续 2 帧离开奖励页 → reset() 清除暂停态
        assert_eq!(st.step(&ctx_home, &mut eff), None);
        assert_eq!(st.step(&ctx_home, &mut eff), None);
        assert!(!st.paused_no_evidence);
        assert_eq!(st.current(), None);

        // 再次进入可读的新奖励页 → 恢复正常识别并点击最高分组（后场 S+A）
        eff.clear();
        assert_eq!(st.step(&ctx_ok, &mut eff), Some(StepOutcome::Wait));
        let clicks: Vec<(f64, f64)> = eff
            .iter()
            .filter_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(clicks, vec![(0.776, REWARD_TITLE_Y)]);
    }
}
