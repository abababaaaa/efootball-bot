//! 把 `bot_modules::Scenario` 适配成引擎的 `bot_engine::ModuleBrain`。
//!
//! ## 为什么需要这一层
//!
//! 两个 trait 描述同一件事，但**故意不合并**：
//!
//! | | `bot_engine::ModuleBrain` | `bot_modules::Scenario` |
//! |---|---|---|
//! | 定义位置 | 引擎 crate | 模块 crate |
//! | 参数类型 | `ModuleFrame`（引擎自己的 OCR 快照） | `ModuleContext`（模块自己的） |
//! | 依赖 | 不依赖任何模块 | 依赖 `bot-core`/`bot-engine`/`bot-vision` |
//!
//! 如果让引擎直接依赖 `bot-modules`，引擎就会拖进整套业务（10 个场景、词表、页面规则），
//! 引擎单测也得加载它们。所以引擎只认自己的窄契约，适配器放在应用层（这里）。
//!
//! ## 转换要点
//!
//! - `ModuleFrame` 的 OCR 是 `bot_engine::OcrSnapshot`（中性结构）
//! - `ModuleContext` 的 OCR 是 `bot_vision::OcrResult`（带行合并/查询能力）
//! - 这里做一次转换：中性结构 → 带能力的结构
//! - 配置从 `AppConfig` 拍快照传进去（模块只读）

use bot_core::config::{AppConfig, MatchLimits};
use bot_engine::{ActionKind, ModuleBrain, ModuleFrame, ModuleStep, OcrSnapshot};
use bot_modules::{ModuleConfig, ModuleContext, Scenario, StepOutcome};
use bot_vision::{OcrResult, OcrWord};

/// 把中性 OCR 快照转成 `OcrResult`（模块需要查询能力）。
///
/// 对外公开：引擎层的「掉线重连弹窗」识别跑在 `RealIo` 里，它手里只有引擎的
/// `OcrSnapshot`，也想借用同一套转换 —— 两处各自写一份很容易在字段含义上分叉
/// （`OcrWord.x/y` 是中心坐标，手写时最常写成左上角）。
pub fn snapshot_to_ocr(snap: &OcrSnapshot) -> OcrResult {
    OcrResult {
        words: snap
            .words
            .iter()
            .map(|w| OcrWord::new(w.text.clone(), w.x, w.y, w.w, w.h))
            .collect(),
        width: snap.width,
        height: snap.height,
    }
}

/// 从完整配置里取出当前模块的配置快照。
///
/// **按模块分流**：正式版里每个模块读的是自己那一段配置
/// （`cfg.Weekly.*` / `cfg.MyLeague.*` / `cfg.AiLadder.*`），不是共用一份。
/// 早先这里所有模块都灌 `MyLeague`，结果是「周活动的赛事等级永远是空串、
/// 停止场次跟着我的联赛走」——用户改了周活动设置却完全没生效。
fn module_config(cfg: &AppConfig, module_id: &str) -> ModuleConfig {
    use bot_core::catalog::ids;

    let limits = cfg.match_limits(module_id);
    let mut mc = ModuleConfig {
        stop_after_matches: limits.matches,
        stop_after_key_matches: limits.key_matches,
        stop_at_division: 0,
        difficulty: cfg.MyLeague.Difficulty.clone(),
        event_level: String::new(),
        auto_swap_every_matches: if cfg.MyLeague.AutoSwapMaxLevel {
            cfg.MyLeague.AutoSwapEveryMatches.max(0) as u64
        } else {
            0
        },
        after_complete_module: String::new(),
        buy_exp_boost: cfg.MyLeague.BuyExpBoost,
        exp_boost_level: cfg.MyLeague.ExpBoostLevel.clone(),
        buy_coach_boost: cfg.MyLeague.BuyCoachBoost,
        buy_condition_boost: cfg.MyLeague.BuyConditionBoost,
        condition_level: cfg.MyLeague.ConditionLevel.clone(),
        auto_advance_post_match: cfg.PostMatchActivity.AutoAdvanceWeeklyTasks,
        only_key_matches: cfg.MyLeague.OnlyKeyMatches,
        skip_normal_match_delay_s: cfg.MyLeague.SkipNormalMatchDelaySeconds.max(0) as u64,
        stud_buy_gk: cfg.StudTraining.BuyGoalkeeperCount.max(0) as u32,
        stud_buy_outfield: cfg.StudTraining.BuyOutfieldCount.max(0) as u32,
        stud_skill_cards: cfg.StudTraining.SkillCardCount.clamp(1, 5) as u32,
        stud_skill_all: cfg.StudTraining.SkillCardAll,
        stud_train_gk: cfg.StudTraining.TrainGoalkeepers,
        gift_codes: Vec::new(),
    };

    match module_id {
        ids::INTL_SWAP_TEST | ids::CN_SWAP_TEST => {
            mc.buy_exp_boost = false;
            mc.buy_coach_boost = false;
            mc.buy_condition_boost = false;
            mc.only_key_matches = false;
        }
        ids::INTL_WEEKLY => {
            mc.event_level = cfg.Weekly.EventLevel.clone();
            mc.auto_swap_every_matches = 0;
            mc.after_complete_module = cfg.Weekly.AfterCompleteModule.clone();
            mc.only_key_matches = false;
        }
        ids::INTL_LADDER => {
            mc.stop_at_division = cfg.AiLadder.StopAtDivision;
            mc.auto_swap_every_matches = 0;
            mc.only_key_matches = false;
        }
        ids::CN_WEEKLY => {
            // 国服周活动的难度/等级与「我的联赛」是两套设置，不能互灌。
            mc.difficulty = cfg.CnWeekly.Difficulty.clone();
            mc.auto_swap_every_matches = 0;
            mc.after_complete_module = cfg.CnWeekly.AfterCompleteModule.clone();
            mc.only_key_matches = false;
        }
        ids::CN_MY_LEAGUE => {
            mc.difficulty = cfg.CnMyLeague.Difficulty.clone();
            mc.auto_swap_every_matches = if cfg.CnMyLeague.AutoSwapMaxLevel { cfg.CnMyLeague.AutoSwapEveryMatches.max(1) as _ } else { 0 };
            mc.buy_exp_boost = cfg.CnMyLeague.BuyExpBoost;
            mc.exp_boost_level = cfg.CnMyLeague.ExpBoostLevel.clone();
            mc.buy_coach_boost = cfg.CnMyLeague.BuyCoachBoost;
            mc.buy_condition_boost = cfg.CnMyLeague.BuyConditionBoost;
            mc.condition_level = cfg.CnMyLeague.ConditionLevel.clone();
            mc.only_key_matches = cfg.CnMyLeague.OnlyKeyMatches;
            mc.skip_normal_match_delay_s = cfg.CnMyLeague.SkipNormalMatchDelaySeconds.max(0) as u64;
        }
        ids::CN_GIFT_CODE => {
            mc.auto_swap_every_matches = 0;
            mc.only_key_matches = false;
            // 已经被用过的礼包码即使仍然勾选，下次也不再输入游戏。
            let redeemed: std::collections::HashSet<String> = cfg
                .CnGiftCode
                .RedeemedCodes
                .iter()
                .map(|x| x.trim().to_ascii_uppercase())
                .collect();
            mc.gift_codes = cfg
                .CnGiftCode
                .SelectedCodes
                .iter()
                .filter(|c| !redeemed.contains(&c.trim().to_ascii_uppercase()))
                .cloned()
                .collect();
        }
        ids::CN_DAILY | ids::INTL_STUD_BUY | ids::INTL_STUD_TRAIN => {
            mc.auto_swap_every_matches = 0;
            mc.only_key_matches = false;
        }
        _ => {}
    }

    mc
}

/// 生产运行期按模块 id 构造场景；国际服种马购买/培训自动注入本地持久交易账本。
///
/// 离线单测、`--selftest`、`--smoke` 直接走 `bot_modules::create`，不触碰真实 `data-beta`。
pub fn create_runtime_scenario(
    module_id: &str,
    data_dir: &std::path::Path,
) -> Option<Box<dyn Scenario>> {
    use bot_core::catalog::ids;
    match module_id {
        ids::INTL_STUD_BUY | ids::INTL_STUD_TRAIN => {
            let training = module_id == ids::INTL_STUD_TRAIN;
            let ledger = bot_modules::stud::StudLedger::with_user_provider(
                bot_modules::stud::StudLedger::path_in_data_dir(data_dir),
                std::sync::Arc::new(bot_sys::steam_input::active_user),
            );
            Some(Box::new(
                bot_modules::stud::Stud::for_mode(training).with_ledger(ledger),
            ))
        }
        _ => bot_modules::create(module_id),
    }
}

/// 模块状态机适配器。
pub struct BrainAdapter {
    inner: Box<dyn Scenario>,
    cfg: ModuleConfig,
}

impl BrainAdapter {
    pub fn new(inner: Box<dyn Scenario>, cfg: AppConfig) -> Self {
        let limits = cfg.match_limits(inner.id());
        Self::with_limits(inner, &cfg, limits)
    }

    pub fn with_limits(mut inner: Box<dyn Scenario>, cfg: &AppConfig, limits: MatchLimits) -> Self {
        let mut cfg = module_config(cfg, inner.id());
        // 队列默认值与断点扣减只影响当前模块，不改写用户设置或接力目标。
        cfg.stop_after_matches = limits.matches;
        cfg.stop_after_key_matches = limits.key_matches;
        inner.apply_config(&cfg);
        Self { inner, cfg }
    }

    /// 模块 id（供日志显示）。
    pub fn module_id(&self) -> &'static str {
        self.inner.id()
    }
}

impl ModuleBrain for BrainAdapter {
    fn match_limits(&self) -> MatchLimits {
        MatchLimits {
            matches: self.cfg.stop_after_matches,
            key_matches: self.cfg.stop_after_key_matches,
        }
    }

    fn step(&mut self, frame: &ModuleFrame<'_>) -> ModuleStep {
        let ocr = snapshot_to_ocr(frame.ocr);
        let ctx = ModuleContext {
            advance: frame.advance,
            tracked_ui: frame.tracked_ui,
            known_points: frame.known_points,
            screen: frame.screen,
            ocr: &ocr,
            streak: frame.streak,
            matches_done: frame.matches_done,
            key_matches: frame.key_matches,
            frame: frame.frame,
            dets: frame.dets,
            config: self.cfg.clone(),
        };

        match self.inner.step(&ctx) {
            StepOutcome::Act(a) => ModuleStep::Act(a),
            StepOutcome::Yield => ModuleStep::Yield,
            StepOutcome::Wait => ModuleStep::Wait,
            StepOutcome::Done(r) => ModuleStep::Done(r),
            StepOutcome::Error(e) => ModuleStep::Error(e),
        }
    }

    fn in_match(&self) -> bool {
        self.inner.in_match()
    }

    fn reset(&mut self) {
        self.inner.reset();
        self.inner.apply_config(&self.cfg);
    }

    fn on_game_restarted(&mut self, success: bool) {
        self.inner.on_game_restarted(success);
    }

    fn handles_item_prompts(&self) -> bool {
        self.inner.handles_item_prompts()
    }

    fn on_page_change(&mut self, page: bot_engine::Screen) {
        self.inner.on_page_change(page);
    }

    fn invalidate_plan(&mut self) {
        self.inner.invalidate_plan();
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.inner.on_action_receipt(action, receipt);
    }

    fn players_maxed(&self) -> u64 {
        self.inner.players_maxed()
    }

    fn skipped_matches(&self) -> u64 {
        self.inner.skipped_matches()
    }

    fn take_effects(&mut self) -> Vec<bot_engine::SideEffect> {
        self.inner.take_effects()
    }
}

/// 让 `ActionKind` 在本模块可用（引擎侧枚举的再导出，避免调用方两处 import）。
pub type Action = ActionKind;

#[cfg(test)]
mod tests {
    use super::*;
    use bot_engine::decide::Screen;

    /// 一个永远返回固定动作的假模块，用来测适配器本身。
    struct FakeScenario {
        action: ActionKind,
        reset_called: bool,
    }

    impl Scenario for FakeScenario {
        fn id(&self) -> &'static str {
            bot_core::catalog::ids::INTL_LEAGUE
        }
        fn in_match(&self) -> bool {
            false
        }
        fn step(&mut self, _ctx: &ModuleContext<'_>) -> StepOutcome {
            StepOutcome::Act(self.action)
        }
        fn reset(&mut self) {
            self.reset_called = true;
        }
    }

    fn empty_frame<'a>(ocr: &'a OcrSnapshot) -> ModuleFrame<'a> {
        ModuleFrame {
            advance: None,
            tracked_ui: None,
            known_points: None,
            screen: Screen::MainMenu,
            ocr,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[],
        }
    }

    #[test]
    fn adapter_forwards_action() {
        let inner = Box::new(FakeScenario {
            action: ActionKind::StartMatch,
            reset_called: false,
        });
        let mut a = BrainAdapter::new(inner, AppConfig::default());
        let snap = OcrSnapshot::default();
        let frame = empty_frame(&snap);
        assert_eq!(a.step(&frame), ModuleStep::Act(ActionKind::StartMatch));
    }

    #[test]
    fn adapter_forwards_reset() {
        let inner = Box::new(FakeScenario {
            action: ActionKind::None,
            reset_called: false,
        });
        let mut a = BrainAdapter::new(inner, AppConfig::default());
        a.reset();
        // 只要能调用就说明转发成功（FakeScenario 的字段是私有的，这里只验证不 panic）
    }

    #[test]
    fn ocr_snapshot_converts() {
        let snap = OcrSnapshot {
            words: vec![bot_engine::OcrSnapshotWord {
                text: "挑战清单".into(),
                x: 0.5,
                y: 0.3,
                w: 0.1,
                h: 0.02,
            }],
            width: 1280,
            height: 720,
        };
        let r = snapshot_to_ocr(&snap);
        assert_eq!(r.words.len(), 1);
        assert_eq!(r.words[0].text, "挑战清单");
        assert_eq!(r.width, 1280);
        // 转换后应该有查询能力
        assert!(r.contains("挑战清单"));
    }

    #[test]
    fn module_config_from_app_config() {
        let mut cfg = AppConfig::default();
        cfg.MyLeague.StopAfterMatches = 5;
        cfg.MyLeague.StopAfterKeyMatches = 2;
        let mc = module_config(&cfg, bot_core::catalog::ids::INTL_LEAGUE);
        assert_eq!(mc.stop_after_matches, 5);
        assert_eq!(mc.stop_after_key_matches, 2);
    }

    #[test]
    fn weekly_reads_its_own_config_section() {
        let mut cfg = AppConfig::default();
        cfg.MyLeague.StopAfterMatches = 9;
        cfg.Weekly.StopAfterMatches = 3;
        cfg.Weekly.EventLevel = "顶尖球员".into();
        cfg.Weekly.AfterCompleteModule = "intl".into();

        let mc = module_config(&cfg, bot_core::catalog::ids::INTL_WEEKLY);
        assert_eq!(mc.stop_after_matches, 3, "周活动读 Weekly，不读 MyLeague");
        assert_eq!(mc.event_level, "顶尖球员");
        assert_eq!(mc.after_complete_module, "intl");
    }

    #[test]
    fn ladder_reads_division_and_its_own_stop() {
        let mut cfg = AppConfig::default();
        cfg.MyLeague.StopAfterMatches = 9;
        cfg.AiLadder.StopAfterMatches = 4;
        cfg.AiLadder.StopAtDivision = 6;

        let mc = module_config(&cfg, bot_core::catalog::ids::INTL_LADDER);
        assert_eq!(mc.stop_after_matches, 4);
        assert_eq!(mc.stop_at_division, 6);
    }

    #[test]
    fn negative_stop_values_become_zero() {
        let mut cfg = AppConfig::default();
        cfg.MyLeague.StopAfterMatches = -3;
        let mc = module_config(&cfg, bot_core::catalog::ids::INTL_LEAGUE);
        assert_eq!(mc.stop_after_matches, 0, "负数要归零，不能变成巨大 u64");
    }

    #[test]
    fn empty_ocr_does_not_panic() {
        let snap = OcrSnapshot::default();
        let r = snapshot_to_ocr(&snap);
        assert!(r.is_empty());
    }

    #[test]
    fn gift_code_skips_redeemed_codes_even_if_selected() {
        let mut cfg = AppConfig::default();
        cfg.CnGiftCode.SelectedCodes = vec!["USED1".into(), "fresh2".into(), "USED3".into()];
        cfg.CnGiftCode.RedeemedCodes = vec!["used1".into(), "USED3".into()];
        let mc = module_config(&cfg, bot_core::catalog::ids::CN_GIFT_CODE);
        assert_eq!(mc.gift_codes, vec!["fresh2".to_string()]);
    }
}

#[cfg(test)]
mod advance_feedback_tests {
    use super::*;
    use bot_core::catalog::ids::CN_MY_LEAGUE;
    use bot_engine::{
        Engine, EngineConfig, EngineIo, EngineStats, LoopOutcome, Observation, OcrSnapshotWord,
        Screen,
    };

    #[derive(Default)]
    struct Recorded {
        now: u64,
        seq: u64,
        actions: Vec<ActionKind>,
        clicks: Vec<(f64, f64)>,
        button: &'static str,
        readbacks: u32,
        snapshot: Option<OcrSnapshot>,
    }

    impl EngineIo for Recorded {
        fn observe(&mut self) -> anyhow::Result<Observation> {
            self.seq += 1;
            Ok(Observation {
                screen: Screen::FullTime,
                frame_seq: self.seq,
                score: 0.95,
                words: 4,
                ..Default::default()
            })
        }
        fn frame_time_ms(&self) -> Option<u64> {
            Some(self.now)
        }
        fn clock_ms(&self) -> Option<u64> {
            Some(self.now)
        }
        fn now_ms(&mut self) -> u64 {
            self.now
        }
        fn tap(&mut self, a: ActionKind, _: u32) -> anyhow::Result<()> {
            self.actions.push(a);
            Ok(())
        }
        fn click_norm(&mut self, x: f64, y: f64, _: u32) -> anyhow::Result<()> {
            self.clicks.push((x, y));
            Ok(())
        }
        fn refresh_navigation(&mut self) {
            self.readbacks += 1;
        }
        fn log(&mut self, _: &str, _: &str) {}
        fn report_stats(&mut self, _: &EngineStats) {}
        fn ocr_result(&mut self) -> Option<OcrSnapshot> {
            if let Some(snap) = &self.snapshot {
                return Some(snap.clone());
            }
            let words = [
                ("全场结束", 0.5, 0.12),
                ("BANGKOK UNITED", 0.2, 0.65),
                ("Y 精彩回放", 0.496, 0.905),
                (self.button, 0.88, 0.92),
            ]
            .into_iter()
            .map(|(t, x, y)| OcrSnapshotWord {
                text: t.into(),
                x,
                y,
                w: 0.12,
                h: 0.04,
            })
            .collect();
            Some(OcrSnapshot {
                words,
                width: 1280,
                height: 720,
            })
        }
    }

    fn tick(e: &mut Engine<Recorded>) -> LoopOutcome {
        e.io_mut().now += 300;
        e.step()
    }

    fn setup(button: &'static str) -> Engine<Recorded> {
        let mut engine = Engine::new(
            Recorded {
                button,
                ..Default::default()
            },
            EngineConfig {
                ocr_interval_ms: 0,
                ..Default::default()
            },
        );
        engine.set_brain(Box::new(BrainAdapter::new(
            bot_modules::create(CN_MY_LEAGUE).unwrap(),
            AppConfig::default(),
        )));
        engine.start(CN_MY_LEAGUE, None).unwrap();
        engine
    }

    #[test]
    fn cn_result_retries_follow_confirmed_misses_not_poll_count() {
        let mut e = setup("RT 下一步 >");
        for _ in 0..3 {
            assert_eq!(tick(&mut e), LoopOutcome::Continue);
        }
        assert_eq!(e.io_mut().actions, [ActionKind::Next]);
        for _ in 0..4 {
            assert_eq!(tick(&mut e), LoopOutcome::Continue);
        }
        assert_eq!(e.io_mut().actions, [ActionKind::Next, ActionKind::Confirm]);
        assert_eq!(e.io_mut().clicks, [(0.88, 0.92)]);
    }

    #[test]
    fn missing_next_never_clicks_replay_or_blind_fallback_and_recovery_is_bounded() {
        let mut e = setup("返回");
        for _ in 0..40 {
            if tick(&mut e) != LoopOutcome::Continue {
                break;
            }
        }
        assert!(e.is_halted());
        assert_eq!(e.io_mut().readbacks, 1);
        assert_eq!(e.io_mut().actions.len(), 6);
        assert!(e.io_mut().clicks.is_empty());
    }

    #[test]
    #[ignore = "需要本机 133039_dump.png 和 OCR 模型"]
    fn captured_full_time_133039_avoids_replay() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let ocr = crate::vision_client::run_ocr_on_image_path(
            &root.join("assets/models"),
            &root.join("dist/captures/20270102/133039_dump.png"),
        ).unwrap();
        let snap = OcrSnapshot {
            width: ocr.width,
            height: ocr.height,
            words: ocr.words.into_iter().map(|w| OcrSnapshotWord {
                text: w.text, x: w.x, y: w.y, w: w.w, h: w.h,
            }).collect(),
        };
        let page = bot_engine::classify(&snap, &Default::default(), Default::default(),
            bot_engine::ClassifyContext { cn: true, ..Default::default() }, Default::default());
        assert_eq!(page.screen, Screen::FullTime);
        for w in snap.words.iter().filter(|w| w.y > 0.8) {
            eprintln!("底栏 {} {:.3} {:.3}", w.text, w.x, w.y);
        }
        // 固定同一张截图模拟输入未生效，只检查候选落点，不推断真实转场。
        let mut e = setup("");
        e.io_mut().snapshot = Some(snap);
        for _ in 0..10 {
            tick(&mut e);
        }
        let io = e.io_mut();
        eprintln!("按键 {:?}，点击 {:?}", io.actions, io.clicks);
        assert!(io.actions.starts_with(&[ActionKind::Next, ActionKind::Confirm]));
        assert!(io.clicks.iter().all(|&(x, y)| x > 0.68 && y > 0.81));
    }

    #[test]
    fn payment_evidence_on_result_screen_never_authorizes_an_advance() {
        let mut e = setup("付款确认");
        for _ in 0..4 {
            tick(&mut e);
        }
        assert!(e.io_mut().actions.is_empty());
        assert!(e.io_mut().clicks.is_empty());
    }
}
