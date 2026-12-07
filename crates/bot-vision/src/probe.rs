//! 整帧像素探针。对应 C# `ScreenProbe`（CornerHasContent / IsMostlyLightPage / CountGreen）。
//!
//! 这些探针比 OCR 便宜两个数量级（纯像素统计 vs 神经网络），
//! 所以判定顺序永远是「探针先否掉，再上 OCR」——这是把 CPU 从数百 ms 降到可接受的关键。
//!
//! 输入是 BGRA8 紧密排列（`stride = w*4`），与 `bot-capture` 的 `GrabResult` 一致。

/// 一帧的像素统计摘要。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProbeResult {
    /// 非背景色像素占比（角区）。
    pub corner_content_ratio: f32,
    /// 整体平均亮度 0~1。
    pub mean_luma: f32,
    /// 「绿勾」颜色像素占比（完成态）。
    ///
    /// ⚠️ 这个指标**不能**用来判「赛后结算页」。实机标定（`tests/EfootballBot.Tests/TestData`
    /// 全量 187 张）：真结算页 `fulltime_user_1.png` 只有 0.0037，而国服主界面
    /// `game-live.png`（大片绿卡 + 绿色赛季横幅）高达 **0.0953** —— 用它判结算会把主界面
    /// 判成结算页，模块在主界面上连按 A 45 秒后被「页面超时：赛后结算」杀掉
    /// （2026-12-01 实机，用户反馈「无法正常开始挂机流程」）。
    /// 结算页的真实判据是 OCR 词（见 `real_io::refine_with_ocr` 的 `RESULT_WORDS`）。
    pub green_ratio: f32,
    /// 中央区域草地绿占比（C# `ScreenProbe.LooksLikePitch` 口径）。
    pub pitch_ratio: f32,
    /// 下半屏「偏绿」占比（C# `ScreenProbe.LooksLikeDarkPitch` 口径，夜场兜底）。
    pub dark_pitch_ratio: f32,
    /// 右上角（AI 徽标区）非黑像素占比（C# `ScreenProbe.CornerHasContent` 口径）。
    ///
    /// 与 [`ProbeResult::corner_content_ratio`] 的区别：那个看四角、块边长取短边 1/8，
    /// 是「整页是否空白」的判据；这个只看右上角 x≥0.80 / y 0.06~0.18、3px 步进，
    /// 是 C# 的标定窗口（菜单帧 0.000~0.025 对比赛帧 0.819）。
    pub badge_ratio: f32,
    /// 右下角蓝色推进键占比（C# `ScreenProbe.HasBlueAdvanceButton` 口径）。
    ///
    /// 带「跳过 A ▶」的进球庆祝帧 0.374，其余比赛帧 0.000~0.002。
    /// 只在 `InMatch` 分支用，菜单页不拿它做判定。
    pub blue_advance_ratio: f32,
    /// 四边「弹窗掩膜」暗像素占比（左 / 右 / 底三条边取最小）。
    ///
    /// 弹窗只可能出现在屏幕正中心、背后压着一层黑遮罩 —— 户内系统弹窗（关键比赛 /
    /// 购买确认 / 奖励弹窗 / 焦点状态）实机 0.87~0.99；而比赛画面草地一直铺到窗口
    /// 边框，实测只有 0.00~0.13（`tools/probe_border_dark.py` 56 张实机帧标定）。
    /// 分类器用它把「比赛帧 + YOLO 把比分板/小地图检成确认键」从弹窗链上摘掉。
    pub mask_dark_ratio: f32,
}

#[inline]
fn luma(b: u8, g: u8, r: u8) -> f32 {
    (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255.0
}

/// 判断一个像素是否「近似背景（纯黑/纯白）」。
#[inline]
fn is_flat(b: u8, g: u8, r: u8) -> bool {
    // 与 C# ScreenProbe 同阈值：三通道极差很小且亮度极低/极高
    let max = b.max(g).max(r);
    let min = b.min(g).min(r);
    (max as i32 - min as i32) < 12 && (max < 24 || min > 232)
}

/// 角区是否有内容（非纯背景像素占比超过阈值）。
///
/// 用于「这张页面是不是空白/加载页」。只看四个角，比整帧便宜。
pub fn corner_has_content(bgra: &[u8], w: u32, h: u32) -> ProbeResult {
    if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
        return ProbeResult::default();
    }
    // 角区尺寸：短边的 1/8，最小 8px
    let cw = (w / 8).max(8).min(w);
    let ch = (h / 8).max(8).min(h);

    let mut total = 0u64;
    let mut content = 0u64;

    let mut scan = |x0: u32, y0: u32| {
        for y in y0..(y0 + ch).min(h) {
            for x in x0..(x0 + cw).min(w) {
                let i = ((y * w + x) * 4) as usize;
                let (b, g, r) = (bgra[i], bgra[i + 1], bgra[i + 2]);
                total += 1;
                if !is_flat(b, g, r) {
                    content += 1;
                }
            }
        }
    };
    scan(0, 0);
    scan(w.saturating_sub(cw), 0);
    scan(0, h.saturating_sub(ch));
    scan(w.saturating_sub(cw), h.saturating_sub(ch));

    ProbeResult {
        corner_content_ratio: if total == 0 {
            0.0
        } else {
            content as f32 / total as f32
        },
        ..Default::default()
    }
}

/// 整帧平均亮度（抽样，每 16 像素取 1）。
pub fn mean_luma(bgra: &[u8], w: u32, h: u32) -> f32 {
    if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
        return 0.0;
    }
    let mut sum = 0.0f32;
    let mut n = 0u32;
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let i = ((y * w + x) * 4) as usize;
            sum += luma(bgra[i], bgra[i + 1], bgra[i + 2]);
            n += 1;
            x += 16;
        }
        y += 16;
    }
    if n == 0 {
        0.0
    } else {
        sum / n as f32
    }
}

/// 是不是「大部分是亮底」的页面（白底对话框 / 结算页）。
///
/// 与 C# `ScreenProbe.IsMostlyLightPage` **同判据**：中央区域（15%~85%；y 0.15~0.85、x 0.15~0.85）
/// 4px 步进采样，**三通道都 > 180** 的采样点 ≥60%。
///
/// 为什么不能退化成「全帧平均亮度 > 0.62」：亮底深字文档页（我的联赛说明页）
/// 中央大半是白底但被黑字拉低均值，会漏判；反过来深色页面上有个大白块又会误判。
/// C# 注释记的实测：说明页白底黑字、OCR 30 词、`btn_back` 0.67。
pub fn is_mostly_light(bgra: &[u8], w: u32, h: u32) -> bool {
    if w < 100 || h < 100 || bgra.len() < (w * h * 4) as usize {
        return false;
    }
    let x0 = (w as f64 * 0.15) as u32;
    let x1 = (w as f64 * 0.85) as u32;
    let y0 = (h as f64 * 0.15) as u32;
    let y1 = (h as f64 * 0.85) as u32;
    let mut samples = 0u64;
    let mut lit = 0u64;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let i = ((y * w + x) * 4) as usize;
            samples += 1;
            if bgra[i] > 180 && bgra[i + 1] > 180 && bgra[i + 2] > 180 {
                lit += 1;
            }
            x += 4;
        }
        y += 4;
    }
    samples > 0 && lit * 10 >= samples * 6
}

/// 右上角（AI 徽标区）是否有画面 —— 对应 C# `ScreenProbe.CornerHasContent`。
///
/// 窗口与采样密度照 C# 标定值：`x0 = 0.80*w`、`y ∈ [0.06h, 0.18h)`、3px 步进，
/// 任一通道 > 40 记「亮」，亮像素 ≥10% 返回 true。
///
/// 两处细节都不能改：
/// - **起始 y 是 0.06 而不是 0.03**：帧是 WGC 整窗帧，顶部 4~5% 是窗口标题栏，
///   Win11 浅色主题下标题栏是白的，会让「菜单帧右上角纯黑」这个前提失效，
///   把菜单页误判成「角区有内容」，进而被 InMatch 兜底吃掉（盲按 A）。
/// - **只看右上角而不是四角**：C# 实机标定菜单帧该区 0.000~0.025、比赛帧 0.819。
pub fn badge_has_content(bgra: &[u8], w: u32, h: u32) -> bool {
    // 实现只有一份：`badge_ratio` 是连续形态，这里按 C# 的「≥10%」取布尔。
    // 两处各写一遍采样循环迟早分叉（一处改了步长另一处没改，判定就永远对不上）。
    badge_ratio(bgra, w, h) >= 0.10
}

/// 比赛内右下角「推进键」按钮占比 —— 对应 C# `ScreenProbe.HasBlueAdvanceButton`。
///
/// 窗口 x 0.72~1.00 / y 0.85~0.965、3px 步进，蓝底判据
/// `b > 120 && b > r*1.6 && b > g*1.4`。
///
/// 标定（同口径）：带「跳过 A ▶」的进球庆祝帧 **0.374**，其余所有比赛帧 0.000~0.002。
/// 用途：OCR 把这枚小字按钮读丢时（蓝底白字、字号小），靠像素补一刀，
/// 否则整段进球回放照播。**只在 `InMatch` 分支用**，菜单页不拿它做判定。
pub fn blue_advance_ratio(bgra: &[u8], w: u32, h: u32) -> f32 {
    if w < 100 || h < 100 || bgra.len() < (w * h * 4) as usize {
        return 0.0;
    }
    let x0 = (w as f64 * 0.72) as u32;
    let y0 = (h as f64 * 0.85) as u32;
    let y1 = (h as f64 * 0.965) as u32;
    let mut samples = 0u64;
    let mut blue = 0u64;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < w {
            let i = ((y * w + x) * 4) as usize;
            samples += 1;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            if b > 120 && b * 10 > r * 16 && b * 10 > g * 14 {
                blue += 1;
            }
            x += 3;
        }
        y += 3;
    }
    if samples == 0 {
        0.0
    } else {
        blue as f32 / samples as f32
    }
}

/// 画面上挂着一枚可按的推进键（`HasBlueAdvanceButton` 的布尔形态，阈值 0.12）。
pub fn has_blue_advance_button(bgra: &[u8], w: u32, h: u32) -> bool {
    blue_advance_ratio(bgra, w, h) >= 0.12
}

/// 绿色像素占比（完成态绿勾 / 可用按钮）。
///
/// 判据：G 通道明显高于 R、B，且饱和度足够——避免把灰绿背景误判。
pub fn count_green(bgra: &[u8], w: u32, h: u32) -> f32 {
    if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
        return 0.0;
    }
    let mut green = 0u64;
    let mut total = 0u64;
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            if g > 90 && g - r > 30 && g - b > 30 {
                green += 1;
            }
            total += 1;
            x += 4;
        }
        y += 4;
    }
    if total == 0 {
        0.0
    } else {
        green as f32 / total as f32
    }
}

/// 一次性算完三个探针（避免重复遍历）。
pub fn probe_all(bgra: &[u8], w: u32, h: u32) -> ProbeResult {
    let c = corner_has_content(bgra, w, h);
    ProbeResult {
        corner_content_ratio: c.corner_content_ratio,
        mean_luma: mean_luma(bgra, w, h),
        green_ratio: count_green(bgra, w, h),
        pitch_ratio: count_pitch(bgra, w, h),
        dark_pitch_ratio: count_dark_pitch(bgra, w, h),
        badge_ratio: badge_ratio(bgra, w, h),
        blue_advance_ratio: blue_advance_ratio(bgra, w, h),
        mask_dark_ratio: mask_dark_ratio(bgra, w, h),
    }
}

/// 右上角 AI 徽标区的非黑像素占比（C# `CornerHasContent` 的连续形态）。
pub fn badge_ratio(bgra: &[u8], w: u32, h: u32) -> f32 {
    if w < 100 || h < 100 || bgra.len() < (w * h * 4) as usize {
        return 0.0;
    }
    let x0 = (w as f64 * 0.80) as u32;
    let y0 = (h as f64 * 0.06) as u32;
    let y1 = (h as f64 * 0.18) as u32;
    let mut samples = 0u64;
    let mut lit = 0u64;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < w {
            let i = ((y * w + x) * 4) as usize;
            samples += 1;
            if bgra[i] > 40 || bgra[i + 1] > 40 || bgra[i + 2] > 40 {
                lit += 1;
            }
            x += 3;
        }
        y += 3;
    }
    if samples == 0 {
        0.0
    } else {
        lit as f32 / samples as f32
    }
}

/// 中央区域草地绿占比 —— 对应 C# `ScreenProbe.LooksLikePitch` 的第一段。
///
/// 窗口取中央 15%~85%（避开 HUD 与页边），采样步长 4，
/// 判据 `g > 60 && g > r*1.25 && g > b*1.25`（亮草地绿）。
/// 实机标定（同口径，187 张测试帧 + 实机截图）：
/// 比赛帧 0.82、国服跳过横幅 0.98、赛前起始页 0.38、
/// 国服主界面 0.2455、菜单/主页/终场页 ≤0.037。
pub fn count_pitch(bgra: &[u8], w: u32, h: u32) -> f32 {
    if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
        return 0.0;
    }
    let mut green = 0u64;
    let mut total = 0u64;
    let mut y = (h as f32 * 0.15) as u32;
    let y1 = (h as f32 * 0.85) as u32;
    let x0 = (w as f32 * 0.15) as u32;
    let x1 = (w as f32 * 0.85) as u32;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            total += 1;
            if g > 60 && g * 4 > r * 5 && g * 4 > b * 5 {
                green += 1;
            }
            x += 4;
        }
        y += 4;
    }
    if total == 0 {
        0.0
    } else {
        green as f32 / total as f32
    }
}

/// 下半屏「偏绿」占比 —— 对应 C# `ScreenProbe.LooksLikeDarkPitch`。
///
/// 夜场/入场 CG 的草地被压得很暗，绝对亮度判据全灭，但绿通道仍然压过蓝：
/// 只看向色关系（`g >= r && g - b >= 5`），窗口下半屏 y 60%~95%、x 10%~90%，
/// 占比 ≥60% 才算暗光球场（返回值自己比阈值，调用方只看数值）。
pub fn count_dark_pitch(bgra: &[u8], w: u32, h: u32) -> f32 {
    if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
        return 0.0;
    }
    let mut greenish = 0u64;
    let mut total = 0u64;
    let mut y = (h as f32 * 0.60) as u32;
    let y1 = (h as f32 * 0.95) as u32;
    let x0 = (w as f32 * 0.10) as u32;
    let x1 = (w as f32 * 0.90) as u32;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            total += 1;
            if g >= r && g - b >= 5 {
                greenish += 1;
            }
            x += 4;
        }
        y += 4;
    }
    if total == 0 {
        0.0
    } else {
        greenish as f32 / total as f32
    }
}

/// 四边「弹窗掩膜」暗像素占比（左 / 右 / 底三条边取最小）。
///
/// 游戏里的系统弹窗只有一种长法：**居中面板 + 背后压一层黑遮罩**，遮罩一直铺到
/// 窗口四边。比赛画面草地直接铺到边框，左右两条边实测几乎不存在暗像素。
///
/// 三条边为什么取 `min` 而不是平均：弹窗的底栏常被「下一步」蓝条或底部提示占住
/// （实机 `difficulty_2` 底边只有 0.19），但只要左右两条边是黑的就已经足够；
/// 反过来比赛帧三条边同时干净，取 min 是最保守的写法。
///
/// 标定（`tools/probe_border_dark.py`，56 张实机帧，暗 = 亮度 ≤ 30）：
/// - 比赛帧 / 起始页 / 白底页：`inmatch_user_1` 0.00、`postmatch_popup_1` 0.06、
///   `match_start_page` 0.09、`inmatch_popup_tr` 0.09、`itempage_inuse_2` 0.12；
/// - 菜单 / 磁贴 / 难度页：0.19~0.62；
/// - 户内系统弹窗：`keymatch_dialog` 0.87、`purchase_flow_8` 0.87、
///   `user_focus_*` / `focus_state_*` / `next_season` 0.93、`purchase_flow_4` 1.00。
///
/// ⚠️ 浅色面板弹窗（`keymatch_ok_focused` / `keymatch_cancel_focused`，顶底亮度 230）
/// 这条边全是亮的，本指标给 0.00 —— 它们只能靠 OCR 按钮词判，不要指望这一步。
pub fn mask_dark_ratio(bgra: &[u8], w: u32, h: u32) -> f32 {
    if w < 100 || h < 100 || bgra.len() < (w * h * 4) as usize {
        return 0.0;
    }
    // 暗 = 亮度 ≤ MASK_DARK_LUMA（0~255 分量口径，与 python 脚本一致）。
    const MASK_DARK_LUMA: i32 = 30;

    let scan = |x0: u32, x1: u32, y0: u32, y1: u32| -> f32 {
        let mut total = 0u64;
        let mut dark = 0u64;
        let mut y = y0;
        while y < y1.min(h) {
            let mut x = x0;
            while x < x1.min(w) {
                let i = ((y * w + x) * 4) as usize;
                let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
                total += 1;
                if (299 * r + 587 * g + 114 * b) / 1000 <= MASK_DARK_LUMA {
                    dark += 1;
                }
                x += 2;
            }
            y += 2;
        }
        if total == 0 {
            0.0
        } else {
            dark as f32 / total as f32
        }
    };

    let left = scan(0, (w as f32 * 0.03) as u32, (h as f32 * 0.13) as u32, (h as f32 * 0.90) as u32);
    let right = scan(
        (w as f32 * 0.97) as u32,
        w,
        (h as f32 * 0.13) as u32,
        (h as f32 * 0.90) as u32,
    );
    let bottom = scan(
        (w as f32 * 0.05) as u32,
        (w as f32 * 0.95) as u32,
        (h as f32 * 0.92) as u32,
        (h as f32 * 0.99) as u32,
    );
    left.min(right).min(bottom)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            v.extend_from_slice(&[b, g, r, 255]);
        }
        v
    }

    #[test]
    fn black_frame_has_no_corner_content() {
        let f = solid(64, 64, 0, 0, 0);
        let p = corner_has_content(&f, 64, 64);
        assert_eq!(p.corner_content_ratio, 0.0);
    }

    #[test]
    fn colorful_frame_has_corner_content() {
        let f = solid(64, 64, 128, 60, 200);
        let p = corner_has_content(&f, 64, 64);
        assert!(p.corner_content_ratio > 0.9, "满屏彩色应判为有内容");
    }

    #[test]
    fn white_frame_is_light() {
        // 128×128：C# 的判据有 `w < 100 || h < 100` 的硬门（小帧一律拒），
        // 测试帧必须过这道门，否则测的是「被拒」而不是「判亮」。
        let f = solid(128, 128, 255, 255, 255);
        assert!(is_mostly_light(&f, 128, 128));
    }

    #[test]
    fn black_frame_is_not_light() {
        let f = solid(128, 128, 0, 0, 0);
        assert!(!is_mostly_light(&f, 128, 128));
    }

    #[test]
    fn dark_league_home_not_light() {
        // 深色主页（RGB 40/45/60），三通道都够不到 180，不能判成亮底。
        let f = solid(128, 128, 40, 45, 60);
        assert!(!is_mostly_light(&f, 128, 128));
    }

    #[test]
    fn white_document_over_dark_border_is_still_light() {
        // 我的联赛说明页的真实形态：深色主题里浮起一整幅白底文档。
        // 中央 70% 全白、四周深色（HUD/边框）。
        //
        // 这正是「全帧平均亮度」判据会漏、C# 逐像素判据能过的场景：
        // 中央只占全帧 49% 面积，均值被四周暗边拉到 0.49（< 0.62），
        // 但中央区域本身的亮像素占比是 100%。
        let w = 128u32;
        let h = 128u32;
        let mut v = solid(w, h, 20, 22, 28);
        let x0 = (w as f64 * 0.15) as u32;
        let x1 = (w as f64 * 0.85) as u32;
        let y0 = (h as f64 * 0.15) as u32;
        let y1 = (h as f64 * 0.85) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                v[i] = 255;
                v[i + 1] = 255;
                v[i + 2] = 255;
            }
        }
        assert!(
            mean_luma(&v, w, h) < 0.62,
            "构造前提：全帧均值必须低于 0.62（否则测不出退化）"
        );
        assert!(
            is_mostly_light(&v, w, h),
            "中央白底文档页必须判亮底（平均亮度判据会漏）"
        );
    }

    #[test]
    fn pure_green_detected() {
        let f = solid(64, 64, 40, 200, 60);
        let ratio = count_green(&f, 64, 64);
        assert!(ratio > 0.9, "纯绿应被识别，实际 {ratio}");
    }

    #[test]
    fn grey_is_not_green() {
        let f = solid(64, 64, 128, 128, 128);
        assert_eq!(count_green(&f, 64, 64), 0.0);
    }

    #[test]
    fn wrong_buffer_size_is_safe() {
        // 缓冲区比声明的小：不能 panic，返回默认值
        let small = vec![0u8; 16];
        assert_eq!(corner_has_content(&small, 64, 64).corner_content_ratio, 0.0);
        assert_eq!(mean_luma(&small, 64, 64), 0.0);
        assert_eq!(count_green(&small, 64, 64), 0.0);
    }

    #[test]
    fn zero_size_is_safe() {
        let f = vec![0u8; 16];
        assert_eq!(corner_has_content(&f, 0, 0).corner_content_ratio, 0.0);
    }

    #[test]
    fn probe_all_consistent_with_individual() {
        let f = solid(64, 64, 200, 180, 60);
        let all = probe_all(&f, 64, 64);
        assert_eq!(all.corner_content_ratio, corner_has_content(&f, 64, 64).corner_content_ratio);
        assert_eq!(all.mean_luma, mean_luma(&f, 64, 64));
        assert_eq!(all.green_ratio, count_green(&f, 64, 64));
        assert_eq!(all.pitch_ratio, count_pitch(&f, 64, 64));
        assert_eq!(all.dark_pitch_ratio, count_dark_pitch(&f, 64, 64));
    }

    #[test]
    fn lawn_green_is_pitch() {
        // 草地绿（G 明显高于 R/B 且有亮度）→ 中央占比接近 1
        let f = solid(64, 64, 60, 200, 90);
        assert!(count_pitch(&f, 64, 64) > 0.95);
    }

    #[test]
    fn menu_dark_ui_is_not_pitch() {
        // 深色 UI 面板（国服主界面底色）不能判成球场
        let f = solid(64, 64, 40, 45, 60);
        assert_eq!(count_pitch(&f, 64, 64), 0.0);
    }

    #[test]
    fn dark_night_pitch_hits_dark_ratio_not_bright() {
        // 夜场草地 RGB(18,21,11)：亮绿判据全灭，但暗光判据能认出
        let f = solid(64, 64, 11, 21, 18);
        assert_eq!(count_pitch(&f, 64, 64), 0.0, "暗场不该满足亮草地绿");
        assert!(
            count_dark_pitch(&f, 64, 64) > 0.95,
            "暗场应由下半屏偏绿判据接住"
        );
    }

    #[test]
    fn dark_mask_around_a_centered_panel_is_a_popup() {
        // 户内系统弹窗的唯一长法：居中浅色面板 + 背后黑遮罩铺到窗口四边。
        let w = 256u32;
        let h = 256u32;
        let mut f = solid(w, h, 0, 0, 0);
        for y in (h / 4)..(3 * h / 4) {
            for x in (w / 4)..(3 * w / 4) {
                let i = ((y * w + x) * 4) as usize;
                f[i] = 240;
                f[i + 1] = 240;
                f[i + 2] = 240;
            }
        }
        assert!(
            mask_dark_ratio(&f, w, h) > 0.95,
            "黑遮罩必须整条边都是暗的，实际 {}",
            mask_dark_ratio(&f, w, h)
        );
    }

    #[test]
    fn pitch_has_no_popup_mask() {
        // 比赛画面的草地一直铺到窗口边框 —— 这是「比赛帧不是弹窗」的像素证据。
        let f = solid(256, 256, 60, 200, 90);
        assert_eq!(mask_dark_ratio(&f, 256, 256), 0.0);
    }

    #[test]
    fn mask_ratio_is_safe_on_short_buffers() {
        let small = vec![0u8; 16];
        assert_eq!(mask_dark_ratio(&small, 64, 64), 0.0);
        assert_eq!(mask_dark_ratio(&small, 0, 0), 0.0);
    }

    #[test]
    fn corner_region_is_ignored_by_pitch() {
        // 只有角区绿、中央是深色 UI → 不算球场（主界面绿卡就只占下半屏一侧）
        let w = 64;
        let h = 64;
        let mut f = solid(w, h, 30, 30, 40);
        // 角块取短边 1/16（64/16=4），保证完全落在中央窗口 15%~85% 之外
        for y in 0..(h / 16) {
            for x in 0..(w / 16) {
                let i = ((y * w + x) * 4) as usize;
                f[i] = 60;
                f[i + 1] = 200;
                f[i + 2] = 90;
            }
        }
        assert_eq!(count_pitch(&f, w, h), 0.0, "角区绿色不该进中央判据");
    }
}
