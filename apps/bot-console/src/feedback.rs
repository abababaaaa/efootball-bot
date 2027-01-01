//! Window lifetime is independent of the diagnostic job owned by ConsoleApp.
use super::*;
use gpui::component::input::InputState;
use std::fmt::Write as _;

impl ConsoleApp {
    pub(super) fn feedback_snapshot(&self, cx: &App) -> String {
        let cfg = self.cfg(cx);
        let mut out = format!(
            "当前选择={} 会话模块={} 状态={} 最近画面={}\n运行={} 秒 场次={} 关键场次={} 定时存帧={} 可疑帧收集={}\n",
            self.selected_module, self.session_module_id, self.runtime.snapshot().state.label(),
            self.last_screen_label(), self.engine_elapsed, self.engine_matches, self.engine_key_matches,
            cfg.FrameDump.Enabled, cfg.Learning.CollectSuspicious,
        );
        let _ = writeln!(out, "输入设置={:?} 游戏窗口={} OCR就绪={} 手柄就绪={} {} 国服代理={} 国际服代理={} Steam控制器覆盖={:?}",
            cfg.Pad.Backend, self.env.game_found, self.env.ocr_ready, self.env.pad_ready, self.env.pad_note.unwrap_or(""),
            self.env.proxy_cn, self.env.proxy_intl, self.env.steam_override);
        if let Some(summary) = &self.last_abnormal_summary {
            let _ = writeln!(
                out,
                "\n本次启动以来最近的非正常结束（可能属于其他会话）\n{summary}"
            );
        }
        out.push_str("\n最近执行记录\n");
        let now = checkpoint::now_unix();
        for r in self.runs.book.records.iter().take(5) {
            let _ = writeln!(
                out,
                "{} 分钟前启动 · {} {} {} {} {}",
                now.saturating_sub(r.at) / 60,
                r.module,
                r.end.label(),
                r.summary(),
                r.step,
                r.reason
            );
        }
        let warnings = self.logs.lines(logview::LogMode::Silent);
        if !warnings.is_empty() {
            out.push_str("\n最近告警与关键事件（最新在前）\n");
            for line in warnings.iter().rev().take(12) {
                let _ = writeln!(out, "{}", line.plain());
            }
        }
        out.push_str("\n最近运行日志（含调试级别，不受显示档位影响）\n");
        for line in self.logs.lines(logview::LogMode::Debug) {
            let _ = writeln!(out, "{}", line.plain());
        }
        out
    }

    pub(super) fn open_feedback(&mut self, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        // Opening the native window may synchronously render it and read the owner.
        let app: &mut App = cx;
        app.defer(move |cx| {
            let Some(owner) = owner.upgrade() else { return };
            let handle = owner.read(cx).feedback_window;
            if let Some(handle) = handle {
                if handle
                    .update(cx, |_, window, _| {
                        native_window(window, None);
                        window.activate();
                    })
                    .is_ok()
                {
                    return;
                }
            }
            let opts = WindowOptions {
                window_bounds: Some(WindowBounds::centered(size(px(520.), px(386.)), cx)),
                window_min_size: Some(size(px(440.), px(360.))),
                ..Default::default()
            };
            let result = gpui::open_window(opts, cx, |window, cx| {
                window.set_window_title("Ebot-r · 一键反馈");
                apply_taskbar_icon(window);
                let pinned = native_window(window, Some(true));
                let note = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("例如：周活动进入第一个活动后一直向左移动")
                });
                cx.new(|cx| {
                    cx.observe(&owner, |this: &mut FeedbackWindow, owner, cx| {
                        let app = owner.read(cx);
                        if this.status != app.diag_status || this.busy != app.diag_busy {
                            this.busy = app.diag_busy;
                            this.status.clone_from(&app.diag_status);
                            cx.notify();
                        }
                    })
                    .detach();
                    let app = owner.read(cx);
                    FeedbackWindow {
                        owner: owner.downgrade(),
                        note,
                        pinned,
                        include_frames: app.diag_include_frames,
                        status: app.diag_status.clone(),
                        busy: app.diag_busy,
                    }
                })
            });
            owner.update(cx, |me, cx| match result {
                Ok((handle, _)) => me.feedback_window = Some(handle),
                Err(e) => {
                    me.diag_status = format!("生成失败，无法打开反馈窗口：{e}");
                    me.goto(NavMode::Feedback, cx);
                }
            });
        });
    }
}

#[cfg(windows)]
fn native_window(window: &Window, pin: Option<bool>) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "user32")]
    extern "system" {
        fn SetWindowPos(
            hwnd: isize,
            after: isize,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            flags: u32,
        ) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return false;
    };
    let hwnd = raw.hwnd.get();
    unsafe {
        if let Some(pin) = pin {
            // HWND_TOPMOST / HWND_NOTOPMOST, preserve size, position and activation.
            return SetWindowPos(hwnd, if pin { -1 } else { -2 }, 0, 0, 0, 0, 0x13) != 0;
        }
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, 9);
        }
    }
    true
}
#[cfg(not(windows))]
fn native_window(_: &Window, _: Option<bool>) -> bool {
    false
}

struct FeedbackWindow {
    owner: gpui::WeakEntity<ConsoleApp>,
    note: Entity<InputState>,
    pinned: bool,
    include_frames: bool,
    busy: bool,
    status: String,
}

impl Render for FeedbackWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(ui::c(ui::BG_CARD))
            .p(px(18.))
            .gap(px(12.))
            .on_action(|_: &Quit, window, cx| {
                cx.stop_propagation();
                window.remove_window();
            })
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(ui::card_title("生成反馈包"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("pin")
                            .cursor_pointer()
                            .child(ui::btn_sm_outline(if self.pinned {
                                "取消置顶"
                            } else {
                                "置顶"
                            }))
                            .on_click(cx.listener(|me, _, window, cx| {
                                if native_window(window, Some(!me.pinned)) {
                                    me.pinned = !me.pinned;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("min")
                            .cursor_pointer()
                            .child(ui::btn_sm_outline("最小化"))
                            .on_click(|_, window, _| window.minimize_window()),
                    ),
            )
            .child(ui::note(
                "打包近期日志、执行记录、配置与系统环境。仅保存到本机，请检查后再分享。",
            ))
            .child(ui::card_title("问题描述（选填）"))
            .child(ui::text_input(&self.note, None))
            .child(
                ui::switch_row(
                    "附带近期异常截图和可疑帧，可能含账号信息",
                    self.include_frames,
                    "frames",
                )
                .when(self.busy, |el| el.opacity(0.55))
                .when(!self.busy, |el| {
                    el.on_click(cx.listener(|me, _, _, cx| {
                        me.include_frames = !me.include_frames;
                        let _ = me
                            .owner
                            .update(cx, |app, _| app.diag_include_frames = me.include_frames);
                        cx.notify();
                    }))
                }),
            )
            .child(
                h_flex()
                    .gap(px(10.))
                    .child(
                        div()
                            .id("generate")
                            .when(!self.busy, |el| {
                                el.cursor_pointer().on_click(cx.listener(|me, _, _, cx| {
                                    let note = me.note.read(cx).value().to_string();
                                    let _ = me.owner.update(cx, |app, cx| {
                                        app.diag_report(note, me.include_frames, cx)
                                    });
                                }))
                            })
                            .child(if self.busy {
                                ui::btn_outline_dim("正在生成…")
                            } else {
                                ui::btn_primary("生成反馈包")
                            }),
                    )
                    .child(
                        div()
                            .id("reports")
                            .cursor_pointer()
                            .child(ui::btn_outline("打开报告目录"))
                            .on_click(cx.listener(|me, _, _, cx| {
                                let _ = me.owner.update(cx, |app, cx| {
                                    app.open_folder(&app.diag_root(), "诊断报告目录", cx)
                                });
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(ui::note(if self.status.is_empty() {
                        "可最小化此窗口。生成过程中请保持主程序运行。".into()
                    } else {
                        self.status.clone()
                    })),
            )
    }
}

/// 将引擎追踪快照与 1 小时内上一次失败快照编码为诊断包结构化载荷。
///
/// 关闭截图时不编码任何图像，确保反馈包零图像残留。
pub(super) fn trace_bundle(
    current: &bot_engine::trace::Snapshot,
    previous_failure: Option<&bot_engine::trace::Snapshot>,
    include_frames: bool,
) -> bot_sys::diag::TraceBundle {
    let timeline = serde_json::json!({
        "schema": "ebot-trace-v1",
        "current": current,
        "previous_failure": previous_failure,
    });
    let mut frames = Vec::new();
    if include_frames {
        fn push_images(
            frames: &mut Vec<(serde_json::Value, Vec<u8>)>,
            source: &str,
            snap: &bot_engine::trace::Snapshot,
            limit: usize,
        ) {
            for img in snap.images.iter().rev().take(limit).rev() {
                if let Some(png) = encode_bgra_as_rgb_png(&img.pixels, img.width, img.height) {
                    frames.push((
                        serde_json::json!({
                            "source": source,
                            "frame": img.frame,
                            "captured_ms": img.captured_ms,
                            "width": img.width,
                            "height": img.height,
                        }),
                        png,
                    ));
                }
            }
        }
        push_images(&mut frames, "current", current, 4);
        if frames.len() < 4 {
            if let Some(prev) = previous_failure {
                let left = 4 - frames.len();
                push_images(&mut frames, "previous_failure", prev, left);
            }
        }
    }
    bot_sys::diag::TraceBundle { timeline, frames }
}

fn encode_bgra_as_rgb_png(bgra: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if bgra.len() != expected {
        return None;
    }
    let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in bgra.chunks_exact(4) {
        rgb.push(px[2]);
        rgb.push(px[1]);
        rgb.push(px[0]);
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(&rgb).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn trace_bundle_respects_include_frames_and_encodes_valid_png() {
        let mut snap = bot_engine::trace::Snapshot::default();
        snap.fault = Some("测试异常".into());
        snap.images.push_back(bot_engine::trace::Image {
            frame: 7,
            captured_ms: 1234,
            width: 2,
            height: 2,
            pixels: Arc::new(vec![10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 1, 2, 3, 255]),
        });

        let without = trace_bundle(&snap, None, false);
        assert!(without.frames.is_empty());
        assert_eq!(without.timeline["schema"], "ebot-trace-v1");

        let with = trace_bundle(&snap, None, true);
        assert_eq!(with.frames.len(), 1);
        assert_eq!(with.frames[0].0["frame"], 7);
        assert!(with.frames[0].1.starts_with(&[0x89, b'P', b'N', b'G']));
    }
}
