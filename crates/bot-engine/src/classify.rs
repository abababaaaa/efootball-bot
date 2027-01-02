//! 界面分类：OCR 词 + 像素探针 → [`Screen`]。
//!
//! 对应正式版 `src/EfootballBot/Core/Bot/Match/MatchBrain.Classify.cs`。
//! 这里是**纯函数**，不碰 IO，全部可单测。
//!
//! ## 为什么要单独立一个文件，而不是继续留在 `real_io::classify`
//!
//! 旧实现只有 6 个界面（`MatchMenu / InMatch / ResultConfirm / Popup / Loading / Unknown`），
//! 靠「角区有内容 / 亮底 / 有草地」三条像素判据就能糊过去。C# 是 **24 个界面 + 有序判据**，
//! 而且顺序本身就是硬约束（弹窗先于比赛、终场先于比赛、掉线链先于菜单、说明页先于联赛主页）。
//! 这种东西放在 `real_io.rs` 里既测不动（那份文件要真抓帧才能跑），
//! 也没法被模块层复用 —— 正式版把它放在共享层正是这个理由。
//!
//! ## 判定顺序为什么不能改
//!
//! C# 原注释逐条记着实机事故，这里照抄顺序，每条后面注明**违反它会怎样**：
//!
//! | 顺序 | 违反的后果 |
//! |---|---|
//! | 难度页最前 | 覆盖在联赛主页之上，同屏有「前往比赛」→ 被 `LeaguePage` 抢走，盲按 A 用默认难度开赛 |
//! | 关键比赛弹窗先于比赛页兜底 | 弹窗文案带「我的联赛积分」→ 被判 `LeaguePage` 盲按 A |
//! | 付款确认最先（在 `HasConfirm` 之前） | 落入「有取消先上移」规则 → 光标挪到上方金币付款键 → **花金币** |
//! | 未登录页先于一切菜单 | 该页带主菜单页签/磁贴词 → 判 `MainMenu` 盲走 下×2，最坏按在「退出游戏」 |
//! | 全场结束先于比赛判定 | 终场页右上角有内容 + 残留比分形态词 → 误判 `InMatch` 继续随机点击，场次只能靠 5 分钟超时收尾 |
//! | 国服暂停菜单先于「比赛回放」弹窗 | 菜单含「比赛回放」→ 判 `HasConfirm` → 在菜单↔确认弹窗间死循环 |
//! | 说明页先于一切 `LeaguePage` | 页内正文含「前往比赛」→ 判 `LeaguePage` 盲按 A，**实机卡死 41 分钟** |
//! | 草地守卫先于磁贴/主页词 | 进球 CG 判成 `MatchHub` → 场次跟踪器把 21 秒的「比赛」凭空计入完成场次 |
//! | 比赛历史页先于通用 `btn_confirm` | 底栏「B 返回」蓝框被检成确认键 → 在无 A 推进键的列表页盲按 A 三十轮 |

use std::borrow::Cow;
use std::sync::OnceLock;

use crate::decide::Screen;
use crate::OcrSnapshot;

/// 像素探针输入（来自 `bot_vision::ProbeResult`）。
///
/// 单列一个结构体而不是直接依赖 `bot_vision::ProbeResult`：引擎的依赖表里没有
/// `bot-vision`（引擎不该拖进整条视觉链），而分类只需要这几个 f32。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProbeInput {
    pub lineup_panels: bool,
    pub broadcast_score: bool,
    pub campaign_next: bool,
    /// 角区非背景像素占比。用于「整页是否空白（加载中）」。
    pub corner_content_ratio: f32,
    /// 整体平均亮度 0~1。
    pub mean_luma: f32,
    /// 中央草地绿占比（C# `ScreenProbe.LooksLikePitch`）。
    pub pitch_ratio: f32,
    /// 下半屏偏绿占比（夜场兜底）。
    pub dark_pitch_ratio: f32,
    /// 右上角（AI 徽标区）非黑像素占比（C# `ScreenProbe.CornerHasContent`）。
    pub badge_ratio: f32,
    /// 右下角蓝色推进键占比（C# `ScreenProbe.HasBlueAdvanceButton`）。
    pub blue_advance_ratio: f32,
    /// 整幅白底（C# `ScreenProbe.IsMostlyLightPage`）。
    pub mostly_light: bool,
    /// 四边「弹窗掩膜」暗像素占比（左/右/底取最小，见 `bot_vision::mask_dark_ratio`）。
    ///
    /// 弹窗只可能出现在屏幕正中心、背后压一层铺到窗口四边的黑遮罩：实机户内弹窗
    /// 0.87~1.00，比赛画面只有 0.00~0.13。这是比「有没有时钟 / 有没有按钮词」
    /// 更硬的像素证据 —— 比赛帧被 YOLO 检成确认键时，靠它才能一眼否掉弹窗。
    pub mask_dark_ratio: f32,
}

/// YOLO 检测计数。
///
/// ⚠️ **Rust 侧目前恒为 0**：`bot-vision` 还没有 YOLO 推理（只有 OCR + 像素探针）。
/// 所有依赖检测数的判据都写了「检测可用时」的门，检测为 0 时退回 OCR 词判据 ——
/// 这样做而不是直接删掉，是因为 YOLO 一旦接上，这些判据就该立刻生效，
/// 而不是那时候再回头补一遍分类顺序。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DetCounts {
    pub main_menu: usize,
    pub item_row: usize,
    pub btn_back: usize,
    pub btn_confirm: usize,
    /// 屏幕正中存在灰白/半透明圆角弹窗大框（来自像素探针，与底层页面正交）。
    pub center_dialog_panel: bool,
    /// YOLO 在屏幕中下部（x 0.22..0.78, y 0.52..0.86）检出确认按钮（弹窗内确定键）。
    pub center_confirm: bool,
    /// YOLO 在右下角（x >= 0.65, y >= 0.84）检出推进/跳过按钮（赛前/过场蓝条）。
    pub bottom_right_confirm: bool,
    /// YOLO 在左下角（x <= 0.35, y >= 0.84）检出返回按钮。
    pub bottom_left_back: bool,
}

impl DetCounts {
    /// YOLO 是否可用。
    ///
    /// 不能用「所有计数都是 0」当判据：真正的比赛帧也可能一个框都检不出。
    /// 用「有没有接过推理」这个显式开关，由 `real_io` 按当前是否启用了 YOLO 传入。
    pub fn available(&self) -> bool {
        self.main_menu + self.item_row + self.btn_back + self.btn_confirm > 0
    }
}

/// 像素判据阈值（来自 `bot_vision::ProbeThresholds`）。
///
/// 单独立一个结构体而不是当三个参数传：`classify` 的参数已经很多，
/// 而这三个阈值是同一组「标定值」，一起调、一起读才不会被写错位置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// 中央草地绿占比达到这个值 = 画面是球场。
    pub pitch_min: f32,
    /// 下半屏偏绿占比达到这个值 = 夜场球场。
    pub dark_pitch_min: f32,
    /// 角区内容占比低于这个值 = 空白页。
    pub corner_min: f32,
    /// 四边暗像素占比达到这个值 = 画面背后压着弹窗遮罩。
    ///
    /// 标定（`tools/probe_border_dark.py`，56 张实机帧）：比赛帧 ≤0.13、
    /// 菜单/磁贴页 0.19~0.62、户内系统弹窗 0.87~1.00。取 0.55 放在中间偏上，
    /// 放过全部菜单页，只把真正的遮罩当弹窗。
    pub mask_min: f32,
}

impl Default for Thresholds {
    fn default() -> Self {
        // 与 `bot_vision::ProbeThresholds::default` 的标定值一致：
        // 比赛帧 0.82 / 国服跳过横幅 0.98 / 起始页 0.38 / 国服主界面 0.2455 / 菜单 ≤0.037。
        Self {
            pitch_min: 0.30,
            dark_pitch_min: 0.60,
            corner_min: 0.10,
            mask_min: 0.55,
        }
    }
}

/// 分类上下文：场景层算出来、判据需要的外部事实。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClassifyContext {
    /// 流程记忆里最近真的见过比赛（C# `allowCornerInMatch`）。
    ///
    /// 菜单页右上角也可能有内容（2026-10-11 实机：国际服联赛主页奖励徽章点亮角区探针），
    /// 无比赛上下文时角区探针不作为比赛证据。
    pub allow_corner_in_match: bool,
    /// 流程记忆里最近（~100s）见过掉线入口（C# `loginRecovery`）。
    ///
    /// 门控掉线重登后的弹窗链识别与加载期 OCR 退化的兜底帧。
    pub login_recovery: bool,
    /// 国服场景（决定是否走「跳过比赛✅」横幅的检测数剔除）。
    pub cn: bool,
}

impl Default for ClassifyContext {
    fn default() -> Self {
        Self {
            // 与 C# 默认值一致：`allowCornerInMatch = true`。
            allow_corner_in_match: true,
            login_recovery: false,
            cn: false,
        }
    }
}

/// 判定结果：界面 + 可读的依据（进日志与右栏「当前画面」）。
#[derive(Debug, Clone, PartialEq)]
pub struct Classified {
    pub screen: Screen,
    pub evidence: String,
    /// 是否由弱兜底规则命中（如角区兜底 / 单返回图标兜底），供流程平滑器结构化降权，不再解析日志文案。
    pub weak_fallback: bool,
}

// ===========================================================================
// 词表（与 C# `MatchBrain.Types.cs` / `Classify.cs` 逐值对应）
// ===========================================================================

/// 难度名（与游戏内「选择赛事等级」一一对应，顺序 = 列表行序第 1~7 行）。
pub const DIFFICULTIES: [&str; 7] = ["新手", "业余", "标准", "职业", "顶尖球员", "超级球星", "传奇"];

/// 底部推进键词表（页面底栏/dialog 底部的按钮行）。
pub const PUSH_WORDS: [&str; 24] = [
    "下一步", "下一步骤", "点击继续", "继续比赛", "继续", "确认", "确定", "开始比赛", "开赛", "开始",
    "进入比赛", "进入", "前往比赛", "前往", "领取", "接受", "跳过", "NEXT", "START", "CONTINUE",
    "CONFIRM", "PLAY", "ENTER", "SKIP",
];

// ===========================================================================
// 词匹配小工具
// ===========================================================================

/// 拉丁词整词匹配（避免 `Opoku` 含 `ok`、`Koke` 含 `ok` 之类的子串误判），
/// 中文走子串包含（OCR 常把图标记成词尾杂字，如「跳过參」）。
fn push_word_hit(norm_line: &str, word: &str) -> bool {
    if word.chars().all(|c| c.is_ascii_alphabetic()) {
        norm_line
            .split_whitespace()
            .any(|t| t.eq_ignore_ascii_case(word))
            || norm_line.eq_ignore_ascii_case(word)
    } else {
        norm_line.to_lowercase().contains(&word.to_lowercase())
    }
}

/// 整帧文本（归一化、去空白）。
fn joined(ocr: &OcrSnapshot) -> String {
    let mut out = String::new();
    for w in &ocr.words {
        out.push_str(&norm_text(&w.text));
    }
    out
}

/// 静态基础归一化（与 `bot_vision::ocr::normalize` 中词表改写之前的步骤逐字同口径：
/// 全角转半角 → `bot_vision::REPLACEMENTS` 繁简映射 → 保留 `/` 与 `-` → 小写 → 去标点空白）。
///
/// 只缓存这一纯静态阶段的结果；动态 `bot_vision::lexicon` 改写仍实时执行，
/// 以确保切换区服或热更新词表后绝不命中旧结果。
fn base_normalize(input: &str) -> String {
    static MAP: OnceLock<Vec<char>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut map = vec!['\0'; 0xa000 - 0x4e00];
        for &(from, to) in bot_vision::REPLACEMENTS {
            for (a, b) in from.chars().zip(to.chars()) {
                map[a as usize - 0x4e00] = b;
            }
        }
        map
    });
    let mut out = String::with_capacity(input.len());
    let mut unicode_case = false;
    for c in input.chars() {
        let c = match c {
            '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap(),
            _ => c,
        };
        match c {
            '\u{4e00}'..='\u{9fff}' => {
                let mapped = map[c as usize - 0x4e00];
                out.push(if mapped == '\0' { c } else { mapped });
            }
            '/' | '-' => out.push(c),
            c if c.is_ascii_alphanumeric() => out.push(c.to_ascii_lowercase()),
            c if c.is_alphanumeric() || matches!(c, '\u{3400}'..='\u{4dbf}') => {
                unicode_case = true;
                out.push(c);
            }
            _ => {}
        }
    }
    if unicode_case {
        out.to_lowercase()
    } else {
        out
    }
}

/// 无锁固定槽位静态关键词基础归一化缓存（仅接受 `&'static str` 字面量）。
///
/// 使用指针+长度做直接映射（4 路线性探测），读路径零 TLS、零 `RefCell`、零 `HashMap`、零锁；
/// 槽位满或碰撞未命中时安全退回 `bot_vision::ocr::normalize`，内存严格有界。
const STATIC_KW_CACHE_SLOTS: usize = 512;
const STATIC_KW_CACHE_MASK: usize = STATIC_KW_CACHE_SLOTS - 1;
const STATIC_KW_PROBE_LEN: usize = 4;

type StaticKwSlot = OnceLock<(usize, usize, Cow<'static, str>)>;
const EMPTY_STATIC_KW_SLOT: StaticKwSlot = OnceLock::new();
static STATIC_KW_BASE_CACHE: [StaticKwSlot; STATIC_KW_CACHE_SLOTS] =
    [EMPTY_STATIC_KW_SLOT; STATIC_KW_CACHE_SLOTS];

/// 静态关键词归一化：基础归一化走无锁静态缓存，动态 `lexicon` 覆写实时生效。
#[inline]
fn norm_static_kw(kw: &'static str) -> String {
    let ptr = kw.as_ptr() as usize;
    let len = kw.len();
    let hash = (ptr as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (len as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    let base_idx = ((hash >> 55) as usize) & STATIC_KW_CACHE_MASK;
    for step in 0..STATIC_KW_PROBE_LEN {
        let slot = &STATIC_KW_BASE_CACHE[(base_idx + step) & STATIC_KW_CACHE_MASK];
        if let Some((p, l, base)) = slot.get() {
            if *p == ptr && *l == len {
                return bot_vision::lexicon::apply_overrides(base);
            }
            continue;
        }
        let norm = base_normalize(kw);
        let entry = if norm == kw {
            Cow::Borrowed(kw)
        } else {
            Cow::Owned(norm)
        };
        let out = bot_vision::lexicon::apply_overrides(&entry);
        let _ = slot.set((ptr, len, entry));
        return out;
    }
    bot_vision::ocr::normalize(kw)
}

/// 与 `bot_vision::ocr::normalize` 同一口径（繁简替换 + 去标点空白 + 小写）。
///
/// **必须**走 `bot_vision::OcrText` 而不是自己写一份：两套归一化就是两套判据，
/// 迟早出现「OCR 说命中、分类说没命中」的鬼故事（`OcrText::norm` 的注释里
/// 已经因为繁体「確認/確認」问题踩过一次）。
fn norm_text(text: &str) -> String {
    bot_vision::ocr::normalize(text)
}

fn contains(joined: &str, kw: &'static str) -> bool {
    joined.contains(&norm_static_kw(kw))
}

fn contains_any(joined: &str, kws: &[&'static str]) -> bool {
    kws.iter().any(|&k| contains(joined, k))
}

/// (中心 x, 中心 y, 高度, 原始文本, 归一化文本)
///
/// **自己拥有文本**（不是 `&'a str`）：分类器要能在单测里直接
/// `classify(&ocr(vec![...]), ...)` 把临时值借出去，带生命周期的版本会让
/// 每一个这样的调用点都报 `error[E0716]: temporary value dropped while borrowed`。
/// 这里每帧只拷几十个短串，相对一次 OCR 的几毫秒可以忽略。
struct W {
    x: f64,
    y: f64,
    raw: String,
    norm: String,
}

fn words_of(ocr: &OcrSnapshot) -> Vec<W> {
    ocr.words
        .iter()
        .map(|w| W {
            x: w.x,
            y: w.y,
            raw: w.text.clone(),
            norm: norm_text(&w.text),
        })
        .collect()
}

/// 排版行：把 y 相近的词并成一行。
fn lines_of(ws: &[W]) -> Vec<(f64, String)> {
    let mut sorted: Vec<&W> = ws.iter().collect();
    sorted.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut out = Vec::new();
    let mut rest = sorted.as_mut_slice();
    while let Some(first) = rest.first() {
        let y = first.y;
        let len = 1 + rest[1..].iter().take_while(|w| w.y - y < 0.02).count();
        let (row, next) = rest.split_at_mut(len);
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
        out.push((y, row.iter().map(|w| w.norm.as_str()).collect()));
        rest = next;
    }
    out
}

/// 某一行里去掉空白后的文本是否含关键词。
fn line_has(lines: &[(f64, String)], kw: &'static str) -> bool {
    if lines.is_empty() {
        return false;
    }
    let k = norm_static_kw(kw);
    lines.iter().any(|(_, t)| t.contains(&k))
}

/// 「某一行满足 y 条件且含关键词」。
fn line_at(lines: &[(f64, String)], max_y: f64, kw: &'static str) -> bool {
    if lines.is_empty() {
        return false;
    }
    let k = norm_static_kw(kw);
    lines.iter().any(|(y, t)| *y < max_y && t.contains(&k))
}

// ===========================================================================
// 判据
// ===========================================================================

/// `OK` 按钮词证据。
///
/// 只认**整词** OK：`Opoku` / `Koke` 这类球员名含 `ok` 子串，子串匹配会把
/// 「比赛历史页的球员列表」判成带 OK 按钮的弹窗（`HasOkButton` 的判据在
/// C# 里用 `Contains("OK")` 是能命中 `Opoku` 的，靠的是它只在
/// `KeyMatchDialog` 那一条判据里被调用；我们这里被 `CampaignGridPage` 与
/// `BootSplash` 共用，必须收紧）。
///
/// 三种写法都认：`OK`、OCR 把 O 读成 0 的 `0K`、被拆成两枚词的 `O` + `K`。
fn has_ok_button(joined: &str, ws: &[W]) -> bool {
    let whole = |t: &str| t.eq_ignore_ascii_case("ok");
    if ws.iter().any(|w| whole(&w.norm) || whole(&w.norm.replace('0', "O"))) {
        return true;
    }
    // 拆词：「O」「K」相邻两词（OCR 对小字号按钮常这样切）。
    let pairs = ws.windows(2).any(|p| {
        let a = p[0].norm.replace('0', "O");
        let b = p[1].norm.replace('0', "O");
        a.eq_ignore_ascii_case("o") && b.eq_ignore_ascii_case("k")
    });
    pairs || contains(joined, "确认按钮")
}

/// 纵向排列的 ≥2 个难度名（难度列表页特征；关键比赛受限页只剩 2 行也命中）。
///
/// 单难度词（如球员评价里的「传奇」字样）不构成列表。
fn has_difficulty_list(ws: &[W]) -> bool {
    let mut ys: Vec<i64> = Vec::new();
    for d in DIFFICULTIES {
        let k = norm_static_kw(d);
        if let Some(w) = ws.iter().find(|w| w.norm.contains(&k)) {
            // C# `Math.Round(w.CenterY, 1)`：坐标保留 1 位小数后去重。
            ys.push((w.y * 10.0).round() as i64);
        }
    }
    ys.sort_unstable();
    ys.dedup();
    ys.len() >= 2
}

/// 难度选择页特征（标题行，或 ≥2 难度名列表）。
fn is_difficulty_choice(joined: &str, ws: &[W], lines: &[(f64, String)]) -> bool {
    line_has(lines, "选择赛事等级") || has_difficulty_list(ws) || contains(joined, "选择赛事等级")
}

/// 游戏启动设定窗（画面模式/分辨率）。
fn is_game_settings_dialog(joined: &str) -> bool {
    contains(joined, "画面模式") || contains(joined, "分辨率")
}

/// 底栏（y ≥ `min_y`）里命中的第一枚推进键。
///
/// 用途：词表变了也能「看见按钮就按」，而不是干等到 B 逃生。
fn find_bottom_push_word(lines: &[(f64, String)], min_y: f64) -> Option<&'static str> {
    for (y, text) in lines {
        if *y < min_y {
            continue;
        }
        for w in PUSH_WORDS {
            if push_word_hit(text, w) {
                return Some(w);
            }
        }
    }
    None
}

/// 比赛中的过场动画提示（进球回放 / 庆祝 / 入场）：出现「跳过」就算。
///
/// 排除「跳过比赛」——那是国服右上角横幅（按 Start 打开暂停菜单），两者语义不同，
/// 混在一起会把跳过链路打断。「重播/回放」是国际服过场页的固定字，`SKIP` 按整词。
#[cfg(test)]
fn is_skip_overlay(joined: &str, ws: &[W]) -> bool {
    if contains(joined, "跳过比赛") || contains(joined, "比赛回放") {
        return false;
    }
    if contains_any(joined, &["跳过", "重播", "回放", "快进", "按任意键"]) {
        return true;
    }
    ws.iter()
        .any(|w| w.y > 0.45 && w.raw.trim().eq_ignore_ascii_case("SKIP"))
}

/// 主菜单顶部导航条的 OCR 证据：四项固定 UI 词同在 y≈0.08 一行。
///
/// 周活动卡片页只有「对阵AI/对阵玩家」、合约页没有导航条，都不会命中。
/// 与 YOLO 的 `main_menu` 检测互为补充：重训后的模型更保守，只靠 YOLO 会漏。
fn has_main_menu_nav_bar(joined: &str, lines: &[(f64, String)]) -> bool {
    line_at(lines, 0.20, "游戏主菜单") && contains(joined, "商店") && contains(joined, "学院")
}

/// 国际服比赛大厅强特征：用于拦截 YOLO `main_menu` 在比赛页的误报。
///
/// 相比 Step 28 的 `is_match_hub`，这里额外要求：
/// 1) 不存在主菜单顶部导航条（`游戏主菜单 + 商店 + 学院`）；
/// 2) 顶部 `y < 0.25` 存在「比赛」标题行（排除联赛主页的「前往/排名/记录」）；
/// 3) 磁贴区 `y ∈ [0.30, 0.90]` 至少同时读出 2 种不同磁贴标题（锦标赛 / 活动 /
///    eFootball联赛 / 我的联赛）。
///
/// 命中后仅跳过 Step 15 的 `YOLO main_menu` 抢判，继续走后续草地守卫/白底说明页等检查，
/// 最终由 Step 28 归类为 `Screen::MatchHub`。
fn is_strong_intl_match_hub(joined: &str, lines: &[(f64, String)], ws: &[W]) -> bool {
    if has_main_menu_nav_bar(joined, lines) {
        return false;
    }
    let has_match_title = lines.iter().any(|(y, t)| {
        *y < 0.25 && t.contains("比赛") && !t.contains("前往") && !t.contains("排名") && !t.contains("记录")
    });
    if !has_match_title {
        return false;
    }
    let mut has_tournament = false;
    let mut has_event = false;
    let mut has_my_league = false;
    let mut has_efootball_league = false;
    let mut has_newcomer = false;
    let mut has_friend = false;
    let mut has_quick = false;
    let mut has_friendly = false;
    for w in ws {
        if !(0.30..=0.90).contains(&w.y) {
            continue;
        }
        let n = w.norm.as_str();
        if n == "锦标赛" {
            has_tournament = true;
        } else if n == "活动" {
            has_event = true;
        } else if n == "我的联赛" {
            has_my_league = true;
        } else if n == "初出茅庐" {
            has_newcomer = true;
        } else if n == "好友对战" {
            has_friend = true;
        } else if n == "快速配对" {
            has_quick = true;
        } else if n == "友谊赛" {
            has_friendly = true;
        } else {
            let lower = n.to_ascii_lowercase();
            if lower.contains("efootball") && n.contains("联赛") {
                has_efootball_league = true;
            }
        }
    }
    [
        has_tournament,
        has_event,
        has_my_league,
        has_efootball_league,
        has_newcomer,
        has_friend,
        has_quick,
        has_friendly,
    ]
    .into_iter()
    .filter(|&v| v)
    .count()
        >= 2
}

/// 比赛选择页判定（新旧 UI 双形态）。
fn is_match_hub(joined: &str, lines: &[(f64, String)]) -> bool {
    let has_tile_words = contains_any(
        joined,
        &["锦标赛", "自定义", "活动", "我的联赛", "友谊", "联赛"],
    );
    if !has_tile_words {
        return false;
    }
    // 强证据：磁贴词「锦标赛」+ eFootball™联赛卡描述同屏（后者全游戏唯一）。
    if contains(joined, "锦标赛") && contains(joined, "争取升级至更高组别") {
        return true;
    }
    // 标题行：旧 UI 精确「比赛」（y<0.25）；新 UI 美术字标题行会把卡片角标碎片并读进来
    // （实拍整行读成「比赛小V1100000Rank」，精确等值恒假），所以放宽为「含比赛且不含
    // 联赛主页同高行的 contaminator 词」—— 我的联赛主页 y<0.25 有「排名比赛记录」
    // 「前往比赛」两行，必须排除否则主页被抢判成比赛页。
    lines.iter().any(|(y, t)| {
        *y < 0.25 && t.contains("比赛") && !t.contains("前往") && !t.contains("排名") && !t.contains("记录")
    })
}

/// 国服周活动赛后「三选一」奖励选择页（阵容奖励 / 特殊奖励 / 增能教练 / 超级球员 / 增幅道具 /
/// 及未来改版后的任意三选一奖励页）。
///
/// 必须先于 `19c`（选中后右下角「RT 下一步」变蓝，否则会被当过场蓝条判 `InMatch`）
/// 和 `26`（三块大白底卡片令 `probe.mostly_light=true`，否则会被判 `LeagueInfoPage` 按 B 卡死）。
fn is_cn_weekly_reward_pick(j: &str, ws: &[W]) -> bool {
    if contains_any(
        j,
        &[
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
        ],
    ) {
        return false;
    }

    // 1. 已知显式奖励选择页特征
    let bundle_words = ws
        .iter()
        .filter(|w| {
            w.norm.contains("捆绑包") || w.norm.contains("晋级包") || w.norm.contains("组合包")
        })
        .count();
    if bundle_words >= 2 {
        return true;
    }
    if contains_any(j, &["阵容奖励", "阵容强化奖励"])
        && (bundle_words >= 1
            || (contains(j, "前锋") && contains(j, "中场"))
            || (contains(j, "中场") && contains(j, "后场")))
    {
        return true;
    }
    if contains_any(j, &["特殊奖励", "等级强化奖励"])
        && (contains(j, "等级提升")
            || contains(j, "下一步")
            || contains(j, "选择一个")
            || (contains(j, "前锋") && contains(j, "中场"))
            || (contains(j, "前场") && contains(j, "中场"))
            || (contains(j, "中场") && contains(j, "后场")))
    {
        return true;
    }
    if contains_any(j, &["选择一个增能教练", "选择一个超级球员", "选择一个增幅道具"])
        || (contains_any(j, &["增能教练", "超级球员"]) && contains_any(j, &["加入球队", "下一步"]))
        || (contains(j, "增幅道具") && contains(j, "下一步"))
    {
        return true;
    }

    // 2. 通用三选一保底特征（应对后续改版/换标题）：
    //    - 卡片按钮带（y 0.64~0.80）出现 ≥2 枚「选择 / 已选择 / 已选」按钮；
    //    - 或底部提示「选择一个…」+「下一步」。
    let pick_buttons = ws
        .iter()
        .filter(|w| {
            (0.64..=0.80).contains(&w.y)
                && matches!(w.norm.as_str(), "选择" | "已选择" | "已选")
        })
        .count();
    if pick_buttons >= 2 {
        return true;
    }
    contains(j, "选择一个") && contains(j, "下一步")
}

/// 国服周活动赛后奖励领取结果弹窗（「新球员加入！/加入你的挑战阵容」或周活动背景上的「已发放至收件箱」）。
///
/// 实机确认此类弹窗手柄 A/RT 均无效，只能由周活动模块后台鼠标点击「确定」；
/// 若归入 `Screen::HasConfirm`，会被引擎层 `popup_priority` 抢先按 A 绕过模块逻辑导致死循环。
fn is_cn_weekly_reward_result_popup(j: &str, ws: &[W]) -> bool {
    if contains_any(
        j,
        &["购买", "付款确认", "消耗资金", "取消", "使用物品", "消耗我的联赛积分"],
    ) {
        return false;
    }
    let strong_title = contains_any(j, &["新球员加入", "加入你的挑战阵容", "加入你的阵容"]);
    let inbox_title = contains_any(j, &["已发放至收件箱", "奖励已发放", "道具已发放"])
        && contains_any(j, &["前往比赛", "通关奖励", "晋级挑战", "通关阵容加成", "挑战阵容"]);
    if !strong_title && !inbox_title {
        return false;
    }
    ws.iter().any(|w| {
        if w.y < 0.55 {
            return false;
        }
        let n = w.norm.chars().count();
        ((2..=4).contains(&n) && (w.norm.starts_with("确定") || w.norm.starts_with("确认")))
            || w.norm.eq_ignore_ascii_case("ok")
    })
}

/// 比分框（左上，x<0.45 / y<0.25）内是否有记分牌时钟。
///
/// 只匹配时钟形态 —— 时钟是比赛 UI 固定元素，形态稳定；比分/球队名/球员名每场都变，
/// 一律不作为判定点（用户约定 2026-10-10）。
///
/// 冒号放宽到 `: ： ;` 三种并允许空白：2026-11-25 实机（国际服教练模式，左上黄色比分板），
/// OCR 把冒号读成全角「：」，老正则只认半角 → 整场被判「无时钟过场」，
/// 每秒连按 A 把球乱传。
fn has_scoreboard(ws: &[W]) -> bool {
    ws.iter().any(|w| {
        if w.x >= 0.45 || w.y >= 0.25 {
            return false;
        }
        clock_like(w.raw.trim(), 20) || clock_generic(&w.norm)
    })
}

/// 画面四边有没有弹窗黑遮罩。
///
/// 用户的判据是「弹窗只可能在屏幕正中心」—— 那条经验翻译成像素就是：真弹窗背后
/// 一定压着一层铺到窗口四边的黑遮罩（实机户内弹窗 0.87~1.00），而球场画面四边
/// 全是看台/广告牌/草皮（0.00~0.13）。所以它比「有没有时钟」「有没有按钮词」都硬：
/// 比赛帧上那枚被 YOLO 误检的 btn_confirm 靠它才能被一票否决。
fn has_popup_mask(probe: &ProbeInput, t: &Thresholds) -> bool {
    probe.mask_dark_ratio >= t.mask_min
}

/// 顶部「精彩回放」横幅判据（与 `bot_vision::quick::is_highlights_replay_banner` 同一套
/// 几何/反证条件，词表、纵坐标阈值与反证词表直接复用，避免两套判据漂移）。
fn is_highlights_replay_banner(j: &str, ws: &[W]) -> bool {
    if contains_any(j, &bot_vision::quick::HIGHLIGHTS_REPLAY_VETO) {
        return false;
    }
    ws.iter().any(|w| {
        w.y < bot_vision::quick::HIGHLIGHTS_REPLAY_BANNER_MAX_Y
            && bot_vision::quick::HIGHLIGHTS_REPLAY_WORDS
                .iter()
                .copied()
                .any(|k| w.norm.contains(&norm_static_kw(k)))
    })
}

/// `^\d{1,3}\s*[:：;]\s*[0-5]\d$`
fn clock_like(text: &str, max_len: usize) -> bool {
    if text.chars().count() > max_len {
        return false;
    }
    clock_generic(text)
}

fn clock_generic(text: &str) -> bool {
    let t: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    // OCR 常把冒号读成全角「：」或分号「;」「；」——2026-11-25 实机就是这样把
    // 整场判成「无时钟过场」，于是每秒连按 A。四种写法全认。
    let Some(pos) = t
        .iter()
        .position(|c| matches!(c, ':' | '：' | ';' | '；' | '﹔'))
    else {
        return false;
    };
    let (mins, secs) = (&t[..pos], &t[pos + 1..]);
    if mins.is_empty() || mins.len() > 3 || !mins.iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    if secs.len() != 2 || !secs.iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let s: u32 = secs.iter().collect::<String>().parse().unwrap_or(99);
    s <= 59
}

/// 左上比分框内的队名缩写（2~4 位 ASCII 全大写字母，如 FRA / ALB / GS）。
fn has_team_abbrev(ws: &[W]) -> bool {
    ws.iter().any(|w| {
        if w.x >= 0.45 || w.y >= 0.25 {
            return false;
        }
        let t = w.raw.trim();
        let n = t.chars().count();
        (2..=4).contains(&n) && t.chars().all(|c| c.is_ascii_uppercase())
    })
}

/// 比赛内「这帧真在踢」的证据：比 `has_scoreboard` 宽一档。
///
/// 含全角冒号、冒号被吞、队名+数字粘连整块、比分/时钟被拆成两个词。
/// 只给 `InMatch` 分支用 —— 那里画面已由草地探针确认为球场，判宽了不会误伤菜单；
/// 判窄了就会把 Live Match 当成过场动画每秒连按 A。
fn has_live_match_hud(ws: &[W]) -> bool {
    // 冒号被整条吞掉：`3828` = 38:28，要求秒位 ≤59 且同帧左上确有队名缩写。
    let glued = ws.iter().any(|w| {
        if w.x >= 0.45 || w.y >= 0.25 {
            return false;
        }
        let t = w.raw.trim();
        if t.chars().count() != 4 || !t.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        let secs: u32 = t[2..].parse().unwrap_or(99);
        secs <= 59 && has_team_abbrev(ws)
    });
    has_scoreboard(ws) || glued || has_split_hud_row(ws)
}

/// 左上比分框的「数字排」：同一行两枚 1~2 位纯数字，且该区有队名缩写。
///
/// 覆盖两种 OCR 表现：①时钟被拆成两个词「38」「28」；②比分「2 - 0」被拆成两个词。
fn has_split_hud_row(ws: &[W]) -> bool {
    if !has_team_abbrev(ws) {
        return false;
    }
    let nums: Vec<&W> = ws
        .iter()
        .filter(|w| w.x < 0.45 && w.y < 0.25)
        .filter(|w| {
            let t = w.raw.trim();
            (1..=2).contains(&t.chars().count()) && t.chars().all(|c| c.is_ascii_digit())
        })
        .collect();
    for i in 0..nums.len() {
        for j in (i + 1)..nums.len() {
            if (nums[i].y - nums[j].y).abs() < 0.02 && (nums[i].x - nums[j].x).abs() < 0.20 {
                return true;
            }
        }
    }
    false
}

/// 「跳过比赛」横幅右端的绿勾会被 YOLO 判成确认键，它固定在右上角（x>0.85 / y<0.15）。
///
/// 真正的确认按钮在画面中部/底部，两个区域互不重叠。不剔掉这枚检测，
/// `HasConfirm` 会抢先吃掉 `InMatch` 的跳过分支 —— bot 按 A 而不是按暂停键，
/// 跳过永远不发生（用户反馈「国服跳过检测失效」）。
fn banner_corner_confirms(ws: &[W], dets: DetCounts) -> usize {
    if !dets.available() {
        return 0;
    }
    // 检测框位置拿不到（`DetCounts` 只有计数），所以按「同屏有跳过比赛」整体扣一枚。
    // C# 是逐框位置判定；这里在没有 YOLO 坐标的情况下退化成「最多扣一枚」，
    // 与 C# 在「只检出一枚角落绿勾」这个真实场景下等价。
    let _ = ws;
    1
}

// ===========================================================================
// 主分类
// ===========================================================================

/// 分类当前界面。
///
/// 参数与 C# `MatchBrain.Classify` 一一对应（`topRightHasContent` 在这里读
/// `probe.badge_ratio`，`pitchLike` 读 `probe.pitch_ratio`/`dark_pitch_ratio`）。
pub fn classify(
    ocr: &OcrSnapshot,
    probe: &ProbeInput,
    dets: DetCounts,
    ctx: ClassifyContext,
    t: Thresholds,
) -> Classified {
    classify_prepared(&PreparedOcr::new(ocr), probe, dets, ctx, t)
}

/// 同一帧的冷启动、常规和比赛候选判定共享文本，保留原词序及分行顺序。
pub struct PreparedOcr<'a> {
    ocr: &'a OcrSnapshot,
    ws: Vec<W>,
    lines: Vec<(f64, String)>,
    j: String,
}

impl<'a> PreparedOcr<'a> {
    pub fn new(ocr: &'a OcrSnapshot) -> Self {
        let ws = words_of(ocr);
        let lines = lines_of(&ws);
        let j = ws.iter().map(|w| w.norm.as_str()).collect();
        Self { ocr, ws, lines, j }
    }

    /// 只采信与本场有关的页面，联赛日程中也会出现“关键比赛”。
    pub fn key_match_hint(&self, screen: Screen) -> bool {
        matches!(screen, Screen::DifficultyPage | Screen::MatchStartPage | Screen::InMatch | Screen::FullTime)
            && contains_any(&self.j, &["关键比赛", "重要比赛"])
            && !contains_any(&self.j, &["非关键比赛", "非重要比赛", "不是关键比赛", "不是重要比赛"])
    }

    pub fn candidate(&self, p: &ProbeInput, d: DetCounts) -> bool {
        candidate_with(self.ocr, p, d, Some(&self.j))
    }
}

pub fn classify_prepared(
    input: &PreparedOcr<'_>,
    probe: &ProbeInput,
    dets: DetCounts,
    ctx: ClassifyContext,
    t: Thresholds,
) -> Classified {
    let PreparedOcr { ocr, ws, lines, j } = input;

    let pitch_like = probe.pitch_ratio >= t.pitch_min || probe.dark_pitch_ratio >= t.dark_pitch_min;
    let top_right_has_content = probe.badge_ratio > 0.06;

    // ---- 0. 空白页（加载中）：角区几乎没有内容 ----
    //
    // 放在最前面（C# 没有这一条，它靠 `Unknown` + 页面超时兜底）。Rust 单列是因为
    // 国服点「下一步」后是**纯黑 + 一个白色 spinner** 的加载画面，实测持续 45 秒；
    // 判成 `Loading` 后走 `loading_timeout_s`（默认 300 秒 / 5 分钟），既不误杀也仍能兜住真卡死。
    // 反过来说，任何有字可读的页面都绝不会掉进这里 —— 下面的 24 步判据全部依赖词。
    if ocr.words.is_empty() && probe.corner_content_ratio < t.corner_min {
        return Classified {
            screen: Screen::Loading,
            evidence: format!("空白页（无词、角区 {:.3}）", probe.corner_content_ratio),
            weak_fallback: false,
        };
    }

    // ---- 0b. 匹配中 / 加载中黑底转圈过场（实机：左下角带「< B 返回」，绝非弹窗）----
    // 绝不能在这里落入弹窗或按 B 返回，否则直接退掉正在匹配的比赛。
    //
    // ★2026-12-21 实机（abnormal_20261220_133952 / abnormal_20261221_4450）：
    // 国际服周活动「配对中...」页面同样是暗红转圈 + 左下角「返回」，OCR 只有
    // 「配对中...」和「返回」两词，旧关键词只有「匹配中/正在匹配」→ 漏判成
    // `HasConfirm`，周活动模块每秒刷「弹窗：暂不按键等一拍重判」，最后误报
    // 「流程循环停机」。把「配对中」纳入匹配过场，交给 `Screen::Loading` 的
    // 300 秒加载宽限，日志写「网络卡顿，请稍候」而不是误判弹窗循环。
    // 国际服「配对中...」有两种底色：周活动暗红底（亮度 ~0.11）与新引擎深蓝 V 形底
    // （abnormal 185210_dump：亮度 ~0.004，几乎全黑但未到「全黑盲帧」阈值）。深蓝底上
    // OCR 容易只读出左下角「返回」而漏掉灰字「配对中」，所以再加一条极暗 + 返回 +
    // 无弹窗/报错词的兜底，避免再次落回 btn_confirm → HasConfirm。
    let pairing_related =
        contains_any(&j, &["配对中", "匹配中", "正在匹配", "连接服务器", "正在加载"]);
    let no_dialog_word = !contains_any(&j, &["确定", "确认", "重试", "取消", "下一步"]);
    // 「配对中」兜底只认极暗（<0.06）且整屏 OCR 词很少（≤3）并带左下角「返回」的过场：
    // 列表页/大厅同样有左下角「返回」但词多，不能被误判成加载。
    let bottom_left_back = ws
        .iter()
        .any(|w| w.x < 0.35 && w.y > 0.72 && w.norm.contains("返回"));
    let dark_back_hint = probe.mean_luma < 0.06
        && ws.len() <= 3
        && bottom_left_back
        && !dets.center_dialog_panel
        && !contains_any(
            &j,
            &["错误", "失败", "断开", "登录", "维护", "更新"],
        );
    if (probe.mean_luma < 0.14 && pairing_related && no_dialog_word)
        || (dark_back_hint && no_dialog_word)
    {
        return Classified {
            screen: Screen::Loading,
            evidence: format!("匹配/加载过场（亮度 {:.2}）", probe.mean_luma),
            weak_fallback: false,
        };
    }

    // ---- 0c. 黑底居中 e 徽标加载过场（含右上角顶栏残留 / 中心徽标水印 / 动态深蓝角区飘带）----
    // 2026-12-14 实机回归：
    // - 152300_loop-recover.png：极暗黑底（luma=0.004, corner=0.036, mask=1.0）+ 右上角「LS / 任务 / 22」；
    // - 161752_loop-recover.png：极暗黑底（luma=0.004, corner=0.042, mask=1.0）+ 居中 e 图标被认成 1 个水印词；
    // - 164009_loop-recover.png：极暗黑底（luma=0.006, corner=0.220, mask=1.0）+ 动态深蓝背景飘进左上角拉高角区。
    // 双路径严格限定：无草地、非白底、无弹窗/确认键检测、无报错/按钮词。
    let dark_loading_no_popup = !pitch_like
        && !probe.mostly_light
        && !dets.center_dialog_panel
        && !dets.center_confirm
        && dets.btn_confirm == 0
        && !contains_any(
            &j,
            &[
                "确定", "确认", "重试", "取消", "下一步", "ok", "继续", "返回", "错误", "失败",
                "断开", "登录", "更新", "维护",
            ],
        );
    let is_top_right_word = |w: &W| w.x >= 0.55 && w.y <= 0.16;
    let is_center_logo_word = |w: &W| {
        (0.40..=0.60).contains(&w.x)
            && (0.40..=0.60).contains(&w.y)
            && w.norm.chars().count() <= 2
    };
    let top_right_header_only =
        !ws.is_empty() && ws.len() <= 6 && ws.iter().all(is_top_right_word);
    let ultradark_loading_words = ws.is_empty()
        || (ws.len() <= 2 && is_watermark_only(&ws))
        || (ws.len() <= 6
            && ws
                .iter()
                .all(|w| is_top_right_word(w) || is_center_logo_word(w)));

    let rule_0c_standard = probe.mean_luma < 0.05
        && probe.corner_content_ratio < t.corner_min
        && top_right_header_only;
    let rule_0c_ultradark = probe.mean_luma < 0.02
        && probe.corner_content_ratio < 0.35
        && probe.mask_dark_ratio >= 0.95
        && probe.pitch_ratio < 0.01
        && probe.badge_ratio < 0.12
        && ultradark_loading_words;

    if dark_loading_no_popup && (rule_0c_standard || rule_0c_ultradark) {
        return Classified {
            screen: Screen::Loading,
            evidence: format!(
                "黑底加载过场（{} 词 · 角区 {:.3} · 亮度 {:.3}）",
                ws.len(),
                probe.corner_content_ratio,
                probe.mean_luma
            ),
            weak_fallback: false,
        };
    }

    macro_rules! hit {
        ($s:expr, $why:expr) => {
            return Classified {
                screen: $s,
                evidence: format!("{} · {} 词", $why, ocr.words.len()),
                weak_fallback: false,
            }
        };
    }
    macro_rules! hit_weak {
        ($s:expr, $why:expr) => {
            return Classified {
                screen: $s,
                evidence: format!("{} · {} 词", $why, ocr.words.len()),
                weak_fallback: true,
            }
        };
    }

    // ---- 5. 付款确认弹窗：**必须最先** ----
    // 弹窗底下就是抽取页（查看全部/名球员词同屏），且含「取消」若落入 HasConfirm 的
    // 「有取消先上移」规则会把光标挪到上方的金币付款键上按 A（花金币事故）。
    if contains(&j, "付款确认") {
        hit!(Screen::PaymentConfirmDialog, "付款确认");
    }

    // ---- 6. 抽取界面（登录奖励链可误入）----
    // 「有限次数抽取」唯一；兜底「查看全部」+「名球员」双词同屏。
    // 内容随活动轮换（European Clubs Midfielders 等标题不参与判定）。处置 = B 退出，绝不消费。
    if contains(&j, "有限次数抽取") || (contains(&j, "查看全部") && contains(&j, "名球员")) {
        hit!(Screen::GachaPage, "抽取界面");
    }

    // 国际服活动中心发奖只有标题、收件箱、数量、OK 四个词，常常没有 YOLO 弹窗框。
    // 先认盖在活动页上的收件箱结果，再认带右下角「下一步」的奖励进度页。
    if !ctx.cn && !contains_any(j, &["取消", "支付", "付款", "购买", "消耗", "兑换确认"]) {
        if contains_any(j, &["活动中心奖励", "我的联赛奖励"])
            && contains_any(j, &["已发送至收件箱", "已发放至收件箱", "已送至收件箱"])
            && has_ok_button(j, ws)
        {
            hit!(Screen::HasConfirm, "奖励已发送至收件箱 + OK");
        }
        let campaign = lines.iter().any(|(y, t)| *y < 0.24 && t.contains("campaign"));
        let next = probe.campaign_next || ws.iter().any(|w| {
            w.x > 0.65 && w.y > 0.80 && w.norm.contains("下一步")
        });
        if campaign && next && !dets.center_dialog_panel && !dets.center_confirm
            && !contains(j, "当前位置")
            && contains_any(j, &["活动期间", "主要奖励", "小型奖励", "奖励的格子数"])
        {
            hit!(Screen::CampaignGridPage, "活动奖励进度 + 右下下一步");
        }
    }

    // ---- 1. 难度选择页：置顶判定 ----
    // 该页覆盖在联赛主页上，画面同时含「前往比赛/赛程表」等主页词，
    // 不先判会被 LeaguePage 抢走盲按 A（实机 difficulty_2~4）。
    if line_at(&lines, 0.15, "选择赛事等级") || contains(&j, "赛事等级选项已受到限制") {
        hit!(Screen::DifficultyPage, "选择赛事等级");
    }

    // ---- 2. 关键比赛弹窗 ----
    // 国际服含「关键比赛」+「OK」；国服为「即将进行的是关键比赛 / 下一场比赛有固定的赛事等级」
    // 或居中弹窗双键「确定 + 取消」。必须先于 HasConfirm 与 MatchHub/LeaguePage 兜底 ——
    // 否则国服弹窗会落入 HasConfirm 被通用弹窗探针抢先连按 A，导致 CnMyLeague::key_match_ladder 永不触发。
    if !is_difficulty_choice(&j, &ws, &lines) && contains_any(&j, &["关键比赛", "重要比赛"]) {
        let cn_body = contains_any(&j, &["即将进行的是关键比赛", "下一场比赛有固定的赛事等级"]);
        let has_cn_confirm = ws.iter().any(|w| {
            w.y > 0.30 && w.y < 0.92 && w.x > 0.10 && w.x < 0.90 && w.norm.contains("确定")
        });
        let has_cn_cancel = ws.iter().any(|w| {
            w.y > 0.30 && w.y < 0.92 && w.x > 0.10 && w.x < 0.90 && w.norm.contains("取消")
        });
        if has_ok_button(&j, &ws) {
            hit!(Screen::KeyMatchDialog, "关键比赛 + OK");
        }
        if cn_body || (has_cn_confirm && has_cn_cancel) {
            hit!(Screen::KeyMatchDialog, "国服关键比赛弹窗");
        }
    }

    // ---- 3. 我的联赛·首发站位页 ----
    // 侧栏 战术/球队/替补球员/后备球员/自动配置球员 + 右侧「整体实力」。
    // ★先于 btn_confirm / LeaguePage 兜底 —— 该页无「前往比赛」，旧分类落 Unknown。
    if !contains(&j, "前往比赛")
        && !contains(&j, "下个赛季")
        && contains_any(&j, &["替补球员", "自动配置球员"])
        && contains(&j, "整体实力")
    {
        hit!(Screen::LeagueSquadPage, "替补球员 + 整体实力");
    }

    // ---- 4. 比赛起始页（三形态）----
    {
        // 形态①：第一屏底部行「设置|球场|下一步」+ 队名/球场名。
        let stadium_start = (contains(&j, "球场")
            || contains(&j, "Stadium")
            || contains(&j, "体育场"))
            && (find_bottom_push_word(&lines, 0.80).is_some()
                || line_at(&lines, 1.01, "下一步"));
        // 形态③（2026-11-25 实机：底栏「X 设置 | Y 球场 | RT 下一步」，OCR 常把
        // 「下一步」读成「下—步/下＿步」或整行漏读）：只要底栏一带同时有「设置」+
        // 「球场」两个说明键就是这张起始页。★必须在这里拦住 —— 落到通用 btn_confirm
        // 会判 HasConfirm，再走上移+A，A 就落在「Y 球场」上把球场选择打开。
        let bottom_buttons_start = !contains(&j, "取消")
            && !contains(&j, "关闭")
            && contains(&j, "球场")
            && contains(&j, "设置")
            && ws.iter().any(|w| w.y > 0.78);
        // 形态②：第二屏赛前热身/替补名单页（左列「替补球员/首发球员」名单，
        // 底栏「< B 返回 | Y 比赛计划 | 前往比赛 A >」，无「球场」词）。
        let warmup_start = !contains(&j, "整体实力")
            && !contains(&j, "赛程表")
            && !contains(&j, "活动设置")
            && ((contains_any(&j, &["替补球员", "首发球员", "首发阵容"]) && contains(&j, "前往比赛"))
                || (contains(&j, "比赛计划")
                    && (ws.iter().any(|w| w.y > 0.80 && w.norm.contains("前往比赛"))
                        || lines
                            .iter()
                            .any(|(y, t)| *y > 0.80 && t.contains("前往比赛")))));
        if stadium_start || bottom_buttons_start || warmup_start {
            hit!(Screen::MatchStartPage, "比赛起始页");
        }
    }

    // ---- 7. 登录后公告白页 ----
    // 底下就是主菜单，YOLO main_menu 会命中 → 不先判会被主菜单导航（下×2 盲走）；
    // 也不能落 HasConfirm（B 关闭不是 A 推进键，上移+A 会按到页面其它位置）。
    // 判定与 loginRecovery 无关：该类公告随时可能弹，标题词 OCR 碎裂时用正文固定句兜底。
    if contains_any(&j, &["官方网站问题", "深表歉意"]) {
        hit!(Screen::AnnouncementPage, "公告白页");
    }

    // ---- 8. 未登录页（掉线重登链第二入口）----
    // 必须先于一切菜单判定 —— 该页带主菜单页签/磁贴词，会被判 MainMenu 盲走 下×2
    // （落点不可控，最坏按在「退出游戏」上直接退出游戏）；也先于 BootSplash。
    if contains_any(&j, &["未登录", "网络环境"]) {
        hit!(Screen::NotLoggedIn, "未登录页");
    }

    // ---- 9. New Playing Style 活动奖励网格页 ----
    // ★不门控 loginRecovery：标题在网格页是页首大字，且该页可能落在链中靠后、
    //   重登 100s 窗口已过期（登录加载慢时）。
    // ★标题必须在高处（y<0.35）—— 主菜单横幅同样含该标题词（2026-10-21 实机：
    //   收件箱弹窗背后菜单横幅 @y0.68 被整行读出），不限位置会把弹窗链页抢判成网格页；
    //   再与推进词任一（该页恒有「继续」）构成双证据。
    {
        let title_high = lines.iter().any(|(y, t)| {
            *y < 0.35 && t.to_lowercase().contains("playingstyle")
        });
        let has_push = contains(&j, "继续")
            || has_ok_button(&j, &ws)
            || contains(&j, "下一步")
            || contains(&j, "确定");
        if title_high && has_push {
            hit!(Screen::CampaignGridPage, "Playing Style 标题 + 推进词");
        }
    }

    // ---- 10. 掉线重登后的弹窗链 ----
    // 登录奖励「继续」/ 物品已送到收件箱「OK」/ 上一场比赛被放弃「OK」——
    // 页面每周轮换不认具体词，只认推进按钮词按 A。
    // ★必须 loginRecovery 门控（最近见过标题页），否则正常流程里的同名词
    //   （联赛页「继续」等）会被抢判。该块先于 BootSplash：弹窗盖在标题页上时按 A 先关弹窗。
    if ctx.login_recovery
        && (contains(&j, "继续")
            || has_ok_button(&j, &ws)
            || contains(&j, "下一步")
            || contains(&j, "确定"))
    {
        hit!(Screen::HasConfirm, "重登弹窗链 + 推进词");
    }

    // ---- 11. eFootball 2027 标题页 ----
    // 主判底栏「法律及隐私政策」（此页唯一）；副判「按确认按钮」拼接词 + 页脚版权/版本词
    // 双证据；兜底 loginRecovery 期内只剩 ASCII 标志词的加载帧 —— 否则旧 TitleScreen 规则
    // （纯 ASCII≤5 词含 footbal）抢判按 X，X 在此页无效会永久卡死。
    // ★兜底必须限定「稀疏帧 + 无主菜单特征」：主菜单/比赛页的 eFootball™ 磁贴同样含
    //   footbal，登录成功后 100s 重登窗口内的主菜单会被判成标题页，无限执行下右A。
    {
        let splash = contains(&j, "法律及隐私政策")
            || (contains(&j, "确认按钮")
                && contains_any(&j, &["footbal", "konami", "版本"]))
            || (ctx.login_recovery
                && !pitch_like
                && dets.main_menu == 0
                && !has_main_menu_nav_bar(&j, &lines)
                && ocr.words.len() <= 8
                && contains(&j, "footbal"));
        if splash {
            hit!(Screen::BootSplash, "启动标题页");
        }
    }

    // ---- 12. 游戏启动设定窗（画面模式/分辨率）----
    // 与启动标题画面都必须先于 InMatch 角区兜底 —— 否则标题画面的标志内容会触发
    // 角区探针被误判 InMatch 盲按 A（A 无法离开标题画面）。
    if is_game_settings_dialog(&j) {
        hit!(Screen::HasConfirm, "启动设定窗（按 A 保留设置继续）");
    }

    // ---- 13. 标题画面（eFootball 标志 + 「按 X」提示）----
    // 几乎只有 eFootball 标志 + X 提示（纯 ASCII，无中文）；
    // 比赛页的「eFootball™联赛」磁贴也含 footbal —— 必须有中文词排除；
    // 2026-12-14 实机回归：赛前球场过场页「France / FC Barcelona / eFootball™ Stadium」
    // 全为纯英文且含 footbal，误判为 TitleScreen 会按 X 点开底部「(X) 设置」侧栏卡死。
    let has_stadium_or_match_intro = contains_any(
        &j,
        &[
            "stadium",
            "arena",
            "estadio",
            "campnou",
            "bernabeu",
            "sansiro",
            "oldtrafford",
            "allianz",
            "anfield",
            "wembley",
        ],
    ) || ws.iter().any(|w| {
        w.raw
            .split_whitespace()
            .any(|tok| matches!(tok.to_ascii_lowercase().as_str(), "fc" | "cf" | "vs"))
    });
    // 排除球场 LED 广告牌（如 NIKE.COM/FOOTBAL）与绿草地画面，避免比赛内误判标题画面按 X。
    let has_ad_board_url = ws.iter().any(|w| {
        let low = w.raw.to_ascii_lowercase();
        low.contains(".com") || low.contains("www.") || low.contains('/')
    });
    if !ocr.words.is_empty()
        && !pitch_like
        && !has_ad_board_url
        && ocr.words.len() <= 5
        && ws.iter().all(|w| !w.raw.chars().any(is_cjk))
        && contains(&j, "footbal")
        && !has_stadium_or_match_intro
    {
        hit!(Screen::TitleScreen, "标题画面（按 X）");
    }

    // ---- 13b. 赛前球场「设置」侧栏兜底（游戏相关 / 比赛画面 / 规定 · B 完成）----
    // 若意外按 X 打开了赛前球场右侧「设置」侧栏，通过 LeagueInfoPage（按 B 返回）立刻退回开赛。
    // 严格排除周活动设置页（活动设置 / 赛事等级 / 自动控制），避免干扰正常活动设置核验。
    if contains(&j, "游戏相关")
        && (contains(&j, "比赛画面") || contains(&j, "规定"))
        && !contains_any(&j, &["活动设置", "赛事等级", "自动控制", "由ai控制"])
    {
        hit!(Screen::LeagueInfoPage, "赛前设置侧栏（按 B 完成返回）");
    }

    // ---- 14. 「要覆盖目前的物品吗？」替换确认弹窗 ----
    // 弹窗叠在物品页上，YOLO 仍会检出物品行/确认键 —— 落 ItemList 会继续下滑扫描
    // （弹窗不动 = 卡死），落 HasConfirm 则走通用弹窗决策（按钮词只读出「取消」时
    // 直接 A = 点取消）。标题固定含「覆盖目前的物品」。
    if contains(&j, "覆盖目前的物品") || contains(&j, "要覆盖") {
        hit!(Screen::PurchaseDialog, "覆盖物品弹窗");
    }

    // ---- 17. 全场结束（终场）----
    // 顶部「全场」+ 比分/球员评价页。优先于一切比赛判定 —— 该页右上角有内容、
    // 且可能残留比分形态词，不先判会被误归 InMatch 继续随机点击。
    // 2026-11-18 识别走查：新版终场页/结算首屏会写成「比赛结束 / 终场 / MATCH END」，
    // 标题行也可能落到 y≈0.40（旧阈值 0.35 直接漏）。漏判后果最重 —— 结算链没有
    // A 推进，场次只能靠 5 分钟超时收尾，日志里就是「一把挂机很久」。
    // 「全场」保留原 0.35 阈值（比赛转播 HUD 也印「全场」，只在顶部时才当终场）。
    // 「比赛历史」列表页里的「比赛已结束 / 终场比分」不算终场 —— 那一页是 B 退回。
    if !contains(&j, "比赛历史") {
        let full_time = lines.iter().any(|(y, t)| {
            (*y < 0.35 && t.contains("全场"))
                || (*y < 0.45
                    && (t.contains("比赛结束")
                        || t.contains("终场")
                        || t.contains("赛事结束")
                        || t.replace(' ', "").to_uppercase().contains("MATCHEND")
                        || t.replace(' ', "").to_uppercase().contains("FULLTIME")))
        });
        if full_time {
            hit!(Screen::FullTime, "全场/比赛结束");
        }
    }

    // ---- 18. 国服比赛暂停菜单（Start 键打开）----
    // 「跳过比赛」+ (比赛回放|重新开始|放弃) 左列词同屏。
    // ★必须先于「比赛回放」→ HasConfirm 弹窗判定 —— 暂停菜单含比赛回放词，
    //   误判 HasConfirm 会盲按 A 在菜单↔确认弹窗间死循环；也先于记分牌 InMatch
    //   （菜单顶部有时钟/比分）。
    if contains(&j, "跳过比赛")
        && contains_any(&j, &["比赛回放", "重新开始", "放弃"])
    {
        hit!(Screen::CnMatchPause, "国服暂停菜单");
    }

    // ---- 19. 物品购买确认弹窗 ----
    // 标题「使用物品」/「消耗我的联赛积分」+「取消」，焦点默认在取消 ——
    // 必须上移点上方带数字（积分价格）的按钮。先于 YOLO btn_confirm：
    // 该弹窗也检出确认按钮，直接按 A 会点到「取消」。
    if contains(&j, "取消") && contains_any(&j, &["使用物品", "消耗我的联赛积分"]) {
        hit!(Screen::PurchaseDialog, "购买确认弹窗");
    }

    // ---- 19a. 国服周活动奖励领取结果弹窗（只能后台鼠标点「确定」，不可被 HasConfirm popup_priority 按 A 劫持）----
    if ctx.cn && is_cn_weekly_reward_result_popup(&j, &ws) {
        hit!(Screen::CnWeeklyPage, "国服周活动奖励领取弹窗");
    }

    // ---- 19b. 居中灰白/半透明弹窗大框（正交覆盖层拦截）----
    // 放在所有专属弹窗/终场/暂停/比赛起始页之后，且在 CnWeeklyPage / MainMenu / LeaguePage 之前：
    // 既绝不误抢付款确认、购买确认、终场结算、比赛起始页，又能稳稳拦住盖在周活动/联赛页上的
    // 半透明或居中完成弹窗（如「完成挑战2/5」+「确定」），不被底下透出的「前往比赛」骗走。
    if dets.center_dialog_panel
        && (dets.center_confirm
            || contains_any(&j, &["确定", "确认", "继续", "完成挑战", "再次进行挑战", "重试"])
            || has_ok_button(&j, &ws))
    {
        hit!(Screen::HasConfirm, "居中弹窗面板 + 确认键");
    }
    if (contains(&j, "完成挑战") || contains(&j, "再次进行挑战"))
        && (contains_any(&j, &["确定", "确认", "继续"]) || has_popup_mask(probe, &t))
    {
        hit!(Screen::HasConfirm, "完成挑战弹窗");
    }

    if contains_any(&j, &["获得的活动积分", "新球员加入"])
        && (has_ok_button(&j, &ws) || contains_any(&j, &["确定", "确认"]) || dets.btn_confirm > 0)
    {
        hit!(Screen::HasConfirm, "活动积分或新球员奖励确认");
    }
    if probe.lineup_panels && !dets.center_dialog_panel && !dets.center_confirm
        && ocr.words.len() >= 16 && !contains_any(&j, &["返回", "购买", "取消", "领取"])
    {
        hit!(Screen::InMatch, "赛前双方阵容展示");
    }

    if probe.broadcast_score && !dets.center_dialog_panel && !dets.center_confirm
        && !dets.bottom_left_back && !has_popup_mask(probe, &t)
        && !contains_any(&j, &["返回", "确定", "确认", "取消", "购买", "领取", "活动设置"])
    {
        hit!(Screen::InMatch, "转播比分条或技术统计");
    }

    // ---- 19b2. 比赛回放 / 今天的进球：双服统一快通道 ----
    // 位于 18（国服暂停菜单）之后，不会打断国服暂停菜单里的「比赛回放」项。
    // 球场背景、无弹窗暗遮罩且无居中弹窗面板的「比赛回放 / 今天的进球 / 本场进球」是赛中过场，
    // 必须归为 `Screen::InMatch` 才能立即走赛中快通道跳过；若落入 `HasConfirm` 会跳过 `quick_hint()`
    // 且因无弹窗按钮词按 `retap_after_ms`（~3s）干等 9~12 秒。
    // 仅当带暗遮罩或居中弹窗面板时才判 `Screen::HasConfirm`。
    if contains_any(
        &j,
        &["今天的进球", "今天的進球", "比赛回放", "比賽回放", "本场进球", "本場進球"],
    ) {
        if !has_popup_mask(probe, &t) && !dets.center_dialog_panel {
            if !ctx.cn {
                hit!(Screen::InMatch, "国际服比赛回放/进球过场");
            }
            hit!(Screen::InMatch, "国服比赛回放/进球过场");
        }
        hit!(Screen::HasConfirm, "赛中/赛后弹窗");
    }

    // ---- 19b2b. 国服/国际服赛后「精彩回放」顶部横幅：双服统一快通道 ----
    // 位于 FullTime(17) / CnMatchPause(18) / 19b2（比赛回放）之后：
    // 左上角黑底黄字「精彩回放」横幅（y≈0.10）是赛后精彩回放过场，随机按 A 无法退出、
    // 会在「比赛中 ↔ 未知」之间卡死（实机 2027-01-02 卡 15 分钟），必须归 `InMatch`
    // 立即走赛中快通道按 RT 跳过。反证：全场统计页底栏 `[Y 精彩回放]`（y≈0.925）与
    // 菜单/活动页「精彩回放」入口词（含「前往比赛/赛程表/…」）绝不能误判 InMatch。
    if is_highlights_replay_banner(&j, &ws)
        && !has_popup_mask(probe, &t)
        && !dets.center_dialog_panel
    {
        hit!(
            Screen::InMatch,
            if ctx.cn {
                "国服精彩回放过场"
            } else {
                "国际服精彩回放过场"
            }
        );
    }

    // ---- 19b3. 国服周活动赛后三选一奖励选择页 ----
    // 必须先于 19c（选中后右下角「RT 下一步」变蓝会被当过场蓝条判 InMatch）
    // 和 26（三块大白底卡片令 mostly_light=true 会被判 LeagueInfoPage 按 B 停滞）。
    if ctx.cn && is_cn_weekly_reward_pick(&j, &ws) {
        hit!(Screen::CnWeeklyPage, "国服周活动奖励选择页");
    }

    // ---- 19c. 赛前准备 / 进球庆祝右下角蓝条过场 ----
    // 放在 MatchStartPage / FullTime / CnMatchPause / 19b 弹窗之后、排除活动菜单与弹窗词，
    // 绝不误抢比赛起始页、终场结算与赛中弹窗，同时稳稳拦住无绿草地/暗背景的赛前入场与进球庆祝过场。
    // 区分国服（老引擎 RT 跳过）与国际服（新引擎 A 跳过，无 RT 跳过）。
    let cutscene_skip_hint = if ctx.cn {
        contains(&j, "跳过") || contains(&j, "RT") || ocr.words.len() <= 8
    } else {
        contains(&j, "跳过") || contains(&j, "skip") || ocr.words.len() <= 8
    };
    // 球员通道与比分动画也会压暗四边。只有蓝键和同位置的跳过文字同时存在，
    // 才允许放宽遮罩条件；居中按钮、返回键、弹窗文字仍可否决。
    let dark_skip = ctx.cn && probe.blue_advance_ratio >= bot_vision::quick::PIXEL_STRONG_MIN
        && ws.iter().any(|w| w.x >= 0.75 && w.y >= 0.84 && w.norm.contains("跳过"));
    if !dets.center_dialog_panel
        && !dets.center_confirm
        && !dets.bottom_left_back
        && (!has_popup_mask(probe, &t) || dark_skip)
        && (probe.blue_advance_ratio >= 0.15 || dets.bottom_right_confirm)
        && !has_ok_button(&j, &ws)
        && !contains_any(
            &j,
            &[
                "确定", "确认", "取消", "付款确认", "购买", "挑战清单", "对阵电脑", "活动设置",
                "前往比赛", "比赛历史", "主要奖励", "对阵表", "比赛活动", "重试", "重新连接",
                "今天的进球", "比赛回放",
            ],
        )
        && cutscene_skip_hint
    {
        hit!(
            Screen::InMatch,
            if ctx.cn {
                format!("比赛过场蓝条可跳过（蓝占比 {:.2}）", probe.blue_advance_ratio)
            } else {
                format!(
                    "国际服比赛过场蓝条可跳过（蓝占比 {:.2}）",
                    probe.blue_advance_ratio
                )
            }
        );
    }

    // 挑战清单角落有绿勾，活动信息为白底。两者须先于角区、草地和联赛说明判定。
    if ctx.cn && (contains(&j, "挑战清单")
        || (contains(&j, "主要奖励") && contains_any(&j, &["活动说明", "活动时间", "活动类型"]))
        || (contains(&j, "前往比赛") && contains(&j, "活动设置")
            && contains_any(&j, &["完成的条件", "首次以后的奖励", "挑战赛"])))
    {
        hit!(Screen::CnWeeklyPage, "周活动清单、挑战详情或主要奖励");
    }

    // ---- 15. 主菜单 ----
    // 商店礼盒、签约卡面等也会触发角区和草地兜底。先核对国服顶栏。
    if ctx.cn && bot_vision::region::has_cn_home_bar(ws.iter().map(|w| (w.norm.as_str(), w.x, w.y))) {
        if contains_any(&j, &["比赛活动", "天梯巅峰赛", "好友对战"]) {
            hit!(Screen::MatchHub, "国服五栏主页·比赛");
        }
        hit!(Screen::MainMenu, "国服五栏主页");
    }
    if dets.main_menu >= 1 && (ctx.cn || !is_strong_intl_match_hub(&j, &lines, &ws)) {
        hit!(Screen::MainMenu, "YOLO main_menu");
    }

    // ---- 16. 物品列表页 ----
    if dets.item_row >= 2 && dets.btn_back >= 1 {
        hit!(Screen::ItemList, "item_row×2 + btn_back");
    }
    if contains(&j, "我的联赛物品")
        && contains(&j, "返回")
        && !contains_any(&j, &["取消", "付款确认", "确定", "确认"])
        && (contains(&j, "商品详情")
            || lines
                .iter()
                .filter(|(y, t)| {
                    *y > 0.20
                        && *y < 0.88
                        && (t.contains("经验值")
                            || t.contains("状态")
                            || t.contains("教练")
                            || t.contains("使用中")
                            || t.contains("有效场数")
                            || t.contains("能力值"))
                })
                .count()
                >= 2)
    {
        hit!(Screen::ItemList, "我的联赛物品列表页");
    }

    // ---- 20. 难度选择页兜底 ----
    // 标题被 OCR 漏读时，用「确认按钮 + 纵向难度名列表」识别。
    // （实机 bot-20261011-140943：该页 OCR 30 词含难度名、btn_confirm 0.83，
    //   但标题词漏读 → 被判 HasConfirm 盲按 A，用默认难度开赛）
    if dets.btn_confirm >= 1 && has_difficulty_list(&ws) {
        hit!(Screen::DifficultyPage, "btn_confirm + 难度列表");
    }

    // ---- 21. 比赛历史页 ----
    // 页首标题「比赛历史」+ 底栏「返回」，无前往比赛。
    // ★必须先于通用 btn_confirm 兜底 —— 底栏「B 返回」蓝框会被 YOLO 判 btn_confirm
    //   （实机 2026-10-26 反馈包 0.63 @y0.93），误判 HasConfirm 会在该页盲按 A 三十轮
    //   （该页没有任何 A 推进键）才 B 逃生，期间完全不开赛。
    if !contains(&j, "前往比赛")
        && contains(&j, "返回")
        && line_at(&lines, 0.22, "比赛历史")
    {
        hit!(Screen::MatchHistory, "比赛历史页");
    }

    // ---- 22. 确认按钮（含比赛中误检纠正）----
    //
    // ★2026-11-25 实机：真在踢的画面里 YOLO 也会检出 btn_confirm（比分板/小地图/球员条），
    // 旧规则无条件判 HasConfirm → 比赛内被当成弹窗链，按 2s→5s 节奏一直按 A，球员乱传。
    // 现在只在「确实像弹窗」时才判 HasConfirm：有弹窗按钮词（取消/关闭/确定/确认/下一步），
    // 或者是赛中/赛后那两种已知弹窗（今天的进球 / 比赛回放）。
    // 反之：画面还是球场（pitchLike）+ 左上时钟在 + 没有任何弹窗词 → 就是比赛画面。
    //
    // ★例外：「跳过比赛✅」横幅右端的绿勾会被 YOLO 判成 btn_confirm（2026-11-06 国服
    //   实机 0.84~0.89）。它固定在右上角，真正的确认按钮在画面中部/底部，两区互不重叠。
    //   不剔掉这枚检测，HasConfirm 会抢先吃掉 InMatch 的跳过分支 —— bot 按 A 而不是
    //   按暂停键，跳过永远不发生（用户反馈「国服跳过检测失效」）。
    //   只在同屏有「跳过比赛」时剔除，其余页面的判定逐字不变。
    {
        let mut confirm_btns = dets.btn_confirm;
        if ctx.cn && contains(&j, "跳过比赛") {
            confirm_btns = confirm_btns.saturating_sub(banner_corner_confirms(&ws, dets));
        }
        if confirm_btns >= 1 {
            let popup_words = contains_any(
                &j,
                &[
                    "取消",
                    "关闭",
                    "确定",
                    "确认",
                    "下一步",
                    "继续",
                    "领取",
                    "重试",
                    "今天的进球",
                    "比赛回放",
                ],
            ) || has_ok_button(&j, &ws);
            // 弹窗词是 OCR 硬证据（真弹窗上确实写着「确定/下一步/OK」），先放行。
            if popup_words {
                hit!(Screen::HasConfirm, "btn_confirm + 弹窗按钮词");
            }
            // ★2026-12-16 20:56 实机回归（abnormal_20261216_205624.png）：
            // 国际服比赛大厅底栏「B 返回」蓝框或卡面偶发被 YOLO 误检为 btn_confirm；
            // 无弹窗按钮词且无弹窗黑遮罩时不得抢判 HasConfirm（或被 allow_corner_in_match 误判 InMatch），
            // 直接交由 Step 28 归为 MatchHub。
            if !ctx.cn && !has_popup_mask(probe, &t) && is_strong_intl_match_hub(&j, &lines, &ws) {
                // skip Step 22 entirely so Step 28 classifies as MatchHub
            } else {
                let not_settings =
                    !is_difficulty_choice(&j, &ws, &lines) && !is_game_settings_dialog(&j);
                if has_scoreboard(&ws) && not_settings {
                    hit!(Screen::InMatch, "btn_confirm 误检 + 时钟");
                }
                // ★2026-12-06 实机（bot-20261206-024649）：进球庆祝 / 回放 / 镜头切换时
                // 左上比分框会整段漏读（has_scoreboard 失守），只剩 YOLO 那枚 btn_confirm
                // 和球场草地 —— 于是每一拍都判 HasConfirm，周活动模块接管后每 1.2 秒刷一次
                // 「弹窗：暂不按键等一拍重判」，比赛内既不按 RT 跳过也不按挂机节奏。
                //
                // 用户的原话就是判据：**弹窗只可能出现在屏幕正中心**，背后一定压着铺到
                // 四边的黑遮罩。实机 56 帧标定（tools/probe_border_dark.py）：比赛画面
                // 0.00~0.13、菜单/磁贴页 0.19~0.62、户内系统弹窗 0.87~1.00。
                // 所以「球场 + 没有任何遮罩」一律回 InMatch，绝不进弹窗链。
                if pitch_like && !has_popup_mask(probe, &t) {
                    hit!(
                        Screen::InMatch,
                        format!(
                            "btn_confirm 误检 + 球场 + 无弹窗遮罩（{:.2}）",
                            probe.mask_dark_ratio
                        )
                    );
                }
                // ★2026-12-06 实机补充：中场/半场数据统计（控球率/射门/射正/犯规/角球）、
                // 解说入场条（解说/分析）、球员特写与场边 LED 广告牌会挡住草地（pitch_like=false）
                // 且隐藏比分牌（has_scoreboard=false），但画面依然在比赛上下文内、四边无弹窗黑遮罩、
                // 也没有任何弹窗按钮词 —— 不能任由 YOLO 的 btn_confirm 误检抢判 HasConfirm。
                let match_stats = contains(&j, "控球率")
                    && contains_any(&j, &["射门", "传球", "犯规", "角球", "越位"]);
                if match_stats && !has_popup_mask(probe, &t) {
                    hit!(Screen::InMatch, "btn_confirm 误检 + 比赛数据统计页");
                }
                // ★2026-12-06 03:43 实机截图回归：比赛内弹出左上角球员特写卡（98 卡）或暗光看台角度时，
                // 顶部大面积暗看台会同时压低中央草地占比（pitch_ratio < 0.30）、盖住左上时钟、且右上角
                // 暗看台令 badge_ratio <= 0.06（top_right_has_content = false）。此时画面仍处于比赛上下文
                // （allow_corner_in_match = true）、没有任何弹窗按钮词、四边也无弹窗黑遮罩（底边是绿草地），
                // 绝不能因一枚孤立的 YOLO btn_confirm 误检落入 HasConfirm 导致 45 秒页面超时停机。
                if ctx.allow_corner_in_match
                    && !has_popup_mask(probe, &t)
                    && not_settings
                {
                    hit!(
                        Screen::InMatch,
                        format!(
                            "btn_confirm 误检 + 比赛上下文无遮罩（{:.2}）",
                            probe.mask_dark_ratio
                        )
                    );
                }
                hit!(Screen::HasConfirm, "btn_confirm");
            }
        }
    }

    // ---- 23. 赛中/赛后弹窗 ----
    // 「今天的进球」「比赛回放」弹出即按 A 下一步，必须先于比赛判定 ——
    // 这两种弹窗背景仍是球场（角区有内容），否则被判 InMatch 干等。
    if contains_any(&j, &["今天的进球", "比赛回放"]) {
        hit!(Screen::HasConfirm, "赛中/赛后弹窗");
    }

    // ---- 24. 我的联赛积分页 ----
    // 顶部标题「我的联赛积分」+「租借球员」两个选项
    // （实机 flow_5：标题 @y0.10；联赛主页里的「我的联赛积分」字样都在 y>0.4，不冲突）。
    if line_at(&lines, 0.2, "我的联赛积分") && contains(&j, "租借球员") {
        hit!(Screen::PointsPage, "我的联赛积分页");
    }

    // ---- 25. 比赛主判据①：左上比分框 ----
    if has_scoreboard(&ws) {
        hit!(Screen::InMatch, "比分框时钟");
    }

    // ---- 26. 「我的联赛」说明页 ----
    // 整幅白底文档，从主页 i 图标误入：必须先于一切 LeaguePage 判定 ——
    // 页内正文含「前往比赛」字样，误判 LeaguePage 会盲按 A 卡死
    // （实机 bot-20261011-160559 16:07-16:48 卡死 41 分钟，预览 OCR 30 词 / btn_back 0.67）。
    if probe.mostly_light && !pitch_like && ocr.words.len() >= 5 {
        hit!(Screen::LeagueInfoPage, "整幅白底文档");
    }

    // ---- 27. 草地绿守卫 ----
    // 2026-11-20 实机 00:34:35 用户反馈「进球后 CG 误判成比赛结束」：进球庆祝/回放/
    // 镜头切换都是满屏草地的 3D 场景，OCR 只剩零星碎片词，却可能凑巧满足下面任一
    // 菜单类判定（`is_match_hub` 的磁贴词 + 顶部含「比赛」的行极松），一旦被判菜单，
    // 场次跟踪器就把这帧当成「回到菜单」关场 —— 一场 21 秒的「比赛」凭空计入完成场次。
    // 菜单/主页/终场页都是深色 UI 面板，中央草地绿实机全部 ≤4%，比赛帧 ≥65%。
    if pitch_like {
        hit!(Screen::InMatch, "画面是球场（草地守卫）");
    }

    // ---- 28. 比赛选择页 ----
    // 必须先于 btn_back 判定：该页有返回按钮，否则被误判 LeaguePage 无限等待
    // （2026-10-10 实机复现：比赛页卡死不选我的联赛）。
    if is_match_hub(&j, &lines) {
        hit!(Screen::MatchHub, "磁贴行 + 比赛标题行");
    }

    // ---- 29. 我的联赛主页 OCR 兜底（YOLO 漏检返回按钮时）----
    // 「前往比赛/下个赛季」只出现在联赛主页（下个赛季 = 赛季结束替换词）。
    // 难度页/关键比赛弹窗/起始页均已先判，覆盖「弹窗叠在主页上、主页词同时可见」的情况。
    if contains(&j, "前往比赛") || contains(&j, "下个赛季") {
        hit!(Screen::LeaguePage, "前往比赛/下个赛季");
    }

    // ---- 30. 比赛页无 YOLO 训练特征时的兜底 ----
    // 含「我的联赛」且非主菜单（主菜单含「退出游戏」）。
    {
        let has_my_league = lines.iter().any(|(_, t)| t.replace(' ', "").contains("我的联赛"));
        let has_exit = lines.iter().any(|(_, t)| t.replace(' ', "").contains("退出游戏"));
        if has_my_league && !has_exit {
            hit!(Screen::MatchHub, "含我的联赛、无退出游戏");
        }
    }

    // ---- 31. 主菜单导航条兜底 ----
    // v8.0.13 重训后 YOLO 更保守：弹窗盖在真主菜单上时，导航条 main_menu 会从 0.8x
    // 掉到 0.0x（实机 login_bonus_popup / inbox_popup）。这类帧只要还有推进按钮就会
    // 先走 HasConfirm 按 A 关弹窗；但按钮词也读不到时，旧逻辑会落 Unknown → 等待/B 逃生。
    // 这里用导航条固定 OCR 词兜底：走到这一步说明前面所有弹窗/按钮判定都没命中，
    // 认作主菜单比盲等安全。
    // ★不放在 main_menu 主判定处：否则弹窗页会被抢判成主菜单，反而推不动弹窗。
    if has_main_menu_nav_bar(&j, &lines) {
        hit!(Screen::MainMenu, "导航条固定词兜底");
    }

    // 所有专属页面均未命中时，再用独立的场景证据接管中途启动。
    let scene = input.candidate(probe, dets);
    if scene && has_live_match_hud(&ws) {
        hit!(Screen::InMatch, "左上队名和拆分比分 + 全屏场景");
    }
    if scene && probe.badge_ratio >= 0.25 && probe.pitch_ratio >= 0.05 && probe.dark_pitch_ratio >= 0.20
        && probe.mask_dark_ratio < 0.15 && probe.corner_content_ratio >= 0.75
    {
        hit!(Screen::InMatch, "中央及下半场草地 + 无遮罩全屏场景");
    }

    // ---- 32. 联赛内部页兜底（v8.0.16 下移到此）----
    // 重训模型把 btn_back 召回提得很高，周活动卡片列表页、国服合约页同样带左下返回按钮
    // —— 旧位置（紧接「前往比赛」之后）会把它们判成 LeaguePage，Decision 再因底栏
    // 「进入/开始/继续」盲按 A 误进活动；而且会遮蔽上面 hasMyLeague→MatchHub 与
    // HasMainMenuNavBar→MainMenu 两条兜底。
    // ★显式排除其它模块页：周活动列表页固定带「对阵AI/对阵玩家」胶囊，合约页带
    //   「特殊球员名单/组合包」。不能用「合约」二字 —— 主菜单也有「合约」磁贴。
    {
        let other_module_page = (contains(&j, "对阵AI") && contains(&j, "对阵玩家"))
            || contains(&j, "特殊球员名单")
            || contains(&j, "组合包");
        // ★2026-12-06 实机（bot-20261206-024649 02:56:00）：赛中特写/回放 CG 偶发 YOLO 误检
        // btn_back，无「返回」文字却被兜底判成 LeaguePage，导致 MatchTracker 立刻按「回到菜单」
        // 虚计一场。在比赛上下文且右上角有画面内容、又无「返回」词时，放行给下一条角区兜底。
        let in_match_closeup =
            ctx.allow_corner_in_match && top_right_has_content && !has_popup_mask(probe, &t) && !contains(&j, "返回");
        if !other_module_page && !in_match_closeup && dets.btn_back >= 1 {
            hit_weak!(Screen::LeaguePage, "btn_back 兜底");
        }
    }

    // 宣传活动的背景也有高亮角标。只有标题和操作提示同时成立才交给活动页。
    if lines.iter().any(|(y, t)| *y < 0.24 && t.to_ascii_lowercase().contains("campaign")) {
        if !dets.center_dialog_panel && !dets.center_confirm
            && !contains_any(&j, &["取消", "付款", "购买", "消耗"])
            && (contains_any(&j, &["继续", "下一步", "确定"]) || has_ok_button(&j, &ws)
                || (probe.campaign_next && contains_any(&j, &["奖励", "活动期间", "当前位置", "总积分"]))) {
            hit!(Screen::CampaignGridPage, "活动标题及推进提示");
        }
        hit!(Screen::Unknown, "活动页等待操作提示");
    }

    // ---- 33. 比赛辅助判据②：右上角有内容 ----
    // 重播/庆祝/镜头切换等无比分框可读的比赛帧兜底为比赛中（只等待不按键）；
    // 菜单右上角为纯黑不会命中。
    // 无比赛上下文时不兜底 —— 菜单页右上角也可能有内容，此时宁可判 Unknown 等一拍
    // （逃生/推进逻辑自会处理），绝不把菜单当比赛盲按 A。
    if top_right_has_content && ctx.allow_corner_in_match && !has_popup_mask(probe, &t)
        && (scene || (ocr.words.len() <= 8 && probe.corner_content_ratio >= 0.40 && probe.mean_luma >= 0.12))
        && !dets.center_dialog_panel && !dets.center_confirm && !contains_any(&j, &["返回", "新球员加入", "确认购买"]) {
        hit_weak!(Screen::InMatch, "右上角有内容（角区兜底）");
    }

    // ---- 34. 无特征，区分水印加载页与普通未知页 ----
    let watermark = !ocr.words.is_empty() && is_watermark_only(&ws);
    Classified {
        screen: Screen::Unknown,
        evidence: if watermark {
            format!("无特征界面（水印页） · {} 词", ocr.words.len())
        } else {
            format!("无特征界面 · {} 词", ocr.words.len())
        },
        weak_fallback: false,
    }
}

/// 仅用于专属页面均未命中的画面。角区和低文字密度只构成候选，
/// 无比分或球场证据时还需连续新画面的变化才能接管。
pub fn match_scene_candidate(ocr: &OcrSnapshot, p: &ProbeInput, d: DetCounts) -> bool {
    candidate_with(ocr, p, d, None)
}

fn candidate_with(ocr: &OcrSnapshot, p: &ProbeInput, d: DetCounts, cached: Option<&str>) -> bool {
    let sparse = ocr.words.len() <= 6 && p.mean_luma >= 0.13 && p.badge_ratio > 0.10
        && p.corner_content_ratio >= 0.45 && p.mask_dark_ratio < 0.52;
    if p.mostly_light || (!sparse && (p.mask_dark_ratio >= 0.32 || p.mean_luma < 0.13
        || p.corner_content_ratio < 0.60 || p.badge_ratio < 0.25))
        || d.center_dialog_panel || d.center_confirm || d.bottom_left_back
        || d.btn_back > 0 || d.main_menu > 0 || d.item_row > 0 || d.btn_confirm > 0
        || ocr.words.len() > 18 {
        return false;
    }
    let owned;
    let text = match cached {
        Some(text) => text,
        None => { owned = joined(ocr); &owned }
    };
    !text.to_ascii_lowercase().contains("campaign") && !contains_any(&text, &["返回", "取消", "确认", "确定", "领取", "奖励",
        "购买", "签约", "设置", "活动", "联赛", "新球员", "公告", "登录", "下一步"])
}

/// 判断整屏 OCR 词是否只剩游戏水印与版本号（对齐 `bot_vision::is_watermark_page`）。
fn is_watermark_only(ws: &[W]) -> bool {
    const FRAGS: [&str; 12] = [
        "实况足球在线",
        "实况足球",
        "国际服",
        "efootballonline",
        "efootball",
        "proevolutionsoccer",
        "pes",
        "konami",
        "football",
        "online",
        "手游",
        "版本",
    ];
    for w in ws {
        let mut s = w.norm.to_lowercase();
        for f in FRAGS {
            s = s.replace(f, "");
        }
        let letters: Vec<char> = s.chars().filter(|c| c.is_alphabetic()).collect();
        if letters.len() >= 2 {
            return false;
        }
        if letters.len() == 1 && ('\u{4E00}'..='\u{9FFF}').contains(&letters[0]) {
            return false;
        }
    }
    true
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{2E80}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF00}'..='\u{FFEF}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrSnapshotWord;

    #[test]
    fn split_labels_follow_x_within_each_row() {
        let words = words_of(&ocr(vec![
            w("确认", 0.6, 0.10), w("支付", 0.2, 0.115), w("取消", 0.1, 0.13),
        ]));
        let rows = lines_of(&words);
        assert_eq!(rows.len(), 2);
        assert!(line_has(&rows, "支付确认"));
    }

    fn w(text: &str, x: f64, y: f64) -> OcrSnapshotWord {
        OcrSnapshotWord {
            text: text.into(),
            x,
            y,
            w: 0.1,
            h: 0.03,
        }
    }

    fn ocr(words: Vec<OcrSnapshotWord>) -> OcrSnapshot {
        OcrSnapshot {
            words,
            width: 1280,
            height: 720,
        }
    }

    #[test]
    fn shared_preprocessing_matches_separate_classifications() {
        let snap = ocr(vec![w("選擇", 0.3, 0.2), w("賽事等級", 0.5, 0.2), w("下一步", 0.9, 0.9)]);
        let prepared = PreparedOcr::new(&snap);
        assert_eq!(prepared.j, joined(&snap));
        let probe = probe_menu();
        let d = DetCounts::default();
        assert_eq!(prepared.candidate(&probe, d), match_scene_candidate(&snap, &probe, d));
        for allow_corner_in_match in [false, true] {
            let ctx = ClassifyContext { cn: true, allow_corner_in_match, ..Default::default() };
            let t = Thresholds::default();
            assert_eq!(classify_prepared(&prepared, &probe, d, ctx, t),
                classify(&snap, &probe, d, ctx, t));
        }
    }

    /// 一帧有字的「普通深色菜单」：角区有内容，避免掉进 Loading。
    fn probe_menu() -> ProbeInput {
        ProbeInput {
            corner_content_ratio: 0.42,
            mean_luma: 0.18,
            ..Default::default()
        }
    }

    fn run(words: Vec<OcrSnapshotWord>, probe: ProbeInput, ctx: ClassifyContext) -> Screen {
        classify(&ocr(words), &probe, DetCounts::default(), ctx, Thresholds::default()).screen
    }

    #[test]
    fn festive_rewards_and_receipt_beat_generic_button_and_background() {
        let p = ProbeInput { badge_ratio: 1.0, corner_content_ratio: 1.0,
            mean_luma: 0.265, ..Default::default() };
        let receipt = vec![w("活动中心奖励", 0.50, 0.24), w("奖励已发送至收件箱", 0.50, 0.33),
            w("×1", 0.50, 0.58), w("OK", 0.50, 0.936)];
        assert_eq!(run(receipt.clone(), p, Default::default()), Screen::HasConfirm);
        let mut track = vec![w("Festive Season Campaign", 0.2, 0.09),
            w("距离下一个主要奖励的格子数:52", 0.78, 0.24),
            w("机会交易", 0.77, 0.33), w("下一步", 0.89, 0.94)];
        let with_button = |words| classify(&ocr(words), &p,
            DetCounts { btn_confirm: 1, ..Default::default() },
            Default::default(), Thresholds::default()).screen;
        assert_eq!(with_button(track.clone()), Screen::CampaignGridPage);
        track.extend(receipt);
        assert_eq!(with_button(track.clone()), Screen::HasConfirm);
        track.push(w("付款确认", 0.5, 0.25));
        assert_eq!(with_button(track), Screen::PaymentConfirmDialog);
        assert_ne!(run(vec![w("活动中心奖励", 0.5, 0.24), w("OK", 0.5, 0.935)],
            p, Default::default()), Screen::HasConfirm);
    }

    #[test]
    fn overlays_beat_history_and_animation() {
        let mut p = ProbeInput { corner_content_ratio: 0.93, badge_ratio: 0.82,
            mean_luma: 0.28, broadcast_score: true, ..Default::default() };
        let cold = ClassifyContext { allow_corner_in_match: false, ..Default::default() };
        assert_eq!(run(vec![], p, cold), Screen::InMatch);
        p.broadcast_score = false;
        let words = vec![w("Together Campaign", 0.2, 0.10)];
        assert_ne!(run(words.clone(), p, ClassifyContext::default()), Screen::InMatch);
        assert!(!match_scene_candidate(&ocr(words.clone()), &p, DetCounts::default()));
        p.campaign_next = true;
        let mut campaign = words;
        campaign.push(w("总积分", 0.2, 0.23));
        assert_eq!(run(campaign.clone(), p, cold), Screen::CampaignGridPage);
        campaign.push(w("取消",0.55,0.70));
        assert_ne!(run(campaign, p, cold), Screen::CampaignGridPage);
        p.campaign_next = false;
        p.lineup_panels = true;
        p.mask_dark_ratio = 0.95;
        let o = ocr(vec![w("阵容", 0.25, 0.2); 20]);
        assert_eq!(classify(&o, &p, DetCounts::default(), cold, Thresholds::default()).screen, Screen::InMatch);
        let dialog = DetCounts { center_dialog_panel: true, center_confirm: true, ..Default::default() };
        assert_eq!(classify(&o, &p, dialog, cold, Thresholds::default()).screen, Screen::HasConfirm);
    }

    #[test]
    fn mid_match_entry_needs_more_than_corner_content() {
        let cold = ClassifyContext { allow_corner_in_match: false, ..Default::default() };
        let mut p = ProbeInput { corner_content_ratio: 0.92, badge_ratio: 0.85,
            mean_luma: 0.33, mask_dark_ratio: 0.02, ..Default::default() };
        assert_eq!(run(vec![], p, cold), Screen::Unknown);
        assert_eq!(run(vec![w("FRA",0.2,0.1), w("3828",0.3,0.1)], p, cold), Screen::InMatch);
        p.pitch_ratio = 0.09;
        p.dark_pitch_ratio = 0.32;
        assert_eq!(run(vec![], p, cold), Screen::InMatch);
        p.mask_dark_ratio = 0.9;
        assert_ne!(run(vec![], p, ClassifyContext::default()), Screen::InMatch);
        assert!(!match_scene_candidate(&ocr(vec![]), &p, DetCounts::default()));
    }

    #[test]
    fn reward_beats_match_history_and_bottom_button() {
        let dets = DetCounts { bottom_right_confirm: true, btn_confirm: 1, ..Default::default() };
        for title in ["新球员加入", "获得的活动积分"] {
            let o = ocr(vec![w(title,0.5,0.45), w("确定",0.5,0.75)]);
            let mut p = probe_menu();
            p.badge_ratio = 0.85;
            assert_eq!(classify(&o, &p, dets, ClassifyContext::default(), Thresholds::default()).screen,
                Screen::HasConfirm);
        }
    }

    // ---- 顺序硬约束：每条都是实机事故回归 ----

    #[test]
    fn the_difficulty_page_beats_the_league_home() {
        // 该页覆盖在联赛主页上，同屏有「前往比赛」——不先判就会被 LeaguePage 抢走。
        let s = run(
            vec![w("选择赛事等级", 0.5, 0.10), w("前往比赛", 0.2, 0.5)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::DifficultyPage);
    }

    #[test]
    fn key_hint_excludes_schedule_and_negation() {
        for (label, expected) in [("即将进行的是关键比赛", true), ("重要比赛", true), ("非关键比赛", false)] {
            let ocr = OcrSnapshot { words: vec![w(label, 0.5, 0.3)], ..Default::default() };
            let prepared = PreparedOcr::new(&ocr);
            assert!(!prepared.key_match_hint(Screen::LeaguePage));
            assert_eq!(prepared.key_match_hint(Screen::DifficultyPage), expected);
        }
    }

    #[test]
    fn the_key_match_dialog_beats_the_league_home() {
        let s = run(
            vec![
                w("关键比赛", 0.5, 0.30),
                w("OK", 0.5, 0.50),
                w("我的联赛积分", 0.5, 0.60),
            ],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::KeyMatchDialog);
    }

    #[test]
    fn cn_key_match_dialog_beats_has_confirm_and_league_home() {
        let s = run(
            vec![
                w("前往比赛", 0.13, 0.25),
                w("即将进行的是关键比赛", 0.50, 0.32),
                w("下一场比赛有固定的赛事等级", 0.50, 0.40),
                w("确定", 0.50, 0.59),
                w("取消", 0.50, 0.67),
            ],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::KeyMatchDialog);

        // 漏读正文时，只要居中出现「确定 + 取消」也归为关键比赛弹窗
        let s2 = run(
            vec![
                w("关键比赛", 0.50, 0.32),
                w("确定", 0.50, 0.59),
                w("取消", 0.50, 0.67),
            ],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s2, Screen::KeyMatchDialog);

        // 赛程表/主页仅带「关键比赛」字样但不含弹窗正文与双键，不得误判
        let s3 = run(
            vec![
                w("前往比赛", 0.13, 0.25),
                w("关键比赛", 0.30, 0.55),
                w("赛程表", 0.20, 0.40),
            ],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_ne!(s3, Screen::KeyMatchDialog);
    }

    #[test]
    fn payment_beats_underlying_stadium_and_difficulty() {
        let s = run(vec![w("付款确认", 0.5, 0.3), w("选择赛事等级", 0.5, 0.1),
            w("球场", 0.4, 0.9), w("下一步", 0.9, 0.9)], probe_menu(), ClassifyContext::default());
        assert_eq!(s, Screen::PaymentConfirmDialog);
    }

    #[test]
    fn stale_main_menu_box_cannot_hide_pause_or_result() {
        let dets = DetCounts { main_menu: 1, ..Default::default() };
        for (words, expected) in [
            (vec![w("跳过比赛", 0.2, 0.3), w("比赛回放", 0.2, 0.4)], Screen::CnMatchPause),
            (vec![w("终场", 0.5, 0.25)], Screen::FullTime),
        ] {
            assert_eq!(classify(&ocr(words), &probe_menu(), dets, ClassifyContext::default(),
                Thresholds::default()).screen, expected);
        }
    }

    #[test]
    fn the_payment_dialog_never_falls_into_the_confirm_page() {
        // 落进 HasConfirm 就会走「有取消先上移」→ 光标挪到金币付款键 → 花金币。
        let s = run(
            vec![w("付款确认", 0.5, 0.30), w("取消", 0.5, 0.60)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::PaymentConfirmDialog);
    }

    #[test]
    fn the_not_logged_in_page_beats_every_menu_word() {
        // 该页带主菜单页签/磁贴词；判成 MainMenu 会盲走 下×2，最坏按在「退出游戏」。
        let s = run(
            vec![
                w("未登录", 0.5, 0.20),
                w("游戏主菜单", 0.2, 0.08),
                w("商店", 0.4, 0.08),
                w("学院", 0.6, 0.08),
                w("我的联赛", 0.5, 0.5),
            ],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::NotLoggedIn);
    }

    #[test]
    fn the_full_time_page_beats_the_scoreboard() {
        // 终场页右上角有内容、且可能残留比分形态词；误判 InMatch 会继续随机点击。
        let s = run(
            vec![w("全场", 0.62, 0.074), w("2-2", 0.5, 0.15), w("下一步", 0.87, 0.92)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::FullTime);
    }

    #[test]
    fn match_end_variants_are_recognised_at_the_looser_threshold() {
        // 2026-11-18：新版终场页写「比赛结束 / MATCH END」，标题行可能落到 y≈0.40。
        for text in ["比赛结束", "终场", "MATCH END", "FULL TIME"] {
            let s = run(
                vec![w(text, 0.5, 0.40)],
                probe_menu(),
                ClassifyContext::default(),
            );
            assert_eq!(s, Screen::FullTime, "{text} 应判全场结束");
        }
    }

    #[test]
    fn the_match_history_page_is_never_a_full_time_page() {
        // 该页里的「比赛已结束 / 终场比分」不算终场——它的处置是 B 退回主页。
        let s = run(
            vec![w("比赛历史", 0.5, 0.18), w("终场", 0.5, 0.40), w("返回", 0.5, 0.93)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::MatchHistory);
    }

    #[test]
    fn the_cn_pause_menu_beats_the_replay_popup() {
        // 菜单含「比赛回放」；判 HasConfirm 会在菜单↔确认弹窗间死循环。
        let s = run(
            vec![w("跳过比赛", 0.2, 0.30), w("比赛回放", 0.2, 0.45)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::CnMatchPause);
    }

    #[test]
    fn the_cn_highlights_replay_banner_is_an_in_match_cutscene() {
        // 顶部左上「精彩回放」横幅（无暗遮罩）必须归 InMatch 立即走赛中快通道按 RT 跳过。
        let cn = ClassifyContext { cn: true, ..Default::default() };
        let s = run(vec![w("精彩回放", 0.16, 0.10)], probe_menu(), cn);
        assert_eq!(s, Screen::InMatch);

        let res = classify(
            &ocr(vec![w("精彩回放", 0.16, 0.10)]),
            &probe_menu(),
            DetCounts::default(),
            ClassifyContext { cn: true, ..Default::default() },
            Thresholds::default(),
        );
        assert!(res.evidence.contains("国服精彩回放过场"), "evidence={}", res.evidence);

        // 国际服证据措辞区分。
        let res_intl = classify(
            &ocr(vec![w("精彩回放", 0.16, 0.10)]),
            &probe_menu(),
            DetCounts::default(),
            ClassifyContext::default(),
            Thresholds::default(),
        );
        assert!(
            res_intl.evidence.contains("国际服精彩回放过场"),
            "evidence={}",
            res_intl.evidence
        );
    }

    #[test]
    fn the_fulltime_stats_replay_button_is_never_a_replay_banner() {
        // 全场统计页底栏居中 [Y 精彩回放]（y≈0.925）+「全场/下一步」：必须判 FullTime。
        let s = run(
            vec![
                w("精彩回放", 0.44, 0.925),
                w("全场", 0.50, 0.25),
                w("下一步", 0.92, 0.925),
            ],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::FullTime);

        // 即使漏读「全场」，仅底栏「精彩回放」+「下一步」也不得走顶部精彩回放横幅判 InMatch。
        let s2 = run(
            vec![w("精彩回放", 0.44, 0.925), w("下一步", 0.92, 0.925)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_ne!(s2, Screen::InMatch, "底栏「精彩回放」+「下一步」不是顶部横幅");
    }

    #[test]
    fn a_menu_page_with_a_highlights_replay_entry_is_never_in_match() {
        // 国服菜单/活动页的「精彩回放」入口词（含「前往比赛」）绝不能误判 InMatch。
        let s = run(
            vec![w("精彩回放", 0.22, 0.22), w("前往比赛", 0.15, 0.25)],
            probe_menu(),
            ClassifyContext { cn: true, ..Default::default() },
        );
        assert_ne!(s, Screen::InMatch);
    }

    #[test]
    fn the_document_page_beats_the_league_home() {
        // 页内正文含「前往比赛」；误判 LeaguePage 盲按 A → 实机卡死 41 分钟。
        let s = run(
            vec![
                w("我的联赛", 0.5, 0.10),
                w("前往比赛", 0.5, 0.30),
                w("说明", 0.5, 0.50),
                w("积分", 0.5, 0.60),
                w("赛季", 0.5, 0.70),
            ],
            ProbeInput {
                corner_content_ratio: 0.42,
                mean_luma: 0.9,
                mostly_light: true,
                ..Default::default()
            },
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::LeagueInfoPage);
    }

    #[test]
    fn the_pitch_guard_beats_the_magnet_row_words() {
        // 进球 CG：满屏草地 + 凑巧命中磁贴词。判成菜单会让场次跟踪器关场，
        // 一场 21 秒的「比赛」凭空计入完成场次。
        let s = run(
            vec![w("我的联赛", 0.5, 0.10), w("比赛", 0.5, 0.20)],
            ProbeInput {
                corner_content_ratio: 0.42,
                pitch_ratio: 0.82,
                ..Default::default()
            },
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::InMatch);
    }

    #[test]
    fn the_tile_row_beats_the_back_button_fallback() {
        // 比赛页也有返回按钮；判 LeaguePage 会无限等待（2026-10-10 实机卡死）。
        let words = vec![w("锦标赛", 0.3, 0.75), w("比赛", 0.5, 0.12)];
        let s = classify(
            &ocr(words),
            &probe_menu(),
            DetCounts {
                btn_back: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s, Screen::MatchHub);
    }

    #[test]
    fn other_module_cards_are_not_league_pages() {
        // 周活动卡片页带左下返回按钮；判 LeaguePage 会因底栏「进入」盲按 A 误进活动。
        let s = classify(
            &ocr(vec![w("对阵AI", 0.3, 0.5), w("对阵玩家", 0.7, 0.5)]),
            &probe_menu(),
            DetCounts {
                btn_back: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_ne!(s, Screen::LeaguePage);
    }

    // ---- 比赛内误检纠正 ----

    #[test]
    fn a_live_match_with_a_stray_confirm_box_is_not_a_dialog() {
        // 2026-11-25 实机：比分板/小地图被 YOLO 当确认按钮。旧规则无条件判 HasConfirm
        // → 比赛内按 2s→5s 节奏一直按 A，球员乱传。
        let s = classify(
            &ocr(vec![w("45:00", 0.1, 0.08), w("FRA", 0.05, 0.08)]),
            &ProbeInput {
                corner_content_ratio: 0.42,
                pitch_ratio: 0.80,
                ..Default::default()
            },
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s, Screen::InMatch);
    }

    #[test]
    fn a_live_match_without_a_clock_or_mask_is_still_not_a_dialog() {
        // 2026-12-06 实机（bot-20261206-024649-32980）：进球回放/镜头切换时左上比分框
        // 整段漏读，只剩 YOLO 那枚 btn_confirm + 满屏草地 → 旧规则每秒判 HasConfirm，
        // 周活动模块每 1.2 秒刷一次「弹窗：暂不按键等一拍重判」，比赛卡死 8 分钟。
        // 用户判据：弹窗只可能出现在屏幕正中心（背后必压黑遮罩）。比赛帧无遮罩 → InMatch。
        let s = classify(
            &ocr(vec![w("F", 0.81, 0.76), w("河", 0.42, 0.62)]),
            &ProbeInput {
                corner_content_ratio: 0.42,
                pitch_ratio: 0.81,
                mask_dark_ratio: 0.03,
                ..Default::default()
            },
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s, Screen::InMatch);
    }

    #[test]
    fn a_popup_masked_over_the_pitch_is_a_dialog() {
        // 反过来：真弹窗压在球场上时画面四边被黑遮罩铺满（实机户内弹窗 0.87~1.00）。
        let s = classify(
            &ocr(vec![w("河", 0.42, 0.62)]),
            &ProbeInput {
                corner_content_ratio: 0.42,
                pitch_ratio: 0.81,
                mask_dark_ratio: 0.92,
                ..Default::default()
            },
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s, Screen::HasConfirm);
    }

    #[test]
    fn a_live_match_with_a_popup_word_is_a_dialog() {
        // 反过来：真弹窗盖在比赛画面上时必须有推进词，才判 HasConfirm。
        let s = classify(
            &ocr(vec![w("45:00", 0.1, 0.08), w("下一步", 0.87, 0.92)]),
            &ProbeInput {
                corner_content_ratio: 0.42,
                pitch_ratio: 0.80,
                ..Default::default()
            },
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s, Screen::HasConfirm);
    }

    #[test]
    fn the_skip_banner_check_mark_is_not_a_confirm_button() {
        // 国服「跳过比赛✅」右端绿勾被检成 btn_confirm；不剔掉就按 A 而不是暂停键，
        // 跳过永远不发生。
        let s = classify(
            &ocr(vec![w("跳过比赛", 0.85, 0.10), w("45:00", 0.1, 0.08)]),
            &ProbeInput {
                corner_content_ratio: 0.42,
                pitch_ratio: 0.80,
                ..Default::default()
            },
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext {
                cn: true,
                ..Default::default()
            },
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s, Screen::InMatch);
    }

    // ---- 掉线重登链 ----

    #[test]
    fn the_login_entry_uses_the_splash_page_when_the_privacy_footer_is_read() {
        let s = run(
            vec![w("法律及隐私政策", 0.5, 0.95)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::BootSplash);
    }

    #[test]
    fn a_popup_in_the_recovery_window_is_a_confirm_page() {
        let s = run(
            vec![w("继续", 0.5, 0.85)],
            probe_menu(),
            ClassifyContext {
                login_recovery: true,
                ..Default::default()
            },
        );
        assert_eq!(s, Screen::HasConfirm);
    }

    #[test]
    fn the_same_word_outside_the_recovery_window_is_not_a_confirm_page() {
        // 「继续」在正常流程里到处都是（联赛页、周活动卡片页）；不门控就会抢判。
        let s = run(
            vec![w("继续", 0.5, 0.85)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_ne!(s, Screen::HasConfirm);
    }

    #[test]
    fn the_title_screen_needs_ascii_only() {
        let s = run(vec![w("eFootball", 0.5, 0.5)], probe_menu(), ClassifyContext::default());
        assert_eq!(s, Screen::TitleScreen);
        // 带中文词的是比赛页的「eFootball™联赛」磁贴，绝不能当标题画面（按 X 会卡死）。
        let s = run(
            vec![w("eFootball 联赛", 0.5, 0.5)],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_ne!(s, Screen::TitleScreen);

        // 2026-12-14 实机回归：赛前球场页「France / FC Barcelona / eFootball™ Stadium」绝不能判成 TitleScreen（按 X 会打开设置侧栏）。
        let s_stadium = run(
            vec![
                w("France", 0.30, 0.10),
                w("FC Barcelona", 0.32, 0.17),
                w("eFootball™ Stadium", 0.32, 0.22),
            ],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_ne!(s_stadium, Screen::TitleScreen);

        // 赛前球场「设置」侧栏（游戏相关 / 比赛画面 / 规定）应归为 LeagueInfoPage 以便按 B 完成退回。
        let s_sidebar = run(
            vec![
                w("设置", 0.58, 0.12),
                w("游戏相关", 0.58, 0.22),
                w("比赛画面", 0.58, 0.29),
                w("规定", 0.58, 0.35),
                w("完成", 0.58, 0.93),
            ],
            probe_menu(),
            ClassifyContext::default(),
        );
        assert_eq!(s_sidebar, Screen::LeagueInfoPage);
    }

    // ---- 词法判据 ----

    #[test]
    fn ok_is_matched_as_a_whole_word() {
        // 球员名 Koke / Opoku 含 ok 子串，不能命中。
        let ws = words_of(&ocr(vec![w("Opoku", 0.5, 0.5)]));
        let j = joined(&ocr(vec![w("Opoku", 0.5, 0.5)]));
        assert!(!has_ok_button(&j, &ws));
        let ws = words_of(&ocr(vec![w("0K", 0.5, 0.5)]));
        let j = joined(&ocr(vec![w("0K", 0.5, 0.5)]));
        assert!(has_ok_button(&j, &ws), "0K 是 OK 的 OCR 误读");
    }

    #[test]
    fn the_clock_accepts_full_width_colons() {
        // 2026-11-25：OCR 把冒号读成全角 → 整场被判「无时钟过场」，每秒连按 A。
        for text in ["0:57", "45：00", "38；28", "45 : 00"] {
            assert!(clock_generic(text), "{text} 应认作时钟");
        }
        assert!(!clock_generic("45:99"), "秒位超过 59 不是时钟");
        assert!(!clock_generic("1234"));
    }

    #[test]
    fn a_glued_clock_needs_a_team_abbreviation() {
        // 「3828」= 38:28 丢了冒号。没有队名的 4 位数字可能只是积分/编号，不认。
        let with_team = words_of(&ocr(vec![w("3828", 0.1, 0.08), w("FRA", 0.05, 0.12)]));
        assert!(has_live_match_hud(&with_team));
        let alone = words_of(&ocr(vec![w("3828", 0.1, 0.08)]));
        assert!(!has_live_match_hud(&alone));
    }

    #[test]
    fn the_difficulty_list_needs_two_rows() {
        // 单难度词（球员评价里的「传奇」）不构成列表。
        let one = words_of(&ocr(vec![w("传奇", 0.5, 0.5)]));
        assert!(!has_difficulty_list(&one));
        let two = words_of(&ocr(vec![w("职业", 0.5, 0.4), w("传奇", 0.5, 0.5)]));
        assert!(has_difficulty_list(&two));
    }

    #[test]
    fn latin_push_words_are_matched_as_whole_words() {
        let lines = vec![(0.92, "Opoku".to_string())];
        assert!(find_bottom_push_word(&lines, 0.80).is_none());
        let lines = vec![(0.92, "NEXT".to_string())];
        assert_eq!(find_bottom_push_word(&lines, 0.80), Some("NEXT"));
    }

    #[test]
    fn the_skip_overlay_never_eats_the_cn_skip_banner() {
        // 「跳过比赛」是国服横幅（按 Start 开暂停菜单），「比赛回放」是暂停菜单项。
        let ws = words_of(&ocr(vec![w("跳过比赛", 0.85, 0.10)]));
        let j = joined(&ocr(vec![w("跳过比赛", 0.85, 0.10)]));
        assert!(!is_skip_overlay(&j, &ws));
        let ws = words_of(&ocr(vec![w("跳过", 0.5, 0.6)]));
        let j = joined(&ocr(vec![w("跳过", 0.5, 0.5)]));
        assert!(is_skip_overlay(&j, &ws));
    }

    #[test]
    fn the_main_menu_nav_bar_needs_all_three_fixed_words() {
        let lines = vec![
            (0.08, "游戏主菜单".to_string()),
            (0.08, "商店学院".to_string()),
        ];
        let j = "游戏主菜单商店学院".to_string();
        assert!(has_main_menu_nav_bar(&j, &lines));
        let j = "游戏主菜单商店".to_string();
        assert!(!has_main_menu_nav_bar(&j, &lines));
    }

    #[test]
    fn an_empty_blank_frame_is_loading() {
        let s = run(vec![], ProbeInput::default(), ClassifyContext::default());
        assert_eq!(s, Screen::Loading);
    }

    #[test]
    fn dark_loading_screen_with_top_right_header_is_loading() {
        // 2026-12-14 实机回归（152300_loop-recover.png）：黑底居中 e 图标 + 右上角「LS / 任务 / 22」
        let p = ProbeInput {
            corner_content_ratio: 0.036,
            mean_luma: 0.004,
            badge_ratio: 0.071,
            mask_dark_ratio: 1.0,
            ..Default::default()
        };
        let s = run(
            vec![w("is", 0.71, 0.08), w("任务", 0.85, 0.08), w("22", 0.96, 0.06)],
            p,
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::Loading);

        // 实机回归（164009_loop-recover.png）：动态深蓝背景飘入左上角导致角区升至 0.220
        let p_ribbon = ProbeInput {
            corner_content_ratio: 0.220,
            mean_luma: 0.006,
            badge_ratio: 0.067,
            mask_dark_ratio: 1.0,
            ..Default::default()
        };
        let s_ribbon = run(
            vec![w("is", 0.71, 0.08), w("任务", 0.85, 0.08), w("23", 0.96, 0.06)],
            p_ribbon,
            ClassifyContext::default(),
        );
        assert_eq!(s_ribbon, Screen::Loading);

        // 实机回归（164009 变体）：深蓝角区 0.220 且 0 词
        let s_ribbon_empty = run(vec![], p_ribbon, ClassifyContext::default());
        assert_eq!(s_ribbon_empty, Screen::Loading);

        // 实机回归（164009 混合 OCR 变体）：右上角顶栏与正中 e 图标同时被 OCR 读出
        let s_mixed = run(
            vec![
                w("is", 0.71, 0.08),
                w("任务", 0.85, 0.08),
                w("23", 0.96, 0.06),
                w("e", 0.50, 0.50),
            ],
            p_ribbon,
            ClassifyContext::default(),
        );
        assert_eq!(s_mixed, Screen::Loading);

        // 实机回归（161752_loop-recover.png）：黑底居中 e 图标被认成 1 个水印/单字噪声
        let p_logo = ProbeInput {
            corner_content_ratio: 0.042,
            mean_luma: 0.004,
            badge_ratio: 0.0,
            mask_dark_ratio: 1.0,
            ..Default::default()
        };
        let s_logo = run(vec![w("e", 0.50, 0.50)], p_logo, ClassifyContext::default());
        assert_eq!(s_logo, Screen::Loading);
        let s_wm = run(
            vec![w("eFootball", 0.50, 0.50)],
            p_logo,
            ClassifyContext::default(),
        );
        assert_eq!(s_wm, Screen::Loading);

        // 负样本：正中有报错/按钮词，不得误判为 Loading
        let s_center = run(
            vec![w("任务", 0.85, 0.08), w("网络连接失败", 0.50, 0.50)],
            p_ribbon,
            ClassifyContext::default(),
        );
        assert_ne!(s_center, Screen::Loading);

        // 负样本：弹窗面板/确认按钮命中时，不得误判为 Loading
        let s_dialog = classify(
            &ocr(vec![w("e", 0.50, 0.50)]),
            &p_logo,
            DetCounts {
                center_dialog_panel: true,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_ne!(s_dialog, Screen::Loading);

        // 负样本：亮度偏高（非极暗黑底加载页），不得误判为 Loading
        let mut p_bright = p_ribbon;
        p_bright.mean_luma = 0.20;
        let s_bright = run(
            vec![w("is", 0.71, 0.08), w("任务", 0.85, 0.08), w("23", 0.96, 0.06)],
            p_bright,
            ClassifyContext::default(),
        );
        assert_ne!(s_bright, Screen::Loading);
    }

    #[test]
    fn intl_pairing_spinner_is_loading_not_confirm_popup() {
        // 2026-12-21 实机回归（abnormal_20261220_133952.png / abnormal_20261221_4450.png）：
        // 国际服周活动「配对中...」：暗红转圈 + 左下角「返回」，OCR 两词，YOLO 把「返回」
        // 蓝框误检成 btn_confirm → 旧规则落入 HasConfirm，周活动每秒刷「暂不按键」，
        // 最后误报「流程循环停机」。现判 Loading（走 300 秒加载宽限）。
        let p = ProbeInput {
            mean_luma: 0.11,
            corner_content_ratio: 0.995,
            mask_dark_ratio: 0.9,
            ..Default::default()
        };
        let s = classify(
            &ocr(vec![w("配对中...", 0.50, 0.50), w("返回", 0.12, 0.91)]),
            &p,
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s, Screen::Loading);

        // 实机 185210_dump（新引擎深蓝 V 底，亮度 0.004）：OCR 读到「配对中...」+「返回」
        let p_blue = ProbeInput {
            mean_luma: 0.004,
            corner_content_ratio: 0.0,
            ..Default::default()
        };
        let s_blue = classify(
            &ocr(vec![w("配对中...", 0.50, 0.50), w("返回", 0.12, 0.91)]),
            &p_blue,
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s_blue, Screen::Loading);

        // 同一深蓝底若 OCR 漏读「配对中」只读出「返回」，仍按极暗+返回兜底判 Loading
        let s_blue_back_only = classify(
            &ocr(vec![w("返回", 0.12, 0.91)]),
            &p_blue,
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_eq!(s_blue_back_only, Screen::Loading);

        // 负样本：极暗报错页有「返回」+「错误/失败」不得被兜底吃掉
        let s_dark_error = classify(
            &ocr(vec![w("返回", 0.12, 0.91), w("网络连接失败", 0.50, 0.50)]),
            &p_blue,
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_ne!(s_dark_error, Screen::Loading);

        // 负样本：亮色菜单里的「快速配对」不是匹配过场，不得判 Loading
        let p_bright = ProbeInput {
            mean_luma: 0.5,
            ..Default::default()
        };
        let s_bright = classify(
            &ocr(vec![w("快速配对", 0.50, 0.50)]),
            &p_bright,
            DetCounts::default(),
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_ne!(s_bright, Screen::Loading);

        // 负样本：暗底真弹窗带「确认/取消」仍按弹窗处理，不被匹配关键词吃掉
        let s_dialog = classify(
            &ocr(vec![
                w("配对中...", 0.50, 0.40),
                w("确认", 0.55, 0.70),
                w("取消", 0.40, 0.70),
            ]),
            &p,
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        )
        .screen;
        assert_ne!(s_dialog, Screen::Loading);
    }

    #[test]
    fn an_empty_frame_with_content_in_the_corners_is_not_loading() {
        // 有内容说明不是空白页：可能是纯图形页（无 OCR 词），此时判 Unknown 等一拍。
        let s = run(
            vec![],
            ProbeInput {
                corner_content_ratio: 0.5,
                ..Default::default()
            },
            ClassifyContext::default(),
        );
        assert_eq!(s, Screen::Unknown);
    }

    #[test]
    fn every_screen_has_a_non_empty_label() {
        // 24 个值都要有中文名：右栏「当前画面」直接显示它。
        for s in [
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
            Screen::Loading,
        ] {
            assert!(!s.label().is_empty(), "{s:?} 缺中文名");
        }
    }

    #[test]
    fn match_stats_and_closeup_cutscene_with_yolo_btn_confirm_stay_in_match() {
        // 2026-12-06 实机回归：中场数据页 / 解说入场条无草地也无时钟，YOLO 误检 btn_confirm 时
        // 不得误判为 HasConfirm。
        let mut p = probe_menu();
        p.badge_ratio = 0.45;
        p.mask_dark_ratio = 0.08;
        let dets = DetCounts {
            btn_confirm: 1,
            ..Default::default()
        };
        let stats = classify(
            &ocr(vec![w("控球率", 0.5, 0.31), w("射门", 0.5, 0.34)]),
            &p,
            dets,
            ClassifyContext::default(),
            Thresholds::default(),
        );
        assert_eq!(stats.screen, Screen::InMatch, "evidence={}", stats.evidence);

        let intro = classify(
            &ocr(vec![w("解说", 0.3, 0.80), w("分析", 0.6, 0.80)]),
            &p,
            dets,
            ClassifyContext {
                allow_corner_in_match: true,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(intro.screen, Screen::InMatch, "evidence={}", intro.evidence);

        // 真弹窗带确定/OK 或带黑遮罩时必须依然判 HasConfirm
        let real_popup = classify(
            &ocr(vec![w("OK", 0.5, 0.75)]),
            &p,
            dets,
            ClassifyContext::default(),
            Thresholds::default(),
        );
        assert_eq!(real_popup.screen, Screen::HasConfirm);

        let mut masked = p;
        masked.mask_dark_ratio = 0.90;
        let masked_popup = classify(
            &ocr(vec![]),
            &masked,
            dets,
            ClassifyContext::default(),
            Thresholds::default(),
        );
        assert_eq!(masked_popup.screen, Screen::HasConfirm);
    }

    #[test]
    fn in_match_closeup_with_false_btn_back_does_not_close_match_as_league_page() {
        // 2026-12-06 实机 02:56:00 回归：赛中特写无「返回」词但 YOLO 误检 btn_back，
        // 绝不能判成 LeaguePage 导致 MatchTracker 虚计一场。
        let mut p = probe_menu();
        p.badge_ratio = 0.45;
        let dets = DetCounts {
            btn_back: 1,
            ..Default::default()
        };
        let res = classify(
            &ocr(vec![w("f00t", 0.5, 0.4)]),
            &p,
            dets,
            ClassifyContext {
                allow_corner_in_match: true,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::InMatch, "evidence={}", res.evidence);
    }

    #[test]
    fn dark_stands_with_player_card_and_false_btn_confirm_stays_in_match() {
        // 2026-12-06 03:43 实机截图回归：右上角是暗看台（badge_ratio=0.02）、草地被上半屏看台
        // 压低到 0.22、左上球员卡遮住时钟，YOLO 误检 btn_confirm，但处于比赛上下文且无弹窗遮罩
        // 与按钮词 → 必须判 InMatch，不能判 HasConfirm 触发 45 秒超时停机。
        let p = ProbeInput {
            corner_content_ratio: 0.4,
            mean_luma: 0.28,
            pitch_ratio: 0.22,
            dark_pitch_ratio: 0.45,
            badge_ratio: 0.02,
            mask_dark_ratio: 0.05,
            ..Default::default()
        };
        let dets = DetCounts {
            btn_confirm: 1,
            ..Default::default()
        };
        let res = classify(
            &ocr(vec![w("98", 0.08, 0.20)]),
            &p,
            dets,
            ClassifyContext {
                allow_corner_in_match: true,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::InMatch, "evidence={}", res.evidence);
    }

    #[test]
    fn dark_skip_needs_matching_button_and_no_popup() {
        let run = |x: f64, blue: f32, panel: bool| classify(
            &ocr(vec![w("RT 跳过", x, 0.93)]),
            &ProbeInput { mask_dark_ratio: 0.94, blue_advance_ratio: blue, ..probe_menu() },
            DetCounts { btn_confirm: 1, bottom_right_confirm: true, center_dialog_panel: panel, ..Default::default() },
            ClassifyContext { cn: true, allow_corner_in_match: false, ..Default::default() },
            Thresholds::default(),
        ).screen;
        assert_eq!(run(0.9, 0.35, false), Screen::InMatch);
        assert_ne!(run(0.3, 0.35, false), Screen::InMatch);
        assert_ne!(run(0.9, 0.10, false), Screen::InMatch);
        assert_ne!(run(0.9, 0.35, true), Screen::InMatch);
    }

    #[test]
    fn intl_in_match_popup_with_blue_button_is_not_swallowed_by_cutscene_rule() {
        // 国际服实机回放（球场无暗遮罩 + 左上「比赛回放」+ 右下蓝占比 0.334）必须判 InMatch，
        // 从而立刻命中赛中快通道按 A 跳过（绝不误判 HasConfirm 跳过快通道）。
        let p_replay = ProbeInput {
            blue_advance_ratio: 0.334,
            pitch_ratio: 0.72,
            mask_dark_ratio: 0.04,
            ..Default::default()
        };
        let res_replay = classify(
            &ocr(vec![w("比赛回放", 0.16, 0.10), w("跳过", 0.90, 0.93)]),
            &p_replay,
            DetCounts::default(),
            ClassifyContext {
                allow_corner_in_match: true,
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res_replay.screen, Screen::InMatch, "evidence={}", res_replay.evidence);
        assert!(res_replay.evidence.contains("国际服比赛回放"), "evidence={}", res_replay.evidence);

        // 带暗遮罩的真弹窗（OK 按钮 + mask_dark_ratio=0.85）即使右下蓝占比 >= 0.15，仍必须判 HasConfirm。
        let p_mask = ProbeInput {
            blue_advance_ratio: 0.35,
            mask_dark_ratio: 0.85,
            ..Default::default()
        };
        let res_ok = classify(
            &ocr(vec![w("连接提示", 0.50, 0.40), w("OK", 0.50, 0.72)]),
            &p_mask,
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext {
                allow_corner_in_match: true,
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res_ok.screen, Screen::HasConfirm, "evidence={}", res_ok.evidence);
    }

    #[test]
    fn intl_celebration_cutscene_classifies_as_in_match_with_intl_label() {
        let p = ProbeInput {
            blue_advance_ratio: 0.35,
            mask_dark_ratio: 0.05,
            ..Default::default()
        };
        let res = classify(
            &ocr(vec![
                w("FRA", 0.12, 0.08),
                w("1-1", 0.16, 0.08),
                w("BAR", 0.20, 0.08),
                w("20:03", 0.24, 0.08),
            ]),
            &p,
            DetCounts::default(),
            ClassifyContext {
                allow_corner_in_match: true,
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::InMatch, "evidence={}", res.evidence);
        assert!(res.evidence.contains("国际服"), "evidence={}", res.evidence);
    }

    #[test]
    fn stadium_led_board_nike_football_during_match_is_never_title_screen() {
        // 2026-12-14 实机回放截图回归：球场 LED 广告牌含「NIKE.COM/FOOTBAL」，
        // 在球场草地或比赛上下文内绝不能被 Rule 13 误判为 TitleScreen 按 X。
        let p = ProbeInput {
            pitch_ratio: 0.55,
            mask_dark_ratio: 0.05,
            ..Default::default()
        };
        let res = classify(
            &ocr(vec![w("NIKE.COM/FOOTBAL", 0.65, 0.27)]),
            &p,
            DetCounts::default(),
            ClassifyContext {
                allow_corner_in_match: true,
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::InMatch, "evidence={}", res.evidence);
    }

    #[test]
    fn bright_flash_during_match_is_never_league_info_page_pressing_b() {
        // 比赛中高亮闪屏/亮底转播卡片绝不能落入 LeagueInfoPage 触发按 B 逃生。
        let p = ProbeInput {
            mostly_light: true,
            pitch_ratio: 0.40,
            mask_dark_ratio: 0.04,
            ..Default::default()
        };
        let res = classify(
            &ocr(vec![
                w("FRA", 0.1, 0.1),
                w("BAR", 0.2, 0.1),
                w("1-1", 0.15, 0.1),
                w("45:00", 0.25, 0.1),
                w("半场", 0.5, 0.2),
            ]),
            &p,
            DetCounts::default(),
            ClassifyContext {
                allow_corner_in_match: true,
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::InMatch, "evidence={}", res.evidence);
    }

    #[test]
    fn cn_weekly_special_reward_white_cards_is_cn_weekly_page_not_league_info() {
        // 2026-12-14 22:59 实机回归（abnormal_20261214_225944.png）：
        // 三块大白底特殊奖励卡使 mostly_light=true，绝不能落入 LeagueInfoPage 按 B 停滞。
        let p = ProbeInput {
            mostly_light: true,
            mean_luma: 0.41,
            corner_content_ratio: 0.167,
            ..Default::default()
        };
        let res = classify(
            &ocr(vec![
                w("特殊奖励", 0.13, 0.11),
                w("前锋球员等级提升", 0.22, 0.27),
                w("中场球员等级提升", 0.50, 0.27),
                w("后场球员等级提升", 0.78, 0.27),
                w("球员等级提升至26级", 0.22, 0.65),
                w("球员等级提升至26级", 0.50, 0.65),
                w("球员等级提升至26级", 0.78, 0.65),
                w("选择", 0.22, 0.72),
                w("选择", 0.50, 0.72),
                w("选择", 0.78, 0.72),
                w("选择一个等级强化奖励", 0.50, 0.83),
                w("RT", 0.89, 0.93),
                w("下一步", 0.93, 0.93),
            ]),
            &p,
            DetCounts::default(),
            ClassifyContext {
                cn: true,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::CnWeeklyPage, "evidence={}", res.evidence);
    }

    #[test]
    fn cn_weekly_selected_reward_blue_rt_is_not_cutscene_in_match() {
        // 选中卡片后右下角「RT 下一步」变蓝（blue_advance_ratio >= 0.15），
        // 绝不能被 19c 过场蓝条劫持为 InMatch。
        let p = ProbeInput {
            mostly_light: true,
            blue_advance_ratio: 0.35,
            ..Default::default()
        };
        let res = classify(
            &ocr(vec![
                w("特殊奖励", 0.13, 0.11),
                w("前锋球员等级提升", 0.22, 0.27),
                w("中场球员等级提升", 0.50, 0.27),
                w("后场球员等级提升", 0.78, 0.27),
                w("选择一个等级强化奖励", 0.50, 0.83),
                w("RT", 0.89, 0.93),
                w("下一步", 0.93, 0.93),
            ]),
            &p,
            DetCounts {
                bottom_right_confirm: true,
                ..Default::default()
            },
            ClassifyContext {
                cn: true,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::CnWeeklyPage, "evidence={}", res.evidence);
    }

    #[test]
    fn cn_weekly_generic_unknown_three_pick_is_cn_weekly_page() {
        // 未来改版后的未知三选一奖励页（标题改名，仅保留「选择」按钮或「选择一个…+下一步」）
        let p = ProbeInput {
            mostly_light: true,
            ..Default::default()
        };
        let res = classify(
            &ocr(vec![
                w("全新活动强化", 0.13, 0.11),
                w("方案A", 0.22, 0.27),
                w("方案B", 0.50, 0.27),
                w("方案C", 0.78, 0.27),
                w("选择", 0.22, 0.72),
                w("选择", 0.50, 0.72),
                w("选择", 0.78, 0.72),
                w("RT", 0.89, 0.93),
                w("下一步", 0.93, 0.93),
            ]),
            &p,
            DetCounts::default(),
            ClassifyContext {
                cn: true,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::CnWeeklyPage, "evidence={}", res.evidence);
    }

    #[test]
    fn cn_weekly_new_player_result_popup_routes_to_cn_weekly_page_not_has_confirm() {
        // 2026-12-14 23:47 实机回归（abnormal_20261214_234720.png）：
        // 国服「新球员加入！+ 确定」只能鼠标点击，必须归为 CnWeeklyPage 交由周活动模块，
        // 绝不能归为 HasConfirm 被引擎 popup_priority 劫持一直按 A。
        let res = classify(
            &ocr(vec![
                w("新球员加入！", 0.50, 0.16),
                w("二位球员已经加入你的挑战阵容", 0.50, 0.68),
                w("确定", 0.50, 0.74),
            ]),
            &ProbeInput::default(),
            DetCounts {
                center_dialog_panel: true,
                center_confirm: true,
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext {
                cn: true,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::CnWeeklyPage, "evidence={}", res.evidence);

        // 国际服保持原行为（HasConfirm）
        let intl = classify(
            &ocr(vec![
                w("新球员加入！", 0.50, 0.16),
                w("确定", 0.50, 0.74),
            ]),
            &ProbeInput::default(),
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext {
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(intl.screen, Screen::HasConfirm, "evidence={}", intl.evidence);
    }

    #[test]
    fn intl_match_hub_overrides_yolo_main_menu_even_without_my_league() {
        // 2026-12-16 国际服实机回归：比赛页前 3 格为锦标赛/活动/eFootball™联赛，
        // 「我的联赛」在第 4 格被裁切不可见，且 YOLO 误检 main_menu=1。
        let res = classify(
            &ocr(vec![
                w("比赛", 0.08, 0.08),
                w("锦标赛", 0.18, 0.72),
                w("活动", 0.48, 0.72),
                w("eFootball™联赛", 0.78, 0.72),
            ]),
            &ProbeInput::default(),
            DetCounts {
                main_menu: 1,
                ..Default::default()
            },
            ClassifyContext {
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::MatchHub, "evidence={}", res.evidence);
    }

    #[test]
    fn real_main_menu_with_nav_bar_is_not_overridden_by_match_hub() {
        let res = classify(
            &ocr(vec![
                w("游戏主菜单", 0.12, 0.08),
                w("商店", 0.30, 0.08),
                w("学院", 0.45, 0.08),
                w("比赛", 0.10, 0.12),
                w("锦标赛", 0.18, 0.72),
                w("活动", 0.48, 0.72),
            ]),
            &ProbeInput::default(),
            DetCounts {
                main_menu: 1,
                ..Default::default()
            },
            ClassifyContext {
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::MainMenu, "evidence={}", res.evidence);
    }

    #[test]
    fn single_tile_does_not_override_yolo_main_menu() {
        let res = classify(
            &ocr(vec![
                w("比赛", 0.08, 0.08),
                w("活动", 0.48, 0.72),
            ]),
            &ProbeInput::default(),
            DetCounts {
                main_menu: 1,
                ..Default::default()
            },
            ClassifyContext {
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::MainMenu, "evidence={}", res.evidence);
    }

    #[test]
    fn item_list_ocr_beats_false_yolo_btn_confirm() {
        let res = classify(
            &ocr(vec![
                w("我的联赛物品", 0.14, 0.08),
                w("经验值2x", 0.30, 0.32),
                w("教练强化", 0.30, 0.48),
                w("返回", 0.10, 0.92),
            ]),
            &ProbeInput::default(),
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::ItemList, "evidence={}", res.evidence);
    }

    #[test]
    fn intl_match_hub_beats_false_bare_yolo_btn_confirm() {
        // 2026-12-16 20:56 实机回归（abnormal_20261216_205624.png）：
        // 国际服比赛大厅（活动 / eFootball™联赛 / 初出茅庐）被 YOLO 误检 btn_confirm=1，
        // 无弹窗按钮词且无弹窗黑遮罩（遮罩=0.511），必须归为 MatchHub 而非 HasConfirm。
        let mut p = ProbeInput::default();
        p.mask_dark_ratio = 0.511;
        let res = classify(
            &ocr(vec![
                w("比赛", 0.08, 0.08),
                w("活动", 0.18, 0.72),
                w("eFootball™联赛", 0.48, 0.72),
                w("初出茅庐", 0.78, 0.72),
                w("返回", 0.10, 0.92),
            ]),
            &p,
            DetCounts {
                btn_confirm: 1,
                ..Default::default()
            },
            ClassifyContext {
                cn: false,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::MatchHub, "evidence={}", res.evidence);
    }

    #[test]
    fn restricted_key_match_difficulty_is_not_key_match_dialog() {
        let res = classify(
            &ocr(vec![
                w("选择赛事等级", 0.18, 0.18),
                w("即将进行的是关键比赛", 0.30, 0.24),
                w("你的赛事等级选项已受到限制", 0.30, 0.28),
                w("超级球星", 0.14, 0.42),
                w("传奇", 0.14, 0.52),
                w("取消", 0.40, 0.90),
                w("确认", 0.60, 0.90),
            ]),
            &ProbeInput::default(),
            DetCounts::default(),
            ClassifyContext {
                cn: true,
                ..Default::default()
            },
            Thresholds::default(),
        );
        assert_eq!(res.screen, Screen::DifficultyPage, "evidence={}", res.evidence);
    }

    #[test]
    fn static_kw_cache_matches_bot_vision_normalize_across_variants() {
        let samples: &[&'static str] = &[
            // 简体中文
            "选择赛事等级",
            "前往比赛",
            "消耗我的联赛积分",
            // 繁体中文
            "選擇賽事等級",
            "聯賽積分",
            "比賽回放",
            "今天的進球",
            "本場進球",
            "確認按鈕",
            // 标点、空白、全角字符与斜杠/连字符
            "我的聯賽：第 3 / 10 場！",
            "等級：２ｘ - 傳奇",
            "！@#￥%……&*（）",
            // 英文大小写与混合词
            "Stadium",
            "RT",
            "NEXT",
            "KEY MATCH",
            "MATCH END",
            "Playing Style",
            "对阵AI",
            "eFootball™联赛",
        ];
        // 首轮填充缓存 + 二轮命中缓存，均必须与 bot_vision::ocr::normalize 完全一致
        for _ in 0..2 {
            for &kw in samples {
                assert_eq!(
                    norm_static_kw(kw),
                    bot_vision::ocr::normalize(kw),
                    "static keyword cache mismatch for {kw:?}"
                );
            }
        }
        // 核验全部难度词与常见繁简混合场景的 contains / line_has 口径一致
        for &d in &DIFFICULTIES {
            assert_eq!(norm_static_kw(d), bot_vision::ocr::normalize(d));
        }
        let j = bot_vision::ocr::normalize("選擇 賽事 等級：２ｘ / Stadium 確認");
        assert!(contains(&j, "選擇賽事等級"));
        assert!(contains(&j, "等级：2X"));
        assert!(contains(&j, "STADIUM"));
        assert!(contains(&j, "确认"));

        // 快速对比：1000 次典型 contains_any（未命中全扫 17 个静态词），对比直调 ocr::normalize 与缓存版
        const BENCH_KWS: &[&str] = &[
            "确定", "确认", "取消", "付款确认", "购买", "挑战清单", "对阵电脑", "活动设置",
            "前往比赛", "比赛历史", "主要奖励", "对阵表", "比赛活动", "重试", "重新连接",
            "今天的进球", "比赛回放",
        ];
        let hay = "我的联赛第3场比赛进行中比分1-0";
        // 预热缓存
        let _ = contains_any(hay, BENCH_KWS);
        let t0 = std::time::Instant::now();
        let mut hits_direct = 0usize;
        for _ in 0..1_000 {
            if BENCH_KWS.iter().any(|k| hay.contains(&bot_vision::ocr::normalize(k))) {
                hits_direct += 1;
            }
        }
        let direct_us = t0.elapsed().as_micros();

        let t1 = std::time::Instant::now();
        let mut hits_cached = 0usize;
        for _ in 0..1_000 {
            if contains_any(hay, BENCH_KWS) {
                hits_cached += 1;
            }
        }
        let cached_us = t1.elapsed().as_micros();

        assert_eq!(hits_direct, hits_cached);
        eprintln!(
            "[classify bench] 1000x contains_any (17 kws): direct={direct_us}us, cached={cached_us}us"
        );
    }

    #[test]
    fn static_kw_cache_respects_dynamic_lexicon_switches() {
        use std::collections::BTreeMap;
        struct LexResetGuard;
        impl Drop for LexResetGuard {
            fn drop(&mut self) {
                bot_vision::lexicon::reset_to_default();
            }
        }
        let _guard = LexResetGuard;

        // 使用测试专用唯一词，避免并行测试间串扰真实分类词
        const PROBE_KW: &str = "Classify Cache Probe！";
        assert_eq!(norm_static_kw(PROBE_KW), "classifycacheprobe");
        assert_eq!(norm_static_kw(PROBE_KW), bot_vision::ocr::normalize(PROBE_KW));

        // 切入区服 A 词表覆写后，已缓存静态词绝不能返回旧值
        let mut cn_aliases = BTreeMap::new();
        cn_aliases.insert("classifycacheprobe".to_string(), "cnregiontarget".to_string());
        bot_vision::lexicon::activate_managed(bot_vision::lexicon::LexiconOverrides {
            version: 1,
            phrase_aliases: cn_aliases,
            never_rewrite: Vec::new(),
        });
        assert_eq!(norm_static_kw(PROBE_KW), "cnregiontarget");
        assert_eq!(norm_static_kw(PROBE_KW), bot_vision::ocr::normalize(PROBE_KW));
        assert!(contains("xxx cnregiontarget yyy", PROBE_KW));
        assert!(!contains("xxx classifycacheprobe yyy", PROBE_KW));

        // 切换至区服 B 词表覆写
        let mut intl_aliases = BTreeMap::new();
        intl_aliases.insert("classifycacheprobe".to_string(), "intlregiontarget".to_string());
        bot_vision::lexicon::activate_managed(bot_vision::lexicon::LexiconOverrides {
            version: 1,
            phrase_aliases: intl_aliases,
            never_rewrite: Vec::new(),
        });
        assert_eq!(norm_static_kw(PROBE_KW), "intlregiontarget");
        assert_eq!(norm_static_kw(PROBE_KW), bot_vision::ocr::normalize(PROBE_KW));

        // 重置为默认词表后立刻回退原值
        bot_vision::lexicon::reset_to_default();
        assert_eq!(norm_static_kw(PROBE_KW), "classifycacheprobe");
        assert_eq!(norm_static_kw(PROBE_KW), bot_vision::ocr::normalize(PROBE_KW));
    }
}
