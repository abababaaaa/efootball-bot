//! 导航数据模型 —— 与正式版（C# `Shell/NavRoute.cs`）一一对应。
//!
//! ## 三层结构
//!
//! ```text
//!   一级 TopSection：Home / Game / Settings   → 顶栏 3 个页签
//!     ↓
//!   二级 NavMode：10 个页面                    → 左栏按钮
//!     ↓
//!   三级 SubTab：页内互斥页签                  → 中栏顶部
//! ```
//!
//! ## 左栏的两套形态（从官方截图实测得来）
//!
//! | 一级分区 | 左栏标题 | 左栏内容 |
//! |---|---|---|
//! | 首页 | 无 | 只有「环境检测」面板，没有导航按钮 |
//! | 挂机 | `游戏模块` | 国服 / 国际服 / 窗口防卡死 |
//! | 设置 | `设置` | 设置 / 开发者 / 更新 / GitHub / 网络监测 / 日志历史 / 反馈 / 关于 |
//!
//! 所以「左栏按钮」不是 `NavMode` 的子集 —— 挂机页那三个按钮里，前两个是
//! **服务器切换**（不是页面），第三个是工具。用 [`RailItem`] / [`RailTarget`]
//! 表达这个差异，避免硬塞进 `NavMode`。

use bot_core::ServerRegion;
use gpui_ce_kit as gpui;

/// 顶部一级分区。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopSection {
    Home,
    Game,
    Settings,
}

impl TopSection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "首页",
            Self::Game => "挂机",
            Self::Settings => "设置",
        }
    }

    pub const ALL: [Self; 3] = [Self::Home, Self::Game, Self::Settings];
}

/// 一个「页面」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavMode {
    Home,
    Game,
    Settings,
    DevTools,
    Update,
    GitHub,
    Network,
    LogViewer,
    Feedback,
    About,
}

impl NavMode {
    /// 全部页面（顺序即 `subs` 数组下标）。
    pub const ALL: [Self; 10] = [
        Self::Home,
        Self::Game,
        Self::Settings,
        Self::DevTools,
        Self::Update,
        Self::GitHub,
        Self::Network,
        Self::LogViewer,
        Self::Feedback,
        Self::About,
    ];

    /// 稳定下标，用来给每个页面各存一份「三级页签索引」。
    pub fn index(self) -> usize {
        match self {
            Self::Home => 0,
            Self::Game => 1,
            Self::Settings => 2,
            Self::DevTools => 3,
            Self::Update => 4,
            Self::GitHub => 5,
            Self::Network => 6,
            Self::LogViewer => 7,
            Self::Feedback => 8,
            Self::About => 9,
        }
    }

    /// 本页的三级页签文字。
    pub fn subtabs(self) -> &'static [&'static str] {
        match self {
            Self::Game => &GAME_INTL_TABS,
            Self::Settings => &SETTINGS_TABS,
            // 开发者页在正式版里没有三级页签条（直接是一串调试卡片）
            Self::DevTools => &[],
            Self::Update => &UPDATE_TABS,
            Self::GitHub => &GITHUB_TABS,
            Self::Network => &NETWORK_TABS,
            Self::Feedback => &FEEDBACK_TABS,
            _ => &[],
        }
    }

    /// 三级页签表：挂机页按 region 分国际服/国服两套，其余页与 region 无关。
    pub fn subtabs_for(self, region: ServerRegion) -> &'static [&'static str] {
        if self == Self::Game && region == ServerRegion::Cn {
            return &GAME_CN_TABS;
        }
        self.subtabs()
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "首页",
            Self::Game => "挂机",
            Self::Settings => "设置",
            Self::DevTools => "开发者",
            Self::Update => "更新",
            Self::GitHub => "GitHub",
            Self::Network => "网络监测",
            Self::LogViewer => "日志历史",
            Self::Feedback => "反馈",
            Self::About => "关于",
        }
    }

    /// 左栏按钮的悬停提示（照抄正式版 ToolTip）。
    pub fn hint(self) -> &'static str {
        match self {
            Self::Home => "总览与快速开始",
            Self::Game => "选择模块、启动会话、观察状态与日志",
            Self::Settings => "防检测、画面与性能、手柄与输入、挂机与日志",
            Self::DevTools => "开发者选项：训练数据采集、单步排障等调试功能",
            Self::Update => "检查更新与更新通道",
            Self::GitHub => "GitHub 访问加速（FastGithub 内核：hosts 择优直连）、镜像下载加速与域名延迟测速",
            Self::Network => "国际服服务器延迟测试与游戏内连接监控（Npcap + 悬浮窗）",
            Self::LogViewer => "查看历史运行日志（按日期与级别筛选）",
            Self::Feedback => "生成反馈包一键报问题（系统环境、日志与崩溃记录打包）",
            Self::About => "声明与版权信息",
        }
    }

    /// 归属的一级分区。
    pub fn section(self) -> TopSection {
        match self {
            Self::Home => TopSection::Home,
            Self::Game => TopSection::Game,
            _ => TopSection::Settings,
        }
    }

    /// 该页对应的一级分区起始页（点顶栏页签时跳到这里）。
    pub fn section_entry(section: TopSection) -> Self {
        match section {
            TopSection::Home => Self::Home,
            TopSection::Game => Self::Game,
            TopSection::Settings => Self::Settings,
        }
    }

    /// 左栏图标。用 Lucide 全集里的名字（`assets/icons` 有 1830 个 svg）。
    pub fn icon(self) -> gpui::assets::IconName {
        use gpui::assets::IconName as I;
        match self {
            Self::Home => I::House,
            Self::Game => I::Play,
            Self::Settings => I::Settings,
            Self::DevTools => I::Code,
            Self::Update => I::Download,
            Self::GitHub => I::Github,
            Self::Network => I::Globe,
            Self::LogViewer => I::FileText,
            Self::Feedback => I::MessageCircle,
            Self::About => I::Info,
        }
    }
}

/// 左栏内置工具入口（与国服/国际服同级显示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailTool {
    Plan,
    History,
    Check,
}

/// 左栏一个按钮点了之后干什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailTarget {
    /// 切到某个页面。
    Mode(NavMode),
    /// 切服务器（挂机页专用，不换页面）。
    Region(ServerRegion),
    /// 打开任务编排 / 执行记录 / 资源检查。
    Tool(RailTool),
    /// 打开「窗口防卡死」工具（挂机页专用）。
    ParkTool,
}

/// 左栏一个按钮。
#[derive(Debug, Clone, Copy)]
pub struct RailItem {
    /// 按钮文字。挂机页的服务器按钮是两行（主标题 + 副标题），副标题单独给。
    pub label: &'static str,
    pub sub: Option<&'static str>,
    pub icon: gpui::assets::IconName,
    pub target: RailTarget,
}

/// 左栏一组（带标题）。
#[derive(Debug, Clone, Copy)]
pub struct Rail {
    /// 左栏顶部的小标题；`None` = 不显示标题（首页）。
    pub title: Option<&'static str>,
    pub items: &'static [RailItem],
}

const SETTINGS_RAIL: Rail = Rail {
    title: Some("设置"),
    items: &[
        RailItem {
            label: "设置",
            sub: None,
            icon: gpui::assets::IconName::Settings,
            target: RailTarget::Mode(NavMode::Settings),
        },
        RailItem {
            label: "开发者",
            sub: None,
            icon: gpui::assets::IconName::Code,
            target: RailTarget::Mode(NavMode::DevTools),
        },
        RailItem {
            label: "更新",
            sub: None,
            icon: gpui::assets::IconName::Download,
            target: RailTarget::Mode(NavMode::Update),
        },
        RailItem {
            label: "GitHub",
            sub: None,
            icon: gpui::assets::IconName::Github,
            target: RailTarget::Mode(NavMode::GitHub),
        },
        RailItem {
            label: "网络监测",
            sub: None,
            icon: gpui::assets::IconName::Globe,
            target: RailTarget::Mode(NavMode::Network),
        },
        RailItem {
            label: "日志历史",
            sub: None,
            icon: gpui::assets::IconName::FileText,
            target: RailTarget::Mode(NavMode::LogViewer),
        },
        RailItem {
            label: "反馈",
            sub: None,
            icon: gpui::assets::IconName::MessageCircle,
            target: RailTarget::Mode(NavMode::Feedback),
        },
        RailItem {
            label: "关于",
            sub: None,
            icon: gpui::assets::IconName::Info,
            target: RailTarget::Mode(NavMode::About),
        },
    ],
};

const GAME_RAIL: Rail = Rail {
    title: Some("游戏模块"),
    items: &[
        RailItem {
            label: "国服",
            sub: Some("网易 · 实况足球在线"),
            icon: gpui::assets::IconName::Globe,
            target: RailTarget::Region(ServerRegion::Cn),
        },
        RailItem {
            label: "国际服",
            sub: Some("Steam PC 版"),
            icon: gpui::assets::IconName::Globe,
            target: RailTarget::Region(ServerRegion::Intl),
        },
        RailItem {
            label: "任务编排",
            sub: None,
            icon: gpui::assets::IconName::ListOrdered,
            target: RailTarget::Tool(RailTool::Plan),
        },
        RailItem {
            label: "执行记录",
            sub: None,
            icon: gpui::assets::IconName::Clock,
            target: RailTarget::Tool(RailTool::History),
        },
        RailItem {
            label: "资源检查",
            sub: None,
            icon: gpui::assets::IconName::ShieldCheck,
            target: RailTarget::Tool(RailTool::Check),
        },
        RailItem {
            label: "窗口防卡死",
            sub: None,
            icon: gpui::assets::IconName::Frame,
            target: RailTarget::ParkTool,
        },
    ],
};

/// 首页没有导航按钮（左栏只有环境检测）。
const HOME_RAIL: Rail = Rail {
    title: None,
    items: &[],
};

/// 按当前页面取左栏布局。
pub fn rail_for(mode: NavMode) -> Rail {
    match mode.section() {
        TopSection::Home => HOME_RAIL,
        TopSection::Game => GAME_RAIL,
        TopSection::Settings => SETTINGS_RAIL,
    }
}

/// 右栏形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightColumn {
    /// 整块收起（首页）。
    Hidden,
    /// 只剩一条 40 逻辑宽的窄条 + 展开按钮（设置类页面）。
    Collapsed,
    /// 完整 319 逻辑宽（挂机页）。
    Full,
}

impl NavMode {
    pub fn right_column(self) -> RightColumn {
        match self.section() {
            TopSection::Home => RightColumn::Hidden,
            TopSection::Game => RightColumn::Full,
            TopSection::Settings => RightColumn::Collapsed,
        }
    }
}

/// 设置页的 4 个子页签。
pub const SETTINGS_TABS: [&str; 4] = ["防检测", "画面与性能", "手柄与输入", "挂机与日志"];

/// 更新页的 2 个子页签。
pub const UPDATE_TABS: [&str; 2] = ["自动更新", "更新日志"];

/// GitHub 页的 2 个子页签。
pub const GITHUB_TABS: [&str; 2] = ["访问加速", "域名测速"];

/// 网络监测页的 3 个子页签。
pub const NETWORK_TABS: [&str; 3] = ["服务器测速", "游戏内监控", "对战线路"];

/// 反馈页的 2 个子页签。
pub const FEEDBACK_TABS: [&str; 2] = ["诊断报告", "反馈交流"];

/// 国际服挂机页的 5 个子页签。
pub const GAME_INTL_TABS: [&str; 5] = ["赛前快捷设置", "我的联赛", "周活动", "AI 天梯联赛", "种马培训"];

/// 国服挂机页的 5 个子页签。
pub const GAME_CN_TABS: [&str; 5] = ["赛前快捷设置", "天梯巅峰赛", "周活动", "我的联赛", "礼包码"];

/// 挂机页三级页签 → 模块 id（国际服），下标与 [`GAME_INTL_TABS`] 一一对应。
///
/// 正式版里这五个页签就是五个模块：点页签 = 切模块，卡片标题跟着变
/// （「我的联赛挂机」/「周活动挂机」/…）。Rust 版之前只切了页签索引、
/// 没切 `selected_module`，所以五个页签长得一模一样——这是这层映射存在的理由。
pub const GAME_INTL_MODULE_IDS: [&str; 5] = [
    bot_core::catalog::ids::INTL_PRE_MATCH,
    bot_core::catalog::ids::INTL_LEAGUE,
    bot_core::catalog::ids::INTL_WEEKLY,
    bot_core::catalog::ids::INTL_LADDER,
    bot_core::catalog::ids::INTL_STUD_TRAIN,
];

/// 挂机页三级页签 → 模块 id（国服），下标与 [`GAME_CN_TABS`] 一一对应。
pub const GAME_CN_MODULE_IDS: [&str; 5] = [
    bot_core::catalog::ids::CN_PRE_MATCH,
    bot_core::catalog::ids::CN_DAILY,
    bot_core::catalog::ids::CN_WEEKLY,
    bot_core::catalog::ids::CN_MY_LEAGUE,
    bot_core::catalog::ids::CN_GIFT_CODE,
];

/// 某个服务器下，挂机页页签对应的模块 id 表。
pub fn game_module_ids(region: ServerRegion) -> &'static [&'static str] {
    if region == ServerRegion::Cn {
        &GAME_CN_MODULE_IDS
    } else {
        &GAME_INTL_MODULE_IDS
    }
}

/// 反查：某模块在挂机页里是第几个页签（不在表里返回 None）。
pub fn game_subtab_of(region: ServerRegion, module_id: &str) -> Option<usize> {
    game_module_ids(region)
        .iter()
        .position(|id| *id == module_id)
}

/// `--page` 深链别名（照抄正式版 `NavKey.Aliases`）。
///
/// 二级段（`settings:display`）由 [`parse_sub_index`] 单独解析。
pub fn parse_page_alias(raw: &str) -> Option<NavMode> {
    let key = raw.trim().to_ascii_lowercase();
    let key = key.split(':').next().unwrap_or(&key);
    Some(match key {
        "home" => NavMode::Home,
        "game" | "play" => NavMode::Game,
        "settings" | "setting" => NavMode::Settings,
        "dev" | "devtools" => NavMode::DevTools,
        "update" => NavMode::Update,
        "github" | "gh" => NavMode::GitHub,
        "network" | "net" => NavMode::Network,
        "logs" | "log" => NavMode::LogViewer,
        "feedback" => NavMode::Feedback,
        "about" => NavMode::About,
        _ => return None,
    })
}

/// 解析 `--page settings:display` 的二级段，返回子页签索引。
///
/// 正式版二级段取值（`MainWindow.Shell.cs::ShowPage`）：设置页是
/// `important / display / input / daily / dev`；更新/GitHub/网络/反馈是纯数字索引。
pub fn parse_sub_index(mode: NavMode, raw: &str) -> Option<usize> {
    // 调用方（parse_page_deep）已经把 `page:sub` 切过一次，这里拿到的就是纯二级段；
    // 也兼容外部直接传整串 `page:sub` 的情况。
    let raw = raw.trim().to_ascii_lowercase();
    let sub = raw.split(':').nth(1).unwrap_or(&raw).to_string();
    if sub.is_empty() {
        return None;
    }
    if let Ok(ix) = sub.parse::<usize>() {
        return Some(ix);
    }
    match (mode, sub.as_str()) {
        (NavMode::Settings | NavMode::DevTools, "important") => Some(0),
        (NavMode::Settings | NavMode::DevTools, "display") => Some(1),
        (NavMode::Settings | NavMode::DevTools, "input") => Some(2),
        (NavMode::Settings | NavMode::DevTools, "daily") => Some(3),
        (NavMode::Settings | NavMode::DevTools, "dev") => Some(3),
        (NavMode::Game, "cn") | (NavMode::Game, "国服") => Some(1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_top_sections() {
        assert_eq!(TopSection::ALL.len(), 3, "正式版只有首页/挂机/设置三个一级分区");
    }

    #[test]
    fn every_mode_has_section_and_icon() {
        // 只要编译得过就说明 10 个值都有 icon()
        for m in [
            NavMode::Home,
            NavMode::Game,
            NavMode::Settings,
            NavMode::DevTools,
            NavMode::Update,
            NavMode::GitHub,
            NavMode::Network,
            NavMode::LogViewer,
            NavMode::Feedback,
            NavMode::About,
        ] {
            let _ = m.section();
            let _ = m.icon();
            let _ = m.right_column();
        }
    }

    #[test]
    fn home_has_no_rail_buttons() {
        // 官方首页左栏只有环境检测面板，没有导航按钮
        assert!(rail_for(NavMode::Home).items.is_empty());
        assert_eq!(rail_for(NavMode::Home).title, None);
    }

    #[test]
    fn game_rail_has_regions_tools_and_park() {
        let rail = rail_for(NavMode::Game);
        assert_eq!(rail.title, Some("游戏模块"));
        assert_eq!(
            rail.items.len(),
            6,
            "国服 / 国际服 / 任务编排 / 执行记录 / 资源检查 / 窗口防卡死"
        );
        assert!(matches!(
            rail.items[0].target,
            RailTarget::Region(ServerRegion::Cn)
        ));
        assert!(matches!(
            rail.items[1].target,
            RailTarget::Region(ServerRegion::Intl)
        ));
        assert!(matches!(
            rail.items[2].target,
            RailTarget::Tool(RailTool::Plan)
        ));
        assert!(matches!(
            rail.items[3].target,
            RailTarget::Tool(RailTool::History)
        ));
        assert!(matches!(
            rail.items[4].target,
            RailTarget::Tool(RailTool::Check)
        ));
        assert!(matches!(rail.items[5].target, RailTarget::ParkTool));
    }

    #[test]
    fn settings_rail_covers_all_settings_pages() {
        let rail = rail_for(NavMode::Settings);
        let mut modes: Vec<NavMode> = rail
            .items
            .iter()
            .filter_map(|i| match i.target {
                RailTarget::Mode(m) => Some(m),
                _ => None,
            })
            .collect();
        modes.sort_by_key(|m| format!("{m:?}"));
        assert_eq!(modes.len(), 8, "官方左栏设置区正好 8 项");
        for m in [
            NavMode::Settings,
            NavMode::DevTools,
            NavMode::Update,
            NavMode::GitHub,
            NavMode::Network,
            NavMode::LogViewer,
            NavMode::Feedback,
            NavMode::About,
        ] {
            assert!(modes.contains(&m), "{} 不在左栏里", m.label());
        }
    }

    #[test]
    fn right_column_shape_per_section() {
        assert_eq!(NavMode::Home.right_column(), RightColumn::Hidden);
        assert_eq!(NavMode::Game.right_column(), RightColumn::Full);
        assert_eq!(NavMode::Settings.right_column(), RightColumn::Collapsed);
        assert_eq!(NavMode::About.right_column(), RightColumn::Collapsed);
    }

    #[test]
    fn subtab_tables_match_official() {
        assert_eq!(SETTINGS_TABS.len(), 4);
        assert_eq!(UPDATE_TABS.len(), 2);
        assert_eq!(GITHUB_TABS.len(), 2);
        assert_eq!(NETWORK_TABS.len(), 3);
        assert_eq!(FEEDBACK_TABS.len(), 2);
        assert_eq!(GAME_INTL_TABS.len(), 5);
        assert_eq!(GAME_CN_TABS.len(), 5);
        // 页签表与模块 id 表必须等长，否则点页签切不到对应模块
        assert_eq!(GAME_INTL_MODULE_IDS.len(), GAME_INTL_TABS.len());
        assert_eq!(GAME_CN_MODULE_IDS.len(), GAME_CN_TABS.len());
    }

    #[test]
    fn game_module_ids_resolve_and_round_trip() {
        for region in [ServerRegion::Intl, ServerRegion::Cn] {
            for (ix, id) in game_module_ids(region).iter().enumerate() {
                let module = bot_core::catalog::find(id)
                    .unwrap_or_else(|| panic!("{region:?} 页签 {ix} 的模块 id {id} 不在注册表里"));
                assert_eq!(
                    module.server, region,
                    "{id} 的服务器与页签所在服务器不一致"
                );
                assert_eq!(game_subtab_of(region, id), Some(ix));
            }
        }
        assert_eq!(game_subtab_of(ServerRegion::Intl, "nope"), None);
    }

    #[test]
    fn page_alias_parses() {
        assert_eq!(parse_page_alias("home"), Some(NavMode::Home));
        assert_eq!(parse_page_alias("play"), Some(NavMode::Game));
        assert_eq!(parse_page_alias("settings:display"), Some(NavMode::Settings));
        assert_eq!(parse_page_alias("logs"), Some(NavMode::LogViewer));
        assert_eq!(parse_page_alias("nope"), None);
    }

    #[test]
    fn sub_index_parses() {
        assert_eq!(parse_sub_index(NavMode::Settings, "settings:display"), Some(1));
        assert_eq!(parse_sub_index(NavMode::Settings, "settings:daily"), Some(3));
        assert_eq!(parse_sub_index(NavMode::Update, "update:1"), Some(1));
        assert_eq!(parse_sub_index(NavMode::Settings, "settings"), None);
        assert_eq!(parse_sub_index(NavMode::Settings, "settings:nope"), None);
    }
}
