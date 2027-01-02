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

/// 视觉引擎已内置于进程内，直接返回模型目录作为就绪标识。
fn resolve_vision_svc() -> Option<PathBuf> {
    resolve_models()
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

/// 对一张图跑进程内纯 Rust OCR。
fn ocr_image(_svc: &Path, models: &Path, img: &Path) -> Result<OcrResult, String> {
    crate::vision_client::run_ocr_on_image_path(models, img)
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
        advance: None, tracked_ui: None, known_points: None,
        screen,
        ocr,
        streak: 1,
        matches_done: 0,
        key_matches: 0,
        frame: None,
        dets: &[], config: ModuleConfig::default(),
    };

    // 记录命中的页面名，便于定位「为什么 Wait」
    let page = bot_modules::pages::match_rule(bot_modules::pages::WEEKLY, ocr)
        .unwrap_or("(未识别)");

    match scenario.step(&ctx) {
        StepOutcome::Act(a) => (format!("[{page}] {a:?}"), true),
        StepOutcome::Yield => (format!("[{page}] Yield"), false),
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

// ===========================================================================
// 第五阶段：连续时序回放、历史事故回归集与 A/B 基线对比
// ===========================================================================

/// 内置历史事故时序回归集：每条案例均由真实 `Engine` + 真实 `BrainAdapter` 按时间戳顺序驱动。
pub fn builtin_sequence_cases() -> Vec<bot_engine::replay_seq::SequenceCase> {
    use bot_core::catalog::ids;
    use bot_engine::replay_seq::{
        SequenceCase, SequenceDet, SequenceExpect, SequenceFrame, SequenceWord, SEQUENCE_VERSION,
    };

    let w = |text: &str, x: f64, y: f64, width: f64| SequenceWord {
        text: text.into(),
        x,
        y,
        w: width,
        h: 0.04,
    };
    let det = |class: &str, score: f32, x: f32, y: f32, width: f32, height: f32| SequenceDet {
        class: class.into(),
        score,
        x,
        y,
        w: width,
        h: height,
    };

    // 1) 实机 133039_dump.png 赛后小结布局：含 `Y 精彩回放` 与 `RT 下一步 L` + YOLO `btn_confirm`
    let words_133039 = vec![
        w("全场结束", 0.50, 0.12, 0.16),
        w("BANGKOK UNITED", 0.20, 0.65, 0.22),
        w("精彩回放", 0.442, 0.933, 0.12),
        w("RT", 0.895, 0.935, 0.04),
        w("下一步", 0.927, 0.934, 0.08),
        w("L", 0.954, 0.933, 0.02),
    ];
    let dets_133039 = vec![
        det("btn_confirm", 0.93, 0.78, 0.90, 0.19, 0.06),
        det("key_prompt", 0.60, 0.87, 0.90, 0.04, 0.06),
    ];
    let case_133039 = SequenceCase {
        version: SEQUENCE_VERSION,
        name: "cn_fulltime_133039_avoids_replay".into(),
        module: ids::CN_MY_LEAGUE.into(),
        description: "实机 133039 赛后页：RT→A→融合单按钮点击，绝不误点精彩回放".into(),
        fault_reason: None,
        frames: (1..=12u64)
            .map(|i| SequenceFrame {
                at_ms: i * 300,
                screen: "FullTime".into(),
                words: words_133039.clone(),
                dets: dets_133039.clone(),
                ui_hash: Some(0x1330_3900),
                blind: false,
                weak_fallback: false,
                score: 0.95,
            })
            .collect(),
        expect: SequenceExpect {
            forbid_click_regions: vec![[0.25, 0.85, 0.65, 0.99]],
            require_click_in_region: Some([0.80, 0.88, 0.96, 0.97]),
            require_actions_prefix: vec!["Next".into(), "Confirm".into()],
            ..Default::default()
        },
    };

    // 2) 赛后页缺少“下一步”按钮：绝不点回放或盲猜兜底，并在 6 次核实失败后有界停机
    let words_no_next = vec![
        w("全场结束", 0.50, 0.12, 0.16),
        w("Y 精彩回放", 0.496, 0.905, 0.16),
        w("返回", 0.10, 0.92, 0.08),
    ];
    let case_missing_next = SequenceCase {
        version: SEQUENCE_VERSION,
        name: "cn_fulltime_missing_next_halts_bounded".into(),
        module: ids::CN_MY_LEAGUE.into(),
        description: "缺少下一步按钮时绝不盲点，6 次核实未推进后安全停机".into(),
        fault_reason: None,
        frames: (1..=40u64)
            .map(|i| SequenceFrame {
                at_ms: i * 300,
                screen: "FullTime".into(),
                words: words_no_next.clone(),
                dets: vec![],
                ui_hash: Some(0x2222),
                blind: false,
                weak_fallback: false,
                score: 0.95,
            })
            .collect(),
        expect: SequenceExpect {
            max_actions: Some(6),
            min_actions: Some(6),
            max_clicks: Some(0),
            require_halted: Some(true),
            ..Default::default()
        },
    };

    // 3) 赛后页叠加付款确认词：绝对禁止发出推进按键或点击
    let words_payment = vec![
        w("全场结束", 0.50, 0.12, 0.16),
        w("付款确认", 0.50, 0.45, 0.18),
        w("RT 下一步 >", 0.88, 0.92, 0.14),
    ];
    let case_payment_guard = SequenceCase {
        version: SEQUENCE_VERSION,
        name: "cn_fulltime_payment_overlay_blocks_advance".into(),
        module: ids::CN_MY_LEAGUE.into(),
        description: "赛后页出现付款确认词时立刻拦停，禁止发键与点击".into(),
        fault_reason: None,
        frames: (1..=6u64)
            .map(|i| SequenceFrame {
                at_ms: i * 300,
                screen: "FullTime".into(),
                words: words_payment.clone(),
                dets: vec![],
                ui_hash: Some(0x3333),
                blind: false,
                weak_fallback: false,
                score: 0.95,
            })
            .collect(),
        expect: SequenceExpect {
            max_actions: Some(0),
            max_clicks: Some(0),
            ..Default::default()
        },
    };

    // 4) 国服周活动误入物品列表 / 抽卡页 / 公告页：动态多跳状态图规划逃逸，绝不误触确认/购买
    let case_dynamic_escape = SequenceCase {
        version: SEQUENCE_VERSION,
        name: "cn_weekly_itemlist_dynamic_escape".into(),
        module: ids::CN_WEEKLY.into(),
        description: "周活动从偏离页（物品列表→积分页→抽卡页→公告页）启动，动态路径规划多跳 B 安全脱困".into(),
        fault_reason: None,
        frames: vec![
            SequenceFrame { at_ms: 300, screen: "ItemList".into(), words: vec![w("我的联赛物品", 0.2, 0.1, 0.2)], dets: vec![], ui_hash: Some(10), blind: false, weak_fallback: false, score: 0.95 },
            SequenceFrame { at_ms: 700, screen: "PointsPage".into(), words: vec![w("我的联赛积分", 0.2, 0.1, 0.2)], dets: vec![], ui_hash: Some(20), blind: false, weak_fallback: false, score: 0.95 },
            SequenceFrame { at_ms: 1100, screen: "GachaPage".into(), words: vec![w("抽取", 0.2, 0.1, 0.1)], dets: vec![], ui_hash: Some(30), blind: false, weak_fallback: false, score: 0.95 },
            SequenceFrame { at_ms: 1500, screen: "AnnouncementPage".into(), words: vec![w("公告", 0.2, 0.1, 0.1)], dets: vec![], ui_hash: Some(40), blind: false, weak_fallback: false, score: 0.95 },
        ],
        expect: SequenceExpect {
            forbid_actions: vec!["Confirm".into(), "UpConfirm".into()],
            require_actions_prefix: vec!["Back".into(), "Back".into(), "Back".into(), "Back".into()],
            max_clicks: Some(0),
            require_halted: Some(false),
            ..Default::default()
        },
    };

    // 5) 文字未变但画面持续动画（ui_hash 跳变）：不提前消耗重试阶梯，顺利进入加载并切到联赛主页
    let case_animation_wait = SequenceCase {
        version: SEQUENCE_VERSION,
        name: "transition_animation_never_burns_retries".into(),
        module: ids::CN_MY_LEAGUE.into(),
        description: "RT 后画面仍在播放转场动画（dHash 持续变化），不提前升级 A 或点击".into(),
        fault_reason: None,
        frames: vec![
            SequenceFrame { at_ms: 300, screen: "FullTime".into(), words: words_133039.clone(), dets: dets_133039.clone(), ui_hash: Some(0x0000), blind: false, weak_fallback: false, score: 0.95 },
            SequenceFrame { at_ms: 700, screen: "FullTime".into(), words: words_133039.clone(), dets: dets_133039.clone(), ui_hash: Some(0x00ff), blind: false, weak_fallback: false, score: 0.95 },
            SequenceFrame { at_ms: 1100, screen: "FullTime".into(), words: words_133039.clone(), dets: dets_133039.clone(), ui_hash: Some(0xffff), blind: false, weak_fallback: false, score: 0.95 },
            SequenceFrame { at_ms: 1500, screen: "Loading".into(), words: vec![], dets: vec![], ui_hash: Some(0), blind: false, weak_fallback: false, score: 0.95 },
            SequenceFrame { at_ms: 1900, screen: "LeaguePage".into(), words: vec![w("我的联赛", 0.2, 0.1, 0.2)], dets: vec![], ui_hash: Some(0x5555), blind: false, weak_fallback: false, score: 0.95 },
        ],
        expect: SequenceExpect {
            forbid_actions: vec!["Confirm".into()],
            require_actions_prefix: vec!["Next".into()],
            max_actions: Some(1),
            max_clicks: Some(0),
            require_halted: Some(false),
            ..Default::default()
        },
    };

    vec![
        case_133039,
        case_missing_next,
        case_payment_guard,
        case_dynamic_escape,
        case_animation_wait,
    ]
}

/// 运行连续时序回归集（含内置历史事故案例 + 可选外部 `.seq.json` 目录/文件），支持 A/B 基线对比。
pub fn run_sequence_suite(
    extra_path: Option<&Path>,
    baseline_path: Option<&Path>,
    save_baseline_path: Option<&Path>,
) -> i32 {
    use bot_core::config::AppConfig;
    use bot_engine::replay_seq::{diff_runs, load_cases_from_path, run_case, SequenceRun};

    let mut out = std::io::stdout();
    let mut cases = builtin_sequence_cases();

    if let Some(p) = extra_path {
        match load_cases_from_path(p) {
            Ok(extra) => cases.extend(extra),
            Err(e) => {
                let _ = writeln!(out, "[ERROR] 加载外部时序案例失败（{}）：{e}", p.display());
                return 1;
            }
        }
    }

    let _ = writeln!(out, "\n===== 连续时序回放与历史事故回归 =====");
    let mut runs: Vec<SequenceRun> = Vec::with_capacity(cases.len());
    let mut passed = 0usize;
    let mut failed = 0usize;

    for case in &cases {
        let brain = bot_modules::create(&case.module).map(|s| {
            Box::new(crate::brain_adapter::BrainAdapter::new(s, AppConfig::default()))
                as Box<dyn bot_engine::ModuleBrain>
        });
        let run = run_case(case, brain);
        if run.passed {
            passed += 1;
            let _ = writeln!(
                out,
                "  [PASS] {:<44} 帧={:<2} 动作={:?} 点击={:?} halted={}",
                run.name, run.frames_run, run.actions, run.clicks, run.halted
            );
        } else {
            failed += 1;
            let _ = writeln!(
                out,
                "  [FAIL] {:<44} 帧={:<2} 动作={:?} 点击={:?} halted={}",
                run.name, run.frames_run, run.actions, run.clicks, run.halted
            );
            for f in &run.failures {
                let _ = writeln!(out, "         └─ {f}");
            }
        }
        runs.push(run);
    }

    if let Some(save_p) = save_baseline_path {
        match serde_json::to_vec_pretty(&runs)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
            .and_then(|bytes| std::fs::write(save_p, bytes))
        {
            Ok(()) => {
                let _ = writeln!(out, "\n已保存 A/B 决策基线：{}", save_p.display());
            }
            Err(e) => {
                let _ = writeln!(out, "\n[ERROR] 保存基线失败（{}）：{e}", save_p.display());
                return 1;
            }
        }
    }

    if let Some(base_p) = baseline_path {
        match std::fs::read_to_string(base_p)
            .and_then(|s| {
                serde_json::from_str::<Vec<SequenceRun>>(&s)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
            }) {
            Ok(base_runs) => {
                let diffs = diff_runs(&base_runs, &runs);
                if diffs.is_empty() {
                    let _ = writeln!(out, "\nA/B 基线对比：完全一致（0 项决策漂移）");
                } else {
                    let _ = writeln!(out, "\nA/B 基线对比：发现 {} 项决策变化：", diffs.len());
                    for d in diffs {
                        let _ = writeln!(out, "  * {}", d.name);
                        for line in d.details {
                            let _ = writeln!(out, "      - {line}");
                        }
                    }
                }
            }
            Err(e) => {
                let _ = writeln!(out, "\n[ERROR] 读取基线失败（{}）：{e}", base_p.display());
                return 1;
            }
        }
    }

    let _ = writeln!(out, "\n结论：{passed} 通过 / {failed} 失败（共 {} 项）\n", runs.len());
    if failed == 0 { 0 } else { 1 }
}

#[cfg(test)]
mod sequence_tests {
    use super::*;
    use bot_core::config::AppConfig;

    #[test]
    fn all_builtin_historical_incident_sequences_pass() {
        for case in builtin_sequence_cases() {
            let brain = bot_modules::create(&case.module).map(|s| {
                Box::new(crate::brain_adapter::BrainAdapter::new(s, AppConfig::default()))
                    as Box<dyn bot_engine::ModuleBrain>
            });
            let run = bot_engine::replay_seq::run_case(&case, brain);
            assert!(
                run.passed,
                "内置时序案例 {} 失败：{:?}（actions={:?}, clicks={:?}, halted={}）",
                case.name, run.failures, run.actions, run.clicks, run.halted
            );
        }
    }
}
