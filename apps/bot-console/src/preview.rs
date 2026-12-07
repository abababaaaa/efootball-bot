//! 独立的实时预览抓帧。
//!
//! ## 为什么不能只靠引擎出帧
//!
//! 之前预览帧只有一个来源：引擎线程每轮 `engine.preview_frame()`。
//! 也就是说**必须先点「开始」跑挂机，右栏才有画面**；用户只是想知道
//! 游戏认没认到窗口，结果点了「开启预览」只看到一个空框加「预览未开启」——
//! 实机反馈「预览无法生效」就是这个（2026-12-01）。
//!
//! 这里另起一条**只读**的抓帧线程：不碰手柄、不碰 OCR、不碰引擎状态机，
//! 只把最新一帧塞进一个无锁槽位给 UI 取。引擎在跑时仍优先用引擎的帧
//! （那是真正送进 OCR 的那一张），引擎没跑就用这里的。
//!
//! ## 为什么只留最新一帧
//!
//! 一帧 3440x1440 BGRA 约 19MB，排队会立刻吃光内存。UI 只画当前画面，
//! 旧帧没有任何价值——和引擎侧 `frame_slot` 同一种取舍。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// 最新一帧（BGRA + 尺寸）。
pub struct PreviewCapture {
    slot: Arc<Mutex<Option<(Vec<u8>, u32, u32)>>>,
    stop: Arc<AtomicBool>,
    /// 线程已经自己退出（抓帧器建不起来 / 重建失败）。
    ///
    /// 没有这个标记时，线程死了但 `preview_cap` 还是 `Some`，`take()` 永远拿到
    /// `None`、`ensure_preview_capture()` 又因为 `is_some()` 直接返回 ——
    /// 预览从此永久空白，直到用户手动关了再开。游戏重启正好会走到这条路上。
    finished: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PreviewCapture {
    /// 起一条抓帧线程。`backend` 取配置里的 `CaptureMode`（dxgi / wgc）。
    ///
    /// `interval_ms` 就是设置页那个「预览间隔」（`cfg.PreviewIntervalMs`）。
    /// **必须真的用它节流**：改之前这个配置只在设置页显示，抓帧线程是全速
    /// `next_frame(200)` 死循环——即 WGC 出多快就转多少帧。WGC 的节拍是刷新率
    /// （本机 144Hz），一帧客户区 BGRA 约 19MB，等于每秒往堆上砸 2G 级像素副本，
    /// 而且每帧都要抢 `slot` 那把 Mutex 去覆盖上一帧。用户开一整晚预览，这就是
    /// 「bot 挂久了整机发飘」的直接来源之一。
    pub fn start(backend: &str, hwnd: isize, interval_ms: u32) -> Result<Self, String> {
        let slot: Arc<Mutex<Option<(Vec<u8>, u32, u32)>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));

        let slot2 = slot.clone();
        let stop2 = stop.clone();
        let finished2 = finished.clone();
        let backend = backend.to_string();
        // 下限 30ms：填 0（=不限速）也不能真的跑满刷新率。
        let interval = Duration::from_millis(interval_ms.max(30) as u64);

        let thread = thread::Builder::new()
            .name("preview-capture".into())
            .spawn(move || {
                let mut cap = match bot_capture::Capturer::new(&backend, hwnd) {
                    Ok(c) => c,
                    Err(_) => {
                        finished2.store(true, Ordering::Release);
                        return;
                    }
                };
                let mut last_push = Instant::now()
                    .checked_sub(interval)
                    .unwrap_or_else(Instant::now);
                while !stop2.load(Ordering::Acquire) {
                    match cap.next_frame(200) {
                        Ok(Some(f)) => {
                            // 到点才把这一帧交出去。没到点就整帧丢掉——**不能**
                            // 先转成 Vec 再判断，那样内存分配照旧，等于没节流
                            // （`f.bgra` 在这里 drop 掉，直接还给分配器）。
                            let now = Instant::now();
                            if now.duration_since(last_push) < interval {
                                continue;
                            }
                            last_push = now;
                            if let Ok(mut g) = slot2.lock() {
                                *g = Some((f.bgra, f.w, f.h));
                            }
                        }
                        Ok(None) => {}
                        Err(_) => {
                            // 分辨率切换 / 独占全屏切换会让 duplication 失效，
                            // 重建一次后继续；重建也失败就退出，让上层下一帧重开。
                            match bot_capture::Capturer::new(&backend, hwnd) {
                                Ok(c) => cap = c,
                                Err(_) => break,
                            }
                            thread::sleep(Duration::from_millis(300));
                        }
                    }
                }
                // 正常 retire（用户关预览）与异常退出都走这里。
                // 上层靠 `is_finished()` 区分「还活着只是没新帧」和「线程没了」，
                // 后者要丢掉这个 `PreviewCapture` 重新起一条。
                finished2.store(true, Ordering::Release);
            })
            .map_err(|e| format!("预览线程启动失败：{e}"))?;

        Ok(Self {
            slot,
            stop,
            finished,
            thread: Some(thread),
        })
    }

    /// 抓帧线程是否已经退出（不论原因）。
    ///
    /// 用在 `ensure_preview_capture()` 里：线程自己退出后必须重建，
    /// 否则 `preview_cap` 一直是 `Some`，预览永久黑屏。
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// 取走最新一帧（拿走后槽位空着，等下一帧）。
    pub fn take(&self) -> Option<(Vec<u8>, u32, u32)> {
        self.slot.lock().ok().and_then(|mut g| g.take())
    }

    /// 停掉线程（Drop 时也会调）。
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PreviewCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_returns_none_before_any_frame() {
        let cap = PreviewCapture {
            slot: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(false)),
            thread: None,
        };
        assert!(cap.take().is_none());
    }

    #[test]
    fn take_consumes_the_frame_once() {
        let slot = Arc::new(Mutex::new(Some((vec![1u8, 2, 3, 4], 1, 1))));
        let cap = PreviewCapture {
            slot: slot.clone(),
            stop: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(false)),
            thread: None,
        };
        assert_eq!(cap.take().map(|f| f.1), Some(1));
        assert!(cap.take().is_none());
    }
}
