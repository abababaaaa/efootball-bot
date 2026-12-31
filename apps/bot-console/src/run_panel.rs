use super::*;
use runs::{End, Panel};

fn region_name(region: ServerRegion) -> &'static str {
    if region == ServerRegion::Cn {
        "国服"
    } else {
        "国际服"
    }
}

fn module_name(id: &str) -> &str {
    catalog::find(id).map_or(id, |m| m.name)
}

fn module_plan_label(id: &str) -> String {
    if id == ids::CN_WEEKLY {
        "周活动（含晋级之路）".into()
    } else {
        module_name(id).into()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchBadge {
    Region(ServerRegion),
    Category(&'static str),
}

#[derive(Clone, Copy)]
enum Target {
    Page(NavMode, usize, ServerRegion),
    Tool(Panel),
}

struct SearchHit {
    badge: SearchBadge,
    title: String,
    hint: String,
    target: Target,
    score: u8,
}

const MAX_SEARCH_HITS: usize = 12;

fn results(query: &str, region: ServerRegion) -> Vec<SearchHit> {
    let mut out = Vec::new();
    let q = query.trim().to_lowercase();
    let terms: Vec<&str> = q.split_whitespace().collect();

    let mut add = |badge: SearchBadge, title: String, hint: &str, keys: &str, target: Target, region_bonus: u8| {
        let hay = format!("{title} {hint} {keys}").to_lowercase();
        if !terms.iter().all(|w| hay.contains(w)) {
            return;
        }
        let title_l = title.to_lowercase();
        let score = if q.is_empty() {
            10 + region_bonus
        } else if title_l == q {
            100 + region_bonus
        } else if title_l.starts_with(&q) {
            85 + region_bonus
        } else if title_l.contains(&q) {
            70 + region_bonus
        } else if hint.to_lowercase().contains(&q) {
            50 + region_bonus
        } else {
            30 + region_bonus
        };
        out.push(SearchHit {
            badge,
            title,
            hint: hint.to_owned(),
            target,
            score,
        });
    };

    let other_region = if region == ServerRegion::Cn {
        ServerRegion::Intl
    } else {
        ServerRegion::Cn
    };

    // 挂机模块（国服 & 国际服全部列出，并用对比色徽章明确区分）
    for server in [region, other_region] {
        let bonus = if server == region { 2 } else { 1 };
        let r_name = region_name(server);
        for (i, title) in NavMode::Game.subtabs_for(server).iter().enumerate() {
            let (hint, keys) = match (server, i) {
                (ServerRegion::Cn, 0) => ("启动游戏、设置工具与目录", "国服 启动 赛前 路径"),
                (ServerRegion::Cn, 1) => ("国服天梯巅峰赛自动循环", "国服 天梯 巅峰 排位"),
                (ServerRegion::Cn, 2) => ("晋级之路 · 杯赛 · 巡回 · 挑战", "国服 周活动 晋级之路 杯赛 巡回 挑战"),
                (ServerRegion::Cn, 3) => ("国服我的联赛 · 关键场 · 满级换人", "国服 联赛 关键 换人 经验 教练"),
                (ServerRegion::Cn, 4) => ("国服礼包码自动勾选兑换", "国服 礼包 兑换"),
                (ServerRegion::Intl, 0) => ("启动游戏、设置工具与目录", "国际服 Steam 启动 赛前 路径"),
                (ServerRegion::Intl, 1) => ("国际服我的联赛 · 关键场 · 满级换人", "国际服 联赛 关键 换人 经验 教练"),
                (ServerRegion::Intl, 2) => ("活动列表 · 介绍页 · 挑战清单", "国际服 周活动 巡回 挑战 Long Journey"),
                (ServerRegion::Intl, 3) => ("国际服 AI 天梯联赛", "国际服 天梯 AI 联赛 组别"),
                (ServerRegion::Intl, 4) => ("国际服种马筛选与技巧训练", "国际服 种马 培训 训练"),
                _ => ("", ""),
            };
            add(
                SearchBadge::Region(server),
                (*title).to_owned(),
                hint,
                &format!("{r_name} {r_name}{title} {r_name}·{title} {keys}"),
                Target::Page(NavMode::Game, i, server),
                bonus,
            );
        }
    }

    // 侧栏工具入口
    add(
        SearchBadge::Category("工具"),
        "任务编排".into(),
        "按顺序编排国服或国际服任务队列",
        "接力 顺序 计划 队列 编排",
        Target::Tool(Panel::Plan),
        0,
    );
    add(
        SearchBadge::Category("工具"),
        "执行记录".into(),
        "最近 80 次挂机历史与运行总结",
        "历史 运行总结 断点 中断 恢复 记录",
        Target::Tool(Panel::History),
        0,
    );
    add(
        SearchBadge::Category("工具"),
        "资源检查".into(),
        "检测游戏窗口、手柄后端与 OCR 模型",
        "预检 环境 OCR 模型 游戏窗口 检查",
        Target::Tool(Panel::Check),
        0,
    );

    // 设置与其余页面
    for mode in NavMode::ALL {
        if mode == NavMode::Game {
            continue;
        }
        let tabs = mode.subtabs_for(region);
        if tabs.is_empty() {
            add(
                SearchBadge::Category("页面"),
                mode.label().into(),
                mode.hint(),
                mode.hint(),
                Target::Page(mode, 0, region),
                0,
            );
            continue;
        }
        for (i, title) in tabs.iter().enumerate() {
            let (hint, keys) = match (mode, i) {
                (NavMode::Settings, 0) => ("拟人节奏、全局热键与防检测", "随机 延迟 防检测 全局热键 快捷键"),
                (NavMode::Settings, 1) => ("窗口捕获、预览帧率与 OCR 精度", "捕获 预览 帧率 画面 OCR 性能"),
                (NavMode::Settings, 2) => ("进程代理、ViGEm 与键鼠输入", "代理 驱动 ViGEm XInput 手柄 键盘 输入"),
                (NavMode::Settings, 3) => ("自动启动、关机、日志与消息推送", "启动 关机 自动关闭 日志 推送 微信 通知"),
                (NavMode::Network, 2) => ("国际服对战线路优化", "P2P hosts 线路"),
                _ => ("", ""),
            };
            add(
                SearchBadge::Category(mode.label()),
                (*title).to_owned(),
                hint,
                &format!("{} {keys}", mode.label()),
                Target::Page(mode, i, region),
                0,
            );
        }
    }

    out.sort_by(|a, b| b.score.cmp(&a.score));
    out.truncate(MAX_SEARCH_HITS);
    out
}

fn render_badge(badge: SearchBadge) -> Div {
    match badge {
        SearchBadge::Region(r) => ui::region_pill(r == ServerRegion::Cn),
        SearchBadge::Category(label) => ui::category_pill(label),
    }
}

impl ConsoleApp {
    pub(super) fn has_blocking_modal(&self) -> bool {
        self.update_dialog
            || self.proxy_guide_modal.is_some()
            || self.abnormal_stop_modal.is_some()
            || self.start_blocked_modal.is_some()
            || self.proxy_deployed_modal.is_some()
            || self.log_detail_modal.is_some()
    }

    pub(super) fn search_input_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        use gpui::Focusable as _;
        self.texts
            .get("Search")
            .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
    }

    pub(super) fn open_tool(&mut self, panel: Panel, cx: &mut Context<Self>) {
        if self.has_blocking_modal() {
            return;
        }
        self.close_search();
        self.runs.panel = Some(panel);
        self.runs.toast = None;
        self.runs.confirm = false;
        if panel == Panel::Check {
            self.check_resources(self.region, cx);
        }
        if panel == Panel::History {
            self.runs.expanded = Some(0);
        }
        cx.notify();
    }

    pub(super) fn open_search_bar(&mut self, cx: &mut Context<Self>) {
        if self.has_blocking_modal() {
            return;
        }
        self.runs.panel = None;
        self.runs.search_open = true;
        self.runs.search_index = 0;
        self.runs.blur_search = false;
        self.runs.focus_search = true;
        cx.notify();
    }

    pub(super) fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.set_ui_text("Search", String::new(), cx);
        self.runs.clear_search_input = true;
        self.runs.search_index = 0;
        self.runs.search_scroll.scroll_to_item(0);
        self.runs.search_open = true;
        self.runs.blur_search = false;
        self.runs.focus_search = true;
        cx.notify();
    }

    pub(super) fn search_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.has_blocking_modal() {
            return;
        }
        let len = results(&self.ui_text_of("Search", ""), self.region).len();
        if len == 0 {
            self.runs.search_index = 0;
            return;
        }
        let next = (self.runs.search_index as isize + delta).rem_euclid(len as isize) as usize;
        self.runs.search_index = next;
        self.runs.search_scroll.scroll_to_item(next);
        cx.notify();
    }

    fn jump(&mut self, dest: Target, cx: &mut Context<Self>) {
        self.runs.panel = None;
        self.close_search();
        self.runs.search_index = 0;
        self.set_ui_text("Search", String::new(), cx);
        match dest {
            Target::Tool(p) => {
                self.runs.clear_search_input = true;
                self.open_tool(p, cx);
            }
            Target::Page(mode, ix, region) => {
                if mode == NavMode::Game
                    && region != self.region
                    && (self.runs.pending.is_some() || !self.runtime.snapshot().state.can_start())
                {
                    self.runs.clear_search_input = true;
                    let msg = format!(
                        "当前正在启动或运行中，暂不可切换至{}模块，请先停止当前会话。",
                        region_name(region)
                    );
                    self.log(format!("[Warn] {msg}"));
                    self.runs.toast = Some((std::time::Instant::now(), msg));
                    cx.notify();
                    return;
                }
                self.runs.clear_search_input = true;
                if mode == NavMode::Game {
                    self.select_module(nav::game_module_ids(region)[ix]);
                }
                self.goto(mode, cx);
                self.set_subtab(ix, cx);
            }
        }
    }

    pub(super) fn search_enter(&mut self, cx: &mut Context<Self>) {
        if !self.runs.search_open || self.has_blocking_modal() {
            return;
        }
        let hits = results(&self.ui_text_of("Search", ""), self.region);
        let idx = self.runs.search_index.min(hits.len().saturating_sub(1));
        if let Some(hit) = hits.get(idx) {
            let target = hit.target;
            self.jump(target, cx);
        }
    }

    /// 顶栏搜索框正下方的智能联想下拉（根节点 overlay，避免裁切与 Blur/Click 竞态）。
    pub(super) fn search_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.runs.search_open || self.has_blocking_modal() {
            return None;
        }
        let query = self.ui_text_of("Search", "");
        let hits = results(&query, self.region);
        let active_idx = self.runs.search_index.min(hits.len().saturating_sub(1));

        let vp = window.viewport_size();
        let vp_w = vp.width;
        let max_drop_w = (vp_w - px(24.)).max(px(280.));
        let (anchor_x, anchor_w) = self
            .runs
            .search_bounds
            .unwrap_or(((vp_w - px(320.)) / 2., px(320.)));
        let drop_w = anchor_w.max(px(400.)).min(max_drop_w);
        let drop_left = (anchor_x + (anchor_w - drop_w) / 2.)
            .max(px(12.))
            .min((vp_w - drop_w - px(12.)).max(px(12.)));
        let drop_outer_max_h = (vp.height - px(ui::TOPBAR_H + 16.)).min(px(500.)).max(px(180.));
        let drop_max_h = (drop_outer_max_h - px(58.)).max(px(110.));

        let mut list = v_flex().w_full().gap(px(2.));
        if hits.is_empty() {
            list = list.child(
                div()
                    .w_full()
                    .px(px(12.))
                    .py(px(18.))
                    .text_size(px(12.5))
                    .text_color(ui::c(ui::TEXT_MUTED))
                    .child("没有匹配项，试试输入「周」「联赛」「天梯」「手柄」"),
            );
        } else {
            let show_count = hits.len().min(12);
            for (i, hit) in hits.into_iter().take(show_count).enumerate() {
                let selected = i == active_idx;
                let target = hit.target;
                let weak_hit = cx.weak_entity();
                list = list.child(
                    h_flex()
                        .id(("search-hit", i))
                        .w_full()
                        .min_w_0()
                        .min_h(px(40.))
                        .px(px(10.))
                        .py(px(6.))
                        .gap(px(9.))
                        .rounded(px(ui::R_SM))
                        .items_center()
                        .cursor_pointer()
                        .when(selected, |el| el.bg(ui::ca(ui::WASH_STRONG)))
                        .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)))
                        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = weak_hit.update(cx, |me, cx| me.jump(target, cx));
                        })
                        .child(render_badge(hit.badge))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(if selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(ui::c(ui::TEXT_STRONG))
                                        .truncate()
                                        .child(match hit.badge {
                                            SearchBadge::Region(r) => {
                                                format!("{} · {}", region_name(r), hit.title)
                                            }
                                            SearchBadge::Category(_) => hit.title,
                                        }),
                                )
                                .when(!hit.hint.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(ui::c(ui::TEXT_DIM))
                                            .truncate()
                                            .child(hit.hint),
                                    )
                                }),
                        )
                        .when(selected, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(ui::R_XS))
                                    .bg(ui::c(ui::BG_TILE))
                                    .border_1()
                                    .border_color(ui::c(ui::BORDER_INNER))
                                    .text_size(px(10.))
                                    .text_color(ui::c(ui::TEXT_DIM))
                                    .child("Enter"),
                            )
                        }),
                );
            }
        }

        let header_label = if query.trim().is_empty() {
            "快速跳转 · 国服 / 国际服与常用设置"
        } else {
            "智能联想 · 点击或按 Enter 跳转"
        };

        let dropdown = v_flex()
            .id("topbar-search-dropdown")
            .absolute()
            .top(px(4.))
            .left(drop_left)
            .w(drop_w)
            .max_h(drop_outer_max_h)
            .p(px(8.))
            .gap(px(6.))
            .rounded(px(10.))
            .bg(ui::c(ui::BG_CARD))
            .border_1()
            .border_color(ui::c(ui::BTN_BORDER_HOVER))
            .shadow(ui::shadow_btn_hover())
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .w_full()
                    .px(px(6.))
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::c(ui::TEXT_DIM))
                            .child(header_label),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(ui::region_pill(true))
                            .child(ui::region_pill(false)),
                    ),
            )
            .child(div().w_full().h(px(1.)).bg(ui::c(ui::BORDER_CARD)))
            .child(
                div()
                    .id("search-drop-scroll")
                    .w_full()
                    .min_h_0()
                    .max_h(drop_max_h)
                    .overflow_y_scroll()
                    .track_scroll(&self.runs.search_scroll)
                    .child(list),
            );

        let weak_close = cx.weak_entity();
        Some(
            div()
                .id("search-backdrop")
                .absolute()
                .top(px(ui::TOPBAR_H))
                .left_0()
                .right_0()
                .bottom_0()
                .occlude()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = weak_close.update(cx, |me, cx| {
                        me.close_search();
                        cx.notify();
                    });
                })
                .child(motion::enter("search-drop", dropdown, 0., -6., 140))
                .into_any_element(),
        )
    }

    fn history(&self, cx: &Context<Self>) -> Div {
        let mut list = v_flex().w_full().min_w_0().gap(px(6.));
        if self.runtime.snapshot().state.can_start() && self.runs.pending.is_none() {
            if let Some(cp) = self.checkpoint.as_ref().filter(|cp| {
                checkpoint::is_safe_module(&cp.module_id)
                    && checkpoint::is_fresh(cp, checkpoint::now_unix())
            }) {
                let id = cp.module_id.clone();
                list = list.child(ui::clickable(
                    ui::btn_sm_outline(format!(
                        "{} · 已完成 {} 场   查看续挂选项 ›",
                        module_name(&id),
                        cp.matches_done
                    )),
                    "recover-from-history",
                    cx,
                    move |me, cx| {
                        me.runs.panel = None;
                        me.checkpoint_account_confirmed = false;
                        me.select_module(&id);
                        me.goto(NavMode::Game, cx);
                    },
                ));
            }
            if self
                .runs
                .book
                .plan_region()
                .is_some_and(|r| self.runs.book.resumable(r, checkpoint::now_unix()))
            {
                list = list.child(ui::clickable(
                    ui::btn_sm_outline("查看未完成的队列 ›"),
                    "recover-plan",
                    cx,
                    |me, cx| me.open_tool(Panel::Plan, cx),
                ));
            }
        }
        if self.runs.book.records.is_empty() {
            return list.child(ui::note("开始挂机后，这里会保存最近 80 次执行记录。"));
        }
        for (i, r) in self.runs.book.records.iter().enumerate() {
            let open = self.runs.expanded == Some(i);
            let ago = checkpoint::now_unix().saturating_sub(r.at);
            let time = if ago < 60 {
                "刚刚".into()
            } else if ago < 3600 {
                format!("{} 分钟前", ago / 60)
            } else if ago < 86400 {
                format!("{} 小时前", ago / 3600)
            } else {
                format!("{} 天前", ago / 86400)
            };
            let mod_region = catalog::find(&r.module).map(|m| m.server);
            let row = v_flex()
                .w_full()
                .min_w_0()
                .gap(px(6.))
                .p(px(12.))
                .rounded(px(7.))
                .bg(ui::c(ui::BG_APP))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.))
                        .items_center()
                        .child(ui::note(time))
                        .when_some(mod_region, |el, s| el.child(ui::region_pill(s == ServerRegion::Cn)))
                        .child(div().flex_1().min_w_0().truncate().child(module_name(&r.module).to_owned()))
                        .child(ui::note(r.step.clone()))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(ui::c(match r.end {
                                    End::Complete => ui::ACCENT,
                                    End::Interrupted => ui::WARN,
                                    _ => ui::TEXT_MUTED,
                                }))
                                .child(r.end.label()),
                        )
                        .child(div().flex_shrink_0().child(if open { "−" } else { "+" })),
                )
                .when(open, |el| {
                    el.child(ui::note(r.summary()))
                        .child(ui::note(format!(
                            "关键比赛 {}   ·   球员满级 {}   ·   跳过 {}   ·   续挂基线 {} 场",
                            r.key, r.maxed, r.skipped, r.base
                        )))
                        .when(!r.reason.is_empty(), |el| {
                            el.child(ui::note(r.reason.clone()))
                        })
                });
            list = list.child(ui::clickable(row, ("run-record", i), cx, move |me, cx| {
                me.runs.expanded = if open { None } else { Some(i) };
                cx.notify();
            }));
            if open && (r.end == End::Interrupted || r.errors > 0) {
                list = list.child(self.error_help(cx));
            }
        }
        list
    }

    fn plan(&self, cx: &Context<Self>) -> Div {
        let b = &self.runs.book;
        let idle = self.runtime.snapshot().state.can_start() && self.runs.pending.is_none();
        let locked_region = b.plan_region();
        let mut list = v_flex().w_full().min_w_0().gap(px(12.));

        // 同时清晰分区展示「国服模块」与「国际服模块」（不再只显示当前服）
        let mut picker = v_flex().w_full().min_w_0().gap(px(10.));
        for server in [ServerRegion::Cn, ServerRegion::Intl] {
            let is_cn = server == ServerRegion::Cn;
            let allowed = idle && locked_region.is_none_or(|r| r == server);
            let mut btns = h_flex().w_full().min_w_0().gap(px(8.)).flex_wrap();
            for id in runs::choices(server) {
                let added = b.plan.iter().any(|s| s == id);
                let label = module_plan_label(id);
                if added {
                    btns = btns.child(
                        div()
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(ui::R_MD))
                            .border_1()
                            .border_color(ui::c(ui::BORDER_CARD))
                            .bg(ui::c(ui::BG_TILE))
                            .flex()
                            .items_center()
                            .text_size(px(12.))
                            .text_color(ui::c(ui::TEXT_DIM))
                            .child(format!("✓ {label}")),
                    );
                } else if allowed {
                    btns = btns.child(ui::clickable(
                        ui::btn_sm_outline(format!("+ {label}")),
                        gpui::SharedString::from(format!("plan-add-{id}")),
                        cx,
                        move |me, cx| {
                            let b = &mut me.runs.book;
                            if b.plan.iter().any(|s| s == id) {
                                return;
                            }
                            if b.plan_region().is_some_and(|r| r != server) {
                                return;
                            }
                            b.plan.push(id.into());
                            me.reset_plan_progress();
                            cx.notify();
                        },
                    ));
                } else {
                    btns = btns.child(
                        div()
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(ui::R_SM))
                            .border_1()
                            .border_color(ui::c(ui::BORDER_CARD))
                            .bg(ui::c(ui::BG_TILE))
                            .opacity(0.45)
                            .flex()
                            .items_center()
                            .text_size(px(12.))
                            .text_color(ui::c(ui::TEXT_DIM))
                            .child(format!("+ {label}")),
                    );
                }
            }
            picker = picker.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .items_center()
                            .child(ui::region_pill(is_cn))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::c(ui::TEXT_STRONG))
                                    .child(if is_cn {
                                        "国服模块（网易 · 实况足球在线）"
                                    } else {
                                        "国际服模块（Steam PC 版）"
                                    }),
                            ),
                    )
                    .child(btns),
            );
        }
        list = list.child(picker);

        if let Some(lr) = locked_region {
            list = list.child(ui::note(format!(
                "当前队列已锁定为「{}」；如需编排另一服，请先移除下方任务。",
                region_name(lr)
            )));
        }

        list = list.child(div().w_full().h(px(1.)).bg(ui::c(ui::BORDER_CARD)));

        // 当前队列
        let mut queue_box = v_flex().w_full().min_w_0().gap(px(6.));
        if b.plan.is_empty() {
            queue_box = queue_box.child(ui::note("点击上方任一模块添加至执行队列（同一队列仅限同一服务器）。"));
        } else {
            queue_box = queue_box.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::c(ui::TEXT_STRONG))
                            .child(format!("执行队列（{} 项）", b.plan.len())),
                    )
                    .when(idle, |el| {
                        el.child(ui::clickable(
                            ui::btn_sm_outline("清空队列"),
                            "clear-plan",
                            cx,
                            |me, cx| {
                                me.runs.book.plan.clear();
                                me.runs.book.cursor = 0;
                                me.runs.book.saved = 0;
                                me.runs.confirm = false;
                                me.save_book();
                                cx.notify();
                            },
                        ))
                    }),
            );
            for (i, id) in b.plan.iter().enumerate() {
                let tag = if i < b.cursor {
                    "已完成"
                } else if i == b.cursor && self.runs.queued {
                    "当前"
                } else {
                    "待执行"
                };
                let is_cn = catalog::find(id).is_some_and(|m| m.server == ServerRegion::Cn);
                queue_box = queue_box.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .min_h(px(38.))
                        .px(px(10.))
                        .py(px(5.))
                        .gap(px(8.))
                        .rounded(px(ui::R_MD))
                        .bg(ui::c(ui::BG_APP))
                        .items_center()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(22.))
                                .text_size(px(11.5))
                                .text_color(ui::c(ui::TEXT_DIM))
                                .child(format!("{:02}", i + 1)),
                        )
                        .child(ui::region_pill(is_cn))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(ui::c(ui::TEXT_STRONG))
                                .child(module_plan_label(id)),
                        )
                        .child(div().flex_shrink_0().child(ui::note(tag)))
                        .when(idle && i > 0, |el| {
                            el.child(ui::clickable(
                                ui::btn_sm_outline("上移"),
                                ("up-task", i),
                                cx,
                                move |me, cx| {
                                    let b = &mut me.runs.book;
                                    b.plan.swap(i, i - 1);
                                    me.reset_plan_progress();
                                    cx.notify();
                                },
                            ))
                        })
                        .when(idle, |el| {
                            el.child(ui::clickable(
                                ui::btn_sm_outline("移除"),
                                ("remove-task", i),
                                cx,
                                move |me, cx| {
                                    let b = &mut me.runs.book;
                                    b.plan.remove(i);
                                    me.reset_plan_progress();
                                    cx.notify();
                                },
                            ))
                        }),
                );
            }
        }
        list = list.child(queue_box);

        list = list
            .child(ui::note("周活动按游戏进度跳过已完成活动（国服含晋级之路）。其余任务沿用场次上限，未设上限时队列内跑 1 场。"))
            .child(ui::note("队列优先于模块接力；编辑顺序会重置进度，续跑从当前任务重新开始。"));

        if let Some(plan_region) = locked_region {
            let can_resume = idle && b.resumable(plan_region, checkpoint::now_unix());
            if can_resume {
                list = list.child(ui::clickable(
                    ui::btn_sm_outline(if self.runs.confirm {
                        "✓ 已确认同一账号"
                    } else {
                        "确认当前为上次账号"
                    }),
                    "same-account",
                    cx,
                    |me, cx| {
                        me.runs.confirm = !me.runs.confirm;
                        cx.notify();
                    },
                ));
            }
            if idle && !b.plan.is_empty() {
                list = list.child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(ui::clickable(
                            ui::btn_primary_sm(format!("从头执行（{}队列）", region_name(plan_region))),
                            "run-all",
                            cx,
                            |me, cx| me.start_plan(false, cx),
                        ))
                        .when(self.runs.confirm && can_resume, |el| {
                            el.child(ui::clickable(
                                ui::btn_sm_outline(format!("跳过已完成的 {} 项并继续", b.cursor)),
                                "resume-plan",
                                cx,
                                |me, cx| me.start_plan(true, cx),
                            ))
                        }),
                );
            }
        }
        list
    }

    fn check_panel(&self, cx: &Context<Self>) -> Div {
        let mut el = v_flex().w_full().min_w_0().gap(px(12.));
        if let Some((region, game, pad, ocr)) = self.runs.check {
            for (name, ready, note) in [
                (
                    format!("{}游戏窗口", region_name(region)),
                    game,
                    "请启动对应客户端",
                ),
                ("手柄后端".into(), pad, "请检查驱动或进程代理"),
                ("OCR 模型".into(), ocr, "请检查模型文件和目录权限"),
            ] {
                el = el.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(10.))
                        .items_center()
                        .child(ui::dot(ready))
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .child(div().flex_shrink_0().child(ui::note(if ready { "就绪" } else { note }))),
                );
            }
            el = el.child(
                h_flex()
                    .w_full()
                    .mt(px(10.))
                    .gap(px(8.))
                    .child(ui::clickable(
                        ui::btn_primary_sm("重新检测"),
                        "repeat-check",
                        cx,
                        move |me, cx| {
                            me.check_resources(region, cx);
                            cx.notify();
                        },
                    ))
                    .child(ui::clickable(
                        ui::btn_sm_outline("手柄与输入"),
                        "check-input",
                        cx,
                        |me, cx| {
                            me.runs.panel = None;
                            me.goto_settings_tab(2, cx);
                        },
                    )),
            );
        }
        el
    }

    pub(super) fn tools_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let Some(panel) = self.runs.panel else {
            let (_, text) = self.runs.toast.as_ref()?;
            return Some(
                div()
                    .absolute()
                    .bottom(px(24.))
                    .left(px(220.))
                    .child(ui::clickable(
                        motion::enter(
                            "summary",
                            ui::card().child(ui::note(format!("{text}    查看记录 ›"))),
                            0.,
                            6.,
                            400,
                        ),
                        "last-summary",
                        cx,
                        |me, cx| me.open_tool(Panel::History, cx),
                    ))
                    .into_any_element(),
            );
        };
        let (title, content) = match panel {
            Panel::History => ("执行记录   /   运行总结", self.history(cx)),
            Panel::Plan => ("任务编排", self.plan(cx)),
            Panel::Check => ("启动前检查", self.check_panel(cx)),
        };
        let weak = cx.weak_entity();
        let card = v_flex()
            .id("task-dialog")
            .w(px(620.))
            .max_w(gpui::relative(0.92))
            .max_h(gpui::relative(0.86))
            .p(px(20.))
            .gap(px(14.))
            .rounded(px(12.))
            .border_1()
            .border_color(ui::c(ui::BORDER_CARD))
            .bg(ui::c(ui::BG_CARD))
            .text_color(ui::c(ui::TEXT))
            .text_size(px(13.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(ui::card_title(title))
                    .child(ui::clickable(
                        ui::btn_sm_outline("关闭"),
                        "close-tools",
                        cx,
                        |me, cx| {
                            me.runs.panel = None;
                            cx.notify();
                        },
                    )),
            )
            .child(
                div()
                    .id("tools-scroll")
                    .w_full()
                    .min_h_0()
                    .max_h(px(480.))
                    .overflow_y_scrollbar()
                    .child(content),
            );
        Some(
            div()
                .id("tools-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::rgba(0x00000088))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    let _ = weak.update(cx, |me, cx| {
                        me.runs.panel = None;
                        cx.notify();
                    });
                })
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_handles_regions_settings_and_empty_results() {
        assert!(matches!(
            results("全局热键", ServerRegion::Cn)[0].target,
            Target::Page(NavMode::Settings, 0, _)
        ));
        assert!(matches!(
            results("晋级之路", ServerRegion::Intl)[0].target,
            Target::Page(NavMode::Game, 2, ServerRegion::Cn)
        ));
        assert!(matches!(
            results("xinput", ServerRegion::Cn)[0].target,
            Target::Page(NavMode::Settings, 2, _)
        ));
        assert!(results("xyz123456", ServerRegion::Cn).is_empty());
    }

    #[test]
    fn search_zhou_suggests_both_regions_with_badges() {
        let hits = results("周", ServerRegion::Intl);
        let has_cn_weekly = hits.iter().any(|h| {
            h.badge == SearchBadge::Region(ServerRegion::Cn) && h.title == "周活动"
        });
        let has_intl_weekly = hits.iter().any(|h| {
            h.badge == SearchBadge::Region(ServerRegion::Intl) && h.title == "周活动"
        });
        assert!(has_cn_weekly, "输入「周」必须联想出国服·周活动");
        assert!(has_intl_weekly, "输入「周」必须联想出国际服·周活动");
    }

    #[test]
    fn search_continuous_region_prefix_matches() {
        let cn = results("国服周活动", ServerRegion::Intl);
        assert!(matches!(
            cn.first().map(|h| h.target),
            Some(Target::Page(NavMode::Game, 2, ServerRegion::Cn))
        ));
        let intl = results("国际服我的联赛", ServerRegion::Cn);
        assert!(matches!(
            intl.first().map(|h| h.target),
            Some(Target::Page(NavMode::Game, 1, ServerRegion::Intl))
        ));
    }
}
