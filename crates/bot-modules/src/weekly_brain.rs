//! 周活动（国际服）判定层。对应 C# `Core/Bot/Scenarios/Weekly/WeeklyBrain*.cs`（5 个分部类）。
//!
//! ## 为什么单独一层
//!
//! 正式版把「周活动」拆成判定（`WeeklyBrain`）与流程（`WeeklyEventScenario`）两份：
//! 判定是**纯函数**（OCR + 像素 → 界面枚举 / 决策枚举），流程持状态。照搬这个切分，
//! 每个判定都能拿真实帧单测，流程层只负责「上一拍发生了 → 这一拍干什么」。
//!
//! ## C# 侧血泪注释（判定顺序为什么是这个顺序）
//!
//! 19 个界面的判定**顺序即优先级**，每一条下面都写着一次实机事故。最要紧的三条：
//!
//! 1. `ChallengeUnlockPopup` 必须先于 `ChallengeList` —— 弹窗是半透明盖层，清单标题 /
//!    卡号 / 底栏「返回」全都能透过它读到。先判清单会把弹窗当成可操作清单，卡位锁探针
//!    又被浅灰底误判成「锁定」→ 回撤退 B → B 退不掉 → 死循环。
//! 2. `AdvicePanel` 必须先于盖层弹窗 —— 面板右上角「B 关闭」是蓝色按钮，会被 YOLO
//!    判成 `btn_confirm`，落进「弹窗有确认键」分支盲按 A（而 A 正好点在左列「建议」上）。
//! 3. `MatchHistory` 必须在任何弹窗 / 主页判定之前 —— 活动主页的「比赛历史」是左列
//!    面板标签（y≈0.38），比赛历史页的才是页标题（y<0.22）。
//!
//! ## 可变内容禁令
//!
//! 活动名 / 队徽 / 比分 / 奖励数值 / 球员名每周轮换，一律不作判定点。所有判据只用
//! 固定 UI 文案与固定版式（像素探针）。

use bot_vision::region::{
    count_gray_ref, count_green_ref, count_red_ref, median_luma,
};
use bot_vision::{OcrResult, OcrText, OcrWord};

/// 难度档位（与 `MatchBrain.Difficulties` 逐字一致）。
///
/// 顺序即游戏内的排列顺序，很多步数计算直接拿它当基准。
pub const LEVELS: [&str; 7] = [
    "新手",
    "业余",
    "标准",
    "职业",
    "顶尖球员",
    "超级球星",
    "传奇",
];

/// 比赛计划编辑页左列侧边栏的固定项（自上而下）。
pub const SQUAD_SIDEBAR_ITEMS: [&str; 4] = ["球队", "替补球员", "后备球员", "自动配置球员"];

pub const SIDEBAR_FOCUSED_LUMA: i32 = 120;
pub const SIDEBAR_FOCUSED_LUMA_GAP: i32 = 40;

pub const INTRO_ENTER_TRIES_BEFORE_NUDGE: u32 = 4;
pub const INTRO_FOCUSED_LUMA: i32 = 120;
pub const INTRO_FOCUSED_LUMA_GAP: i32 = 40;

pub const PICK_CONFIRM_GRACE_FRAMES: u32 = 2;
pub const MAX_PICK_NEXT_ATTEMPTS: u32 = 3;
pub const MAX_PICK_ESCAPES: u32 = 3;

/// 挑战清单两列卡片右缘（左卡 / 右卡）。锁与勾的探针窗口都以它为基准。
pub const CHALLENGE_SLOT_RIGHTS: [f64; 2] = [0.352, 0.645];
/// 挑战清单单张卡的归一化宽度（左缘 = `right - CHALLENGE_SLOT_WIDTH`）。
pub const CHALLENGE_SLOT_WIDTH: f64 = 0.29;

/// 挑战清单指定列（0 = 左列，1 = 右列）的归一化横向范围 `(left, right)`。
pub fn challenge_slot_bounds(slot: usize) -> Option<(f64, f64)> {
    let right = CHALLENGE_SLOT_RIGHTS.get(slot).copied()?;
    let left = (right - CHALLENGE_SLOT_WIDTH).max(0.0);
    Some((left, right))
}

/// 活动列表四张卡的右缘（`ResolveNextEventSlot` 里用不到，留作版式标定）。
pub const CARD_RIGHT_EDGES: [f64; 4] = [0.352, 0.643, 0.946, 1.24];

pub const DROPDOWN_ROW_STEP_Y: f64 = 0.0425;

/// 一帧的原始像素（BGRA，行优先）。判定层只借用，不持有。
pub type Frame<'a> = Option<(&'a [u8], u32, u32)>;

/// 周活动的 19 个界面。对应 C# `WkScreen`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WkScreen {
    None,
    EventsList,
    EventIntro,
    EntryPopup,
    EventHome,
    MatchHistory,
    EventSettings,
    AdvicePanel,
    ChallengeList,
    ChallengeUnlockPopup,
    EventDifficulty,
    RegionSelect,
    TeamSelect,
    TeamConfirm,
    TeamEffortHome,
    PlayerCardRestrictPopup,
    MatchPlanInvalidPopup,
    SquadLineupEdit,
    AutoConfigOptions,
}

impl WkScreen {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "未识别",
            Self::EventsList => "活动列表",
            Self::EventIntro => "活动介绍",
            Self::EntryPopup => "入场弹窗",
            Self::EventHome => "活动主页",
            Self::MatchHistory => "比赛历史",
            Self::EventSettings => "活动设置",
            Self::AdvicePanel => "建议面板",
            Self::ChallengeList => "挑战清单",
            Self::ChallengeUnlockPopup => "挑战解锁弹窗",
            Self::EventDifficulty => "选择赛事等级",
            Self::RegionSelect => "选择地区",
            Self::TeamSelect => "选择球队",
            Self::TeamConfirm => "球队确认弹窗",
            Self::TeamEffortHome => "阵容挑战主页",
            Self::PlayerCardRestrictPopup => "球员卡限制弹窗",
            Self::MatchPlanInvalidPopup => "无法进行比赛弹窗",
            Self::SquadLineupEdit => "比赛计划编辑页",
            Self::AutoConfigOptions => "自动配置选项弹窗",
        }
    }
}

// ===========================================================================
// 通用取词工具
// ===========================================================================

/// 在**合并词**（原始词 ∪ 行合并词）里找一枚按钮词，冲突时取置信度最高者。
///
/// 对应 C# `OcrBrain.FindButton`：纯 ASCII 关键词用整词相等（避免 `OK` 命中
/// `Opoku` 这类球员名），中文关键词用包含。
pub fn find_button<'a>(ocr: &'a OcrResult, label: &str) -> Option<OcrWord> {
    let ascii = label.is_ascii();
    let key = OcrText::new(label);
    ocr.merged_words()
        .into_iter()
        .filter(|w| {
            let t = w.norm();
            if ascii {
                t.eq(label)
            } else {
                t.contains(key.norm())
            }
        })
        .fold(None::<OcrWord>, |best, w| match best {
            Some(b) if b.confidence >= w.confidence => Some(b),
            _ => Some(w),
        })
}

/// 是否有某个词（不要求整词）。
fn any_word(ocr: &OcrResult, key: &str) -> bool {
    let k = OcrText::new(key);
    ocr.words.iter().any(|w| w.norm().contains(k.norm()))
}

/// 是否有某个词满足位置谓词。
fn any_word_at(ocr: &OcrResult, key: &str, pred: impl Fn(&OcrWord) -> bool) -> bool {
    let k = OcrText::new(key);
    ocr.words
        .iter()
        .any(|w| pred(w) && w.norm().contains(k.norm()))
}

fn has_random_chip(ocr: &OcrResult) -> bool {
    any_word_at(ocr, "随机", |w| w.center_y() > 0.85)
}

fn has_match_tab_row(ocr: &OcrResult) -> bool {
    // ★必须限定 y<0.16：介绍页正文写着「这是一个对阵AI活动…」，那行在 y≈0.26。
    any_word_at(ocr, "对阵AI", |w| w.center_y() < 0.16)
        || any_word_at(ocr, "对阵玩家", |w| w.center_y() < 0.16)
}

fn has_squad_sidebar(ocr: &OcrResult) -> bool {
    any_word_at(ocr, "自动配置球员", |w| w.x < 0.30)
}

fn settings_title(ocr: &OcrResult) -> bool {
    ocr.words.iter().any(|w| {
        w.center_y() < 0.2 && w.norm().norm().replace(' ', "").contains("活动设置")
    })
}

// ===========================================================================
// 19 个界面判定
// ===========================================================================

/// 列表页顶栏「对阵AI / 对阵玩家」页签行（y<0.16）。
pub fn is_events_list(ocr: &OcrResult) -> bool {
    has_match_tab_row(ocr)
}

/// 活动介绍页：只有「进入」+「详情」两枚按钮。
///
/// ★不用「巡回活动」—— 列表卡上也印着该词。
pub fn is_event_intro(ocr: &OcrResult) -> bool {
    any_word(ocr, "进入") && any_word(ocr, "详情")
}

/// 积分版活动主页：左上有「前往比赛」，右栏有积分三件套之一。
pub fn is_event_home(ocr: &OcrResult) -> bool {
    ocr.joined_contains("前往比赛")
        && (ocr.joined_contains_any(&["总活动积分", "胜场积分", "球员加分", "主要奖励"]))
}

/// 阵容挑战（Team Effort）主页：固定词三件套。
///
/// 与积分版主页互斥：那边有积分/主要奖励，这边一条都没有；两边共用「前往比赛」。
/// 收「活动已完成」是因为赛程打完的主页没有「下一场比赛」行，不收就会漏成 None
/// → 场景层按弹窗盲按 A，在已完成的活动上反复按前往比赛（2026-11-27 实机）。
pub fn is_team_effort_home(ocr: &OcrResult) -> bool {
    if ocr.joined_contains_any(&[
        "选择赛事等级", "赛程表", "我的联赛积分", "兑换积分",
        "赛季纪录",
    ])
    {
        return false;
    }
    ocr.joined_contains("前往比赛")
        && ocr.joined_contains("赛程")
        && (ocr.joined_contains_any(&["下一场比赛", "赛事等级"])
            || is_activity_completed(ocr))
}

/// 阵容挑战主页的完成态：赛程全部打完，标题换成固定文案。
pub fn is_activity_completed(ocr: &OcrResult) -> bool {
    ocr.joined_contains_any(&["活动已完成", "收件箱领取奖励"])
}

/// 比赛历史页：★必须在任何弹窗 / 主页判定之前。
///
/// 活动主页的「比赛历史」是左列面板标签（y≈0.38），比赛历史页的才是页标题（y<0.22）。
pub fn is_match_history(ocr: &OcrResult) -> bool {
    !ocr.joined_contains("前往比赛")
        && ocr.joined_contains("返回")
        && ocr
            .words
            .iter()
            .any(|w| w.center_y() < 0.22 && w.norm().contains(OcrText::new("比赛历史").norm()))
}

/// 建议面板：★必须先于盖层弹窗。
///
/// 面板右上角「B 关闭」是蓝色按钮，会被 YOLO 判成 `btn_confirm`。
pub fn is_advice_panel(ocr: &OcrResult) -> bool {
    ocr.joined_contains_any(&["建议列表", "场比赛的建议"])
        || (any_word_at(ocr, "关闭", |w| w.center_y() < 0.16)
            && (any_word(ocr, "分析师") || any_word(ocr, "建议")))
}

/// 挑战清单：标题词，或两列卡号特征。
pub fn is_challenge_list(ocr: &OcrResult) -> bool {
    has_challenge_title(ocr) || has_challenge_list_card_numbers(ocr)
}

fn has_challenge_title(ocr: &OcrResult) -> bool {
    ocr.lines().iter().any(|line| line.y < 0.22 && line.text.contains("挑战清单"))
}

/// 挑战解锁弹窗：★必须先于挑战清单。
pub fn is_challenge_unlock_popup(ocr: &OcrResult) -> bool {
    let centered_ok = find_button(ocr, "OK").is_some_and(|w| w.center_y() < 0.85);
    (ocr.joined_contains("已解锁") && (centered_ok || ocr.joined_contains("测试自己的技巧")))
        || (centered_ok && (ocr.joined_contains("挑战清单") || has_challenge_list_card_numbers(ocr)))
}

/// 单场周活动「选择赛事等级」整页：页首大标题 + 左列 ≥2 个难度名。
///
/// ★左列难度词必须限定 x<0.25 —— 活动设置浮层里也有同名词，靠 x 区分。
pub fn is_event_difficulty_page(ocr: &OcrResult) -> bool {
    let title = any_word_at(ocr, "选择赛事等级", |w| w.center_y() < 0.18);
    let count = LEVELS
        .iter()
        .filter(|d| any_word_at(ocr, d, |w| w.x < 0.25))
        .count();
    title && count >= 2
}

/// 球队确认弹窗「要使用<队名>吗？」。
///
/// 单认「要使用」会被别处同词文案误吃，必须配「取消」（弹窗恒带）。
pub fn is_team_confirm_popup(ocr: &OcrResult) -> bool {
    ocr.joined_contains("更改选择的球队")
        || (ocr.joined_contains("要使用") && ocr.joined_contains("取消"))
}

pub fn is_region_select_page(ocr: &OcrResult) -> bool {
    has_random_chip(ocr) && any_word(ocr, "选择地区")
}

pub fn is_team_select_page(ocr: &OcrResult) -> bool {
    has_random_chip(ocr) && any_word(ocr, "选择球队")
}

/// 阵容挑战入场弹窗「球员卡限制」。
///
/// OK 限 y<0.85：底栏「B 返回」蓝框会被同款词/框吃掉。
pub fn is_player_card_restrict_popup(ocr: &OcrResult) -> bool {
    ocr.joined_contains("球员卡限制")
        || (ocr.joined_contains("将无法在后续比赛中使用")
            && find_button(ocr, "OK").is_some_and(|w| w.center_y() < 0.85))
}

/// 赛后「无法进行比赛」弹窗（比赛计划里有失效球员卡）。
///
/// 副标题片段「不能在后续比赛中使用」与入场弹窗的「将无法在后续比赛中使用」
/// 前缀不同，两者互不吃。
pub fn is_match_plan_invalid_popup(ocr: &OcrResult) -> bool {
    ocr.joined_contains("无法进行比赛")
        || (ocr.joined_contains("不能在后续比赛中使用")
            && find_button(ocr, "OK").is_some_and(|w| w.center_y() < 0.85))
}

/// 比赛计划编辑页（底栏 Y 打开的阵容页）。
pub fn is_squad_lineup_edit(ocr: &OcrResult) -> bool {
    has_squad_sidebar(ocr)
        && (ocr.joined_contains_any(&["实时更新评价", "球员详细数据"]))
}

/// 「自动配置球员」选项弹窗（编辑页背后侧边栏仍在 + 屏中部出现「重视」）。
pub fn is_auto_config_options_popup(ocr: &OcrResult) -> bool {
    has_squad_sidebar(ocr) && any_word(ocr, "重视")
}

// ===========================================================================
// 主页 / 列表 / 赛程的补充判据
// ===========================================================================

/// 主要奖励已完成（右栏文案 或 右下绿勾）。
/// 若明确读到「离获得主要奖励」（进行中），直接否决像素兜底避免误判完成。
pub fn is_main_reward_done(ocr: &OcrResult, frame: Frame<'_>) -> bool {
    if main_reward_pending(ocr) {
        return false;
    }
    ocr.joined_contains("获得的主要奖励")
        || count_green_ref_opt(frame, 0.920, 0.965, 0.635, 0.715) >= 50
}

/// 主要奖励进行中（右栏「离获得主要奖励 N%」）。
pub fn main_reward_pending(ocr: &OcrResult) -> bool {
    ocr.joined_contains("离获得主要奖励")
}

/// 挑战卡详情主页（「完成的条件」面板）。
pub fn is_challenge_card_home(ocr: &OcrResult) -> bool {
    ocr.joined_contains("完成的条件")
}

/// 大活动页第 1 格「锦标赛」页（不是活动介绍页）。
pub fn is_tournament_page(ocr: &OcrResult) -> bool {
    ocr.joined_contains("参加锦标赛")
        || (ocr.joined_contains("自定义锦标赛") && any_word_at(ocr, "锦标赛", |w| w.center_y() < 0.25))
}

/// 介绍页「详情」说明面板：页内没有「进入」，只能 B 关掉再上移对准「进入」。
pub fn is_intro_detail_panel(ocr: &OcrResult) -> bool {
    ocr.words.len() >= 8
        && !ocr.words.iter().any(|w| w.norm().contains(OcrText::new("进入").norm()))
        && any_word_at(ocr, "关闭", |w| w.center_y() < 0.16)
}

/// 活动列表某槽位卡右上角的绿勾（已完成）。
pub fn detect_green_check(frame: Frame<'_>, slot: usize) -> bool {
    let Some(right) = CARD_RIGHT_EDGES.get(slot).copied() else {
        return false;
    };
    count_green_ref_opt(frame, right - 0.065, right - 0.005, 0.150, 0.220) >= 50
}

/// 底栏「比赛计划」按钮右上角的红色叹号（比赛计划里有球员卡失效）。
///
/// 命中 = 必须先 Y 进比赛计划修阵容，否则按「前往比赛」只会弹「无法进行比赛」，
/// 整夜「弹窗 → 前往比赛 → 弹窗」零场次。
pub fn detect_plan_badge(frame: Frame<'_>, ocr: &OcrResult) -> bool {
    if !any_word_at(ocr, "比赛计划", |w| w.center_y() > 0.85) {
        return false;
    }
    count_red_ref_opt(frame, 0.700, 0.800, 0.865, 0.965) >= 60
}

fn count_green_ref_opt(frame: Frame<'_>, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    match frame {
        Some((bgra, w, h)) => count_green_ref(bgra, w, h, x0, x1, y0, y1),
        None => 0,
    }
}

fn count_red_ref_opt(frame: Frame<'_>, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    match frame {
        Some((bgra, w, h)) => count_red_ref(bgra, w, h, x0, x1, y0, y1),
        None => 0,
    }
}

fn count_gray_ref_opt(frame: Frame<'_>, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    match frame {
        Some((bgra, w, h)) => count_gray_ref(bgra, w, h, x0, x1, y0, y1),
        None => 0,
    }
}

fn median_luma_opt(frame: Frame<'_>, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    match frame {
        Some((bgra, w, h)) => median_luma(bgra, w, h, x0, x1, y0, y1),
        None => 0,
    }
}

// ===========================================================================
// 主分类（顺序即优先级）
// ===========================================================================

/// 周活动界面分类。顺序照 C# `WeeklyBrain.Classify`，每条都有实机事故在守。
pub fn classify(ocr: &OcrResult, frame: Frame<'_>) -> WkScreen {
    // 1) 球员卡限制弹窗：进入活动后必弹一次，只有一枚 OK，★必须最先判。
    if is_player_card_restrict_popup(ocr) {
        return WkScreen::PlayerCardRestrictPopup;
    }
    // 2) 比赛计划失效弹窗：不先判会被 popupOnTop 归成 EntryPopup 盲按 A，
    //    整夜弹窗→前往比赛→弹窗零场次。
    if is_match_plan_invalid_popup(ocr) {
        return WkScreen::MatchPlanInvalidPopup;
    }
    // 3) 自动配置选项弹窗：★先于编辑页，否则落编辑页分支再按一次 A 重复确认。
    if is_auto_config_options_popup(ocr) {
        return WkScreen::AutoConfigOptions;
    }
    if is_squad_lineup_edit(ocr) {
        return WkScreen::SquadLineupEdit;
    }
    // 5) 挑战解锁弹窗：★必须先于挑战清单（见模块头注释）。
    if is_challenge_unlock_popup(ocr) {
        return WkScreen::ChallengeUnlockPopup;
    }
    if is_challenge_list(ocr) {
        // 半透明提示下仍能读到清单。只认居中按钮，避免把底栏「确认」误当成弹窗。
        if ocr.words.iter().any(|w| {
            (0.30..=0.70).contains(&w.x) && (0.40..0.85).contains(&w.y)
                && matches!(
                    w.norm().norm(),
                    "确认" | "确定" | "继续" | "下一步" | "取消" | "关闭" | "重试"
                )
        }) {
            return WkScreen::EntryPopup;
        }
        return WkScreen::ChallengeList;
    }
    // 7) 建议面板：★必须先于盖层弹窗。
    if is_advice_panel(ocr) {
        return WkScreen::AdvicePanel;
    }
    // 8) 比赛历史：★必须在任何弹窗 / 主页判定之前。
    if is_match_history(ocr) {
        return WkScreen::MatchHistory;
    }
    // 9) 球队流程三页：确认弹窗盖在球队页上，必须最先判。
    if is_team_confirm_popup(ocr) {
        return WkScreen::TeamConfirm;
    }
    if is_region_select_page(ocr) {
        return WkScreen::RegionSelect;
    }
    if is_team_select_page(ocr) {
        return WkScreen::TeamSelect;
    }
    // 10) 难度页：★先于盖层弹窗门控。
    if is_event_difficulty_page(ocr) {
        return WkScreen::EventDifficulty;
    }

    // 11) 盖层弹窗门控。
    let popup_on_top = ocr.joined_contains_any(&["下一步", "确认"])
        || find_button(ocr, "OK").is_some_and(|w| w.center_y() < 0.85);
    let event_home_body = is_event_home(ocr);
    let team_effort_home_body = is_team_effort_home(ocr);
    let events_list_tabs = is_events_list(ocr);
    let intro_mark = is_event_intro(ocr);
    if popup_on_top
        && (settings_title(ocr) || event_home_body || team_effort_home_body || events_list_tabs)
    {
        return WkScreen::EntryPopup;
    }
    // 12) 活动设置：底栏有「X 活动设置」按钮词 y≈0.93，不限 y 会把主页误判成设置浮层。
    if settings_title(ocr) {
        return WkScreen::EventSettings;
    }
    // 13) 专用比赛计划浮层。
    if ocr.joined_contains("专用比赛计划") {
        return WkScreen::EntryPopup;
    }
    // 14) 两个主页：★必须在活动列表 / 介绍页之前判。
    if event_home_body {
        return WkScreen::EventHome;
    }
    if team_effort_home_body {
        return WkScreen::TeamEffortHome;
    }
    // 15) 活动列表：★必须限定 y<0.16。
    if events_list_tabs {
        return WkScreen::EventsList;
    }
    // 16) 介绍页：★只用「进入」+「详情」。
    if intro_mark {
        return WkScreen::EventIntro;
    }
    // 17) 兜底。
    let _ = frame;
    WkScreen::None
}

// ===========================================================================
// 挑战清单：卡扫描 / 锁与勾的像素探针
// ===========================================================================

/// 一张挑战卡。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WkChallengeCard {
    /// 卡号（OCR 读到的两位数字）。
    pub index: i64,
    /// 0 = 左列，1 = 右列。
    pub slot: usize,
    pub locked: bool,
    pub checked: bool,
}

/// 挑战清单是否带「两列卡号 + 底栏返回」的特征。
///
/// 判据（C# 原样）：卡号带 `h>=0.08 && 0.15<=y<=0.40 && x<0.72`，归一化后去掉非数字，
/// 左右两列都有独立两位卡号，且底栏有「返回」。
pub fn has_challenge_list_card_numbers(ocr: &OcrResult) -> bool {
    let (mut left, mut right) = (false, false);
    for w in &ocr.words {
        if let Some((_, slot)) = card_number_of(w) {
            if slot == 0 {
                left = true;
            } else {
                right = true;
            }
        }
    }
    left && right && any_word_at(ocr, "返回", |w| w.y > 0.80)
}

/// 从一枚词里读出「挑战卡号」。
///
/// 返回 `(卡号, 列)`；不是卡号返回 `None`。
fn card_number_of(w: &OcrWord) -> Option<(i64, usize)> {
    read_card_number(w, false)
}

/// 标题和返回键同时存在时，允许大号卡号漏掉前导 0、字框略矮或把 01 读成 OI。
/// 仅在两列卡号区读取独立数字，不从奖励、日期、比分和进度里截取卡号。
fn read_card_number(w: &OcrWord, titled: bool) -> Option<(i64, usize)> {
    let min_h = if titled { 0.055 } else { 0.08 };
    if w.h < min_h || !(0.15..=0.40).contains(&w.y) || !(0.06..0.72).contains(&w.x) {
        return None;
    }
    let mut number = String::new();
    let text = w.text.trim().trim_start_matches('#').trim_end_matches('.');
    for c in text.chars() {
        number.push(match c {
            '0'..='9' => c,
            '０'..='９' => char::from_u32(c as u32 - 0xfee0)?,
            'o' | 'O' => '0',
            'I' | 'l' | '|' if number == "0" => '1',
            _ => return None,
        });
    }
    if number.len() > 2 || (!titled && number.len() != 2) {
        return None;
    }
    let n = number.parse::<i64>().ok()?;
    (n > 0).then_some((n, if w.x < 0.33 { 0 } else { 1 }))
}

/// 是否为同时带顶部「挑战清单」标题与底栏「返回」且非卡详情页的清单画面。
pub fn is_titled_challenge_list(ocr: &OcrResult) -> bool {
    has_challenge_title(ocr)
        && ocr.words.iter().any(|w| w.y > 0.80 && w.norm().contains("返回"))
        && !is_challenge_card_home(ocr)
}

/// 扫描挑战清单上的全部卡（按卡号升序，同号去重）。
///
/// 锁与勾都要像素帧；没有帧时两者恒 `false`（宁可多按一次 A，也不误判成「已通关」）。
pub fn scan_challenge_cards(ocr: &OcrResult, frame: Frame<'_>) -> Vec<WkChallengeCard> {
    let mut out: Vec<WkChallengeCard> = Vec::new();
    let titled = is_titled_challenge_list(ocr);
    for w in &ocr.words {
        let Some((index, slot)) = read_card_number(w, titled) else {
            continue;
        };
        if out.iter().any(|c| c.index == index) {
            continue;
        }
        out.push(WkChallengeCard {
            index,
            slot,
            locked: detect_challenge_lock(frame, slot),
            checked: detect_challenge_check(frame, slot),
        });
    }
    out.sort_by_key(|c| c.index);
    out
}

/// 挑战清单当前视觉焦点判定结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WkChallengeFocus {
    /// 无可用像素或焦点框线索（例如无像素帧的单测）。
    Unavailable,
    /// 明确聚焦在第 `slot` 列（0 = 左列，1 = 右列）。
    Slot(usize),
    /// 有画面或检测线索，但焦点不明确（低对比度、双槽同亮、或像素与检测冲突）。
    Ambiguous,
    /// 画面存在弹窗/遮挡，禁止确认与左移。
    Occluded,
}

fn slot_white_border_ratio(bgra: &[u8], w: u32, h: u32, left: f64, right: f64) -> f64 {
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return 0.0;
    }
    let xa = ((left * w as f64).round() as u32).min(w);
    let xb = ((right * w as f64).round() as u32).min(w);
    let ya = ((0.16 * h as f64).round() as u32).min(h);
    let yb = ((0.85 * h as f64).round() as u32).min(h);
    let rx = ((w as f64 * 0.008) as u32).max(2);
    let ry = ((h as f64 * 0.008) as u32).max(2);
    if xb <= xa.saturating_add(rx * 2) || yb <= ya.saturating_add(ry * 2) {
        return 0.0;
    }
    let mut hits = 0u32;
    let mut total = 0u32;
    let mut y = ya;
    while y < yb {
        let on_h_edge = y < ya + ry || y >= yb - ry;
        let mut x = xa;
        while x < xb {
            if on_h_edge || x < xa + rx || x >= xb - rx {
                let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
                if i + 3 < bgra.len() {
                    let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
                    let mx = r.max(g).max(b);
                    let mn = r.min(g).min(b);
                    total += 1;
                    if mn >= 195 && mx - mn <= 35 {
                        hits += 1;
                    }
                }
            }
            x += 2;
        }
        y += 2;
    }
    if total == 0 {
        0.0
    } else {
        hits as f64 / total as f64
    }
}

/// 判断挑战清单指定槽位是否呈现真实卡片表面（排除纯黑空槽或严重压暗遮挡）。
pub fn challenge_slot_has_card_surface(frame: Frame<'_>, slot: usize) -> bool {
    let Some((bgra, w, h)) = frame else {
        return false;
    };
    let Some((left, right)) = challenge_slot_bounds(slot) else {
        return false;
    };
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return false;
    }
    let body = median_luma(bgra, w, h, left + 0.04, right - 0.04, 0.32, 0.72);
    body >= 24 || slot_white_border_ratio(bgra, w, h, left, right) >= 0.15
}

/// 检测挑战清单两列卡片的像素焦点，同时返回是否存在双槽同亮或多信号冲突。
///
/// 结合卡面主体亮度（聚焦白卡 `>= 170` 且领先另一列 `>= 50`）与四周边框白环占比
/// （`>= 0.35` 且显著领先另一列）。两项结论冲突或双槽均亮时返回 `(Ambiguous, true)`。
pub fn detect_challenge_slot_focus_detail(frame: Frame<'_>) -> (WkChallengeFocus, bool) {
    let Some((bgra, w, h)) = frame else {
        return (WkChallengeFocus::Unavailable, false);
    };
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return (WkChallengeFocus::Ambiguous, true);
    }
    let mut lumas = [0i32; 2];
    let mut rings = [0.0f64; 2];
    for slot in 0..2 {
        let (left, right) = challenge_slot_bounds(slot).expect("2 slots");
        lumas[slot] = median_luma(bgra, w, h, left + 0.04, right - 0.04, 0.32, 0.72);
        rings[slot] = slot_white_border_ratio(bgra, w, h, left, right);
    }
    let luma_winner = if lumas[0] >= 170 && lumas[0] - lumas[1] >= 50 {
        Some(0)
    } else if lumas[1] >= 170 && lumas[1] - lumas[0] >= 50 {
        Some(1)
    } else {
        None
    };
    let ring_winner = if rings[0] >= 0.35 && rings[0] >= rings[1] * 2.0 && rings[1] < 0.18 {
        Some(0)
    } else if rings[1] >= 0.35 && rings[1] >= rings[0] * 2.0 && rings[0] < 0.18 {
        Some(1)
    } else {
        None
    };
    let both_lit = (lumas[0] >= 170 && lumas[1] >= 170) || (rings[0] >= 0.35 && rings[1] >= 0.35);
    match (luma_winner, ring_winner) {
        (Some(a), Some(b)) if a != b => (WkChallengeFocus::Ambiguous, true),
        (Some(s), _) => (WkChallengeFocus::Slot(s), false),
        (None, Some(s)) => (WkChallengeFocus::Slot(s), false),
        (None, None) => (WkChallengeFocus::Ambiguous, both_lit),
    }
}

/// 检测挑战清单两列卡片的像素焦点。
pub fn detect_challenge_slot_focus(frame: Frame<'_>) -> WkChallengeFocus {
    detect_challenge_slot_focus_detail(frame).0
}

/// 挑战清单目标卡解析结论：严格区分直接 OCR 命中、相邻卡有限推断、窗口右偏与冲突/缺失。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WkChallengeRecover {
    /// 直接 OCR 读到了目标卡。
    Direct(WkChallengeCard),
    /// 直接 OCR 漏读目标卡号，由相邻槽位直接卡号与版式/卡面/焦点证据有限推断。
    Inferred {
        card: WkChallengeCard,
        anchor_index: i64,
    },
    /// 当前直接可见卡号全部大于目标卡（窗口已右偏，需要有限左移恢复）。
    WindowRightOfTarget { min_visible: i64 },
    /// 两槽直接卡号冲突（同槽多号、逆序或跨号不连续）。
    Conflict,
    /// 未读到目标卡且不满足安全推断前提。
    Missing,
}

/// 在不污染 `scan_challenge_cards` 原始结果的前提下，解析目标卡 `target_index`。
///
/// 有限恢复条件：
/// - 仅在带顶部「挑战清单」标题与底栏「返回」的清单页且未遮挡时启用；
/// - 漏读左槽卡（如历史「卡 1 消失」）：右槽直接读到 `target_index + 1`，且左槽具备焦点或非黑卡面；
/// - 漏读右槽卡：左槽直接读到 `target_index - 1`，且视觉焦点明确落在右槽（避免把末卡后空位误当新卡）。
pub fn resolve_challenge_target(
    ocr: &OcrResult,
    frame: Frame<'_>,
    cards: &[WkChallengeCard],
    target_index: i64,
    focus: WkChallengeFocus,
) -> WkChallengeRecover {
    if target_index <= 0 {
        return WkChallengeRecover::Missing;
    }
    if cards.len() > 2 {
        return WkChallengeRecover::Conflict;
    }
    if cards.len() == 2
        && (cards[0].slot >= cards[1].slot || cards[1].index != cards[0].index + 1)
    {
        return WkChallengeRecover::Conflict;
    }
    if let Some(&cur) = cards.iter().find(|c| c.index == target_index) {
        return WkChallengeRecover::Direct(cur);
    }
    if is_titled_challenge_list(ocr) && focus != WkChallengeFocus::Occluded && cards.len() == 1 {
        let anchor = cards[0];
        if anchor.slot == 1
            && anchor.index == target_index + 1
            && (focus == WkChallengeFocus::Slot(0)
                || challenge_slot_has_card_surface(frame, 0))
        {
            return WkChallengeRecover::Inferred {
                card: WkChallengeCard {
                    index: target_index,
                    slot: 0,
                    locked: detect_challenge_lock(frame, 0),
                    checked: detect_challenge_check(frame, 0),
                },
                anchor_index: anchor.index,
            };
        }
        if anchor.slot == 0
            && anchor.index + 1 == target_index
            && focus == WkChallengeFocus::Slot(1)
        {
            return WkChallengeRecover::Inferred {
                card: WkChallengeCard {
                    index: target_index,
                    slot: 1,
                    locked: detect_challenge_lock(frame, 1),
                    checked: detect_challenge_check(frame, 1),
                },
                anchor_index: anchor.index,
            };
        }
    }
    if !cards.is_empty() && cards.iter().all(|c| c.index > target_index) {
        return WkChallengeRecover::WindowRightOfTarget {
            min_visible: cards[0].index,
        };
    }
    WkChallengeRecover::Missing
}

/// 卡位左下的灰色锁徽章（实机锁区 44 灰像素，白卡同位 3，阈值 25）。
pub fn detect_challenge_lock(frame: Frame<'_>, slot: usize) -> bool {
    let Some(right) = CHALLENGE_SLOT_RIGHTS.get(slot).copied() else {
        return false;
    };
    count_gray_ref_opt(frame, right - 0.055, right - 0.005, 0.760, 0.850) >= 25
}

/// 卡位右上角的绿勾（⚠勾区像素特征尚未拿到实机完成态截图校准）。
pub fn detect_challenge_check(frame: Frame<'_>, slot: usize) -> bool {
    let Some(right) = CHALLENGE_SLOT_RIGHTS.get(slot).copied() else {
        return false;
    };
    count_green_ref_opt(frame, right - 0.080, right - 0.005, 0.160, 0.280) >= 40
}

/// 卡详情页进度条是否满（右上角「完成的条件」区内的 `N/N`，`y ∈ [0.14, 0.38)` 且必须带斜杠）。
///
/// 2026-12-14 实机回归：旧实现仅过滤纯数字判各位相等且允许 `y < 0.35`，导致顶栏
/// `☰ 任务 (22)` 的红点角标 `22`（位于 `y ≈ 0.06`）被误判为 `2/2` 已通关，
/// 直接跳过未完成的卡 1 并切向带锁卡 2 失败拉黑。
pub fn challenge_progress_done(ocr: &OcrResult) -> bool {
    ocr.words.iter().any(|w| {
        let cy = w.center_y();
        w.x > 0.65 && (0.14..0.38).contains(&cy) && is_full_progress(&w.text)
    })
}

/// 严格匹配带斜杠的满进度分数：`"1/1"` / `"2/2"` / `"3/3"` 命中；
/// `"0/1"`、`"2/5"`、无斜杠的 `"22"` / `"11"`、以及日期 `"12/12"` 均不命中。
fn is_full_progress(raw: &str) -> bool {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == '／' { '/' } else { c })
        .collect();
    let Some((lhs, rhs)) = cleaned.split_once('/') else {
        return false;
    };
    if rhs.contains('/') {
        return false;
    }
    let (Ok(cur), Ok(total)) = (lhs.parse::<u32>(), rhs.parse::<u32>()) else {
        return false;
    };
    total > 0 && total <= 10 && cur == total
}

/// 卡「不见了」时的四态决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeVanish {
    /// 才消失一帧：等过渡帧。
    WaitFrame,
    /// 游标卡已通关且重扫过至少一次：确证没有更多卡。
    ConfirmTail,
    /// 重扫三次仍不可见：放弃本活动。
    Abort,
    /// 重新归位扫描一次。
    Rescan,
}

/// 2026-10-17 教训：刚对一张无勾无锁的卡按过 A，详情页会被卡号兜底误判成清单
/// 且找不到卡号 —— 旧逻辑凭 2 帧消失直接假报「全部挑战已完成」，整个活动被跳过。
pub fn decide_challenge_vanish(
    missing_frames: u32,
    cursor_done: bool,
    rescans: u32,
) -> ChallengeVanish {
    if missing_frames < 2 {
        return ChallengeVanish::WaitFrame;
    }
    if cursor_done && rescans >= 1 {
        return ChallengeVanish::ConfirmTail;
    }
    if rescans >= 3 {
        return ChallengeVanish::Abort;
    }
    ChallengeVanish::Rescan
}

/// 带前置卡实证保护的「卡消失」决策：
/// 仅当 `has_prior_card_evidence` 为真（当前仍直接读到目标之前的前置卡，非全漏读/遮挡）时，
/// 才允许返回 `ConfirmTail`；否则把识别失败导向有限重扫或安全放弃，绝不误判为全部完成。
pub fn decide_challenge_vanish_safe(
    missing_frames: u32,
    cursor_done: bool,
    rescans: u32,
    has_prior_card_evidence: bool,
) -> ChallengeVanish {
    if missing_frames < 2 {
        return ChallengeVanish::WaitFrame;
    }
    if cursor_done && rescans >= 1 && has_prior_card_evidence {
        return ChallengeVanish::ConfirmTail;
    }
    if rescans >= 3 {
        return ChallengeVanish::Abort;
    }
    ChallengeVanish::Rescan
}

// ===========================================================================
// 活动设置：三项核验 + 下拉
// ===========================================================================

/// 活动设置读到的三项（`None` = 未读出，调用方保守跳过该项）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WkActivitySettings {
    pub level: Option<String>,
    pub auto_control: Option<bool>,
    pub flexible_auto_control: Option<bool>,
}

/// 读活动设置三项。
///
/// 「弹性自动控制」含「自动控制」子串，所以先匹配弹性行；普通行要求整行等于
/// 「自动控制」，否则会把弹性行当普通行读两遍。
pub fn parse_activity_settings(ocr: &OcrResult) -> WkActivitySettings {
    let lines = ocr.lines();
    let flex_y = lines
        .iter()
        .find(|l| l.text.contains("弹性"))
        .map(|l| l.y)
        .or_else(|| label_word_y(ocr, "弹性", false));
    let auto_y = lines
        .iter()
        .find(|l| l.text.trim() == "自动控制")
        .map(|l| l.y)
        .or_else(|| label_word_y(ocr, "自动控制", true));
    let level_y = lines
        .iter()
        .find(|l| l.text.contains("赛事等级"))
        .map(|l| l.y)
        .or_else(|| label_word_y(ocr, "赛事等级", false));

    WkActivitySettings {
        level: level_y.and_then(|y| value_below(ocr, y, |t| LEVELS.contains(&t))),
        auto_control: auto_y.and_then(|y| value_below(ocr, y, |t| is_on_off(t))).map(|t| {
            t.contains('开') && !t.contains('关')
        }),
        flexible_auto_control: flex_y
            .and_then(|y| value_below(ocr, y, |t| is_on_off(t)))
            .map(|t| t.contains('开') && !t.contains('关')),
    }
}

fn is_on_off(t: &str) -> bool {
    t == "开" || t == "关" || t.contains("开启") || t.contains("关闭") || t == "ON" || t == "OFF"
}

fn label_word_y(ocr: &OcrResult, label: &str, exact: bool) -> Option<f64> {
    let key = OcrText::new(label);
    ocr.words
        .iter()
        .find(|w| {
            let t = w.norm();
            if exact {
                t.eq(label)
            } else {
                t.contains(key.norm())
            }
        })
        .map(|w| w.center_y())
}

/// 标签下方（同一列右侧）的取值词。
fn value_below(
    ocr: &OcrResult,
    label_y: f64,
    pred: impl Fn(&str) -> bool,
) -> Option<String> {
    ocr.words
        .iter()
        .filter(|w| w.x > 0.45 && w.center_y() > label_y + 0.015 && w.center_y() < label_y + 0.13)
        .find(|w| pred(&w.norm().norm().replace(' ', "")))
        .map(|w| w.norm().norm().to_string())
}

/// 右侧活动设置下拉区域（x 0.45~0.80, y 0.31~0.67）内的难度项，按 y 从上到下。
pub fn detect_dropdown_options(ocr: &OcrResult) -> Vec<String> {
    let mut hits: Vec<(String, f64)> = Vec::new();
    for diff in LEVELS {
        let key = OcrText::new(diff);
        if let Some(w) = ocr.words.iter().find(|w| {
            w.x > 0.45 && w.x < 0.80 && w.center_y() > 0.31 && w.center_y() < 0.67
                && w.norm().contains(key.norm())
        }) {
            hits.push((diff.to_string(), w.center_y()));
        }
    }
    hits.sort_by(|a, b| a.1.total_cmp(&b.1));
    hits.into_iter().map(|h| h.0).collect()
}

/// 「赛事等级」下拉是否已展开（右半屏出现 ≥3 个难度项）。
///
/// 展开时顶部仍保留「活动设置」标题，因此不能依赖主分类；必须用本探针直接判。
pub fn is_event_settings_dropdown(ocr: &OcrResult) -> bool {
    detect_dropdown_options(ocr).len() >= 3
}

/// 下拉列表当前白底高亮的聚焦行（聚焦行 luma≈250，未聚焦 luma≈75）。
///
/// 扫文字右侧空白行带 x 0.64~0.88，避开文字与最右缘蓝勾。
pub fn detect_dropdown_focused_level(frame: Frame<'_>, ocr: &OcrResult) -> Option<String> {
    let (_, w, h) = frame?;
    if w < 100 || h < 100 {
        return None;
    }
    let mut best: Option<String> = None;
    let mut best_luma = -1;
    let mut second_luma = -1;
    for diff in LEVELS {
        let key = OcrText::new(diff);
        let Some(word) = ocr.words.iter().find(|x| {
            x.x > 0.45 && x.x < 0.70 && x.center_y() > 0.32 && x.center_y() < 0.66
                && x.norm().contains(key.norm())
        }) else {
            continue;
        };
        let y0 = (word.center_y() - 0.014).clamp(0.0, 1.0);
        let y1 = (word.center_y() + 0.014).clamp(0.0, 1.0);
        let luma = median_luma_opt(frame, 0.64, 0.88, y0, y1);
        if luma > best_luma {
            second_luma = best_luma;
            best_luma = luma;
            best = Some(diff.to_string());
        } else if luma > second_luma {
            second_luma = luma;
        }
    }
    if best_luma < 170 {
        return None;
    }
    if second_luma >= 0 && best_luma - second_luma < 50 {
        return None;
    }
    best
}

/// 下拉列表当前的**蓝勾**行。
///
/// 实机 2026-11-23 下拉帧（1280×759）蓝勾在**面板右缘 x≈0.914~0.929**，而非难度词旁 ——
/// 只扫词 ±0.06 窗口会返回 null，被当成「读不出」而直接确认，改选从未生效，
/// 正是「赛事等级设置未成功」的根因。
pub fn detect_dropdown_checked_level(frame: Frame<'_>, ocr: &OcrResult) -> Option<String> {
    let (bgra, w, h) = frame?;
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let mut best: Option<String> = None;
    let mut best_blue = 0i32;
    for diff in LEVELS {
        let key = OcrText::new(diff);
        let Some(word) = ocr.words.iter().find(|x| {
            x.x > 0.45 && x.x < 0.70 && x.center_y() > 0.32 && x.center_y() < 0.66
                && x.norm().contains(key.norm())
        }) else {
            continue;
        };
        let y0 = ((word.center_y() - 0.020) * h as f64).max(0.0) as i32;
        let y1 = (((word.center_y() + 0.020) * h as f64) as i32).min(h as i32);
        let xa = (0.85 * w as f64) as i32;
        let xb = ((0.98 * w as f64) as i32).min(w as i32);
        let mut blue = 0i32;
        for y in y0..y1 {
            for x in xa..xb {
                let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
                if i + 3 >= bgra.len() {
                    continue;
                }
                let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
                if b > 120 && b > g + 40 && b > r + 40 {
                    blue += 1;
                }
            }
        }
        if blue > best_blue {
            best_blue = blue;
            best = Some(diff.to_string());
        }
    }
    if best_blue >= 20 {
        best
    } else {
        None
    }
}

/// 从 `current` 移到 `wanted` 的步数（正 = 向下，负 = 向上，0 = 已对齐）。
///
/// 优先结合基准难度序与实机行距 0.0425；两者差 ≤1 时信序号（OCR 的 y 有抖动）。
pub fn compute_dropdown_step_delta(ocr: &OcrResult, current: &str, wanted: &str) -> i32 {
    if current == wanted {
        return 0;
    }
    let cur_idx = LEVELS.iter().position(|d| *d == current);
    let want_idx = LEVELS.iter().position(|d| *d == wanted);
    let canon = match (cur_idx, want_idx) {
        (Some(a), Some(b)) => Some(b as i32 - a as i32),
        _ => None,
    };
    let find = |needle: &str| -> Option<f64> {
        let key = OcrText::new(needle);
        ocr.words
            .iter()
            .find(|x| {
                x.x > 0.45 && x.x < 0.80 && x.center_y() > 0.31 && x.center_y() < 0.67
                    && x.norm().contains(key.norm())
            })
            .map(|x| x.center_y())
    };
    if let (Some(cur_y), Some(want_y)) = (find(current), find(wanted)) {
        let y_delta = ((want_y - cur_y) / DROPDOWN_ROW_STEP_Y).round() as i32;
        if let Some(cd) = canon {
            if (cd - y_delta).abs() <= 1 {
                return cd.clamp(-6, 6);
            }
        }
        return y_delta.clamp(-6, 6);
    }
    canon.unwrap_or(0).clamp(-6, 6)
}

/// 难度页的最终确认弹窗：「是否要选择<难度名>？」
///
/// ★默认焦点在「取消」—— 直接按 A 会取消回列表（用户 2026-10-30 实机）。
pub fn is_difficulty_confirm_popup(ocr: &OcrResult) -> bool {
    ocr.joined_contains("是否要选择")
        || (any_word_at(ocr, "取消", |w| {
            w.x > 0.4 && w.x < 0.6 && w.center_y() > 0.45 && w.center_y() < 0.75
        }) && any_word_at(ocr, "进入", |w| {
            w.x > 0.4 && w.x < 0.6 && w.center_y() > 0.45 && w.center_y() < 0.62
        }))
}

/// 难度列表当前聚焦行（白底高亮带亮像素计数）。
///
/// 白底高亮行 ≈1283/1285 亮像素，未聚焦行 29~81，弹窗盖着时全 0（阈值 400）。
pub fn detect_focused_difficulty(frame: Frame<'_>, ocr: &OcrResult) -> Option<String> {
    let (bgra, w, h) = frame?;
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let mut best: Option<String> = None;
    let mut best_bright = 0i32;
    for diff in LEVELS {
        let key = OcrText::new(diff);
        let Some(word) = ocr.words.iter().find(|x| x.x < 0.25 && x.norm().contains(key.norm())) else {
            continue;
        };
        let x0 = (word.x - word.w / 2.0 - 0.28).max(0.0);
        let x1 = (word.x + word.w / 2.0 + 0.06).min(1.0);
        let mut bright = 0i32;
        let mut y = ((word.center_y() - 0.035) * h as f64) as i32;
        let y_end = ((word.center_y() + 0.035) * h as f64) as i32;
        while y < y_end {
            if y >= 0 && (y as u32) < h {
                let mut x = (x0 * w as f64) as i32;
                let x_end = (x1 * w as f64) as i32;
                while x < x_end {
                    let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
                    if i + 3 < bgra.len()
                        && (bgra[i] as u32 + bgra[i + 1] as u32 + bgra[i + 2] as u32) / 3 > 200
                    {
                        bright += 1;
                    }
                    x += 2;
                }
            }
            y += 2;
        }
        if bright > best_bright {
            best_bright = bright;
            best = Some(diff.to_string());
        }
    }
    if best_bright >= 400 {
        best
    } else {
        None
    }
}

// ===========================================================================
// 介绍页 / 选择页 / 侧边栏：焦点与步进
// ===========================================================================

/// 介绍页「进入」/「详情」的焦点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WkIntroFocus {
    Unknown,
    Enter,
    Detail,
}

/// 介绍页推进方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WkIntroAction {
    PressEnter,
    UpThenEnter,
}

fn intro_button_word(ocr: &OcrResult, kw: &str) -> Option<OcrWord> {
    let key = OcrText::new(kw);
    ocr.merged_words()
        .into_iter()
        .filter(|w| w.center_y() > 0.55 && w.x < 0.55 && w.norm().contains(key.norm()))
        .fold(None::<OcrWord>, |best, w| match best {
            Some(b) if b.h >= w.h => Some(b),
            _ => Some(w),
        })
}

/// 以词为中心取一条横带的中位亮度。
fn band_luma(frame: Frame<'_>, w: &OcrWord, pad_x: f64, pad_y: f64) -> i32 {
    let x0 = (w.x - w.w / 2.0 - pad_x).clamp(0.0, 1.0);
    let x1 = (w.x + w.w / 2.0 + pad_x).clamp(0.0, 1.0);
    let y0 = (w.center_y() - pad_y).clamp(0.0, 1.0);
    let y1 = (w.center_y() + pad_y).clamp(0.0, 1.0);
    if x1 <= x0 || y1 <= y0 {
        return 0;
    }
    median_luma_opt(frame, x0, x1, y0, y1)
}

/// 介绍页底部两枚按钮哪一枚是白底高亮（聚焦 ≈242 / 未聚焦 ≈49）。
pub fn detect_focused_intro_button(frame: Frame<'_>, ocr: &OcrResult) -> WkIntroFocus {
    let (Some(enter), Some(detail)) =
        (intro_button_word(ocr, "进入"), intro_button_word(ocr, "详情"))
    else {
        return WkIntroFocus::Unknown;
    };
    let enter_luma = band_luma(frame, &enter, 0.05, enter.h * 0.5);
    let detail_luma = band_luma(frame, &detail, 0.05, detail.h * 0.5);
    let enter_lit = enter_luma >= INTRO_FOCUSED_LUMA;
    let detail_lit = detail_luma >= INTRO_FOCUSED_LUMA;
    match (enter_lit, detail_lit) {
        (true, false) => WkIntroFocus::Enter,
        (false, true) => WkIntroFocus::Detail,
        _ => {
            if (enter_luma - detail_luma).abs() < INTRO_FOCUSED_LUMA_GAP {
                WkIntroFocus::Unknown
            } else if enter_luma > detail_luma {
                WkIntroFocus::Enter
            } else {
                WkIntroFocus::Detail
            }
        }
    }
}

/// 介绍页进入决策：光标在「详情」上要先上移，否则 A 打开的是说明面板。
pub fn decide_intro_entry(focus: WkIntroFocus, failed_enters: u32) -> WkIntroAction {
    if failed_enters >= INTRO_ENTER_TRIES_BEFORE_NUDGE {
        return WkIntroAction::UpThenEnter;
    }
    if focus == WkIntroFocus::Detail {
        return WkIntroAction::UpThenEnter;
    }
    WkIntroAction::PressEnter
}

/// 选择页（选择地区 / 选择球队）每轮的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WkPickAction {
    /// 本页还没随机过：按一次 Y（整页只按这一次）。
    PressRandom,
    /// 随机刚按完：等过渡帧。
    Wait,
    /// 随机已按过、页面没动：该页没有确认键，A 就是「下一步」。
    PressNext,
    /// 多次下一步仍不动：B 退出该子流程。
    Escape,
    /// B 也退不出去：停止挂机。
    Stop,
}

/// 选择页推进决策。用户 2026-11-08 实机规则：「随机点一次就行了，不用来回点；
/// 没有确认键，点完一次随机就可以点下一步了」。
pub fn decide_pick_step(
    random_pressed: bool,
    same_page_frames: u32,
    next_attempts: u32,
    escapes: u32,
) -> WkPickAction {
    if !random_pressed {
        return WkPickAction::PressRandom;
    }
    if same_page_frames < PICK_CONFIRM_GRACE_FRAMES {
        return WkPickAction::Wait;
    }
    if next_attempts < MAX_PICK_NEXT_ATTEMPTS {
        return WkPickAction::PressNext;
    }
    if escapes < MAX_PICK_ESCAPES {
        WkPickAction::Escape
    } else {
        WkPickAction::Stop
    }
}

/// 比赛计划编辑页左列侧边栏当前聚焦项。
///
/// `None` = 焦点不在侧边栏（还在阵容板上）或探针读不出 —— 调用方先左移归位。
pub fn detect_focused_sidebar_item(frame: Frame<'_>, ocr: &OcrResult) -> Option<String> {
    let mut best: Option<String> = None;
    let mut best_luma = 0;
    let mut second_luma = 0;
    for item in SQUAD_SIDEBAR_ITEMS {
        let key = OcrText::new(item);
        let Some(word) = ocr
            .words
            .iter()
            .filter(|w| w.x < 0.30 && w.norm().contains(key.norm()))
            .max_by(|a, b| a.h.total_cmp(&b.h))
        else {
            continue;
        };
        let pad_y = (word.h * 0.6).max(0.010);
        let luma = band_luma(frame, word, 0.015, pad_y);
        if luma > best_luma {
            second_luma = best_luma;
            best_luma = luma;
            best = Some(item.to_string());
        } else if luma > second_luma {
            second_luma = luma;
        }
    }
    if best_luma < SIDEBAR_FOCUSED_LUMA {
        return None;
    }
    if best_luma - second_luma < SIDEBAR_FOCUSED_LUMA_GAP {
        return None;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.10, 0.025)
    }

    fn big_word(text: &str, x: f64, y: f64, h: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.10, h)
    }

    fn ocr(words: Vec<OcrWord>) -> OcrResult {
        OcrResult {
            words,
            width: 1280,
            height: 720,
        }
    }

    fn texts(items: &[&str]) -> OcrResult {
        ocr(items.iter().map(|t| word(t, 0.5, 0.5)).collect())
    }

    // ---------------- 分类：顺序即优先级 ----------------

    #[test]
    fn player_card_restrict_wins_over_everything() {
        // 弹窗盖在阵容页上：两条判据都成立时必须优先判弹窗。
        let o = texts(&["球员卡限制", "OK", "自动配置球员", "重视"]);
        assert_eq!(
            classify(&o, None),
            WkScreen::PlayerCardRestrictPopup,
            "入场弹窗必须最先判"
        );
    }

    #[test]
    fn match_plan_invalid_popup_is_not_an_entry_popup() {
        // 不先判会被 popupOnTop 归成 EntryPopup 盲按 A。
        let o = texts(&["无法进行比赛", "OK", "前往比赛", "下一步"]);
        assert_eq!(classify(&o, None), WkScreen::MatchPlanInvalidPopup);
    }

    #[test]
    fn auto_config_popup_beats_the_lineup_editor() {
        // 侧边栏词必须落在 x<0.30（正文里也有同名词）。
        let o = ocr(vec![
            word("自动配置球员", 0.12, 0.60),
            word("重视能力值", 0.50, 0.45),
            word("实时更新评价", 0.50, 0.95),
        ]);
        assert_eq!(classify(&o, None), WkScreen::AutoConfigOptions);
    }

    #[test]
    fn unlock_popup_beats_the_challenge_list() {
        // 弹窗半透明盖层下清单标题仍可读 —— 先判清单会死循环。
        let o = texts(&["已解锁", "挑战清单", "OK"]);
        assert_eq!(classify(&o, None), WkScreen::ChallengeUnlockPopup);
    }

    #[test]
    fn advice_panel_beats_the_entry_popup() {
        // 面板右上「B 关闭」是蓝色按钮，会被判成 btn_confirm。
        let o = texts(&["建议列表", "下一步", "前往比赛"]);
        assert_eq!(classify(&o, None), WkScreen::AdvicePanel);
    }

    #[test]
    fn match_history_needs_the_title_near_the_top() {
        let top = ocr(vec![
            word("比赛历史", 0.5, 0.10),
            word("返回", 0.05, 0.95),
        ]);
        assert_eq!(classify(&top, None), WkScreen::MatchHistory);

        // 主页的「比赛历史」是左列面板标签（y≈0.38），不是页标题。
        let side = ocr(vec![
            word("比赛历史", 0.10, 0.38),
            word("返回", 0.05, 0.95),
        ]);
        assert_ne!(classify(&side, None), WkScreen::MatchHistory);
    }

    #[test]
    fn difficulty_page_needs_two_levels_on_the_left() {
        let mut words = vec![word("选择赛事等级", 0.5, 0.11)];
        words.push(word("新手", 0.12, 0.30));
        assert_ne!(classify(&ocr(words.clone()), None), WkScreen::EventDifficulty);
        words.push(word("业余", 0.12, 0.40));
        assert_eq!(classify(&ocr(words), None), WkScreen::EventDifficulty);
    }

    #[test]
    fn settings_title_must_be_near_the_top() {
        // 主页底栏有「X 活动设置」按钮词 y≈0.93，不限 y 会把主页误判成设置浮层。
        let o = ocr(vec![word("活动设置", 0.5, 0.93)]);
        assert_ne!(classify(&o, None), WkScreen::EventSettings);
        let o = ocr(vec![word("活动设置", 0.5, 0.07)]);
        assert_eq!(classify(&o, None), WkScreen::EventSettings);
    }

    #[test]
    fn event_home_and_team_effort_home_are_distinguishable() {
        let points = texts(&["前往比赛", "总活动积分", "胜场积分"]);
        assert_eq!(classify(&points, None), WkScreen::EventHome);

        let team = texts(&["前往比赛", "赛程", "下一场比赛"]);
        assert_eq!(classify(&team, None), WkScreen::TeamEffortHome);
    }

    #[test]
    fn completed_team_effort_home_is_still_recognised() {
        // 赛程打完的主页没有「下一场比赛」行，不收就会漏成 None → 盲按 A 反复开赛。
        let o = texts(&["前往比赛", "赛程", "活动已完成", "收件箱领取奖励"]);
        assert_eq!(classify(&o, None), WkScreen::TeamEffortHome);
    }

    #[test]
    fn events_list_tabs_must_be_near_the_top() {
        let top = ocr(vec![word("对阵AI", 0.37, 0.057)]);
        assert_eq!(classify(&top, None), WkScreen::EventsList);
        // 介绍页正文写着「这是一个对阵AI活动…」，那行在 y≈0.26。
        let body = ocr(vec![word("对阵AI", 0.5, 0.26)]);
        assert_ne!(classify(&body, None), WkScreen::EventsList);
    }

    #[test]
    fn intro_only_needs_enter_and_detail() {
        let o = texts(&["进入", "详情"]);
        assert_eq!(classify(&o, None), WkScreen::EventIntro);
        // ★不用「巡回活动」—— 列表卡上也印着该词。
        let list = texts(&["巡回活动", "进入"]);
        assert_ne!(classify(&list, None), WkScreen::EventIntro);
    }

    #[test]
    fn nothing_recognised_is_none() {
        assert_eq!(classify(&OcrResult::empty(), None), WkScreen::None);
    }

    // ---------------- 活动设置 ----------------

    #[test]
    fn settings_three_items_are_read_from_the_right_column() {
        // 值必须在标签「下方」且与标签不同行（同行会被 lines() 并成一行，读不出来——
        // 正式版同样如此，那时按「未读出项」保守跳过）。
        let o = ocr(vec![
            word("活动设置", 0.07, 0.067),
            word("赛事等级", 0.30, 0.200),
            word("传奇", 0.60, 0.250),
            word("自动控制", 0.30, 0.330),
            word("关", 0.60, 0.380),
            word("弹性自动控制", 0.30, 0.460),
            word("开", 0.60, 0.510),
        ]);
        let s = parse_activity_settings(&o);
        assert_eq!(s.level.as_deref(), Some("传奇"));
        assert_eq!(s.auto_control, Some(false));
        assert_eq!(s.flexible_auto_control, Some(true));
    }

    #[test]
    fn flexible_row_is_not_read_as_the_plain_row() {
        // 「弹性自动控制」含「自动控制」子串；按子串匹配会把两行读成一行。
        let o = ocr(vec![
            word("弹性自动控制", 0.30, 0.400),
            word("开", 0.60, 0.450),
            word("自动控制", 0.30, 0.520),
            word("关", 0.60, 0.570),
        ]);
        let s = parse_activity_settings(&o);
        assert_eq!(s.flexible_auto_control, Some(true));
        assert_eq!(s.auto_control, Some(false));
    }

    #[test]
    fn unreadable_settings_stay_none() {
        let s = parse_activity_settings(&texts(&["活动设置"]));
        assert_eq!(s.level, None);
        assert_eq!(s.auto_control, None);
        assert_eq!(s.flexible_auto_control, None);
    }

    #[test]
    fn dropdown_is_open_when_three_levels_show_up() {
        let o = ocr(vec![
            word("新手", 0.56, 0.40),
            word("业余", 0.56, 0.44),
            word("标准", 0.56, 0.48),
        ]);
        assert!(is_event_settings_dropdown(&o));
        assert_eq!(
            detect_dropdown_options(&o),
            vec!["新手".to_string(), "业余".to_string(), "标准".to_string()]
        );
        let two = ocr(vec![word("新手", 0.56, 0.40), word("业余", 0.56, 0.44)]);
        assert!(!is_event_settings_dropdown(&two));
    }

    #[test]
    fn dropdown_delta_prefers_the_canonical_order() {
        let o = ocr(vec![
            word("标准", 0.56, 0.440),
            word("传奇", 0.56, 0.610),
        ]);
        // 标准(2) → 传奇(6)：序号差 4，y 差 (0.610-0.440)/0.0425 ≈ 4。
        assert_eq!(compute_dropdown_step_delta(&o, "标准", "传奇"), 4);
        assert_eq!(compute_dropdown_step_delta(&o, "传奇", "标准"), -4);
        assert_eq!(compute_dropdown_step_delta(&o, "标准", "标准"), 0);
    }

    #[test]
    fn difficulty_confirm_popup_needs_enter_above_cancel() {
        let o = ocr(vec![
            word("进入", 0.50, 0.55),
            word("取消", 0.50, 0.65),
        ]);
        assert!(is_difficulty_confirm_popup(&o));
        assert!(is_difficulty_confirm_popup(&texts(&["是否要选择"])));
    }

    // ---------------- 挑战清单 ----------------

    #[test]
    fn card_numbers_need_both_columns_and_a_back_button() {
        let both = ocr(vec![
            big_word("01", 0.20, 0.25, 0.10),
            big_word("02", 0.55, 0.25, 0.10),
            word("返回", 0.05, 0.95),
        ]);
        assert!(has_challenge_list_card_numbers(&both));

        let one = ocr(vec![
            big_word("01", 0.20, 0.25, 0.10),
            word("返回", 0.05, 0.95),
        ]);
        assert!(!has_challenge_list_card_numbers(&one));
    }

    #[test]
    fn card_numbers_reject_short_or_out_of_band_words() {
        let small = ocr(vec![
            big_word("01", 0.20, 0.25, 0.02),
            big_word("02", 0.55, 0.25, 0.02),
            word("返回", 0.05, 0.95),
        ]);
        assert!(!has_challenge_list_card_numbers(&small), "字高太小是噪声");

        let low = ocr(vec![
            big_word("01", 0.20, 0.70, 0.10),
            big_word("02", 0.55, 0.70, 0.10),
            word("返回", 0.05, 0.95),
        ]);
        assert!(!has_challenge_list_card_numbers(&low), "y 超带不算卡号");
    }

    #[test]
    fn challenge_title_in_body_and_dates_are_not_a_list() {
        let o = ocr(vec![word("点击查看挑战清单", 0.50, 0.56),
            big_word("2026", 0.20, 0.25, 0.10), big_word("OVR 99", 0.50, 0.25, 0.10),
            word("返回", 0.05, 0.95)]);
        assert!(!is_challenge_list(&o));
    }

    #[test]
    fn titled_challenges_accept_short_card_numbers_without_reward_noise() {
        for label in ["1", "01", "０１", "OI", "0l", "#01", "01."] {
            let o = ocr(vec![
                word("挑战清单", 0.2, 0.09), word("返回", 0.1, 0.92),
                big_word(label, 0.2, 0.25, 0.065), big_word("02", 0.5, 0.25, 0.065),
                big_word("1/1", 0.5, 0.32, 0.09), big_word("5000 GP", 0.2, 0.32, 0.09),
            ]);
            let cards = scan_challenge_cards(&o, None);
            assert_eq!(cards.iter().map(|c| (c.index, c.slot)).collect::<Vec<_>>(),
                vec![(1, 0), (2, 1)], "{label}");
            assert!(!has_challenge_list_card_numbers(&o));
        }
    }

    #[test]
    fn scan_sorts_cards_and_assigns_slots() {
        let o = ocr(vec![
            big_word("03", 0.55, 0.25, 0.10),
            big_word("02", 0.20, 0.25, 0.10),
            word("返回", 0.05, 0.95),
        ]);
        let cards = scan_challenge_cards(&o, None);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].index, 2);
        assert_eq!(cards[0].slot, 0);
        assert_eq!(cards[1].index, 3);
        assert_eq!(cards[1].slot, 1);
        assert!(!cards[0].locked, "没有像素帧时不能说是锁定");
        assert!(!cards[0].checked);
    }

    #[test]
    fn progress_done_requires_all_digits_equal() {
        let mut w = word("1/1", 0.72, 0.20);
        w.h = 0.03;
        let done = ocr(vec![w]);
        assert!(challenge_progress_done(&done));

        let mut w = word("0/1", 0.72, 0.20);
        w.h = 0.03;
        assert!(!challenge_progress_done(&ocr(vec![w])));

        let mut w = word("2/5", 0.72, 0.20);
        w.h = 0.03;
        assert!(!challenge_progress_done(&ocr(vec![w])));

        // 2026-12-14 实机回归：顶栏「任务」红点角标 22 / 11 绝不能被误判成已通关
        let mut badge = word("22", 0.96, 0.06);
        badge.h = 0.03;
        let mut prog = word("0/1", 0.72, 0.20);
        prog.h = 0.03;
        assert!(!challenge_progress_done(&ocr(vec![badge, prog])));

        // 即使无斜杠的叠字或前置脏数字（如 12/2）出现在内容区也不得误判
        let mut plain = word("22", 0.72, 0.20);
        plain.h = 0.03;
        assert!(!challenge_progress_done(&ocr(vec![plain])));
        let mut noisy = word("12/2", 0.72, 0.20);
        noisy.h = 0.03;
        assert!(!challenge_progress_done(&ocr(vec![noisy])));

        // 存在「离获得主要奖励」时 is_main_reward_done 必须返回 false
        let pending = ocr(vec![word("离获得主要奖励还差970点积分", 0.75, 0.60)]);
        assert!(!is_main_reward_done(&pending, None));
    }

    #[test]
    fn vanish_never_reports_all_done_from_two_missing_frames() {
        assert_eq!(decide_challenge_vanish(1, false, 0), ChallengeVanish::WaitFrame);
        assert_eq!(decide_challenge_vanish(2, false, 0), ChallengeVanish::Rescan);
        assert_eq!(decide_challenge_vanish(2, true, 0), ChallengeVanish::Rescan);
        assert_eq!(decide_challenge_vanish(2, true, 1), ChallengeVanish::ConfirmTail);
        assert_eq!(decide_challenge_vanish(2, false, 3), ChallengeVanish::Abort);
    }

    fn paint_rect(
        buf: &mut [u8],
        w: u32,
        h: u32,
        x0: f64,
        x1: f64,
        y0: f64,
        y1: f64,
        bgr: (u8, u8, u8),
    ) {
        let xa = (x0 * w as f64) as u32;
        let xb = ((x1 * w as f64) as u32).min(w);
        let ya = (y0 * h as f64) as u32;
        let yb = ((y1 * h as f64) as u32).min(h);
        for y in ya..yb {
            for x in xa..xb {
                let i = ((y * w + x) * 4) as usize;
                buf[i] = bgr.0;
                buf[i + 1] = bgr.1;
                buf[i + 2] = bgr.2;
                buf[i + 3] = 255;
            }
        }
    }

    fn paint_slot_border(buf: &mut [u8], w: u32, h: u32, slot: usize, bgr: (u8, u8, u8)) {
        let (left, right) = challenge_slot_bounds(slot).unwrap();
        let xa = (left * w as f64) as u32;
        let xb = ((right * w as f64) as u32).min(w);
        let ya = (0.16 * h as f64) as u32;
        let yb = ((0.85 * h as f64) as u32).min(h);
        let rx = ((w as f64 * 0.01) as u32).max(3);
        let ry = ((h as f64 * 0.01) as u32).max(3);
        for y in ya..yb {
            for x in xa..xb {
                if y < ya + ry || y >= yb - ry || x < xa + rx || x >= xb - rx {
                    let i = ((y * w + x) * 4) as usize;
                    buf[i] = bgr.0;
                    buf[i + 1] = bgr.1;
                    buf[i + 2] = bgr.2;
                    buf[i + 3] = 255;
                }
            }
        }
    }

    #[test]
    fn challenge_focus_detects_white_card_border_and_rejects_ambiguous() {
        assert_eq!(detect_challenge_slot_focus(None), WkChallengeFocus::Unavailable);
        let (w, h) = (640u32, 360u32);
        let (l0, r0) = challenge_slot_bounds(0).unwrap();
        let (l1, r1) = challenge_slot_bounds(1).unwrap();

        // 1) 左槽白卡聚焦、右槽暗卡。
        let mut buf = vec![20u8; (w * h * 4) as usize];
        paint_rect(&mut buf, w, h, l0, r0, 0.16, 0.85, (240, 240, 240));
        paint_rect(&mut buf, w, h, l1, r1, 0.16, 0.85, (60, 60, 60));
        assert_eq!(
            detect_challenge_slot_focus(Some((&buf, w, h))),
            WkChallengeFocus::Slot(0)
        );

        // 2) 暗卡面 + 右槽白框聚焦。
        let mut border_only = vec![20u8; (w * h * 4) as usize];
        paint_rect(&mut border_only, w, h, l0, r0, 0.16, 0.85, (60, 60, 60));
        paint_rect(&mut border_only, w, h, l1, r1, 0.16, 0.85, (60, 60, 60));
        paint_slot_border(&mut border_only, w, h, 1, (245, 245, 245));
        assert_eq!(
            detect_challenge_slot_focus(Some((&border_only, w, h))),
            WkChallengeFocus::Slot(1)
        );

        // 3) 双槽同亮或全暗都必须判 Ambiguous。
        let mut both_bright = vec![20u8; (w * h * 4) as usize];
        paint_rect(&mut both_bright, w, h, l0, r0, 0.16, 0.85, (240, 240, 240));
        paint_rect(&mut both_bright, w, h, l1, r1, 0.16, 0.85, (235, 235, 235));
        assert_eq!(
            detect_challenge_slot_focus_detail(Some((&both_bright, w, h))),
            (WkChallengeFocus::Ambiguous, true)
        );
        let dark = vec![10u8; (w * h * 4) as usize];
        assert_eq!(
            detect_challenge_slot_focus(Some((&dark, w, h))),
            WkChallengeFocus::Ambiguous
        );

        // 4) 亮度指向槽 0、白框指向槽 1 的信号冲突必须判 Ambiguous。
        let mut conflict = vec![20u8; (w * h * 4) as usize];
        paint_rect(&mut conflict, w, h, l0 + 0.03, r0 - 0.03, 0.30, 0.74, (235, 235, 235));
        paint_rect(&mut conflict, w, h, l1, r1, 0.16, 0.85, (60, 60, 60));
        paint_slot_border(&mut conflict, w, h, 1, (245, 245, 245));
        assert_eq!(
            detect_challenge_slot_focus_detail(Some((&conflict, w, h))),
            (WkChallengeFocus::Ambiguous, true)
        );
    }

    #[test]
    fn resolve_challenge_target_recovers_missing_card1_and_detects_window_shift_and_conflict() {
        let (w, h) = (640u32, 360u32);
        let (l0, r0) = challenge_slot_bounds(0).unwrap();
        let (l1, r1) = challenge_slot_bounds(1).unwrap();
        let mut buf = vec![15u8; (w * h * 4) as usize];
        paint_rect(&mut buf, w, h, l0, r0, 0.16, 0.85, (235, 235, 235));
        paint_rect(&mut buf, w, h, l1, r1, 0.16, 0.85, (65, 65, 65));
        let frame = Some((buf.as_slice(), w, h));

        // 历史卡 1 漏读：标题 + 返回 + 仅右槽读出 02，左槽有白卡焦点 → 有限推断卡 1（不写回 scan_challenge_cards）。
        let missed1 = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big_word("02", 0.50, 0.25, 0.065),
        ]);
        let raw = scan_challenge_cards(&missed1, frame);
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].index, 2);
        assert_eq!(
            resolve_challenge_target(&missed1, frame, &raw, 1, WkChallengeFocus::Slot(0)),
            WkChallengeRecover::Inferred {
                card: WkChallengeCard {
                    index: 1,
                    slot: 0,
                    locked: false,
                    checked: false,
                },
                anchor_index: 2,
            }
        );

        // 左槽读出 01、右槽漏读：仅当焦点明确在右槽时才推断卡 2；焦点在左槽或不明时绝不凭空造卡 2。
        let missed2 = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big_word("01", 0.20, 0.25, 0.065),
        ]);
        let raw1 = scan_challenge_cards(&missed2, frame);
        assert_eq!(
            resolve_challenge_target(&missed2, frame, &raw1, 2, WkChallengeFocus::Slot(1)),
            WkChallengeRecover::Inferred {
                card: WkChallengeCard {
                    index: 2,
                    slot: 1,
                    locked: false,
                    checked: false,
                },
                anchor_index: 1,
            }
        );
        assert_eq!(
            resolve_challenge_target(&missed2, frame, &raw1, 2, WkChallengeFocus::Slot(0)),
            WkChallengeRecover::Missing
        );
        assert_eq!(
            resolve_challenge_target(&missed2, frame, &raw1, 2, WkChallengeFocus::Ambiguous),
            WkChallengeRecover::Missing
        );

        // 窗口右偏：想打卡 1，直接读到 [2, 3]。
        let shifted = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big_word("02", 0.20, 0.25, 0.065),
            big_word("03", 0.50, 0.25, 0.065),
        ]);
        let raw_shift = scan_challenge_cards(&shifted, frame);
        assert_eq!(
            resolve_challenge_target(&shifted, frame, &raw_shift, 1, WkChallengeFocus::Slot(0)),
            WkChallengeRecover::WindowRightOfTarget { min_visible: 2 }
        );

        // 卡号冲突：左槽 01、右槽 03（跳号）必须报 Conflict。
        let conflict = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big_word("01", 0.20, 0.25, 0.065),
            big_word("03", 0.50, 0.25, 0.065),
        ]);
        let raw_conf = scan_challenge_cards(&conflict, frame);
        assert_eq!(
            resolve_challenge_target(&conflict, frame, &raw_conf, 1, WkChallengeFocus::Slot(0)),
            WkChallengeRecover::Conflict
        );
    }

    #[test]
    fn vanish_safe_never_confirms_tail_without_prior_card_evidence() {
        assert_eq!(
            decide_challenge_vanish_safe(2, true, 1, false),
            ChallengeVanish::Rescan,
            "全漏读或无前置卡证据时绝不能误判全部完成"
        );
        assert_eq!(
            decide_challenge_vanish_safe(2, true, 3, false),
            ChallengeVanish::Abort,
            "持续识别失败应安全放弃而非完成"
        );
        assert_eq!(
            decide_challenge_vanish_safe(2, true, 1, true),
            ChallengeVanish::ConfirmTail,
            "仅在保留前置卡实证且重扫确证后才确认末尾完成"
        );
    }

    #[test]
    fn challenge_overlay_close_and_retry_buttons_classify_as_entry_popup() {
        for btn in ["关闭", "重试"] {
            let o = ocr(vec![
                word("挑战清单", 0.2, 0.09),
                word("返回", 0.1, 0.92),
                word(btn, 0.5, 0.62),
            ]);
            assert_eq!(classify(&o, None), WkScreen::EntryPopup, "{btn}");
        }
    }

    // ---------------- 选择页 / 介绍页 ----------------

    #[test]
    fn pick_presses_random_exactly_once() {
        assert_eq!(
            decide_pick_step(false, 0, 0, 0),
            WkPickAction::PressRandom
        );
        assert_eq!(decide_pick_step(true, 0, 0, 0), WkPickAction::Wait);
        assert_eq!(decide_pick_step(true, 2, 0, 0), WkPickAction::PressNext);
        assert_eq!(decide_pick_step(true, 2, 3, 0), WkPickAction::Escape);
        assert_eq!(decide_pick_step(true, 2, 3, 3), WkPickAction::Stop);
    }

    #[test]
    fn region_and_team_pages_need_the_random_chip() {
        let with_chip = ocr(vec![word("选择地区", 0.6, 0.5), word("随机", 0.5, 0.94)]);
        assert!(is_region_select_page(&with_chip));
        let no_chip = ocr(vec![word("选择球队", 0.6, 0.5)]);
        assert!(!is_team_select_page(&no_chip));
    }

    #[test]
    fn intro_entry_nudges_up_after_four_failed_enters() {
        assert_eq!(
            decide_intro_entry(WkIntroFocus::Unknown, 0),
            WkIntroAction::PressEnter
        );
        assert_eq!(
            decide_intro_entry(WkIntroFocus::Detail, 0),
            WkIntroAction::UpThenEnter
        );
        assert_eq!(
            decide_intro_entry(WkIntroFocus::Unknown, 4),
            WkIntroAction::UpThenEnter
        );
    }

    #[test]
    fn intro_detail_panel_has_no_enter_button() {
        let mut words: Vec<OcrWord> = (0..8).map(|i| word("正文", 0.5, 0.3 + i as f64 * 0.05)).collect();
        words.push(word("关闭", 0.9, 0.08));
        assert!(is_intro_detail_panel(&ocr(words.clone())));

        words.push(word("进入", 0.5, 0.8));
        assert!(!is_intro_detail_panel(&ocr(words)), "有「进入」就不是说明面板");
    }

    #[test]
    fn focused_sidebar_needs_a_clear_winner() {
        let mut words: Vec<OcrWord> = SQUAD_SIDEBAR_ITEMS
            .iter()
            .enumerate()
            .map(|(i, t)| word(t, 0.12, 0.30 + i as f64 * 0.08))
            .collect();
        words.push(word("实时更新评价", 0.5, 0.95));
        let o = ocr(words);

        // 一条白底横带只覆盖第三项。
        let (w, h) = (1280u32, 720u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let y0 = ((0.30 + 2.0 * 0.08 - 0.02) * h as f64) as u32;
        let y1 = ((0.30 + 2.0 * 0.08 + 0.02) * h as f64) as u32;
        for y in y0..y1 {
            for x in 0..(0.20 * w as f64) as u32 {
                let i = ((y * w + x) * 4) as usize;
                bgra[i] = 255;
                bgra[i + 1] = 255;
                bgra[i + 2] = 255;
            }
        }
        assert_eq!(
            detect_focused_sidebar_item(Some((&bgra, w, h)), &o).as_deref(),
            Some("后备球员")
        );
        assert_eq!(detect_focused_sidebar_item(None, &o), None, "没有帧就判不出");
    }

    #[test]
    fn main_reward_done_reads_the_right_column_text() {
        assert!(is_main_reward_done(&texts(&["获得的主要奖励"]), None));
        assert!(!is_main_reward_done(&texts(&["离获得主要奖励"]), None));
        assert!(main_reward_pending(&texts(&["离获得主要奖励"])));
    }

    #[test]
    fn plan_badge_needs_both_the_button_word_and_red_pixels() {
        let o = ocr(vec![word("比赛计划", 0.75, 0.93)]);
        assert!(!detect_plan_badge(None, &o), "没有帧时不能瞎报红点");

        let (w, h) = (1280u32, 720u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        // 徽章区 x 0.700~0.800 / y 0.865~0.965 填红（压暗后的 (21,26,112)）。
        for y in ((0.87 * h as f64) as u32)..((0.96 * h as f64) as u32) {
            for x in ((0.71 * w as f64) as u32)..((0.79 * w as f64) as u32) {
                let i = ((y * w + x) * 4) as usize;
                bgra[i] = 21;
                bgra[i + 1] = 26;
                bgra[i + 2] = 112;
            }
        }
        assert!(detect_plan_badge(Some((&bgra, w, h)), &o));
    }

    #[test]
    fn find_button_uses_whole_word_match_for_ascii() {
        let o = ocr(vec![word("Opoku", 0.5, 0.5), word("OK", 0.5, 0.6)]);
        let hit = find_button(&o, "OK").expect("应命中整词 OK");
        assert_eq!(hit.text, "OK");
    }

    #[test]
    fn find_button_matches_chinese_by_containment() {
        let o = ocr(vec![word("下一步。", 0.5, 0.5)]);
        assert!(find_button(&o, "下一步").is_some());
    }
}
