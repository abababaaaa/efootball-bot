//! 手柄输入活性判据（对应 C# `InputLivenessProbe` 的识别部分）。
//!
//! ## 为什么需要它
//!
//! 掌机睡眠唤醒后 Steam Input 转发层偶发卡死：设备全部「在线」、bot 照常按导航序列，
//! 但游戏一个键都收不到，旧实现只能在页面等待超时后抛一个技术栈。
//!
//! ## 为什么用文字指纹而不是像素
//!
//! 菜单背景有动画，像素永远在变 —— 用它判「画面有没有反应」恒为真，等于不判。
//! 反过来，同一段**可读文字**连续 45 秒一字不差、期间还按过 3 次键，
//! 那就不是在玩游戏，是卡住了。比赛里比分与计时每秒都在变，天然不会触发。
//!
//! ## 水印页必须单独排除（2026-11-20 00:52 实机事故）
//!
//! 加载页 / 开赛过场 / 黑屏的常见形态是只剩「实况足球在线」「eFootball」和版本号，
//! 这类页面拼接起来有几十个字符，长度检查骗得过 [`is_readable`]，
//! 于是被当成「可读页面卡住 45 秒」→ 按下 / A / B 全无反应（加载页本来就不吃这些键）
//! → 判「手柄输入已死」把挂机停了。实际游戏正在渲染进球后的球场全景，画面完全正常，
//! 用户看到的是「没出错却自己停了」。

use crate::OcrResult;

/// 文字指纹最短长度：太短的页面（「加载中」之类）不参与判定，避免误报。
pub const MIN_SIGNATURE_CHARS: usize = 12;

/// 同屏文字保持不变多久才值得探测（毫秒）。
pub const STUCK_MS: u64 = 45_000;

/// 这期间至少要按下这么多次键，才说明「我们确实在操作但它没反应」。
pub const MIN_ACTIONS_DURING_STUCK: u32 = 3;

/// 指纹上限：整页最多百余词，正常不会到这个数。
const SIGNATURE_CAP: usize = 600;

/// 水印 / 版本号片段：去掉这些之后还剩字，就说明这一屏有真内容。
const WATERMARK_FRAGMENTS: [&str; 13] = [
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
    // 国服启动页上那行「PES / eFootball」中文副标题也会被 OCR 读成带「在线」的整串，
    // 加这一条把国服也盖住（正式版的清单里没有，但那边没有国服启动页这个形态）。
    "在线",
];

/// 页面文字指纹：按阅读顺序拼接的规范化词文本。
///
/// 与像素无关 —— 菜单背景动画、粒子特效不影响它；页面内容一变（哪怕只多一个按钮）就会变。
/// 空页返回空串（`is_readable` 会把空串判成不可读）。
pub fn text_signature(ocr: &OcrResult) -> String {
    if ocr.words.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(256);
    for w in ocr.merged_words() {
        out.push_str(&w.norm().norm());
        if out.chars().count() >= SIGNATURE_CAP {
            break;
        }
    }
    out.chars().take(SIGNATURE_CAP).collect()
}

/// 页面文字够不够「可读」（太短视为加载页 / 黑屏，不参与活性判定）。
pub fn is_readable(signature: &str) -> bool {
    signature.chars().count() >= MIN_SIGNATURE_CHARS
}

/// 判断这一屏是不是「只有水印」。
///
/// 完全空页返回 false（交给 [`is_readable`] 处理，空页本来就不可读）。
pub fn is_watermark_page(ocr: &OcrResult) -> bool {
    if ocr.words.is_empty() {
        return false;
    }
    for w in ocr.merged_words() {
        let rest = strip_watermark(&w.text.to_lowercase());
        if rest.chars().count() >= 2 {
            return false;
        }
        // 单个汉字也算真内容；剩下的单个拉丁字母（OCR 把 logo 读成 X / O / V）算水印噪声。
        if let Some(ch) = rest.chars().next() {
            if is_cjk(ch) {
                return false;
            }
        }
    }
    true
}

/// 剥掉水印词、版本号里的数字与标点，只留字母 / 汉字。
pub fn strip_watermark(text: &str) -> String {
    let mut t = text.to_string();
    for frag in WATERMARK_FRAGMENTS {
        t = t.replace(frag, "");
    }
    t.chars()
        .filter(|c| c.is_alphabetic())
        .collect::<String>()
}

fn is_cjk(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
}

/// 这一帧该不该参与活性判定（可读 + 不是水印页）。
pub fn participates(ocr: &OcrResult) -> bool {
    if is_watermark_page(ocr) {
        return false;
    }
    is_readable(&text_signature(ocr))
}

/// 判死时给用户的提示（与正式版同一口径：说清楚「下一步做什么」，不打堆栈）。
pub const DEAD_MESSAGE: &str =
    "游戏没有收到任何手柄输入：同一页面文字卡住超过 45 秒，期间按了方向键 / A / B 都没有任何反应。\
     挂机已停止，避免继续盲按。\n\
     常见原因：掌机 / 笔记本睡眠唤醒后 Steam Input 转发层卡死。\n\
     处理办法：完全退出 Steam（托盘右键→退出）后重新打开游戏再试，必要时重启电脑；\
     也可在 Steam 库右键 eFootball → 属性 → 控制器，停用 Steam Input。";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrWord;

    fn ocr(texts: &[&str]) -> OcrResult {
        OcrResult {
            words: texts
                .iter()
                .map(|t| OcrWord::new(*t, 0.5, 0.5, 0.05, 0.02).with_confidence(0.9))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn signature_is_the_normalized_reading_order_text() {
        let o = ocr(&["我的联赛", "开始比赛", "赛季 3"]);
        let sig = text_signature(&o);
        assert!(sig.contains("我的联赛"), "指纹：{sig}");
        assert!(sig.contains("开始比赛"), "指纹：{sig}");
        // 空白被规范化掉
        assert!(!sig.contains(' '), "指纹里不该留空白：{sig}");
    }

    #[test]
    fn empty_page_has_an_empty_signature() {
        assert_eq!(text_signature(&OcrResult::default()), "");
        assert!(!is_readable(""));
    }

    #[test]
    fn short_pages_are_not_readable() {
        assert!(!is_readable(&text_signature(&ocr(&["加载中"]))));
        assert!(is_readable(&text_signature(&ocr(&[
            "我的联赛",
            "开始比赛",
            "赛季"
        ]))));
    }

    #[test]
    fn watermark_page_is_recognised() {
        // 实机形态：只剩 logo 与版本号（数字与标点会被剥掉，但它们撑起了长度）。
        let o = ocr(&["实况足球在线", "eFootball", "11.1.0.1.124916"]);
        assert!(is_watermark_page(&o));
        assert!(!participates(&o), "水印页不参与活性判定");
    }

    #[test]
    fn a_real_page_is_never_a_watermark() {
        // 「我的联赛」剥完水印还剩三个汉字 —— 真内容。
        let o = ocr(&["eFootball", "我的联赛"]);
        assert!(!is_watermark_page(&o));
        assert!(participates(&o));
    }

    #[test]
    fn a_single_cjk_char_counts_as_content() {
        // logo 被读成单个汉字时不能当水印 —— 那是 OCR 噪声，但按正式版口径算内容。
        let o = ocr(&["侠", "eFootball"]);
        assert!(!is_watermark_page(&o));
    }

    #[test]
    fn a_single_latin_letter_is_watermark_noise() {
        let o = ocr(&["X", "eFootball", "版本 11.1"]);
        assert!(is_watermark_page(&o));
    }

    #[test]
    fn live_page_changes_the_signature() {
        let a = text_signature(&ocr(&["我的联赛", "开始比赛"]));
        let b = text_signature(&ocr(&["我的联赛", "比赛记录"]));
        assert_ne!(a, b, "内容变了指纹必须变");
    }
}
