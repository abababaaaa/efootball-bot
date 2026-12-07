//! 推进阶梯（RT → A → 鼠标 → 键盘键）的日志节流。思路照正式版
//! `Core/Bot/Match/MatchPlay.cs:128 IdleTapAsync` 的「60 秒节流」，
//! 这里换成按**轮次**节流，因为阶梯是按轮转的。
//!
//! # 为什么要节流
//!
//! 国服一段卡住的页面，阶梯会一直转：RT 不动 → A 不动 → 鼠标点几档落点轮转，
//! 每轮 2~3 秒。改之前**每一轮都写一条 Info**：
//!
//! ```text
//! 段位积分页：第 15 轮·鼠标(弹窗按钮行 0.870,0.920)——后台消息，需以管理员运行
//! 段位积分页：第 16 轮·鼠标(另一版按钮行 0.870,1.000)——后台消息，需以管理员运行
//! 段位积分页：第 17 轮·重发 RT（手柄通道偶发被吞）
//! 段位积分页：第 18 轮·按 B 试关弹窗
//! … 连续 150 轮
//! ```
//!
//! 用户看到的就是「日志太拖沓」。真正有信息量的只有三行：**开始推这一页**、
//! **RT 不动改按 A**、**A 也不动该上鼠标了**；之后同一条阶梯的重复轮次是纯噪声，
//! 只剩「卡了多久」一个信息，而那件事一条心跳就够了。
//!
//! # 分级规则
//!
//! | 情形 | 级别 | 上屏 | 理由 |
//! |---|---|---|---|
//! | 第 1~3 轮（RT → A → 首次鼠标） | Info | 是 | 阶梯的三级，用户要知道现在按什么 |
//! | 手段变化（如网页层改按键盘键） | Info | 是 | 解释了「为什么换招」 |
//! | 每 12 轮 | Info | 是 | 心跳：让「日志不动」不等于「程序卡死」 |
//! | 每 24 轮 | Error | 是 | 真卡住了，必须看见（约 1 分钟） |
//! | 其余重复轮次 | Debug | 否 | 文件里仍有全量，界面不刷 |
//!
//! 文件日志全量（Debug 也写），界面只显示 Info 以上 —— 与正式版
//! `MainWindow.Logs.AppendLog` 里的 `if (lv == LogLevel.Debug) return;` 一致。

use bot_engine::SideEffect;

/// 心跳间隔（轮）。一轮约 2~3 秒，12 轮 ≈ 30 秒。
pub const HEARTBEAT_EVERY: u32 = 12;

/// 卡死升级为 Error 的轮次（约 1 分钟）。
pub const STUCK_AT: u32 = 24;

/// 阶梯前几轮必须逐条可见（RT / A / 首次鼠标）。
pub const MILESTONE_MAX: u32 = 3;

/// 一条阶梯日志该用什么级别。
///
/// `changed` = 这一轮的手段与上一轮**不同**（例如网页层页面改按页面印的键盘键，
/// 或阶梯从鼠标跳到按 B 退出）。同一条阶梯上的重复轮次传 `false`。
pub fn level_for(attempt: u32, changed: bool) -> Option<&'static str> {
    let attempt = attempt.max(1);
    if !changed && attempt % STUCK_AT == 0 {
        return Some("Error");
    }
    if changed {
        return Some("Info");
    }
    if attempt <= MILESTONE_MAX {
        return Some("Info");
    }
    if attempt % HEARTBEAT_EVERY == 0 {
        return Some("Info");
    }
    Some("Debug")
}

/// 按节流规则把一条阶梯日志塞进 `effects`。
pub fn push(effects: &mut Vec<SideEffect>, attempt: u32, changed: bool, text: impl Into<String>) {
    let level = level_for(attempt, changed).unwrap_or("Debug");
    push_with(effects, level, text);
}

/// 指定级别塞一条（前台真点击、按 B 退出这类「必须看见」的事件用）。
pub fn push_with(effects: &mut Vec<SideEffect>, level: &'static str, text: impl Into<String>) {
    effects.push(SideEffect::Log {
        level,
        text: text.into(),
    });
}

/// 心跳文案：把「当前手段」带上，这样重复轮次降级后信息也不丢。
pub fn heartbeat_text(what: &str, attempt: u32, how: &str) -> String {
    format!(
        "{what}：已 {attempt} 轮仍未推进（当前手段：{how}）——继续轮转；若长时间不动，请看游戏窗口是否被弹窗/加载挡住"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 阶梯前三级逐条可见() {
        assert_eq!(level_for(1, false), Some("Info"));
        assert_eq!(level_for(2, false), Some("Info"));
        assert_eq!(level_for(3, false), Some("Info"));
    }

    #[test]
    fn 同手段重复轮次降级为调试() {
        assert_eq!(level_for(4, false), Some("Debug"));
        assert_eq!(level_for(7, false), Some("Debug"));
        assert_eq!(level_for(11, false), Some("Debug"));
    }

    #[test]
    fn 每十二轮一条心跳() {
        assert_eq!(level_for(12, false), Some("Info"));
        assert_eq!(level_for(13, false), Some("Debug"));
        assert_eq!(level_for(36, false), Some("Info"));
    }

    #[test]
    fn 卡满一分钟升级为错误() {
        assert_eq!(level_for(24, false), Some("Error"));
        assert_eq!(level_for(48, false), Some("Error"));
    }

    #[test]
    fn 手段变化压过节流() {
        assert_eq!(level_for(24, true), Some("Info"));
        assert_eq!(level_for(5, true), Some("Info"));
    }

    #[test]
    fn 第零轮按第一轮算() {
        assert_eq!(level_for(0, false), Some("Info"));
    }

    #[test]
    fn push_带级别落到_effect() {
        let mut fx = Vec::new();
        push(&mut fx, 5, false, "段位积分页：第5轮·鼠标");
        match &fx[0] {
            SideEffect::Log { level, text } => {
                assert_eq!(*level, "Debug");
                assert!(text.contains("第5轮"));
            }
            other => panic!("应是日志副作用，实际 {other:?}"),
        }
    }

    #[test]
    fn 心跳带上当前手段() {
        let t = heartbeat_text("段位积分页", 12, "鼠标 0.870,0.920");
        assert!(t.contains("12 轮"));
        assert!(t.contains("鼠标 0.870,0.920"));
    }
}
