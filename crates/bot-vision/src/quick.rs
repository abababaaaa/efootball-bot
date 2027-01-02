//! 「右下角下一步」快通道 + 比赛中推进键识别。
//!
//! 对应 C# `MatchBrain.Decide.cs:34-61` 的 `quickAdvance` 段与 `MatchBrain.Classify.cs`
//! 的 `IsInMatchAdvance` / `FindBottomPushWord` / `IsDifficultyChoice` /
//! `IsGameSettingsDialog`。
//!
//! ## 为什么需要它
//!
//! 国服/国际服大量过渡页只在右下角印一枚推进键，OCR 经常读不到那小字，
//! 而引擎默认节奏是 1~4 秒一拍 —— 一次过渡要空等好几秒，整场下来就是几十次白等。
//!
//! ## 用户定的优先级（2026-11-25 实机收紧）
//!
//! **弹窗 > 设置/难度面板 > 右下角下一步**。
//!
//! 旧版把 `InMatchPushWords` 里的「确定 / 确认 / OK」也算进这条快通道，于是
//! 「奖励已发放至收件箱」这类**屏幕中央的单键弹窗**（一枚蓝色「确定」）被判成
//! 「右下角下一步」，日志连刷「右下角下一步：立刻点」、RT/A 却一动不动
//! （这页只有鼠标点「确定」关得掉），整晚空转。
//!
//! 现在：
//! - 「下一步 / 继续」= 纯推进覆盖层 → 仍然立刻点（这是本快通道存在的理由）；
//! - 「确定 / 确认 / OK」只在**不是弹窗**（`popup::find_buttons` 挑不出候选、
//!   也没有设置/难度面板词）时才当快通道，否则交回弹窗阶梯走「上移/单键确认」。
//!
//! ## 过场「跳过」必须按 RT，不是 A（2026-12-05 实机）
//!
//! 国服/国际服的**过场提示**（开场对阵、进球回放、庆祝镜头、赛前战术）底栏印的是
//! `RT 跳过`（旧版偶尔是 `A 跳过`）。这一枚键和右下角那枚「下一步」不是一回事：
//! 国服客户端里 A 在比赛内**不推进任何东西**（用户 2026-11-25 明确要求国服赛事内
//! 不用 A，见 `Session::idle_tap` 的注释）。老版本把「跳过」漏在词表外，于是这类
//! 页面要么被像素兜底按 A（画面一动不动），要么根本认不出 —— 用户 2026-12-05 报的
//! 「比赛中自动点击下一步失效」就是这条：整场录像照播、比赛空跑 5~6 分钟。
//!
//! 现在「跳过 / 略過 / 跳过本段」单独成表，命中即 **RT**（`use_trigger = true`），
//! 与「下一步 / 继续」的 A 分开走。`跳过比赛`（国服右上角横幅，按 Start 开暂停菜单）
//! 不算在内 —— 那是另一个链路，混进来会把跳过确认窗打断。
//!
//! ## 像素兜底
//!
//! 进球庆祝帧右下角的「跳过 A ▶」是 12px 蓝底白字，OCR 常整块漏读
//! （实机 2026-11-25）。但**比赛 HUD 右下角的小地图/体力条也是蓝的**：
//! 2026-12-05 实机日志里那块弱蓝（0.12~0.30）每 2.5 秒命中一次旧阈值 0.12，
//! A 一路空按 5~6 分钟、画面一动不动。现在只有**强**蓝（PIXEL_STRONG_MIN = 0.32，
//! 对应整块蓝底按钮）才走像素兜底；真在踢的画面里有词却认不出推进键时**一律不按**，
//! 保活交给 Session::idle_tap 的 RT 节奏。

use crate::probe::{blue_advance_ratio, has_top_right_skip_capsule};
use crate::{ocr::normalize, popup, OcrResult};

/// 国际服新引擎比赛内可立刻按 A 跳过的回放/进球提示词。
const INTL_IN_MATCH_CUTSCENE_WORDS: [&str; 6] = [
    "比赛回放",
    "比賽回放",
    "今天的进球",
    "今天的進球",
    "本场进球",
    "本場進球",
];

/// 比赛中覆盖层上的推进键（对应 C# `InMatchPushWords`）。
pub const IN_MATCH_PUSH_WORDS: [&str; 8] = [
    "下一步", "下一步骤", "继续比赛", "继续", "确认", "确定", "领取", "获取",
];

/// 难度名。≥2 个落在不同纵坐标即视为难度选择页（对应 `MatchBrain.Types.cs:198`）。
pub const DIFFICULTIES: [&str; 7] = [
    "新手",
    "业余",
    "标准",
    "职业",
    "顶尖球员",
    "超级球星",
    "传奇",
];

/// 难度选择页的标题词。
pub const DIFFICULTY_TITLE: &str = "选择赛事等级";

/// 底栏推进键的纵坐标下限（0.78 以下才算「底栏」，避免误吃中部的说明文字）。
pub const BOTTOM_PUSH_MIN_Y: f64 = 0.78;

/// 像素兜底的**强**阈值（右下角整块蓝底按钮）。
///
/// 旧值是 0.12，与比赛 HUD 右下角的小地图/体力条同档 —— 实机日志里每 2.5 秒命中一次，
/// A 一路空按、比赛照常跑满（2026-12-05）。今天的分档：
/// **HUD 杂项 0.12~0.30** → 不按；**过场「跳过 A ▶」0.374** → 按；**整块按钮 ≥ 0.40** → 按。
/// 取 0.32 既留着过场那枚按钮，又把 HUD 杂项全部挡在外面。
///
/// 注：HUD 蓝块与「跳过 A ▶」蓝块在 1280×720 上只差面积、OCR 又读不到那行小字，
/// 靠像素分不开 —— 所以「有词但认不出推进键」的画面彻底不发像素命中。
pub const PIXEL_STRONG_MIN: f32 = 0.32;

/// 过场提示上的「跳过」词表（按 **RT**，不是 A）。
///
/// 国服实机底栏印的是 `RT 跳过`，简繁两版都有；国际服过场页还会出现 `SKIP`。
/// `跳过比赛`（国服右上角横幅 → Start 开暂停菜单）**不在此列**，由 `excluded_skip_banner`
/// 单独挡掉 —— 两者按的是不同的键，混在一起会把跳过确认窗打断。
pub const SKIP_WORDS: [&str; 3] = ["跳过", "略過", "跳過"];

/// 「跳过比赛✅」横幅上的词 —— 它的键是 Start，绝不能当 RT 跳过处理。
const SKIP_BANNER_WORDS: [&str; 3] = ["跳过比赛", "跳過比賽", "略過比賽"];

/// 顶部「精彩回放」横幅词表（国服赛后精彩回放过场：左上角黑底黄字横幅）。
///
/// 实机（2027-01-02 13:30:44–13:45:55）：进入国服赛后精彩回放后，画面左上角显示
/// 黑底黄字「精彩回放」（约 x≈0.16, y≈0.10），无「跳过」文字、随机按 A 无法退出，
/// 结果在「比赛中 ↔ 未知」之间卡了 15 分钟。
pub const HIGHLIGHTS_REPLAY_WORDS: [&str; 2] = ["精彩回放", "精彩重播"];

/// 顶部精彩回放横幅的纵坐标上限：实机 `y≈0.10`，避开底栏 `y≈0.925` 的 `[Y 精彩回放]` 按钮。
pub const HIGHLIGHTS_REPLAY_BANNER_MAX_Y: f64 = 0.30;

/// 菜单/结算反证词：整帧出现任一即**不是**正在播放的顶部精彩回放横幅。
///
/// 关键反证：
/// 1. 全场统计页底栏居中 `[Y 精彩回放]`（y≈0.925）同时有「全场 / 控球率 / 下一步」；
/// 2. 国服菜单/活动页可能出现「精彩回放」入口词，同时含「前往比赛 / 赛程表 / 兑换积分 /
///    比赛记录 / 推荐 / 签约 / 商店」。
pub const HIGHLIGHTS_REPLAY_VETO: [&str; 11] = [
    "前往比赛",
    "赛程表",
    "兑换积分",
    "比赛记录",
    "推荐",
    "签约",
    "商店",
    "全场",
    "控球率",
    "下一步",
    "跳过比赛",
];

/// 顶部「精彩回放」横幅判据（`bot-modules` 直接复用，`classify.rs` 用同一套几何/反证条件）。
pub fn is_highlights_replay_banner(ocr: &OcrResult) -> bool {
    // 整帧反证词一票否决：全场统计页的「全场/控球率/下一步」与菜单页的「前往比赛」等
    // 一旦出现，就绝不是正在播放的顶部精彩回放横幅。
    if ocr.joined_contains_any(&HIGHLIGHTS_REPLAY_VETO) {
        return false;
    }
    ocr.words.iter().any(|w| {
        w.center_y() < HIGHLIGHTS_REPLAY_BANNER_MAX_Y
            && {
                let norm = normalize(&w.text);
                HIGHLIGHTS_REPLAY_WORDS
                    .iter()
                    .any(|k| norm.contains(&normalize(k)))
            }
    })
}

/// 过场跳过提示（开场对阵 / 进球回放 / 庆祝镜头 / 赛前战术）。
///
/// 返回命中的词（进日志），没命中返回 `None`。`SKIP` 按整词比对，
/// 避免球员名/赞助词里的子串误命中。
pub fn find_skip_word(ocr: &OcrResult) -> Option<String> {
    if SKIP_BANNER_WORDS.iter().any(|w| ocr.contains(w)) {
        return None;
    }
    for w in SKIP_WORDS {
        if ocr.contains(w) {
            return Some((*w).to_string());
        }
    }
    ocr.words
        .iter()
        .find(|w| w.text.trim().eq_ignore_ascii_case("SKIP"))
        .map(|w| w.text.trim().to_string())
}

/// 快通道命中的时机与理由。
#[derive(Debug, Clone, PartialEq)]
pub struct QuickHit {
    /// 日志理由（对应 C# `MatchAction.Reason`）。
    pub reason: &'static str,
    /// 依据说明（进日志第二段，便于现场定位是哪条判据命中的）。
    pub note: String,
    /// 建议的下一拍间隔（毫秒）。纯推进覆盖层 200、像素兜底 350、比赛中 400。
    pub hold_ms: u32,
    /// 这一枚键该按 RT 而不是 A。
    ///
    /// 只有**过场跳过提示**（`RT 跳过`）为真：国服比赛内 A 不推进任何东西，
    /// 按 A 等于空按（2026-12-05 实机：整场录像照播、比分不变，比赛空跑 5~6 分钟）。
    /// 其余「下一步 / 继续 / 底栏推进键 / 像素兜底」保持 A。
    pub use_trigger: bool,
    /// 可选的按钮归一化坐标 `(x, y)`，供快通道连按无效时退阶后台点击。
    pub click_pos: Option<(f64, f64)>,
}

fn has_word(ocr: &OcrResult, word: &str) -> bool {
    ocr.contains(word)
}

/// 难度选择页（确认键是默认焦点，**绝不上移**改难度）。
pub fn is_difficulty_choice(ocr: &OcrResult) -> bool {
    if ocr
        .lines()
        .iter()
        .any(|l| normalize(&l.text).contains(DIFFICULTY_TITLE))
    {
        return true;
    }
    // HasDifficultyList：≥2 个难度名落在不同的纵坐标（四舍五入到 0.1）
    let mut seen = [false; DIFFICULTIES.len()];
    let mut first_y = None;
    for w in &ocr.words {
        let text = normalize(&w.text);
        for (i, d) in DIFFICULTIES.iter().enumerate() {
            if !seen[i] && text.contains(d) {
                seen[i] = true;
                let y = (w.y * 10.0).round() as i64;
                if *first_y.get_or_insert(y) != y {
                    return true;
                }
            }
        }
    }
    false
}

/// 游戏启动设定窗（画面模式/分辨率）：确认键是默认焦点，不上移。
pub fn is_game_settings_dialog(ocr: &OcrResult) -> bool {
    has_word(ocr, "画面模式") || has_word(ocr, "分辨率")
}

/// 设置类页面 = 难度选择页 或 启动设定窗。
pub fn settings_like(ocr: &OcrResult) -> bool {
    is_difficulty_choice(ocr) || is_game_settings_dialog(ocr)
}

/// 弹窗上带「取消 / 关闭」—— 见到就交回弹窗阶梯，绝不走快通道。
pub fn popup_has_cancel(ocr: &OcrResult) -> bool {
    has_word(ocr, "取消") || has_word(ocr, "关闭")
}

// OCR 可能把取消/关闭切成两个词。仅在暗遮罩和白色面板同时存在时
// 才用同行拼接结果阻止快进，避免背景说明文字误拦截。
fn dialog_veto(ocr: &OcrResult, frame: Option<(&[u8], u32, u32)>) -> bool {
    if popup_has_cancel(ocr) || settings_like(ocr) {
        return true;
    }
    let Some((pixels, w, h)) = frame else { return false };
    if !ocr.words.iter().any(|word| matches!(word.text.trim(), "取" | "关" | "關")) {
        return false;
    }
    let dark = crate::probe::mask_dark_ratio(pixels, w, h);
    crate::probe::has_center_dialog_panel(pixels, w, h, dark)
        && ocr.lines().iter().any(|line| {
            let s = normalize(&line.text);
            s.contains("取消") || s.contains("关闭") || s.contains("关閉")
        })
}

/// 「下一步 / 继续」类纯推进覆盖层（含繁体「繼續」与国际服英文整词 `next`/`continue`）。
pub fn has_next_step_word(ocr: &OcrResult) -> bool {
    has_word(ocr, "下一步")
        || has_word(ocr, "继续")
        || has_word(ocr, "繼續")
        || ocr.words.iter().any(|w| {
            let t = w.text.trim();
            t.eq_ignore_ascii_case("next") || t.eq_ignore_ascii_case("continue")
        })
}

/// 比赛的推进键判据（对应 `MatchBrain.Classify.cs:505-508` 的 `IsInMatchAdvance`）。
///
/// `OK` 走整词 O/0 归一（白底白字小字常读成 `0K`），不用拼接子串 ——
/// 球员名 `Koke` / `Opoku` 会误命中。
pub fn is_in_match_advance(ocr: &OcrResult) -> bool {
    let j = normalize(&ocr.joined_text());
    if IN_MATCH_PUSH_WORDS
        .iter()
        .any(|w| j.contains(&normalize(w)))
    {
        return true;
    }
    ocr.words
        .iter()
        .any(|w| normalize_ok(&w.text) == "OK")
}

fn normalize_ok(text: &str) -> String {
    let t: String = text
        .chars()
        .map(|c| if c == '0' { 'O' } else { c })
        .collect();
    t.trim().to_uppercase()
}

/// 底栏上的推进键（`y >= min_y`），返回命中的词。
///
/// 对应 C# `FindBottomPushWord(ocr, 0.78)`：词表没整词命中但底栏确实印着一枚推进键
/// （新版换文案/整行并读，如「继续比赛」「点击继续」「进入」）时，同样快节奏连点，
/// 别干等。
pub fn find_bottom_push_word(ocr: &OcrResult, min_y: f64) -> Option<String> {
    let mut best: Option<(f64, String)> = None;
    for w in ocr.merged_words() {
        if w.y < min_y {
            continue;
        }
        let norm = w.norm().norm().to_string();
        if norm.chars().count() < 2 || norm.chars().count() > 8 {
            continue;
        }
        let hit = IN_MATCH_PUSH_WORDS
            .iter()
            .any(|k| norm.contains(*k))
            || popup::CONFIRM_WORDS.iter().any(|k| norm.contains(*k));
        if !hit {
            continue;
        }
        // 取最靠下的一条（底栏那枚），同高取更靠右
        let better = match &best {
            None => true,
            Some((y, _)) => w.y > *y + 0.02 || ((w.y - *y).abs() <= 0.02 && w.x > 0.5),
        };
        if better {
            best = Some((w.y, norm));
        }
    }
    best.map(|(_, s)| s)
}

/// 右下角「下一步」快通道（默认按国服口径，兼容旧调用方）。
pub fn quick_advance(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> Option<QuickHit> {
    quick_advance_for(ocr, frame, true)
}

/// 右下角（`x >= 0.72 && y >= 0.80`）推进键坐标（用于连按 A 无效时的后台点击退阶）。
fn find_bottom_right_push_pos(ocr: &OcrResult) -> Option<(f64, f64)> {
    ocr.words
        .iter()
        .find(|w| {
            w.x >= 0.72
                && w.y >= 0.80
                && (w.text.contains("下一步")
                    || w.text.contains("继续")
                    || w.text.contains("繼續")
                    || w.text.trim().eq_ignore_ascii_case("next")
                    || w.text.trim().eq_ignore_ascii_case("continue"))
        })
        .map(|w| (w.x, w.y))
}

/// 区分服务器引擎的右下角「下一步」快通道：
/// - 国服（老引擎，`cn = true`）：过场「跳过」按 **RT**；
/// - 国际服（新引擎，`cn = false`）：**无 RT 跳过/下一步**，所有过场与推进一律按 **A**。
///
/// 判定顺序（用户定的优先级）：**弹窗 > 设置/难度面板 > 右下角下一步**。
pub fn quick_advance_for(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
    cn: bool,
) -> Option<QuickHit> {
    if let Some(ocr) = ocr {
        if !ocr.words.is_empty() {
            // ① 弹窗 / 设置面板 / 周活动导航页优先：
            // 见到「取消/关闭」、难度设定窗、或明显属于周活动/列表导航页的词时，
            // 绝不由通用快通道盲按「下一步」，交给业务模块自己决定是进还是退。
            if dialog_veto(ocr, frame)
                || ocr.joined_contains_any(&[
                    "挑战清单",
                    "对阵电脑",
                    "对阵玩家",
                    "活动设置",
                    "比赛活动",
                    "前往比赛",
                    "活动详情",
                    "球队阵容",
                    "比赛历史",
                    "主要奖励",
                    "付款确认",
                    "购买",
                    "消耗",
                    "抽取",
                    "使用物品",
                ])
            {
                return None;
            }

            // ② 过场跳过提示：国服老引擎按 RT；国际服新引擎无 RT 跳过，必须按 A。
            if let Some(skip) = find_skip_word(ocr) {
                if cn {
                    return Some(QuickHit {
                        reason: "过场跳过提示：快按 RT 跳过",
                        note: format!("底栏读到「{skip}」（国服该键是 RT，A 不推进）"),
                        hold_ms: 400,
                        use_trigger: true,
                        click_pos: None,
                    });
                }
                return Some(QuickHit {
                    reason: "国际服过场跳过提示：快按 A 跳过",
                    note: format!("底栏读到「{skip}」（国际服新引擎按 A，无 RT 跳过）"),
                    hold_ms: 350,
                    use_trigger: false,
                    click_pos: None,
                });
            }

            // ③ 「下一步 / 继续」= 纯推进覆盖层，立刻点。
            if has_next_step_word(ocr) {
                return Some(QuickHit {
                    reason: "右下角下一步：立刻点",
                    note: "命中「下一步/继续」".into(),
                    hold_ms: 200,
                    use_trigger: false,
                    click_pos: find_bottom_right_push_pos(ocr),
                });
            }
        }
    }

    // ④ 像素兜底：右下角确实挂着一枚蓝底推进键，且不是弹窗按钮行（OCR 0 词时也允许命中，
    //    覆盖暗底经验值/过渡页小字漏读场景）。
    let blue = frame.map(|(bgra, w, h)| blue_advance_ratio(bgra, w, h) >= PIXEL_STRONG_MIN);
    if blue == Some(true) && popup::find_buttons(ocr, frame).is_empty() {
        return Some(QuickHit {
            reason: "右下推进键（像素探针）：快按 A 跳过",
            note: format!("右下蓝占比 ≥ {PIXEL_STRONG_MIN:.2} 且无弹窗按钮"),
            hold_ms: 350,
            use_trigger: false,
            click_pos: None,
        });
    }

    None
}

/// 比赛中分支的补充判据（默认按国服口径，兼容旧调用方）。
pub fn in_match_advance(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> Option<QuickHit> {
    in_match_advance_for(ocr, frame, true)
}

/// 区分服务器引擎的比赛中推进/过场跳过判据（只在 `Screen::InMatch` 下用）：
/// - 国服（老引擎，`cn = true`）：过场「跳过」按 **RT**；有词无推进键时不走右下蓝条兜底；
/// - 国际服（新引擎，`cn = false`）：**无 RT 跳过/下一步**，全部过场/回放/庆祝/右下蓝条/
///   右上跳过胶囊统一快按 **A**；即使画面左上角有比分词（OCR 非空），只要右下出现强蓝键
///   （`>= PIXEL_STRONG_MIN`）且无弹窗按钮，也立刻按 **A** 跳过。
pub fn in_match_advance_for(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
    cn: bool,
) -> Option<QuickHit> {
    // ⓪ 带「取消/关闭」的弹窗一律交回弹窗阶梯 —— 和 `quick_advance` 同一条否决。
    if let Some(ocr) = ocr {
        if dialog_veto(ocr, frame) {
            return None;
        }
    }
    // 仅赛中明确出现在右下角的下一步可以抢占回放跳过。
    if let Some(w) = ocr.and_then(|o| {
        o.words.iter().find(|w| {
            w.x >= 0.72 && w.y >= 0.80 && (w.text.contains("下一步") || w.text.trim().eq_ignore_ascii_case("next"))
        })
    }) {
        return Some(QuickHit {
            reason: "赛中右下角下一步",
            note: "优先于回放跳过".into(),
            hold_ms: if cn { 400 } else { 350 },
            use_trigger: false,
            click_pos: Some((w.x, w.y)),
        });
    }
    // ①⓪b 顶部「精彩回放」横幅：国服赛后精彩回放过场（左上黑底黄字，无「跳过」文字），
    // 随机按 A 无法退出（实机卡 15 分钟），必须按 RT；`use_trigger = true` 令 `match_prompt`
    // 优先发 RT、偶数轮自动交替 A。
    if let Some(ocr) = ocr {
        if is_highlights_replay_banner(ocr) {
            return Some(QuickHit {
                reason: if cn {
                    "国服精彩回放：快按 RT 跳过"
                } else {
                    "精彩回放：快按 RT 跳过"
                },
                note: "读到顶部「精彩回放」横幅".into(),
                hold_ms: 800,
                use_trigger: true,
                click_pos: None,
            });
        }
    }
    // ① 过场提示上的「跳过 / SKIP」：国服老引擎先按 RT（引擎层连续未跳过会自动交替 A），国际服新引擎按 A。
    if let Some(ocr) = ocr {
        if let Some(skip) = find_skip_word(ocr) {
            if cn {
                return Some(QuickHit {
                    reason: "比赛过场跳过提示：快按 RT 跳过",
                    note: format!("读到「{skip}」（国服优先 RT，未跳过自动交替 A）"),
                    hold_ms: 400,
                    use_trigger: true,
                    click_pos: None,
                });
            }
            return Some(QuickHit {
                reason: "国际服比赛过场跳过提示：快按 A 跳过",
                note: format!("读到「{skip}」（国际服新引擎按 A，无 RT 跳过）"),
                hold_ms: 350,
                use_trigger: false,
                click_pos: None,
            });
        }
    }
    // ①b 赛中回放/进球提示词（双服通用，快按 A 跳过）；右上角粉红跳过胶囊 `[≡ ▶]` 仅限国际服。
    if let Some(ocr) = ocr {
        if let Some(w) = INTL_IN_MATCH_CUTSCENE_WORDS
            .iter()
            .find(|k| ocr.contains(k))
        {
            return Some(QuickHit {
                reason: if cn {
                    "国服赛中回放/进球提示：快按 A 跳过"
                } else {
                    "国际服赛中回放/进球提示：快按 A 跳过"
                },
                note: format!("读到「{w}」"),
                hold_ms: 350,
                use_trigger: false,
                click_pos: None,
            });
        }
    }
    if !cn {
        if let Some((bgra, w, h)) = frame {
            if has_top_right_skip_capsule(bgra, w, h) {
                return Some(QuickHit {
                    reason: "国际服右上角跳过胶囊：快按 A 跳过",
                    note: "检测到右上角粉红描边跳过胶囊".into(),
                    hold_ms: 350,
                    use_trigger: false,
                    click_pos: None,
                });
            }
        }
    }
    if let Some(ocr) = ocr {
        if ocr.words.is_empty() {
            // 纯图形页（过场动画）：只能靠像素。
            return strong_pixel_hit(frame, "OCR 无词");
        }
        if is_in_match_advance(ocr) {
            return Some(QuickHit {
                reason: "比赛中推进键：快按 A",
                note: "命中比赛中推进键词表".into(),
                hold_ms: if cn { 400 } else { 350 },
                use_trigger: false,
                click_pos: find_bottom_right_push_pos(ocr),
            });
        }
        if let Some(push) = find_bottom_push_word(ocr, BOTTOM_PUSH_MIN_Y) {
            return Some(QuickHit {
                reason: "比赛中底栏推进键：快按 A",
                note: format!("底栏读到「{push}」"),
                hold_ms: if cn { 400 } else { 350 },
                use_trigger: false,
                click_pos: find_bottom_right_push_pos(ocr),
            });
        }
        // ② 国际服新引擎过场（进球庆祝/入场）常伴随左上比分词（3~8词），右下角 12px 蓝底小字
        //    容易被 OCR 漏读；PIXEL_STRONG_MIN (0.32) 已高于 HUD 弱蓝 (0.12~0.30)，
        //    确认不是多键弹窗后可直接快按 A 跳过。国服老引擎保持原逻辑不走像素兜底。
        if !cn && popup::find_buttons(Some(ocr), frame).is_empty() {
            return strong_pixel_hit(frame, "国际服过场右下强蓝键（OCR 未读出按钮字）");
        }
        return None;
    }
    // 连 OCR 都没有（抓帧/识别服务没给词）：只有**强**蓝键才当推进键。
    strong_pixel_hit(frame, "无 OCR 结果")
}

/// 像素兜底的**强**判据：右下角一整块蓝底按钮（`≥ PIXEL_STRONG_MIN`）。
///
/// 为什么不再用 0.12：那个阈值和比赛 HUD 右下角的小地图/体力条同档，实机日志里
/// 每 2.5 秒命中一次 —— A 一路空按、画面一动不动、比赛照常跑满 5~6 分钟
/// （用户 2026-12-05 报的「自动点击下一步失效」）。弱蓝块现在**一律不按**：
/// 认不出按下去了没有，宁可不按，保活交给挂机节奏（RT）。
fn strong_pixel_hit(frame: Option<(&[u8], u32, u32)>, why: &str) -> Option<QuickHit> {
    let blue = frame.map(|(bgra, w, h)| blue_advance_ratio(bgra, w, h));
    if blue.map(|r| r >= PIXEL_STRONG_MIN) == Some(true) {
        return Some(QuickHit {
            reason: "右下推进键（像素探针）：快按 A 跳过",
            note: format!("{why}，右下蓝占比 ≥ {PIXEL_STRONG_MIN:.2}"),
            hold_ms: 350,
            use_trigger: false,
            click_pos: None,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrWord;

    fn ocr_words(words: &[(&str, f64, f64)]) -> OcrResult {
        let mut o = OcrResult::empty();
        for (t, x, y) in words {
            o.words
                .push(OcrWord::new(*t, *x, *y, 0.06, 0.03).with_confidence(0.9));
        }
        o
    }

    /// 1280×720 黑底，右下角按给定归一化矩形涂成深蓝。
    fn frame_with_blue_button() -> Vec<u8> {
        let (w, h) = (1280u32, 720u32);
        let mut v = vec![0u8; (w * h * 4) as usize];
        // 右下角「跳过 A ▶」：x 0.88~0.99 / y 0.90~0.95，BGRA 深蓝 (151, 0, 0)
        let x0 = (w as f64 * 0.86) as u32;
        let x1 = (w as f64 * 0.995) as u32;
        let y0 = (h as f64 * 0.855) as u32;
        let y1 = (h as f64 * 0.960) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                v[i] = 151;
                v[i + 1] = 0;
                v[i + 2] = 0;
                v[i + 3] = 255;
            }
        }
        v
    }

    #[test]
    fn split_cancel_needs_dialog_pixels() {
        let o = ocr_words(&[("取", 0.39, 0.62), ("消", 0.43, 0.62), ("下一步", 0.9, 0.92)]);
        let mut pixels = vec![0u8; 256 * 256 * 4];
        for y in 64..205 {
            pixels[(y * 256 + 64) * 4..(y * 256 + 192) * 4].fill(240);
        }
        let frame = Some((pixels.as_slice(), 256, 256));
        assert!(quick_advance_for(Some(&o), frame, true).is_none());
        assert!(in_match_advance_for(Some(&o), frame, false).is_none());
        assert!(quick_advance_for(Some(&o), None, true).is_some());
    }

    #[test]
    fn traditional_difficulty_vetoes_advance() {
        let list = ocr_words(&[("業餘", 0.3, 0.4), ("職業", 0.3, 0.55), ("下一步", 0.9, 0.92)]);
        assert!(quick_advance_for(Some(&list), None, false).is_none());
        assert!(is_difficulty_choice(&ocr_words(&[("選擇賽事等級", 0.5, 0.2)])));
        assert!(is_in_match_advance(&ocr_words(&[("繼續比賽", 0.9, 0.92)])));
    }

    #[test]
    fn next_step_word_triggers_the_quick_channel() {
        let o = ocr_words(&[("下一步", 0.90, 0.92)]);
        let hit = quick_advance(Some(&o), None).expect("必须命中");
        assert_eq!(hit.hold_ms, 200);
        assert!(hit.reason.contains("右下角下一步"));
    }

    #[test]
    fn continue_word_also_triggers_it() {
        let o = ocr_words(&[("继续", 0.90, 0.92)]);
        assert!(quick_advance(Some(&o), None).is_some());
    }

    #[test]
    fn a_cancel_word_vetoes_the_quick_channel() {
        // 「奖励已发放至收件箱」那类中央单键弹窗：必须交回弹窗阶梯，
        // 否则日志连刷「右下角下一步：立刻点」而画面一动不动。
        let o = ocr_words(&[("确定", 0.50, 0.79), ("取消", 0.50, 0.87)]);
        assert!(quick_advance(Some(&o), None).is_none());
    }

    #[test]
    fn difficulty_page_vetoes_the_quick_channel() {
        let o = ocr_words(&[
            ("选择赛事等级", 0.50, 0.20),
            ("新手", 0.30, 0.40),
            ("职业", 0.30, 0.55),
            ("下一步", 0.90, 0.92),
        ]);
        assert!(quick_advance(Some(&o), None).is_none());
    }

    #[test]
    fn game_settings_dialog_vetoes_the_quick_channel() {
        let o = ocr_words(&[("画面模式", 0.30, 0.40), ("分辨率", 0.30, 0.50)]);
        assert!(quick_advance(Some(&o), None).is_none());
    }

    #[test]
    fn blue_button_at_the_bottom_right_is_a_pixel_fallback() {
        let f = frame_with_blue_button();
        // 词放在 y 0.95：超出弹窗按钮带（MAX_BUTTON_Y = 0.92），
        // 所以不会被 `popup::find_buttons` 当成果一个按钮候选。
        // 真实帧也一样：「跳过 A ▶」贴在可视区最底边。
        // 词故意不用「跳过」—— 那是 RT 跳过提示（见 rt_skip_prompt 用例），
        // 这里要验的是「认不出字、只有一块蓝底」的那条像素兜底。
        let o = ocr_words(&[("联赛", 0.90, 0.95)]);
        let hit = quick_advance(Some(&o), Some((&f, 1280, 720))).expect("像素兜底必须命中");
        assert_eq!(hit.hold_ms, 350);
        assert!(!hit.use_trigger, "像素兜底是推进键，按 A");
    }

    #[test]
    fn a_real_dialog_button_row_blocks_the_pixel_fallback() {
        // 弹窗按钮带里真有按钮时，像素兜底必须让位（优先级：弹窗 > 右下角下一步）。
        let f = frame_with_blue_button();
        let o = ocr_words(&[("确定", 0.50, 0.80)]);
        assert!(quick_advance(Some(&o), Some((&f, 1280, 720))).is_none());
    }

    #[test]
    fn no_words_and_no_blue_button_is_nothing() {
        let f = vec![0u8; (1280 * 720 * 4) as usize];
        let o = OcrResult::empty();
        assert!(quick_advance(Some(&o), Some((&f, 1280, 720))).is_none());
        assert!(quick_advance(None, Some((&f, 1280, 720))).is_none());
    }

    #[test]
    fn ok_button_is_matched_whole_word_not_substring() {
        // 「Opoku」含 ok，但不是整词 OK
        let o = ocr_words(&[("Opoku", 0.40, 0.50)]);
        assert!(!is_in_match_advance(&o));
        let o = ocr_words(&[("0K", 0.50, 0.90)]);
        assert!(is_in_match_advance(&o), "0K 归一后应等于 OK");
    }

    #[test]
    fn bottom_push_word_prefers_the_lowest_one() {
        let o = ocr_words(&[("继续", 0.50, 0.40), ("进入", 0.50, 0.93)]);
        let w = find_bottom_push_word(&o, BOTTOM_PUSH_MIN_Y).expect("应命中底栏");
        assert!(w.contains("进入"), "应取最靠下的一条，实际 {w}");
    }

    #[test]
    fn bottom_next_beats_replay_skip_in_match() {
        let o = ocr_words(&[("下一步", 0.90, 0.94), ("RT跳过", 0.33, 0.92)]);
        assert!(find_skip_word(&o).is_some());
        assert!(!in_match_advance(Some(&o), None).unwrap().use_trigger);
    }

    #[test]
    fn in_match_advance_prefers_words_over_pixels() {
        let f = frame_with_blue_button();
        let o = ocr_words(&[("下一步", 0.50, 0.60)]);
        let hit = in_match_advance(Some(&o), Some((&f, 1280, 720))).expect("应命中");
        assert_eq!(hit.hold_ms, 400, "词表命中优先，节奏 400ms");
    }

    #[test]
    fn in_match_advance_falls_back_to_pixels_on_a_graphic_page() {
        let f = frame_with_blue_button();
        let o = OcrResult::empty();
        let hit = in_match_advance(Some(&o), Some((&f, 1280, 720))).expect("纯图形页应走像素");
        assert_eq!(hit.hold_ms, 350);
        assert!(!hit.use_trigger, "像素兜底是「推进键」，按 A");
    }

    /// 比赛 HUD 右下角那块 0.12~0.30 的蓝（小地图/体力条）：一帧实机日志里每 2.5 秒
    /// 命中一次，A 空按 5~6 分钟。有词但认不出推进键时**一律不按**。
    fn frame_with_hud_blue_block() -> Vec<u8> {
        let (w, h) = (1280u32, 720u32);
        let mut v = vec![0u8; (w * h * 4) as usize];
        // x 0.88~0.97 / y 0.88~0.93：实机小地图/体力条那一档占比（约 0.2）。
        let x0 = (w as f64 * 0.88) as u32;
        let x1 = (w as f64 * 0.97) as u32;
        let y0 = (h as f64 * 0.88) as u32;
        let y1 = (h as f64 * 0.93) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                v[i] = 151;
                v[i + 1] = 0;
                v[i + 2] = 0;
                v[i + 3] = 255;
            }
        }
        v
    }

    #[test]
    fn a_match_hud_blue_block_never_taps_during_play() {
        // 实机日志（bot-20261205-222649）：比赛 HUD 有词、右下角弱蓝块，
        // 旧逻辑每 2.5 秒空按一次 A，比赛照常跑满 5~6 分钟。
        let f = frame_with_hud_blue_block();
        let o = ocr_words(&[
            ("实况足球在线", 0.10, 0.05),
            ("挑战赛", 0.50, 0.05),
            ("弗朗茨·贝肯鲍尔", 0.20, 0.30),
            ("AC米兰", 0.22, 0.34),
        ]);
        assert!(
            in_match_advance(Some(&o), Some((&f, 1280, 720))).is_none(),
            "真在踢的画面里认不出推进键就该什么都不按"
        );
    }

    #[test]
    fn rt_skip_prompt_presses_the_trigger_not_a() {
        // 国服底栏印的是「RT跳过)」：这枚键是 RT，比赛内按 A 什么都不发生。
        let o = ocr_words(&[("RT跳过)", 0.88, 0.985)]);
        let hit = in_match_advance(Some(&o), None).expect("跳过提示必须命中");
        assert!(hit.use_trigger, "跳过提示只能按 RT");
        assert!(hit.reason.contains("RT"), "日志要说清是按 RT：{}", hit.reason);
    }

    #[test]
    fn skip_prompt_also_wins_in_the_generic_channel() {
        let o = ocr_words(&[("跳过", 0.90, 0.985)]);
        let hit = quick_advance(Some(&o), None).expect("过场跳过要命中");
        assert!(hit.use_trigger, "过场跳过不能按 A");
    }

    #[test]
    fn in_match_advance_gives_up_on_a_popup_with_a_cancel_key() {
        // 赛中弹窗（换人/战术）带「取消」：交给弹窗阶梯，快通道别抢。
        let o = ocr_words(&[("是否换人", 0.50, 0.45), ("取消", 0.42, 0.80)]);
        assert!(in_match_advance(Some(&o), None).is_none());
    }

    #[test]
    fn in_match_advance_still_takes_a_clean_bottom_push_word() {
        let o = ocr_words(&[("继续比赛", 0.90, 0.94)]);
        let hit = in_match_advance(Some(&o), None).expect("底栏推进键要接管");
        assert!(!hit.use_trigger, "底栏推进键仍是 A");
        assert_eq!(hit.hold_ms, 400);
    }

    #[test]
    fn the_cn_skip_banner_is_not_a_rt_skip_prompt() {
        // 国服右上角「跳过比赛✅」是 Start 链路（开暂停菜单），绝不能当 RT 跳过。
        let o = ocr_words(&[("跳过比赛", 0.80, 0.12)]);
        assert!(find_skip_word(&o).is_none(), "跳过比赛横幅不算过场跳过");
    }

    #[test]
    fn empty_ocr_exp_page_with_bottom_right_blue_button_triggers_quick_advance() {
        // 2026-12-06 实机回归：暗底「经验值」加成页即使 OCR 漏读为 0 词，右下角亮蓝「下一步」
        // 按钮仍应命中像素兜底立刻按 A。
        let f = frame_with_blue_button();
        let hit = quick_advance(Some(&OcrResult::empty()), Some((&f, 1280, 720)))
            .expect("0 词 + 右下蓝键必须命中像素兜底");
        assert!(!hit.use_trigger);
        assert_eq!(hit.hold_ms, 350);
    }

    #[test]
    fn intl_skip_prompt_presses_a_never_rt() {
        // 国际服新引擎无 RT 跳过：无论比赛内还是通用快通道，命中「跳过/SKIP」都必须按 A。
        let o_cn_word = ocr_words(&[("跳过", 0.90, 0.94)]);
        let hit_match = in_match_advance_for(Some(&o_cn_word), None, false)
            .expect("国际服过场跳过必须命中");
        assert!(!hit_match.use_trigger, "国际服绝对不能按 RT");
        assert!(hit_match.reason.contains("A"));

        let o_en = ocr_words(&[("SKIP", 0.90, 0.94)]);
        let hit_quick = quick_advance_for(Some(&o_en), None, false)
            .expect("国际服通用过场跳过必须命中");
        assert!(!hit_quick.use_trigger, "国际服通用快通道绝对不能按 RT");
    }

    #[test]
    fn intl_celebration_with_scoreboard_words_and_strong_blue_button_presses_a() {
        // 2026-12-14 实机截图回归：国际服进球庆祝时左上角有 4 个比分词、右下蓝占比 0.35+，
        // OCR 未读出按钮小字时，国际服必须命中强蓝兜底立刻按 A，且绝不按 RT。
        let f = frame_with_blue_button();
        let o = ocr_words(&[
            ("FRA", 0.12, 0.08),
            ("1-1", 0.16, 0.08),
            ("BAR", 0.20, 0.08),
            ("20:03", 0.24, 0.08),
        ]);
        let hit = in_match_advance_for(Some(&o), Some((&f, 1280, 720)), false)
            .expect("国际服强蓝过场按钮必须命中");
        assert!(!hit.use_trigger, "国际服过场蓝条必须按 A");
        // 同画面在国服老引擎仍受保护不误触像素兜底
        assert!(in_match_advance_for(Some(&o), Some((&f, 1280, 720)), true).is_none());
    }

    #[test]
    fn intl_top_right_pink_capsule_presses_a_in_quick_channel() {
        let mut bgra = vec![0u8; 1280 * 720 * 4];
        // 在右上角 [0.84..0.975, 0.035..0.120] 绘制粉红描边像素
        for y in 40..55 {
            for x in 1100..1120 {
                let i = (y * 1280 + x) * 4;
                bgra[i] = 120;     // B
                bgra[i + 1] = 20;  // G
                bgra[i + 2] = 220; // R
                bgra[i + 3] = 255;
            }
        }
        let o = ocr_words(&[("FRA", 0.12, 0.08)]);
        let hit = in_match_advance_for(Some(&o), Some((&bgra, 1280, 720)), false)
            .expect("国际服右上角跳过胶囊必须命中快通道");
        assert!(!hit.use_trigger);
    }

    #[test]
    fn highlights_replay_banner_requires_top_position_and_no_menu_words() {
        // 顶部左上「精彩回放」横幅命中。
        assert!(is_highlights_replay_banner(&ocr_words(&[("精彩回放", 0.16, 0.10)])));

        // 底栏 `[Y 精彩回放]`（y≈0.925）不命中。
        assert!(!is_highlights_replay_banner(&ocr_words(&[("精彩回放", 0.44, 0.925)])));

        // 带「全场」（全场统计页）或「前往比赛」（菜单页）反证词不命中。
        assert!(!is_highlights_replay_banner(&ocr_words(&[
            ("精彩回放", 0.44, 0.925),
            ("全场", 0.50, 0.25),
        ])));
        assert!(!is_highlights_replay_banner(&ocr_words(&[
            ("精彩回放", 0.22, 0.22),
            ("前往比赛", 0.15, 0.25),
        ])));
    }

    #[test]
    fn highlights_replay_banner_triggers_rt_skip_in_match_advance() {
        let o = ocr_words(&[("精彩回放", 0.16, 0.10)]);
        let hit = in_match_advance_for(Some(&o), None, true)
            .expect("顶部精彩回放必须命中快通道");
        assert!(hit.use_trigger, "精彩回放横幅必须按 RT");
        assert_eq!(hit.hold_ms, 800);
        assert!(hit.reason.contains("RT"), "reason={}", hit.reason);
        assert!(hit.reason.contains("国服"), "reason={}", hit.reason);

        // 国际服措辞不带「国服」前缀，但同样按 RT。
        let hit_intl = in_match_advance_for(Some(&o), None, false)
            .expect("国际服顶部精彩回放也必须命中");
        assert!(hit_intl.use_trigger);
        assert!(!hit_intl.reason.contains("国服"), "reason={}", hit_intl.reason);

        // 底栏「精彩回放」或带反证词不触发回放跳过。
        assert!(in_match_advance_for(Some(&ocr_words(&[("精彩回放", 0.44, 0.925)])), None, true)
            .is_none());
        assert!(in_match_advance_for(
            Some(&ocr_words(&[("精彩回放", 0.16, 0.10), ("全场", 0.50, 0.25)])),
            None,
            true,
        )
        .is_none());
    }
}
