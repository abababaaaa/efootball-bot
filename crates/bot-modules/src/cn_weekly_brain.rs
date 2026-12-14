//! 国服周活动的判定层（对应 C# `CnWeeklyBrain.cs` + `.Challenge.cs` + `.Coach.cs`
//! + `.Control.cs` + `.Difficulty.cs` + `.Reward.cs` 六个分部类）。
//!
//! ## 为什么国服周活动要单独一套判定
//!
//! 国际服 `weekly_brain` 的 19 个界面按「活动列表 → 介绍页 → 主页」这条链走；
//! 国服是**页签 + 大卡**结构，同一屏上可能出现「活动加成 / 完全托管 / 教练模式」
//! 这些国际服根本没有的词。把两套词表塞进一个分类器，结果是两边都判不准。
//!
//! 更要紧的是三条实机事故（正式版注释原文，全部保留）：
//!
//! 1. **对阵表底栏的「RT 下一步」在 y≈0.93**。盖层弹窗门控若不限 `y<0.82`，
//!    干净的对阵表会被门控成「有弹窗」→ 交共享流程按 B 逃 → B 退不掉 → 死循环。
//! 2. **「主要奖励」i 弹窗的背景就是活动主页**（「前往比赛」「通关奖励」都读得到）。
//!    不先认弹窗，会被当主页按 A 前往比赛，弹窗永远关不掉。
//! 3. **活动卡指纹**：活动列表右移到末尾只饱和不换卡。不记「刚刷满的是哪张卡」，
//!    就会「全满 → 退列表 → 槽位+1 → 又是同一张卡 → 全满」无限打转
//!    （实机 2026-11-20：槽位从 1 涨到 306，空转 7 小时，接力永不触发）。
//!
//! 判定层只管「这一帧是什么页」，不做任何动作；动作全在 `cn_weekly` 里。

use bot_vision::ocr_result::OcrResult;

/// 帧（BGRA + 宽高）。与其它判定模块一致：`None` = 这一拍没有像素。
pub type Frame<'a> = Option<(&'a [u8], u32, u32)>;

// ===========================================================================
// 常量（逐值照抄 C#）
// ===========================================================================

/// 右上角「小人（AI 代理）」图标的归一化中心。
pub const AI_AGENT_ICON_X: f64 = 0.734;
pub const AI_AGENT_ICON_Y: f64 = 0.045;

/// 控制方式探针：扫描窗（右上角）。
pub const CONTROL_SCAN_X0: f64 = 0.60;
pub const CONTROL_SCAN_X1: f64 = 0.82;
pub const CONTROL_SCAN_Y0: f64 = 0.004;
pub const CONTROL_SCAN_Y1: f64 = 0.19;
/// 亮度阈值：图标白/青高光都在 190 以上。
pub const CONTROL_BRIGHT: f64 = 190.0;
/// 亮像素太少 = 这一帧根本没有图标（不是「读不出选中态」）。
pub const CONTROL_MIN_HITS: u32 = 150;
/// 包围盒宽高必须落在这个区间：太宽是「跳过比赛✅」横幅，太扁是底栏按钮。
pub const CONTROL_BOX_W_MIN: f64 = 0.05;
pub const CONTROL_BOX_W_MAX: f64 = 0.14;
pub const CONTROL_BOX_H_MIN: f64 = 0.030;
pub const CONTROL_BOX_H_MAX: f64 = 0.100;
/// 选中态判定：亮像素占比门槛与左右比。
pub const CONTROL_LUMA_SHARE: f64 = 0.12;
pub const CONTROL_SHARE_RATIO: f64 = 1.6;

/// RS 菜单里「活动加成」是第 4 行（索引 3），光标默认停在「无变更」。
pub const EVENT_BONUS_OPTION_INDEX: u32 = 3;

/// 卡号相对卡右缘的内缩。
pub const CHALLENGE_NUMBER_INSET: f64 = 0.07;

/// `MatchBrain.Difficulties` 的七档（顺序即强度）。
pub const LEVELS: [&str; 7] = [
    "新手",
    "业余",
    "标准",
    "职业",
    "顶尖球员",
    "超级球星",
    "传奇",
];

/// 难度词的前缀映射（OCR 常把「顶尖球员」读成「顶尖球」，前缀法免疫后缀截断）。
const DIFFICULTY_PREFIXES: [(&str, &str); 7] = [
    ("新手", "新手"),
    ("业余", "业余"),
    ("标准", "标准"),
    ("职业", "职业"),
    ("顶尖球", "顶尖球员"),
    ("超级球", "超级球星"),
    ("传奇", "传奇"),
];

/// 活动卡标题词的噪声表（都是固定 UI 文案，不可能是卡名）。
const CARD_NAME_NOISE: [&str; 12] = [
    "实况足球在线",
    "教练模式",
    "总活动积分",
    "赛事等级奖励",
    "球员加分",
    "胜场积分",
    "前往比赛",
    "比赛历史",
    "上一场比赛",
    "活动设置",
    "距离下个奖励",
    "活动时间",
];

// ===========================================================================
// 界面分类
// ===========================================================================

/// 国服周活动界面。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CwScreen {
    #[default]
    None,
    HomeRecommended,
    HomeMatch,
    HomeClub,
    HomeSigning,
    HomeShop,
    EventsList,
    EventIntro,
    Bracket,
    EventHome,
    Squad,
    SquadMenu,
    EventHomeTour,
    PromotionRoadHome,
    ChallengeCardHome,
    EventSettings,
    ChallengeList,
    Difficulty,
    RewardPopup,
    CoachSelect,
    CoachDetail,
    SignConfirm,
    SquadRewardPick,
    LevelRewardPick,
    CwRewardResultPopup,
    RechallengeConfirm,
}

impl CwScreen {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "未识别",
            Self::HomeRecommended => "主页·推荐",
            Self::HomeMatch => "主页·比赛",
            Self::HomeClub => "主页·俱乐部",
            Self::HomeSigning => "主页·签约",
            Self::HomeShop => "主页·商店",
            Self::EventsList => "活动列表",
            Self::EventIntro => "活动介绍页",
            Self::Bracket => "对阵表",
            Self::EventHome => "活动主页",
            Self::Squad => "球队阵容",
            Self::SquadMenu => "阵容菜单",
            Self::EventHomeTour => "巡回赛主页",
            Self::PromotionRoadHome => "晋级之路主页",
            Self::ChallengeCardHome => "挑战卡主页",
            Self::EventSettings => "活动设置",
            Self::ChallengeList => "挑战清单",
            Self::Difficulty => "选择比赛难度",
            Self::RewardPopup => "主要奖励信息弹窗",
            Self::CoachSelect => "选择教练",
            Self::CoachDetail => "教练资料页",
            Self::SignConfirm => "签下确认弹窗",
            Self::SquadRewardPick => "阵容奖励选择",
            Self::LevelRewardPick => "特殊奖励选择",
            Self::CwRewardResultPopup => "奖励领取弹窗",
            Self::RechallengeConfirm => "重新挑战确认",
        }
    }

    /// 主页五个页签。
    pub fn is_home(self) -> bool {
        matches!(self, Self::HomeRecommended | Self::HomeMatch | Self::HomeClub
            | Self::HomeSigning | Self::HomeShop)
    }
}

fn norm(w: &bot_vision::OcrWord) -> String {
    w.norm().norm().replace(' ', "")
}

fn contains(ocr: &OcrResult, word: &str) -> bool {
    ocr.joined_contains(word)
}

/// `HasTopTabWord`：页签词必须在 `y<0.15`（介绍页正文里也会写「对阵AI活动…」，y≈0.26）。
pub fn has_top_tab_word(ocr: &OcrResult, kw: &str) -> bool {
    ocr.merged_words()
        .iter()
        .any(|w| w.center_y() < 0.15 && norm(w).contains(kw))
}

/// `HasTopTabs`：推荐 / 签约 / 商店 三词俱在标题带。
pub fn has_top_tabs(ocr: &OcrResult) -> bool {
    bot_vision::has_top_tabs(ocr)
}

/// `LooksLikeCnHome`：**只有确认是主页才允许按主页导航序列**。
///
/// 正式版原注释（2026-11-05 实机）：未知页被当主菜单，导航序列重放三拍，
/// 把光标推到不可控的位置。
pub fn looks_like_cn_home(ocr: &OcrResult) -> bool {
    has_top_tabs(ocr)
        || contains(ocr, "活动中心")
        || contains(ocr, "我的球队")
        || contains(ocr, "天梯巅峰赛")
        || contains(ocr, "比赛活动")
        || contains(ocr, "训练手册")
}

/// `EventsList` 顶部「对阵电脑 / 对阵玩家」切换胶囊中，当前是否误停在「对阵玩家」(PVP)。
///
/// 实机 171247_dump.png 标定：选中页签是纯白胶囊（亮度 ≈240），未选中是深灰胶囊（亮度 ≈40）。
/// - 「对阵电脑」胶囊：`x ∈ [0.32, 0.48], y ∈ [0.055, 0.105]`
/// - 「对阵玩家」胶囊：`x ∈ [0.52, 0.68], y ∈ [0.055, 0.105]`
pub fn is_pvp_tab_selected(frame: Frame<'_>) -> bool {
    let Some((bgra, w, h)) = frame else {
        return false;
    };
    let pve_luma = bot_vision::median_luma(bgra, w, h, 0.32, 0.48, 0.055, 0.105);
    let pvp_luma = bot_vision::median_luma(bgra, w, h, 0.52, 0.68, 0.055, 0.105);
    pvp_luma > 150 && pvp_luma > pve_luma + 40
}

/// 屏幕最右边缘（`x ∈ [0.968, 0.996], y ∈ [0.24, 0.80]`）是否露出一张半边卡片。
///
/// 实机 2026-12-06（挑战清单 & 活动列表）：
/// - 未到最右时（如可见 01/02/03，右侧露出 04 半边）：右缘是深灰卡面（`#26282C`）或白字；
/// - 已到最右时（如可见 03/04/05）：右缘是纯黑/深蓝背景（`r < 16 && g < 16`），无卡片边。
pub fn has_right_edge_peek_card(frame: Frame<'_>) -> bool {
    let Some((bgra, w, h)) = frame else {
        return false;
    };
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return false;
    }
    let x0 = ((w as f64 * 0.970) as usize).min(w as usize - 1);
    let x1 = w as usize;
    let y0 = ((h as f64 * 0.24) as usize).min(h as usize - 1);
    let y1 = ((h as f64 * 0.80) as usize).min(h as usize);
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let mut total = 0u32;
    let mut card_px = 0u32;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let idx = (y * w as usize + x) * 4;
            let b = bgra[idx] as i32;
            let g = bgra[idx + 1] as i32;
            let r = bgra[idx + 2] as i32;
            total += 1;
            // 深灰卡面或亮白字，排除纯黑背景与深蓝斜条（深蓝斜条 r/g 极低）
            if r >= 24 && g >= 24 && b >= 24 && (r - b).abs() <= 28 {
                card_px += 1;
            }
            x += 2;
        }
        y += 4;
    }
    if total > 0 && card_px * 100 >= total * 30 {
        return true;
    }
    // 只露出窄条时，整块均值会被黑底稀释。要求相邻两列大部分高度都有中性卡底。
    let mut run = 0;
    for x in x0..x1 {
        let mut hits = 0;
        for y in (y0..y1).step_by(4) {
            let i = (y * w as usize + x) * 4;
            let px = &bgra[i..i + 3];
            let lo = *px.iter().min().unwrap();
            if lo >= 24 && *px.iter().max().unwrap() - lo <= 24 {
                hits += 1;
            }
        }
        run = if hits * 4 * 10 >= (y1 - y0) * 7 { run + 1 } else { 0 };
        if run >= 2 { return true; }
    }
    false
}

/// 挑战清单最右侧可见卡（第 3 槽）右上角是否有绿勾（纯像素判定，不依赖模板字体 OCR 读出卡号）。
pub fn rightmost_challenge_card_checked(frame: Frame<'_>) -> bool {
    let Some((bgra, w, h)) = frame else {
        return false;
    };
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return false;
    }
    bot_vision::count_green_ref(bgra, w, h, 0.890, 0.970, 0.145, 0.255) >= 35
}

/// 扫描国服活动列表（`EventsList`）当前屏可见的活动卡，返回 `(槽位号, 右上角是否有绿勾)`。
///
/// 实机 2026-12-06 标定（16:9 归一化）：
/// - 槽位 0：卡面 `x ∈ [0.08, 0.31]`，右上角绿勾 `x ∈ [0.295, 0.360], y ∈ [0.155, 0.250]`
/// - 槽位 1：卡面 `x ∈ [0.38, 0.62]`，右上角绿勾 `x ∈ [0.600, 0.670], y ∈ [0.155, 0.250]`
/// - 槽位 2：卡面 `x ∈ [0.69, 0.92]`，右上角绿勾 `x ∈ [0.905, 0.980], y ∈ [0.155, 0.250]`
pub fn scan_event_list_cards(frame: Frame<'_>) -> Vec<(usize, bool)> {
    let Some((bgra, w, h)) = frame else {
        return Vec::new();
    };
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return Vec::new();
    }
    const SLOTS: [(f64, f64, f64, f64); 3] = [
        (0.08, 0.31, 0.295, 0.360),
        (0.38, 0.62, 0.600, 0.670),
        (0.69, 0.92, 0.905, 0.980),
    ];
    let mut out = Vec::new();
    for (slot, &(cx0, cx1, bx0, bx1)) in SLOTS.iter().enumerate() {
        let x0 = ((w as f64 * cx0) as usize).min(w as usize - 1);
        let x1 = ((w as f64 * cx1) as usize).min(w as usize);
        let y0 = ((h as f64 * 0.25) as usize).min(h as usize - 1);
        let y1 = ((h as f64 * 0.82) as usize).min(h as usize);
        let mut total = 0u32;
        let mut lit = 0u32;
        let mut y = y0;
        while y < y1 {
            let mut x = x0;
            while x < x1 {
                let idx = (y * w as usize + x) * 4;
                let b = bgra[idx] as i32;
                let g = bgra[idx + 1] as i32;
                let r = bgra[idx + 2] as i32;
                total += 1;
                if r >= 22 && g >= 22 && b >= 22 {
                    lit += 1;
                }
                x += 8;
            }
            y += 8;
        }
        if total == 0 || lit * 100 < total * 18 {
            continue;
        }
        let checked = bot_vision::count_green_ref(bgra, w, h, bx0, bx1, 0.155, 0.250) >= 35;
        out.push((slot, checked));
    }
    out
}

/// `CenterPopupWord`：弹窗推进键必须在 `y<0.82`（对阵表底栏的「RT 下一步」在 0.93）。
pub fn center_popup_word(ocr: &OcrResult) -> bool {
    ocr.merged_words().iter().any(|w| {
        if w.center_y() >= 0.82 {
            return false;
        }
        let t = norm(w);
        t == "下一步" || t == "确认" || t == "确定" || t == "確定" || t == "確認" || t == "OK"
    })
}

/// 某个开关行的值是不是「开」。
///
/// 为什么不直接看「页面上有没有『开』」：`教练模式=开` + `完全托管=关` 的页面上
/// 同样有「开」字，那样判会把只开了一半的设置当成核验通过，一路按 B 去开赛。
/// （正式版只判「有词 == 开」，这里按行收紧——松判的后果是开赛时才发现托管没开。）
fn switch_is_on(ocr: &OcrResult, label: &str) -> bool {
    let words = ocr.merged_words();
    let mut on = false;
    for w in &words {
        let t = norm(w);
        if !t.contains(label) {
            continue;
        }
        // 情况一：标签与值被 OCR 并成同一行（`教练模式开`），取标签之后的部分。
        if let Some(rest) = t.split_once(label).map(|(_, r)| r) {
            if rest.contains('关') || rest.contains('關') {
                return false;
            }
            if rest.contains('开') || rest.contains('開') {
                on = true;
                continue;
            }
        }
        // 情况二：标签与值是两个词，值在同一行的右侧。
        for other in &words {
            if std::ptr::eq(other, w) {
                continue;
            }
            if (other.center_y() - w.center_y()).abs() > 0.02 || other.x <= w.x {
                continue;
            }
            let v = norm(other);
            if v == "关" || v == "關閉" || v == "关闭" {
                return false;
            }
            if v == "开" || v == "開啟" || v == "开启" {
                on = true;
            }
        }
    }
    on
}

/// `TourSettingsReady`：教练模式 = 开 **且** 完全托管 = 开。
pub fn tour_settings_ready(ocr: &OcrResult) -> bool {
    if !(contains(ocr, "教练模式") && contains(ocr, "完全托管")) {
        return false;
    }
    switch_is_on(ocr, "教练模式") && switch_is_on(ocr, "完全托管")
}

/// C# `CnWeeklyBrain.Classify` 的 22 步顺序，逐条照抄。
pub fn classify(ocr: &OcrResult) -> CwScreen {
    classify_with_frame(ocr, None)
}

pub use bot_vision::region::CN_MATCH_TAB as MATCH_TAB;

/// 至少三个位置吻合的标题，再比较五个胶囊的亮度，允许高亮文字漏读。
fn selected_home_tab(ocr: &OcrResult, frame: Frame<'_>) -> Option<CwScreen> {
    let (pixels, w, h) = frame?;
    let tabs = [CwScreen::HomeRecommended, CwScreen::HomeMatch, CwScreen::HomeClub,
        CwScreen::HomeSigning, CwScreen::HomeShop];
    if !bot_vision::region::has_cn_home_bar(ocr.words.iter().map(|w| (w.text.as_str(), w.x, w.y))) {
        return None;
    }
    let mut scores = std::array::from_fn::<_, 5, _>(|i| {
        let x = bot_vision::region::cn_tab_x(i);
        (bot_vision::median_luma(pixels, w, h, x - 0.041, x + 0.041, 0.055, 0.102), i)
    });
    scores.sort_unstable();
    let (best, index) = scores[4];
    (best >= 85 && best - scores[3].0 >= 40).then_some(tabs[index])
}

pub fn classify_with_frame(ocr: &OcrResult, frame: Frame<'_>) -> CwScreen {
    // ① 阵容奖励选择
    if crate::cn_reward::is_squad_reward_pick(ocr) {
        return CwScreen::SquadRewardPick;
    }
    // ② 特殊奖励选择（底栏只有 RT 下一步，落 None 会被当普通确认页直接下一步）
    if crate::cn_reward::is_level_reward_pick(ocr) {
        return CwScreen::LevelRewardPick;
    }
    // ③ 奖励领取弹窗（背景就是活动主页，不先认会被主页按 A，弹窗永远关不掉）
    if crate::cn_reward::is_reward_result_popup(ocr) {
        return CwScreen::CwRewardResultPopup;
    }
    // ④ 重新挑战确认（标题「重新挑战」与底栏 RT 同名，副文案「消耗资金」独有）
    if contains(ocr, "消耗资金") {
        return CwScreen::RechallengeConfirm;
    }

    let squad_body = contains(ocr, "球队阵容列表") || contains(ocr, "自动配置球员");
    let event_home_body = contains(ocr, "教练入场")
        || (contains(ocr, "比赛历史") && contains(ocr, "下场比赛"));
    let settings_body = contains(ocr, "教练模式")
        && (contains(ocr, "选择的球队") || contains(ocr, "完全托管"));
    let tour_home_body = contains(ocr, "前往比赛") && contains(ocr, "活动设置");
    let promotion_road_body = (contains(ocr, "前往比赛") || contains(ocr, "重新挑战"))
        && (contains(ocr, "晋级挑战")
            || contains(ocr, "通关奖励")
            || contains(ocr, "通关阵容加成")
            || contains(ocr, "我的道具")
            || contains(ocr, "通关随机奖励")
            || contains(ocr, "重试次数"));
    let event_body = tour_home_body || event_home_body;
    let challenge_card_body = event_body && contains(ocr, "完成挑战");
    let bracket_body = contains(ocr, "重置") || contains(ocr, "冠军杯");
    let list_body = has_top_tab_word(ocr, "对阵电脑")
        || has_top_tab_word(ocr, "对阵玩家")
        || (contains(ocr, "加入") && contains(ocr, "返回") && contains(ocr, "奖励"));
    let intro_body = contains(ocr, "详情") && contains(ocr, "进入");
    let challenge_body = contains(ocr, "挑战清单") || has_challenge_list_card_numbers(ocr);
    let difficulty_body = contains(ocr, "选择比赛难度") || has_cn_difficulty_card_row(ocr);
    let reward_popup_body = contains(ocr, "主要奖励")
        && (contains(ocr, "活动说明") || contains(ocr, "活动时间") || contains(ocr, "活动类型"));
    let sign_confirm_body = contains(ocr, "签下确认");
    let coach_select_body = contains(ocr, "请选择您的教练") || has_coach_rating_row(ocr);
    let coach_detail_body = contains(ocr, "确认选择") || contains(ocr, "球队风格熟练度");

    // ⑤ 签下确认必须先于盖层门控
    if sign_confirm_body {
        return CwScreen::SignConfirm;
    }
    // ⑥ 盖层门控：有业务页 + 有推进键 → 交共享流程按 A（这里返回 None）
    let popup_on_top = center_popup_word(ocr);
    if let Some(tab) = selected_home_tab(ocr, frame) {
        if popup_on_top || contains(ocr, "付款确认") || contains(ocr, "取消") {
            return CwScreen::None;
        }
        return tab;
    }
    if popup_on_top
        && (squad_body
            || event_home_body
            || tour_home_body
            || promotion_road_body
            || settings_body
            || bracket_body
            || list_body
            || intro_body
            || challenge_body
            || difficulty_body
            || challenge_card_body
            || coach_select_body
            || coach_detail_body)
    {
        return CwScreen::None;
    }

    if reward_popup_body {
        return CwScreen::RewardPopup;
    }
    // 晋级之路主页必须在挑战清单/难度页之前判定：顶部关卡条含「标准/职业/顶尖球员」且右侧有大号「01」
    if promotion_road_body {
        return CwScreen::PromotionRoadHome;
    }
    if coach_select_body {
        return CwScreen::CoachSelect;
    }
    if coach_detail_body {
        return CwScreen::CoachDetail;
    }
    if challenge_body {
        return CwScreen::ChallengeList;
    }
    if difficulty_body {
        return CwScreen::Difficulty;
    }
    if contains(ocr, "无变更") && contains(ocr, "活动加成") {
        return CwScreen::SquadMenu;
    }
    if squad_body {
        return CwScreen::Squad;
    }
    if settings_body {
        return CwScreen::EventSettings;
    }
    if challenge_card_body {
        return CwScreen::ChallengeCardHome;
    }
    if tour_home_body {
        return CwScreen::EventHomeTour;
    }
    if event_home_body {
        return CwScreen::EventHome;
    }
    if bracket_body {
        return CwScreen::Bracket;
    }
    if intro_body {
        return CwScreen::EventIntro;
    }
    if list_body {
        return CwScreen::EventsList;
    }
    if has_top_tabs(ocr) {
        if contains(ocr, "好友对战") || contains(ocr, "我的联赛")
            || contains(ocr, "比赛活动") || contains(ocr, "天梯巅峰赛")
        {
            return CwScreen::HomeMatch;
        }
        if contains(ocr, "特惠商城") || contains(ocr, "心仪积分兑换") {
            return CwScreen::HomeShop;
        }
        if contains(ocr, "定向引援") || contains(ocr, "卡种介绍") {
            return CwScreen::HomeSigning;
        }
        if contains(ocr, "球队外观") || contains(ocr, "收藏展馆") {
            return CwScreen::HomeClub;
        }
        if contains(ocr, "活动中心") || contains(ocr, "我的球队") || contains(ocr, "设置") {
            return CwScreen::HomeRecommended;
        }
    }
    CwScreen::None
}

// ===========================================================================
// 挑战清单
// ===========================================================================

/// 挑战清单上的一张卡。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwChallengeCard {
    /// 卡上的编号（1 起）。
    pub index: i64,
    /// 从 0 起的列位（左→右）。
    pub slot: usize,
    pub locked: bool,
    pub checked: bool,
}

/// 卡号：`h>=0.075`、`0.15<=y<=0.40`、`x<0.95`，去非数字后末两位有效且非 00。
pub fn challenge_card_number(w: &bot_vision::OcrWord) -> Option<i64> {
    if w.h < 0.075 || !(0.15..=0.40).contains(&w.center_y()) || w.x >= 0.95 {
        return None;
    }
    let t = norm(w).to_uppercase().replace('O', "0");
    let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 2 {
        return None;
    }
    let tail: i64 = digits[digits.len() - 2..].parse().ok()?;
    if tail >= 1 {
        Some(tail)
    } else {
        None
    }
}

/// 卡号特征：至少两张 + 有「返回」（单独一个数字不算清单）。
pub fn has_challenge_list_card_numbers(ocr: &OcrResult) -> bool {
    let n = cards_with_slot(ocr).len();
    n >= 2 && contains(ocr, "返回")
}

/// 卡号词（按 x 升序，含 0 起的列位）。
///
/// **只扫 `ocr.words`，不扫 `merged_words()`**：`lines()` 会把 y 相近的词并成一行，
/// 三张卡的卡号落在同一 y 上会被拼成 `010203` 这样一条 —— 那条又会被当成一个
/// 「编号 3 的卡号」混进来，清单于是数出四张、列位全错。
/// （`merged_words` 的用途是「一句话被 OCR 拆成几个词」，卡号本来就是整词。）
fn cards_with_slot(ocr: &OcrResult) -> Vec<(i64, usize, f64)> {
    let mut words: Vec<(f64, i64)> = ocr
        .words
        .iter()
        .filter_map(|w| challenge_card_number(w).map(|i| (w.x, i)))
        .collect();
    words.sort_by(|a, b| a.0.total_cmp(&b.0));
    words.dedup_by_key(|(_, index)| *index);
    words
        .into_iter()
        .enumerate()
        .map(|(slot, (x, index))| (index, slot, x))
        .collect()
}

/// 1280 宽时卡号中心位于 156、540、924。漏字时按物理槽位还原连续编号，
/// 避免把读出的唯一一个 05 当成左边第一个槽。编号冲突时等待下一帧。
fn challenge_slots(ocr: &OcrResult, frame: Frame<'_>) -> Vec<(i64, usize, f64)> {
    let read = cards_with_slot(ocr);
    let Some((pixels, w, h)) = frame else { return read };
    if !contains(ocr, "挑战清单") { return read; }
    let mut first = None;
    for &(id, _, x) in &read {
        let slot = ((x - 0.122) / 0.30).round() as i64;
        if !(0..3).contains(&slot) || (x - 0.122 - 0.30 * slot as f64).abs() > 0.05 {
            continue;
        }
        let base = id - slot;
        if base < 1 || first.is_some_and(|n| n != base) { return vec![]; }
        first = Some(base);
    }
    let Some(base) = first else { return vec![] };
    let mut slots = Vec::new();
    for i in 0..3 {
        let x = 0.20 + i as f64 * 0.30;
        if bot_vision::median_luma(pixels, w, h, x - 0.07, x + 0.07, 0.69, 0.79) < 24 {
            break;
        }
        slots.push((base + i as i64, i, x - 0.078));
    }
    slots
}

/// 每张卡的左右边界（`left/right`）。末张用「上一张到这一张的距离」推。
fn card_bounds(cards: &[(i64, usize, f64)]) -> Vec<(f64, f64)> {
    let n = cards.len();
    if n == 0 {
        return Vec::new();
    }
    let pitch = if n >= 2 {
        cards[n - 1].2 - cards[n - 2].2
    } else {
        0.30
    };
    cards
        .iter()
        .enumerate()
        .map(|(i, (_, _, x))| {
            let left = x - CHALLENGE_NUMBER_INSET;
            let right = if i + 1 < n {
                cards[i + 1].2 - CHALLENGE_NUMBER_INSET
            } else {
                x + pitch - CHALLENGE_NUMBER_INSET
            };
            (left, right)
        })
        .collect()
}

/// 扫描挑战清单：锁 = 灰像素 ≥25，勾 = 绿像素 ≥40（实机标定见 C# 注释）。
pub fn scan_challenge_cards(ocr: &OcrResult, frame: Frame<'_>) -> Vec<CwChallengeCard> {
    let cards = challenge_slots(ocr, frame);
    let bounds = card_bounds(&cards);
    let mut out = Vec::new();
    for (i, (index, slot, _)) in cards.iter().enumerate() {
        let (left, right) = bounds[i];
        let (locked, checked) = match frame {
            Some((bgra, w, h)) => {
                let lock_x0 = (right - 0.12).max(left + 0.02);
                let lock = bot_vision::count_gray_ref(bgra, w, h, lock_x0, right - 0.01, 0.700, 0.850)
                    >= 25;
                let check_x0 = (right - 0.10).max(left + 0.02);
                let check_x1 = (right + 0.015).min(0.99);
                let check =
                    bot_vision::count_green_ref(bgra, w, h, check_x0, check_x1, 0.140, 0.290)
                        >= 35;
                (lock, check)
            }
            None => (false, false),
        };
        out.push(CwChallengeCard {
            index: *index,
            slot: *slot,
            locked,
            checked,
        });
    }
    out
}

/// 当前焦点卡（白底最亮且明显领先）。读不出返回 `None` = 「不知道光标在哪」。
pub fn detect_focused_challenge_card(ocr: &OcrResult, frame: Frame<'_>) -> Option<i64> {
    let Some((bgra, w, h)) = frame else {
        return None;
    };
    let cards = challenge_slots(ocr, frame);
    let bounds = card_bounds(&cards);
    let mut scored: Vec<(i64, i32)> = Vec::new();
    for (i, (index, _, _)) in cards.iter().enumerate() {
        let (left, right) = bounds[i];
        let luma = bot_vision::median_luma(bgra, w, h, left + 0.04, right - 0.04, 0.30, 0.72);
        scored.push((*index, luma));
    }
    if scored.is_empty() {
        return None;
    }
    let best = scored.iter().max_by_key(|(_, l)| *l)?;
    if best.1 < 180 {
        return None;
    }
    let rest = scored
        .iter()
        .filter(|(i, _)| *i != best.0)
        .map(|(_, l)| *l)
        .max()
        .unwrap_or(0);
    if best.1 - rest < 60 {
        return None;
    }
    Some(best.0)
}

/// 卡详情页右栏奖励绿勾（比「首次以后的奖励」词探针可靠）。
pub fn challenge_reward_claimed(frame: Frame<'_>) -> bool {
    match frame {
        Some((bgra, w, h)) => {
            bot_vision::count_green_ref(bgra, w, h, 0.935, 0.985, 0.470, 0.545) >= 30
        }
        None => false,
    }
}

/// 积分/进度未达标（`3/4` 这种）。**只作否定护栏**：
/// 「已打满 2 局按通关」在积分制卡上会漏拿主要奖励（2026-10-31 卡 03 积分 3/4 被误判通关）。
pub fn challenge_score_behind(ocr: &OcrResult) -> bool {
    for w in ocr.merged_words() {
        // `merged_words()` 返回的是**值**（它要把首尾词拼成一行），所以这里得借一次。
        let t = norm(&w);
        let Some((a, b)) = t.split_once('/') else {
            continue;
        };
        let (Ok(cur), Ok(max)) = (a.trim().parse::<i64>(), b.trim().parse::<i64>()) else {
            continue;
        };
        if a.trim().len() > 2 || b.trim().len() > 2 {
            continue;
        }
        if (1..=9).contains(&max) && cur < max {
            return true;
        }
    }
    false
}

/// 挑战卡主页（「完成挑战」）。
pub fn is_cn_challenge_card_home(ocr: &OcrResult) -> bool {
    contains(ocr, "完成挑战")
}

// ===========================================================================
// 教练
// ===========================================================================

/// 教练评价数字：`h>=0.035`、`0.30<=y<=0.50`、`x<0.95`，2~3 位且 10..=120。
pub fn coach_rating(w: &bot_vision::OcrWord) -> Option<i64> {
    if w.h < 0.035 || !(0.30..=0.50).contains(&w.center_y()) || w.x >= 0.95 {
        return None;
    }
    let t = norm(w).to_uppercase().replace('O', "0");
    let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    if !(2..=3).contains(&digits.len()) {
        return None;
    }
    let v: i64 = digits.parse().ok()?;
    if (10..=120).contains(&v) {
        Some(v)
    } else {
        None
    }
}

/// 有教练评价行：有「进攻风格」且评价数字 ≥2 个。
pub fn has_coach_rating_row(ocr: &OcrResult) -> bool {
    contains(ocr, "进攻风格")
        && ocr
            .merged_words()
            .iter()
            .filter(|w| coach_rating(w).is_some())
            .count()
            >= 2
}

/// 教练卡（按 x 升序，同 rating 只留一张）。
pub fn scan_coach_cards(ocr: &OcrResult) -> Vec<(usize, i64)> {
    let mut words: Vec<(f64, i64)> = ocr
        .merged_words()
        .iter()
        .filter_map(|w| coach_rating(w).map(|r| (w.x, r)))
        .collect();
    words.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(usize, i64)> = Vec::new();
    for (_, r) in words {
        if out.iter().any(|(_, v)| *v == r) {
            continue;
        }
        out.push((out.len(), r));
    }
    out
}

/// 评价最高的教练卡（rating 最大者）。
pub fn find_best_coach_card(ocr: &OcrResult) -> Option<(i64, f64, f64)> {
    ocr.merged_words()
        .iter()
        .filter_map(|w| coach_rating(w).map(|r| (r, w.x, w.center_y())))
        .max_by_key(|(r, _, _)| *r)
}

/// 「签下确认」弹窗。
pub fn is_sign_confirm_popup(ocr: &OcrResult) -> bool {
    contains(ocr, "签下确认")
}

/// 合并词里置信度最高的那枚 `OK` 按钮（整词匹配，防 `Opoku`）。
///
/// 对应 C# `OcrResult.FindButton("OK")`：中文用 `Contains`、纯 ASCII 用整词 `Equals`。
pub fn find_ok_button(ocr: &OcrResult) -> Option<bot_vision::OcrWord> {
    ocr.merged_words()
        .into_iter()
        .filter(|w| norm(w).eq_ignore_ascii_case("ok"))
        .max_by(|a, b| {
            a.confidence
                .total_cmp(&b.confidence)
        })
}

// ===========================================================================
// 控制方式（右上角「手柄 | 小人」）
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlMode {
    #[default]
    Unknown,
    PlayerPad,
    AiAgent,
}

impl ControlMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "未读出",
            Self::PlayerPad => "手柄",
            Self::AiAgent => "小人（AI 代理）",
        }
    }
}

/// 需要核验控制方式的页面：**不按枚举白名单**。
///
/// 正式版原注释：2026-11-25 晋级挑战卡页因底栏「重置」被判成 `Bracket`，
/// 白名单直接漏掉，页面被一路推进到开赛。
pub fn is_control_probe_page(cw: CwScreen, ml_is_league_page: bool) -> bool {
    cw != CwScreen::None || ml_is_league_page
}

/// 晋级之路主页右上角「手柄 | 小人」胶囊的精确亮起态判定。
///
/// 为什么不能直接用通用 `detect_control_mode`：
/// 晋级之路主页 `y ∈ [0.10, 0.19]` 处是带亮白队徽的关卡条（1~7 关），会污染通用扫窗的
/// `y1=0.19` 包围盒导致返回 `Unknown`；且胶囊自带亮白外框，直接看包围盒宽度会误判。
/// 这里严格只采胶囊内部两枚图标（`y ∈ [0.024, 0.068]`），按相对面积占比判定以适配
/// 640×360 ~ 4K 全分辨率：
/// - 左（手柄）：`x ∈ [0.674, 0.706]`
/// - 右（小人）：`x ∈ [0.718, 0.748]`
pub fn detect_promotion_road_control_mode(frame: Frame<'_>) -> ControlMode {
    let Some((bgra, w, h)) = frame else {
        return ControlMode::Unknown;
    };
    if w < 320 || h < 240 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return ControlMode::Unknown;
    }
    let bright_share = |fx0: f64, fx1: f64| -> (u32, f64) {
        let x0 = ((fx0 * w as f64) as usize).min(w as usize - 1);
        let x1 = ((fx1 * w as f64) as usize).min(w as usize);
        let y0 = ((0.024 * h as f64) as usize).min(h as usize - 1);
        let y1 = ((0.068 * h as f64) as usize).min(h as usize);
        let mut hits = 0u32;
        let mut total = 0u32;
        for y in y0..y1 {
            let row = y * (w as usize) * 4;
            for x in x0..x1 {
                total += 1;
                let i = row + x * 4;
                let lum = (bgra[i] as u32 + bgra[i + 1] as u32 + bgra[i + 2] as u32) / 3;
                if lum >= 185 {
                    hits += 1;
                }
            }
        }
        let share = if total > 0 {
            hits as f64 / total as f64
        } else {
            0.0
        };
        (hits, share)
    };
    let (left_hits, left_share) = bright_share(0.674, 0.706);
    let (right_hits, right_share) = bright_share(0.718, 0.748);
    // 至少 6 个亮像素且占比 ≥ 2.5%，同时一侧达到另一侧的 1.4 倍以上。
    const MIN_SHARE: f64 = 0.025;
    if right_hits >= 6 && right_share >= MIN_SHARE && right_share >= left_share * 1.4 {
        ControlMode::AiAgent
    } else if left_hits >= 6 && left_share >= MIN_SHARE && left_share >= right_share * 1.4 {
        ControlMode::PlayerPad
    } else {
        ControlMode::Unknown
    }
}

/// 读右上角图标的选中态。`Unknown` = 这一帧读不出，**不要据此改任何东西**。
pub fn detect_control_mode(frame: Frame<'_>) -> ControlMode {
    let Some((bgra, w, h)) = frame else {
        return ControlMode::Unknown;
    };
    if w < 320 || h < 240 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return ControlMode::Unknown;
    }
    let x0 = (CONTROL_SCAN_X0 * w as f64) as i64;
    let x1 = (CONTROL_SCAN_X1 * w as f64) as i64;
    let y0 = (CONTROL_SCAN_Y0 * h as f64) as i64;
    let y1 = (CONTROL_SCAN_Y1 * h as f64) as i64;
    let (mut min_x, mut max_x) = (i64::MAX, i64::MIN);
    let (mut min_y, mut max_y) = (i64::MAX, i64::MIN);
    let mut hits = 0u32;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let i = ((y as u32 * w + x as u32) * 4) as usize;
            let lum = (bgra[i] as f64 + bgra[i + 1] as f64 + bgra[i + 2] as f64) / 3.0;
            if lum > CONTROL_BRIGHT {
                hits += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
            x += 1;
        }
        y += 1;
    }
    // 逐像素扫描（消除步长=2 时 1px 细白框因奇偶对齐被漏扫的问题），
    // 最小命中数按分辨率面积折算（兼容 640×360 ~ 4K）。
    let scale = ((w as f64 * h as f64) / (1280.0 * 720.0)).clamp(0.25, 4.0);
    let min_hits = ((CONTROL_MIN_HITS as f64 * 2.2) * scale).round().max(100.0) as u32;
    if hits < min_hits || min_x > max_x || min_y > max_y {
        return ControlMode::Unknown;
    }
    let bw = (max_x - min_x) as f64 / w as f64;
    let bh = (max_y - min_y) as f64 / h as f64;
    if !(CONTROL_BOX_W_MIN..=CONTROL_BOX_W_MAX).contains(&bw)
        || !(CONTROL_BOX_H_MIN..=CONTROL_BOX_H_MAX).contains(&bh)
    {
        return ControlMode::Unknown;
    }
    let split = (min_x + max_x) / 2;

    // 先对包围盒内缩掉外框（水平各缩 10%，垂直各缩 18%）后比较左右半区亮像素占比：
    // - 新版带白框的双图标胶囊（实机宽约 0.078 < 0.095，中心 x≈0.711 > window_mid=0.710）：
    //   去框后高亮图标一侧远亮于灰图标一侧，直接按左右占比判定，绝不会误走中心点把
    //   「手柄」错判成「小人」。
    // - 旧版单枚实心亮底块（宽 0.05~0.095）：内缩后左右几乎全亮（均 ≥ 0.65 且比值接近 1），
    //   再落回位置法（扫描窗中点右侧 = 小人，左侧 = 手柄）。
    let pad_x = (((max_x - min_x) as f64) * 0.10).round() as i64;
    let pad_y = (((max_y - min_y) as f64) * 0.18).round() as i64;
    let ix0 = (min_x + pad_x).min(split);
    let ix1 = (max_x - pad_x).max(split);
    let iy0 = (min_y + pad_y).min(max_y);
    let iy1 = (max_y - pad_y).max(iy0);

    let (mut left_hit, mut left_total) = (0u32, 0u32);
    let (mut right_hit, mut right_total) = (0u32, 0u32);
    let mut y = iy0;
    while y <= iy1 {
        let mut x = ix0;
        while x <= ix1 {
            let i = ((y as u32 * w + x as u32) * 4) as usize;
            let lum = (bgra[i] as f64 + bgra[i + 1] as f64 + bgra[i + 2] as f64) / 3.0;
            let lit = lum > 150.0;
            if x <= split {
                left_total += 1;
                if lit {
                    left_hit += 1;
                }
            } else {
                right_total += 1;
                if lit {
                    right_hit += 1;
                }
            }
            x += 1;
        }
        y += 1;
    }
    let left = if left_total > 0 {
        left_hit as f64 / left_total as f64
    } else {
        0.0
    };
    let right = if right_total > 0 {
        right_hit as f64 / right_total as f64
    } else {
        0.0
    };
    if right >= CONTROL_LUMA_SHARE && right > left * CONTROL_SHARE_RATIO {
        return ControlMode::AiAgent;
    }
    if left >= CONTROL_LUMA_SHARE && left > right * CONTROL_SHARE_RATIO {
        return ControlMode::PlayerPad;
    }

    // 只有「实心单亮块」（左右内缩区都高度填满 ≥ 0.65）且宽度 < 0.095 时，
    // 才使用扫描窗中点判定；空心白框或左右亮度模糊的胶囊一律返回 Unknown，禁止误判。
    if bw < 0.095 && left >= 0.65 && right >= 0.65 {
        let window_mid = ((CONTROL_SCAN_X0 + CONTROL_SCAN_X1) / 2.0 * w as f64) as i64;
        return if split > window_mid {
            ControlMode::AiAgent
        } else {
            ControlMode::PlayerPad
        };
    }
    ControlMode::Unknown
}

// ===========================================================================
// 难度
// ===========================================================================

/// 难度词 → 规范名（前缀法：OCR 常把「顶尖球员」截成「顶尖球」）。
pub fn match_difficulty_word(w: &bot_vision::OcrWord) -> Option<&'static str> {
    let t = norm(w);
    for (prefix, canon) in DIFFICULTY_PREFIXES {
        if t.contains(prefix) && t.chars().count() <= prefix.chars().count() + 2 {
            return Some(canon);
        }
    }
    None
}

/// 难度卡行：`0.25<=y<=0.45` 的难度名 ≥3 且页面上有「确定」。
pub fn has_cn_difficulty_card_row(ocr: &OcrResult) -> bool {
    let n = ocr
        .merged_words()
        .iter()
        .filter(|w| (0.25..=0.45).contains(&w.center_y()) && match_difficulty_word(w).is_some())
        .count();
    n >= 3 && contains(ocr, "确定")
}

fn region_avg(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> f64 {
    let px0 = (x0 * w as f64) as i64;
    let px1 = (x1 * w as f64) as i64;
    let py0 = (y0 * h as f64) as i64;
    let py1 = (y1 * h as f64) as i64;
    let mut sum = 0.0;
    let mut n = 0u32;
    let mut y = py0;
    while y < py1 {
        let mut x = px0;
        while x < px1 {
            if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                let i = ((y as u32 * w + x as u32) * 4) as usize;
                sum += (bgra[i] as f64 + bgra[i + 1] as f64 + bgra[i + 2] as f64) / 3.0;
                n += 1;
            }
            x += 2;
        }
        y += 2;
    }
    if n == 0 {
        0.0
    } else {
        sum / n as f64
    }
}

/// 当前选中的难度（卡体亮度最大且过门槛）。
///
/// 卡体取「难度词下方 `+0.16 ~ +0.26`」：选中态是整块卡体提亮，
/// 只看文字本身读不出来（文字永远是白的）。
pub fn detect_selected_cn_difficulty(ocr: &OcrResult, frame: Frame<'_>) -> Option<String> {
    let (bgra, w, h) = frame?;
    let mut scores: Vec<(&'static str, f64)> = Vec::new();
    for word in ocr.merged_words() {
        let Some(name) = match_difficulty_word(&word) else {
            continue;
        };
        let avg = region_avg(
            bgra,
            w,
            h,
            word.x - 0.06,
            word.x + 0.06,
            word.center_y() + 0.16,
            word.center_y() + 0.26,
        );
        scores.push((name, avg));
    }
    if scores.len() < 2 {
        return None;
    }
    let mut sorted: Vec<f64> = scores.iter().map(|(_, a)| *a).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = sorted[sorted.len() / 2];
    let threshold = 112.0_f64.max(median + 22.0);
    let best = scores
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    if best.1 >= threshold {
        Some(best.0.to_string())
    } else {
        None
    }
}

// ===========================================================================
// 主要奖励（i 弹窗 x/x）与活动卡指纹
// ===========================================================================

/// 主页「主要奖励」带绿勾（`CountGreen(0.920,0.965,0.635,0.715) >= 50`）。
///
/// **勾 ≠ 拿满**：这只表示已有主要奖励被领过。实机主页高光定向券×1 带勾时，
/// i 弹窗里仍是 1/2。
pub fn main_reward_has_check(frame: Frame<'_>) -> bool {
    match frame {
        Some((bgra, w, h)) => {
            bot_vision::count_green_ref(bgra, w, h, 0.920, 0.965, 0.635, 0.715) >= 50
        }
        None => false,
    }
}

/// 读 i 弹窗的主要奖励进度 `(readable, all_done)`。
///
/// 只取「主要奖励」标题与「活动时间」标题之间的 `x/y` 词 ——
/// 活动日期 `2026/10/16` 是三段式，不限定带内会被当成进度。
pub fn parse_main_reward_progress(ocr: &OcrResult) -> (bool, bool) {
    let words = ocr.merged_words();
    let Some(top) = words
        .iter()
        .find(|w| norm(w) == "主要奖励")
        .map(|w| w.center_y())
    else {
        return (false, false);
    };
    let bottom = words
        .iter()
        .find(|w| norm(w).contains("活动时间"))
        .map(|w| w.center_y());
    let mut items: Vec<(i64, i64)> = Vec::new();
    for w in &words {
        let y = w.center_y();
        if y <= top + 0.01 {
            continue;
        }
        if let Some(b) = bottom {
            if y >= b - 0.01 {
                continue;
            }
        }
        let t = norm(w);
        let Some((a, b)) = t.split_once('/') else {
            continue;
        };
        if a.is_empty() || b.is_empty() {
            continue;
        }
        if !a.chars().all(|c| c.is_ascii_digit()) || !b.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let (Ok(cur), Ok(max)) = (a.parse::<i64>(), b.parse::<i64>()) {
            items.push((cur, max));
        }
    }
    if items.is_empty() {
        (false, false)
    } else {
        (true, items.iter().all(|(cur, max)| cur == max))
    }
}

/// 活动卡标题词的噪声判定。
fn is_card_name_noise(t: &str) -> bool {
    CARD_NAME_NOISE.iter().any(|n| t.contains(n))
}

/// 最长标题词（`0.02 < y <= max_y`，去空格后 4~20 字，排除噪声）。
pub fn longest_title_word(ocr: &OcrResult, max_y: f64) -> Option<String> {
    ocr.merged_words()
        .iter()
        .filter(|w| w.center_y() > 0.02 && w.center_y() <= max_y)
        .map(|w| norm(w))
        .filter(|t| {
            let n = t.chars().count();
            (4..=20).contains(&n) && !is_card_name_noise(t)
        })
        .max_by_key(|t| t.chars().count())
}

/// 「总活动积分」右侧的数字。
pub fn try_parse_total_points(ocr: &OcrResult) -> Option<i64> {
    let words = ocr.merged_words();
    let label = words.iter().find(|w| norm(w).contains("总活动积分"))?;
    let (lx, ly) = (label.x, label.center_y());
    let mut best: Option<(f64, i64)> = None;
    for w in &words {
        let t = norm(w);
        if !t.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let digits = t.chars().count();
        if !(2..=7).contains(&digits) || digits != w.text.trim().chars().count() {
            continue;
        }
        let dy = w.center_y() - ly;
        let dx = w.x - lx;
        if !(-0.05..=0.22).contains(&dy) || !(-0.02..=0.45).contains(&dx) {
            continue;
        }
        let cost = dy.abs() + dx.abs() * 0.5;
        let v: i64 = t.parse().ok()?;
        if best.map_or(true, |(c, _)| cost < c) {
            best = Some((cost, v));
        }
    }
    best.map(|(_, v)| v)
}

/// 活动卡指纹：`"{标题}|{总积分?}"`。用来认「又回到刚刷满的同一张卡」。
pub fn card_signature(ocr: &OcrResult) -> String {
    let Some(name) = longest_title_word(ocr, 0.15).or_else(|| longest_title_word(ocr, 0.22)) else {
        return String::new();
    };
    match try_parse_total_points(ocr) {
        Some(points) => format!("{name}|{points}"),
        None => format!("{name}|?"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::OcrWord;

    fn w(text: &str, x: f64, y: f64, h: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.08, h)
    }

    fn ocr(words: Vec<OcrWord>) -> OcrResult {
        OcrResult {
            words,
            ..Default::default()
        }
    }

    fn flat(list: &[(&str, f64, f64)]) -> OcrResult {
        ocr(list.iter().map(|(t, x, y)| w(t, *x, *y, 0.02)).collect())
    }

    /// 深灰底的帧。
    fn dark_frame(w_: u32, h_: u32) -> Vec<u8> {
        let mut v = vec![0u8; (w_ as usize) * (h_ as usize) * 4];
        for px in v.chunks_mut(4) {
            px[0] = 40;
            px[1] = 40;
            px[2] = 40;
            px[3] = 255;
        }
        v
    }

    #[test]
    fn home_tabs_are_recognised() {
        let o = ocr(vec![
            w("推荐", 0.10, 0.05, 0.03),
            w("签约", 0.50, 0.05, 0.03),
            w("商店", 0.85, 0.05, 0.03),
            w("比赛活动", 0.30, 0.55, 0.03),
        ]);
        assert!(has_top_tabs(&o));
        assert_eq!(classify(&o), CwScreen::HomeMatch);
    }

    #[test]
    fn an_unknown_screen_stays_unknown() {
        let o = flat(&[("一些不认识的字", 0.5, 0.5)]);
        assert_eq!(classify(&o), CwScreen::None);
        assert!(!looks_like_cn_home(&o));
    }

    #[test]
    fn a_clean_bracket_is_not_a_popup() {
        // 对阵表：底栏「RT 下一步」在 y≈0.93 —— 门控必须限 y<0.82，否则整页被当弹窗。
        let o = ocr(vec![
            w("冠军杯", 0.5, 0.10, 0.05),
            w("下一步", 0.80, 0.93, 0.03),
        ]);
        assert_eq!(classify(&o), CwScreen::Bracket);
    }

    #[test]
    fn a_covering_popup_over_a_business_page_is_left_to_shared_flow() {
        let o = ocr(vec![
            w("球队阵容列表", 0.30, 0.40, 0.04),
            w("确认", 0.5, 0.60, 0.04),
        ]);
        assert_eq!(classify(&o), CwScreen::None);
    }

    #[test]
    fn the_reward_popup_wins_over_the_home_page_behind_it() {
        let o = flat(&[
            ("主要奖励", 0.30, 0.30),
            ("活动时间", 0.30, 0.80),
            ("前往比赛", 0.50, 0.90),
            ("1/2", 0.45, 0.45),
        ]);
        assert_eq!(classify(&o), CwScreen::RewardPopup);
    }

    #[test]
    fn reward_progress_only_counts_the_band_between_the_two_titles() {
        let o = flat(&[
            ("主要奖励", 0.30, 0.30),
            ("活动时间", 0.30, 0.80),
            ("1/2", 0.45, 0.45),
            ("2026/10/16", 0.30, 0.85),
        ]);
        assert_eq!(parse_main_reward_progress(&o), (true, false));
    }

    #[test]
    fn a_full_progress_row_reads_as_done() {
        let o = flat(&[
            ("主要奖励", 0.30, 0.30),
            ("2/2", 0.45, 0.45),
            ("活動時間", 0.30, 0.80),
        ]);
        assert_eq!(parse_main_reward_progress(&o), (true, true));
    }

    #[test]
    fn no_progress_word_means_unreadable_not_done() {
        let o = flat(&[("主要奖励", 0.30, 0.30), ("活动时间", 0.30, 0.80)]);
        assert_eq!(parse_main_reward_progress(&o), (false, false));
    }

    #[test]
    fn card_signature_falls_back_to_a_question_mark_for_points() {
        let o = ocr(vec![
            w("冠军杯巡回赛", 0.30, 0.10, 0.04),
            w("总活动积分", 0.30, 0.30, 0.03),
        ]);
        assert_eq!(card_signature(&o), "冠军杯巡回赛|?");
    }

    #[test]
    fn card_signature_reads_the_points_next_to_its_label() {
        let o = ocr(vec![
            w("冠军杯巡回赛", 0.30, 0.10, 0.04),
            w("总活动积分", 0.30, 0.30, 0.03),
            w("1250", 0.55, 0.33, 0.03),
        ]);
        assert_eq!(card_signature(&o), "冠军杯巡回赛|1250");
    }

    #[test]
    fn the_same_card_reads_the_same_signature_twice() {
        let make = || {
            ocr(vec![
                w("冠军杯巡回赛", 0.30, 0.10, 0.04),
                w("总活动积分", 0.30, 0.30, 0.03),
                w("1250", 0.55, 0.33, 0.03),
            ])
        };
        assert_eq!(card_signature(&make()), card_signature(&make()));
    }

    #[test]
    fn challenge_cards_are_scanned_left_to_right() {
        let o = ocr(vec![
            w("03", 0.75, 0.20, 0.09),
            w("01", 0.20, 0.20, 0.09),
            w("02", 0.48, 0.20, 0.09),
            w("返回", 0.5, 0.93, 0.03),
        ]);
        let cards = scan_challenge_cards(&o, None);
        assert_eq!(
            cards.iter().map(|c| c.index).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(cards.iter().map(|c| c.slot).collect::<Vec<_>>(), vec![0, 1, 2]);
    }

    #[test]
    fn a_single_card_number_is_not_a_challenge_list() {
        let o = ocr(vec![
            w("01", 0.20, 0.20, 0.09),
            w("返回", 0.5, 0.93, 0.03),
        ]);
        assert!(!has_challenge_list_card_numbers(&o));
    }

    #[test]
    fn a_half_finished_score_row_is_not_a_cleared_card() {
        let o = flat(&[("3/4", 0.80, 0.30)]);
        assert!(challenge_score_behind(&o));
    }

    #[test]
    fn a_full_score_row_is_not_behind() {
        let o = flat(&[("4/4", 0.80, 0.30)]);
        assert!(!challenge_score_behind(&o));
    }

    #[test]
    fn the_best_coach_is_the_highest_rating() {
        let o = ocr(vec![
            w("进攻风格", 0.06, 0.32, 0.03),
            w("78", 0.25, 0.40, 0.04),
            w("95", 0.55, 0.40, 0.04),
            w("88", 0.85, 0.40, 0.04),
        ]);
        assert!(has_coach_rating_row(&o));
        let (rating, _, _) = find_best_coach_card(&o).unwrap();
        assert_eq!(rating, 95);
        assert_eq!(scan_coach_cards(&o).len(), 3);
    }

    #[test]
    fn a_stray_number_is_not_a_coach_rating() {
        let o = ocr(vec![w("5", 0.55, 0.40, 0.04)]);
        assert!(!has_coach_rating_row(&o));
    }

    #[test]
    fn the_ai_agent_icon_on_the_right_is_detected() {
        let (wf, hf) = (640u32, 360u32);
        let mut f = dark_frame(wf, hf);
        // 选中态是**亮底**（不只是图标本身亮），宽 0.08 落在 0.05~0.14 的窗内。
        // 位置在扫描窗中点（x≈0.71）的右边 = 小人（AI 代打）。
        let (x0, x1) = ((0.700 * wf as f64) as u32, (0.780 * wf as f64) as u32);
        let (y0, y1) = ((0.020 * hf as f64) as u32, (0.075 * hf as f64) as u32);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * wf + x) * 4) as usize;
                f[i] = 245;
                f[i + 1] = 245;
                f[i + 2] = 245;
            }
        }
        assert_eq!(
            detect_control_mode(Some((&f, wf, hf))),
            ControlMode::AiAgent
        );
    }

    #[test]
    fn the_player_pad_icon_on_the_left_is_detected() {
        let (wf, hf) = (640u32, 360u32);
        let mut f = dark_frame(wf, hf);
        let (x0, x1) = ((0.630 * wf as f64) as u32, (0.700 * wf as f64) as u32);
        let (y0, y1) = ((0.020 * hf as f64) as u32, (0.075 * hf as f64) as u32);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * wf + x) * 4) as usize;
                f[i] = 245;
                f[i + 1] = 245;
                f[i + 2] = 245;
            }
        }
        assert_eq!(
            detect_control_mode(Some((&f, wf, hf))),
            ControlMode::PlayerPad
        );
    }

    #[test]
    fn a_wide_banner_is_not_a_control_icon() {
        // 「跳过比赛✅」横幅：宽 0.30，落在 0.05~0.14 窗外 → 必须判「读不出」。
        let (wf, hf) = (640u32, 360u32);
        let mut f = dark_frame(wf, hf);
        let (x0, x1) = ((0.60 * wf as f64) as u32, (0.80 * wf as f64) as u32);
        let (y0, y1) = ((0.02 * hf as f64) as u32, (0.075 * hf as f64) as u32);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * wf + x) * 4) as usize;
                f[i] = 245;
                f[i + 1] = 245;
                f[i + 2] = 245;
            }
        }
        assert_eq!(
            detect_control_mode(Some((&f, wf, hf))),
            ControlMode::Unknown
        );
    }

    #[test]
    fn a_missing_frame_never_guesses_the_control_mode() {
        assert_eq!(detect_control_mode(None), ControlMode::Unknown);
    }

    #[test]
    fn the_selected_difficulty_is_the_brightest_card_body() {
        let (wf, hf) = (640u32, 360u32);
        let mut f = dark_frame(wf, hf);
        // 三张难度卡：只有第二张的卡体提亮
        for x in (0.52 * wf as f64) as u32..(0.62 * wf as f64) as u32 {
            for y in (0.46 * hf as f64) as u32..(0.60 * hf as f64) as u32 {
                let i = ((y * wf + x) * 4) as usize;
                f[i] = 235;
                f[i + 1] = 235;
                f[i + 2] = 235;
            }
        }
        let o = ocr(vec![
            w("新手", 0.25, 0.30, 0.04),
            w("标准", 0.57, 0.30, 0.04),
            w("传奇", 0.85, 0.30, 0.04),
        ]);
        assert_eq!(
            detect_selected_cn_difficulty(&o, Some((&f, wf, hf))).as_deref(),
            Some("标准")
        );
    }

    #[test]
    fn difficulty_words_use_the_prefix_rule() {
        let short = w("顶尖球", 0.5, 0.30, 0.04);
        assert_eq!(match_difficulty_word(&short), Some("顶尖球员"));
        let noise = w("顶尖球员们都在这里", 0.5, 0.30, 0.04);
        assert_eq!(match_difficulty_word(&noise), None);
    }

    #[test]
    fn tour_settings_need_both_switches_on() {
        let o = ocr(vec![
            w("教练模式", 0.20, 0.30, 0.03),
            w("开", 0.55, 0.30, 0.03),
            w("完全托管", 0.20, 0.45, 0.03),
            w("开", 0.55, 0.45, 0.03),
        ]);
        assert!(tour_settings_ready(&o));
        // 完全托管 = 关：页面上仍然有「开」字（教练模式那行），松判会误认为核验通过。
        let half = ocr(vec![
            w("教练模式", 0.20, 0.30, 0.03),
            w("开", 0.55, 0.30, 0.03),
            w("完全托管", 0.20, 0.45, 0.03),
            w("关", 0.55, 0.45, 0.03),
        ]);
        assert!(!tour_settings_ready(&half));
        // 标签与值并成一行也要认得出。
        let merged = ocr(vec![
            w("教练模式", 0.20, 0.70, 0.03),
            w("完全托管", 0.20, 0.80, 0.03),
        ]);
        assert!(!tour_settings_ready(&merged), "只有标签没有值不能算开");
    }

    #[test]
    fn the_rechallenge_confirm_is_recognised_by_its_own_subtext() {
        let o = flat(&[
            ("重新挑战", 0.5, 0.30),
            ("消耗资金可重新挑战当前关卡", 0.5, 0.45),
        ]);
        assert_eq!(classify(&o), CwScreen::RechallengeConfirm);
    }

    #[test]
    fn control_probe_covers_any_recognised_page() {
        assert!(is_control_probe_page(CwScreen::Bracket, false));
        assert!(is_control_probe_page(CwScreen::None, true));
        assert!(!is_control_probe_page(CwScreen::None, false));
    }

    #[test]
    fn promotion_challenge_retry_page_is_promotion_road_home_not_bracket() {
        let o = flat(&[
            ("球队实力", 0.15, 0.16),
            ("晋级挑战", 0.51, 0.18),
            ("通关奖励", 0.87, 0.62),
            ("重试次数 1/3", 0.50, 0.77),
            ("通关随机奖励累计领取0/10次", 0.84, 0.77),
            ("返回", 0.10, 0.93),
            ("重置", 0.30, 0.93),
            ("阵容管理", 0.58, 0.93),
            ("重新挑战", 0.92, 0.93),
        ]);
        assert_eq!(classify(&o), CwScreen::PromotionRoadHome);
    }

    #[test]
    fn rechallenge_confirm_still_beats_promotion_background() {
        let o = flat(&[
            ("晋级挑战", 0.51, 0.18),
            ("通关奖励", 0.87, 0.62),
            ("重新挑战", 0.50, 0.30),
            ("消耗资金可重新挑战当前关卡", 0.50, 0.45),
        ]);
        assert_eq!(classify(&o), CwScreen::RechallengeConfirm);
    }

    fn draw_outlined_capsule(w: u32, h: u32, left_lit: bool, right_lit: bool) -> Vec<u8> {
        let mut f = dark_frame(w, h);
        let cx0 = (0.672 * w as f64) as u32;
        let cx1 = (0.750 * w as f64) as u32;
        let cy0 = (0.014 * h as f64) as u32;
        let cy1 = (0.076 * h as f64) as u32;
        let border = (w / 480).max(1);
        for y in cy0..=cy1 {
            for x in cx0..=cx1 {
                let on_border = x < cx0 + border
                    || x + border > cx1
                    || y < cy0 + border
                    || y + border > cy1;
                if on_border {
                    let i = ((y * w + x) * 4) as usize;
                    f[i] = 235;
                    f[i + 1] = 235;
                    f[i + 2] = 235;
                }
            }
        }
        let fill_icon = |f: &mut [u8], fx0: f64, fx1: f64, lum: u8| {
            let ix0 = (fx0 * w as f64) as u32;
            let ix1 = (fx1 * w as f64) as u32;
            let iy0 = (0.030 * h as f64) as u32;
            let iy1 = (0.060 * h as f64) as u32;
            for y in iy0..iy1 {
                for x in ix0..ix1 {
                    let i = ((y * w + x) * 4) as usize;
                    f[i] = lum;
                    f[i + 1] = lum;
                    f[i + 2] = lum;
                }
            }
        };
        fill_icon(&mut f, 0.678, 0.703, if left_lit { 235 } else { 95 });
        fill_icon(&mut f, 0.722, 0.744, if right_lit { 235 } else { 95 });
        f
    }

    #[test]
    fn outlined_capsule_is_detected_accurately_across_resolutions() {
        for (w, h) in [(640, 360), (800, 450), (1024, 576), (1280, 720), (1920, 1080)] {
            let pad = draw_outlined_capsule(w, h, true, false);
            assert_eq!(
                detect_promotion_road_control_mode(Some((&pad, w, h))),
                ControlMode::PlayerPad,
                "promotion detector left pad at {w}x{h}"
            );
            assert_eq!(
                detect_control_mode(Some((&pad, w, h))),
                ControlMode::PlayerPad,
                "generic detector must not flip outlined capsule to AiAgent at {w}x{h}"
            );

            let ai = draw_outlined_capsule(w, h, false, true);
            assert_eq!(
                detect_promotion_road_control_mode(Some((&ai, w, h))),
                ControlMode::AiAgent,
                "promotion detector right ai at {w}x{h}"
            );
            assert_eq!(
                detect_control_mode(Some((&ai, w, h))),
                ControlMode::AiAgent,
                "generic detector right ai at {w}x{h}"
            );

            let hollow = draw_outlined_capsule(w, h, false, false);
            assert_eq!(
                detect_control_mode(Some((&hollow, w, h))),
                ControlMode::Unknown,
                "hollow capsule border must stay Unknown at {w}x{h}"
            );
        }
    }
}
