//! `--perf` 端到端性能基准：把「抓帧 + 常驻 OCR + 决策」拆开逐段计时。
//!
//! ## 为什么要这个
//!
//! 之前 `--live` 报的 `OCR 1696ms` 是**假数字**：它每次都 `Command::new(vision-svc)`
//! 起一个新进程，那 1.6 秒里大半是进程启动 + ONNX 模型加载（实测冷启动 537ms），
//! 不是推理耗时。正式版日志里的 `OCR 61ms` 是常驻进程内的推理时间，
//! 拿 1696 和 61 比是拿「冷启动」比「热推理」，毫无意义。
//!
//! 这个基准走**真实运行路径**：`VisionClient` 常驻管道 → 连续 `ocr()` N 次，
//! 把第一发（含预热）与后续分开统计，才是能和正式版对表的数字。
//!
//! ## 测什么
//!
//! 1. `抓帧` —— `bot_capture::Capturer::next_frame()` 的耗时（正式版日志里恒为 0，
//!    因为它在独立线程里抓，主循环只读最新帧）
//! 2. `OCR 冷启动` —— 起进程 + 连管道 + 加载模型
//! 3. `OCR 首帧` —— 第一次推理（ONNX 会分配 arena，比后面慢）
//! 4. `OCR 稳态` —— 后续 N 次推理的中位数 / p90
//! 5. `决策` —— `decide::decide()` 纯计算耗时（微秒级）
//!
//! 输出一行行 `键 = 值`，方便直接抄进对比表。

use std::io::Write;
use std::time::Instant;

use bot_capture::Capturer;

use crate::vision_client::{self, VisionClient};

pub struct PerfReport {
    pub models_dir: Option<String>,
    pub capture_ms: Vec<f64>,
    pub startup_ms: f64,
    pub first_ocr_ms: f64,
    pub steady_ms: Vec<f64>,
    pub words: usize,
    pub steady_words: usize,
    /// 每一轮 (耗时 ms, 词数)：用来分辨「真的快」和「快但空」。
    pub trace: Vec<(f64, usize)>,
    pub decide_us: f64,
    /// 检测阶段长边上限（0 = sidecar 默认）。
    pub det_limit: i32,
    /// OCR 模型档位（`tiny` / `small`）。
    pub tier: String,
    /// 异步模式下**每帧主循环的阻塞时间**（submit + drain，不含推理等待）。
    /// 这是与正式版 `OCR 61ms` 同口径的数字。
    pub async_round_ms: Vec<f64>,
    /// 异步阶段收到结果的轮数 / 总轮数。
    pub async_hits: usize,
    pub async_total: usize,
    /// 异步阶段实测吞吐：每收到一次结果的平均墙钟间隔（= 有效 OCR 帧率倒数）。
    pub async_period_ms: f64,
    pub errors: Vec<String>,
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[s.len() / 2]
}

pub fn run(rounds: usize) -> PerfReport {
    run_full(rounds, 0, "tiny")
}

/// 同 [`run`]，可指定检测长边上限（0 = sidecar 默认 960）。
pub fn run_with(rounds: usize, det_limit: i32) -> PerfReport {
    run_full(rounds, det_limit, "tiny")
}

/// 同 [`run_with`]，额外指定 OCR 模型档位（`"tiny"` / `"small"`）。
pub fn run_full(rounds: usize, det_limit: i32, tier: &str) -> PerfReport {
    let tier = if tier.trim().is_empty() {
        "tiny".to_string()
    } else {
        tier.trim().to_string()
    };
    let mut errors = Vec::new();

    // ---- 1) 抓帧 ----
    let mut capture_ms = Vec::new();
    let mut last_frame: Option<(u32, u32)> = None;
    match Capturer::new("dxgi", 0) {
        Ok(mut cap) => {
            for _ in 0..rounds {
                let t = Instant::now();
                match cap.next_frame(500) {
                    Ok(Some(f)) => {
                        capture_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                        last_frame = Some((f.w, f.h));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        errors.push(format!("抓帧失败：{e}"));
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        Err(e) => errors.push(format!("创建抓帧器失败：{e}")),
    }

    // ---- 2) 常驻 OCR ----
    let models = vision_client::find_models_dir();
    let models_dir = models.as_ref().map(|p| p.to_string_lossy().to_string());

    let mut client = VisionClient::new();
    let t = Instant::now();
    let ok = client.start_full(models.as_deref(), 0, det_limit, &tier);
    let startup_ms = t.elapsed().as_secs_f64() * 1000.0;
    if !ok {
        errors.push("视觉服务未就绪（找不到 vision-svc 或模型）".into());
    }

    // 首帧：ONNX 首次推理要分配 arena，与稳态不可混算
    let t = Instant::now();
    let first = client.ocr();
    let first_ocr_ms = t.elapsed().as_secs_f64() * 1000.0;
    let words = first.len();

    let mut steady_ms = Vec::new();
    let mut steady_words = 0usize;
    let mut trace: Vec<(f64, usize)> = Vec::new();
    for _ in 1..rounds {
        let t = Instant::now();
        let ws = client.ocr();
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        steady_ms.push(ms);
        trace.push((ms, ws.len()));
        steady_words = steady_words.max(ws.len());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // ---- 2b) 异步流水线：这才是运行期真实形态 ----
    //
    // 引擎每帧只做 submit + drain（都是非阻塞的），推理在 sidecar 里跑。
    // 这里量「每帧主循环阻塞多久」与「多久能拿到一次结果」两个数，
    // 前者对应正式版日志里的 `OCR xx ms`，后者决定感知延迟。
    let mut async_round_ms = Vec::new();
    let mut async_hits = 0usize;
    let mut async_total = 0usize;
    let mut last_hit = Instant::now();
    let mut periods: Vec<f64> = Vec::new();
    // 按墙钟跑 8 秒：结果产出周期约 0.7s，按轮数算容易只采到 1 个样本。
    let async_deadline = Instant::now() + std::time::Duration::from_secs(8);
    while Instant::now() < async_deadline {
        let t = Instant::now();
        let got = client.drain_ocr();
        client.submit_ocr();
        async_round_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        async_total += 1;
        if got.is_some() {
            async_hits += 1;
            periods.push(last_hit.elapsed().as_secs_f64() * 1000.0);
            last_hit = Instant::now();
            steady_words = steady_words.max(got.as_ref().map(|w| w.len()).unwrap_or(0));
        }
        // 模拟引擎帧间隔（真实循环由 OCR 节流控制，20ms 只是采样粒度）
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let async_period_ms = if periods.is_empty() {
        0.0
    } else {
        periods.iter().sum::<f64>() / periods.len() as f64
    };
    client.stop();

    // ---- 3) 决策 ----
    // 决策是纯计算，用真实 OCR 产物跑一遍（这里只需要「有没有文字」形态，
    // 用 to_snapshot 之后的词数当证据强度）。
    let snap = vision_client::to_snapshot(&first);
    let evidence = snap.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" / ");
    let t = Instant::now();
    let _ = bot_engine::decide::decide(
        bot_engine::decide::Screen::MainMenu,
        &evidence,
        1,
        false,
    );
    let decide_us = t.elapsed().as_secs_f64() * 1_000_000.0;

    let _ = last_frame;
    PerfReport {
        models_dir,
        capture_ms,
        startup_ms,
        first_ocr_ms,
        steady_ms,
        words,
        steady_words,
        trace,
        decide_us,
        det_limit,
        tier,
        async_round_ms,
        async_hits,
        async_total,
        async_period_ms,
        errors,
    }
}

pub fn print_report(r: &PerfReport) {
    let mut w = std::io::stdout();
    let _ = writeln!(w, "\n===== 端到端性能基准（常驻管道，与运行路径一致）=====\n");
    if let Some(m) = &r.models_dir {
        let _ = writeln!(w, "模型目录  {m}");
    }
    let _ = writeln!(
        w,
        "采样      抓帧 {} 次 / OCR 稳态 {} 次",
        r.capture_ms.len(),
        r.steady_ms.len()
    );

    if !r.capture_ms.is_empty() {
        let mut s = r.capture_ms.clone();
        s.sort_by(|a, b| a.total_cmp(b));
        let _ = writeln!(
            w,
            "抓帧      中位 {:6.1}ms  p90 {:6.1}ms  max {:6.1}ms",
            median(&s),
            pct(&s, 0.9),
            s[s.len() - 1]
        );
    }
    let _ = writeln!(
        w,
        "检测上限  {}（0 = sidecar 默认 960）  模型档位  {}",
        r.det_limit, r.tier
    );
    let _ = writeln!(w, "OCR 冷启动（进程+管道+模型）{:.0}ms", r.startup_ms);
    let _ = writeln!(w, "OCR 首帧  {:.0}ms", r.first_ocr_ms);
    if !r.steady_ms.is_empty() {
        let mut s = r.steady_ms.clone();
        s.sort_by(|a, b| a.total_cmp(b));
        let _ = writeln!(
            w,
            "OCR 稳态  中位 {:6.1}ms  p90 {:6.1}ms  max {:6.1}ms",
            median(&s),
            pct(&s, 0.9),
            s[s.len() - 1]
        );
    }
    let _ = writeln!(w, "OCR 词数  首帧 {} 词 / 稳态最多 {} 词", r.words, r.steady_words);
    // 逐轮明细：区分「真的快」与「快但空」。
    if !r.trace.is_empty() {
        let _ = write!(w, "逐轮明细  ");
        for (ms, n) in &r.trace {
            let _ = write!(w, "{}ms/{}词  ", *ms as i64, n);
        }
        let _ = writeln!(w);
    }
    // 异步流水线（运行期真实形态）
    if !r.async_round_ms.is_empty() {
        let mut s = r.async_round_ms.clone();
        s.sort_by(|a, b| a.total_cmp(b));
        let _ = writeln!(
            w,
            "异步每帧  中位 {:6.2}ms  p90 {:6.2}ms  max {:6.2}ms（submit+drain，非阻塞）",
            median(&s),
            pct(&s, 0.9),
            s[s.len() - 1]
        );
        let _ = writeln!(
            w,
            "异步产出  {}/{} 轮拿到结果，平均 {}ms 一次（≈ {:.1} 帧/秒）",
            r.async_hits,
            r.async_total,
            r.async_period_ms as i64,
            if r.async_period_ms > 0.0 { 1000.0 / r.async_period_ms } else { 0.0 }
        );
    }
    let _ = writeln!(w, "决策耗时  {:.0}µs", r.decide_us);

    // 稳态单轮总耗时 = 抓帧 + OCR + 决策（正式版「轮」这个口径近似）
    if !r.steady_ms.is_empty() && !r.capture_ms.is_empty() {
        let round = median(&r.capture_ms) + median(&r.steady_ms) + r.decide_us / 1000.0;
        let _ = writeln!(w, "单轮合计  约 {round:.0}ms（抓帧+OCR+决策）");
    }

    if !r.errors.is_empty() {
        let _ = writeln!(w, "\n问题：");
        for e in &r.errors {
            let _ = writeln!(w, "  {e}");
        }
    }
    let _ = writeln!(w, "\n结论：{}", if r.errors.is_empty() { "正常" } else { "有告警" });
}
