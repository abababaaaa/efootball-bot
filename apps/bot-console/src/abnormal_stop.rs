//! 非正常结束流程的现场快照、PNG 落盘与简易判断。
//!
//! 当挂机流程因异常原因终止（页面/加载超时、流程循环停机、导航停滞、页面跳变、
//! 输入失活、抓帧/手柄失败、模块报错、游戏窗口关闭、手柄接管受阻等），
//! 引擎宿主会生成一份 [`AbnormalStopReport`] 交给 GUI：
//! 1. 拉起并前置 Bot 窗口（返回 Bot）；
//! 2. 展示当时抓取到的游戏状态帧（并顺手保存 PNG 到 `data-beta/abnormal-stops/`）；
//! 3. 附带由 [`diagnose`] 生成的简易判断与排查建议。

use std::path::{Path, PathBuf};

use bot_engine::{Observation, Screen};

/// 异常停机严重级别（决定弹窗标签色）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosisSeverity {
    Warn,
    Danger,
}

/// 针对非正常结束现场的简易判断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleDiagnosis {
    /// 简短分类标签（如「页面卡死超时」「输入链路失活」）。
    pub category: String,
    /// 严重级别。
    pub severity: DiagnosisSeverity,
    /// 一句话核心判断（结合停机原因 + 当时识别画面）。
    pub summary: String,
    /// 1~3 条可操作的排查建议。
    pub hints: Vec<String>,
}

/// 引擎线程传给 GUI 弹窗的完整非正常结束报告。
#[derive(Debug, Clone)]
pub struct AbnormalStopReport {
    /// 发生时间（本地 `HH:MM:SS`）。
    pub timestamp: String,
    /// 发生时的模块名称（如「我的联赛」）。
    pub module_name: String,
    /// 原始停止原因。
    pub reason: String,
    /// 当时识别到的画面名称（如「联赛主页」/「未知画面」/「未采集到画面」）。
    pub screen_label: String,
    /// 当时画面的识别依据摘要（OCR / 探针依据）。
    pub evidence: String,
    /// 当时 OCR 词数。
    pub ocr_words: usize,
    /// 当时是否处于全黑帧。
    pub blind: bool,
    /// 已完成场次。
    pub matches_done: u64,
    /// 简易判断结果。
    pub diagnosis: SimpleDiagnosis,
    /// 当时游戏状态帧原始 BGRA 像素（宽, 高）。
    pub frame: Option<(Vec<u8>, u32, u32)>,
    /// 截图落盘路径（若成功保存为 PNG）。
    pub saved_png: Option<PathBuf>,
}

impl AbnormalStopReport {
    /// 生成便于复制粘贴反馈的文本摘要。
    pub fn format_summary(&self) -> String {
        let mut lines = vec![
            format!("【非正常结束】{}", self.diagnosis.category),
            format!("时间：{}", self.timestamp),
            format!("模块：{}（已完成 {} 场）", self.module_name, self.matches_done),
            format!("结束原因：{}", self.reason),
            format!(
                "当时画面：{}（OCR {} 词{}）",
                self.screen_label,
                self.ocr_words,
                if self.blind { "，全黑帧" } else { "" }
            ),
        ];
        if !self.evidence.trim().is_empty() {
            lines.push(format!("识别依据：{}", self.evidence.trim()));
        }
        lines.push(format!("简易判断：{}", self.diagnosis.summary));
        if !self.diagnosis.hints.is_empty() {
            lines.push("排查建议：".to_string());
            for (idx, h) in self.diagnosis.hints.iter().enumerate() {
                lines.push(format!("{}. {}", idx + 1, h));
            }
        }
        if let Some(p) = &self.saved_png {
            lines.push(format!("现场截图：{}", p.display()));
        }
        lines.join("\n")
    }
}

/// 根据停止原因与最后一帧观察结果，生成面向用户的简易判断。
pub fn diagnose(
    reason: &str,
    obs: Option<&Observation>,
    has_frame: bool,
) -> SimpleDiagnosis {
    let screen = obs.map(|o| o.screen).unwrap_or(Screen::Unknown);
    let screen_label = if obs.is_some() {
        screen.label()
    } else {
        "未采集到画面"
    };
    let blind = obs.is_some_and(|o| o.blind);
    let words = obs.map(|o| o.words).unwrap_or(0);
    let ev_text = obs.map(|o| o.evidence.as_str()).unwrap_or("");

    // 1. 游戏窗口关闭 / 崩溃
    if reason.contains("游戏窗口已关闭") {
        return SimpleDiagnosis {
            category: "游戏窗口已关闭".into(),
            severity: DiagnosisSeverity::Danger,
            summary: format!(
                "检测到游戏进程/窗口意外消失（退出前最后画面：「{screen_label}」），已自动停机。"
            ),
            hints: vec![
                "检查游戏是否闪退、被系统回收或手动关闭".into(),
                "重新启动游戏并进入菜单页后再开始挂机".into(),
            ],
        };
    }

    // 2. 手柄接管受阻 / 发手柄失败
    if reason.contains("PAD_TAKEOVER_BLOCKED")
        || reason.contains("接管受阻")
        || reason.contains("发手柄失败")
        || reason.contains("物理手柄")
    {
        return SimpleDiagnosis {
            category: "手柄输出异常".into(),
            severity: DiagnosisSeverity::Danger,
            summary: format!(
                "虚拟手柄/进程代理无法正常接管或发送按键（当前画面：「{screen_label}」）。"
            ),
            hints: vec![
                "检查是否插着实体手柄占用了玩家 1 槽位，或 Steam Input 未关闭".into(),
                "若使用进程代理模式，确认已投放 xinput1_3.dll 且重开过游戏".into(),
                "可前往「手柄后端」页执行一键自检或切换手柄模式".into(),
            ],
        };
    }

    // 3. 输入活性失活
    if reason.contains("输入自检")
        || reason.contains("失活")
        || reason.contains("未见页面")
        || reason.contains("Steam Input")
    {
        return SimpleDiagnosis {
            category: "手柄输入失活".into(),
            severity: DiagnosisSeverity::Danger,
            summary: format!(
                "连续发送手柄按键但游戏停留在「{screen_label}」毫无响应，疑似输入链路被拦截。"
            ),
            hints: vec![
                "确认已关闭 Steam 控制器配置（Steam Input）".into(),
                "检查游戏内是否弹出了系统弹窗或被杀毒/外设软件拦截".into(),
                "如启用了进程代理，尝试重启游戏后再开始挂机".into(),
            ],
        };
    }

    // 4. 抓帧失败 / 全黑帧
    if reason.contains("抓帧失败") || blind {
        return SimpleDiagnosis {
            category: if blind { "游戏画面全黑" } else { "抓帧链路中断" }.into(),
            severity: DiagnosisSeverity::Danger,
            summary: if blind {
                "捕获到的游戏帧为全黑，Bot 无法识别当前界面状态。".into()
            } else {
                format!("无法继续从游戏窗口抓取画面（{reason}）。")
            },
            hints: vec![
                "不要最小化游戏窗口，并确保游戏运行在窗口化/无边框模式".into(),
                "若开启了后台停靠且使用 GDI 捕获，建议关闭后台停靠或检查显卡驱动".into(),
            ],
        };
    }

    // 5. 流程循环停机 / 导航循环 / 导航停滞
    if reason.contains("[流程循环停机]")
        || reason.contains("连续循环")
        || reason.contains("导航停滞")
    {
        return SimpleDiagnosis {
            category: "界面导航陷入循环".into(),
            severity: DiagnosisSeverity::Warn,
            summary: format!(
                "Bot 在「{screen_label}」反复执行相同操作但页面未按预期推进（OCR {words} 词）。"
            ),
            hints: vec![
                "查看上方截图确认游戏是否出现未适配的新弹窗、活动变更或选卡异常".into(),
                "手动处理当前游戏页面后，回到对应入口页重新启动挂机".into(),
            ],
        };
    }

    // 6. 页面连续跳变 / 感知复核超时
    if reason.contains("持续跳变") || reason.contains("未能复核") {
        return SimpleDiagnosis {
            category: "画面不稳定/识别受阻".into(),
            severity: DiagnosisSeverity::Warn,
            summary: format!(
                "画面在「{screen_label}」附近持续抖动或长时间无法完成识别复核（OCR {words} 词）。"
            ),
            hints: vec![
                "检查游戏窗口是否被其他窗口遮挡、频繁切屏或帧率过低".into(),
                "查看上方截图确认当前是否停留在异常动画或遮罩层".into(),
            ],
        };
    }

    // 7. 页面超时 / 加载超时
    if reason.contains("超时") {
        let is_loading = reason.contains("加载") || screen == Screen::Loading;
        return SimpleDiagnosis {
            category: if is_loading { "加载界面超时" } else { "页面停留超时" }.into(),
            severity: DiagnosisSeverity::Warn,
            summary: if is_loading {
                "游戏长时间停留在加载界面未响应，疑似网络波动或服务器卡顿。".into()
            } else if screen == Screen::Unknown {
                format!(
                    "画面长时间处于未识别页面（OCR {words} 词{}），Bot 为防误操作已主动停机。",
                    if ev_text.is_empty() {
                        String::new()
                    } else {
                        format!("，依据：{ev_text}")
                    }
                )
            } else {
                format!(
                    "长时间停留在「{screen_label}」未发生变化（OCR {words} 词），Bot 已停止空转。"
                )
            },
            hints: if is_loading {
                vec![
                    "检查网络连接、加速器或代理是否断线".into(),
                    "若游戏已卡死在加载转圈，建议重启游戏后再挂机".into(),
                ]
            } else {
                vec![
                    "对照上方截图确认游戏是否弹出了特殊提示、维护公告或体力/合同不足提示".into(),
                    "处理当前界面后，回到模块主界面重新开始".into(),
                ]
            },
        };
    }

    // 8. 兜底：模块报错 / 启动失败 / 其他异常
    let frame_note = if has_frame {
        format!("当前画面为「{screen_label}」（OCR {words} 词）")
    } else {
        "未能获取到有效游戏帧".to_string()
    };
    SimpleDiagnosis {
        category: if reason.contains("启动失败") {
            "会话启动失败".into()
        } else {
            "流程异常中断".into()
        },
        severity: DiagnosisSeverity::Danger,
        summary: format!("挂机流程非正常终止，{frame_note}。"),
        hints: vec![
            "查看上方截图与结束原因，确认游戏当前所处界面是否正常".into(),
            "如需排查详情，可点击下方「复制诊断摘要」或查看右栏运行日志".into(),
        ],
    }
}

/// 将 BGRA 帧保存为标准 RGBA PNG 到 `<data_dir>/data-beta/abnormal-stops/`。
///
/// 返回落盘后的完整路径；保存失败时返回 `Err`，调用方应忽略写盘失败而不阻断弹窗显示。
pub fn save_abnormal_frame_png(
    data_dir: &Path,
    bgra: &[u8],
    w: u32,
    h: u32,
) -> std::io::Result<PathBuf> {
    let need = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "帧尺寸溢出"))?;
    if w == 0 || h == 0 || bgra.len() < need {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "帧缓冲区为空或不完整",
        ));
    }

    let dir = data_dir.join("data-beta").join("abnormal-stops");
    std::fs::create_dir_all(&dir)?;

    let (day, min, sec) = current_local_hms();
    let filename = format!("abnormal_{day}_{min:02}{sec:02}.png");
    let path = dir.join(filename);

    let file = std::fs::File::create(&path)?;
    let writer = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder.write_header()?;

    // 抓帧是 BGRA，PNG 需要 RGBA，交换 R/B 并固定 Alpha=255
    let mut rgba = Vec::with_capacity(need);
    for px in bgra[..need].chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    png_writer.write_image_data(&rgba)?;
    Ok(path)
}

/// 生成本地可读时间戳 `HH:MM:SS`。
pub fn local_clock_hms() -> String {
    let (_, hhmm, sec) = current_local_hms();
    let hh = hhmm / 100;
    let mm = hhmm % 100;
    format!("{hh:02}:{mm:02}:{sec:02}")
}

fn current_local_hms() -> (String, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // 与 `bot_sys::clock::local_day_and_minute` 一致，按 UTC+8（东八区）算本地日与时分秒
    let local = secs.saturating_add(8 * 3600);
    let days = (local / 86_400) as i64;
    let sec_of_day = (local % 86_400) as u32;
    let hh = sec_of_day / 3600;
    let mm = (sec_of_day % 3600) / 60;
    let ss = sec_of_day % 60;
    let (y, m, d) = civil_from_days(days);
    (format!("{y:04}{m:02}{d:02}"), hh * 100 + mm, ss)
}

/// Howard Hinnant 算法：自 1970-01-01 起的天数 → (年, 月, 日)。
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(screen: Screen, words: usize, blind: bool, evidence: &str) -> Observation {
        Observation {
            screen,
            words,
            blind,
            evidence: evidence.to_string(),
            ..Observation::default()
        }
    }

    #[test]
    fn diagnose_game_window_closed() {
        let d = diagnose(
            "检测到游戏窗口已关闭，已自动停止挂机",
            Some(&obs(Screen::LeaguePage, 12, false, "联赛")),
            false,
        );
        assert_eq!(d.category, "游戏窗口已关闭");
        assert_eq!(d.severity, DiagnosisSeverity::Danger);
        assert!(d.summary.contains("联赛"));
    }

    #[test]
    fn diagnose_page_timeout_unknown_screen() {
        let d = diagnose(
            "页面超时：同一画面超过 180 秒无变化",
            Some(&obs(Screen::Unknown, 4, false, "系统维护")),
            true,
        );
        assert_eq!(d.category, "页面停留超时");
        assert_eq!(d.severity, DiagnosisSeverity::Warn);
        assert!(d.summary.contains("未识别页面"));
    }

    #[test]
    fn diagnose_black_frame() {
        let d = diagnose(
            "页面超时：画面无变化",
            Some(&obs(Screen::Unknown, 0, true, "")),
            true,
        );
        assert_eq!(d.category, "游戏画面全黑");
        assert_eq!(d.severity, DiagnosisSeverity::Danger);
    }

    #[test]
    fn diagnose_input_dead() {
        let d = diagnose(
            "输入自检连续失活，请关闭 Steam Input",
            Some(&obs(Screen::MainMenu, 8, false, "主页")),
            true,
        );
        assert_eq!(d.category, "手柄输入失活");
        assert!(d.hints.iter().any(|h| h.contains("Steam")));
    }

    #[test]
    fn diagnose_nav_loop() {
        let d = diagnose(
            "公共导航已连续循环三次，停止重复操作",
            Some(&obs(Screen::LeaguePage, 6, false, "下一步")),
            true,
        );
        assert_eq!(d.category, "界面导航陷入循环");
        assert_eq!(d.severity, DiagnosisSeverity::Warn);
    }

    #[test]
    fn save_png_writes_valid_file() {
        let tmp = std::env::temp_dir().join("ebot_abnormal_stop_test");
        let _ = std::fs::remove_dir_all(&tmp);
        // 2x2 BGRA
        let bgra = vec![255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 10, 20, 30, 255];
        let p = save_abnormal_frame_png(&tmp, &bgra, 2, 2).expect("write png");
        assert!(p.exists());
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
