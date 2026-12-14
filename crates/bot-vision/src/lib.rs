//! bot-vision —— 感知层的纯逻辑部分（OCR 结果规范化 / 节流 / 像素探针）。
//!
//! 对应 C# `Core/Vision` 2669 行里的**可单测部分**。推理引擎本体（ort）不在这一版，
//! 但所有「拿到识别结果之后怎么判断」的逻辑都在这里，且全部有单测。
//!
//! 三个硬约束（来自正式版 MODULES.md §4.1 与踩坑记录）：
//! 1. OCR 归一化必须先做 NFKC 式压缩 + 去标点 + 繁简替换，否则繁体误识会漏判；
//! 2. 静帧必须指数退避（×1/2/4/8 封顶），画面一变立刻清零；
//! 3. 水印/加载页必须从输入活性探针里排除，否则「没出错却自己停了」。

pub mod card;
pub mod dialog_panel;
pub mod lexicon;
pub mod liveness;
pub mod ocr;
pub mod ocr_result;
pub mod probe;
pub mod popup;
pub mod quick;
pub mod reconnect;
pub mod region;
pub mod throttle;

pub use card::{find_card, locate as locate_result_card, CardHit};
pub use dialog_panel::{
    accent_share, is_dialog_panel_on_black, median_chroma, outside_dark_share_of, panel_rect,
    ring_luma, PanelRect,
};
pub use ocr::{OcrText, REPLACEMENTS};
pub use ocr_result::{OcrLine, OcrResult, OcrWord};
pub use probe::{
    badge_has_content, badge_ratio, blue_advance_ratio, corner_has_content, count_dark_pitch,
    count_green, count_pitch, dhash_distance, has_blue_advance_button, has_top_right_skip_capsule,
    is_mostly_light, mask_dark_ratio, probe_all, probe_all_with_dhash, ui_dhash, ProbeResult,
    UI_DHASH_STILL_MAX_DIST,
};
pub use region::{
    area_factor, count_blue, count_blue_ref, count_gray, count_gray_ref, count_green_area,
    count_green_ref, count_red, count_red_ref, has_top_tabs, median_luma, to_reference,
    REF_HEIGHT, REF_WIDTH,
};
pub use throttle::{OcrThrottle, ThrottleDecision};
pub use reconnect::{
    decide_reconnect, is_reconnect_dialog, ReconnectAction, ReconnectHit, ReconnectVerdict,
    ReconnectWatch,
};
pub use popup::{decide as decide_popup, PopupAction, PopupButton};
pub use quick::{
    in_match_advance, in_match_advance_for, quick_advance, quick_advance_for, QuickHit,
};
pub use liveness::{
    is_readable as liveness_readable, is_watermark_page, participates as liveness_participates,
    strip_watermark, text_signature as liveness_signature, DEAD_MESSAGE as LIVENESS_DEAD_MESSAGE,
    MIN_ACTIONS_DURING_STUCK, MIN_SIGNATURE_CHARS, STUCK_MS as LIVENESS_STUCK_MS,
};
