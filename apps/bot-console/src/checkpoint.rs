//! 可选「断点续挂」——只保存**实际完成的场次**，不保存任何导航/按键队列状态。
//!
//! ## 边界（刻意收窄）
//!
//! - 只允许「安全场次模块」：纯比赛循环、场次由引擎 `Session` 记账的四个模块。
//!   周活动（特殊奖励链）、礼包码、种马、训练帧采集、满级换人测试、赛前工具页
//!   一律不存也不恢复。
//! - 配了跨模块接力（handoff）时不存不恢复：接力会把场次交给下一个模块，
//!   续挂时把上一段的场次接到新模块头上就是错账。
//! - **不恢复导航状态、不恢复按键队列**：续挂只把已完成场次作为基线，
//!   引擎照常从「识别当前画面」开始，不重放任何历史按键。
//! - 执行记录中主动选择续挂才恢复场次，消费存档后不能重复恢复。
//! - 存档 24 小时后失效（跨天活动/每日场次重置后旧账不可信）。
//!
//! ## 只保存实际完成场次
//!
//! 场次真值来源是引擎 `Session`（`ARCH-MATCHPLAY-OWNED`），这里只做搬运：
//! 保存 `基线 + 引擎本次上报`，恢复时把基线一次性加回去并立刻清档。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 存档有效期：24 小时。
pub const TTL_SECS: u64 = 24 * 60 * 60;

/// 允许断点续挂的模块 id 白名单。
///
/// 只有这四个是「一场一场打、场次由引擎记账」的循环；
/// 其余模块的进度都不是场次（活动进度、礼包码、种马、采集样本）。
pub const SAFE_MODULES: [&str; 4] = [
    bot_core::catalog::ids::INTL_LEAGUE,
    bot_core::catalog::ids::INTL_LADDER,
    bot_core::catalog::ids::CN_MY_LEAGUE,
    bot_core::catalog::ids::CN_DAILY,
];

/// 这个模块是否允许断点续挂。
pub fn is_safe_module(module_id: &str) -> bool {
    SAFE_MODULES.contains(&module_id)
}

/// 本次会话是否允许保存断点。
///
/// `handoff_configured` = 本次会话配了跨模块接力目标（接力队列）。
pub fn should_save(module_id: &str, handoff_configured: bool) -> bool {
    is_safe_module(module_id) && !handoff_configured
}

/// 一份断点存档。只记场次，不记任何画面/导航/按键信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    #[serde(default)]
    pub steam_user: Option<u32>,
    /// 保存时的模块 id。恢复时必须与当前模块一致。
    pub module_id: String,
    /// 实际完成场次（引擎 `Session` 记账值 + 本会话已恢复的基线）。
    pub matches_done: u64,
    /// 实际完成的关键场次。
    pub key_matches: u64,
    /// 保存时刻（Unix 秒）。
    pub saved_at_unix: u64,
}

pub fn verify_owner(module: &str, saved: Option<u32>, current: Option<u32>) -> Result<(), String> {
    if bot_core::catalog::find(module).is_some_and(|m| m.server == bot_core::ServerRegion::Intl) {
        match (saved,current) {
            (Some(a),Some(b)) if a != 0 && a == b => (),
            (None,_) => return Err("旧进度没有 Steam 账号记录，请重新开始".into()),
            (_,None) => return Err("无法核对当前 Steam 账号，请登录后重试".into()),
            _ => return Err("当前 Steam 账号与保存进度不一致，已保留原进度".into()),
        }
    }
    Ok(())
}

/// 存档文件路径：`data-beta/checkpoint.json`（与配置同目录，不覆盖正式版 `data\`）。
pub fn path(exe_dir: &Path) -> PathBuf {
    bot_core::config::AppConfig::beta_data_dir(exe_dir).join("checkpoint.json")
}

/// 当前 Unix 秒（时钟异常回退时按 0 处理，宁可让存档过期也不误认有效）。
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 存档是否仍在 24 小时有效期内。
///
/// **未来时间戳一律拒绝**：系统时钟被改快/回拨后写出来的存档，
/// 用 `saturating_sub` 会被当成「刚保存」，等于给一份不可信账目开了绿灯。
pub fn is_fresh(cp: &Checkpoint, now_unix: u64) -> bool {
    if cp.saved_at_unix > now_unix {
        return false;
    }
    now_unix - cp.saved_at_unix <= TTL_SECS
}

/// 读存档。文件不存在/损坏/字段不合法一律返回 `None`（不猜、不兜底默认值）。
pub fn load(exe_dir: &Path) -> Option<Checkpoint> {
    let text = std::fs::read_to_string(path(exe_dir)).ok()?;
    let cp: Checkpoint = serde_json::from_str(&text).ok()?;
    if !is_safe_module(&cp.module_id) {
        return None;
    }
    Some(cp)
}

/// 写存档（原子替换，避免半截文件被当成有效存档）。
pub fn save(exe_dir: &Path, cp: &Checkpoint) -> Result<(), String> {
    let file = path(exe_dir);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建存档目录失败：{e}"))?;
    }
    let tmp = file.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(cp).map_err(|e| format!("序列化存档失败：{e}"))?;
    std::fs::write(&tmp, text).map_err(|e| format!("写存档失败：{e}"))?;
    std::fs::rename(&tmp, &file).map_err(|e| format!("替换存档失败：{e}"))?;
    Ok(())
}

/// 消费存档（恢复成功后立刻调用，保证同一份存档只记账一次）。
///
/// **必须返回结果**：消费失败（文件删不掉/被占用）说明这份存档还留在盘上，
/// 再启动一次就会把同一批场次重复记账。调用方在失败时必须放弃本次恢复。
pub fn clear(exe_dir: &Path) -> Result<(), String> {
    let file = path(exe_dir);
    match std::fs::remove_file(&file) {
        Ok(()) => Ok(()),
        // 文件本来就不存在：等价于已消费，不算失败。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("消费存档失败（{}）：{e}", file.display())),
    }
}

/// 恢复前先消费存档；消费不掉就整体拒绝，绝不带着一份还在盘上的存档开跑。
pub fn consume_then_check(
    exe_dir: &Path,
    cp: &Checkpoint,
    module_id: &str,
    now_unix: u64,
    handoff_configured: bool,
    current: Option<u32>,
) -> Result<(), String> {
    verify_owner(module_id, cp.steam_user, current)?;
    check_resume(cp, module_id, now_unix, handoff_configured)?;
    if load(exe_dir).as_ref() != Some(cp) {
        return Err("存档已变化或不存在，请重新读取".into());
    }
    std::fs::remove_file(path(exe_dir)).map_err(|e| format!("消费存档失败：{e}"))
}

/// 恢复前的全部校验。任何一条不满足都不许恢复。
///
/// - `handoff_configured`：本次会话配了跨模块接力。
pub fn check_resume(
    cp: &Checkpoint,
    module_id: &str,
    now_unix: u64,
    handoff_configured: bool,
) -> Result<(), String> {
    if !is_safe_module(module_id) {
        return Err(format!("模块 {module_id} 不支持断点续挂"));
    }
    if handoff_configured {
        return Err("本次会话配置了跨模块接力，不允许断点续挂".into());
    }
    if cp.module_id != module_id {
        return Err(format!(
            "存档属于模块 {}，与当前模块 {module_id} 不一致",
            cp.module_id
        ));
    }
    if !is_fresh(cp, now_unix) {
        return Err("存档已超过 24 小时，已失效".into());
    }
    Ok(())
}

/// 续挂后本次会话的完成场次上限剩余量。
///
/// `cap == 0` 表示无限，保持 0；否则扣掉已恢复的基线，
/// 保证「基线 + 本次新增」不会超过用户设的上限（不重复记账）。
pub fn remaining(cap: u64, base: u64) -> u64 {
    if cap == 0 {
        0
    } else {
        cap.saturating_sub(base)
    }
}

/// 展示用总场次：基线 + 引擎本次上报。
pub fn total(base: u64, engine: u64) -> u64 {
    base.saturating_add(engine)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cp(module_id: &str, matches: u64, key: u64, saved_at: u64) -> Checkpoint {
        Checkpoint {
            steam_user: Some(42),
            module_id: module_id.to_string(),
            matches_done: matches,
            key_matches: key,
            saved_at_unix: saved_at,
        }
    }

    #[test]
    fn steam_resume_requires_same_known_account_but_cn_is_independent() {
        use bot_core::catalog::ids::*;
        assert!(verify_owner(INTL_LEAGUE, Some(42),Some(42)).is_ok());
        for pair in [(None,None),(None,Some(42)),(Some(42),None),(Some(42),Some(43)),(Some(0),Some(0))] {
            assert!(verify_owner(INTL_LEAGUE,pair.0,pair.1).is_err());
        }
        assert!(verify_owner(CN_DAILY,None,None).is_ok());
    }

    #[test]
    fn only_four_safe_modules_are_allowed() {
        for id in SAFE_MODULES {
            assert!(is_safe_module(id), "{id} 必须在白名单里");
        }
        for id in [
            bot_core::catalog::ids::INTL_WEEKLY,
            bot_core::catalog::ids::CN_WEEKLY,
            bot_core::catalog::ids::CN_GIFT_CODE,
            bot_core::catalog::ids::INTL_STUD_BUY,
            bot_core::catalog::ids::INTL_STUD_TRAIN,
            bot_core::catalog::ids::INTL_SWAP_TEST,
            bot_core::catalog::ids::INTL_TRAIN_FRAMES,
            bot_core::catalog::ids::INTL_PRE_MATCH,
            bot_core::catalog::ids::CN_PRE_MATCH,
            "definitely-not-a-module",
        ] {
            assert!(!is_safe_module(id), "{id} 不允许断点续挂");
        }
    }

    #[test]
    fn handoff_sessions_never_save() {
        assert!(should_save(bot_core::catalog::ids::INTL_LEAGUE, false));
        assert!(!should_save(bot_core::catalog::ids::INTL_LEAGUE, true));
        assert!(!should_save(bot_core::catalog::ids::CN_WEEKLY, false));
    }

    #[test]
    fn ttl_is_24_hours() {
        assert_eq!(TTL_SECS, 86_400);
        let now = 1_000_000u64;
        let fresh = cp(bot_core::catalog::ids::INTL_LEAGUE, 3, 1, now - TTL_SECS);
        let stale = cp(bot_core::catalog::ids::INTL_LEAGUE, 3, 1, now - TTL_SECS - 1);
        assert!(is_fresh(&fresh, now), "刚好 24 小时仍有效");
        assert!(!is_fresh(&stale, now), "超过 24 小时必须失效");
    }

    #[test]
    fn future_timestamps_are_rejected() {
        let now = 1_000_000u64;
        // 存档时间在未来 = 时钟被改过，这份账不可信，必须拒绝而不是当成刚保存。
        let future = cp(bot_core::catalog::ids::INTL_LEAGUE, 1, 0, now + 10);
        assert!(!is_fresh(&future, now));
        assert!(
            check_resume(&future, bot_core::catalog::ids::INTL_LEAGUE, now, false).is_err(),
            "未来时间戳的存档不许恢复"
        );
    }

    #[test]
    fn consume_failure_blocks_resume() {
        let dir = std::env::temp_dir().join(format!("ebot-checkpoint-consume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = now_unix();
        let c = cp(bot_core::catalog::ids::INTL_LEAGUE, 4, 1, now);
        save(&dir, &c).unwrap();

        // 正常路径：校验通过 + 消费成功。
        consume_then_check(&dir, &c, bot_core::catalog::ids::INTL_LEAGUE, now, false, Some(42)).unwrap();
        assert!(load(&dir).is_none(), "恢复后存档必须已被消费");

        assert!(consume_then_check(&dir, &c, &c.module_id, now, false, Some(42)).is_err());

        // 消费失败（把存档路径换成目录，remove_file 删不掉）必须整体拒绝。
        let blocked = std::env::temp_dir()
            .join(format!("ebot-checkpoint-blocked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&blocked);
        std::fs::create_dir_all(path(&blocked)).unwrap();
        assert!(clear(&blocked).is_err(), "删不掉必须报错，不能静默通过");
        let c2 = cp(bot_core::catalog::ids::INTL_LEAGUE, 4, 1, now);
        assert!(
            consume_then_check(&blocked, &c2, bot_core::catalog::ids::INTL_LEAGUE, now, false, Some(42))
                .is_err(),
            "消费失败时必须放弃恢复"
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&blocked);
    }

    #[test]
    fn fresh_matching_checkpoint_can_resume() {
        let now = 500_000u64;
        let c = cp(bot_core::catalog::ids::INTL_LADDER, 12, 0, now);
        assert!(check_resume(&c, bot_core::catalog::ids::INTL_LADDER, now, false).is_ok());
    }

    #[test]
    fn resume_rejects_unsafe_module_handoff_and_mismatch() {
        let now = 500_000u64;
        let c = cp(bot_core::catalog::ids::INTL_LEAGUE, 5, 1, now);
        // 模块不在白名单
        assert!(check_resume(&c, bot_core::catalog::ids::CN_WEEKLY, now, false).is_err());
        // 配了接力队列
        assert!(check_resume(&c, bot_core::catalog::ids::INTL_LEAGUE, now, true).is_err());
        // 存档属于别的模块
        assert!(check_resume(&c, bot_core::catalog::ids::CN_DAILY, now, false).is_err());
        // 过期
        assert!(check_resume(&c, bot_core::catalog::ids::INTL_LEAGUE, now + TTL_SECS + 1, false)
            .is_err());
    }

    #[test]
    fn remaining_never_double_counts() {
        // 无限上限保持 0（= 不限）
        assert_eq!(remaining(0, 40), 0);
        // 上限 100、已恢复 40 → 本次只允许再跑 60
        assert_eq!(remaining(100, 40), 60);
        // 基线已超上限 → 本次允许 0 场，不会重复记账
        assert_eq!(remaining(50, 80), 0);
        assert_eq!(total(40, 60), 100);
    }

    #[test]
    fn save_load_clear_round_trip() {
        let dir = std::env::temp_dir().join(format!("ebot-checkpoint-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(load(&dir).is_none(), "没有存档时必须是 None");
        let c = cp(bot_core::catalog::ids::CN_MY_LEAGUE, 7, 2, now_unix());
        save(&dir, &c).unwrap();
        assert_eq!(load(&dir), Some(c.clone()));

        // 恢复后立刻消费：再读必须是 None，同一份存档不会被记账两次。
        clear(&dir).unwrap();
        assert!(load(&dir).is_none());

        // 非白名单模块的存档一律当作不存在。
        let bad = cp(bot_core::catalog::ids::CN_GIFT_CODE, 1, 0, now_unix());
        save(&dir, &bad).unwrap();
        assert!(load(&dir).is_none());

        // 损坏文件不能被当成有效存档。
        std::fs::write(path(&dir), "{ not json").unwrap();
        assert!(load(&dir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
