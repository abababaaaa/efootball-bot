//! `--replay` 真实截图回放：用仓库里 153 张**真实游戏截图**的 OCR 结果
//! 驱动状态机，验证「感知 → 决策」整条链路。
//!
//! ## 为什么这个比 `--selftest` 更有说服力
//!
//! `--selftest` 用的是**手写脚本帧**——我告诉引擎「这一帧是难度页」，
//! 它当然能正确处理。那验证的是逻辑，不是感知。
//!
//! 回放用的是**真实截图跑出来的真实 OCR 文本**：我不能控制 OCR 说什么，
//! 只能看状态机在真实输入下会做什么决策。这才是「能不能用」的证据。
//!
//! ## 流程
//!
//! ```text
//!   遍历 TestData 下每个目录
//!     ↓ 每张图
//!   vision-svc --ocr-test  →  真实 OCR 词表
//!     ↓
//!   构造 OcrResult  →  喂给状态机
//!     ↓
//!   记录：页面识别结果 + 状态机决策
//!     ↓
//!   汇总：识别率、决策分布、异常
//! ```
//!
//! ## 判定标准
//!
//! 一张图「通过」= 状态机能说出**这一帧该做什么**（不是 `Wait`、不是报错）。
//! 如果大量截图都得到 `Wait`，说明识别或状态机有问题。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use bot_vision::{OcrResult, OcrWord};

/// 从 vision-svc 的 stdout 解析词表。
fn parse_ocr_output(text: &str) -> OcrResult {
    let mut words = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with('[') {
            continue;
        }
        let Some(close) = line.find(']') else { continue };
        let head = &line[1..close];
        let rest = line[close + 1..].trim();

        let mut parts = head.split_whitespace();
        let (Some(pos), Some(size)) = (parts.next(), parts.next()) else {
            continue;
        };

        let mut xy = pos.split(',');
        let (Some(xs), Some(ys)) = (xy.next(), xy.next()) else {
            continue;
        };
        let (Ok(x), Ok(y)) = (xs.parse::<f64>(), ys.parse::<f64>()) else {
            continue;
        };

        let mut wh = size.split('x');
        let (Some(ws), Some(hs)) = (wh.next(), wh.next()) else {
            continue;
        };
        let (Ok(w), Ok(h)) = (ws.parse::<f64>(), hs.parse::<f64>()) else {
            continue;
        };

        let mut rp = rest.split_whitespace();
        let _conf = rp.next();
        let text: String = rp.collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }

        words.push(OcrWord::new(text, x, y, w, h));
    }

    OcrResult {
        words,
        width: 1280,
        height: 720,
    }
}

/// 单张图的回放结果。
pub struct ReplayItem {
    pub path: String,
    pub word_count: usize,
    /// 状态机对该帧的决策标签。
    pub decision: String,
    /// 是否「有实质决策」（不是 Wait）。
    pub acted: bool,
}

/// 汇总。
pub struct ReplayReport {
    pub total: usize,
    pub crashed: usize,
    pub empty_ocr: usize,
    pub acted: usize,
    pub waited: usize,
    /// 按目录分组的通过率。
    pub by_dir: Vec<(String, usize, usize)>,
    /// 所有「有实质决策」的样例。
    pub samples: Vec<ReplayItem>,
    /// 所有「纯等待」的条目（用于定位识别缺口）。
    pub waits: Vec<ReplayItem>,
    /// 按动作类型分组计数：(动作名, 次数)。
    ///
    /// 为什么需要：只看「有动作」不够——
    /// `StartMatch` 发在主页是对的，发在设置页就是错的。
    /// 分组后能看出是否有某类动作异常泛滥。
    pub by_action: Vec<(String, usize)>,
    pub failures: Vec<String>,
}

impl ReplayReport {
    pub fn action_rate(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        self.acted as f64 * 100.0 / self.total as f64
    }
}

/// 找 vision-svc。
fn resolve_vision_svc() -> Option<PathBuf> {
    // 先试内嵌资源（单 exe 发行时唯一的来源）
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            if let Ok(bin) = crate::embedded::ensure_vision_binaries(d) {
                let p = bin.join("vision-svc.exe");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("vision").join("vision-svc.exe"));
            cands.push(d.join("vision-svc.exe"));
            if let Some(up) = d.parent() {
                cands.push(up.join("vision").join("vision-svc.exe"));
                cands.push(up.join("publish").join("vision-svc.exe"));
            }
        }
    }
    cands.into_iter().find(|p| p.exists())
}

/// 找模型目录。
///
/// 支持环境变量 `PITCH_MODELS_DIR` 强制指定：换模型做 A/B 对比时，
/// 不能靠改代码或替换仓库里的模型文件，否则两次跑的不是同一份二进制。
fn resolve_models() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("PITCH_MODELS_DIR") {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    // 先试内嵌解压目录
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            if let Ok(m) = crate::embedded::ensure_models(d) {
                return Some(m);
            }
        }
    }

    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("vision").join("models"));
            cands.push(d.join("models"));
        }
    }
    cands.into_iter().find(|p| p.is_dir())
}

/// 找 TestData 目录。
fn resolve_testdata() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            // 从 target 目录往上找仓库
            let mut cur = Some(d.to_path_buf());
            for _ in 0..8 {
                let Some(c) = cur else { break };
                cands.push(c.join("tests").join("EfootballBot.Tests").join("TestData"));
                cur = c.parent().map(|p| p.to_path_buf());
            }
        }
    }
    cands.into_iter().find(|p| p.is_dir())
}

/// 对一张图跑 OCR。
fn ocr_image(svc: &Path, models: &Path, img: &Path) -> Result<OcrResult, String> {
    let out = Command::new(svc)
        .args([
            "--models",
            &models.to_string_lossy(),
            "--ocr-test",
            &img.to_string_lossy(),
            "--console",
        ])
        .output()
        .map_err(|e| format!("启动 vision-svc 失败：{e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();

    if stderr.contains("panicked") {
        return Err("vision-svc 崩溃".into());
    }

    Ok(parse_ocr_output(&stdout))
}

/// 用状态机处理一帧 OCR，返回决策标签。
fn decide_for(module_id: &str, ocr: &OcrResult) -> (String, bool) {
    use bot_modules::{ModuleConfig, ModuleContext, StepOutcome};

    let Some(mut scenario) = bot_modules::create(module_id) else {
        return ("无状态机".into(), false);
    };

    // 用模块自己的规则表推断 Screen
    let screen = infer_screen(module_id, ocr);

    let ctx = ModuleContext {
        screen,
        ocr,
        streak: 1,
        matches_done: 0,
        key_matches: 0,
        frame: None,
        config: ModuleConfig::default(),
    };

    // 记录命中的页面名，便于定位「为什么 Wait」
    let page = bot_modules::pages::match_rule(bot_modules::pages::WEEKLY, ocr)
        .unwrap_or("(未识别)");

    match scenario.step(&ctx) {
        StepOutcome::Act(a) => (format!("[{page}] {a:?}"), true),
        StepOutcome::Wait => (format!("[{page}] Wait"), false),
        StepOutcome::Done(_r) => (format!("[{page}] Done"), true),
        StepOutcome::Error(_e) => (format!("[{page}] Error"), false),
    }
}

/// 从 OCR 推断界面。
///
/// 用**模块自己的规则表**判断——这才是产品里真实走的路径。
/// 之前用三个硬编码词表，导致国服页面（「挑战清单」「球队阵容」）
/// 全部识别不出，被当 MatchMenu 再落到 fallback。
fn infer_screen(module_id: &str, ocr: &OcrResult) -> bot_engine::decide::Screen {
    use bot_engine::decide::Screen;
    use bot_modules::pages;

    // 先判最特殊的：结算 / 比赛内（这几类跨模块通用）
    const RESULT: [&str; 4] = ["评价", "结算", "比赛结束", "全场"];
    // 比赛内的判据要更宽：HUD 上有比分/时间，暂停菜单里有「跳过比赛」。
    // 实测（第 27 轮）：cn_skip_banner / cn_pause_menu 只有「跳过比赛」，
    // 原来这里认不出，就落到 MatchMenu，永远走不到 InMatch 分支。
    const MATCH: [&str; 8] = [
        "上半场",
        "下半场",
        "补时",
        "跳过比赛",
        "跳過比賽",
        "对局获胜",
        "控球率",
        "球队数据",
    ];

    let has = |set: &[&str]| set.iter().any(|k| ocr.contains(k));

    if has(&RESULT) {
        return Screen::FullTime;
    }
    if has(&MATCH) {
        return Screen::InMatch;
    }

    // 按模块选规则表
    let rules = if module_id.starts_with("cn") {
        match module_id {
            "cnweekly" => pages::CN_WEEKLY,
            "cnmyleague" => pages::CN_MY_LEAGUE,
            _ => pages::COMMON,
        }
    } else {
        match module_id {
            "intlweekly" => pages::WEEKLY,
            "intlladder" => pages::LADDER,
            "intlstudbuy" | "intlstudtrain" => pages::STUD,
            "intlswaptest" => pages::MY_LEAGUE,
            _ => pages::MY_LEAGUE,
        }
    };

    if pages::match_rule(rules, ocr).is_some() {
        return Screen::MainMenu;
    }

    // 规则表没命中：按 OCR 内容给个兜底分类
    if has(&["确认", "取消", "继续", "下一步"]) {
        Screen::HasConfirm
    } else if !ocr.is_empty() {
        Screen::MainMenu
    } else {
        Screen::Unknown
    }
}

/// 跑一次完整回放。
pub fn run(module_ids: &[&str]) -> ReplayReport {
    let mut report = ReplayReport {
        total: 0,
        crashed: 0,
        empty_ocr: 0,
        acted: 0,
        waited: 0,
        by_dir: Vec::new(),
        samples: Vec::new(),
        waits: Vec::new(),
        by_action: Vec::new(),
        failures: Vec::new(),
    };

    let Some(svc) = resolve_vision_svc() else {
        report.failures.push("找不到 vision-svc.exe".into());
        return report;
    };
    let Some(models) = resolve_models() else {
        report.failures.push("找不到 models 目录".into());
        return report;
    };
    let Some(testdata) = resolve_testdata() else {
        report.failures.push("找不到 TestData 目录".into());
        return report;
    };

    let mut dirs: Vec<(String, Vec<PathBuf>)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&testdata) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let mut imgs: Vec<PathBuf> = Vec::new();
            collect_images(&p, &mut imgs);
            if !imgs.is_empty() {
                let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                dirs.push((name, imgs));
            }
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    // 每个目录用最能代表它的模块
    let module_for = |dir: &str| -> &str {
        match dir {
            "weekly" => "intlweekly",
            "cnweekly" => "cnweekly",
            "cnmatch" => "cnmyleague",
            "stud" => "intlstudbuy",
            "swap" => "intlswaptest",
            _ => module_ids.first().copied().unwrap_or("intl"),
        }
    };

    for (dir, imgs) in &dirs {
        let module = module_for(dir);
        let mut dir_total = 0usize;
        let mut dir_acted = 0usize;

        for img in imgs {
            report.total += 1;
            dir_total += 1;

            let name = format!(
                "{}/{}",
                dir,
                img.file_name().unwrap_or_default().to_string_lossy()
            );

            match ocr_image(&svc, &models, img) {
                Ok(ocr) => {
                    if ocr.is_empty() {
                        report.empty_ocr += 1;
                        report.failures.push(format!("空 OCR：{name}"));
                        continue;
                    }

                    let (decision, acted) = decide_for(module, &ocr);
                    if acted {
                        // 剥掉 "[页面名] " 前缀，取纯动作名做分组
                        let action_name = decision
                            .rsplit_once("] ")
                            .map(|(_, a)| a)
                            .unwrap_or(&decision)
                            .to_string();
                        match report
                            .by_action
                            .iter_mut()
                            .find(|(n, _)| *n == action_name)
                        {
                            Some((_, c)) => *c += 1,
                            None => report.by_action.push((action_name, 1)),
                        }
                        report.acted += 1;
                        dir_acted += 1;
                        if report.samples.len() < 30 {
                            report.samples.push(ReplayItem {
                                path: name,
                                word_count: ocr.words.len(),
                                decision,
                                acted,
                            });
                        }
                    } else {
                        report.waited += 1;
                        report.waits.push(ReplayItem {
                            path: name,
                            word_count: ocr.words.len(),
                            decision,
                            acted: false,
                        });
                    }
                }
                Err(e) => {
                    report.crashed += 1;
                    report.failures.push(format!("{name}：{e}"));
                }
            }
        }

        report.by_dir.push((dir.clone(), dir_total, dir_acted));
    }

    report
}

fn collect_images(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_images(&p, out);
        } else if matches!(
            p.extension().and_then(|s| s.to_str()),
            Some("png") | Some("jpg") | Some("jpeg")
        ) {
            out.push(p);
        }
    }
}

/// 打印报告。
pub fn print_report(r: &ReplayReport) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "\n===== 真实截图回放 =====");
    let _ = writeln!(
        out,
        "总计 {} 张：崩溃 {}，空 OCR {}，有实质决策 {}，纯等待 {}",
        r.total, r.crashed, r.empty_ocr, r.acted, r.waited
    );
    let _ = writeln!(out, "决策率 {:.1}%", r.action_rate());

    if !r.by_dir.is_empty() {
        let _ = writeln!(out, "\n按目录：");
        for (dir, total, acted) in &r.by_dir {
            let rate = if *total == 0 {
                0.0
            } else {
                *acted as f64 * 100.0 / *total as f64
            };
            let _ = writeln!(out, "  {dir:<10} {acted}/{total}  ({rate:.0}%)");
        }
    }

    if !r.samples.is_empty() {
        let _ = writeln!(out, "\n决策样例：");
        for s in r.samples.iter().take(15) {
            let _ = writeln!(
                out,
                "  {:<44} {:>3} 词 → {}",
                s.path, s.word_count, s.decision
            );
        }
    }

    if !r.by_action.is_empty() {
        let mut sorted = r.by_action.clone();
        sorted.sort_by(|a, b| b.1.cmp(&a.1));
        let _ = writeln!(out, "\n动作类型分布：");
        for (name, count) in &sorted {
            let pct = *count as f64 * 100.0 / r.acted.max(1) as f64;
            let _ = writeln!(out, "  {name:<16} {count:>4}  ({pct:.0}%)");
        }
    }

    if !r.waits.is_empty() {
        let _ = writeln!(out, "\n纯等待的图（识别缺口）：");
        for w in r.waits.iter() {
            let _ = writeln!(out, "  {:<44} {:>3} 词  {}", w.path, w.word_count, w.decision);
        }
    }

    if !r.failures.is_empty() {
        let _ = writeln!(out, "\n异常（前 10 条）：");
        for f in r.failures.iter().take(10) {
            let _ = writeln!(out, "  {f}");
        }
    }

    let _ = writeln!(out);
}
