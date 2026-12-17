//! 隐藏窗口跑外部命令，把输出按 UTF-8/GBK 宽松解码取回来。
//!
//! 为什么要这一层：诊断报告要调 `systeminfo` / `tasklist` / `sc` 这些系统工具，
//! 但主程序是 `Subsystem=2` 的 GUI 进程，直接 `Command::new` 会闪一下黑框
//! （同一个坑在 `find_game_window` 上踩过一次）。所以统一走 `CREATE_NO_WINDOW`。
//!
//! 解码：中文系统上 `systeminfo` 按控制台代码页（GBK）输出，`sc`/`tasklist` 同理；
//! 而 PowerShell 用 `-EncodedCommand` 时可以强制 UTF-8。这里对每条命令都先试 UTF-8，
//! 失败再按 GBK 解 —— 两套都能读出来，就不会出现整段乱码。

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 一条命令的执行结果。
pub struct Output {
    pub status: i32,
    pub text: String,
    pub timed_out: bool,
}

/// 跑一条命令，最多等 `timeout`。超时会杀掉子进程并把已读到的部分返回。
pub fn run(program: &str, args: &[&str], timeout: Duration) -> Output {
    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Output {
                status: -1,
                text: format!("(启动 {program} 失败：{e})"),
                timed_out: false,
            }
        }
    };

    // 并发排空 stdout/stderr 管道：Windows 匿名管道缓冲区较小（约 4KB），
    // `schtasks /query` 等输出较大的命令若在 `try_wait()` 循环期间不读管道，
    // 会写满管道并一直阻塞到超时被杀。
    let stdout_handle = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });

    // 没有 wait_timeout（std 不提供），用轮询 + try_wait。
    // 间隔 20ms：这些命令都是亚秒级的，等太粗会白等。
    let start = Instant::now();
    let mut timed_out = false;
    let mut exit_status = None;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                exit_status = Some(st);
                break;
            }
            Ok(None) => {}
            Err(_) => break,
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let status = match exit_status {
        Some(st) => st.code().unwrap_or(-1),
        None => child.wait().ok().and_then(|st| st.code()).unwrap_or(-1),
    };
    let raw_out = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let raw_err = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let mut text = decode(&raw_out);
    if !raw_err.is_empty() {
        let err = decode(&raw_err);
        if !err.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&err);
        }
    }
    Output { status, text, timed_out }
}

/// 先按 UTF-8 解；不合法就当 GBK 解；GBK 也解不了就宽松丢字符。
fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.replace("\r\n", "\n"),
        Err(_) => {
            let s = gbk_to_utf8(bytes);
            s.replace("\r\n", "\n")
        }
    }
}

/// 极简 GBK → UTF-8。
///
/// 不引 `encoding_rs`（约 500 KB 代码 + 一堆表）只为解几条系统命令的输出不划算。
/// 这里覆盖 GBK 双字节区（0x81..0xFE 首字节 + 0x40..0xFE 次字节），用 Windows 自带的
/// `MultiByteToWideChar` 做真正的转换 —— 表在系统里，我们只负责调。
fn gbk_to_utf8(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn MultiByteToWideChar(
                code_page: u32,
                flags: u32,
                multi_byte_str: *const u8,
                cb_multi_byte: i32,
                wide_char_str: *mut u16,
                cch_wide_char: i32,
            ) -> i32;
        }
        const CP_ACP: u32 = 0;
        if bytes.is_empty() {
            return String::new();
        }
        let need = unsafe {
            MultiByteToWideChar(
                CP_ACP,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                std::ptr::null_mut(),
                0,
            )
        };
        if need <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; need as usize];
        let got = unsafe {
            MultiByteToWideChar(
                CP_ACP,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                buf.as_mut_ptr(),
                need,
            )
        };
        if got <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&buf[..got as usize])
    }
    #[cfg(not(windows))]
    {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_passes_through() {
        assert_eq!(decode("中文 abc".as_bytes()), "中文 abc");
    }

    #[test]
    fn crlf_is_normalised() {
        assert_eq!(decode(b"a\r\nb"), "a\nb");
    }

    #[test]
    fn runs_a_real_command() {
        let o = run("cmd", &["/c", "echo hi"], Duration::from_secs(10));
        assert_eq!(o.status, 0);
        assert!(o.text.contains("hi"), "got {:?}", o.text);
        assert!(!o.timed_out);
    }

    #[test]
    fn missing_program_reports_error_instead_of_panicking() {
        let o = run("definitely-not-a-real-program-xyz", &[], Duration::from_secs(2));
        assert_eq!(o.status, -1);
        assert!(o.text.contains("启动"));
    }

    #[test]
    fn timeout_kills_and_flags() {
        // ping -n 20 127.0.0.1 会跑 19 秒；给 300ms 就该被杀。
        let o = run(
            "cmd",
            &["/c", "ping -n 20 127.0.0.1 > nul"],
            Duration::from_millis(300),
        );
        assert!(o.timed_out);
    }
}
