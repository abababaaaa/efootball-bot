//! 只读取 Steam 当前登录账号的 eFootball 覆盖项。切号后重新查询，不扫描其他账号。
use crate::gamepath::INTL_STEAM_APP_ID;

pub const OVERRIDE_NOTICE: &str = "[手柄冲突] 当前 Steam 账号为 eFootball 开启了 Steam 输入覆盖（UseSteamControllerConfig=2）。如按键无响应，请在 Steam 库 → eFootball → 属性 → 控制器选择「禁用 Steam 输入」，完全退出并重启游戏。";

/// Only use Steam's active process. A remembered account may not be logged in.
#[cfg(windows)]
pub fn active_user() -> Option<u32> {
    windows_registry::CURRENT_USER.open(r"Software\Valve\Steam\ActiveProcess")
        .ok()?.get_u32("ActiveUser").ok().filter(|&id| id != 0)
}

#[cfg(not(windows))]
pub fn active_user() -> Option<u32> { None }

/// None 表示无法判断，不能用其他账号或全局控制器记录代替。
#[cfg(windows)]
pub fn active_override() -> Option<bool> {
    let steam = windows_registry::CURRENT_USER
        .open(r"Software\Valve\Steam")
        .ok()?;
    let user = active_user()?;
    let file = std::path::PathBuf::from(steam.get_string("SteamPath").ok()?)
        .join("userdata")
        .join(user.to_string())
        .join("config/localconfig.vdf");
    parse_override(&std::fs::read_to_string(file).ok()?)
}

#[cfg(not(windows))]
pub fn active_override() -> Option<bool> {
    None
}

// Steam 写出的 KeyValues 文本以引号包裹键和值。跳过字符串内部的转义引号和括号。
enum Token<'a> {
    Open,
    Close,
    Text(&'a str),
}

fn token<'a>(input: &mut &'a str) -> Option<Token<'a>> {
    loop {
        *input = input.trim_start();
        if !input.starts_with("//") {
            break;
        }
        *input = input.split_once('\n')?.1;
    }
    if input.starts_with(['{', '}']) {
        let (brace, rest) = input.split_at(1);
        *input = rest;
        return Some(if brace == "{" {
            Token::Open
        } else {
            Token::Close
        });
    }
    let text = input.strip_prefix('"')?;
    let mut chars = text.char_indices();
    while let Some((i, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next()?;
            }
            '"' => {
                *input = &text[i + 1..];
                return Some(Token::Text(&text[..i]));
            }
            _ => {}
        }
    }
    None
}

fn parse_override(text: &str) -> Option<bool> {
    let path = [
        "UserLocalConfigStore",
        "Software",
        "Valve",
        "Steam",
        "apps",
        INTL_STEAM_APP_ID,
    ];
    let mut input = text.trim_start_matches('\u{feff}');
    let mut stack = Vec::new();
    let mut valid_root = false;
    let mut found = false;
    while !input.trim_start().is_empty() {
        let key = match token(&mut input)? {
            Token::Close => {
                stack.pop()?;
                continue;
            }
            Token::Text(key) => key,
            Token::Open => return None,
        };
        match token(&mut input)? {
            Token::Open => {
                if stack.is_empty() {
                    if valid_root || !key.eq_ignore_ascii_case(path[0]) {
                        return None;
                    }
                    valid_root = true;
                }
                stack.push(key);
            }
            Token::Close => return None,
            Token::Text(value)
                if key.eq_ignore_ascii_case("UseSteamControllerConfig")
                    && stack.len() == path.len()
                    && stack
                        .iter()
                        .zip(path)
                        .all(|(a, b)| a.eq_ignore_ascii_case(b)) =>
            {
                found = value == "2";
            }
            _ => {}
        }
    }
    (stack.is_empty() && valid_root).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_current_game_app_override_counts() {
        let vdf = r#""UserLocalConfigStore" {
            "controller_config" { "1665460" { "UseSteamControllerConfig" "2" } }
            "Software" { "Valve" { "Steam" { "Apps" {
                "42" { "UseSteamControllerConfig" "2" }
                "1665460" { "LaunchOptions" "a \"quoted\" }" "user" "{" SETTING }
            } } } }
        }"#;
        for (item, expected) in [
            ("", false),
            (r#""UseSteamControllerConfig" "1""#, false),
            (r#""UseSteamControllerConfig" "2""#, true),
            (r#""other" { "UseSteamControllerConfig" "2" }"#, false),
        ] {
            assert_eq!(
                parse_override(&vdf.replace("SETTING", item)),
                Some(expected)
            );
        }
        assert_eq!(parse_override(r#""UserLocalConfigStore" {"#), None);
    }

    #[test]
    #[ignore = "requires a logged-in Steam account"]
    fn live_account_read_only() {
        println!(
            "eFootball Steam Input override = {:?}",
            active_override().unwrap()
        );
    }
}
