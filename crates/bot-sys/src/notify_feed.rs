//! 事件推送层 —— 在 [`crate::notify`]（到达层）之上做分类、合并节流与每日配额。
//!
//! 对应 C# `Core/System/WeChatFeed.cs`（247 行）。免费推送渠道（Server酱免费版
//! 每天 5 条）经不起每事件一条，所以必须收敛：
//!
//! - **合并窗口**：同类事件在 `MergeMinutes` 内只推第一条，其余并成「另有 N 起」；
//! - **每日配额**：按日期滚动，超过 `DailySendLimit` 只记一条本地警告，次日自动恢复；
//! - **运行摘要**：按 `SummaryIntervalMinutes` 定时推一条（只在会话期间）。
//!
//! ## 为什么这里不发网络请求
//!
//! C# 版把「攒事件」和「真的发」揉在一起，用静态 `SendHook` 才能在单测里拦截。
//! 这里改成**纯状态机**：所有 `pub fn` 只返回 [`Outgoing`]，发不发、什么时候发、
//! 在哪个线程发，全由调用方决定。好处是这一整层可以零网络、零时钟依赖地单测，
//! 而网络失败也天然不会污染状态机。
//!
//! 时间不从系统读，全部由调用方传 [`Moment`] 进来 —— 单测要造「隔了 5 分钟」
//! 这样的场景，读真时钟就没法测了。

use crate::notify::{NotifyKind, Target};

/// 一次事件的时间点。`ms` 是任意单调毫秒（只用来算间隔），
/// `day` 是本地日序号（只用来判「跨天重置配额」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    pub ms: u64,
    pub day: u32,
}

impl Moment {
    pub fn new(ms: u64, day: u32) -> Self {
        Self { ms, day }
    }
}

/// 一条待发送的消息。调用方拿到后丢后台线程走 `notify::send`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub kind: NotifyKind,
    pub title: String,
    pub body: String,
}

/// 同类事件的累计状态。
#[derive(Debug, Clone, Default)]
struct KindState {
    title: String,
    last_sent_ms: Option<u64>,
    pending: u32,
    last_detail: Option<String>,
}

/// 事件推送状态机。
#[derive(Debug, Clone)]
pub struct Feed {
    target: Target,
    merge_ms: u64,
    daily_limit: i32,
    summary_interval_ms: u64,
    states: Vec<(NotifyKind, KindState)>,
    last_summary_ms: Option<u64>,
    quota_day: u32,
    sent_today: i32,
    quota_warned: bool,
    /// 「已达今日上限」这条提示是否还没被调用方取走。取走一次就清掉，
    /// 避免每次心跳都往日志里刷同一句话。
    quota_warn_pending: bool,
    active: bool,
}

impl Feed {
    /// `merge_minutes` / `summary_interval_minutes` 用分钟（与配置同单位），
    /// 负值一律按 0 处理（0 = 不合并 / 不摘要）。
    pub fn new(target: Target, merge_minutes: i32, daily_limit: i32, summary_interval_minutes: i32) -> Self {
        Self {
            target,
            merge_ms: merge_minutes.max(0) as u64 * 60_000,
            daily_limit,
            summary_interval_ms: summary_interval_minutes.max(0) as u64 * 60_000,
            states: Vec::new(),
            last_summary_ms: None,
            quota_day: 0,
            sent_today: 0,
            quota_warned: false,
            quota_warn_pending: false,
            active: false,
        }
    }

    /// 引擎会话开始。会清空积压（上一次会话的残留没有推送价值）并把摘要计时归零。
    pub fn session_start(&mut self, now: Moment) {
        self.active = true;
        self.states.clear();
        self.last_summary_ms = Some(now.ms);
    }

    /// 引擎会话结束。积压直接丢弃 —— 停止摘要本身已带总场次与满级计数，
    /// 明细没有增量价值，还会在用户已经关掉程序后再炸一串推送。
    pub fn session_stop(&mut self) {
        self.active = false;
        self.states.clear();
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 本次会话使用的投递参数。发送线程需要完整的一份 `Target`，
    /// 而状态机只存了引用，所以这里给一个克隆出口。
    pub fn target(&self) -> &Target {
        &self.target
    }

    /// 一场比赛完成。
    pub fn match_done(&mut self, now: Moment, module: &str, key_match: bool, total: u64, key_total: u64) -> Option<Outgoing> {
        let detail = if key_match {
            format!("第 {total} 场（关键 {key_total}）")
        } else {
            format!("第 {total} 场")
        };
        self.enqueue(now, NotifyKind::MatchDone, &format!("⚽ 比赛完成 · {module}"), detail)
    }

    /// 检出满级球员。
    pub fn max_level(&mut self, now: Moment, detail: &str, total: u64) -> Option<Outgoing> {
        self.enqueue(now, NotifyKind::MaxLevel, "★ 球员满级", format!("{detail} · 累计 {total}"))
    }

    /// 错误立即推（不合并），警告走合并窗口。
    ///
    /// 这里只看 `on_warn_log` 一个开关 —— C# 版把 `Error` 和 `Warn` 都映射到
    /// `OnWarnLog`（配置文件里没有独立的「错误推送」开关），保持一致。
    pub fn log_line(&mut self, now: Moment, msg: &str, is_error: bool) -> Option<Outgoing> {
        let detail = truncate(msg, 200);
        if is_error {
            self.send_now(now, NotifyKind::Warn, "‼ 挂机错误", detail)
        } else {
            self.enqueue(now, NotifyKind::Warn, "⚠ 挂机警告", detail)
        }
    }

    /// 定时入口（建议 20 秒一拍）：把到期的合并积压推出去，再看摘要是否到期。
    ///
    /// `summary_body` 是闭包产生的最新会话摘要；`None` 表示当前取不到（比如还没开跑）。
    pub fn flush_due(&mut self, now: Moment, summary_body: Option<&str>) -> Vec<Outgoing> {
        let mut out = Vec::new();
        if !self.active {
            return out;
        }

        // 先把到期的积压发掉。注意这里改的是 `self.states`，
        // 所以先取出要发的快照再发，避免同时借 self 的两个字段。
        let mut due: Vec<(NotifyKind, String, String)> = Vec::new();
        for (kind, st) in self.states.iter_mut() {
            if st.pending == 0 {
                continue;
            }
            if let Some(last) = st.last_sent_ms {
                if now.ms.saturating_sub(last) < self.merge_ms {
                    continue;
                }
            }
            let latest = st.last_detail.clone().unwrap_or_default();
            let body = format!("最新：{latest}\n（合并推送：另有 {} 起同类）", st.pending);
            st.pending = 0;
            st.last_detail = None;
            st.last_sent_ms = Some(now.ms);
            due.push((*kind, st.title.clone(), body));
        }
        for (kind, title, body) in due {
            if self.try_consume_quota(now) {
                out.push(Outgoing { kind, title, body });
            }
        }

        // 运行摘要
        let want_summary = self.summary_interval_ms > 0 && self.target.is_enabled(NotifyKind::Summary);
        if let (true, Some(body)) = (want_summary, summary_body) {
            let due = match self.last_summary_ms {
                None => true,
                Some(last) => now.ms.saturating_sub(last) >= self.summary_interval_ms,
            };
            if due {
                self.last_summary_ms = Some(now.ms);
                if self.try_consume_quota(now) {
                    out.push(Outgoing {
                        kind: NotifyKind::Summary,
                        title: "📊 挂机运行摘要".to_string(),
                        body: body.to_string(),
                    });
                }
            }
        }
        out
    }

    /// 今日已发条数（`--notify-selftest` 与界面诊断用）。
    pub fn sent_today(&self) -> i32 {
        self.sent_today
    }

    // ---- 内部 ----

    /// 发送前置：URL 已配、该类开关开。配额在真正发送时再计。
    fn precheck(&self, kind: NotifyKind) -> bool {
        !self.target.url.trim().is_empty() && self.target.is_enabled(kind)
    }

    fn state(&mut self, kind: NotifyKind, title: &str) -> &mut KindState {
        let pos = self.states.iter().position(|(k, _)| *k == kind);
        let ix = match pos {
            Some(ix) => ix,
            None => {
                self.states.push((kind, KindState::default()));
                self.states.len() - 1
            }
        };
        let st = &mut self.states[ix].1;
        st.title = title.to_string();
        st
    }

    fn enqueue(&mut self, now: Moment, kind: NotifyKind, title: &str, detail: String) -> Option<Outgoing> {
        if !self.active || !self.precheck(kind) {
            return None;
        }
        let within = {
            let st = self.state(kind, title);
            match st.last_sent_ms {
                Some(last) => now.ms.saturating_sub(last) < self.merge_ms,
                None => false,
            }
        };
        if within {
            let st = self.state(kind, title);
            st.pending += 1;
            st.last_detail = Some(detail);
            return None;
        }
        // 窗口已过：把积压的同类并进这一条，然后清空。
        let pending = {
            let st = self.state(kind, title);
            let p = st.pending;
            st.pending = 0;
            st.last_detail = None;
            st.last_sent_ms = Some(now.ms);
            p
        };
        let body = if pending > 0 {
            format!("{detail}\n（另有 {pending} 起同类未单独推送）")
        } else {
            detail
        };
        if !self.try_consume_quota(now) {
            return None;
        }
        Some(Outgoing { kind, title: title.to_string(), body })
    }

    fn send_now(&mut self, now: Moment, kind: NotifyKind, title: &str, detail: String) -> Option<Outgoing> {
        if !self.active || !self.precheck(kind) {
            return None;
        }
        {
            let st = self.state(kind, title);
            st.last_sent_ms = Some(now.ms);
        }
        if !self.try_consume_quota(now) {
            return None;
        }
        Some(Outgoing { kind, title: title.to_string(), body: detail })
    }

    /// 配额检查。`daily_limit <= 0` 表示不限。
    /// 超限只在**首次**触发时让调用方记一条警告（C# 版同样语义），之后静默丢弃。
    fn try_consume_quota(&mut self, now: Moment) -> bool {
        if self.quota_day != now.day {
            self.quota_day = now.day;
            self.sent_today = 0;
            self.quota_warned = false;
        }
        if self.daily_limit > 0 && self.sent_today >= self.daily_limit {
            if !self.quota_warned {
                self.quota_warned = true;
                self.quota_warn_pending = true;
            }
            return false;
        }
        if self.daily_limit > 0 {
            self.sent_today += 1;
        }
        true
    }

    /// 取走「配额刚耗尽」的提示（只返回一次）。调用方拿到就写一条日志。
    pub fn take_quota_warning(&mut self) -> Option<String> {
        if !self.quota_warn_pending {
            return None;
        }
        self.quota_warn_pending = false;
        Some(format!(
            "推送已达今日上限（{} 条），后续事件只记日志，明日自动恢复",
            self.daily_limit
        ))
    }

    /// 配额是否刚刚耗尽（供调用方决定要不要写那条「已达今日上限」的日志）。
    pub fn quota_exhausted_now(&self) -> bool {
        self.daily_limit > 0 && self.quota_warned && self.sent_today >= self.daily_limit
    }
}

fn truncate(msg: &str, max: usize) -> String {
    let flat: String = msg.chars().map(|c| if c == '\r' || c == '\n' { ' ' } else { c }).collect();
    let t = flat.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    let mut s: String = t.chars().take(max).collect();
    s.push('…');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(url: &str) -> Target {
        Target {
            url: url.to_string(),
            instance: String::new(),
            on_stop: true,
            on_error: true,
            on_match_done: true,
            on_max_level: true,
            on_warn_log: true,
            on_running_summary: true,
        }
    }

    fn t(secs: u64) -> Moment {
        Moment::new(secs * 1000, 1)
    }

    #[test]
    fn no_url_means_silence() {
        let mut f = Feed::new(target(""), 5, 50, 60);
        f.session_start(t(0));
        assert!(f.match_done(t(0), "我的联赛", false, 1, 0).is_none());
    }

    #[test]
    fn disabled_kind_is_skipped() {
        let mut tg = target("https://example.com/hook");
        tg.on_match_done = false;
        let mut f = Feed::new(tg, 5, 50, 60);
        f.session_start(t(0));
        assert!(f.match_done(t(0), "我的联赛", false, 1, 0).is_none());
    }

    #[test]
    fn first_event_sends_immediately() {
        let mut f = Feed::new(target("https://example.com/hook"), 5, 50, 60);
        f.session_start(t(0));
        let out = f.match_done(t(10), "我的联赛", true, 3, 1);
        let got = out.expect("首条应立刻发");
        assert_eq!(got.kind, NotifyKind::MatchDone);
        assert_eq!(got.title, "⚽ 比赛完成 · 我的联赛");
        assert_eq!(got.body, "第 3 场（关键 1）");
    }

    #[test]
    fn same_kind_inside_window_merges() {
        let mut f = Feed::new(target("https://example.com/hook"), 5, 50, 60);
        f.session_start(t(0));
        assert!(f.match_done(t(10), "我的联赛", false, 1, 0).is_some());
        // 5 分钟窗口内再来两场：不发，只记 pending
        assert!(f.match_done(t(20), "我的联赛", false, 2, 0).is_none());
        assert!(f.match_done(t(30), "我的联赛", false, 3, 0).is_none());
        // 窗口过后再来一场：并成一条
        let out = f.match_done(t(400), "我的联赛", false, 4, 0).expect("窗口过后应发");
        assert_eq!(out.body, "第 4 场\n（另有 2 起同类未单独推送）");
    }

    #[test]
    fn flush_sends_backlog_after_window() {
        let mut f = Feed::new(target("https://example.com/hook"), 5, 50, 60);
        f.session_start(t(0));
        assert!(f.match_done(t(10), "我的联赛", false, 1, 0).is_some());
        assert!(f.match_done(t(20), "我的联赛", false, 2, 0).is_none());
        // 窗口内 flush：不该发
        assert!(f.flush_due(t(30), None).is_empty());
        // 窗口过后 flush：发合并条
        let out = f.flush_due(t(400), None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].body, "最新：第 2 场\n（合并推送：另有 1 起同类）");
    }

    #[test]
    fn error_bypasses_merge_window() {
        let mut f = Feed::new(target("https://example.com/hook"), 30, 50, 60);
        f.session_start(t(0));
        assert!(f.log_line(t(10), "第一起警告", false).is_some());
        // 错误立即推，不等窗口
        let err = f.log_line(t(11), "崩了", true).expect("错误应立刻发");
        assert_eq!(err.title, "‼ 挂机错误");
        assert_eq!(err.body, "崩了");
    }

    #[test]
    fn warnings_are_truncated_and_flattened() {
        let mut f = Feed::new(target("https://example.com/hook"), 0, 50, 60);
        f.session_start(t(0));
        let long = format!("第一行\n第二行\r\n{}", "x".repeat(300));
        let out = f.log_line(t(10), &long, true).expect("应发出");
        assert!(!out.body.contains('\n'));
        assert!(out.body.ends_with('…'));
        assert_eq!(out.body.chars().count(), 201);
    }

    #[test]
    fn daily_quota_stops_after_limit() {
        let mut f = Feed::new(target("https://example.com/hook"), 0, 2, 0);
        f.session_start(t(0));
        assert!(f.match_done(t(10), "A", false, 1, 0).is_some());
        assert!(f.max_level(t(11), "第 1/11 位", 1).is_some());
        // 第三条被配额拦住
        assert!(f.match_done(t(12), "A", false, 2, 0).is_none());
        assert_eq!(f.sent_today(), 2);
        assert!(f.quota_exhausted_now());
    }

    #[test]
    fn quota_resets_on_new_day() {
        let mut f = Feed::new(target("https://example.com/hook"), 0, 1, 0);
        f.session_start(t(0));
        assert!(f.match_done(t(10), "A", false, 1, 0).is_some());
        assert!(f.match_done(t(11), "A", false, 2, 0).is_none());
        // 换日：配额恢复
        let next_day = Moment::new(20_000, 2);
        assert!(f.match_done(next_day, "A", false, 3, 0).is_some());
        assert_eq!(f.sent_today(), 1);
    }

    #[test]
    fn zero_limit_means_unlimited() {
        let mut f = Feed::new(target("https://example.com/hook"), 0, 0, 0);
        f.session_start(t(0));
        for i in 0..20 {
            assert!(f.match_done(t(10 + i), "A", false, i, 0).is_some());
        }
    }

    #[test]
    fn summary_fires_on_interval_only_when_enabled() {
        let mut f = Feed::new(target("https://example.com/hook"), 5, 50, 60);
        f.session_start(t(0));
        // 未到间隔
        assert!(f.flush_due(t(30), Some("跑得好")).is_empty());
        // 到间隔
        let out = f.flush_due(t(3700), Some("跑得好"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, NotifyKind::Summary);
        assert_eq!(out[0].body, "跑得好");
        // 刚发过，不再发
        assert!(f.flush_due(t(3800), Some("跑得好")).is_empty());
    }

    #[test]
    fn summary_disabled_or_zero_interval_never_fires() {
        let mut tg = target("https://example.com/hook");
        tg.on_running_summary = false;
        let mut f = Feed::new(tg, 5, 50, 60);
        f.session_start(t(0));
        assert!(f.flush_due(t(3700), Some("跑得好")).is_empty());

        let mut f2 = Feed::new(target("https://example.com/hook"), 5, 50, 0);
        f2.session_start(t(0));
        assert!(f2.flush_due(t(3700), Some("跑得好")).is_empty());
    }

    #[test]
    fn session_stop_drops_backlog() {
        let mut f = Feed::new(target("https://example.com/hook"), 5, 50, 60);
        f.session_start(t(0));
        assert!(f.match_done(t(10), "A", false, 1, 0).is_some());
        assert!(f.match_done(t(12), "A", false, 2, 0).is_none());
        f.session_stop();
        assert!(!f.is_active());
        assert!(f.flush_due(t(400), Some("摘要")).is_empty());
    }

    #[test]
    fn inactive_feed_emits_nothing() {
        let mut f = Feed::new(target("https://example.com/hook"), 5, 50, 60);
        // 没 session_start
        assert!(f.match_done(t(10), "A", false, 1, 0).is_none());
        assert!(f.log_line(t(11), "x", true).is_none());
        assert!(f.flush_due(t(400), Some("摘要")).is_empty());
    }
}
