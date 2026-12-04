//! bot-input —— 手柄输出层。
//!
//! 对应 C# `Core/Input` 2575 行。本版先落地**拟人节奏**（纯逻辑，可单测）
//! 和 **DryRun 后端**（不碰任何设备，把链路跑通）。
//!
//! 真实后端（ViGEm / XInput 代理）不在这里硬写：C# 侧是 P/Invoke + SetupAPI
//! 的复杂绑定，按 rust-anything 的分析属于 readiness 0，应当先 `bridge` 出
//! C ABI 再用 `record` 对拍。这里把 trait 定好，真后端接进来不用改调用方。

use bot_core::config::TimingConfig;

pub mod keyboard;
pub mod mouse;
pub mod proxy;
pub mod slot_witness;
pub mod vigem;
pub use keyboard::{key_lparam, vk, BackgroundKeyboard};
pub use slot_witness::{ensure_virtual_pad_in_slot0, HideReport, SlotIo, YieldOutcome, YieldReport};
pub use mouse::{BackgroundMouse, ClientSize, MouseMode};
pub use proxy::ProxyPad;
pub use vigem::VigemPad;
pub use RightStickDir as PadFlickDir;

/// 手柄动作。与 `bot_engine::ActionKind` 对应，但这里只关心物理键。
///
/// 键盘/手柄位值全部照抄正式版 `Core/Input/PadButton.cs`：
/// `A 0x1000 / B 0x2000 / X 0x4000 / Y 0x8000 / LB 0x0100 / RB 0x0200 /
/// L3 0x0040 / R3 0x0080 / Start 0x0010 / Back 0x0020 /
/// 十字上 0x0001 / 下 0x0002 / 左 0x0004 / 右 0x0008`。
///
/// 多出来的这 6 个键不是「顺手加的」：正式版的模块配方里 X 与 Y 用得很多
/// （`MaxLevelSwapController.cs` 调 `pad.Y()` 15 处、`pad.X()` 2 处；
/// `CnWeeklyBrain` 用 LB/RB 翻页、Start 开菜单），Rust 侧此前一律用 A 顶替，
/// 结果就是「日志说按了 Y、游戏里没反应」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// A 确认。
    A,
    /// B 返回。
    B,
    /// X。
    X,
    /// RT（国服「下一步」第一档，国际服是冲刺键）。
    RT,
    /// Y（比赛计划 / 随机）。
    Y,
    /// LB（左肩，翻页）。
    LB,
    /// RB（右肩，翻页）。
    RB,
    /// 左摇杆按下。
    L3,
    /// 右摇杆按下。
    R3,
    /// Start（打开菜单）。
    Start,
    /// 十字键。
    Up,
    Down,
    Left,
    Right,
    /// 左摇杆推开（比赛内跑动）。
    LeftStick,
}

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::X => "X",
            Self::RT => "RT",
            Self::Y => "Y",
            Self::LB => "LB",
            Self::RB => "RB",
            Self::L3 => "L3",
            Self::R3 => "R3",
            Self::Start => "Start",
            Self::Up => "十字上",
            Self::Down => "十字下",
            Self::Left => "十字左",
            Self::Right => "十字右",
            Self::LeftStick => "左摇杆",
        }
    }

    /// 共享内存 / XInput 的按键位掩码（肩键、面键、Start、摇杆按下都有位）。
    ///
    /// 返回 `None` 表示这个键不是位掩码表达的：`RT` 走扳机模拟量、
    /// `LeftStick` 走左摇杆 Y 轴。
    pub fn bit(self) -> Option<u16> {
        match self {
            Self::A => Some(0x1000),
            Self::B => Some(0x2000),
            Self::X => Some(0x4000),
            Self::Y => Some(0x8000),
            Self::LB => Some(0x0100),
            Self::RB => Some(0x0200),
            Self::L3 => Some(0x0040),
            Self::R3 => Some(0x0080),
            Self::Start => Some(0x0010),
            Self::Up => Some(0x0001),
            Self::Down => Some(0x0002),
            Self::Left => Some(0x0004),
            Self::Right => Some(0x0008),
            Self::RT | Self::LeftStick => None,
        }
    }
}

/// 右摇杆拨动方向（正式版 `PadDir`）。
///
/// 为什么需要它：国服我的联赛主页右侧有一列「我的联赛物品 / 租借球员 / 挑战」
/// 面板，切换面板靠**右摇杆右拨**。正式版 `MyLeagueScenario.HandlePurchaseAsync`
/// 的 `Idle`/`PanelChecking` 两个阶段完全建立在这一个动作上
/// （`Pad.RsFlick(PadDir.Right)` / `RsFlick(PadDir.Left)` 收回）。
/// 只有 D-pad / 面键时，道具购买链根本进不去。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightStickDir {
    Up,
    Down,
    Left,
    Right,
}

impl RightStickDir {
    pub fn label(self) -> &'static str {
        match self {
            Self::Up => "右摇杆上",
            Self::Down => "右摇杆下",
            Self::Left => "右摇杆左",
            Self::Right => "右摇杆右",
        }
    }

    /// 满偏量。逐值照抄正式版 `IVirtualPad.cs:85` 的 `const short v = 26000`。
    ///
    /// 为什么不是 32767：XInput 的满偏会被游戏当成「甩出去」，摇杆要停在偏转态
    /// 撑住一段时间才被识别成一次拨动；26000 是实机校准出来的「够触发、不甩过头」。
    pub const FLICK_V: i16 = 26000;

    /// 拨动时写进 `rx`/`ry` 的 `(x, y)`。
    pub fn xy(self) -> (i16, i16) {
        let v = Self::FLICK_V;
        match self {
            Self::Up => (0, v),
            Self::Down => (0, -v),
            Self::Left => (-v, 0),
            Self::Right => (v, 0),
        }
    }
}

/// 手柄后端抽象。
///
/// 必须 `Send`：worker 会把引擎挪到后台线程跑，手柄句柄随之移动。
pub trait PadBackend: Send {
    /// 按下一个键，保持 `hold_ms` 后抬起。
    fn tap(&mut self, button: Button, hold_ms: u32) -> Result<(), String>;
    /// 后端名（写日志用）。
    fn name(&self) -> &'static str;
    /// 是否真的接了设备（DryRun 返回 false）。
    fn is_real(&self) -> bool;

    /// 把右摇杆推向某个方向，保持 `hold_ms` 后归零。
    ///
    /// 对应正式版 `Pad.RsFlick(dir)` → `FlickRightStickAsync(dir, 160, 200)`：
    /// 推满偏 → 按住 → **归零** → 再等一段。归零那一步不能省，否则摇杆会
    /// 一直偏着，游戏里菜单一直往下滚。
    ///
    /// 默认实现什么都不做（DryRun 本来没真设备）；真后端必须覆盖。
    fn flick_right_stick(&mut self, dir: RightStickDir, hold_ms: u32) -> Result<(), String> {
        let _ = (dir, hold_ms);
        Ok(())
    }

    /// 把所有可能还按着的键全部松手（对应 C# `Pad360.ResetAll()`）。
    ///
    /// 为什么需要：作息调度进入休息期、暂停、异常收尾时，如果最后一个动作是
    /// 「按住某方向不放」，游戏里角色会自己一直跑。默认实现什么都不做
    /// （DryRun 本来就没真按键），真后端必须覆盖它。
    fn reset(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// 不碰设备的后端：只记录收到的动作，用于联调与单测。
#[derive(Debug, Default)]
pub struct DryRunPad {
    pub actions: Vec<(Button, u32)>,
    /// 右摇杆拨动记录（`(方向, 保持时长)`）。
    pub flicks: Vec<(RightStickDir, u32)>,
}

impl PadBackend for DryRunPad {
    fn tap(&mut self, button: Button, hold_ms: u32) -> Result<(), String> {
        self.actions.push((button, hold_ms));
        Ok(())
    }
    fn flick_right_stick(&mut self, dir: RightStickDir, hold_ms: u32) -> Result<(), String> {
        self.flicks.push((dir, hold_ms));
        Ok(())
    }
    fn name(&self) -> &'static str {
        "DryRun"
    }
    fn is_real(&self) -> bool {
        false
    }
}

/// 拟人节奏：把固定时长换成对数正态分布（真人反应时间的经典分布）。
///
/// 逐条照抄 C# `Core/Input/HumanPacer.cs` —— 参数一个都不改：
///
/// - `sigma = 0.32`：单键 130ms 的实际分布约 70~270ms，覆盖真人典型区间。
///   （旧版这里写的是 0.28，单点分布偏窄，实测从日志时间戳能看出分布不像人。）
/// - **AR(1) 惯性 `φ = 0.35`**：真实操作是成串的 —— 手顺的时候连续几下都快、
///   卡顿时连续几下都慢。独立同分布的对数正态虽然单点分布正确，但在「序列」
///   维度上一眼可辨（自相关恒为 0）。`z_t = φ·z_{t-1} + √(1-φ²)·ε` 保持单位
///   方差不变：只增加序列相关性，不改变单点分布。
/// - `hesitation = 0.02`（约每 50 次操作一次），停顿 300~900ms。
/// - `Sample(base, floor = 40, cap = 4000)`：**下限取 `floor` 与 `base` 的较小者**
///   （保证慢节奏操作如 8 秒等待不会被强行压到 40ms），上限同理。
///
/// 为什么不用普通正态：正态会出负数，而对数正态天然为正且长尾——
/// 正好模拟「偶尔慢一下」的真人手感。
#[derive(Debug, Clone)]
pub struct HumanPacing {
    pub enabled: bool,
    pub jitter_ms: i32,
    /// 对数正态离散度 σ。默认 0.32（与正式版 `DefaultSigma` 一致）。
    sigma: f64,
    /// 「犹豫」概率。默认 0.02（与正式版 `DefaultHesitationProbability` 一致）。
    hesitation_p: f64,
    /// AR(1) 惯性系数 φ。默认 0.35（与正式版 `DefaultMomentum` 一致）。
    momentum: f64,
    /// 上一次采样的标准正态 z（惯性递推用）。
    last_z: f64,
    /// 是否已有 z（首帧不递推，否则第一下永远被压向 0）。
    has_z: bool,
    /// 内部 LCG 状态（不引入 rand 依赖，保证可复现）。
    seed: u64,
}

impl HumanPacing {
    pub const DEFAULT_SIGMA: f64 = 0.32;
    pub const DEFAULT_HESITATION_P: f64 = 0.02;
    pub const DEFAULT_MOMENTUM: f64 = 0.35;

    pub fn new(enabled: bool, jitter_ms: i32) -> Self {
        Self {
            enabled,
            jitter_ms,
            sigma: Self::DEFAULT_SIGMA,
            hesitation_p: Self::DEFAULT_HESITATION_P,
            momentum: Self::DEFAULT_MOMENTUM,
            last_z: 0.0,
            has_z: false,
            seed: 0x9E37_79B9_7F4A_7C15,
        }
    }

    pub fn from_config(cfg: &TimingConfig) -> Self {
        Self::new(cfg.HumanPacingEnabled, cfg.HumanJitterMs)
    }

    /// 可复现的伪随机 [0,1)。
    fn next_f64(&mut self) -> f64 {
        // xorshift64*，够用且无依赖
        self.seed ^= self.seed >> 12;
        self.seed ^= self.seed << 25;
        self.seed ^= self.seed >> 27;
        let v = self.seed.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 11) as f64 / (1u64 << 53) as f64
    }

    /// 标准正态采样（Box–Muller）。
    fn normal(&mut self) -> f64 {
        let u1 = (1.0 - self.next_f64()).max(1e-12); // 避开 log(0)
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).sin()
    }

    /// 带惯性的标准正态采样：AR(1) 递推，方差保持为 1（φ=0 时退化为独立同分布）。
    fn next_z(&mut self) -> f64 {
        let mut z = self.normal();
        if self.momentum > 0.0 && self.has_z {
            let phi = self.momentum;
            z = phi * self.last_z + (1.0 - phi * phi).sqrt() * z;
        }
        self.last_z = z;
        self.has_z = true;
        z
    }

    /// 给定基准时长，算本次实际保持时长。
    ///
    /// 等价于正式版 `HumanPacer.Sample(baseMs)`（floor 40 / cap 4000）。
    ///
    /// 唯一的偏差：`base_ms == 0` 时钳到 1ms 而不是 0 —— 按下与抬起之间至少要
    /// 隔一次输入采样（约 1 帧），0ms 的 tap 在游戏里等同于没按。
    pub fn hold_ms(&mut self, base_ms: u32) -> u32 {
        self.sample(base_ms.max(1), 40, 4000)
    }

    /// 以 `base_ms` 为中位数采样。下限取 `floor` 与 `base` 的较小者
    /// （保证慢节奏操作如 8 秒等待不会被强行压到 40ms），上限同理。
    ///
    /// 关闭拟人时退回「固定值 ± HumanJitterMs 的均匀抖动」。
    pub fn sample(&mut self, base_ms: u32, floor_ms: u32, cap_ms: u32) -> u32 {
        if base_ms == 0 {
            return 0;
        }
        if !self.enabled {
            let j = self.jitter_ms.max(0) as f64;
            if j <= 0.0 {
                return base_ms;
            }
            let r = self.next_f64() * 2.0 - 1.0; // [-1, 1)
            return (base_ms as f64 + r * j).max(1.0).round() as u32;
        }

        let z = self.next_z();
        let ms = (base_ms as f64 * (z * self.sigma).exp()).round();
        let lo = floor_ms.min(base_ms) as f64;
        let hi = cap_ms.max(base_ms) as f64;
        ms.clamp(lo, hi) as u32
    }

    /// 在 `[min_ms, max_ms]` 内取值：以几何中位数 `√(min·max)` 为中心对数正态
    /// 采样，裁剪到区间。
    ///
    /// 对应正式版 `HumanPacer.SampleRange`。为什么用几何中位数而不是算术中位数：
    /// 对数正态在**对数尺度**上才是对称的，130~220ms 这种区间用算术中点
    /// 会让分布明显偏向慢侧。
    pub fn sample_range(&mut self, min_ms: u32, max_ms: u32) -> u32 {
        let lo = min_ms.min(max_ms);
        let hi = min_ms.max(max_ms);
        if hi <= lo {
            return lo;
        }
        let mid = ((lo as f64) * (hi as f64)).sqrt();
        let z = self.next_z();
        let ms = (mid * (z * self.sigma).exp()).round();
        (ms as u32).clamp(lo, hi)
    }

    /// 本次操作前是否插入一次「犹豫」（真人被打断的停顿）。
    pub fn roll_hesitation(&mut self) -> bool {
        if !self.enabled {
            return false;
        }
        self.next_f64() < self.hesitation_p
    }

    /// 「犹豫」停顿时长（正式版 `HesitationMs() => SampleRange(300, 900)`）。
    pub fn hesitation_ms(&mut self) -> u32 {
        self.sample_range(300, 900)
    }

    /// 两次按键之间的间隔（同样走拟人）。
    pub fn gap_ms(&mut self, base_ms: u32) -> u32 {
        self.sample(base_ms, 60, 4000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dryrun_records_actions() {
        let mut pad = DryRunPad::default();
        pad.tap(Button::A, 130).unwrap();
        pad.tap(Button::B, 140).unwrap();
        assert_eq!(pad.actions.len(), 2);
        assert_eq!(pad.actions[0], (Button::A, 130));
        assert!(!pad.is_real());
        assert_eq!(pad.name(), "DryRun");
    }

    #[test]
    fn button_labels_are_chinese() {
        assert_eq!(Button::A.label(), "A");
        assert_eq!(Button::RT.label(), "RT");
        assert_eq!(Button::Up.label(), "十字上");
    }

    #[test]
    fn fixed_mode_without_jitter_returns_base() {
        let mut p = HumanPacing::new(false, 0);
        assert_eq!(p.hold_ms(130), 130);
        assert_eq!(p.hold_ms(1), 1);
    }

    #[test]
    fn fixed_mode_with_jitter_stays_near_base() {
        let mut p = HumanPacing::new(false, 50);
        for _ in 0..200 {
            let v = p.hold_ms(130) as i32;
            assert!(
                (80..=180).contains(&v),
                "抖动后应落在 base±50 附近，实际 {v}"
            );
        }
    }

    #[test]
    fn human_pacing_is_always_positive() {
        let mut p = HumanPacing::new(true, 90);
        for _ in 0..500 {
            assert!(p.hold_ms(1) >= 1, "对数正态也可能极小，但必须 ≥1");
        }
    }

    #[test]
    fn human_pacing_centers_near_base() {
        let mut p = HumanPacing::new(true, 90);
        let base = 130u32;
        let mut sum = 0f64;
        let n = 2000;
        for _ in 0..n {
            sum += p.hold_ms(base) as f64;
        }
        let mean = sum / n as f64;
        // 对数正态中位数 = base，均值略高于中位数
        assert!(
            mean > base as f64 * 0.85 && mean < base as f64 * 2.2,
            "均值应大致围绕 base，实际 {mean:.1}"
        );
    }

    #[test]
    fn human_pacing_has_long_tail() {
        let mut p = HumanPacing::new(true, 90);
        let base = 100u32;
        let mut slow = 0;
        // σ=0.32 时 ln(1.9)/0.32 ≈ 2.0 → 约 2.3% 的样本会超过 1.9 倍。
        // 4000 次里期望约 90 次，门槛设 10 次既能挡住「完全没长尾」，也不会偶发。
        for _ in 0..4000 {
            if p.hold_ms(base) > 190 {
                slow += 1;
            }
        }
        assert!(slow > 10, "拟人节奏必须有长尾，实际只有 {slow} 次偏慢");
    }

    #[test]
    fn hesitation_and_range_follow_the_csharp_parameters() {
        let mut p = HumanPacing::new(true, 90);
        // SampleRange：结果必须落在闭区间内，且分布中心靠几何中位数。
        let mut sum = 0f64;
        for _ in 0..2000 {
            let v = p.sample_range(150, 320);
            assert!((150..=320).contains(&v), "越界：{v}");
            sum += v as f64;
        }
        let mean = sum / 2000.0;
        let geo = (150f64 * 320f64).sqrt(); // ≈ 219
        assert!(
            (mean - geo).abs() < 25.0,
            "SampleRange 中心应接近几何中位数 {geo:.0}，实际 {mean:.1}"
        );

        // 犹豫停顿时长必须落在 300~900。
        for _ in 0..200 {
            let v = p.hesitation_ms();
            assert!((300..=900).contains(&v), "犹豫时长越界：{v}");
        }
    }

    #[test]
    fn slow_operations_are_not_squashed_to_the_floor() {
        // 正式版注释：下限取 floorMs 与 baseMs 的较小者，否则 8 秒等待会被压到 40ms；
        // 上限同理取 capMs 与 baseMs 的**较大**者 —— 否则 8 秒的 base 会被 4000 砍掉。
        let mut p = HumanPacing::new(true, 90);
        let mut v: Vec<u32> = (0..200).map(|_| p.sample(8000, 40, 4000)).collect();
        for x in &v {
            assert!(
                (40..=8000).contains(x),
                "越界：{x}ms（钳位区间应是 [min(40,8000), max(4000,8000)]）"
            );
        }
        v.sort_unstable();
        let median = v[v.len() / 2];
        assert!(
            median > 4000,
            "8 秒等待的中位数应远大于 cap=4000，实际 {median}ms"
        );
    }

    #[test]
    fn momentum_makes_the_sequence_autocorrelated() {
        // 独立同分布的对数正态在序列维度自相关恒为 0，一眼可辨；
        // AR(1) φ=0.35 应让 lag-1 自相关接近 0.35。
        let mut p = HumanPacing::new(true, 0);
        let xs: Vec<f64> = (0..3000).map(|_| (p.hold_ms(400) as f64).ln()).collect();
        let n = xs.len() as f64;
        let mean = xs.iter().sum::<f64>() / n;
        let var: f64 = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n;
        let cov: f64 = xs
            .windows(2)
            .map(|w| (w[0] - mean) * (w[1] - mean))
            .sum::<f64>()
            / (n - 1.0);
        let rho = cov / var;
        assert!(
            rho > 0.2,
            "序列应有惯性（φ=0.35 → ρ≈0.35），实际 lag-1 自相关 {rho:.3}"
        );
    }

    #[test]
    fn pacing_is_reproducible_with_same_seed() {
        let mut a = HumanPacing::new(true, 90);
        let mut b = HumanPacing::new(true, 90);
        for _ in 0..20 {
            assert_eq!(a.hold_ms(130), b.hold_ms(130), "同 seed 必须同序列");
        }
    }

    #[test]
    fn zero_hold_is_clamped() {
        let mut p = HumanPacing::new(true, 0);
        assert!(p.hold_ms(0) >= 1);
    }
}
