use crate::{catalog, RunState, RuntimeStats};

#[derive(Debug, Clone)]
pub struct RuntimeSnapshot {
    pub state: RunState,
    pub module_id: Option<String>,
    pub stats: RuntimeStats,
}

impl Default for RuntimeSnapshot {
    fn default() -> Self {
        Self {
            state: RunState::Idle,
            module_id: None,
            stats: RuntimeStats::default(),
        }
    }
}

/// 运行控制器只接收模块 id，不持有任何具体页面类型。
#[derive(Default)]
pub struct RuntimeController {
    snapshot: RuntimeSnapshot,
}

impl RuntimeController {
    pub fn snapshot(&self) -> &RuntimeSnapshot {
        &self.snapshot
    }

    pub fn start(&mut self, module_id: &str, handoff_to: Option<&str>) -> Result<(), String> {
        if !self.snapshot.state.can_start() {
            return Err(format!("当前状态 {} 不能启动", self.snapshot.state.label()));
        }
        let module = catalog::find(module_id)
            .ok_or_else(|| format!("未知模块：{module_id}"))?
            .clone();
        if module.kind != crate::ModuleKind::Scenario {
            return Err(format!("模块 {} 不是挂机场景", module.name));
        }
        if let Some(target) = handoff_to {
            if !catalog::handoff_candidates(module.id)
                .iter()
                .any(|m| m.id == target)
            {
                return Err(format!("接力目标 {target} 不在本服候选表"));
            }
        }
        self.snapshot.state = RunState::Starting;
        self.snapshot.module_id = Some(module.id.to_string());
        self.snapshot.stats.last_action = format!("启动「{}」", module.name);
        Ok(())
    }

    pub fn mark_running(&mut self) {
        if self.snapshot.state == RunState::Starting {
            self.snapshot.state = RunState::Running;
            self.snapshot.stats.last_action = "会话已建立".into();
        }
    }

    pub fn pause(&mut self) -> Result<(), String> {
        if self.snapshot.state != RunState::Running {
            return Err("只有运行中才能暂停".into());
        }
        self.snapshot.state = RunState::Paused;
        self.snapshot.stats.last_action = "已暂停".into();
        Ok(())
    }

    pub fn resume(&mut self) -> Result<(), String> {
        if self.snapshot.state != RunState::Paused {
            return Err("只有暂停态才能继续".into());
        }
        self.snapshot.state = RunState::Running;
        self.snapshot.stats.last_action = "已继续".into();
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        if !self.snapshot.state.can_stop() && self.snapshot.state != RunState::Idle {
            return Err("当前状态不能停止".into());
        }
        self.snapshot.state = RunState::Idle;
        self.snapshot.module_id = None;
        self.snapshot.stats.last_action = "已停止".into();
        Ok(())
    }

    pub fn tick(&mut self) {
        if self.snapshot.state == RunState::Running {
            self.snapshot.stats.elapsed_seconds += 1;
        }
    }

    /// 前端占位的场次计数（GUI 的 `RuntimeSnapshot` 用）。
    ///
    /// **这不是记账入口。** 真正的「一场比赛 +1」只允许发生在
    /// `bot_engine::Session::record_match`，那里挂着 `MatchTracker` 的四道门
    /// （重开冷却 / 须先见菜单 / 菜单关场最小 60 秒 / 超时不计场次）。
    /// 保留这个方法是因为 `RuntimeSnapshot` 仍被界面读取；引擎侧已经把
    /// 真实计数写进自己的 `EngineStats`，两条线不要混用。
    pub fn record_match(&mut self, key: bool) {
        if self.snapshot.state != RunState::Running {
            return;
        }
        self.snapshot.stats.matches_done += 1;
        if key {
            self.snapshot.stats.key_matches += 1;
        }
        self.snapshot.stats.last_action = if key {
            "完成关键比赛".into()
        } else {
            "完成普通比赛".into()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ids;

    #[test]
    fn start_stop_lifecycle() {
        let mut controller = RuntimeController::default();
        controller.start(ids::INTL_LEAGUE, None).unwrap();
        assert!(matches!(
            controller.snapshot().state,
            RunState::Starting
        ));
        controller.mark_running();
        assert_eq!(controller.snapshot().state, RunState::Running);
        controller.pause().unwrap();
        controller.resume().unwrap();
        controller.stop().unwrap();
        assert_eq!(controller.snapshot().state, RunState::Idle);
    }

    #[test]
    fn tool_module_cannot_start_as_scenario() {
        // 赛前快捷设置（prematch）是**工具**，不是挂机场景。
        // GUI 的 scenarios() 只返回 ModuleKind::Scenario，所以不会显示它；
        // 但如果有人直接调 start() 传工具 id，必须被拒绝——
        // 否则引擎会拿一个不存在状态机的模块去跑，行为未定义。
        let mut controller = RuntimeController::default();
        let err = controller.start(ids::INTL_PRE_MATCH, None).unwrap_err();
        assert!(
            err.contains("不是挂机场景"),
            "工具模块应被拒绝，实际错误：{err}"
        );
    }

    #[test]
    fn cn_tool_module_also_rejected() {
        let mut controller = RuntimeController::default();
        let err = controller.start(ids::CN_PRE_MATCH, None).unwrap_err();
        assert!(err.contains("不是挂机场景"), "实际：{err}");
    }

    #[test]
    fn invalid_handoff_rejected() {
        let mut controller = RuntimeController::default();
        let err = controller
            .start(ids::INTL_LEAGUE, Some(ids::CN_DAILY))
            .unwrap_err();
        assert!(err.contains("接力目标"));
    }

    #[test]
    fn stats_only_count_while_running() {
        let mut controller = RuntimeController::default();
        controller.record_match(false);
        assert_eq!(controller.snapshot().stats.matches_done, 0);
        controller.start(ids::INTL_LEAGUE, None).unwrap();
        controller.mark_running();
        controller.record_match(true);
        assert_eq!(controller.snapshot().stats.matches_done, 1);
        assert_eq!(controller.snapshot().stats.key_matches, 1);
    }
}
