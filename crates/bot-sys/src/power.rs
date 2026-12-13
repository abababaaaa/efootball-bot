#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    None,
    Sleep,
    Shutdown,
}

pub fn parse_power_action(raw: &str) -> PowerAction {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sleep" => PowerAction::Sleep,
        "shutdown" => PowerAction::Shutdown,
        _ => PowerAction::None,
    }
}

/// 仅显式调用时执行。成功表示命令正常退出。
pub fn execute_power_action(action: PowerAction) -> Result<String, String> {
    if action == PowerAction::None {
        return Ok("未执行电源操作".into());
    }
    #[cfg(not(windows))]
    return Err("仅支持 Windows 电源操作".into());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NOTICE: &str = "Ebot-r 挂机已完成，60 秒后自动关机（可运行 shutdown /a 取消）";
        let (program, args, message): (_, &[&str], _) = match action {
            PowerAction::Shutdown => ("shutdown.exe", &["/s", "/t", "60", "/c", NOTICE], NOTICE),
            PowerAction::Sleep => (
                "rundll32.exe",
                &["powrprof.dll,SetSuspendState", "0,1,0"],
                "已请求系统睡眠",
            ),
            PowerAction::None => unreachable!(),
        };
        let root = std::env::var_os("SystemRoot").ok_or("未找到 SystemRoot")?;
        let status = std::process::Command::new(std::path::Path::new(&root).join("System32").join(program))
            .args(args)
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .status()
            .map_err(|e| format!("{program} 启动失败：{e}"))?;
        if status.success() {
            Ok(message.into())
        } else {
            Err(format!("{program} 执行失败：{status}"))
        }
    }
}

#[test]
fn parses_only_known_actions() {
    use PowerAction::*;
    assert_eq!(parse_power_action(" Sleep "), Sleep);
    assert_eq!(parse_power_action("SHUTDOWN"), Shutdown);
    for raw in ["none", "", "restart", "shutdown /s"] {
        assert_eq!(parse_power_action(raw), None);
    }
}
