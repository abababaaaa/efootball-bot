//! 极简 HTTPS 客户端 —— 只用 Windows 自带的 WinHTTP。
//!
//! ## 为什么不用 reqwest / ureq
//!
//! 这两个都要拖进 tokio/rustls/ring 一大串依赖，光是 TLS 后端就要多编 20 秒，
//! 而本项目只发两种请求：一个 GET、一个 POST JSON，8 秒超时、失败只记日志。
//! WinHTTP 是系统组件（`winhttp.dll`），TLS 走 schannel，证书校验由系统维护
//! —— 和浏览器用同一套根证书，企业网络里装了公司根证书也能直接用。
//!
//! 这与本 crate 其它模块（`gamepath.rs` / `shell.rs`）手写 FFI 的风格一致：
//! 少一层依赖，崩溃点更少，单文件可审计。
//!
//! ## 能力边界（够用即止）
//!
//! - 只支持 `http://` / `https://`，只做 GET / POST。
//! - 不支持重定向（WinHTTP 会自动跟随，这里保留默认行为）。
//! - 响应体上限 1MB，超出截断 —— 通知接口的返回都是几十字节。
//! - 全程同步阻塞，调用方自己丢到后台线程（见 `notify.rs`）。

use std::fmt;

/// 一次请求失败的原因。只用于日志，不参与控制流判断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// URL 不是 http/https，或解析不出主机名。
    BadUrl(String),
    /// WinHTTP 调用失败，带 Win32 错误码。
    Win32(u32, &'static str),
    /// 服务器返回了非 2xx。
    Status(u32),
    /// 响应体超过上限。
    TooLarge,
    /// 落盘失败（磁盘满 / 目录不可写 / 文件被占用）。
    Io(String),
    /// 服务端提前断流：标称 `want` 字节，实际只收到 `got`。
    Incomplete { got: u64, want: u64 },
    /// 非 Windows 平台。
    Unsupported,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::BadUrl(u) => write!(f, "URL 不合法：{u}"),
            HttpError::Win32(code, what) => write!(f, "{what} 失败（Win32 错误 {code}）"),
            HttpError::Status(code) => write!(f, "服务器返回 HTTP {code}"),
            HttpError::TooLarge => write!(f, "响应体超过 1MB"),
            HttpError::Io(e) => write!(f, "写文件失败：{e}"),
            HttpError::Incomplete { got, want } => {
                write!(f, "连接中途断了：收到 {got} 字节，标称 {want} 字节")
            }
            HttpError::Unsupported => write!(f, "当前平台不支持 HTTP 请求"),
        }
    }
}

impl std::error::Error for HttpError {}

/// 一次响应的结果。
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u32,
    pub body: String,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// 只取主机名，给日志用（「测试发送 → sctapi.ftqq.com …」）。
///
/// 不暴露完整 URL：里面通常带推送 key，写进界面日志等于把密钥摊在屏幕上。
pub fn host_of(url: &str) -> Option<String> {
    split_url(url).ok().map(|(_, host, _, _)| host)
}

/// 把 URL 拆成 (是否 https, 主机, 端口, 路径+查询)。
///
/// 不引入 `url` crate：我们只需要认得出自己拼出来的那几种 URL。
fn split_url(url: &str) -> Result<(bool, String, u16, String), HttpError> {
    let url = url.trim();
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(HttpError::BadUrl(url.to_string()));
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(HttpError::BadUrl(url.to_string()));
    }
    let (host, port) = match authority.rsplit_once(':') {
        // 冒号后必须全是数字才算端口，否则是 IPv6 那种情况，这里不支持，直接当主机名。
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            (h.to_string(), p.parse::<u16>().unwrap_or(0))
        }
        _ => (authority.to_string(), 0),
    };
    let port = if port != 0 {
        port
    } else if secure {
        443
    } else {
        80
    };
    if host.is_empty() {
        return Err(HttpError::BadUrl(url.to_string()));
    }
    Ok((secure, host, port, path.to_string()))
}

/// 发一个 GET。`extra_headers` 是原始 header 块（每行以 `\r\n` 结尾，可为空）。
pub fn get(url: &str, extra_headers: &str) -> Result<Response, HttpError> {
    request("GET", url, extra_headers, None)
}

/// 发一个 POST。`body` 原样写入，`content_type` 如 `application/json`。
pub fn post(url: &str, content_type: &str, body: &str) -> Result<Response, HttpError> {
    let headers = format!("Content-Type: {content_type}\r\n");
    request("POST", url, &headers, Some(body))
}

#[cfg(not(windows))]
pub fn request(
    _method: &str,
    _url: &str,
    _headers: &str,
    _body: Option<&str>,
) -> Result<Response, HttpError> {
    Err(HttpError::Unsupported)
}

/// 把 URL 的内容流式写进 `target`，返回写入的字节数。
///
/// 与 `get` 的区别：不进内存（更新包 100+ MB），而且**边收边写**，
/// 所以调用方能拿到真实进度。`on_progress(已写入, 标称总长)`，标称长度未知时传 0。
///
/// 文件在开始前会被清空；中途失败会留下半截文件，调用方负责删。
pub fn download_to(
    url: &str,
    target: &std::path::Path,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, HttpError> {
    download_exact(url, target, 0, on_progress)
}

#[cfg(not(windows))]
pub fn download_exact(
    _url: &str,
    _target: &std::path::Path,
    _expected: u64,
    _on_progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, HttpError> {
    Err(HttpError::Unsupported)
}

#[cfg(windows)]
pub fn download_exact(
    url: &str,
    target: &std::path::Path,
    expected: u64,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, HttpError> {
    use std::io::Write;

    let (secure, host, port, path) = split_url(url)?;
    let session = Session::open()?;
    let connect = Connection::open(&session, &host, port)?;
    let req = Request::open(&connect, "GET", &path, secure)?;
    req.send(std::ptr::null(), None)?;

    let status = req.status()?;
    if !(200..300).contains(&status) {
        return Err(HttpError::Status(status));
    }

    if let Some(dir) = target.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut file = std::fs::File::create(target).map_err(|e| HttpError::Io(e.to_string()))?;

    // 服务端提前断流时 WinHttpReadData 只是返回 0，看起来和「正常读完」一模一样。
    // 不比对 Content-Length，半截文件就会被当成下载成功 —— 后面 SHA256 虽然能拦住，
    // 但错误信息会指向「哈希不符」，把「网络断了」误报成「包被篡改」。
    let declared = req.content_length();

    let mut written: u64 = 0;
    let total = req.pump(|chunk| {
        if expected > 0 && written + chunk.len() as u64 > expected {
            return Err(HttpError::Io("下载超过清单大小".into()));
        }
        file.write_all(chunk).map_err(|e| HttpError::Io(e.to_string()))?;
        written += chunk.len() as u64;
        on_progress(written, declared.unwrap_or(0));
        Ok(())
    })?;
    file.flush().map_err(|e| HttpError::Io(e.to_string()))?;

    if expected > 0 && total != expected {
        return Err(HttpError::Incomplete { got: total, want: expected });
    }
    if let Some(d) = declared {
        if total != d {
            return Err(HttpError::Incomplete {
                got: total,
                want: d,
            });
        }
    }
    Ok(total)
}

#[cfg(windows)]
pub fn request(
    method: &str,
    url: &str,
    headers: &str,
    body: Option<&str>,
) -> Result<Response, HttpError> {
    let (secure, host, port, path) = split_url(url)?;

    let session = Session::open()?;
    let connect = Connection::open(&session, &host, port)?;
    let req = Request::open(&connect, method, &path, secure)?;

    // WinHTTP 要的是宽字符 header 块；空块传空指针更省事。
    let wide_headers = win::to_wide(headers);
    let headers_ptr = if headers.is_empty() {
        std::ptr::null()
    } else {
        wide_headers.as_ptr()
    };

    req.send(headers_ptr, body)?;
    let status = req.status()?;
    let text = req.read_body()?;
    Ok(Response { status, body: text })
}

#[cfg(windows)]
mod win {
    #[link(name = "winhttp")]
    extern "system" {
        pub fn WinHttpOpen(
            agent: *const u16,
            access_type: u32,
            proxy: *const u16,
            bypass: *const u16,
            flags: u32,
        ) -> isize;
        pub fn WinHttpConnect(
            session: isize,
            server: *const u16,
            port: u16,
            reserved: u32,
        ) -> isize;
        pub fn WinHttpOpenRequest(
            connect: isize,
            verb: *const u16,
            path: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept_types: *const *const u16,
            flags: u32,
        ) -> isize;
        pub fn WinHttpSendRequest(
            request: isize,
            headers: *const u16,
            headers_len: u32,
            optional: *const u8,
            optional_len: u32,
            total_len: u32,
            context: usize,
        ) -> i32;
        pub fn WinHttpReceiveResponse(request: isize, reserved: *mut u8) -> i32;
        pub fn WinHttpQueryHeaders(
            request: isize,
            info_level: u32,
            name: *const u16,
            buffer: *mut u8,
            buffer_len: *mut u32,
            index: *mut u32,
        ) -> i32;
        pub fn WinHttpReadData(
            request: isize,
            buffer: *mut u8,
            to_read: u32,
            read: *mut u32,
        ) -> i32;
        pub fn WinHttpCloseHandle(handle: isize) -> i32;
        pub fn WinHttpSetTimeouts(
            handle: isize,
            resolve: i32,
            connect: i32,
            send: i32,
            receive: i32,
        ) -> i32;
    }

    pub const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    pub const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    pub const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    pub const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    pub const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
    pub const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    /// 8 秒超时（解析/连接/发送/接收各 8 秒），与正式版 `Notifier` 的 `HttpClient.Timeout` 对齐。
    pub const TIMEOUT_MS: i32 = 8000;

    pub fn to_wide(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    /// `GetLastError` 直接读 PEB，比引 `kernel32` 的 extern 少一行。
    pub fn last_error() -> u32 {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetLastError() -> u32;
        }
        unsafe { GetLastError() }
    }
}

#[cfg(windows)]
struct Session(isize);

#[cfg(windows)]
impl Session {
    fn open() -> Result<Self, HttpError> {
        let agent = win::to_wide("eFootballBot/rust");
        let h = unsafe {
            win::WinHttpOpen(
                agent.as_ptr(),
                win::WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if h == 0 {
            // 老系统不认 AUTOMATIC_PROXY（Win8.1 之前），退回默认代理。
            let h2 = unsafe {
                win::WinHttpOpen(
                    agent.as_ptr(),
                    win::WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                )
            };
            if h2 == 0 {
                return Err(HttpError::Win32(win::last_error(), "WinHttpOpen"));
            }
            unsafe {
                win::WinHttpSetTimeouts(h2, win::TIMEOUT_MS, win::TIMEOUT_MS, win::TIMEOUT_MS, win::TIMEOUT_MS);
            }
            return Ok(Session(h2));
        }
        unsafe {
            win::WinHttpSetTimeouts(h, win::TIMEOUT_MS, win::TIMEOUT_MS, win::TIMEOUT_MS, win::TIMEOUT_MS);
        }
        Ok(Session(h))
    }
}

#[cfg(windows)]
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            win::WinHttpCloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
struct Connection(isize);

#[cfg(windows)]
impl Connection {
    fn open(session: &Session, host: &str, port: u16) -> Result<Self, HttpError> {
        let wide = win::to_wide(host);
        let h = unsafe { win::WinHttpConnect(session.0, wide.as_ptr(), port, 0) };
        if h == 0 {
            return Err(HttpError::Win32(win::last_error(), "WinHttpConnect"));
        }
        Ok(Connection(h))
    }
}

#[cfg(windows)]
impl Drop for Connection {
    fn drop(&mut self) {
        unsafe {
            win::WinHttpCloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
struct Request(isize);

#[cfg(windows)]
impl Request {
    fn open(conn: &Connection, method: &str, path: &str, secure: bool) -> Result<Self, HttpError> {
        let verb = win::to_wide(method);
        let target = win::to_wide(path);
        let h = unsafe {
            win::WinHttpOpenRequest(
                conn.0,
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                if secure { win::WINHTTP_FLAG_SECURE } else { 0 },
            )
        };
        if h == 0 {
            return Err(HttpError::Win32(win::last_error(), "WinHttpOpenRequest"));
        }
        Ok(Request(h))
    }

    fn send(&self, headers: *const u16, body: Option<&str>) -> Result<(), HttpError> {
        let bytes = body.unwrap_or("").as_bytes();
        let len = bytes.len() as u32;
        let ok = unsafe {
            win::WinHttpSendRequest(
                self.0,
                headers,
                // 0xFFFF_FFFF = -1L，表示 header 块以 NUL 结尾、长度由 WinHTTP 自己数。
                if headers.is_null() { 0 } else { u32::MAX },
                if body.is_some() { bytes.as_ptr() } else { std::ptr::null() },
                if body.is_some() { len } else { 0 },
                if body.is_some() { len } else { 0 },
                0,
            )
        };
        if ok == 0 {
            return Err(HttpError::Win32(win::last_error(), "WinHttpSendRequest"));
        }
        let ok = unsafe { win::WinHttpReceiveResponse(self.0, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(HttpError::Win32(win::last_error(), "WinHttpReceiveResponse"));
        }
        Ok(())
    }

    fn status(&self) -> Result<u32, HttpError> {
        let mut code: u32 = 0;
        let mut len = std::mem::size_of::<u32>() as u32;
        let ok = unsafe {
            win::WinHttpQueryHeaders(
                self.0,
                win::WINHTTP_QUERY_STATUS_CODE | win::WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                &mut code as *mut u32 as *mut u8,
                &mut len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(HttpError::Win32(win::last_error(), "WinHttpQueryHeaders"));
        }
        Ok(code)
    }

    /// 响应体标称长度。分块传输（`Transfer-Encoding: chunked`）时返回 `None`。
    fn content_length(&self) -> Option<u64> {
        let mut len: u64 = 0;
        let mut size = std::mem::size_of::<u64>() as u32;
        let ok = unsafe {
            win::WinHttpQueryHeaders(
                self.0,
                win::WINHTTP_QUERY_CONTENT_LENGTH | win::WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                &mut len as *mut u64 as *mut u8,
                &mut size,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            None
        } else {
            Some(len)
        }
    }

    fn read_body(&self) -> Result<String, HttpError> {
        const CAP: usize = 1024 * 1024;
        let mut out: Vec<u8> = Vec::new();
        self.pump(|chunk| {
            if out.len() + chunk.len() > CAP {
                return Err(HttpError::TooLarge);
            }
            out.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// 把响应体一片一片喂给调用方，返回总字节数。
    ///
    /// 更新包有 100+ MB，不能整块进内存；下载要走这个方法而不是 `read_body`。
    fn pump(&self, mut sink: impl FnMut(&[u8]) -> Result<(), HttpError>) -> Result<u64, HttpError> {
        let mut total: u64 = 0;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut read: u32 = 0;
            let ok = unsafe {
                win::WinHttpReadData(self.0, buf.as_mut_ptr(), buf.len() as u32, &mut read)
            };
            if ok == 0 {
                return Err(HttpError::Win32(win::last_error(), "WinHttpReadData"));
            }
            if read == 0 {
                break;
            }
            sink(&buf[..read as usize])?;
            total += read as u64;
        }
        Ok(total)
    }
}

#[cfg(windows)]
impl Drop for Request {
    fn drop(&mut self) {
        unsafe {
            win::WinHttpCloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_https_with_default_port() {
        let (secure, host, port, path) = split_url("https://sctapi.ftqq.com/KEY.send?title=a").unwrap();
        assert!(secure);
        assert_eq!(host, "sctapi.ftqq.com");
        assert_eq!(port, 443);
        assert_eq!(path, "/KEY.send?title=a");
    }

    #[test]
    fn splits_http_with_explicit_port() {
        let (secure, host, port, path) = split_url("http://127.0.0.1:18321/api/state").unwrap();
        assert!(!secure);
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, 18321);
        assert_eq!(path, "/api/state");
    }

    #[test]
    fn missing_path_becomes_slash() {
        let (_, host, _, path) = split_url("https://example.com").unwrap();
        assert_eq!(host, "example.com");
        assert_eq!(path, "/");
    }

    #[test]
    fn rejects_non_http_scheme() {
        assert!(matches!(split_url("steam://rungameid/1"), Err(HttpError::BadUrl(_))));
        assert!(matches!(split_url(""), Err(HttpError::BadUrl(_))));
    }

    #[test]
    fn empty_host_is_rejected() {
        assert!(matches!(split_url("https:///path"), Err(HttpError::BadUrl(_))));
    }

    #[test]
    fn response_ok_covers_2xx_only() {
        assert!(Response { status: 200, body: String::new() }.ok());
        assert!(Response { status: 204, body: String::new() }.ok());
        assert!(!Response { status: 301, body: String::new() }.ok());
        assert!(!Response { status: 500, body: String::new() }.ok());
    }
}
