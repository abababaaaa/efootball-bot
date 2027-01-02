//! 国服「下一步 / 确认 / 确定」推进键序（共享层）。对应正式版
//! `Core/Bot/Match/CnAdvance.cs`（415 行）。
//!
//! # 为什么必须下沉成共享能力
//!
//! 正式版注释原话：「国服天梯巅峰赛 / 国服周活动 / 我的联赛（国服）三个模块都会
//! 撞上同一批页面（段位积分页、赛后小结、比赛起始页、各种结算页），此前每个模块
//! 各写一套『先 A 再 RT 再鼠标』的阶梯，键序还不一样；现在只在这里写一份，
//! 模块只传『同一页第几轮』。」
//!
//! # 用户 2026-11-21 定稿、2026-11-25 客户改版后的键序
//!
//! 1. 第 1 轮按页面自己印出来的提示键 **RT**（国服底栏几乎都写「RT 下一步」）；
//! 2. RT 按了画面不动（该页 RT 无绑定）→ 第 2 轮按 **A**；
//! 3. A 也不动 → 第 3 轮起**后台鼠标**点按钮（国服客户端里的「网页层」页面只吃
//!    鼠标：实机 2026-11-07 段位积分页 A×5 + B×6 画面纹丝不动）。
//!
//! **仅限国服**：国际服前端不吃 `PostMessage`，所以国际服模块仍走 A 为主。
//!
//! # 正式版在这条链上踩过的两个坑（必须保留，不许简化掉）
//!
//! * **合并行中心不可信**：国服「奖励已发放至收件箱」弹窗上，弹窗自己的「确定」
//!   与右侧页面的「奖励累计领取2/10次」被 OCR 合成一条 `确定奖励累计领取210次`，
//!   中心 x=0.716 已经落在蓝色按钮（x 0.33~0.68）右边外面。旧实现「同高取最靠右」
//!   选中这条合并行，后台鼠标每轮都点在按钮右侧空白面板上，**弹窗 961 轮没关掉
//!   （挂机白跑 56 分钟）**。所以必须分两档：整词/短行优先，合并长行只当最后手段。
//! * **白卡页每轮点在翻页指示上**：赛后「球员评价」页那块箭头大卡，落点没有专门
//!   一档时每轮都点在右下角「RS ● ● ●」翻页指示上，**150+ 轮原地不动**
//!   （2026-11-25 23:52 实机日志「全场结束→下一步：第150轮·鼠标」）。

use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;
use bot_vision::OcrResult;

use crate::{steplog, ModuleContext, StepOutcome};

/// 一次推进的手段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// 按底栏所印的 RT（右扳机）。
    Rt,
    /// 按 A（手柄确认键）。
    Confirm,
    /// 后台鼠标点击推进按钮。
    Mouse,
}

/// 第几轮起按 A（用户 2026-11-25 实机定稿：RT 不动就补 A）。
pub const CONFIRM_AT_ATTEMPT: u32 = 2;
/// 第几轮起改鼠标兜底：① RT ② A ③ 起鼠标。
pub const MOUSE_FROM_ATTEMPT: u32 = 3;
/// OCR 与检测都定位不到按钮时的国服通用右下落点（1280×720 与 1920×1080 都落在按钮内）。
pub const DEFAULT_X: f64 = 0.870;
pub const DEFAULT_Y: f64 = 0.920;

/// 国服推进按钮的通用词表（结算页/弹窗共用的固定 UI 词；段位名/积分等可变内容不作锚点）。
pub const ADVANCE_WORDS: [&str; 5] = ["下一步", "确认", "確定", "确定", "OK"];

/// 国服「进入」类按钮词（活动列表/介绍页/卡面/阵容菜单/弹窗）。
pub const ENTER_WORDS: [&str; 16] = [
    "进入", "加入", "参加", "对阵电脑", "前往比赛", "比赛活动", "球队阵容", "活动加成",
    "单场比赛", "开始", "保存", "购买", "签下", "确定", "确认", "下一步",
];

/// 赛外键序（用户 2026-11-25 定稿，实测「全场结束 / 球员评价」页 RT 不动、鼠标被 UIPI 拦）：
/// **① 1 轮 RT → ② 2 轮 A → ③ ≥3 轮后台鼠标点按钮**。
pub fn step_of(attempt: u32) -> Step {
    match attempt {
        0 | 1 => Step::Rt,
        CONFIRM_AT_ATTEMPT => Step::Confirm,
        _ => Step::Mouse,
    }
}

/// 第几轮起允许升级为「前台真实点击」（`SendInput` 真鼠标）。
///
/// 后台 `PostMessage` 被游戏吞掉时（网页层某些页只处理真实输入）这是最后一档 ——
/// 只在已经卡住 ≥18 秒之后才用，且会短暂抢一次前台再还回去，正常页面上永远走不到。
pub const FOREGROUND_CLICK_FROM_ATTEMPT: u32 = 8;
/// 升级到前台真实点击之后，每隔这么多轮做一次（其余轮仍走后台，不每次都抢前台）。
pub const FOREGROUND_CLICK_EVERY: u32 = 6;

/// 这一轮该走后台 `PostMessage` 还是前台真实点击。
///
/// 鼠标操作一律走后台消息（不抢前台窗口与物理鼠标），始终返回 `false`。
pub fn use_foreground_click(_attempt: u32) -> bool {
    false
}

/// 网页层页面：第几轮按页面上印的键盘键（正式版是第 6 轮，留出 RT/A/鼠标三轮试错）。
pub const WEB_LAYER_KEY_ATTEMPT: u32 = 6;
/// 网页层页面：到第几轮还没推进就按 B 退出，交回共享流程。
///
/// 正式版原文（`PeakLadderScenario.cs:499-523`）：「RT/A/鼠标/提示键全部无效
/// （{attempt} 轮），按 B 退出交回共享流程」。不给死循环兜底的话，这类页面会
/// 一直吃满 `page_timeout_s` 把整个会话判死。
pub const WEB_LAYER_GIVE_UP_ATTEMPT: u32 = 8;

/// 段位积分页右下角「下一步」的兜底落点（正式版
/// `PeakLadderBrain.RankNextFallbackX/Y = 0.870 / 0.920`）。
///
/// 2026-11-07 实测：蓝条横跨 x 0.78~0.96，按钮文字「下一步」在 x≈0.91 / y≈0.925，
/// 因此 0.870 落在蓝条左侧（仍在按钮内），比文字中心更不容易点出边界。
pub const RANK_NEXT_FALLBACK: (f64, f64) = (0.870, 0.920);

/// 键盘「C」的虚拟键码（段位积分页右下按钮上印的就是这个字母）。
pub const VK_C: i32 = 0x43;

/// 单键「确定」弹窗上第 3 轮起轮转的落点档位。
///
/// 用户 2026-11-25 实机：这类弹窗 RT / A 都没有绑定，只有后台鼠标点得动；但落点
/// 必须一次比一次更「贴身」，否则像旧版那样固定一个坐标连点，坐标一旦偏出按钮
/// 就永远不生效（961 轮 = 56 分钟）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupVariant {
    /// 按 OCR 定位到的按钮（最准的一档，优先上）。
    OcrHit,
    /// 弹窗底部按钮行（按弹窗版本标定的 y）。
    ButtonRow,
    /// 另一版弹窗的按钮行（两个结果弹窗的按钮 y 差 0.08，互为保险）。
    AltButtonRow,
    /// 再按一次 RT（手柄通道偶发被吞，隔几轮重发一次）。
    RetryRt,
    /// 按 B 试关弹窗。
    Back,
}

/// 一轮轮转覆盖的档位数。
///
/// 正式版是 6 档，多出来的一档是「同一落点双击」（个别网页层弹窗第一下只当取焦点）。
/// 这里并成 5 档：**引擎对同一坐标有 `retap_after_ms` 去重**（同坐标连发第二次会被
/// 直接丢掉，这是为了防「连点主界面卡片进二级菜单」而刻意加的），双击在这条链路里
/// 表达不出来 —— 与其让它变成一次被吞掉的空点，不如把那一轮让给 `RetryRt`。
pub const POPUP_VARIANT_COUNT: u32 = 5;

/// 弹窗第 `attempt` 轮该用哪一档：前两轮留给 ① RT ② A（见 [`step_of`]），
/// 第 3 轮起按 [`POPUP_VARIANT_COUNT`] 档循环，每轮都换一个手段。
pub fn popup_variant_of(attempt: u32) -> PopupVariant {
    let i = attempt.saturating_sub(MOUSE_FROM_ATTEMPT) % POPUP_VARIANT_COUNT;
    match i {
        0 => PopupVariant::OcrHit,
        1 => PopupVariant::ButtonRow,
        2 => PopupVariant::AltButtonRow,
        3 => PopupVariant::RetryRt,
        _ => PopupVariant::Back,
    }
}

/// 一次鼠标落点：归一化坐标 + 人话说明（直接进日志，现场一眼看出点的是哪一档）。
#[derive(Debug, Clone, PartialEq)]
pub struct ClickPoint {
    pub x: f64,
    pub y: f64,
    pub where_: &'static str,
}

impl ClickPoint {
    pub fn new(x: f64, y: f64, where_: &'static str) -> Self {
        Self { x, y, where_ }
    }
}

/// 危险/非推进词：按钮词或合并行一旦包含任意一项，一律跳过，绝不点击
/// （实机 2027-01-02 13:30:39：全场统计底栏合并行含 `[Y 精彩回放]`，中心点进回放卡死 15 分钟）。
const DANGER_WORDS: [&str; 8] = [
    "精彩回放",
    "比赛回放",
    "比賽回放",
    "重新开始",
    "放弃",
    "放棄",
    "取消",
    "返回",
];

/// 第二档合并行（及单词按钮）允许的最大归一化宽度：
/// 超过 0.45 说明是屏幕左右两枚不同按钮被同行合并，其中点会砸在中间按钮（如 `[Y 精彩回放]`）上。
const MAX_MERGED_ROW_WIDTH: f64 = 0.45;

fn has_danger_word(norm: &bot_vision::OcrText) -> bool {
    DANGER_WORDS.iter().any(|w| norm.contains(w))
}

/// 纯 ASCII 字母数字且长度 ≤ 3 的短关键词（如 `"OK"`）必须按独立词边界匹配，
/// 避免在 `"BANGKOK UNITED"` / `"BROOKLYN"` / `"LOOK"` 等英文词里子串误命中。
fn is_short_ascii_keyword(key: &str) -> bool {
    let k = key.trim();
    !k.is_empty() && k.len() <= 3 && k.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// 在原始文本里按 ASCII 字母数字边界匹配短 ASCII 关键词（全角先转半角，保留空格/标点/中文作边界）。
fn contains_ascii_whole_word(raw: &str, key: &str) -> bool {
    let target = key.trim();
    if target.is_empty() {
        return false;
    }
    let ok_alias = target.eq_ignore_ascii_case("OK");
    let mut token = String::new();
    let check = |tok: &mut String| -> bool {
        if tok.is_empty() {
            return false;
        }
        let hit = tok.eq_ignore_ascii_case(target)
            || (ok_alias && tok.eq_ignore_ascii_case("0K"));
        tok.clear();
        hit
    };
    for ch in raw.chars() {
        let ch = match ch {
            '！'..='～' => char::from_u32(ch as u32 - 0xfee0).unwrap_or(ch),
            _ => ch,
        };
        if ch.is_ascii_alphanumeric() {
            token.push(ch);
        } else if check(&mut token) {
            return true;
        }
    }
    check(&mut token)
}

fn matches_keyword(raw: &str, norm: &bot_vision::OcrText, key: &str) -> bool {
    if key.trim().is_empty() {
        return false;
    }
    if is_short_ascii_keyword(key) {
        contains_ascii_whole_word(raw, key)
    } else {
        norm.contains(key)
    }
}

/// 剥离归一化按钮文本前导的按键图标提示（如 `rt`/`a`/`b`/`x`/`y`/`c`），仅当余下部分仍含关键词时生效。
fn strip_button_prefix<'a>(norm_str: &'a str, key_norm: &str) -> &'a str {
    const PREFIXES: [&str; 13] = [
        "rt", "lt", "rb", "lb", "r1", "r2", "l1", "l2", "a", "b", "x", "y", "c",
    ];
    for p in PREFIXES {
        if let Some(rest) = norm_str.strip_prefix(p) {
            if rest.contains(key_norm) {
                return rest;
            }
        }
    }
    norm_str
}

/// 判断第一档单词是否属于紧凑按钮文本：允许带按键图标前缀或箭头后缀（归一化后符号已清除），
/// 剥离前导按键提示后长度 ≤ `key + 2`，或整体归一化长度 ≤ `key + 4`。
fn is_compact_button_word(norm: &bot_vision::OcrText, key: &str) -> bool {
    let key_norm = bot_vision::OcrText::new(key);
    let key_len = key_norm.norm().chars().count();
    let norm_str = norm.norm();
    let norm_len = norm_str.chars().count();
    let stripped_len = strip_button_prefix(norm_str, key_norm.norm()).chars().count();
    stripped_len <= key_len + 2 || norm_len <= key_len + 4
}

/// 判断 OCR 帧中是否存在任意给定推进词（短 ASCII 词如 `"OK"` 走整词边界，不误中队名/人名子串）。
pub fn ocr_contains_any(ocr: &OcrResult, words: &[&str]) -> bool {
    ocr.words.iter().any(|w| {
        let norm = w.norm();
        words.iter().any(|k| matches_keyword(&w.text, &norm, k))
    })
}

/// 在帧上找推进按钮的落点（归一化）：先看**下半屏**（y>0.55）里的推进词，取最靠下、
/// 同高取最靠右的一枚；OCR 整帧漏读按钮字时（段位积分页常见）交给调用方的兜底坐标。
///
/// 分两档加三层防误点：
/// 1. 短 ASCII 关键词（如 `"OK"`）只按整词边界匹配，避免 `"BANGKOK UNITED"` 等队名误中；
/// 2. 第一档紧凑单词放宽合理按键图标装饰（如 `"RT 下一步 >"`、`"A 确认"`），并跳过含危险词的词框；
/// 3. 第二档合并行中心禁止命中含危险词（`"精彩回放"` / `"取消"` / `"返回"` 等）或跨度过宽（`w > 0.45`）的行。
pub fn find_button(ocr: &OcrResult, words: &[&str]) -> Option<(f64, f64, &'static str)> {
    let keys: Vec<&str> = if words.is_empty() {
        ADVANCE_WORDS.to_vec()
    } else {
        words.to_vec()
    };

    // 第一档：单独的词（未被行合并拉长）—— 中心点一定落在按钮上。
    let mut compact: Option<&bot_vision::OcrWord> = None;
    for w in &ocr.words {
        if w.center_y() < 0.55 || w.w > MAX_MERGED_ROW_WIDTH {
            continue; // 顶栏页签/标题行或异常宽框不参与（推进键只在下半屏）
        }
        let norm = w.norm();
        if has_danger_word(&norm) {
            continue;
        }
        let matched = keys
            .iter()
            .any(|k| matches_keyword(&w.text, &norm, k) && is_compact_button_word(&norm, k));
        if !matched {
            continue;
        }
        if compact.is_none() || better(w, compact.unwrap()) {
            compact = Some(w);
        }
    }
    if let Some(w) = compact {
        return Some((w.x, w.y, "按钮位置"));
    }

    // 第二档：合并长行的中心（长行中心不可信，必须同时过「无危险词」与「横向跨度 ≤ 0.45」两道守卫）。
    let mut row: Option<&bot_vision::OcrLine> = None;
    let lines = ocr.lines();
    for l in &lines {
        if l.y < 0.55 || l.w > MAX_MERGED_ROW_WIDTH {
            continue;
        }
        let norm = bot_vision::OcrText::new(&l.text);
        if has_danger_word(&norm) {
            continue;
        }
        if !keys.iter().any(|k| matches_keyword(&l.text, &norm, k)) {
            continue;
        }
        let ok = match row {
            None => true,
            Some(prev) => l.y > prev.y || ((l.y - prev.y).abs() < 0.02 && l.x > prev.x),
        };
        if ok {
            row = Some(l);
        }
    }
    row.map(|l| (l.x, l.y, "合并行中心"))

    // 同一档内的先后：更靠下（推进键在底部）优先；同一行（±0.02）再取更靠右。
}

fn better(a: &bot_vision::OcrWord, b: &bot_vision::OcrWord) -> bool {
    a.center_y() > b.center_y() || ((a.center_y() - b.center_y()).abs() < 0.02 && a.x > b.x)
}

/// 判定这一轮鼠标该点哪里（纯函数，便于单测）。档位从准到糙：
///
/// 1. [`find_button`] 的按钮锚点（OCR 下半屏推进词）；
/// 2. 页面自己给的兜底坐标（起始页、难度页这类已知版面）；
/// 3. 白卡像素探针 [`bot_vision::locate_result_card`]——赛后「球员评价」页那块
///    箭头大卡没有任何独立可 OCR 的按钮，推进键就是卡本身；
/// 4. 国服通用右下坐标（最后手段）。
///
/// 第 3 档为什么必须在第 4 档前面：缺这一档时白卡页会落到 `(0.870, 0.920)`，
/// 而那正好压着「RS ● ● ●」翻页指示 —— 实测 150+ 轮原地不动
/// （2026-11-25 23:52 日志「全场结束→下一步：第150轮·鼠标」）。
pub fn locate_click_point(
    ocr: &OcrResult,
    fallback: Option<(f64, f64)>,
    words: &[&str],
) -> ClickPoint {
    locate_click_point_with_frame(ocr, fallback, words, None, 0)
}

/// 底栏（y >= 0.82）存在 `[Y 精彩回放]` / 比赛回放提示，或右下角（x >= 0.65）出现推进键提示
/// （含被拆词的 `"RT"` + `"下一"` + `"步"`）：说明本页是带底栏按钮的全场统计页，而非左侧白卡
/// 「球员评价」页，不得退进 `locate_result_card` 的盲猜标定落点 `(0.130, 0.215)`。
fn has_bottom_action_bar(ocr: &OcrResult) -> bool {
    let mut bottom_right: Vec<&bot_vision::OcrWord> = Vec::new();
    for w in &ocr.words {
        if w.center_y() < 0.82 {
            continue;
        }
        let norm = w.norm();
        if norm.contains("精彩回放") || norm.contains("比赛回放") {
            return true;
        }
        if w.x >= 0.65 {
            if contains_ascii_whole_word(&w.text, "RT")
                || contains_ascii_whole_word(&w.text, "OK")
            {
                return true;
            }
            bottom_right.push(w);
        }
    }
    if ocr.lines().iter().any(|l| {
        if l.y < 0.82 {
            return false;
        }
        let norm = bot_vision::OcrText::new(&l.text);
        norm.contains("精彩回放") || norm.contains("比赛回放")
    }) {
        return true;
    }
    bottom_right.sort_by(|a, b| a.x.total_cmp(&b.x));
    let right_joined: String = bottom_right.iter().map(|w| w.text.as_str()).collect();
    let right_norm = bot_vision::OcrText::new(&right_joined);
    right_norm.contains("下一步")
        || right_norm.contains("继续")
        || right_norm.contains("确认")
        || right_norm.contains("确定")
}

/// 同 [`locate_click_point`]，额外拿得到本帧像素与轮数，从而启用第 3 档白卡探针。
///
/// `attempt` 只影响第 3 档里三个标定落点的轮转（版式 A / 版式 B / 折中），
/// 与 [`step_of`] 的轮数是同一个来源。
pub fn locate_click_point_with_frame(
    ocr: &OcrResult,
    fallback: Option<(f64, f64)>,
    words: &[&str],
    frame: Option<(&[u8], u32, u32)>,
    attempt: u32,
) -> ClickPoint {
    if let Some((x, y, where_)) = find_button(ocr, words) {
        return ClickPoint::new(x, y, where_);
    }
    if let Some((x, y)) = fallback {
        return ClickPoint::new(x, y, "兜底坐标");
    }
    if let Some(hit) = bot_vision::locate_result_card(Some(ocr), frame, attempt) {
        if !(hit.where_ == "白卡标定落点" && has_bottom_action_bar(ocr)) {
            return ClickPoint::new(hit.x, hit.y, hit.where_);
        }
    }
    ClickPoint::new(DEFAULT_X, DEFAULT_Y, "国服右下兜底坐标")
}

/// 按国服键序推进一步（模块的通用兜底路径用）。
///
/// `what` 是日志里的页面名（如「段位积分页」），`fallback` 是 OCR 定位不到时的
/// 版面落点，`words` 是该页自己的推进词（空 = 通用词表）。
///
/// 返回的 `StepOutcome` 只会是 `Act(Rt/A)` / `Wait`（鼠标那档是把
/// [`SideEffect::Click`] 塞进 `effects` 后返回 `Wait`）。
pub fn advance(
    ctx: &ModuleContext<'_>,
    what: &str,
    fallback: Option<(f64, f64)>,
    words: &[&str],
    effects: &mut Vec<SideEffect>,
) -> StepOutcome {
    advance_at(ctx, ctx.streak.max(1), what, fallback, words, effects)
}

// 动态候选只接受有独立证据的推进按钮。合并行、标定坐标和其他业务按钮
// 均不参与排名。即使历史全是成功记录，也不能给“购买”或“签下”授予点击权限。
// 当 YOLO 检测框可用时，优先采信 OCR+检测框融合后的单按钮边界，并对被弹窗遮挡
// 或与返回框重叠的落点一票否决。
fn verified_next(ctx: &ModuleContext<'_>) -> Option<(f64, f64)> {
    let keys: &[&str] = if ctx.screen == Screen::MatchStartPage {
        &["下一步", "继续", "前往比赛", "开始比赛"]
    } else {
        &["下一步", "继续"]
    };
    let scene = ctx.ui_scene();
    if let Some(btn) = scene.safe_advance_button(keys, (0.68, 0.81, 0.99, 0.99)) {
        let seed = (ctx.streak as u64).wrapping_mul(31)
            ^ ctx.matches_done.wrapping_mul(131)
            ^ (ctx.ocr.words.len() as u64);
        return Some(btn.human_click_point(seed));
    }
    if let Some((x, y, "按钮位置")) = find_button(ctx.ocr, keys) {
        if (0.68..=0.99).contains(&x) && (0.81..=0.99).contains(&y)
            && !scene.is_point_blocked(x as f32, y as f32)
            && ctx.ocr.words.iter().any(|w| w.x == x && w.y == y && w.w < 0.28
                && {
                    let norm = w.norm();
                    let name = norm.norm();
                    let label = name.strip_prefix("rt").or_else(|| name.strip_prefix('a')).unwrap_or(name);
                    keys.contains(&label)
                })
        {
            return Some((x, y));
        }
    }
    if ctx.screen != Screen::FullTime || has_bottom_action_bar(ctx.ocr) {
        return None;
    }
    let hit = bot_vision::locate_result_card(Some(ctx.ocr), ctx.frame, 0)?;
    if scene.is_point_blocked(hit.x as f32, hit.y as f32) {
        return None;
    }
    matches!(hit.where_, "白卡「下一步」文字" | "白卡像素探针").then_some((hit.x, hit.y))
}

/// 按调用方给出的**本页真实轮次 `attempt`** 执行国服三段推进（① RT → ② A → ③ 鼠标）。
///
/// 为什么不能总是用 `ctx.streak`：国服多个子页面（活动列表 → 活动介绍页 → 对阵表 →
/// 活动主页）在共享层都归类为 `Screen::Unknown`，跨页时 `ctx.streak` 不会归零，
/// 会导致一进新页面就跳过 RT 和 A 直接走第 3 轮鼠标（2026-12-06 实机定位）。
pub fn advance_at(
    ctx: &ModuleContext<'_>,
    attempt: u32,
    what: &str,
    fallback: Option<(f64, f64)>,
    words: &[&str],
    effects: &mut Vec<SideEffect>,
) -> StepOutcome {
    // 比赛中下一步统一按 A（国际服与国服一致；国服赛中 RT 为误判项）。
    if ctx.screen == Screen::InMatch {
        return StepOutcome::Act(ActionKind::Confirm);
    }
    if let Some(advice) = ctx.advance.filter(|_| matches!(ctx.screen, Screen::FullTime | Screen::MatchStartPage)) {
        use bot_engine::feedback::Advance;
        if ctx.ocr.contains_any(&["付款确认", "确认购买", "消耗我的联赛积分", "确定兑换", "确认签下"]) {
            effects.push(SideEffect::RefreshNavigation);
            return StepOutcome::Wait;
        }
        let point = if advice.failures > 0 { verified_next(ctx) } else { None };
        let (choice, score) = advice.choose(point.is_some());
        steplog::push_with(effects, "Debug", format!(
            "{what}：已核实未推进 {} 次，选择 {choice:?}（评分 {score}）", advice.failures
        ));
        return match choice {
            Advance::Trigger => StepOutcome::Act(ActionKind::Next),
            Advance::Confirm => StepOutcome::Act(ActionKind::Confirm),
            Advance::Button => {
                if let Some((x, y)) = point {
                    effects.push(SideEffect::Click { x, y, hold_ms: 0, foreground: false });
                }
                StepOutcome::Wait
            }
        };
    }
    let attempt = attempt.max(1);
    // `changed` = 这一轮换了手段（RT→A→鼠标）。同一条阶梯上的重复轮次只落盘不上屏，
    // 否则一段卡住的页面会每 2 秒往界面上刷一行（用户 2026-12-02 反馈「太拖沓」）。
    let changed = step_of(attempt) != step_of(attempt.saturating_sub(1));
    match step_of(attempt) {
        Step::Rt => {
            steplog::push(
                effects,
                attempt,
                changed,
                format!("{what}：第{attempt}轮·RT"),
            );
            StepOutcome::Act(ActionKind::Next)
        }
        Step::Confirm => {
            steplog::push(
                effects,
                attempt,
                true,
                format!("{what}：RT 按了画面不动，改按手柄 A（第{attempt}轮）"),
            );
            StepOutcome::Act(ActionKind::Confirm)
        }
        Step::Mouse => {
            let mut pt = locate_click_point_with_frame(
                ctx.ocr,
                fallback,
                words,
                ctx.frame,
                attempt,
            );
            if !ctx.dets.is_empty() {
                let scene = ctx.ui_scene();
                if scene.is_point_blocked(pt.x as f32, pt.y as f32) {
                    steplog::push_with(
                        effects,
                        "Warn",
                        format!("{what}：第{attempt}轮·落点({:.3},{:.3})被弹窗或高风险框拦截，等待复核", pt.x, pt.y),
                    );
                    effects.push(SideEffect::RefreshNavigation);
                    return StepOutcome::Wait;
                }
                let seed = (attempt as u64).wrapping_mul(53)
                    ^ (ctx.streak as u64).wrapping_mul(31)
                    ^ ctx.matches_done.wrapping_mul(131);
                (pt.x, pt.y) = scene.human_click_near(pt.x, pt.y, 0.10, 0.05, seed);
            }
            let foreground = use_foreground_click(attempt);
            let how = if foreground {
                "前台真点击——后台点不动，会短暂切到游戏窗口"
            } else {
                "后台消息，需以管理员运行"
            };
            let text = format!(
                "{what}：第{attempt}轮·鼠标({} {:.3},{:.3})——{how}",
                pt.where_, pt.x, pt.y
            );
            if foreground {
                // 抢前台是「有副作用」的动作，只要发生就必须可见。
                steplog::push_with(effects, "Warn", text);
            } else {
                steplog::push(effects, attempt, changed, text);
            }
            effects.push(SideEffect::Click {
                x: pt.x,
                y: pt.y,
                hold_ms: 0,
                foreground,
            });
            StepOutcome::Wait
        }
    }
}

/// 国服通用「返回（B）」阶梯：
/// - 第 1~2 轮：手柄 `B`；
/// - 第 3 轮起：鼠标点击「返回 / 关闭」按钮（优先左下底栏 OCR 命中，兜底 `(0.125, 0.930)`；第 4 轮起升级前台点击）。
pub fn back_at(
    ctx: &ModuleContext<'_>,
    attempt: u32,
    what: &str,
    effects: &mut Vec<SideEffect>,
) -> StepOutcome {
    let attempt = attempt.max(1);
    if attempt <= 2 {
        steplog::push(
            effects,
            attempt,
            attempt == 1,
            format!("{what}：第{attempt}轮·手柄 B 返回"),
        );
        return StepOutcome::Act(ActionKind::Back);
    }
    let ocr_pt = ctx
        .ocr
        .words
        .iter()
        .filter(|w| w.y >= 0.78 && w.x <= 0.40)
        .find(|w| {
            let s = w.norm().norm().to_string();
            s.contains("返回") || s.contains("关闭")
        })
        .map(|w| (w.x, w.center_y(), "OCR返回按钮"));
    let (x, y, where_) = ocr_pt.unwrap_or((0.125, 0.930, "国服左下返回兜底"));
    let foreground = attempt >= 4;
    let how = if foreground {
        "前台真点击"
    } else {
        "后台消息"
    };
    steplog::push_with(
        effects,
        if foreground { "Warn" } else { "Info" },
        format!("{what}：手柄 B 无效，第{attempt}轮退阶鼠标点击({where_} {x:.3},{y:.3})——{how}"),
    );
    effects.push(SideEffect::Click {
        x,
        y,
        hold_ms: 0,
        foreground,
    });
    StepOutcome::Wait
}

/// 只吃「确定/确认」的单键弹窗：第 3 轮起按 [`PopupVariant`] 轮转，一轮换一个手段。
///
/// 正式版把这条链单独写出来，是因为**一个坐标连点 961 轮**那次事故：落点一旦偏出
/// 按钮就永远不生效，而画面不变 → `streak` 一直涨 → 每一轮还是同一个坐标。
pub fn advance_popup(
    ctx: &ModuleContext<'_>,
    what: &str,
    button_rows: (f64, f64),
    effects: &mut Vec<SideEffect>,
) -> StepOutcome {
    let attempt = ctx.streak.max(1);
    // 弹窗这条链每轮换一个手段，所以「变化」按变体比；但 5 档一循环，
    // 相邻两轮永远不同 —— 于是只在**跨档到新手段**（前 5 轮）与心跳里可见。
    let changed = attempt <= POPUP_VARIANT_COUNT + MOUSE_FROM_ATTEMPT;
    match step_of(attempt) {
        Step::Rt => {
            steplog::push(
                effects,
                attempt,
                changed,
                format!("{what}：第{attempt}轮·RT"),
            );
            StepOutcome::Act(ActionKind::Next)
        }
        Step::Confirm => {
            steplog::push(
                effects,
                attempt,
                true,
                format!("{what}：RT 没反应，改按手柄 A（第{attempt}轮）"),
            );
            StepOutcome::Act(ActionKind::Confirm)
        }
        Step::Mouse => match popup_variant_of(attempt) {
            PopupVariant::OcrHit => {
                let pt = locate_click_point_with_frame(
                    ctx.ocr,
                    Some(button_rows),
                    ADVANCE_WORDS.as_slice(),
                    ctx.frame,
                    attempt,
                );
                click(what, attempt, pt, effects)
            }
            PopupVariant::ButtonRow => {
                let pt = ClickPoint::new(button_rows.0, button_rows.1, "弹窗按钮行");
                click(what, attempt, pt, effects)
            }
            PopupVariant::AltButtonRow => {
                let pt = ClickPoint::new(button_rows.0, (button_rows.1 + 0.08).min(0.985), "备用按钮行");
                click(what, attempt, pt, effects)
            }
            PopupVariant::RetryRt => {
                steplog::push(
                    effects,
                    attempt,
                    changed,
                    format!("{what}：第{attempt}轮·重发 RT（手柄通道偶发被吞）"),
                );
                StepOutcome::Act(ActionKind::Next)
            }
            PopupVariant::Back => {
                // 按 B 退回主菜单是「放弃这一页」，每次都值得看见。
                steplog::push_with(
                    effects,
                    "Warn",
                    format!("{what}：{attempt} 轮点不动，按 B 退回上层菜单重来"),
                );
                StepOutcome::Act(ActionKind::Back)
            }
        },
    }
}

fn click(
    what: &str,
    attempt: u32,
    pt: ClickPoint,
    effects: &mut Vec<SideEffect>,
) -> StepOutcome {
    let foreground = use_foreground_click(attempt);
    let text = format!(
        "{what}：第{attempt}轮·鼠标({} {:.3},{:.3}){}",
        pt.where_,
        pt.x,
        pt.y,
        if foreground { "——前台真点击" } else { "" }
    );
    if foreground {
        steplog::push_with(effects, "Warn", text);
    } else {
        // 弹窗这条链每轮换档，前 5 轮（一整个变体循环）都值得看见；
        // 之后只留心跳与卡死告警。
        steplog::push(effects, attempt, attempt <= POPUP_VARIANT_COUNT + MOUSE_FROM_ATTEMPT, text);
    }
    effects.push(SideEffect::Click {
        x: pt.x,
        y: pt.y,
        hold_ms: 0,
        foreground,
    });
    StepOutcome::Wait
}

/// 网页层页面（推进键印的是键盘提示）的推进：第 6 轮按页面上印的那个键。
///
/// 正式版 `PeakLadderScenario.HandleWebLayerPageAsync`（`:499-523`）的三段：
/// - `attempt >= 8`：RT / A / 鼠标 / 提示键全部无效 → 按 B 退出，交回共享流程；
/// - `attempt == 6` 且页面印了键位 → 发后台键盘（段位积分页是「C」）；
/// - 其余轮次：照 [`advance`] 的 RT → A → 鼠标阶梯。
///
/// 为什么单独一条链：国服段位积分页右下按钮写的是「C 下一步」，同一帧
/// A 连按 5 次、B 连按 6 次画面一动不动（2026-11-07 实机）。它既不是手柄键
/// 也不是鼠标，只有后台键盘消息能过。
pub fn advance_web_layer(
    ctx: &ModuleContext<'_>,
    what: &str,
    fallback: Option<(f64, f64)>,
    words: &[&str],
    key_vk: i32,
    effects: &mut Vec<SideEffect>,
) -> StepOutcome {
    let attempt = ctx.streak.max(1);
    if attempt >= WEB_LAYER_GIVE_UP_ATTEMPT {
        // 放弃这一页是必须看见的决策，每次都上屏。
        steplog::push_with(
            effects,
            "Warn",
            format!(
                "{what}：RT/A/鼠标/提示键全部无效（{attempt} 轮），按 B 退出交回共享流程"
            ),
        );
        return StepOutcome::Act(ActionKind::Back);
    }
    if attempt == WEB_LAYER_KEY_ATTEMPT && key_vk != 0 {
        steplog::push_with(
            effects,
            "Warn",
            format!(
                "{what}：RT/A/鼠标均未推进，按页面上印的键盘键「{}」",
                key_label(key_vk)
            ),
        );
        effects.push(SideEffect::KeyPress {
            vk: key_vk,
            hold_ms: 0,
        });
        return StepOutcome::Wait;
    }
    advance(ctx, what, fallback, words, effects)
}

/// 虚拟键码在日志里的可读名（提不出可打印字符时退回十六进制）。
pub fn key_label(vk: i32) -> String {
    match u8::try_from(vk) {
        Ok(b) if b.is_ascii_graphic() => (b as char).to_ascii_uppercase().to_string(),
        _ => format!("0x{vk:02X}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModuleConfig;
    use bot_vision::OcrWord;
    fn ocr(words: Vec<(&str, f64, f64, f64)>) -> OcrResult {
        OcrResult {
            words: words
                .into_iter()
                .map(|(t, x, y, w)| OcrWord::new(t, x, y, w, 0.03))
                .collect(),
            width: 1280,
            height: 760,
        }
    }

    fn ctx<'a>(ocr: &'a OcrResult, screen: Screen, streak: u32) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr,
            streak,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: ModuleConfig::default(),
        }
    }

    #[test]
    fn ranked_click_needs_an_isolated_page_specific_label() {
        for (screen, label, expected) in [
            (Screen::FullTime, "RT 下一步 >", true),
            (Screen::FullTime, "购买后下一步", false),
            (Screen::FullTime, "Y 精彩回放 RT 下一步", false),
            (Screen::FullTime, "开始比赛", false),
            (Screen::MatchStartPage, "RT 前往比赛", true),
        ] {
            let o = ocr(vec![(label, 0.87, 0.92, 0.15), ("Y 精彩回放", 0.496, 0.905, 0.16)]);
            assert_eq!(verified_next(&ctx(&o, screen, 4)).is_some(), expected, "{label}");
        }
    }

    #[test]
    fn verified_next_fuses_yolo_button_box_and_vetoes_occlusion_or_back_overlap() {
        use bot_engine::{DetBox, DetClass};

        // 1) OCR 把 RT 和下一步拆成两词时，靠 BtnConfirm 边界盒融合成单按钮精确中心。
        let split_ocr = ocr(vec![
            ("Y 精彩回放", 0.496, 0.905, 0.16),
            ("RT", 0.85, 0.92, 0.04),
            ("下一步", 0.91, 0.92, 0.08),
        ]);
        let dets_ok = [DetBox {
            class: DetClass::BtnConfirm,
            score: 0.92,
            x: 0.82,
            y: 0.89,
            w: 0.14,
            h: 0.06,
        }];
        let mut c_ok = ctx(&split_ocr, Screen::FullTime, 4);
        c_ok.dets = &dets_ok;
        let pt = verified_next(&c_ok).expect("split RT + 下一步 should fuse");
        assert!(
            (0.855..=0.925).contains(&pt.0) && (0.905..=0.935).contains(&pt.1),
            "human click point {pt:?} must stay strictly inside BtnConfirm safe core"
        );
        let mut c_ok2 = ctx(&split_ocr, Screen::FullTime, 5);
        c_ok2.dets = &dets_ok;
        let pt2 = verified_next(&c_ok2).unwrap();
        assert!((pt.0 - pt2.0).abs() > 1e-5 || (pt.1 - pt2.1).abs() > 1e-5, "consecutive clicks should jitter naturally");

        // 2) 高置信度 DialogBox 遮挡时，即便 OCR 单词本身合法也必须否决点击。
        let single_ocr = ocr(vec![("RT 下一步 >", 0.88, 0.92, 0.15)]);
        let dets_dlg = [
            dets_ok[0],
            DetBox {
                class: DetClass::DialogBox,
                score: 0.86,
                x: 0.25,
                y: 0.20,
                w: 0.74,
                h: 0.78,
            },
        ];
        let mut c_dlg = ctx(&single_ocr, Screen::FullTime, 4);
        c_dlg.dets = &dets_dlg;
        assert!(verified_next(&c_dlg).is_none());

        // 3) 与 BtnBack 重叠时一票否决。
        let dets_back = [
            dets_ok[0],
            DetBox {
                class: DetClass::BtnBack,
                score: 0.84,
                x: 0.81,
                y: 0.89,
                w: 0.14,
                h: 0.06,
            },
        ];
        let mut c_back = ctx(&single_ocr, Screen::FullTime, 4);
        c_back.dets = &dets_back;
        assert!(verified_next(&c_back).is_none());

        // 4) 同框混入精彩回放 + 下一步时标记歧义并拒绝。
        let merged_ocr = ocr(vec![("Y 精彩回放", 0.78, 0.92, 0.14), ("RT 下一步", 0.90, 0.92, 0.12)]);
        let dets_merged = [DetBox {
            class: DetClass::BtnConfirm,
            score: 0.95,
            x: 0.70,
            y: 0.89,
            w: 0.27,
            h: 0.06,
        }];
        let mut c_merged = ctx(&merged_ocr, Screen::FullTime, 4);
        c_merged.dets = &dets_merged;
        assert!(verified_next(&c_merged).is_none());
    }

    #[test]
    fn step_ladder_matches_the_cn_rule() {
        assert_eq!(step_of(0), Step::Rt);
        assert_eq!(step_of(1), Step::Rt);
        assert_eq!(step_of(2), Step::Confirm);
        assert_eq!(step_of(3), Step::Mouse);
        assert_eq!(step_of(99), Step::Mouse);
    }

    #[test]
    fn mouse_clicks_never_steal_foreground() {
        for a in 0..=30 {
            assert!(!use_foreground_click(a), "第 {a} 轮不应抢前台鼠标");
        }
    }

    #[test]
    fn popup_variants_cycle_from_the_third_round() {
        assert_eq!(popup_variant_of(3), PopupVariant::OcrHit);
        assert_eq!(popup_variant_of(4), PopupVariant::ButtonRow);
        assert_eq!(popup_variant_of(5), PopupVariant::AltButtonRow);
        assert_eq!(popup_variant_of(6), PopupVariant::RetryRt);
        assert_eq!(popup_variant_of(7), PopupVariant::Back);
        assert_eq!(popup_variant_of(8), PopupVariant::OcrHit);
    }

    #[test]
    fn compact_button_word_wins_over_a_merged_row() {
        // 正式版 2026-11-25 事故复现：「确定」与右侧「奖励累计领取210次」被合并成
        // 一条长行，中心 x=0.716 已经落在按钮（0.33~0.68）外面。整词必须优先命中。
        let ocr = ocr(vec![
            ("确定", 0.480, 0.905, 0.06),
            ("确定奖励累计领取210次", 0.716, 0.902, 0.42),
        ]);
        let hit = find_button(&ocr, ADVANCE_WORDS.as_slice()).expect("必须找到按钮");
        assert!(
            (hit.0 - 0.480).abs() < 1e-9,
            "点到了合并行中心 {:.3}，应在按钮上 0.480",
            hit.0
        );
        assert_eq!(hit.2, "按钮位置");
    }

    #[test]
    fn merged_row_is_only_a_last_resort() {
        let ocr = ocr(vec![("确定奖励累计领取210次", 0.716, 0.902, 0.42)]);
        let hit = find_button(&ocr, ADVANCE_WORDS.as_slice()).expect("长行也要给落点");
        assert_eq!(hit.2, "合并行中心");
        assert!((hit.0 - 0.716).abs() < 1e-9);
    }

    #[test]
    fn top_half_words_are_ignored() {
        // 顶栏的「下一步」是页签不是按钮，不能当落点
        let ocr = ocr(vec![("下一步", 0.500, 0.120, 0.08)]);
        assert!(find_button(&ocr, ADVANCE_WORDS.as_slice()).is_none());
    }

    #[test]
    fn lower_and_righter_wins_within_a_row() {
        let ocr = ocr(vec![
            ("确认", 0.300, 0.800, 0.08),
            ("确认", 0.700, 0.802, 0.08),
        ]);
        let hit = find_button(&ocr, ADVANCE_WORDS.as_slice()).unwrap();
        assert!((hit.0 - 0.700).abs() < 1e-9, "同一行取更靠右的：{}", hit.0);
    }

    #[test]
    fn fallback_used_when_ocr_reads_nothing() {
        let empty = OcrResult::empty();
        let p = locate_click_point(&empty, Some((0.5, 0.6)), ADVANCE_WORDS.as_slice());
        assert_eq!((p.x, p.y), (0.5, 0.6));
        assert_eq!(p.where_, "兜底坐标");

        let p = locate_click_point(&empty, None, ADVANCE_WORDS.as_slice());
        assert_eq!((p.x, p.y), (DEFAULT_X, DEFAULT_Y));
        assert_eq!(p.where_, "国服右下兜底坐标");
    }

    /// 造一帧：底色 `bg`，在给定归一化矩形里画白卡（与 `bot-vision` 的探针口径一致）。
    fn frame_with_card(w: usize, h: usize, bg: u8, card: (f64, f64, f64, f64)) -> Vec<u8> {
        let mut v = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let nx = x as f64 / w as f64;
                let ny = y as f64 / h as f64;
                let inside =
                    nx >= card.0 && nx <= card.2 && ny >= card.1 && ny <= card.3;
                let c = if inside { 250 } else { bg };
                v[i] = c;
                v[i + 1] = c;
                v[i + 2] = c;
                v[i + 3] = 255;
            }
        }
        v
    }

    #[test]
    fn white_card_page_lands_on_the_card_not_the_bottom_right() {
        // 正式版 2026-11-25 23:52 事故：赛后「球员评价」页的推进键是左侧白卡本身，
        // OCR 读不到按钮词、页面也没给兜底坐标 → 旧实现落到 (0.870,0.920)，
        // 那里是「RS ● ● ●」翻页指示，150+ 轮原地不动。
        let empty = OcrResult::empty();
        let px = frame_with_card(320, 240, 30, (0.028, 0.031, 0.239, 0.444));
        let p = locate_click_point_with_frame(
            &empty,
            None,
            ADVANCE_WORDS.as_slice(),
            Some((px.as_slice(), 320, 240)),
            3,
        );
        assert_eq!(p.where_, "白卡像素探针");
        assert!(p.x < 0.30, "必须落在左侧白卡上，实际 x={}", p.x);
        assert!(p.y > 0.05 && p.y < 0.60, "必须落在卡内，实际 y={}", p.y);
    }

    #[test]
    fn without_a_frame_the_card_page_still_falls_back_safely() {
        let empty = OcrResult::empty();
        let p = locate_click_point_with_frame(
            &empty,
            None,
            ADVANCE_WORDS.as_slice(),
            None,
            3,
        );
        // 没有像素、没有兜底坐标时只能认命走通用落点 —— 但不能 panic、不能 NaN。
        assert!(p.x.is_finite() && p.y.is_finite());
        assert_eq!(p.where_, "国服右下兜底坐标");
    }

    #[test]
    fn page_fallback_still_beats_the_card_probe() {
        // 档位顺序不能乱：页面自己给的坐标是「已知版面」，比像素探针更可信。
        let empty = OcrResult::empty();
        let px = frame_with_card(320, 240, 30, (0.028, 0.031, 0.239, 0.444));
        let p = locate_click_point_with_frame(
            &empty,
            Some((0.517, 0.808)),
            ADVANCE_WORDS.as_slice(),
            Some((px.as_slice(), 320, 240)),
            3,
        );
        assert_eq!((p.x, p.y), (0.517, 0.808));
        assert_eq!(p.where_, "兜底坐标");
    }

    #[test]
    fn advance_uses_rt_then_a_then_mouse() {
        let ocr = ocr(vec![("下一步", 0.880, 0.920, 0.10)]);
        let mut fx = Vec::new();
        assert_eq!(
            advance(&ctx(&ocr, Screen::HasConfirm, 1), "测试页", None, &[], &mut fx),
            StepOutcome::Act(ActionKind::Next)
        );
        assert_eq!(
            advance(&ctx(&ocr, Screen::HasConfirm, 2), "测试页", None, &[], &mut fx),
            StepOutcome::Act(ActionKind::Confirm)
        );
        assert_eq!(
            advance(&ctx(&ocr, Screen::HasConfirm, 3), "测试页", None, &[], &mut fx),
            StepOutcome::Wait
        );
        assert!(fx.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, .. } if (*x - 0.880).abs() < 1e-9
        )));
    }

    #[test]
    fn web_layer_page_taps_the_printed_key_on_the_sixth_round() {
        // 段位积分页：右下按钮印的是「C」，A/B 在这里完全无效（2026-11-07 实机）。
        let ocr = ocr(vec![("下一步", 0.900, 0.925, 0.08)]);
        let mut fx = Vec::new();
        // 前 5 轮走手柄/鼠标阶梯
        for a in 1..6 {
            let _ = advance_web_layer(
                &ctx(&ocr, Screen::HasConfirm, a),
                "段位积分页",
                None,
                &[],
                0x43,
                &mut fx,
            );
        }
        assert!(
            !fx.iter().any(|e| matches!(e, SideEffect::KeyPress { .. })),
            "第 6 轮之前不该按键盘"
        );
        // 第 6 轮：发后台键盘 C
        let step = advance_web_layer(
            &ctx(&ocr, Screen::HasConfirm, 6),
            "段位积分页",
            None,
            &[],
            0x43,
            &mut fx,
        );
        assert_eq!(step, StepOutcome::Wait);
        let hit = fx.iter().find_map(|e| match e {
            SideEffect::KeyPress { vk, .. } => Some(*vk),
            _ => None,
        });
        assert_eq!(hit, Some(0x43), "必须发出键盘 C（vk=0x43）");
    }

    #[test]
    fn web_layer_page_gives_up_with_back_on_the_eighth_round() {
        let ocr = ocr(vec![("下一步", 0.900, 0.925, 0.08)]);
        let mut fx = Vec::new();
        let step = advance_web_layer(
            &ctx(&ocr, Screen::HasConfirm, 8),
            "段位积分页",
            None,
            &[],
            0x43,
            &mut fx,
        );
        assert_eq!(step, StepOutcome::Act(ActionKind::Back));
        assert!(!fx.iter().any(|e| matches!(e, SideEffect::KeyPress { .. })));
    }

    #[test]
    fn web_layer_without_a_key_simply_follows_the_ladder() {
        // 赛后小结那类页面没有印键位（key_vk = 0）：第 6 轮不该凭空按键盘。
        let ocr = ocr(vec![("确认", 0.500, 0.690, 0.08)]);
        let mut fx = Vec::new();
        let step = advance_web_layer(
            &ctx(&ocr, Screen::HasConfirm, 6),
            "赛后小结",
            None,
            &[],
            0,
            &mut fx,
        );
        assert!(!fx.iter().any(|e| matches!(e, SideEffect::KeyPress { .. })));
        assert!(step == StepOutcome::Wait || matches!(step, StepOutcome::Act(_)));
    }

    #[test]
    fn key_label_prints_printable_vks_and_hex_otherwise() {
        assert_eq!(key_label(0x43), "C");
        assert_eq!(key_label(0x0D), "0x0D");
        assert_eq!(key_label(0x25), "%");
        assert_eq!(key_label(0x01), "0x01");
    }

    #[test]
    fn in_match_advance_only_sends_rt() {
        let ocr = ocr(vec![("下一步", 0.880, 0.920, 0.10)]);
        let mut fx = Vec::new();
        // 比赛中哪怕卡到第 9 轮也不许点鼠标（会落到球场）
        assert_eq!(
            advance(&ctx(&ocr, Screen::InMatch, 9), "比赛内弹窗", None, &[], &mut fx),
            StepOutcome::Act(ActionKind::Confirm)
        );
        assert!(!fx.iter().any(|e| matches!(e, SideEffect::Click { .. })));
    }

    #[test]
    fn popup_rotation_never_repeats_the_same_point() {
        let ocr = ocr(vec![("确定", 0.480, 0.905, 0.06)]);
        let mut points = Vec::new();
        let mut actions = Vec::new();
        for streak in 3..8 {
            let mut fx = Vec::new();
            let out = advance_popup(&ctx(&ocr, Screen::HasConfirm, streak), "弹窗", (0.5, 0.9), &mut fx);
            for e in fx {
                if let SideEffect::Click { x, y, .. } = e {
                    points.push((x, y));
                }
            }
            actions.push(out);
        }
        // 五档里三档是鼠标、两档是手柄，落点至少两个不同
        assert!(points.len() >= 2, "只点了一个落点：{points:?}");
        assert!(
            points.windows(2).any(|w| w[0] != w[1]),
            "落点不应完全相同：{points:?}"
        );
        assert!(actions.contains(&StepOutcome::Act(ActionKind::Back)));
    }

    #[test]
    fn bangkok_united_does_not_match_ok_button() {
        // 实机 2027-01-02 事故：队名 BANGKOK UNITED（y≈0.557）里的 "ok" 子串曾误中 ADVANCE_WORDS 中的 "OK"。
        let false_hits = ocr(vec![
            ("BANGKOK UNITED", 0.320, 0.557, 0.22),
            ("BROOKLYN", 0.520, 0.620, 0.14),
            ("LOOK", 0.680, 0.700, 0.08),
        ]);
        assert!(
            find_button(&false_hits, ADVANCE_WORDS.as_slice()).is_none(),
            "队名/英文词子串含 ok 不得命中第一档或第二档"
        );
        assert!(
            !ocr_contains_any(&false_hits, ADVANCE_WORDS.as_slice()),
            "ocr_contains_any 也不得把 BANGKOK UNITED 误判为推进词"
        );

        // 独立词 "OK"（以及带按钮前缀 / 0K）仍必须正常命中
        let with_ok = ocr(vec![
            ("BANGKOK UNITED", 0.320, 0.557, 0.22),
            ("OK", 0.860, 0.910, 0.06),
        ]);
        let hit = find_button(&with_ok, ADVANCE_WORDS.as_slice()).expect("独立 OK 必须命中");
        assert!((hit.0 - 0.860).abs() < 1e-9 && (hit.1 - 0.910).abs() < 1e-9);
        assert_eq!(hit.2, "按钮位置");

        let with_prefixed_ok = ocr(vec![("RT OK >", 0.870, 0.920, 0.10)]);
        let hit2 = find_button(&with_prefixed_ok, ADVANCE_WORDS.as_slice()).expect("RT OK > 必须命中");
        assert_eq!(hit2.2, "按钮位置");
    }

    #[test]
    fn fulltime_bottom_bar_never_clicks_highlights_replay() {
        // 实机 2027-01-02 13:30:39（133039_dump.png）场景 1：
        // 右侧 "RT 下一步 >" 单框可读时，第一档放宽按钮装饰后应直接命中右侧按钮位置。
        let intact = ocr(vec![
            ("Y", 0.390, 0.925, 0.03),
            ("精彩回放", 0.500, 0.925, 0.16),
            ("RT 下一步 >", 0.880, 0.925, 0.14),
        ]);
        let hit = find_button(&intact, ADVANCE_WORDS.as_slice()).expect("单框 RT 下一步 > 必须命中");
        assert!((hit.0 - 0.880).abs() < 1e-9);
        assert_eq!(hit.2, "按钮位置");

        // 场景 2："下一步" 被拆成 "下一" + "步" 迫使走第二档合并行（含 "精彩回放" 且跨度 > 0.45）：
        // find_button 必须返回 None，locate_click_point 落回安全的右下兜底 (0.870, 0.920)，绝不点进回放区。
        let split_bar = ocr(vec![
            ("Y", 0.390, 0.925, 0.03),
            ("精彩回放", 0.500, 0.925, 0.16),
            ("RT", 0.800, 0.925, 0.04),
            ("下一", 0.870, 0.925, 0.05),
            ("步", 0.920, 0.925, 0.03),
        ]);
        assert!(
            find_button(&split_bar, ADVANCE_WORDS.as_slice()).is_none(),
            "跨栏合并行含精彩回放且超宽时绝不能返回合并行中心"
        );
        let pt = locate_click_point(&split_bar, None, ADVANCE_WORDS.as_slice());
        assert_eq!((pt.x, pt.y), (DEFAULT_X, DEFAULT_Y));
        assert_eq!(pt.where_, "国服右下兜底坐标");
        assert!(
            !(0.35..=0.65).contains(&pt.x),
            "落点绝不能进入 [Y 精彩回放] 区域，实际 x={:.3}",
            pt.x
        );

        // 场景 3：即使宽度 ≤ 0.45，只要合并行含危险词（精彩回放 / 比赛回放 / 返回 等）也必须跳过。
        let narrow_danger = ocr(vec![
            ("精彩回放", 0.620, 0.925, 0.14),
            ("下一", 0.820, 0.925, 0.05),
            ("步", 0.880, 0.925, 0.03),
        ]);
        assert!(find_button(&narrow_danger, ADVANCE_WORDS.as_slice()).is_none());

        // 场景 4：即使不含危险词，只要合并行横向跨度 > 0.45（左右两枚不同按钮被合并）也必须跳过。
        let wide_harmless = ocr(vec![
            ("球员数据", 0.200, 0.925, 0.14),
            ("下一", 0.850, 0.925, 0.05),
            ("步", 0.910, 0.925, 0.03),
        ]);
        assert!(find_button(&wide_harmless, ADVANCE_WORDS.as_slice()).is_none());
        let pt_wide = locate_click_point(&wide_harmless, None, ADVANCE_WORDS.as_slice());
        assert_eq!((pt_wide.x, pt_wide.y), (DEFAULT_X, DEFAULT_Y));

        // 场景 5：单词框本身同时含危险词与推进词，第一档也必须跳过。
        let danger_word = ocr(vec![("取消确认", 0.500, 0.900, 0.12)]);
        assert!(find_button(&danger_word, ADVANCE_WORDS.as_slice()).is_none());

        // 场景 6：带 `"全场"` 标题 + 底栏 `[Y 精彩回放]` / 拆词 `[RT 下一 步]` 时，
        // 不得被 `locate_result_card` 的盲猜 `"白卡标定落点"` 吸到左上 (0.130, 0.215)，
        // 必须落回安全的右下兜底 (0.870, 0.920)。
        let fulltime_with_title = ocr(vec![
            ("全场", 0.500, 0.080, 0.08),
            ("Y", 0.390, 0.925, 0.03),
            ("精彩回放", 0.500, 0.925, 0.16),
            ("RT", 0.800, 0.925, 0.04),
            ("下一", 0.870, 0.925, 0.05),
            ("步", 0.920, 0.925, 0.03),
        ]);
        let pt_ft = locate_click_point(&fulltime_with_title, None, ADVANCE_WORDS.as_slice());
        assert_eq!((pt_ft.x, pt_ft.y), (DEFAULT_X, DEFAULT_Y));
        assert_eq!(pt_ft.where_, "国服右下兜底坐标");
    }
}
