//! OCR 与目标检测框（YOLO）的统一融合层。
//!
//! # 解决什么问题
//!
//! * OCR 擅长读文字，但会把底部 `[B 返回] [Y 精彩回放] [RT 下一步]` 合并成一条宽行，
//!   也拿不到无文字按钮/高亮焦点框/图标的精确边界；
//! * YOLO26n 能给出 12 类控件的独立边界框（`btn_confirm` / `btn_back` / `key_prompt` /
//!   `dialog_box` / `item_row` / `focus_ring` / `check_mark` / `lock_icon` / `red_dot`），
//!   但不认识框里的具体文字含义；
//! * 本模块把二者在**同一归一化坐标系**下融合为结构化 UI 元素，并内建安全护栏：
//!   - 坐标约定：`UiWord.x/y` 为归一化中心坐标，`DetBox.x/y` 为归一化左上角坐标；
//!   - **禁止合并歧义**：同一个按钮框内若同时命中互相冲突的角色词（如「精彩回放」+「下一步」），
//!     标记 `ambiguous = true`，拒绝产出点击落点；
//!   - **遮挡一票否决**：位于独立弹窗 `dialog_box` 内部的页面底栏按钮会被标记 `occluded = true`；
//!   - **权限最小化**：本模块只提供定位与拦截证据，**永远不会**凭检测框本身授权付款/购买/兑换。

use crate::{DetBox, DetClass, OcrSnapshot, Screen};

/// 融合模块默认采信的最低 YOLO 置信度。
pub const FUSION_MIN_SCORE: f32 = 0.45;
/// YOLO 不确定置信度上限（低于该值视作困难样本，优先送入主动学习队列）。
pub const HARD_EXAMPLE_UNCERTAIN_MAX: f32 = 0.58;
/// 弹窗遮挡判定使用的更高置信度门槛（避免弱误检锁死正常页面）。
pub const DIALOG_OCCLUSION_MIN_SCORE: f32 = 0.55;
/// 单个推进按钮框允许的最大归一化宽度（防止跨多按钮的合并框混入点击候选）。
pub const MAX_SINGLE_BUTTON_W: f32 = 0.34;

/// 供融合层读取的轻量借用词项（避免在热路径克隆 `OcrSnapshot`）。
#[derive(Debug, Clone, Copy)]
pub struct UiWord<'a> {
    pub text: &'a str,
    /// 归一化 0..=1 **中心** X 坐标。
    pub x: f64,
    /// 归一化 0..=1 **中心** Y 坐标。
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl<'a> UiWord<'a> {
    /// 词中心 X（f32）。
    #[inline]
    pub fn cx(&self) -> f32 {
        self.x as f32
    }

    /// 词中心 Y（f32）。
    #[inline]
    pub fn cy(&self) -> f32 {
        self.y as f32
    }
}

/// 控件文本角色（用于安全分类与冲突检测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonRole {
    /// 确认/下一步/继续/前往比赛等低风险推进键。
    Confirm,
    /// 返回/取消类退出键。
    Back,
    /// 精彩回放/比赛回放（严禁赛后误点）。
    Replay,
    /// 付款/购买/兑换/签下/消耗/重新开始/放弃等危险操作。
    Dangerous,
    /// 含按键提示但未匹配具体语义。
    Prompt,
    /// 其他或无文字按钮。
    Other,
}

/// 融合后的按钮控件。
#[derive(Debug, Clone)]
pub struct FusedButton {
    pub box_: DetBox,
    /// 框内 OCR 文字按左→右拼接后的原文（去首尾空白）。
    pub text: String,
    /// 框内归一化后的标签（去空白、转小写、繁转简）。
    pub norm_text: String,
    pub role: ButtonRole,
    pub words_inside: usize,
    /// 是否同时命中了互相冲突的角色词（如「精彩回放」+「下一步」）。
    pub ambiguous: bool,
    /// 中心是否落在任意 `dialog_box` 之内（用于识别被弹窗覆盖的底栏按钮）。
    pub inside_dialog: bool,
    /// 是否与任意 `btn_back` 框显著重叠（仅用于非返回按钮的安全否决）。
    pub overlaps_back: bool,
    /// 跨帧空间追踪确认的连续稳定帧数（1 = 首帧观测，>=2 = 连续多帧一致）。
    pub stable_frames: u8,
}

impl FusedButton {
    /// 按钮框中心（归一化 `f64`，可直接交给 `SideEffect::Click`）。
    pub fn click_point(&self) -> (f64, f64) {
        (self.box_.cx() as f64, self.box_.cy() as f64)
    }

    /// 按钮安全内缩区内的拟人化随机落点（优化 4：消除同像素零抖动特征）。
    ///
    /// 采用两路均匀噪声相加形成的三角分布（中心概率最高、边缘趋零），并严格限制在
    /// 按钮中心 ±22% 宽高范围内，数学上保证 100% 落在按钮内部、绝不溢向邻近按钮。
    pub fn human_click_point(&self, seed: u64) -> (f64, f64) {
        let cx = self.box_.cx() as f64;
        let cy = self.box_.cy() as f64;
        let w = (self.box_.w as f64).max(0.0);
        let h = (self.box_.h as f64).max(0.0);
        if w < 0.01 || h < 0.01 {
            return (cx.clamp(0.01, 0.99), cy.clamp(0.01, 0.99));
        }
        let mut s = seed
            ^ (cx.to_bits().rotate_left(17))
            ^ (cy.to_bits().rotate_right(11))
            ^ 0x9e37_79b9_7f4a_7c15;
        let mut next_unit = || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            // 取高 24 位映射至 [0.0, 1.0]
            ((s >> 40) as f64) / ((1u64 << 24) as f64)
        };
        // 三角分布：落在 [-1.0, 1.0]，均值 0
        let tx = next_unit() - next_unit();
        let ty = next_unit() - next_unit();
        let rx = (w * 0.22).min(0.035);
        let ry = (h * 0.22).min(0.018);
        let x = (cx + tx * rx).clamp(
            (self.box_.x as f64 + w * 0.25).max(0.01),
            (self.box_.x as f64 + w * 0.75).min(0.99),
        );
        let y = (cy + ty * ry).clamp(
            (self.box_.y as f64 + h * 0.25).max(0.01),
            (self.box_.y as f64 + h * 0.75).min(0.99),
        );
        (x, y)
    }

    /// 剥离可选的按键前缀（`rt` / `a`）与尾部箭头符号，用于精确匹配按钮白名单。
    pub fn stripped_label(&self) -> &str {
        strip_key_affixes(&self.norm_text)
    }
}

/// 融合后的列表行 / 卡片（`item_row` / `player_card`）。
#[derive(Debug, Clone)]
pub struct FusedRow {
    pub box_: DetBox,
    pub text: String,
    pub focused: bool,
    pub focus_score: f32,
    pub checked: bool,
    pub locked: bool,
    pub has_red_dot: bool,
    pub stable_frames: u8,
}

/// 融合后的弹窗容器（`dialog_box`）。
#[derive(Debug, Clone)]
pub struct FusedDialog {
    pub box_: DetBox,
    pub text: String,
    pub has_confirm_btn: bool,
    pub has_back_btn: bool,
    pub is_dangerous: bool,
    pub stable_frames: u8,
}

/// 任意归一化框内的拟人化随机落点（`(x, y)` 为中心坐标，`w, h` 为宽高）。
///
/// 在中心 ±18% 宽高内做三角分布偏移，并严格夹在 `[x - 0.22*w ..= x + 0.22*w]`、
/// `[y - 0.22*h ..= y + 0.22*h]` 与 `[0.01..=0.99]` 内；极小尺寸（`w < 0.01 || h < 0.01`）
/// 时安全退化回夹紧后的中心点。
pub fn human_point_in_box(x: f64, y: f64, w: f64, h: f64, seed: u64) -> (f64, f64) {
    let w = if w.is_finite() { w.max(0.0) } else { 0.0 };
    let h = if h.is_finite() { h.max(0.0) } else { 0.0 };
    if w < 0.01 || h < 0.01 {
        return (x.clamp(0.01, 0.99), y.clamp(0.01, 0.99));
    }
    let mut s = seed
        ^ x.to_bits().rotate_left(17)
        ^ y.to_bits().rotate_right(11)
        ^ 0x9e37_79b9_7f4a_7c15;
    let mut next_unit = || {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        // 取高 24 位映射至 [0.0, 1.0]
        ((s >> 40) as f64) / ((1u64 << 24) as f64)
    };
    // 三角分布：落在 [-1.0, 1.0]，均值 0
    let tx = next_unit() - next_unit();
    let ty = next_unit() - next_unit();
    let x_lo = (x - 0.22 * w).max(0.01);
    let x_hi = (x + 0.22 * w).min(0.99);
    let y_lo = (y - 0.22 * h).max(0.01);
    let y_hi = (y + 0.22 * h).min(0.99);
    let px = if x_lo <= x_hi {
        (x + tx * (w * 0.18)).clamp(x_lo, x_hi)
    } else {
        x.clamp(0.01, 0.99)
    };
    let py = if y_lo <= y_hi {
        (y + ty * (h * 0.18)).clamp(y_lo, y_hi)
    } else {
        y.clamp(0.01, 0.99)
    };
    (px, py)
}

/// 一帧 OCR + YOLO 融合后的结构化界面视图。
#[derive(Debug, Clone, Default)]
pub struct UiScene {
    pub dialogs: Vec<FusedDialog>,
    pub buttons: Vec<FusedButton>,
    pub rows: Vec<FusedRow>,
    pub focus_rings: Vec<DetBox>,
}

const DANGEROUS_KEYWORDS: &[&str] = &[
    "付款确认",
    "确认购买",
    "购买",
    "消耗我的联赛积分",
    "确定兑换",
    "兑换",
    "确认签下",
    "签下",
    "重新开始",
    "放弃",
    "删除",
    "解除",
];

const REPLAY_KEYWORDS: &[&str] = &["精彩回放", "比赛回放", "回放"];
const BACK_KEYWORDS: &[&str] = &["返回", "取消", "关闭"];
const CONFIRM_KEYWORDS: &[&str] = &[
    "下一步",
    "继续",
    "前往比赛",
    "开始比赛",
    "确认",
    "确定",
    "ok",
];

fn normalize_label(s: &str) -> String {
    let norm = bot_vision::ocr::normalize(s);
    norm.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '·' | '|' | '[' | ']' | '【' | '】' | '(' | ')' | '（' | '）'))
        .collect()
}

fn strip_key_affixes(norm: &str) -> &str {
    let trim_arrows = |c: char| matches!(c, '>' | '›' | '»' | '▸' | '▶' | '→' | '＜' | '<' | '·');
    let mut s = norm.trim_matches(trim_arrows);
    if let Some(rest) = s.strip_prefix("rt") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix('a') {
        s = rest;
    }
    let s = s.trim_matches(trim_arrows);
    // 实机 133039_dump.png：国服底栏 `[RT 下一步 >]` 的右侧箭头 `>` 常被 PP-OCRv6 误读成
    // 独立的尾随字母 `"L"`；仅在前面已是完整中文标签（非纯 ASCII）时剥离单个 `l`。
    if let Some(stem) = s.strip_suffix('l') {
        if !stem.is_empty() && !stem.is_ascii() {
            return stem.trim_matches(trim_arrows);
        }
    }
    s
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    if !needle.is_ascii() {
        return haystack.contains(needle);
    }
    let bytes = haystack.as_bytes();
    let nbytes = needle.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let end = abs + nbytes.len();
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// 根据归一化文本识别角色，同时返回是否检测到多种冲突角色。
fn classify_text_role(raw_words: &[&str], norm_joined: &str, default_role: ButtonRole) -> (ButtonRole, bool) {
    let mut has_danger = false;
    let mut has_replay = false;
    let mut has_back = false;
    let mut has_confirm = false;

    // 同时检查合并文本与单词，防止单词切分或合并造成漏判。
    let mut scan = |text: &str| {
        if DANGEROUS_KEYWORDS.iter().any(|k| text.contains(k)) {
            has_danger = true;
        }
        if REPLAY_KEYWORDS.iter().any(|k| text.contains(k)) {
            has_replay = true;
        }
        if BACK_KEYWORDS.iter().any(|k| text.contains(k)) {
            has_back = true;
        }
        if CONFIRM_KEYWORDS.iter().any(|k| contains_ascii_word(text, k)) {
            has_confirm = true;
        }
    };

    for w in raw_words {
        let nw = normalize_label(w);
        scan(&nw);
    }
    scan(norm_joined);

    let role_count = u8::from(has_danger) + u8::from(has_replay) + u8::from(has_back) + u8::from(has_confirm);
    let ambiguous = role_count > 1;
    // 优先级：危险 > 回放 > 返回 > 确认（宁可保守拦截，绝不放行危险/回放）。
    let role = if has_danger {
        ButtonRole::Dangerous
    } else if has_replay {
        ButtonRole::Replay
    } else if has_back {
        ButtonRole::Back
    } else if has_confirm {
        ButtonRole::Confirm
    } else {
        default_role
    };
    (role, ambiguous)
}

fn box_iou(a: &DetBox, b: &DetBox) -> f32 {
    let ax1 = a.x;
    let ay1 = a.y;
    let ax2 = a.x + a.w;
    let ay2 = a.y + a.h;
    let bx1 = b.x;
    let by1 = b.y;
    let bx2 = b.x + b.w;
    let by2 = b.y + b.h;
    let ix1 = ax1.max(bx1);
    let iy1 = ay1.max(by1);
    let ix2 = ax2.min(bx2);
    let iy2 = ay2.min(by2);
    let iw = (ix2 - ix1).max(0.0);
    let ih = (iy2 - iy1).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let union = a.w.max(0.0) * a.h.max(0.0) + b.w.max(0.0) * b.h.max(0.0) - inter;
    if union <= 1e-6 {
        0.0
    } else {
        inter / union
    }
}

fn contains_padded(b: &DetBox, px: f32, py: f32, pad_x: f32, pad_y: f32) -> bool {
    px >= b.x - pad_x && px <= b.x + b.w + pad_x && py >= b.y - pad_y && py <= b.y + b.h + pad_y
}

fn collect_words_in_box<'a>(words: &[UiWord<'a>], b: &DetBox, pad_x: f32, pad_y: f32) -> Vec<UiWord<'a>> {
    let mut inside: Vec<UiWord<'a>> = words
        .iter()
        .copied()
        .filter(|w| contains_padded(b, w.cx(), w.cy(), pad_x, pad_y))
        .collect();
    // 按从上到下、从左到右排列，保证拼接文本接近人类阅读顺序。
    inside.sort_by(|a, b| {
        if (a.cy() - b.cy()).abs() <= 0.015 {
            a.cx().total_cmp(&b.cx())
        } else {
            a.cy().total_cmp(&b.cy())
        }
    });
    inside
}

impl UiScene {
    /// 从中性 [`OcrSnapshot`] 与 YOLO [`DetBox`] 切片构建融合场景。
    pub fn from_snapshot(ocr: &OcrSnapshot, dets: &[DetBox]) -> Self {
        let words: Vec<UiWord<'_>> = ocr
            .words
            .iter()
            .map(|w| UiWord {
                text: &w.text,
                x: w.x,
                y: w.y,
                w: w.w,
                h: w.h,
            })
            .collect();
        Self::from_words(&words, dets)
    }

    /// 从借用词切片与 YOLO [`DetBox`] 切片构建融合场景（零字符串克隆）。
    pub fn from_words(words: &[UiWord<'_>], dets: &[DetBox]) -> Self {
        if dets.is_empty() {
            return Self::default();
        }

        let valid: Vec<DetBox> = dets
            .iter()
            .copied()
            .filter(|d| d.score >= FUSION_MIN_SCORE && d.w > 0.002 && d.h > 0.002)
            .collect();

        let dialog_boxes: Vec<DetBox> = valid
            .iter()
            .copied()
            .filter(|d| d.class == DetClass::DialogBox)
            .collect();
        let back_boxes: Vec<DetBox> = valid
            .iter()
            .copied()
            .filter(|d| d.class == DetClass::BtnBack)
            .collect();
        let focus_rings: Vec<DetBox> = valid
            .iter()
            .copied()
            .filter(|d| d.class == DetClass::FocusRing)
            .collect();
        let check_marks: Vec<DetBox> = valid
            .iter()
            .copied()
            .filter(|d| d.class == DetClass::CheckMark)
            .collect();
        let lock_icons: Vec<DetBox> = valid
            .iter()
            .copied()
            .filter(|d| d.class == DetClass::LockIcon)
            .collect();
        let red_dots: Vec<DetBox> = valid
            .iter()
            .copied()
            .filter(|d| d.class == DetClass::RedDot)
            .collect();

        let dialogs: Vec<FusedDialog> = dialog_boxes
            .iter()
            .copied()
            .map(|box_| {
                let inside = collect_words_in_box(words, &box_, 0.005, 0.005);
                let text = inside.iter().map(|w| w.text.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
                let norm = normalize_label(&text);
                let is_dangerous = DANGEROUS_KEYWORDS.iter().any(|k| norm.contains(k));
                let has_confirm_btn = valid.iter().any(|d| {
                    d.class == DetClass::BtnConfirm && box_.contains_point(d.cx(), d.cy())
                });
                let has_back_btn = back_boxes.iter().any(|d| box_.contains_point(d.cx(), d.cy()));
                FusedDialog {
                    box_,
                    text,
                    has_confirm_btn,
                    has_back_btn,
                    is_dangerous,
                    stable_frames: 1,
                }
            })
            .collect();

        let buttons: Vec<FusedButton> = valid
            .iter()
            .copied()
            .filter(|d| matches!(d.class, DetClass::BtnConfirm | DetClass::BtnBack | DetClass::KeyPrompt))
            .map(|box_| {
                let inside = collect_words_in_box(words, &box_, 0.008, 0.008);
                let raw_texts: Vec<&str> = inside.iter().map(|w| w.text.trim()).filter(|s| !s.is_empty()).collect();
                let text = raw_texts.join(" ");
                let norm_text = normalize_label(&text);
                let default_role = match box_.class {
                    DetClass::BtnBack => ButtonRole::Back,
                    DetClass::KeyPrompt => ButtonRole::Prompt,
                    _ => ButtonRole::Other,
                };
                let (role, mut ambiguous) = classify_text_role(&raw_texts, &norm_text, default_role);
                // `btn_confirm` / `key_prompt` 如果框太宽且含多个词，视作疑似合并框。
                if matches!(box_.class, DetClass::BtnConfirm | DetClass::KeyPrompt)
                    && box_.w > MAX_SINGLE_BUTTON_W
                    && raw_texts.len() >= 2
                {
                    ambiguous = true;
                }
                let inside_dialog = dialog_boxes
                    .iter()
                    .any(|dlg| dlg.score >= DIALOG_OCCLUSION_MIN_SCORE && dlg.contains_point(box_.cx(), box_.cy()));
                let overlaps_back = box_.class != DetClass::BtnBack
                    && back_boxes
                        .iter()
                        .any(|bk| bk.contains_point(box_.cx(), box_.cy()) || box_iou(&box_, bk) >= 0.25);
                FusedButton {
                    box_,
                    text,
                    norm_text,
                    role,
                    words_inside: raw_texts.len(),
                    ambiguous,
                    inside_dialog,
                    overlaps_back,
                    stable_frames: 1,
                }
            })
            .collect();

        let rows: Vec<FusedRow> = valid
            .iter()
            .copied()
            .filter(|d| matches!(d.class, DetClass::ItemRow | DetClass::PlayerCard))
            .map(|box_| {
                let inside = collect_words_in_box(words, &box_, 0.006, 0.004);
                let text = inside.iter().map(|w| w.text.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
                let mut best_focus = 0.0f32;
                for ring in &focus_rings {
                    let iou = box_iou(&box_, ring);
                    let centered = box_.contains_point(ring.cx(), ring.cy()) || ring.contains_point(box_.cx(), box_.cy());
                    if iou >= 0.25 || centered {
                        best_focus = best_focus.max(ring.score);
                    }
                }
                let checked = check_marks.iter().any(|m| contains_padded(&box_, m.cx(), m.cy(), 0.01, 0.01));
                let locked = lock_icons.iter().any(|m| contains_padded(&box_, m.cx(), m.cy(), 0.01, 0.01));
                let has_red_dot = red_dots.iter().any(|m| contains_padded(&box_, m.cx(), m.cy(), 0.01, 0.01));
                FusedRow {
                    box_,
                    text,
                    focused: best_focus >= FUSION_MIN_SCORE,
                    focus_score: best_focus,
                    checked,
                    locked,
                    has_red_dot,
                    stable_frames: 1,
                }
            })
            .collect();

        Self {
            dialogs,
            buttons,
            rows,
            focus_rings,
        }
    }

    /// 是否存在高置信度的居中弹窗框。
    pub fn has_center_dialog(&self) -> bool {
        self.dialogs.iter().any(|d| {
            d.box_.score >= DIALOG_OCCLUSION_MIN_SCORE
                && (0.20..=0.80).contains(&d.box_.cx())
                && (0.20..=0.85).contains(&d.box_.cy())
        })
    }

    /// 指定归一化点是否被高置信度弹窗框遮挡。
    pub fn is_occluded_by_dialog(&self, x: f32, y: f32) -> bool {
        self.dialogs
            .iter()
            .any(|d| d.box_.score >= DIALOG_OCCLUSION_MIN_SCORE && d.box_.contains_point(x, y))
    }

    /// 指定归一化点是否落在任意 `btn_back` 框内。
    pub fn overlaps_back_button(&self, x: f32, y: f32) -> bool {
        self.buttons
            .iter()
            .any(|b| b.box_.class == DetClass::BtnBack && b.box_.contains_point(x, y))
    }

    /// 指定归一化点是否被任意安全护栏否决（弹窗遮挡、返回框重叠、或落在高风险/歧义按钮框内）。
    pub fn is_point_blocked(&self, x: f32, y: f32) -> bool {
        self.is_occluded_by_dialog(x, y)
            || self.buttons.iter().any(|b| {
                b.box_.contains_point(x, y)
                    && (b.ambiguous
                        || b.overlaps_back
                        || b.inside_dialog
                        || matches!(b.role, ButtonRole::Back | ButtonRole::Replay | ButtonRole::Dangerous))
            })
    }

    /// 返回当前有 `focus_ring` 证据且置信度最高的行/卡片。
    pub fn focused_row(&self) -> Option<&FusedRow> {
        self.rows
            .iter()
            .filter(|r| r.focused)
            .max_by(|a, b| a.focus_score.total_cmp(&b.focus_score))
    }

    /// 返回至少连续 `min_frames` 帧空间稳定的焦点行（消除单帧 YOLO 抖动）。
    pub fn stable_focused_row(&self, min_frames: u8) -> Option<&FusedRow> {
        self.rows
            .iter()
            .filter(|r| r.focused && r.stable_frames >= min_frames)
            .max_by(|a, b| a.focus_score.total_cmp(&b.focus_score))
    }

    /// 困难样本自动挖掘判定（优化 5）：仅筛选真正高价值的模型边界/分歧帧，避免重复截图淹没训练集。
    pub fn hard_example_reason(&self, words: &[UiWord<'_>], screen: Screen) -> Option<&'static str> {
        if matches!(screen, Screen::InMatch | Screen::Loading) {
            return None;
        }
        // 1) 同框角色冲突 / 合并歧义
        if self.buttons.iter().any(|b| b.ambiguous) {
            return Some("hard_fusion_ambiguous");
        }
        // 2) 非弹窗页面出现高置信度居中 DialogBox（分类与检测分歧）
        if !screen.is_popup_like() && self.has_center_dialog() {
            return Some("hard_dialog_conflict");
        }
        // 3) 关键控件落在 YOLO 不确定置信度带（0.45..0.58）
        let has_uncertain = self.buttons.iter().any(|b| b.box_.score < HARD_EXAMPLE_UNCERTAIN_MAX)
            || self.dialogs.iter().any(|d| d.box_.score < HARD_EXAMPLE_UNCERTAIN_MAX)
            || self.focus_rings.iter().any(|f| f.score < HARD_EXAMPLE_UNCERTAIN_MAX);
        if has_uncertain {
            return Some("hard_yolo_uncertain");
        }
        // 4) OCR 明确读到核心推进/付款按钮词，但 YOLO 未检出任何确认按钮或弹窗框（典型漏检）
        let has_confirm_or_dlg = self.buttons.iter().any(|b| b.box_.class == DetClass::BtnConfirm)
            || !self.dialogs.is_empty();
        if !has_confirm_or_dlg {
            let ocr_has_anchor = words.iter().any(|w| {
                let n = normalize_label(w.text);
                ["下一步", "前往比赛", "确认购买", "付款确认", "确定兑换"]
                    .iter()
                    .any(|k| n.contains(k))
            });
            if ocr_has_anchor {
                return Some("hard_yolo_miss");
            }
        }
        None
    }

    /// 在指定归一化区域 `[x0..=x1, y0..=y1]` 内查找**唯一安全、语义匹配**的页面级推进按钮。
    ///
    /// 严格拒绝：
    /// - `BtnBack` 类别、与 `BtnBack` 重叠的框；
    /// - 框宽超过 [`MAX_SINGLE_BUTTON_W`] 的跨按钮合并框；
    /// - `ambiguous` / `Replay` / `Dangerous` / `Back` 角色；
    /// - 中心落在任意高置信度 `DialogBox` 内的按钮（避免穿透弹窗点底栏）；
    /// - 框内标签剥离 `RT` / `A` / 箭头后不在 `allowed_keys` 白名单里的按钮。
    pub fn safe_advance_button(
        &self,
        allowed_keys: &[&str],
        region: (f32, f32, f32, f32),
    ) -> Option<&FusedButton> {
        let (x0, y0, x1, y1) = region;
        let normalized_keys: Vec<String> = allowed_keys.iter().map(|k| normalize_label(k)).collect();
        self.buttons
            .iter()
            .filter(|b| {
                if !matches!(b.box_.class, DetClass::BtnConfirm | DetClass::KeyPrompt) {
                    return false;
                }
                let (cx, cy) = (b.box_.cx(), b.box_.cy());
                if !(x0..=x1).contains(&cx) || !(y0..=y1).contains(&cy) {
                    return false;
                }
                if b.box_.w > MAX_SINGLE_BUTTON_W || b.ambiguous || b.inside_dialog || b.overlaps_back {
                    return false;
                }
                if matches!(b.role, ButtonRole::Back | ButtonRole::Replay | ButtonRole::Dangerous) {
                    return false;
                }
                let label = b.stripped_label();
                !label.is_empty() && normalized_keys.iter().any(|k| k == label)
            })
            .max_by(|a, b| {
                let pa = u8::from(a.box_.class == DetClass::BtnConfirm);
                let pb = u8::from(b.box_.class == DetClass::BtnConfirm);
                pa.cmp(&pb).then_with(|| a.box_.score.total_cmp(&b.box_.score))
            })
    }

    /// 通用拟人点击落点：若存在包围 `(x, y)` 的安全 `BtnConfirm` / `KeyPrompt` 融合按钮，
    /// 优先返回该按钮的 [`FusedButton::human_click_point`]；否则退回 [`human_point_in_box`]。
    ///
    /// `(x, y)` 为归一化中心坐标，`(w, h)` 为归一化宽高。
    pub fn human_click_near(&self, x: f64, y: f64, w: f64, h: f64, seed: u64) -> (f64, f64) {
        let (px, py) = (x as f32, y as f32);
        let safe_btn = self
            .buttons
            .iter()
            .filter(|b| {
                matches!(b.box_.class, DetClass::BtnConfirm | DetClass::KeyPrompt)
                    && b.box_.contains_point(px, py)
                    && !b.ambiguous
                    && !b.inside_dialog
                    && !b.overlaps_back
                    && !matches!(
                        b.role,
                        ButtonRole::Back | ButtonRole::Replay | ButtonRole::Dangerous
                    )
            })
            .max_by(|a, b| {
                let pa = u8::from(a.box_.class == DetClass::BtnConfirm);
                let pb = u8::from(b.box_.class == DetClass::BtnConfirm);
                pa.cmp(&pb).then_with(|| a.box_.score.total_cmp(&b.box_.score))
            });
        if let Some(btn) = safe_btn {
            return btn.human_click_point(seed);
        }
        human_point_in_box(x, y, w, h, seed)
    }

    /// 供离线审计与诊断日志使用的单行摘要。
    pub fn summary(&self) -> String {
        let focused = self.rows.iter().filter(|r| r.focused).count();
        let risky_btns = self
            .buttons
            .iter()
            .filter(|b| b.ambiguous || matches!(b.role, ButtonRole::Dangerous | ButtonRole::Replay))
            .count();
        format!(
            "融合元素: 弹窗={} 按钮={}(高风险/歧义={}) 行/卡={}(焦点={}) 焦点框={}",
            self.dialogs.len(),
            self.buttons.len(),
            risky_btns,
            self.rows.len(),
            focused,
            self.focus_rings.len(),
        )
    }
}

/// 控件级跨帧空间追踪器（优化 3：通过 IoU 关联连续帧，消除单帧 YOLO 抖动或 OCR 闪字）。
#[derive(Debug, Default)]
pub struct UiTracker {
    last_screen: Option<Screen>,
    last_scene: Option<UiScene>,
}

impl UiTracker {
    /// 只读返回最近一次观测到的融合场景。
    pub fn last(&self) -> Option<&UiScene> {
        self.last_scene.as_ref()
    }

    pub fn reset(&mut self) {
        self.last_screen = None;
        self.last_scene = None;
    }

    /// 喂入新一帧融合场景，基于 IoU ≥ 0.45 与同类/同角色一致递增 `stable_frames`。
    pub fn observe(&mut self, screen: Screen, mut scene: UiScene) -> UiScene {
        if self.last_screen != Some(screen) {
            self.last_screen = Some(screen);
            self.last_scene = Some(scene.clone());
            return scene;
        }
        if let Some(prev) = &self.last_scene {
            for btn in &mut scene.buttons {
                if let Some(old) = prev.buttons.iter().find(|p| {
                    p.box_.class == btn.box_.class
                        && p.role == btn.role
                        && box_iou(&p.box_, &btn.box_) >= 0.45
                }) {
                    btn.stable_frames = old.stable_frames.saturating_add(1);
                }
            }
            for dlg in &mut scene.dialogs {
                if let Some(old) = prev.dialogs.iter().find(|p| box_iou(&p.box_, &dlg.box_) >= 0.45) {
                    dlg.stable_frames = old.stable_frames.saturating_add(1);
                }
            }
            for row in &mut scene.rows {
                if let Some(old) = prev.rows.iter().find(|p| {
                    p.box_.class == row.box_.class
                        && p.focused == row.focused
                        && box_iou(&p.box_, &row.box_) >= 0.45
                }) {
                    row.stable_frames = old.stable_frames.saturating_add(1);
                }
            }
        }
        self.last_scene = Some(scene.clone());
        scene
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word<'a>(text: &'a str, x: f64, y: f64) -> UiWord<'a> {
        UiWord {
            text,
            x,
            y,
            w: 0.08,
            h: 0.04,
        }
    }

    fn det(class: DetClass, score: f32, x: f32, y: f32, w: f32, h: f32) -> DetBox {
        DetBox { class, score, x, y, w, h }
    }

    #[test]
    fn fuses_split_key_and_label_inside_single_button_box() {
        let words = [
            word("Y 精彩回放", 0.496, 0.905),
            word("RT", 0.85, 0.92),
            word("下一步", 0.91, 0.92),
        ];
        let dets = [
            det(DetClass::BtnConfirm, 0.91, 0.82, 0.89, 0.14, 0.06),
            det(DetClass::BtnBack, 0.88, 0.04, 0.89, 0.12, 0.06),
        ];
        let scene = UiScene::from_words(&words, &dets);
        let btn = scene
            .safe_advance_button(&["下一步", "继续"], (0.68, 0.81, 0.99, 0.99))
            .expect("should fuse split RT + 下一步");
        assert_eq!(btn.role, ButtonRole::Confirm);
        assert_eq!(btn.words_inside, 2);
        assert!(!btn.ambiguous);
        let (cx, cy) = btn.click_point();
        assert!((cx - 0.89).abs() < 1e-4 && (cy - 0.92).abs() < 1e-4);
    }

    #[test]
    fn strips_trailing_chevron_ocr_misread_l_on_real_133039_layout() {
        let words = [
            word("精彩回放", 0.442, 0.933),
            word("RT", 0.895, 0.935),
            word("下一步", 0.927, 0.934),
            word("L", 0.954, 0.933),
        ];
        let dets = [
            det(DetClass::BtnConfirm, 0.93, 0.78, 0.90, 0.19, 0.06),
            det(DetClass::KeyPrompt, 0.60, 0.87, 0.90, 0.04, 0.06),
        ];
        let scene = UiScene::from_words(&words, &dets);
        let btn = scene
            .safe_advance_button(&["下一步", "继续"], (0.68, 0.81, 0.99, 0.99))
            .expect("trailing L chevron misread should still match 下一步");
        assert_eq!(btn.box_.class, DetClass::BtnConfirm);
        assert_eq!(btn.stripped_label(), "下一步");
        let (cx, cy) = btn.click_point();
        assert!((cx - 0.875).abs() < 1e-3 && (cy - 0.93).abs() < 1e-3);
        // 单独 `"L"` 绝不能误匹配。
        let only_l = UiScene::from_words(&[word("L", 0.88, 0.92)], &[det(DetClass::BtnConfirm, 0.9, 0.82, 0.89, 0.12, 0.06)]);
        assert!(only_l.safe_advance_button(&["下一步", "OK"], (0.68, 0.81, 0.99, 0.99)).is_none());
    }

    #[test]
    fn rejects_merged_replay_dangerous_wrong_key_and_wide_boxes() {
        let replay_box = det(DetClass::BtnConfirm, 0.95, 0.72, 0.89, 0.25, 0.06);
        let replay_words = [word("Y 精彩回放", 0.76, 0.92), word("RT 下一步", 0.90, 0.92)];
        let s1 = UiScene::from_words(&replay_words, &[replay_box]);
        assert!(s1.safe_advance_button(&["下一步"], (0.68, 0.81, 0.99, 0.99)).is_none());

        let danger_words = [word("确认购买", 0.88, 0.92)];
        let s2 = UiScene::from_words(&danger_words, &[det(DetClass::BtnConfirm, 0.95, 0.81, 0.89, 0.14, 0.06)]);
        assert!(s2.safe_advance_button(&["确认购买", "下一步"], (0.68, 0.81, 0.99, 0.99)).is_none());

        let wrong_page_words = [word("开始比赛", 0.88, 0.92)];
        let s3 = UiScene::from_words(&wrong_page_words, &[det(DetClass::BtnConfirm, 0.95, 0.81, 0.89, 0.14, 0.06)]);
        assert!(s3.safe_advance_button(&["下一步", "继续"], (0.68, 0.81, 0.99, 0.99)).is_none());

        let wide_box = det(DetClass::BtnConfirm, 0.95, 0.56, 0.89, 0.40, 0.06);
        let wide_words = [word("RT", 0.70, 0.92), word("下一步", 0.88, 0.92)];
        let s4 = UiScene::from_words(&wide_words, &[wide_box]);
        assert!(s4.safe_advance_button(&["下一步"], (0.68, 0.81, 0.99, 0.99)).is_none());
    }

    #[test]
    fn vetoes_dialog_occluded_and_back_overlapping_buttons() {
        let words = [word("RT 下一步", 0.88, 0.92)];
        let btn = det(DetClass::BtnConfirm, 0.92, 0.81, 0.89, 0.14, 0.06);
        let dlg = det(DetClass::DialogBox, 0.82, 0.25, 0.20, 0.74, 0.78);
        let s_dlg = UiScene::from_words(&words, &[btn, dlg]);
        assert!(s_dlg.is_occluded_by_dialog(0.88, 0.92));
        assert!(s_dlg.safe_advance_button(&["下一步"], (0.68, 0.81, 0.99, 0.99)).is_none());

        let back = det(DetClass::BtnBack, 0.85, 0.80, 0.89, 0.14, 0.06);
        let s_back = UiScene::from_words(&words, &[btn, back]);
        assert!(s_back.overlaps_back_button(0.88, 0.92));
        assert!(s_back.safe_advance_button(&["下一步"], (0.68, 0.81, 0.99, 0.99)).is_none());
    }

    #[test]
    fn fuses_rows_with_focus_ring_and_status_icons() {
        let words = [
            word("经验值 2倍", 0.30, 0.32),
            word("经验值 4倍", 0.30, 0.48),
        ];
        let dets = [
            det(DetClass::ItemRow, 0.90, 0.12, 0.28, 0.42, 0.09),
            det(DetClass::ItemRow, 0.92, 0.12, 0.44, 0.42, 0.09),
            det(DetClass::FocusRing, 0.89, 0.11, 0.43, 0.44, 0.11),
            det(DetClass::CheckMark, 0.87, 0.50, 0.31, 0.03, 0.04),
            det(DetClass::LockIcon, 0.86, 0.50, 0.47, 0.03, 0.04),
        ];
        let scene = UiScene::from_words(&words, &dets);
        assert_eq!(scene.rows.len(), 2);
        assert!(scene.rows[0].checked && !scene.rows[0].focused);
        let focused = scene.focused_row().expect("second row should be focused");
        assert!(focused.text.contains("4倍"));
        assert!(focused.locked);
    }

    #[test]
    fn ok_word_boundary_does_not_match_team_names() {
        let words = [word("BANGKOK UNITED", 0.88, 0.92)];
        let btn = det(DetClass::BtnConfirm, 0.88, 0.81, 0.89, 0.14, 0.06);
        let scene = UiScene::from_words(&words, &[btn]);
        assert_eq!(scene.buttons[0].role, ButtonRole::Other);
        assert!(scene.safe_advance_button(&["OK", "下一步"], (0.68, 0.81, 0.99, 0.99)).is_none());
    }

    #[test]
    fn human_click_point_stays_strictly_inside_button_and_varies_across_seeds() {
        let words = [word("RT 下一步", 0.88, 0.92)];
        let box_ = det(DetClass::BtnConfirm, 0.93, 0.78, 0.90, 0.19, 0.06);
        let scene = UiScene::from_words(&words, &[box_]);
        let btn = &scene.buttons[0];
        let mut pts = Vec::new();
        for seed in 1..=32u64 {
            let (x, y) = btn.human_click_point(seed);
            assert!(
                x >= (box_.x + box_.w * 0.24) as f64 && x <= (box_.x + box_.w * 0.76) as f64,
                "x={x} escaped inner button core"
            );
            assert!(
                y >= (box_.y + box_.h * 0.24) as f64 && y <= (box_.y + box_.h * 0.76) as f64,
                "y={y} escaped inner button core"
            );
            pts.push((x, y));
        }
        // 不能每次都落到完全同一个像素
        assert!(pts.iter().any(|&(x, _)| (x - pts[0].0).abs() > 1e-4));
    }

    #[test]
    fn ui_tracker_counts_consecutive_stable_controls_and_resets_on_page_change() {
        let mut tracker = UiTracker::default();
        let words = [word("经验值 4倍", 0.30, 0.48), word("RT 下一步", 0.88, 0.92)];
        let dets = [
            det(DetClass::ItemRow, 0.92, 0.12, 0.44, 0.42, 0.09),
            det(DetClass::FocusRing, 0.89, 0.11, 0.43, 0.44, 0.11),
            det(DetClass::BtnConfirm, 0.91, 0.81, 0.89, 0.14, 0.06),
        ];
        let s1 = tracker.observe(Screen::ItemList, UiScene::from_words(&words, &dets));
        assert_eq!(s1.buttons[0].stable_frames, 1);
        assert!(s1.stable_focused_row(2).is_none());

        // 第二帧轻微抖动 0.005 仍在 IoU >= 0.45 内 → 稳定帧数增至 2
        let dets2 = [
            det(DetClass::ItemRow, 0.91, 0.124, 0.442, 0.42, 0.09),
            det(DetClass::FocusRing, 0.88, 0.113, 0.432, 0.44, 0.11),
            det(DetClass::BtnConfirm, 0.90, 0.813, 0.891, 0.14, 0.06),
        ];
        let s2 = tracker.observe(Screen::ItemList, UiScene::from_words(&words, &dets2));
        assert_eq!(s2.buttons[0].stable_frames, 2);
        assert!(s2.stable_focused_row(2).is_some());

        // 切页后重置计数为 1
        let s3 = tracker.observe(Screen::FullTime, UiScene::from_words(&words, &dets2));
        assert_eq!(s3.buttons[0].stable_frames, 1);
    }

    #[test]
    fn hard_example_mining_flags_only_high_value_disagreements() {
        // 1) OCR 明确读到“下一步”但 YOLO 0 框 → hard_yolo_miss
        let words = [word("RT 下一步", 0.88, 0.92)];
        let empty = UiScene::from_words(&words, &[]);
        assert_eq!(empty.hard_example_reason(&words, Screen::FullTime), Some("hard_yolo_miss"));
        // 比赛中不触发难例挖掘
        assert_eq!(empty.hard_example_reason(&words, Screen::InMatch), None);

        // 2) 高置信度正常单按钮 → 不是难例
        let clean = UiScene::from_words(&words, &[det(DetClass::BtnConfirm, 0.92, 0.81, 0.89, 0.14, 0.06)]);
        assert_eq!(clean.hard_example_reason(&words, Screen::FullTime), None);

        // 3) 置信度落在不确定区间 0.48 → hard_yolo_uncertain
        let uncertain = UiScene::from_words(&words, &[det(DetClass::BtnConfirm, 0.48, 0.81, 0.89, 0.14, 0.06)]);
        assert_eq!(uncertain.hard_example_reason(&words, Screen::FullTime), Some("hard_yolo_uncertain"));

        // 4) 合并歧义按钮 → hard_fusion_ambiguous
        let bad_words = [word("Y 精彩回放", 0.76, 0.92), word("RT 下一步", 0.90, 0.92)];
        let amb = UiScene::from_words(&bad_words, &[det(DetClass::BtnConfirm, 0.95, 0.72, 0.89, 0.25, 0.06)]);
        assert_eq!(amb.hard_example_reason(&bad_words, Screen::FullTime), Some("hard_fusion_ambiguous"));
    }

    #[test]
    fn human_point_in_box_clamps_bounds_and_degrades_on_tiny_boxes() {
        let mut pts = Vec::new();
        for seed in 1..=64u64 {
            let (x, y) = human_point_in_box(0.50, 0.50, 0.20, 0.10, seed);
            assert!((0.50 - 0.22 * 0.20..=0.50 + 0.22 * 0.20).contains(&x), "x={x}");
            assert!((0.50 - 0.22 * 0.10..=0.50 + 0.22 * 0.10).contains(&y), "y={y}");
            assert!((0.01..=0.99).contains(&x) && (0.01..=0.99).contains(&y));
            pts.push((x, y));

            // 靠近画面边缘时绝不越界或 panic（含区间夹紧后反转的情形）
            let (ex, ey) = human_point_in_box(0.0, 1.0, 0.02, 0.02, seed);
            assert_eq!((ex, ey), (0.01, 0.99));
            let (ex2, ey2) = human_point_in_box(0.99, 0.01, 0.20, 0.20, seed);
            assert!((0.01..=0.99).contains(&ex2) && (0.01..=0.99).contains(&ey2));
        }
        assert!(pts.iter().any(|&(x, _)| (x - pts[0].0).abs() > 1e-4));

        // 极小或非法尺寸退化回夹紧中心
        assert_eq!(human_point_in_box(0.42, 0.77, 0.009, 0.08, 7), (0.42, 0.77));
        assert_eq!(human_point_in_box(0.42, 0.77, 0.10, 0.005, 7), (0.42, 0.77));
        assert_eq!(human_point_in_box(0.0, 1.2, 0.0, -0.1, 7), (0.01, 0.99));
        assert_eq!(human_point_in_box(0.3, 0.6, f64::NAN, 0.1, 7), (0.3, 0.6));
    }

    #[test]
    fn human_click_near_prefers_safe_button_and_falls_back_when_unsafe() {
        let seed = 42;
        let words = [word("RT 下一步", 0.88, 0.92)];
        let btn_box = det(DetClass::BtnConfirm, 0.93, 0.78, 0.90, 0.19, 0.06);
        let key_box = det(DetClass::KeyPrompt, 0.99, 0.84, 0.90, 0.08, 0.06);
        let safe_scene = UiScene::from_words(&words, &[key_box, btn_box]);
        let expected_btn_pt = safe_scene
            .buttons
            .iter()
            .find(|b| b.box_.class == DetClass::BtnConfirm)
            .unwrap()
            .human_click_point(seed);
        assert_eq!(
            safe_scene.human_click_near(0.88, 0.92, 0.08, 0.04, seed),
            expected_btn_pt
        );

        // 歧义按钮 → 退回词框偏移
        let amb_words = [word("Y 精彩回放", 0.76, 0.92), word("RT 下一步", 0.90, 0.92)];
        let amb_scene = UiScene::from_words(
            &amb_words,
            &[det(DetClass::BtnConfirm, 0.95, 0.72, 0.89, 0.25, 0.06)],
        );
        assert_eq!(
            amb_scene.human_click_near(0.88, 0.92, 0.08, 0.04, seed),
            human_point_in_box(0.88, 0.92, 0.08, 0.04, seed)
        );

        // 弹窗遮挡按钮 → 退回词框偏移
        let dlg_scene = UiScene::from_words(
            &words,
            &[
                det(DetClass::BtnConfirm, 0.92, 0.81, 0.89, 0.14, 0.06),
                det(DetClass::DialogBox, 0.82, 0.25, 0.20, 0.74, 0.78),
            ],
        );
        assert_eq!(
            dlg_scene.human_click_near(0.88, 0.92, 0.08, 0.04, seed),
            human_point_in_box(0.88, 0.92, 0.08, 0.04, seed)
        );

        // 重叠返回按钮 → 退回词框偏移
        let back_scene = UiScene::from_words(
            &words,
            &[
                det(DetClass::BtnConfirm, 0.92, 0.81, 0.89, 0.14, 0.06),
                det(DetClass::BtnBack, 0.85, 0.80, 0.89, 0.14, 0.06),
            ],
        );
        assert_eq!(
            back_scene.human_click_near(0.88, 0.92, 0.08, 0.04, seed),
            human_point_in_box(0.88, 0.92, 0.08, 0.04, seed)
        );

        // UiTracker::last 只读复用
        let mut tracker = UiTracker::default();
        assert!(tracker.last().is_none());
        let observed = tracker.observe(Screen::FullTime, safe_scene);
        assert_eq!(
            tracker.last().unwrap().buttons.len(),
            observed.buttons.len()
        );
        tracker.reset();
        assert!(tracker.last().is_none());
    }
}
