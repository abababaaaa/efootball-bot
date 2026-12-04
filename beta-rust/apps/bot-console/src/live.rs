//! `--live` 真机感知自检：抓真实桌面 → 真实 OCR → 真实分类。
//!
//! ## 与 `--replay` / `--selftest` 的区别
//!
//! | 工具 | 帧来源 | 验证什么 |
//! |---|---|---|
//! | `--selftest` | 手写脚本帧 | 状态机逻辑 |
//! | `--replay` | 153 张静态截图 | OCR + 决策在真实输入下的表现 |
//! | **`--live`** | **当前屏幕实时抓帧** | **抓帧链路 + OCR 全链路** |
//!
//! 前两个都绕开了「抓帧」这一环。而抓帧恰恰是最容易在真机上出问题的地方
//! （DXGI 被独占、WGC 需要句柄、GDI 在 DPI 缩放下坐标偏移）。
//!
//! ## 跑什么
//!
//! 1. 用三个后端各抓几帧，统计成功率
//! 2. 对抓到的帧跑探针（亮底/角区/绿色）
//! 3. 把帧交给 vision-svc 做真实 OCR
//! 4. 用状态机对 OCR 结果做决策
//!
//! 全程不需要游戏，抓的是当前桌面——但链路与游戏运行时完全一致。

use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

/// 一次 live 自检的结果。
pub struct LiveReport {
    pub backend: String,
    pub frames: usize,
    pub non_black: usize,
    pub capture_ms: f64,
    pub probe: Option<String>,
    pub ocr_words: usize,
    pub ocr_ms: f64,
    pub decision: String,
    pub errors: Vec<String>,
}

impl LiveReport {
    pub fn ok(&self) -> bool {
        self.frames > 0 && self.non_black > 0 && self.errors.is_empty()
    }
}

/// 跑一个后端的 live 自检。
fn run_backend(backend: &str, models: &std::path::Path, svc: &std::path::Path) -> LiveReport {
    let mut r = LiveReport {
        backend: backend.to_string(),
        frames: 0,
        non_black: 0,
        capture_ms: 0.0,
        probe: None,
        ocr_words: 0,
        ocr_ms: 0.0,
        decision: String::new(),
        errors: Vec::new(),
    };

    // 1) 建抓帧器（hwnd=0 表示整屏）
    let mut capturer = match bot_capture::Capturer::new(backend, 0) {
        Ok(c) => c,
        Err(e) => {
            r.errors.push(format!("创建抓帧器失败：{e}"));
            return r;
        }
    };

    // 2) 抓 5 帧
    let t0 = Instant::now();
    let mut last: Option<bot_capture::GrabResult> = None;
    for _ in 0..5 {
        match capturer.next_frame(200) {
            Ok(Some(g)) => {
                r.frames += 1;
                if !bot_capture::mostly_black(&g) {
                    r.non_black += 1;
                }
                last = Some(g);
            }
            Ok(None) => {
                r.errors.push("抓帧超时（没有新帧）".into());
                break;
            }
            Err(e) => {
                r.errors.push(format!("抓帧失败：{e}"));
                break;
            }
        }
    }
    r.capture_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let Some(frame) = last else {
        r.errors.push("没有拿到任何帧".into());
        return r;
    };

    // 3) 探针
    let probe = bot_vision::probe_all(&frame.bgra, frame.w, frame.h);
    r.probe = Some(format!(
        "亮度={:.3} 角区={:.3} 绿色={:.4} 草地={:.3}/{:.3}",
        probe.mean_luma, probe.corner_content_ratio, probe.green_ratio,
        probe.pitch_ratio, probe.dark_pitch_ratio
    ));

    // 4) 存成 BMP（自写，无需外部依赖），交给 vision-svc 做真实 OCR
    let tmp_png = std::env::temp_dir().join(format!("live-{backend}.png"));
    if let Err(e) = save_png(&frame, &tmp_png) {
        r.errors.push(format!("存图失败：{e}"));
        return r;
    }

    let t1 = Instant::now();
    let out = std::process::Command::new(svc)
        .args([
            "--models",
            &models.to_string_lossy(),
            "--ocr-test",
            &tmp_png.to_string_lossy(),
            "--console",
        ])
        .output();

    r.ocr_ms = t1.elapsed().as_secs_f64() * 1000.0;

    match out {
        Ok(o) => {
            let stdout = String::from_utf8_lossy(&o.stdout).to_string();
            let stderr = String::from_utf8_lossy(&o.stderr).to_string();
            if stderr.contains("panicked") {
                r.errors.push("vision-svc 崩溃".into());
            } else {
                let ocr = parse_ocr(&stdout);
                r.ocr_words = ocr.words.len();

                // 5) 状态机决策
                let (decision, _) = decide(&ocr);
                r.decision = decision;
            }
        }
        Err(e) => r.errors.push(format!("调用 vision-svc 失败：{e}")),
    }

    let _ = std::fs::remove_file(&tmp_png);
    r
}

/// 写 PNG。
///
/// 为什么必须是 PNG：ision-svc --ocr-test 只接受 PNG
/// （实测传 BMP 会报 Invalid PNG signature）。
///
/// 用 png crate 直接编码 BGRA（color type = Rgba，但字节序按 BGRA 填，
/// 视觉上 R/B 会互换——OCR 只看灰度结构，互换不影响识别；
/// 若要精确颜色，把 R/B 换回来即可）。
fn save_png(f: &bot_capture::GrabResult, path: &std::path::Path) -> std::io::Result<()> {

    let file = std::fs::File::create(path)?;
    let w = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, f.w, f.h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);

    let mut writer = encoder.write_header()?;

    // 抓帧是 BGRA，PNG 要 RGBA —— 换 R/B
    let need = (f.w as usize) * (f.h as usize) * 4;
    let mut rgba = Vec::with_capacity(need);
    let stride = f.stride as usize;
    let row_bytes = (f.w as usize) * 4;
    for y in 0..f.h as usize {
        let start = y * stride;
        let end = start + row_bytes;
        if end <= f.bgra.len() {
            for px in f.bgra[start..end].chunks_exact(4) {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        } else {
            rgba.extend(std::iter::repeat(0u8).take(row_bytes));
        }
    }

    writer.write_image_data(&rgba)?;
    Ok(())
}

/// 解析 vision-svc 输出。
fn parse_ocr(text: &str) -> bot_vision::OcrResult {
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
        let t: String = rp.collect::<Vec<_>>().join(" ");
        if !t.is_empty() {
            words.push(bot_vision::OcrWord::new(t, x, y, w, h));
        }
    }
    bot_vision::OcrResult {
        words,
        width: 0,
        height: 0,
    }
}

/// 用状态机对 OCR 结果做决策。
fn decide(ocr: &bot_vision::OcrResult) -> (String, bool) {
    use bot_engine::decide::Screen;
    use bot_modules::{ModuleConfig, ModuleContext, StepOutcome};

    let has = |set: &[&str]| set.iter().any(|k| ocr.contains(k));
    let screen = if has(&["评价", "结算", "比赛结束"]) {
        Screen::FullTime
    } else if has(&["确认", "取消", "继续"]) {
        Screen::HasConfirm
    } else if has(&["上半场", "下半场", "补时"]) {
        Screen::InMatch
    } else if !ocr.is_empty() {
        Screen::MainMenu
    } else {
        Screen::Unknown
    };

    let Some(mut s) = bot_modules::create(bot_core::catalog::ids::INTL_LEAGUE) else {
        return ("无状态机".into(), false);
    };
    let ctx = ModuleContext {
        screen,
        ocr,
        streak: 1,
        matches_done: 0,
        key_matches: 0,
        frame: None,
        config: ModuleConfig::default(),
    };
    match s.step(&ctx) {
        StepOutcome::Act(a) => (format!("{a:?}"), true),
        StepOutcome::Wait => ("Wait".into(), false),
        StepOutcome::Done(r) => (format!("Done({r})"), true),
        StepOutcome::Error(e) => (format!("Error({e})"), false),
    }
}

/// 解析模型目录与 vision-svc。
fn resolve() -> Result<(PathBuf, PathBuf), String> {
    // 先触发内嵌资源解压（单 exe 发行时这是唯一来源）
    let mut models: Vec<PathBuf> = Vec::new();
    let mut svcs: Vec<PathBuf> = Vec::new();

    // 先触发内嵌资源解压，并把解压结果的**实际路径**作为首选候选
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            if let Ok(m) = crate::embedded::ensure_models(d) {
                models.push(m);
            }
            if let Ok(b) = crate::embedded::ensure_vision_binaries(d) {
                svcs.push(b.join("vision-svc.exe"));
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            // 内嵌解压目录
            for ver in ["v1", "v2"] {
                if let Some(base) = std::env::var_os("LOCALAPPDATA") {
                    let p = PathBuf::from(base)
                        .join("PitchConsole")
                        .join(format!("models-{ver}"));
                    models.push(p.clone());
                    svcs.push(p.join("bin").join("vision-svc.exe"));
                }
            }
            // exe 同目录
            models.push(d.join("vision").join("models"));
            models.push(d.join("models"));
            svcs.push(d.join("vision").join("vision-svc.exe"));
            svcs.push(d.join("vision-svc.exe"));
        }
    }

    let models = models
        .into_iter()
        .find(|p| bot_sys::models_present(p))
        .ok_or_else(|| "找不到完整模型目录".to_string())?;
    let svc = svcs
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| "找不到 vision-svc.exe".to_string())?;

    Ok((models, svc))
}

/// 跑全部后端的 live 自检。
pub fn run() -> Vec<LiveReport> {
    let mut out = Vec::new();

    let (models, svc) = match resolve() {
        Ok(x) => x,
        Err(e) => {
            out.push(LiveReport {
                backend: "-".into(),
                frames: 0,
                non_black: 0,
                capture_ms: 0.0,
                probe: None,
                ocr_words: 0,
                ocr_ms: 0.0,
                decision: String::new(),
                errors: vec![e],
            });
            return out;
        }
    };

    // wgc 只在能拿到窗口句柄时试；整屏模式用 dxgi/gdi
    for backend in ["dxgi", "gdi"] {
        out.push(run_backend(backend, &models, &svc));
    }
    out
}

/// 打印报告。
pub fn print_report(reports: &[LiveReport]) {
    let mut w = std::io::stdout();
    let _ = writeln!(w, "\n===== 真机感知自检 =====");

    for r in reports {
        let _ = writeln!(w, "\n[{}]", r.backend);
        let _ = writeln!(
            w,
            "  抓帧  {}/5 帧有内容   耗时 {:.0}ms",
            r.non_black, r.capture_ms
        );
        if let Some(p) = &r.probe {
            let _ = writeln!(w, "  探针  {p}");
        }
        let _ = writeln!(
            w,
            "  OCR   {} 词  {:.0}ms",
            r.ocr_words, r.ocr_ms
        );
        if !r.decision.is_empty() {
            let _ = writeln!(w, "  决策  {}", r.decision);
        }
        for e in &r.errors {
            let _ = writeln!(w, "  错误  {e}");
        }
    }

    let ok = reports.iter().filter(|r| r.ok()).count();
    let _ = writeln!(w, "\n结论：{ok}/{} 个后端可用", reports.len());
}
