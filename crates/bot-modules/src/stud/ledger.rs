//! 国际服种马购买（`intlstudbuy`）与技巧培训（`intlstudtrain`）本地持久交易记录。
//!
//! ## 核心不变量（防异常退出后重复扣款 / 重复耗卡）
//!
//! 1. **提交前落盘（Write-Ahead）**：任何真正会触发扣费或消耗随机技巧代币的确认动作，
//!    必须先将一条 `Pending` 交易原子写入并 `sync_all` 到 `stud_tx.json`，成功后再返回确认动作。
//! 2. **未决必停机（Fail-Closed）**：
//!    - 重启、游戏重连/复位或下次启动时，只要账本中存在属于当前 Steam 账号（或账号未知）的
//!      `Pending` 交易，必须立即返回 `Error` 停机，禁止自动重复提交，也绝不返回 `Done` 触发任务接力。
//!    - 账本文件损坏、为空、版本不兼容、重复编号或不可读时，一律返回 `Err`，绝不静默清空重试。
//! 3. **显式解除**：只有游戏内可靠结果画面（当前会话已发起交易对应的 `获得`/`签下后详情`/`训练结果`）
//!    或用户在 UI 主动核对后调用 `reconcile*` 接口，才能将 `Pending` 转为 `Confirmed`/`Reconciled`。
//! 4. **测试隔离**：本模块不自行拼接真实 `data-beta` 目录；路径由宿主层注入，单元测试仅使用临时目录。

use std::collections::HashSet;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use bot_core::catalog::ids;
use serde::{Deserialize, Serialize};

/// 账本 JSON 模式版本。
pub const SCHEMA_VERSION: u32 = 1;

/// 账本文件名（位于 `data-beta/stud_tx.json`）。
pub const FILE_NAME: &str = "stud_tx.json";

/// 已完成（`Confirmed`/`Reconciled`）历史记录的保留上限；`Pending` 永远不会被裁剪。
const MAX_COMPLETED_RECORDS: usize = 200;

static LEDGER_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn io_lock() -> std::sync::MutexGuard<'static, ()> {
    LEDGER_IO_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 标准化 Steam 账号 ID：`Some(0)` 视为无效/未知，归一化为 `None`。
pub fn normalize_steam_user(user: Option<u32>) -> Option<u32> {
    user.filter(|&id| id != 0)
}

/// 判断一笔记录是否可能属于当前 Steam 账号（保守策略：任一侧未知即视为可能匹配并阻塞）。
///
/// 只有当两端都明确识别出非零 Steam ID 且不相等时，才判定为不同账号（返回 `false`）。
pub fn accounts_may_match(recorded: Option<u32>, current: Option<u32>) -> bool {
    match (normalize_steam_user(recorded), normalize_steam_user(current)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// 交易类型（种马购买 / 技巧培训）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudTxKind {
    Buy,
    Train,
}

impl StudTxKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Buy => "种马购买",
            Self::Train => "种马技巧培训",
        }
    }

    pub const fn module_id(self) -> &'static str {
        match self {
            Self::Buy => ids::INTL_STUD_BUY,
            Self::Train => ids::INTL_STUD_TRAIN,
        }
    }
}

/// 交易状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudTxStatus {
    /// 已在提交前落盘，尚未看到可靠成功结果画面，也未人工核对；会阻塞自动重提。
    Pending,
    /// 当前运行会话内已观察到可靠结果画面并自动确认。
    Confirmed,
    /// 用户已在游戏内手动核对并通过 UI 明确解除阻塞。
    Reconciled,
}

impl StudTxStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "未核对",
            Self::Confirmed => "已自动确认",
            Self::Reconciled => "已人工核对",
        }
    }
}

/// 交易对应确认动作最近一次的输入回执状态（仅作排障与重发判定，不能替代 `Confirmed`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudTxReceipt {
    Prepared,
    Sent,
    Deferred,
    Failed,
    Invalidated,
}

impl StudTxReceipt {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Prepared => "已落盘待发送",
            Self::Sent => "已发送确认键",
            Self::Deferred => "引擎节流暂缓",
            Self::Failed => "底层发送失败",
            Self::Invalidated => "被高优先级规则接管",
        }
    }
}

/// 用户人工核对结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileOutcome {
    /// 用户确认游戏内该笔购买/培训已生效。
    ConfirmedInGame,
    /// 用户确认游戏内该笔购买/培训未生效。
    NotExecutedInGame,
}

impl ReconcileOutcome {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ConfirmedInGame => "人工核对：游戏内已生效",
            Self::NotExecutedInGame => "人工核对：游戏内未生效",
        }
    }
}

/// 单条持久化交易记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudTxRecord {
    pub id: String,
    pub kind: StudTxKind,
    #[serde(default)]
    pub steam_user: Option<u32>,
    pub status: StudTxStatus,
    pub receipt: StudTxReceipt,
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
    pub detail: String,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub reconciled: Option<ReconcileOutcome>,
}

/// 面向 UI 的账本只读快照（附带 `revision` 防过期界面误解除新交易）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudLedgerSnapshot {
    pub revision: u64,
    /// 当前会阻塞运行的未核对交易（按当前 Steam 账号过滤，未知账号保守包含）。
    pub pending: Vec<StudTxRecord>,
    /// 最近交易记录（新记录在前）。
    pub recent: Vec<StudTxRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LedgerFile {
    schema_version: u32,
    revision: u64,
    next_seq: u64,
    records: Vec<StudTxRecord>,
}

impl LedgerFile {
    fn empty() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            revision: 0,
            next_seq: 0,
            records: Vec::new(),
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "不支持的种马交易账本版本：{}（当前仅支持 v{}）",
                self.schema_version, SCHEMA_VERSION
            ));
        }
        let mut seen = HashSet::with_capacity(self.records.len());
        for r in &self.records {
            if r.id.trim().is_empty() {
                return Err("种马交易账本存在空交易编号".into());
            }
            if !seen.insert(r.id.as_str()) {
                return Err(format!("种马交易账本存在重复编号：{}", r.id));
            }
        }
        Ok(())
    }

    fn prune_completed(&mut self) {
        let mut completed = 0usize;
        self.records.retain(|r| {
            if r.status == StudTxStatus::Pending {
                true
            } else {
                completed += 1;
                completed <= MAX_COMPLETED_RECORDS
            }
        });
    }
}

/// 动态获取当前活跃 Steam 账号 ID 的回调类型（由宿主注入 `bot_sys::steam_input::active_user`）。
pub type SteamUserProvider = Arc<dyn Fn() -> Option<u32> + Send + Sync>;

/// 种马交易账本句柄。
#[derive(Clone)]
pub struct StudLedger {
    path: PathBuf,
    user_provider: SteamUserProvider,
}

impl fmt::Debug for StudLedger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StudLedger")
            .field("path", &self.path)
            .finish()
    }
}

impl StudLedger {
    /// 标准落盘路径：`<exe_dir>/data-beta/stud_tx.json`。
    pub fn path_for_exe(exe_dir: &Path) -> PathBuf {
        bot_core::config::AppConfig::beta_data_dir(exe_dir).join(FILE_NAME)
    }

    /// 指定数据目录下的落盘路径：`<data_dir>/stud_tx.json`。
    pub fn path_in_data_dir(data_dir: &Path) -> PathBuf {
        data_dir.join(FILE_NAME)
    }

    /// 使用明确路径与固定 Steam 账号构造（单测或 UI 一次性查询/解除适用）。
    pub fn open(path: PathBuf, steam_user: Option<u32>) -> Self {
        let user = normalize_steam_user(steam_user);
        Self {
            path,
            user_provider: Arc::new(move || user),
        }
    }

    /// 使用明确路径与动态 Steam 账号提供器构造（引擎运行期适用）。
    pub fn with_user_provider(path: PathBuf, provider: SteamUserProvider) -> Self {
        Self {
            path,
            user_provider: provider,
        }
    }

    /// 按 exe 目录构造（指向 `<exe_dir>/data-beta/stud_tx.json`）。
    pub fn for_exe_dir(exe_dir: &Path, steam_user: Option<u32>) -> Self {
        Self::open(Self::path_for_exe(exe_dir), steam_user)
    }

    /// 按数据目录构造（指向 `<data_dir>/stud_tx.json`）。
    pub fn for_data_dir(data_dir: &Path, steam_user: Option<u32>) -> Self {
        Self::open(Self::path_in_data_dir(data_dir), steam_user)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn current_steam_user(&self) -> Option<u32> {
        normalize_steam_user((self.user_provider)())
    }

    /// 查询是否存在阻塞当前 Steam 账号运行的未核对交易。
    pub fn blocking_pending(&self) -> Result<Option<StudTxRecord>, String> {
        self.blocking_pending_excluding(None)
    }

    /// 查询除 `active_tx_id`（本次运行会话内正在等待结果的那一笔）以外，
    /// 是否存在阻塞当前 Steam 账号运行的未核对交易。
    pub fn blocking_pending_excluding(
        &self,
        active_tx_id: Option<&str>,
    ) -> Result<Option<StudTxRecord>, String> {
        let _guard = io_lock();
        let file = load_strict(&self.path)?;
        let current = self.current_steam_user();
        Ok(file
            .records
            .into_iter()
            .find(|r| {
                r.status == StudTxStatus::Pending
                    && Some(r.id.as_str()) != active_tx_id
                    && accounts_may_match(r.steam_user, current)
            }))
    }

    /// 在同一临界区内校验无未决冲突并原子落盘一笔新的 `Pending` 交易。
    ///
    /// 必须在向引擎返回确认按键前调用；若返回 `Err`，调用方绝不得发出确认按键。
    pub fn begin_pending(
        &self,
        kind: StudTxKind,
        detail: impl Into<String>,
    ) -> Result<StudTxRecord, String> {
        let _guard = io_lock();
        let mut file = load_strict(&self.path)?;
        let current = self.current_steam_user();
        if let Some(existing) = file
            .records
            .iter()
            .find(|r| r.status == StudTxStatus::Pending && accounts_may_match(r.steam_user, current))
        {
            return Err(format!(
                "已存在未核对的{}交易（{}），禁止重复提交",
                existing.kind.label(),
                existing.id
            ));
        }

        let now = now_unix();
        file.next_seq = file.next_seq.saturating_add(1);
        file.revision = file.revision.saturating_add(1);
        let record = StudTxRecord {
            id: format!("stud-{now}-{}", file.next_seq),
            kind,
            steam_user: current,
            status: StudTxStatus::Pending,
            receipt: StudTxReceipt::Prepared,
            created_at_unix: now,
            updated_at_unix: now,
            detail: detail.into(),
            outcome: None,
            reconciled: None,
        };
        file.records.insert(0, record.clone());
        save_atomic(&self.path, &file)?;
        Ok(record)
    }

    /// 更新一笔 `Pending` 交易的动作回执状态（如 `Sent` / `Deferred` / `Failed` / `Invalidated`）。
    pub fn update_receipt(&self, tx_id: &str, receipt: StudTxReceipt) -> Result<(), String> {
        let _guard = io_lock();
        let mut file = load_strict(&self.path)?;
        let Some(rec) = file.records.iter_mut().find(|r| r.id == tx_id) else {
            return Err(format!("未找到种马交易记录：{tx_id}"));
        };
        if rec.status != StudTxStatus::Pending {
            return Ok(());
        }
        rec.receipt = receipt;
        rec.updated_at_unix = now_unix();
        file.revision = file.revision.saturating_add(1);
        save_atomic(&self.path, &file)
    }

    /// 将本次会话内已确认成功画面的交易标记为 `Confirmed`（幂等）。
    pub fn confirm(&self, tx_id: &str, outcome: Option<&str>) -> Result<StudTxRecord, String> {
        let _guard = io_lock();
        let mut file = load_strict(&self.path)?;
        let Some(idx) = file.records.iter().position(|r| r.id == tx_id) else {
            return Err(format!("未找到待确认的种马交易：{tx_id}"));
        };
        if file.records[idx].status == StudTxStatus::Confirmed {
            return Ok(file.records[idx].clone());
        }
        if file.records[idx].status != StudTxStatus::Pending {
            return Err(format!(
                "种马交易 {tx_id} 当前状态为「{}」，无法自动确认",
                file.records[idx].status.label()
            ));
        }
        let now = now_unix();
        file.records[idx].status = StudTxStatus::Confirmed;
        file.records[idx].updated_at_unix = now;
        if let Some(text) = outcome.map(str::trim).filter(|s| !s.is_empty()) {
            file.records[idx].outcome = Some(text.to_string());
        }
        let updated = file.records[idx].clone();
        file.revision = file.revision.saturating_add(1);
        file.prune_completed();
        save_atomic(&self.path, &file)?;
        Ok(updated)
    }

    /// 读取当前账号视角的未核对交易与最近历史快照（供 UI 渲染与刷新）。
    pub fn snapshot(&self, recent_limit: usize) -> Result<StudLedgerSnapshot, String> {
        let _guard = io_lock();
        let file = load_strict(&self.path)?;
        let current = self.current_steam_user();
        let pending = file
            .records
            .iter()
            .filter(|r| r.status == StudTxStatus::Pending && accounts_may_match(r.steam_user, current))
            .cloned()
            .collect();
        let recent = file.records.into_iter().take(recent_limit).collect();
        Ok(StudLedgerSnapshot {
            revision: file.revision,
            pending,
            recent,
        })
    }

    /// 读取账本中所有未核对交易（不按 Steam 账号过滤，供排障或全局提醒用）。
    pub fn all_pending(&self) -> Result<Vec<StudTxRecord>, String> {
        let _guard = io_lock();
        let file = load_strict(&self.path)?;
        Ok(file
            .records
            .into_iter()
            .filter(|r| r.status == StudTxStatus::Pending)
            .collect())
    }

    /// UI 人工核对并解除单笔未核对交易。
    ///
    /// - `expected_revision`：传入上次 `snapshot()` 拿到的 `revision` 可防止过期界面误解除新交易；
    ///   若无需乐观锁校验可传 `None`。
    pub fn reconcile(
        &self,
        tx_id: &str,
        expected_revision: Option<u64>,
        resolution: ReconcileOutcome,
        note: Option<&str>,
    ) -> Result<StudTxRecord, String> {
        let _guard = io_lock();
        let mut file = load_strict(&self.path)?;
        if let Some(rev) = expected_revision {
            if file.revision != rev {
                return Err("种马交易账本已变化，请刷新后再确认解除".into());
            }
        }
        let Some(idx) = file.records.iter().position(|r| r.id == tx_id) else {
            return Err(format!("未找到种马交易记录：{tx_id}"));
        };
        if file.records[idx].status != StudTxStatus::Pending {
            return Err(format!(
                "交易 {tx_id} 已处于「{}」状态，无需重复解除",
                file.records[idx].status.label()
            ));
        }
        let now = now_unix();
        file.records[idx].status = StudTxStatus::Reconciled;
        file.records[idx].reconciled = Some(resolution);
        file.records[idx].updated_at_unix = now;
        let outcome_text = note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| resolution.label().to_string());
        file.records[idx].outcome = Some(outcome_text);
        let updated = file.records[idx].clone();
        file.revision = file.revision.saturating_add(1);
        file.prune_completed();
        save_atomic(&self.path, &file)?;
        Ok(updated)
    }

    /// UI 一键人工核对并解除当前 Steam 账号下全部阻塞中的未核对交易。
    ///
    /// 返回本次解除的条数；若传入 `expected_revision` 且账本已更新则拒绝解除。
    pub fn reconcile_all_blocking(
        &self,
        expected_revision: Option<u64>,
        resolution: ReconcileOutcome,
        note: Option<&str>,
    ) -> Result<usize, String> {
        let _guard = io_lock();
        let mut file = load_strict(&self.path)?;
        if let Some(rev) = expected_revision {
            if file.revision != rev {
                return Err("种马交易账本已变化，请刷新后再确认解除".into());
            }
        }
        let current = self.current_steam_user();
        let now = now_unix();
        let outcome_text = note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| resolution.label().to_string());
        let mut count = 0usize;
        for rec in &mut file.records {
            if rec.status == StudTxStatus::Pending && accounts_may_match(rec.steam_user, current) {
                rec.status = StudTxStatus::Reconciled;
                rec.reconciled = Some(resolution);
                rec.updated_at_unix = now;
                rec.outcome = Some(outcome_text.clone());
                count += 1;
            }
        }
        if count > 0 {
            file.revision = file.revision.saturating_add(1);
            file.prune_completed();
            save_atomic(&self.path, &file)?;
        }
        Ok(count)
    }

    /// 当账本文件本身损坏（非合法 JSON / 空文件 / 不支持版本）且用户确认已核对游戏内结果后，
    /// 将损坏文件改名隔离为 `.bad.<ts>.<seq>`，以便恢复后续使用。
    ///
    /// 若账本文件本身完好，拒绝隔离（防止误删正常 `Pending` 记录）。
    pub fn quarantine_corrupted(&self) -> Result<Option<PathBuf>, String> {
        let _guard = io_lock();
        if !self.path.exists() {
            return Ok(None);
        }
        if load_strict(&self.path).is_ok() {
            return Err("种马交易账本格式完好，请使用人工核对接口解除未决交易".into());
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut bad_name = self.path.as_os_str().to_owned();
        bad_name.push(format!(".bad.{}.{}", now_unix(), seq));
        let bad_path = PathBuf::from(bad_name);
        std::fs::rename(&self.path, &bad_path)
            .map_err(|e| format!("隔离损坏的种马交易账本失败：{e}"))?;
        Ok(Some(bad_path))
    }
}

/// 供主协调人 UI 直接调用的便捷接口：读取 `<exe_dir>/data-beta/stud_tx.json` 快照。
pub fn inspect_exe_dir(
    exe_dir: &Path,
    steam_user: Option<u32>,
    recent_limit: usize,
) -> Result<StudLedgerSnapshot, String> {
    StudLedger::for_exe_dir(exe_dir, steam_user).snapshot(recent_limit)
}

/// 供主协调人 UI 直接调用的便捷接口：解除单笔未核对交易。
pub fn reconcile_in_exe_dir(
    exe_dir: &Path,
    steam_user: Option<u32>,
    tx_id: &str,
    expected_revision: Option<u64>,
    resolution: ReconcileOutcome,
    note: Option<&str>,
) -> Result<StudTxRecord, String> {
    StudLedger::for_exe_dir(exe_dir, steam_user).reconcile(tx_id, expected_revision, resolution, note)
}

/// 供主协调人 UI 直接调用的便捷接口：一键解除当前账号下全部阻塞中的未核对交易。
pub fn reconcile_all_in_exe_dir(
    exe_dir: &Path,
    steam_user: Option<u32>,
    expected_revision: Option<u64>,
    resolution: ReconcileOutcome,
    note: Option<&str>,
) -> Result<usize, String> {
    StudLedger::for_exe_dir(exe_dir, steam_user).reconcile_all_blocking(
        expected_revision,
        resolution,
        note,
    )
}

/// 供主协调人 UI 直接调用的便捷接口：隔离损坏的账本文件。
pub fn quarantine_corrupted_in_exe_dir(exe_dir: &Path) -> Result<Option<PathBuf>, String> {
    StudLedger::for_exe_dir(exe_dir, None).quarantine_corrupted()
}

fn load_strict(path: &Path) -> Result<LedgerFile, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LedgerFile::empty()),
        Err(e) => {
            return Err(format!(
                "读取种马交易账本失败（{}）：{e}",
                path.display()
            ))
        }
    };
    if text.trim().is_empty() {
        return Err(format!(
            "种马交易账本为空文件（{}），已停机保护；请核对游戏内结果后隔离损坏文件",
            path.display()
        ));
    }
    let file: LedgerFile = serde_json::from_str(&text).map_err(|e| {
        format!(
            "种马交易账本损坏（{}）：{e}；已停机保护，请核对游戏内结果后隔离损坏文件",
            path.display()
        )
    })?;
    file.validate()?;
    Ok(file)
}

fn save_atomic(path: &Path, file: &LedgerFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建种马交易目录失败（{}）：{e}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(file)
        .map_err(|e| format!("序列化种马交易账本失败：{e}"))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".{}.{}.tmp", std::process::id(), seq));
    let tmp = PathBuf::from(tmp_name);

    let mut handle = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("创建种马交易临时文件失败：{e}"))?;
    let write_res = handle.write_all(&bytes).and_then(|_| handle.sync_all());
    drop(handle);
    if let Err(e) = write_res.and_then(|_| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("保存种马交易账本失败（{}）：{e}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "ebot-stud-ledger-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn ledger_path(&self) -> PathBuf {
            self.path.join(FILE_NAME)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn pending_survives_reopen_and_blocks_duplicate_begin() {
        let dir = TempDir::new("pending-reopen");
        let l1 = StudLedger::open(dir.ledger_path(), Some(42));
        assert!(l1.blocking_pending().unwrap().is_none());

        let tx = l1.begin_pending(StudTxKind::Buy, "外场种马 0GP 购买").unwrap();
        assert_eq!(tx.status, StudTxStatus::Pending);
        assert_eq!(tx.receipt, StudTxReceipt::Prepared);
        assert_eq!(tx.steam_user, Some(42));

        // 模拟异常退出后重新打开
        let l2 = StudLedger::open(dir.ledger_path(), Some(42));
        let found = l2.blocking_pending().unwrap().expect("重开后必须仍检测到未决交易");
        assert_eq!(found.id, tx.id);
        assert!(
            l2.begin_pending(StudTxKind::Buy, "重复购买").is_err(),
            "存在未核对交易时禁止创建第二笔"
        );
        assert!(
            l2.begin_pending(StudTxKind::Train, "交叉培训").is_err(),
            "同账号存在未核对购买交易时，培训同样必须被阻塞"
        );
    }

    #[test]
    fn confirm_is_idempotent_and_clears_block() {
        let dir = TempDir::new("confirm");
        let ledger = StudLedger::open(dir.ledger_path(), Some(42));
        let tx = ledger.begin_pending(StudTxKind::Train, "随机技巧代币培训").unwrap();
        ledger.update_receipt(&tx.id, StudTxReceipt::Sent).unwrap();

        let confirmed = ledger.confirm(&tx.id, Some("超级替补")).unwrap();
        assert_eq!(confirmed.status, StudTxStatus::Confirmed);
        assert_eq!(confirmed.outcome.as_deref(), Some("超级替补"));

        // 重复确认保持幂等
        let again = ledger.confirm(&tx.id, Some("不应覆盖")).unwrap();
        assert_eq!(again.status, StudTxStatus::Confirmed);
        assert_eq!(again.outcome.as_deref(), Some("超级替补"));

        assert!(ledger.blocking_pending().unwrap().is_none());
    }

    #[test]
    fn reconcile_checks_revision_and_preserves_audit_record() {
        let dir = TempDir::new("reconcile");
        let ledger = StudLedger::open(dir.ledger_path(), Some(100));
        let tx = ledger.begin_pending(StudTxKind::Buy, "门将种马 0GP 购买").unwrap();
        let snap = ledger.snapshot(10).unwrap();
        assert_eq!(snap.pending.len(), 1);

        // 过期 revision 必须拒绝解除
        assert!(ledger
            .reconcile(
                &tx.id,
                Some(snap.revision + 99),
                ReconcileOutcome::ConfirmedInGame,
                None,
            )
            .is_err());

        let rec = ledger
            .reconcile(
                &tx.id,
                Some(snap.revision),
                ReconcileOutcome::NotExecutedInGame,
                Some("游戏内未扣 GP"),
            )
            .unwrap();
        assert_eq!(rec.status, StudTxStatus::Reconciled);
        assert_eq!(rec.reconciled, Some(ReconcileOutcome::NotExecutedInGame));
        assert_eq!(rec.outcome.as_deref(), Some("游戏内未扣 GP"));

        // 解除后历史记录仍保留，且不再阻塞
        let after = ledger.snapshot(10).unwrap();
        assert!(after.pending.is_empty());
        assert_eq!(after.recent.len(), 1);
        assert_eq!(after.recent[0].status, StudTxStatus::Reconciled);
    }

    #[test]
    fn account_scoping_is_fail_closed_for_unknown_and_isolates_distinct_users() {
        let dir = TempDir::new("accounts");
        let u42 = StudLedger::open(dir.ledger_path(), Some(42));
        let u99 = StudLedger::open(dir.ledger_path(), Some(99));
        let unknown = StudLedger::open(dir.ledger_path(), None);

        let tx42 = u42.begin_pending(StudTxKind::Buy, "账号42买人").unwrap();
        assert!(u42.blocking_pending().unwrap().is_some());
        assert!(
            unknown.blocking_pending().unwrap().is_some(),
            "当前 Steam 账号未知时必须保守阻塞"
        );
        assert!(
            u99.blocking_pending().unwrap().is_none(),
            "明确不同的 Steam 账号不被账号 42 阻塞"
        );

        // 账号 99 可正常完成自己的交易，同时保留账号 42 的 Pending 记录
        let tx99 = u99.begin_pending(StudTxKind::Train, "账号99培训").unwrap();
        u99.confirm(&tx99.id, Some("直传球")).unwrap();
        assert_eq!(u42.blocking_pending().unwrap().unwrap().id, tx42.id);

        // 未知账号写下的 Pending 会阻塞任意账号
        let dir2 = TempDir::new("accounts-unknown");
        let l_none = StudLedger::open(dir2.ledger_path(), None);
        let l_42 = StudLedger::open(dir2.ledger_path(), Some(42));
        l_none.begin_pending(StudTxKind::Buy, "未知账号买人").unwrap();
        assert!(l_42.blocking_pending().unwrap().is_some());
    }

    #[test]
    fn corrupted_empty_unknown_schema_and_duplicate_id_fail_closed() {
        let dir = TempDir::new("corrupt");
        let path = dir.ledger_path();
        let ledger = StudLedger::open(path.clone(), Some(42));

        // 1) 空文件
        std::fs::write(&path, "   ").unwrap();
        assert!(ledger.blocking_pending().is_err());

        // 2) 非法 JSON
        std::fs::write(&path, "{ broken json").unwrap();
        assert!(ledger.blocking_pending().is_err());
        assert!(ledger.begin_pending(StudTxKind::Buy, "x").is_err());

        // 3) 未知版本
        std::fs::write(
            &path,
            r#"{"schema_version":99,"revision":1,"next_seq":1,"records":[]}"#,
        )
        .unwrap();
        assert!(ledger.blocking_pending().is_err());

        // 4) 重复交易编号
        let dup = r#"{
            "schema_version": 1,
            "revision": 2,
            "next_seq": 2,
            "records": [
                {"id":"dup","kind":"buy","steam_user":42,"status":"pending","receipt":"sent","created_at_unix":1,"updated_at_unix":1,"detail":"a"},
                {"id":"dup","kind":"buy","steam_user":42,"status":"confirmed","receipt":"sent","created_at_unix":1,"updated_at_unix":1,"detail":"b"}
            ]
        }"#;
        std::fs::write(&path, dup).unwrap();
        assert!(ledger.blocking_pending().is_err());

        // 损坏文件可经用户显式隔离后恢复
        let bad = ledger.quarantine_corrupted().unwrap().expect("应返回隔离路径");
        assert!(bad.exists());
        assert!(!path.exists());
        assert!(ledger.blocking_pending().unwrap().is_none());

        // 完好账本拒绝隔离
        ledger.begin_pending(StudTxKind::Buy, "正常交易").unwrap();
        assert!(ledger.quarantine_corrupted().is_err());
    }

    #[test]
    fn exe_dir_convenience_helpers_round_trip() {
        let dir = TempDir::new("exe-helpers");
        let ledger = StudLedger::for_exe_dir(&dir.path, Some(7));
        let tx = ledger.begin_pending(StudTxKind::Buy, "测试购买").unwrap();
        assert!(dir.path.join("data-beta").join(FILE_NAME).exists());

        let snap = inspect_exe_dir(&dir.path, Some(7), 20).unwrap();
        assert_eq!(snap.pending.len(), 1);
        assert_eq!(snap.pending[0].id, tx.id);

        let cleared = reconcile_all_in_exe_dir(
            &dir.path,
            Some(7),
            Some(snap.revision),
            ReconcileOutcome::ConfirmedInGame,
            None,
        )
        .unwrap();
        assert_eq!(cleared, 1);

        let after = inspect_exe_dir(&dir.path, Some(7), 20).unwrap();
        assert!(after.pending.is_empty());
        assert_eq!(after.recent.len(), 1);
    }
}
