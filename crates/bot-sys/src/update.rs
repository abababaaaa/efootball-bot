//! R2 与 GitHub 只提供传输，两个源共用同一份签名清单。
//! 仅在用户确认后由界面启动安装。签名失败不能降级到 Release 正文中的哈希。

use crate::http;

/// 正式版内置的主源地址（公开 R2 桶，匿名可读）。
pub const BUILTIN_PRIMARY_BASE_URL: &str = "https://pub-5f1aff2ad4fd4fd4a12a51f3e73fa02a.r2.dev";

/// 默认仓库（与正式版 `Updater.DefaultRepository` 一致）。
pub const DEFAULT_REPOSITORY: &str = "abababaaaa/efootball-bot";

/// GitHub 加速镜像前缀，顺序即优先级。
///
/// 与正式版 `FastGithubKernel.MirrorPrefixes` 逐条对齐——顺序不同会导致
/// 同一个更新包在两边走不同线路，出问题不好对账。
pub const MIRROR_PREFIXES: [&str; 4] = [
    "https://ghfast.top/",
    "https://ghproxy.net/",
    "https://gh-proxy.com/",
    "https://mirror.ghproxy.com/",
];

/// 差量补丁条目（`latest-rust.json` 里的 `Deltas` 数组元素）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeltaEntry {
    /// 源版本号（如 `"7.5.6"`），仅当本机版本与之匹配时使用。
    pub from_version: String,
    /// 源 exe 的 SHA256（可选，下载前先本地比对，不符直接跳过下载省流量）。
    pub from_sha256: Option<String>,
    /// 补丁文件名（纯文件名，如 `Ebot-r-7.5.6-to-7.5.7.ebdp`）。
    pub file: String,
    /// 补丁字节数。
    pub size: i64,
    /// 补丁自身的 SHA256（可选）。
    pub sha256: Option<String>,
}

/// 主源清单（CI 发版时写进桶里）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Manifest {
    pub history: Vec<(String, String)>,
    pub body: Option<String>,
    pub published_at: Option<String>,
    pub prerelease: Option<bool>,
    pub version: String,
    pub size: i64,
    pub sha256: Option<String>,
    /// 桶内二进制文件名（带版本号，正式版与测试版互不覆盖）；老清单没有则回退固定名。
    pub file: Option<String>,
    /// 差量补丁清单（针对最近几个旧版本，命中时可免下载整包 exe）。
    pub deltas: Vec<DeltaEntry>,
}

/// 检查结论。
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// 已是最新（带当前版本号，直接展示）。
    UpToDate(String),
    /// 有新版本。
    Available(UpdateInfo),
    /// 检查本身失败。
    Error(String),
}

/// 一个新版本的全部信息，够「立即更新」直接开工。
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateInfo {
    pub published_at: Option<String>,
    pub prerelease: Option<bool>,
    pub from_github: bool,
    pub version: String,
    pub name: String,
    /// 同一份字节的多个来源，任一成功即可（**不是**分卷拼接）。
    pub urls: Vec<String>,
    pub total_bytes: i64,
    pub body: Option<String>,
    /// true = 裸 exe（下载后直接替换本体）；false = zip（解压整目录覆盖）。
    pub single_executable: bool,
    pub expected_sha256: Option<String>,
    /// 匹配当前版本的差量补丁下载候选（空 = 无可用差量，直接走整包）。
    pub delta_urls: Vec<String>,
    /// 差量补丁大小（字节）。
    pub delta_bytes: i64,
    /// 差量补丁自身的 SHA256（可选）。
    pub delta_sha256: Option<String>,
    /// 差量补丁要求的旧版 exe SHA256（可选，下载前先本地自检）。
    pub delta_from_sha256: Option<String>,
}

// ---------------------------------------------------------------- 版本号

/// 解析 `1.2.3` / `1.2.3.4` / `v1.2.3` 成可比较的四段。
///
/// 为什么不用 semver crate：正式版版本是 4 段（测试版 `2.0.5.4`），
/// semver 只认 3 段会直接解析失败，而 4 段恰恰是必须支持的那种。
fn parse_version(s: &str) -> Option<[u32; 4]> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() {
        return None;
    }
    let mut out = [0u32; 4];
    let mut n = 0;
    for part in s.split('.') {
        if n >= 4 {
            return None;
        }
        // 允许 `1.2.3-beta` 这种：取数字前缀，后缀忽略（只判新旧的场合够用）。
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        out[n] = digits.parse().ok()?;
        n += 1;
    }
    if n == 0 {
        None
    } else {
        Some(out)
    }
}

/// `a` 是否比 `b` 新。任一方解析不出来都返回 false（宁可不提示，也不误报）。
pub fn is_newer(a: &str, b: &str) -> bool {
    match (parse_version(a), parse_version(b)) {
        (Some(x), Some(y)) => x > y,
        _ => false,
    }
}

/// 版本号展示：末段为 0 时省掉（正式版 `2.0.6.0` → `v2.0.6`）。
pub fn format_version(raw: &str) -> String {
    match parse_version(raw) {
        Some(v) => {
            if v[3] == 0 {
                format!("v{}.{}.{}", v[0], v[1], v[2])
            } else {
                format!("v{}.{}.{}.{}", v[0], v[1], v[2], v[3])
            }
        }
        None => format!("v{raw}"),
    }
}

// ---------------------------------------------------------------- 清单解析

/// 从 `latest.json` 正文里取清单。
///
/// **手写极简 JSON 取值而不是引 serde**：这份清单只有 4 个平铺字段，
/// 而 `serde` 已经在 workspace 依赖里，用它也就两行——但主源清单是
/// 不可信输入，`serde_json::Value` 的路径取值比 `#[derive(Deserialize)]`
/// 更容易对「字段缺失/类型错」做容错（旧清单可能没有 `file` 字段）。
pub fn parse_manifest(text: &str) -> Option<Manifest> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let version = v.get("Version").or_else(|| v.get("version"))?.as_str()?.to_string();
    let size = v
        .get("Size")
        .or_else(|| v.get("size"))
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    let sha256 = v
        .get("Sha256")
        .or_else(|| v.get("sha256"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));
    let file = v
        .get("File")
        .or_else(|| v.get("file"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());
    let mut deltas = Vec::new();
    if let Some(arr) = v
        .get("Deltas")
        .or_else(|| v.get("deltas"))
        .and_then(|x| x.as_array())
    {
        for item in arr {
            let Some(from_version) = item
                .get("FromVersion")
                .or_else(|| item.get("from_version"))
                .or_else(|| item.get("fromVersion"))
                .and_then(|x| x.as_str())
                .map(|s| s.trim().trim_start_matches(['v', 'V']).to_string())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(dfile) = item
                .get("File")
                .or_else(|| item.get("file"))
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\\') && !s.contains(".."))
            else {
                continue;
            };
            let dsize = item
                .get("Size")
                .or_else(|| item.get("size"))
                .and_then(|x| x.as_i64())
                .unwrap_or(0);
            let dsha = item
                .get("Sha256")
                .or_else(|| item.get("sha256"))
                .and_then(|x| x.as_str())
                .map(|s| s.to_ascii_lowercase())
                .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));
            let fsha = item
                .get("FromSha256")
                .or_else(|| item.get("from_sha256"))
                .or_else(|| item.get("fromSha256"))
                .and_then(|x| x.as_str())
                .map(|s| s.to_ascii_lowercase())
                .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));
            deltas.push(DeltaEntry {
                from_version,
                from_sha256: fsha,
                file: dfile,
                size: dsize,
                sha256: dsha,
            });
        }
    }
    Some(Manifest {
        history: v.get("history").and_then(|x| x.as_array()).into_iter().flatten()
            .filter_map(|r| Some((r.get("version")?.as_str()?.to_owned(),
                                  r.get("body")?.as_str()?.to_owned())))
            .collect(),
        body: v.get("body").and_then(|x| x.as_str()).map(str::to_owned),
        published_at: v.get("published_at").and_then(|x| x.as_str()).map(str::to_owned),
        prerelease: v.get("prerelease").and_then(|x| x.as_bool()),
        version,
        size,
        sha256,
        file,
        deltas,
    })
}

/// 清单里的文件名是不可信输入，只允许「纯文件名」，拼不出桶外路径。
pub fn safe_file_name(raw: Option<&str>, fallback: &str) -> String {
    let Some(name) = raw else {
        return fallback.to_string();
    };
    let name = name.trim();
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains(':')
    {
        return fallback.to_string();
    }
    name.to_string()
}

/// 从 Release 正文里解析 CI 追加的 `SHA256 文件名: 64位十六进制`。
///
/// 旧版 Release 没有这一行 → 返回 None（不做校验），行为与历史版本一致。
pub fn parse_expected_sha256(body: &str, asset_name: &str) -> Option<String> {
    if body.is_empty() || asset_name.is_empty() {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    let needle = format!("sha256 {}", asset_name.to_ascii_lowercase());
    let mut from = 0usize;
    while let Some(pos) = lower[from..].find(&needle) {
        let start = from + pos + needle.len();
        let rest = &body[start..];
        // 形如 ` xxx: <64 hex>`：跳过冒号前的空白与冒号自己
        if let Some(colon) = rest.find(':') {
            let tail: String = rest[colon + 1..]
                .trim_start()
                .chars()
                .take(64)
                .collect();
            if tail.len() == 64 && tail.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(tail.to_ascii_lowercase());
            }
        }
        from = start;
        if from >= lower.len() {
            break;
        }
    }
    None
}

// ---------------------------------------------------------------- 下载地址

/// 把 GitHub 原始链接套上镜像前缀，并带上 GitHub 直连兜底。
///
/// 先去已有前缀再套，避免「镜像套镜像」。
pub fn with_mirrors(github_url: &str, default_mirror: Option<&str>) -> Vec<String> {
    let stripped = strip_mirror(github_url);
    // GitHub 加速镜像只是在 URL 前面拼自己的域名，它们只能代理 github.com 的资源。
    // 非 GitHub 的地址（主源 R2、企业内网镜像、本地桩）套上去只会得到一个 404，
    // 白等 4 × 8 秒超时才轮到真正的地址 —— 实测自建地址要走完 32 秒。
    if !stripped.starts_with("https://github.com/") && !stripped.starts_with("http://github.com/") {
        return vec![stripped.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let preferred = default_mirror
        .map(|s| normalize_mirror(s))
        .unwrap_or_else(|| MIRROR_PREFIXES[0].to_string());
    for prefix in std::iter::once(preferred.as_str()).chain(MIRROR_PREFIXES.iter().copied()) {
        let url = format!("{prefix}{stripped}");
        if !out.contains(&url) {
            out.push(url);
        }
    }
    out.push(stripped.to_string());
    out
}

/// 归一化镜像前缀：空串保持空（= 直连），有值则补尾斜杠。
fn normalize_prefix(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.ends_with('/') {
        t.to_string()
    } else {
        format!("{t}/")
    }
}

fn normalize_mirror(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() || !(t.starts_with("http://") || t.starts_with("https://")) {
        return MIRROR_PREFIXES[0].to_string();
    }
    if t.ends_with('/') {
        t.to_string()
    } else {
        format!("{t}/")
    }
}

fn strip_mirror(url: &str) -> String {
    for prefix in MIRROR_PREFIXES {
        if let Some(rest) = url.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    url.trim().to_string()
}

/// 组装候选下载地址：主源直连（仅 exe）→ 各镜像 → GitHub 直连。
pub fn build_download_urls(
    repository: &str,
    primary_base: &str,
    version: &str,
    file_name: &str,
    default_mirror: Option<&str>,
) -> Vec<String> {
    let gh = format!("https://github.com/{repository}/releases/download/v{version}/{file_name}");
    let mut urls: Vec<String> = Vec::new();
    let lower_name = file_name.to_ascii_lowercase();
    if !primary_base.is_empty() && (lower_name.ends_with(".exe") || lower_name.ends_with(".ebdp")) {
        urls.push(format!("{}/{file_name}", primary_base.trim_end_matches('/')));
    }
    for u in with_mirrors(&gh, default_mirror) {
        if !urls.contains(&u) {
            urls.push(u);
        }
    }
    urls
}

// ---------------------------------------------------------------- 镜像测速

/// 镜像测速样本：上游自己的 39 KB 小 Release 资产。
///
/// 为什么不用大文件：测的是「这条镜像线路通不通、多快」，不是带宽上限。
/// 39 KB 就够走出 TCP + TLS + 首包，而且失败了代价很小。
pub const MIRROR_SAMPLE_URL: &str =
    "https://github.com/Yoolk233/FastGithub/releases/download/fast/FastGithub-1.2.0-.zip";

/// 单条镜像的测速结果。
#[derive(Debug, Clone, PartialEq)]
pub struct MirrorProbe {
    /// 归一化后的前缀（一定以 `/` 结尾）。
    pub prefix: String,
    /// 毫秒；`-1` = 失败。
    pub ms: i64,
    /// HTTP 状态码；`0` = 连不上。
    pub status: u32,
}

impl MirrorProbe {
    pub fn ok(&self) -> bool {
        self.ms >= 0 && (200..400).contains(&self.status)
    }
    pub fn summary(&self) -> String {
        let host = http::host_of(&self.prefix).unwrap_or_else(|| self.prefix.clone());
        if self.ok() {
            format!("{host}  {} ms", self.ms)
        } else if self.status == 0 {
            format!("{host}  连不上")
        } else {
            format!("{host}  HTTP {}", self.status)
        }
    }
}

/// 测一条镜像：把样本地址套上前缀后真的发一次请求并计时。
///
/// 口径与正式版 `FastGithubKernel.ProbeMirrorAsync` **不完全相同**，如实说明：
/// 正式版用 `ResponseHeadersRead`，只计到响应头；我们这套 WinHTTP 客户端是
/// 「收完整个响应体才返回」，所以这里测的是「连上 + 拿完 39 KB 样本」。
/// 样本只有 39 KB，在宽带上是几十毫秒量级，对排序结论影响可以忽略；
/// 真正的差别是**失败判定更严格**（拿不完就算失败），这是好事。
pub fn probe_mirror(prefix: &str) -> MirrorProbe {
    // 空前缀 = GitHub 直连（不是「用默认镜像」）。`normalize_mirror` 会把空串
    // 兜成第一个预设镜像，那是给界面下拉用的语义，这里必须分开。
    let prefix = normalize_prefix(prefix);
    let url = format!("{prefix}{MIRROR_SAMPLE_URL}");
    let started = std::time::Instant::now();
    match http::get(&url, "User-Agent: EfootballBot") {
        Ok(resp) => MirrorProbe {
            prefix,
            ms: started.elapsed().as_millis() as i64,
            status: resp.status,
        },
        Err(_) => MirrorProbe {
            prefix,
            ms: -1,
            status: 0,
        },
    }
}

/// 并发测所有镜像（含 GitHub 直连），按耗时升序（失败的排最后）。
///
/// 用线程而不是串行：串行最坏情况是 5 × 8 秒超时 = 40 秒，用户会以为卡死。
pub fn probe_mirrors(default_mirror: Option<&str>) -> Vec<MirrorProbe> {
    let mut targets: Vec<String> = Vec::new();
    if let Some(d) = default_mirror {
        targets.push(normalize_mirror(d));
    }
    for p in MIRROR_PREFIXES {
        let n = normalize_mirror(p);
        if !targets.contains(&n) {
            targets.push(n);
        }
    }
    // 直连也测一条：镜像全挂时它是唯一出路，必须有真实数字
    targets.push(String::new());

    let handles: Vec<_> = targets
        .into_iter()
        .map(|prefix| std::thread::spawn(move || probe_mirror(&prefix)))
        .collect();
    let mut out: Vec<MirrorProbe> = handles
        .into_iter()
        .filter_map(|h| h.join().ok())
        .collect();
    out.sort_by(|a, b| {
        // 成功的按耗时升序在前；失败的（-1）沉底
        let key = |p: &MirrorProbe| if p.ms < 0 { i64::MAX } else { p.ms };
        key(a).cmp(&key(b))
    });
    out
}

// ---------------------------------------------------------------- 检查

/// 检查参数（来自 `AppConfig.Update`）。
#[derive(Debug, Clone)]
pub struct CheckOptions {
    pub repository: String,
    pub primary_base_url: String,
    pub include_prerelease: bool,
    pub default_mirror: Option<String>,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            repository: DEFAULT_REPOSITORY.to_string(),
            primary_base_url: BUILTIN_PRIMARY_BASE_URL.to_string(),
            include_prerelease: false,
            default_mirror: None,
        }
    }
}

/// 检查有没有新版本。`current` 是本机版本号（可带 `v` 前缀）。
///
/// 同步阻塞，最长约 10 + 15 秒（两个源各自超时）；调用方必须放后台线程。
pub fn check(options: &CheckOptions, current: &str) -> Check {
    resolve_with_fallback(check_primary(options, current), || check_github(options, current))
}

/// 主源结论 + 备用源（GitHub）兜底。
///
/// 备用源以闭包惰性求值：主源已经给出结论（`Resolved`）时不再多打一次网络。
/// 只有「主源不可用」或「主源清单旧于当前版本」才真的去问 GitHub。
///
/// 主源清单滞后且备用源也失败时**不再静默折叠成 UpToDate**——那会把「没检查成功」
/// 伪装成「已是最新」，用户会因此错过真正的更新。此时明确报错并提示稍后重试。
fn resolve_with_fallback(primary: PrimaryOutcome, github: impl FnOnce() -> Check) -> Check {
    match primary {
        PrimaryOutcome::Resolved(result) => result,
        PrimaryOutcome::StaleUpToDate => match github() {
            Check::Available(info) => Check::Available(info),
            Check::UpToDate(msg) => Check::UpToDate(msg),
            Check::Error(err) => Check::Error(format!(
                "主源清单版本旧于当前版本，且备用源检查失败，本次无法确认最新版本，请稍后重试：{err}"
            )),
        },
        PrimaryOutcome::Unavailable => github(),
    }
}

enum PrimaryOutcome {
    Resolved(Check),
    /// 主源返回的清单版本严格旧于本机版本（主源滞后），需要再问备用源确认。
    StaleUpToDate,
    Unavailable,
}

/// 判断资产文件名是否属于 Rust 测试版（`PitchConsole`）更新通道。
///
/// 仓库同时承载 C# 正式版（`EfootballBot*.exe`）与 Rust 重写版（`PitchConsole*.exe`），
/// 自更新绝不能把 C# 正式版二进制当成 `PitchConsole.exe` 的新版本下载覆盖。
pub fn is_rust_channel_asset(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if !(lower.ends_with(".exe") || lower.ends_with(".zip")) {
        return false;
    }
    if lower.contains("efootballbot") && !lower.contains("rust") {
        return false;
    }
    lower.contains("ebot-r")
        || lower.contains("pitchconsole")
        || lower.contains("bot-console")
        || lower.contains("rust")
}

/// 两个版本号是否等价（如 `v7.5.6` 与 `7.5.6.0`）。
fn same_version(a: &str, b: &str) -> bool {
    match (parse_version(a), parse_version(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a.trim().trim_start_matches(['v', 'V']) == b.trim().trim_start_matches(['v', 'V']),
    }
}

/// 主源未配置或不可达时允许切换到 GitHub。收到错误签名则中止。
fn check_primary(options: &CheckOptions, current: &str) -> PrimaryOutcome {
    let base = options.primary_base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return PrimaryOutcome::Unavailable;
    }
    let name = if options.include_prerelease {
        "latest-rust-pre.signed.json"
    } else {
        "latest-rust.signed.json"
    };
    let Ok(resp) = http::get(&format!("{base}/{name}"), "Cache-Control: no-cache\r\n") else {
        return PrimaryOutcome::Unavailable;
    };
    if !resp.ok() {
        return PrimaryOutcome::Unavailable;
    }
    resolve_signed(options, current, &resp.body, None)
}

fn resolve_signed(options: &CheckOptions, current: &str, raw: &str, github_tag: Option<&str>) -> PrimaryOutcome {
    let payload = match crate::signed::open("app", raw) {
        Ok(data) => data,
        Err(reason) => return PrimaryOutcome::Resolved(Check::Error(reason)),
    };
    let Some(manifest) = parse_manifest(&payload) else {
        return PrimaryOutcome::Resolved(Check::Error("已签名版本清单格式不正确".into()));
    };
    resolve_manifest(options, current, manifest, github_tag)
}

fn resolve_manifest(options: &CheckOptions, current: &str, manifest: Manifest, github_tag: Option<&str>) -> PrimaryOutcome {
    let base = options.primary_base_url.trim().trim_end_matches('/');
    let version = &manifest.version;
    if parse_version(version).is_none()
        || !version.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        || version.contains("..")
        || github_tag.is_some_and(|tag| tag != version)
        || (manifest.prerelease != Some(false) && !options.include_prerelease)
        || manifest.sha256.is_none()
        || !(1..=512 * 1024 * 1024).contains(&manifest.size)
        || manifest.file != Some(format!("Ebot-r-{version}.exe"))
    {
        return PrimaryOutcome::Resolved(Check::Error("清单版本、通道、文件或 SHA256 不符合要求".into()));
    }
    if !is_newer(&manifest.version, current) {
        let msg = format!("已是最新版本 {}", format_version(current));
        if is_newer(current, &manifest.version) {
            return PrimaryOutcome::StaleUpToDate;
        }
        return PrimaryOutcome::Resolved(Check::UpToDate(msg));
    }
    let file = safe_file_name(manifest.file.as_deref(), "Ebot-r.exe");
    let matched_delta = manifest
        .deltas
        .iter()
        .find(|d| {
            same_version(&d.from_version, current) && d.sha256.is_some()
                && d.from_sha256.is_some() && d.size > 0 && d.size < manifest.size
                && d.file == format!("Ebot-r-{}-to-{}.ebdp", d.from_version, manifest.version)
                && d.from_version.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        });
    let (delta_urls, delta_bytes, delta_sha256, delta_from_sha256) = match matched_delta {
        Some(d) => (
            build_download_urls(
                &options.repository,
                base,
                &manifest.version,
                &d.file,
                options.default_mirror.as_deref(),
            ),
            d.size,
            d.sha256.clone(),
            d.from_sha256.clone(),
        ),
        None => (Vec::new(), 0, None, None),
    };
    PrimaryOutcome::Resolved(Check::Available(UpdateInfo {
        name: format!("v{}", manifest.version),
        urls: {
            // GitHub 使用固定资产名，R2 使用带版本号的不可变对象名。
            let mut urls = build_download_urls(
                &options.repository, "", &manifest.version, "Ebot-r.exe", options.default_mirror.as_deref(),
            );
            if !base.is_empty() {
                urls.insert(0, format!("{base}/{file}"));
            }
            urls
        },
        total_bytes: manifest.size,
        body: release_range(&manifest.version, current, manifest.body, manifest.history),
        published_at: manifest.published_at,
        prerelease: manifest.prerelease,
        from_github: github_tag.is_some(),
        single_executable: true,
        expected_sha256: manifest.sha256,
        delta_urls,
        delta_bytes,
        delta_sha256,
        delta_from_sha256,
        version: manifest.version,
    }))
}

/// 清单按版本降序排列。只展示从已安装版本到本次目标之间的更新。
fn release_range(
    target: &str,
    current: &str,
    body: Option<String>,
    history: Vec<(String, String)>,
) -> Option<String> {
    let mut text = String::new();
    for (v, notes) in history {
        if is_newer(target, &v) && is_newer(&v, current) && !notes.trim().is_empty() {
            text.push_str(&format!("\n\n## v{v}\n{notes}"));
        }
    }
    if text.is_empty() {
        return body;
    }
    Some(format!("## v{target}\n{}{text}", body.unwrap_or_default()))
}

/// 兜底源：GitHub Releases API。
fn check_github(options: &CheckOptions, current: &str) -> Check {
    let repo = options.repository.trim();
    if repo.is_empty() || !repo.contains('/') {
        return Check::Error("未配置 GitHub 仓库地址（格式：owner/repo）".into());
    }
    let url = format!("https://api.github.com/repos/{repo}/releases");
    // User-Agent 必须有：GitHub API 对无 UA 的请求直接 403。
    let resp = match http::get(&url, "User-Agent: EfootballBot\r\nAccept: application/vnd.github+json") {
        Ok(r) => r,
        Err(e) => return Check::Error(format!("无法连接更新源：{e}")),
    };
    if resp.status == 403 || resp.status == 429 {
        return Check::Error("GitHub API 限流，请稍后再试（匿名 60 次/小时）".into());
    }
    if !resp.ok() {
        return Check::Error(format!("更新源返回 HTTP {}", resp.status));
    }
    let releases: serde_json::Value = match serde_json::from_str(&resp.body) {
        Ok(v) => v,
        Err(e) => return Check::Error(format!("更新源返回的不是合法 JSON：{e}")),
    };
    let Some(list) = releases.as_array() else {
        return Check::Error("更新源返回格式不对（不是数组）".into());
    };

    // 过滤 pre-release → 按发布时间取最新。用字符串比时间戳：
    // GitHub 的 `published_at` 是固定的 `yyyy-MM-ddTHH:mm:ssZ`，字典序即时间序。
    let mut best: Option<&serde_json::Value> = None;
    let mut best_at = String::new();
    for r in list {
        let pre = r.get("prerelease").and_then(|x| x.as_bool()).unwrap_or(false);
        if pre && !options.include_prerelease {
            continue;
        }
        let at = r
            .get("published_at")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if best.is_none() || at > best_at {
            best = Some(r);
            best_at = at;
        }
    }
    let Some(rel) = best else {
        return Check::Error("仓库没有 Release".into());
    };
    let tag = rel.get("tag_name").and_then(|x| x.as_str()).unwrap_or("");
    let Some(remote) = parse_version(tag) else {
        return Check::Error(format!("无法解析版本号：{tag}"));
    };
    let _ = remote;
    if !is_newer(tag, current) {
        return Check::UpToDate(format!("已是最新版本 {}", format_version(current)));
    }

    let version = tag.trim_start_matches(['v', 'V']);
    if !version.bytes().all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)) {
        return Check::Error("GitHub 版本号格式错误".into());
    }
    let url = format!("https://github.com/{repo}/releases/download/v{version}/latest-rust.signed.json");
    let resp = match http::get(&url, "User-Agent: Ebot-r") {
        Ok(r) if r.ok() => r,
        _ => return Check::Error("未取得 GitHub 签名清单，已停止更新".into()),
    };
    match resolve_signed(options, current, &resp.body, Some(version)) {
        PrimaryOutcome::Resolved(check) => check,
        _ => Check::Error("GitHub 签名清单版本不匹配".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_source_checks_and_delta_rules() {
        let opts = CheckOptions::default();
        assert!(matches!(resolve_signed(&opts, "1.0", "{}", None), PrimaryOutcome::Resolved(Check::Error(_))));
        let mut manifest = Manifest {
            version: "2.0".into(), size: 100, file: Some("Ebot-r-2.0.exe".into()),
            prerelease: Some(false), ..Manifest::default()
        };
        let resolve = |m| resolve_manifest(&opts, "1.0", m, Some("2.0"));
        assert!(matches!(resolve(manifest.clone()), PrimaryOutcome::Resolved(Check::Error(_))));
        manifest.sha256 = Some("a".repeat(64));
        manifest.deltas.push(DeltaEntry {
            from_version: "1.0".into(), file: "Ebot-r-1.0-to-2.0.ebdp".into(),
            size: 10, sha256: Some("b".repeat(64)), from_sha256: None,
        });
        for baseline in [None, Some("c".repeat(64))] {
            manifest.deltas[0].from_sha256 = baseline.clone();
            let PrimaryOutcome::Resolved(Check::Available(info)) = resolve(manifest.clone()) else { panic!() };
            assert_eq!(info.delta_urls.is_empty(), baseline.is_none());
            assert!(info.urls[0].ends_with("/Ebot-r-2.0.exe"));
            assert!(info.urls[1..].iter().all(|u| u.ends_with("/v2.0/Ebot-r.exe")));
        }
        manifest.prerelease = Some(true);
        assert!(matches!(resolve(manifest), PrimaryOutcome::Resolved(Check::Error(_))));
    }

    #[test]
    fn four_part_versions_compare_correctly() {
        // 正式版的测试版是 4 段版本（2.0.5.4），截成 3 段会让「更新完还提示更新」。
        assert!(is_newer("2.0.5.4", "2.0.5.3"));
        assert!(is_newer("2.0.6.0", "2.0.5.4"));
        assert!(!is_newer("2.0.5.3", "2.0.5.4"));
        assert!(!is_newer("2.0.6", "2.0.6"));
        assert!(is_newer("v2.0.7", "v2.0.6"));
        // 解析不出来的宁可不提示
        assert!(!is_newer("", "1.0.0"));
        assert!(!is_newer("abc", "1.0.0"));
    }

    #[test]
    fn format_drops_trailing_zero() {
        assert_eq!(format_version("2.0.6.0"), "v2.0.6");
        assert_eq!(format_version("2.0.5.4"), "v2.0.5.4");
        assert_eq!(format_version("v7.5.4"), "v7.5.4");
    }

    #[test]
    fn manifest_parses_and_tolerates_old_shape() {
        let m = parse_manifest(
            r#"{"Version":"2.0.6","Size":123456,"Sha256":"AA11BB22CC33DD44EE55FF6600112233445566778899AABBCCDDEEFF00112233","File":"EfootballBot-2.0.6.exe"}"#,
        )
        .expect("应能解析");
        assert_eq!(m.version, "2.0.6");
        assert_eq!(m.size, 123456);
        assert_eq!(m.file.as_deref(), Some("EfootballBot-2.0.6.exe"));
        // 大写也要归一成小写
        assert!(m.sha256.as_deref().unwrap().starts_with("aa11bb22"));

        // 老清单：没有 File、没有 Sha256
        let rich = parse_manifest(r#"{"version":"8.0.3","body":"修复更新","published_at":"2026-12-13","prerelease":false,"history":[{"version":"8.0.3","body":"重复"},{"version":"8.0.2","body":"中间版本"},{"version":"8.0.1","body":"已安装"}]}"#).unwrap();
        assert_eq!(release_range(&rich.version, "8.0.1", rich.body.clone(), rich.history),
            Some("## v8.0.3\n修复更新\n\n## v8.0.2\n中间版本".to_owned()));
        assert_eq!(rich.body.as_deref(), Some("修复更新"));
        assert_eq!(rich.published_at.as_deref(), Some("2026-12-13"));
        assert_eq!(rich.prerelease, Some(false));
        let old = parse_manifest(r#"{"Version":"2.0.5","Size":9}"#).expect("旧清单也要能读");
        assert!(old.file.is_none());
        assert!(old.sha256.is_none());

        assert!(parse_manifest("not json").is_none());
        assert!(parse_manifest(r#"{"no_version":1}"#).is_none());
    }

    #[test]
    fn manifest_sha256_must_be_64_hex() {
        // 长度不对 / 含非十六进制字符 → 当作没给，宁可少校验也不拿错值去比
        let bad = parse_manifest(r#"{"Version":"2.0.6","Sha256":"deadbeef"}"#);
        assert!(bad.unwrap().sha256.is_none());
        let bad2 = parse_manifest(
            r#"{"Version":"2.0.6","Sha256":"zz11bb22cc33dd44ee55ff660011223344556677889900aabbccddeeff00112233"}"#,
        );
        assert!(bad2.unwrap().sha256.is_none());
    }

    #[test]
    fn unsafe_file_names_fall_back() {
        // 远端清单是不可信输入：带路径分隔符的一律拒绝，防止拼出桶外路径
        assert_eq!(safe_file_name(Some("../evil.exe"), "fallback.exe"), "fallback.exe");
        assert_eq!(safe_file_name(Some("a\\b.exe"), "fallback.exe"), "fallback.exe");
        assert_eq!(safe_file_name(Some("C:evil.exe"), "fallback.exe"), "fallback.exe");
        assert_eq!(safe_file_name(Some("  "), "fallback.exe"), "fallback.exe");
        assert_eq!(safe_file_name(None, "fallback.exe"), "fallback.exe");
        assert_eq!(
            safe_file_name(Some("EfootballBot-2.0.6.exe"), "fallback.exe"),
            "EfootballBot-2.0.6.exe"
        );
    }

    #[test]
    fn download_urls_put_primary_first_then_mirrors_then_direct() {
        let urls = build_download_urls(
            "owner/repo",
            "https://bucket.example",
            "2.0.6",
            "EfootballBot-2.0.6.exe",
            None,
        );
        assert_eq!(urls[0], "https://bucket.example/EfootballBot-2.0.6.exe");
        assert_eq!(urls.len(), 1 + MIRROR_PREFIXES.len() + 1);
        assert!(urls[1].starts_with(MIRROR_PREFIXES[0]));
        assert_eq!(
            urls.last().unwrap(),
            "https://github.com/owner/repo/releases/download/v2.0.6/EfootballBot-2.0.6.exe"
        );
    }

    #[test]
    fn zip_assets_skip_primary_base() {
        // 主源只放裸 exe；zip 走镜像 + 直连
        let urls = build_download_urls("o/r", "https://bucket.example", "2.0.6", "pkg.zip", None);
        assert!(!urls.iter().any(|u| u.contains("bucket.example")));
    }

    #[test]
    fn mirrors_do_not_stack() {
        let once = with_mirrors("https://github.com/o/r/releases/download/v1/x.exe", None);
        let twice = with_mirrors(&once[1], None);
        // 已经从镜像地址起步，剥掉前缀后应与第一次完全一致
        assert_eq!(once, twice);
    }

    #[test]
    fn release_body_sha256_is_extracted() {
        let hex = "a".repeat(64);
        let body = format!("更新内容……\nSHA256 EfootballBot-2.0.6.exe: {hex}\n");
        assert_eq!(
            parse_expected_sha256(&body, "EfootballBot-2.0.6.exe"),
            Some(hex.clone())
        );
        // 资产名不匹配时不能张冠李戴
        assert_eq!(parse_expected_sha256(&body, "other.exe"), None);
        // 老 Release 没有这一行
        assert_eq!(parse_expected_sha256("只写了更新内容", "a.exe"), None);
    }

    #[test]
    fn non_github_urls_get_no_mirror_prefix() {
        // 主源 R2 / 内网镜像 / 本地桩都不是 GitHub，套镜像前缀只会白等超时。
        let v = with_mirrors("https://pub-x.r2.dev/a.exe", None);
        assert_eq!(v, vec!["https://pub-x.r2.dev/a.exe".to_string()]);
        let v = with_mirrors("http://127.0.0.1:8080/x.zip", None);
        assert_eq!(v, vec!["http://127.0.0.1:8080/x.zip".to_string()]);
        // GitHub 地址仍然扩散成多候选
        let v = with_mirrors("https://github.com/o/r/releases/download/v1/a.zip", None);
        assert_eq!(v.len(), MIRROR_PREFIXES.len() + 1);
    }

    #[test]
    fn empty_prefix_means_direct_not_default_mirror() {
        // 直连前缀必须是空串：`normalize_mirror("")` 会兜成第一个预设镜像，
        // 那会让「直连兜底」这一项测出来其实是 ghfast。
        assert_eq!(normalize_prefix(""), "");
        assert_eq!(normalize_prefix("  "), "");
        assert_eq!(normalize_prefix("https://a.com"), "https://a.com/");
        assert_eq!(normalize_prefix("https://a.com/"), "https://a.com/");
    }

    #[test]
    fn mirror_probe_summary_is_readable() {
        let ok = MirrorProbe {
            prefix: "https://ghfast.top/".into(),
            ms: 123,
            status: 200,
        };
        assert!(ok.ok());
        assert_eq!(ok.summary(), "ghfast.top  123 ms");

        let dead = MirrorProbe {
            prefix: "https://ghproxy.net/".into(),
            ms: -1,
            status: 0,
        };
        assert!(!dead.ok());
        assert_eq!(dead.summary(), "ghproxy.net  连不上");

        // 3xx 也算可用（镜像常见 302 到 CDN）
        let redirect = MirrorProbe {
            prefix: "https://gh-proxy.com/".into(),
            ms: 88,
            status: 302,
        };
        assert!(redirect.ok());
    }

    #[test]
    fn empty_primary_base_never_returns_a_conclusion() {
        // 主源为空必须回落到 GitHub，而不是直接说「已是最新」
        let opts = CheckOptions {
            primary_base_url: String::new(),
            ..Default::default()
        };
        assert!(matches!(
            check_primary(&opts, "7.5.4"),
            PrimaryOutcome::Unavailable
        ));
    }

    #[test]
    fn delta_ebdp_assets_use_primary_base_first() {
        let urls = build_download_urls(
            "owner/repo",
            "https://bucket.example",
            "8.1.0",
            "Ebot-r-8.0.2-to-8.1.0.ebdp",
            None,
        );
        assert_eq!(
            urls[0],
            "https://bucket.example/Ebot-r-8.0.2-to-8.1.0.ebdp"
        );
    }

    #[test]
    fn multi_hop_deltas_match_each_of_last_three_versions_independently() {
        let opts = CheckOptions::default();
        let manifest = Manifest {
            version: "8.8.0".into(),
            size: 70_000_000,
            file: Some("Ebot-r-8.8.0.exe".into()),
            sha256: Some("9".repeat(64)),
            prerelease: Some(false),
            deltas: vec![
                DeltaEntry {
                    from_version: "8.7.2".into(),
                    from_sha256: Some("2".repeat(64)),
                    file: "Ebot-r-8.7.2-to-8.8.0.ebdp".into(),
                    size: 12_000_000,
                    sha256: Some("a".repeat(64)),
                },
                DeltaEntry {
                    from_version: "8.7.3".into(),
                    from_sha256: Some("3".repeat(64)),
                    file: "Ebot-r-8.7.3-to-8.8.0.ebdp".into(),
                    size: 1_800_000,
                    sha256: Some("b".repeat(64)),
                },
                DeltaEntry {
                    from_version: "8.7.4".into(),
                    from_sha256: Some("4".repeat(64)),
                    file: "Ebot-r-8.7.4-to-8.8.0.ebdp".into(),
                    size: 1_500_000,
                    sha256: Some("c".repeat(64)),
                },
            ],
            ..Manifest::default()
        };
        for (cur, want_file, want_from_sha) in [
            ("8.7.2", "Ebot-r-8.7.2-to-8.8.0.ebdp", "2".repeat(64)),
            ("8.7.3", "Ebot-r-8.7.3-to-8.8.0.ebdp", "3".repeat(64)),
            ("8.7.4", "Ebot-r-8.7.4-to-8.8.0.ebdp", "4".repeat(64)),
        ] {
            let PrimaryOutcome::Resolved(Check::Available(info)) =
                resolve_manifest(&opts, cur, manifest.clone(), Some("8.8.0"))
            else {
                panic!("version {cur} should see update");
            };
            assert!(!info.delta_urls.is_empty());
            assert!(info.delta_urls[0].ends_with(want_file));
            assert_eq!(info.delta_from_sha256.as_deref(), Some(want_from_sha.as_str()));
        }
        // 超过 3 个旧版本应优雅回落整包，不报错也不误选其他版本补丁
        let PrimaryOutcome::Resolved(Check::Available(old_info)) =
            resolve_manifest(&opts, "8.6.9", manifest, Some("8.8.0"))
        else {
            panic!("8.6.9 should still receive full update");
        };
        assert!(old_info.delta_urls.is_empty());
    }

    #[test]
    fn rust_channel_asset_filter_blocks_csharp_binary() {
        assert!(is_rust_channel_asset("PitchConsole.exe"));
        assert!(is_rust_channel_asset("PitchConsole-v7.5.5.zip"));
        assert!(is_rust_channel_asset("EfootballBot-rust-beta.exe"));
        assert!(!is_rust_channel_asset("EfootballBot.exe"));
        assert!(!is_rust_channel_asset("EfootballBot-7.4.0.exe"));
        assert!(!is_rust_channel_asset("README.md"));
    }

    fn sample_update_info(version: &str) -> UpdateInfo {
        UpdateInfo {
            published_at: None,
            prerelease: Some(false),
            from_github: false,
            version: version.to_string(),
            name: format!("v{version}"),
            urls: Vec::new(),
            total_bytes: 100,
            body: None,
            single_executable: true,
            expected_sha256: Some("a".repeat(64)),
            delta_urls: Vec::new(),
            delta_bytes: 0,
            delta_sha256: None,
            delta_from_sha256: None,
        }
    }

    #[test]
    fn resolve_with_fallback_covers_four_paths() {
        // 同版：主源已给结论，备用源绝不能被问（惰性验证）。
        let asked = std::cell::Cell::new(false);
        let out = resolve_with_fallback(
            PrimaryOutcome::Resolved(Check::UpToDate("已是最新版本 v1.0".into())),
            || {
                asked.set(true);
                Check::Error("不该被调用".into())
            },
        );
        assert_eq!(out, Check::UpToDate("已是最新版本 v1.0".into()));
        assert!(!asked.get());

        // 主源旧 + 备用最新 → Available
        let info = sample_update_info("2.0");
        let out = resolve_with_fallback(PrimaryOutcome::StaleUpToDate, || {
            Check::Available(info.clone())
        });
        assert_eq!(out, Check::Available(info));

        // 主源旧 + 备用失败 → 必须 Error，不得再折叠成 UpToDate。
        let out = resolve_with_fallback(PrimaryOutcome::StaleUpToDate, || {
            Check::Error("GitHub API 限流".into())
        });
        match out {
            Check::Error(msg) => {
                assert!(msg.contains("备用源检查失败"), "实际：{msg}");
                assert!(msg.contains("GitHub API 限流"), "实际：{msg}");
                assert!(msg.contains("请稍后重试"), "实际：{msg}");
            }
            other => panic!("应为 Error，实际 {other:?}"),
        }

        // 主源不可达 + 备用可用 → Available
        let info2 = sample_update_info("3.0");
        let out = resolve_with_fallback(PrimaryOutcome::Unavailable, || {
            Check::Available(info2.clone())
        });
        assert_eq!(out, Check::Available(info2));
    }
}
