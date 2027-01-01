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
