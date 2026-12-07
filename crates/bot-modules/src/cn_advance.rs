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
pub fn use_foreground_click(attempt: u32) -> bool {
    attempt >= FOREGROUND_CLICK_FROM_ATTEMPT
        && (attempt - FOREGROUND_CLICK_FROM_ATTEMPT) % FOREGROUND_CLICK_EVERY == 0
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

/// 在帧上找推进按钮的落点（归一化）：先看**下半屏**（y>0.55）里的推进词，取最靠下、
/// 同高取最靠右的一枚；OCR 整帧漏读按钮字时（段位积分页常见）交给调用方的兜底坐标。
///
/// 分两档的理由见模块文档：整词/短行（长度 ≤ 关键词+2，如「确定」「RT下一步」）优先，
/// 只有整帧都找不到短行时才退回合并长行的中心。
pub fn find_button(ocr: &OcrResult, words: &[&str]) -> Option<(f64, f64, &'static str)> {
    let keys: Vec<&str> = if words.is_empty() {
        ADVANCE_WORDS.to_vec()
    } else {
        words.to_vec()
    };

    // 第一档：单独的词（未被行合并拉长）—— 中心点一定落在按钮上。
    let mut compact: Option<&bot_vision::OcrWord> = None;
    for w in &ocr.words {
        if w.center_y() < 0.55 {
            continue; // 顶栏页签/标题行不参与（推进键只在下半屏）
        }
        let norm = w.norm();
        let Some(key) = keys.iter().find(|k| norm.contains(*k)) else {
            continue;
        };
        // 词文本长度不超过「关键词 + 2」才认为是整词/短行。
        let len = norm.norm().chars().count();
        if len > key.chars().count() + 2 {
            continue;
        }
        if compact.is_none() || better(w, compact.unwrap()) {
            compact = Some(w);
        }
    }
    if let Some(w) = compact {
        return Some((w.x, w.y, "按钮位置"));
    }

    // 第二档：合并长行的中心（长行中心不可信，但总比没有落点强）。
    let mut row: Option<&bot_vision::OcrLine> = None;
    let lines = ocr.lines();
    for l in &lines {
        if l.y < 0.55 {
            continue;
        }
        let norm = bot_vision::OcrText::new(&l.text);
        if !keys.iter().any(|k| norm.contains(*k)) {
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
        return ClickPoint::new(hit.x, hit.y, hit.where_);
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
            let pt = locate_click_point_with_frame(
                ctx.ocr,
                fallback,
                words,
                ctx.frame,
                attempt,
            );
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
            screen,
            ocr,
            streak,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            config: ModuleConfig::default(),
        }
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
    fn foreground_upgrades_only_after_eight_rounds_and_every_six() {
        for a in 1..8 {
            assert!(!use_foreground_click(a), "第 {a} 轮不该升级前台");
        }
        assert!(use_foreground_click(8));
        assert!(!use_foreground_click(9));
        assert!(!use_foreground_click(13));
        assert!(use_foreground_click(14));
        assert!(use_foreground_click(20));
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
}
