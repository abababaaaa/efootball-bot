//! bot-sys —— 系统层：差量补丁、模型包检查、路径解析。
//!
//! 对应 C# `Core/System`（6,452 行）里**不依赖游戏画面**的部分。
//! 这些逻辑只跟文件、字节、路径打交道，所以能完整单测。
//!
//! ## 为什么先做这块
//!
//! `Core/System` 里大部分是网络/驱动/显示相关的（`FastGithubKernel` 751 行、
//! `NetworkToolkit` 449 行、`VirtualDisplayManager` 238 行），那些要跟系统 API
//! 和外部服务打交道，验收成本高。
//!
//! 而 `DeltaPatch`（222 行）是**纯算法**：内容定义分块 + 补丁编解码。
//! 它不碰网络、不碰设备，却能带来实打实的收益（更新包从 26MB 降到几 MB）。

pub mod applier;
pub mod audio;
pub mod clock;
pub mod deltapatch;
pub mod diag;
pub mod exec;
pub mod filelog;
pub mod gamepath;
pub mod giftcodes;
pub mod hotkey;
pub mod jobguard;
pub mod kernel;
pub mod legacy;
pub mod http;
pub mod modelpack;
pub mod netprobe;
pub mod netroute;
pub mod npcap;
pub mod notify;
pub mod notify_feed;
pub mod orphan;
pub mod overlay;
pub mod park;
pub mod power;
pub mod proxy;
pub mod servers;
pub mod shell;
pub mod signed;
pub mod single_instance;
pub mod steam_input;
pub mod ultrawide;
pub mod update;
pub mod winpos;
pub mod zipw;

pub use deltapatch::{apply_patch, create_patch, describe_patch, PatchError};
pub use clock::{days_from_civil, local_day_and_minute};
pub use filelog::{FileLogger, Level as LogLevel};
pub use park::{
    has_park_record, try_restore_from_record, BackgroundParker, ParkRecord,
};
pub use proxy::DeployReport;
pub use modelpack::{
    describe_missing, find_complete_models_dir, missing_models, models_present, REQUIRED_MODELS,
};
pub use single_instance::{activate_existing, acquire, SingleInstance, MUTEX_NAME};
pub use winpos::{bring_current_process_window_to_front, is_fullscreen, move_onscreen};
