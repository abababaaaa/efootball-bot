//! Local run history and explicit, same-region task plans. No input or OCR dumps.
use super::*;
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Panel {
    History,
    Plan,
    Check,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub(super) enum End {
    Live,
    Complete,
    Manual,
    Interrupted,
}
impl End {
    pub fn label(self) -> &'static str {
        match self {
            Self::Live => "进行中",
            Self::Complete => "已完成",
            Self::Manual => "手动停止",
            Self::Interrupted => "已中断",
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    pub module: String,
    pub at: u64,
    pub seconds: u64,
    pub matches: u64,
    pub key: u64,
    pub maxed: u64,
    pub skipped: u64,
    pub errors: u64,
    pub end: End,
    pub reason: String,
    pub base: u64,
    pub step: String,
}
impl Record {
    pub fn summary(&self) -> String {
        format!(
            "{} 场  ·  {}:{:02}:{:02}  ·  异常 {} 次",
            self.matches,
            self.seconds / 3600,
            self.seconds / 60 % 60,
            self.seconds % 60,
            self.errors
        )
    }
}

pub(super) fn choices(region: ServerRegion) -> [&'static str; 3] {
    match region {
        ServerRegion::Cn => [ids::CN_MY_LEAGUE, ids::CN_WEEKLY, ids::CN_DAILY],
        ServerRegion::Intl => [ids::INTL_LEAGUE, ids::INTL_WEEKLY, ids::INTL_LADDER],
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Book {
    #[serde(default)]
    pub steam_user: Option<u32>,
    pub records: Vec<Record>,
    pub plan: Vec<String>,
    pub cursor: usize,
    pub saved: u64,
}
impl Book {
    pub fn plan_region(&self) -> Option<ServerRegion> {
        self.plan
            .first()
            .and_then(|id| catalog::find(id).map(|m| m.server))
    }
    fn valid(&self, region: ServerRegion) -> bool {
        !self.plan.is_empty()
            && self.plan.len() <= 3
            && self.plan.iter().enumerate().all(|(i, id)| {
                choices(region).contains(&id.as_str()) && !self.plan[..i].contains(id)
            })
    }
    pub fn resumable(&self, region: ServerRegion, now: u64) -> bool {
        self.valid(region)
            && self.cursor > 0
            && self.cursor < self.plan.len()
            && self.saved <= now
            && now - self.saved < 86400
    }
    fn recover(&mut self) {
        self.records.truncate(80);
        if !self.valid(ServerRegion::Cn) && !self.valid(ServerRegion::Intl) {
            self.plan.clear();
        }
        if self.cursor > self.plan.len() {
            self.cursor = 0;
        }
        for r in &mut self.records {
            if r.end == End::Live {
                r.end = End::Interrupted;
                r.reason = "上次会话未正常结束，以下为最后保存的进度".into();
                r.errors = r.errors.saturating_add(1);
            }
        }
    }
    fn finish(&mut self, end: End, reason: &str, queued: bool, now: u64) -> bool {
        let Some(r) = self.records.first_mut().filter(|r| r.end == End::Live) else {
            return false;
        };
        r.end = end;
        r.reason = reason.chars().take(220).collect();
        if end == End::Interrupted && r.errors == 0 {
            r.errors = 1;
        }
        if queued && end == End::Complete && self.plan.get(self.cursor) == Some(&r.module) {
            self.cursor += 1;
            self.saved = now;
            return self.cursor < self.plan.len();
        }
        false
    }
}

pub(super) struct Pending {
    id: String,
    resume: bool,
    requested: Instant,
    launched: Option<Instant>,
}
#[derive(Default)]
pub(super) struct Runs {
    pub book: Book,
    pub panel: Option<Panel>,
    pub expanded: Option<usize>,
    pub queued: bool,
    pub pending: Option<Pending>,
    pub focus_search: bool,
    pub toast: Option<(Instant, String)>,
    pub check: Option<(ServerRegion, bool, bool, bool)>,
    pub maxed: u64,
    pub skipped: u64,
    pub previous_page: Option<usize>,
    pub target_matches: u64,
    pub tab_marker: Option<(gpui::Pixels, gpui::Pixels)>,
    pub search_open: bool,
    pub search_index: usize,
    pub search_bounds: Option<(gpui::Pixels, gpui::Pixels)>,
    pub clear_search_input: bool,
    pub blur_search: bool,
    pub search_scroll: gpui::ScrollHandle,
    pub direction: f32,
    last_save: Option<Instant>,
}
impl Runs {
    pub fn load(exe: &std::path::Path) -> Self {
        let file = AppConfig::config_path(exe).with_file_name("runs.json");
        let mut book: Book = std::fs::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        book.recover();
        Self {
            book,
            ..Default::default()
        }
    }
    pub fn live(&self) -> bool {
        self.book
            .records
            .first()
            .is_some_and(|r| r.end == End::Live)
    }
}

impl ConsoleApp {
    pub(super) fn close_search(&mut self) {
        self.runs.search_open = false;
        self.runs.focus_search = false;
        self.runs.blur_search = true;
    }
    pub(super) fn reset_plan_progress(&mut self) {
        self.runs.book.cursor = 0;
        self.runs.book.saved = 0;
        self.save_book();
    }
    pub(super) fn save_book(&mut self) {
        let path = self.data_dir().join("runs.json");
        let tmp = path.with_extension("json.tmp");
        self.runs.last_save = Some(Instant::now());
        let save = || -> std::io::Result<()> {
            std::fs::create_dir_all(self.data_dir())?;
            std::fs::write(&tmp, serde_json::to_vec(&self.runs.book)?)?;
            std::fs::rename(&tmp, &path)
        };
        if let Err(e) = save() {
            self.log(format!("[Warn] 执行记录保存失败：{e}"));
        }
    }
    pub(super) fn begin_record(&mut self) {
        let book = &mut self.runs.book;
        let step = if self.runs.queued {
            format!("队列 {}/{}", book.cursor + 1, book.plan.len())
        } else {
            String::new()
        };
        book.records.insert(
            0,
            Record {
                module: self.session_module_id.clone(),
                at: checkpoint::now_unix(),
                seconds: 0,
                matches: 0,
                key: 0,
                maxed: 0,
                skipped: 0,
                errors: 0,
                end: End::Live,
                reason: String::new(),
                base: self.checkpoint_base_matches,
                step,
            },
        );
        book.records.truncate(80);
        self.runs.expanded = None;
        self.runs.maxed = 0;
        self.runs.skipped = 0;
        self.runs.toast = None;
        self.save_book();
    }
    pub(super) fn record_stats(&mut self) {
        if !self.runs.live() {
            return;
        }
        let r = &mut self.runs.book.records[0];
        let dirty = (r.matches, r.key, r.maxed, r.skipped)
            != (
                self.engine_matches,
                self.engine_key_matches,
                self.runs.maxed,
                self.runs.skipped,
            );
        r.matches = self.engine_matches;
        r.key = self.engine_key_matches;
        r.maxed = self.runs.maxed;
        r.skipped = self.runs.skipped;
        r.seconds = self.engine_elapsed;
        if dirty
            || self
                .runs
                .last_save
                .is_none_or(|t| t.elapsed().as_secs() >= 30)
        {
            self.save_book();
        }
    }
    pub(super) fn finish_record(&mut self, end: End, reason: &str) -> bool {
        if !self.runs.live() {
            return false;
        }
        let next = self
            .runs
            .book
            .finish(end, reason, self.runs.queued, checkpoint::now_unix());
        self.runs.queued = next;
        let r = &self.runs.book.records[0];
        let summary = format!("{}  ·  {}", end.label(), r.summary());
        self.log(format!("[Info] 运行总结  {summary}"));
        self.runs.toast = Some((Instant::now(), summary));
        self.save_book();
        next
    }
    pub(super) fn schedule(&mut self, id: &str, resume: bool, cx: &mut Context<Self>) {
        if self.runs.pending.is_some() || !self.runtime.snapshot().state.can_start() || self.exiting
        {
            return;
        }
        self.runs.pending = Some(Pending {
            id: id.to_owned(),
            resume,
            requested: Instant::now(),
            launched: None,
        });
        cx.notify();
    }
    pub(super) fn start_plan(&mut self, resume: bool, cx: &mut Context<Self>) {
        if self.runs.pending.is_some() || !self.runtime.snapshot().state.can_start() {
            return;
        }
        let b = &mut self.runs.book;
        let Some(plan_region) = b.plan_region() else {
            return;
        };
        if !b.valid(plan_region) {
            return;
        }
        if resume {
            if !b.resumable(plan_region, checkpoint::now_unix()) {
                return;
            }
        } else {
            b.steam_user = if plan_region == ServerRegion::Intl {
                bot_sys::steam_input::active_user()
            } else { None };
            b.cursor = 0;
            b.saved = 0;
        }
        self.runs.panel = None;
        self.runs.queued = true;
        self.save_book();
        self.next_task(cx);
    }
    pub(super) fn next_task(&mut self, cx: &mut Context<Self>) {
        let b = &self.runs.book;
        let Some(id) = b.plan.get(b.cursor).cloned() else {
            self.runs.queued = false;
            return;
        };
        self.select_module(&id);
        self.goto(NavMode::Game, cx);
        self.schedule(&id, false, cx);
    }
    pub(super) fn check_resources(&mut self, region: ServerRegion, cx: &Context<Self>) {
        self.env = probe_env();
        let pad = match self.cfg(cx).Pad.Backend {
            bot_core::config::PadBackendKind::XInputProxy => {
                if region == ServerRegion::Cn {
                    self.env.proxy_cn
                } else {
                    self.env.proxy_intl
                }
            }
            _ => self.env.pad_ready,
        };
        let game = find_game_window_for(Some(region)).is_some();
        self.runs.check = Some((region, game, pad, self.env.ocr_ready));
    }
    pub(super) fn poll_start(&mut self, cx: &mut Context<Self>) {
        let Some(mut p) = self.runs.pending.take() else {
            return;
        };
        let Some(module) = catalog::find(&p.id) else {
            self.runs.queued = false;
            return;
        };
        let region = module.server;
        if p.requested.elapsed().as_millis() < 100 {
            self.runs.pending = Some(p);
            return;
        }
        if let Some(t) = p.launched {
            if t.elapsed().as_secs() < 10 && find_game_window_for(Some(region)).is_none() {
                self.runs.pending = Some(p);
                return;
            }
        }
        self.check_resources(region, cx);
        let (_, game, pad, ocr) = self.runs.check.unwrap();
        let status = |ready| if ready { "就绪" } else { "未就绪" };
        self.log(format!(
            "[Info] 启动检查 · 游戏 {} · 手柄 {} · OCR {}",
            status(game),
            status(pad),
            status(ocr)
        ));
        let cfg = self.cfg(cx);
        let proxy = cfg.Pad.Backend == bot_core::config::PadBackendKind::XInputProxy;
        if !ocr || (!pad && !proxy && !cfg.DryRun) {
            self.runs.panel = Some(Panel::Check);
        } else if !game
            && (pad || !proxy)
            && p.launched.is_none()
            && cfg.AutoLaunchGame
            && find_game_window_for(None).is_none()
        {
            self.select_module(&p.id);
            self.prematch_launch_game(cx);
            p.launched = Some(Instant::now());
            self.runs.pending = Some(p);
            cx.notify();
            return;
        } else {
            self.start_module_inner(&p.id, p.resume, cx);
        }
        if !self.runs.live() {
            self.runs.queued = false;
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn book() -> Book {
        Book {
            plan: vec![ids::CN_MY_LEAGUE.into(), ids::CN_WEEKLY.into()],
            records: vec![Record {
                module: ids::CN_MY_LEAGUE.into(),
                at: 1,
                seconds: 60,
                matches: 2,
                key: 1,
                maxed: 0,
                skipped: 0,
                errors: 0,
                end: End::Live,
                reason: String::new(),
                base: 0,
                step: String::new(),
            }],
            ..Book::default()
        }
    }
    #[test]
    fn completion_is_idempotent_and_region_scoped() {
        let mut b = book();
        assert!(b.finish(End::Complete, "完成", true, 100));
        assert!(!b.finish(End::Complete, "重复", true, 101));
        assert_eq!(b.cursor, 1);
        assert!(b.resumable(ServerRegion::Cn, 101));
        assert!(!b.resumable(ServerRegion::Intl, 101));
        assert!(!b.resumable(ServerRegion::Cn, 86500));
        assert!(!b.resumable(ServerRegion::Cn, 99));
    }
    #[test]
    fn interruption_never_advances() {
        for end in [End::Manual, End::Interrupted] {
            let mut b = book();
            assert!(!b.finish(end, "停止", true, 100));
            assert_eq!(b.cursor, 0);
        }
    }
    #[test]
    fn crash_preserves_progress_and_rejects_unsafe_plan() {
        let mut b = book();
        b.plan.push(ids::CN_GIFT_CODE.into());
        let mut b: Book = serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap();
        b.recover();
        assert!(b.plan.is_empty());
        assert_eq!(b.records[0].matches, 2);
        assert_eq!(b.records[0].end, End::Interrupted);
    }
}
