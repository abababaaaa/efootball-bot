//! 命名管道传输：基于 `interprocess` crate（GitHub: ktra-studio/interprocess）。
//!
//! ## 为什么不再手写 Win32
//!
//! 手写 `CreateNamedPipeW` + `PeekNamedPipe` + 同步 `ReadFile/WriteFile` 踩了三个坑，
//! 每个都能让 Worker 静默卡死或退出：
//!
//! 1. `nmaxinstances > 1` 时，客户端 `CreateFileW` 会打开**另一个实例**，
//!    服务端永远等不到连接——表现为「客户端说连上了、服务端还卡在 accept」。
//! 2. `PeekNamedPipe` 的瞬态失败被当成「断开」，Worker 收到第一条命令就退出。
//! 3. 同一句柄同步读写互锁：读阻塞时写不出去，写阻塞时读不进来。
//!
//! `interprocess` 把实例管理、accept、流克隆都封装好了，且语义与 C#
//! `NamedPipeServerStream` 一致。
//!
//! ## 非阻塞读
//!
//! `interprocess` 的同步流是阻塞的。Worker 主循环既要收命令又要推进引擎，
//! 所以这里**用读线程 + channel** 把「阻塞读」变成「非阻塞消费」：
//! 读线程只管 read_line 塞进 channel，主线程 `try_recv` 取。
//! 这也顺带消除了读写互锁——读和写是两条独立线程。

use interprocess::local_socket::traits::{Listener as _, Stream as _};
use interprocess::local_socket::{GenericFilePath, GenericNamespaced, ListenerOptions, ToFsName, ToNsName};
use interprocess::local_socket::{Listener, Name, Stream};
use interprocess::TryClone as _;
use std::io::{self, BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;

use crate::Msg;

fn make_name(raw: &str) -> io::Result<Name<'static>> {
    let bare = raw
        .trim_start_matches(r"\\.\pipe\")
        .trim_start_matches(r"\\.\pipe")
        .trim_start_matches('\\')
        .to_string();
    match bare.clone().to_ns_name::<GenericNamespaced>() {
        Ok(n) => Ok(n),
        Err(_) => bare
            .to_fs_name::<GenericFilePath>()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("无效管道名：{e}"))),
    }
}

/// 写端：只负责发消息。
///
/// ## 为什么写也要有独立线程
///
/// 2026-12-01 实机：挂机跑了 16 分钟后**日志与存帧同时在 23:28:37 断掉**，
/// 11 分钟后 PitchConsole 与 vision-svc 双双 `0xC0000005` 崩溃。
/// 现场能对上的唯一阻塞点是这里的同步 `write_all` ——
/// 管道缓冲区满（对端卡住/正在崩溃）时它会**无限期阻塞**，
/// 而调用点是引擎线程的 `submit_ocr`，于是整条主循环静默。
///
/// 读侧早就用「读线程 + channel」把阻塞读变成非阻塞消费了，
/// 写侧之前没做，是不对称的遗漏。现在改成：调用方只往有界队列里塞，
/// 写失败/积压都立刻返回 `Err`，让上层能记录并重启 sidecar，
/// 而不是让整个进程无声无息地停住。
pub struct PipeWriter {
    tx: SyncSender<Vec<u8>>,
    /// 写线程已退出（对端关闭或写错误）。
    failed: Arc<AtomicBool>,
    /// 写线程退出原因（给上层日志用）。
    reason: Arc<std::sync::Mutex<Option<String>>>,
}

/// 队列上限：一行 JSON 几十字节，256 行足够吸收瞬时突发。
/// 超过说明对端真的不读了，这时候报错比继续堆积更有用。
const WRITE_QUEUE: usize = 256;

impl PipeWriter {
    fn spawn(mut stream: Stream) -> Self {
        let (tx, rx) = sync_channel::<Vec<u8>>(WRITE_QUEUE);
        let failed = Arc::new(AtomicBool::new(false));
        let reason = Arc::new(std::sync::Mutex::new(None));
        let failed_for_thread = failed.clone();
        let reason_for_thread = reason.clone();

        thread::Builder::new()
            .name("pipe-writer".into())
            .spawn(move || {
                while let Ok(bytes) = rx.recv() {
                    if let Err(e) = stream.write_all(&bytes).and_then(|_| stream.flush()) {
                        if let Ok(mut slot) = reason_for_thread.lock() {
                            *slot = Some(format!("写管道失败：{e}"));
                        }
                        failed_for_thread.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            })
            .ok();

        Self { tx, failed, reason }
    }

    /// 写线程是否已失败（对端关闭/写错误）。
    pub fn is_failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    /// 写线程退出原因；没失败给 `None`。
    pub fn fail_reason(&self) -> Option<String> {
        self.reason.lock().ok().and_then(|g| g.clone())
    }

    pub fn send(&mut self, msg: &Msg) -> Result<(), String> {
        let line = msg.to_line().map_err(|e| format!("序列化失败：{e}"))?;
        self.send_raw(&line)
    }

    /// 发一行已经序列化好的 JSON（给用别的消息结构的服务）。
    ///
    /// **不阻塞**：只入队，真正写盘由 `pipe-writer` 线程做。
    pub fn send_raw(&mut self, line: &str) -> Result<(), String> {
        if let Some(why) = self.fail_reason() {
            return Err(why);
        }
        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
        match self.tx.try_send(buf) {
            Ok(()) => Ok(()),
            Err(std::sync::mpsc::TrySendError::Full(_)) => Err(format!(
                "管道写队列已满（{WRITE_QUEUE} 行未写出，对端可能卡住）"
            )),
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                Err("管道写线程已退出".to_string())
            }
        }
    }
}

/// 读端：后台线程持续读，主线程用 `try_recv` 非阻塞取。
pub struct PipeReader {
    rx: Receiver<Msg>,
    /// 原始行通道（给用别的消息结构的服务）。
    rx_raw: Receiver<String>,
    /// 读线程已结束（对端关闭或读错误）。**只有这种情况才算断开**。
    closed: Arc<AtomicBool>,
}

impl PipeReader {
    fn spawn(stream: Stream) -> Self {
        let (tx, rx) = channel::<Msg>();
        let (tx_raw, rx_raw) = channel::<String>();
        let closed = Arc::new(AtomicBool::new(false));
        let closed_for_thread = closed.clone();

        thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break, // 对端关闭
                    Ok(_) => {
                        let text = line.trim_end_matches(['\r', '\n']);
                        if text.is_empty() {
                            continue;
                        }
                        // 原始行通道：给用别的消息结构的服务（vision-svc）
                        let _ = tx_raw.send(text.to_string());
                        if let Some(msg) = Msg::from_line(text) {
                            if tx.send(msg).is_err() {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            // 读线程退出 = 对端关闭。这里才允许标 closed。
            closed_for_thread.store(true, Ordering::SeqCst);
        });

        Self { rx, rx_raw, closed }
    }

    /// 非阻塞取一条。返回 None 表示暂时没有（**不代表断开**）。
    ///
    /// 队列里可能有消息排队，但读线程已经结束——所以 `None` 要配合
    /// [`Self::is_closed`] 才能区分「暂时没数据」和「真的断了」。
    pub fn try_recv(&mut self) -> Option<Msg> {
        match self.rx.try_recv() {
            Ok(m) => Some(m),
            // Empty 和 Disconnected 都返回 None；是否断开由 is_closed 判断。
            Err(_) => None,
        }
    }

    /// 读线程是否已结束（对端关闭或读错误）。
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// 阻塞取一条（GUI 侧用）。返回 None 表示对端关闭。
    pub fn recv(&mut self) -> Option<Msg> {
        self.rx.recv().ok()
    }

    /// 阻塞读一行原始 JSON。
    pub fn recv_raw_line(&mut self) -> Option<String> {
        self.rx_raw.recv().ok()
    }

    /// 非阻塞读一行原始 JSON。没有数据时立即返回 None。
    ///
    /// 为什么需要它：`recv_raw_line` 是阻塞的，
    /// 配 `while Instant::now() < deadline` 毫无意义——一旦进入阻塞就永远检查不到 deadline。
    /// 实测（第 22 轮 --smoke）：调用方卡死 10 分钟。
    pub fn try_recv_raw_line(&mut self) -> Option<String> {
        self.rx_raw.try_recv().ok()
    }
}

/// Worker 侧：创建并等待连接。
pub struct PipeServer {
    listener: Listener,
    name: String,
}

impl PipeServer {
    pub fn create(name: &str) -> Result<Self, String> {
        let ns = make_name(name).map_err(|e| format!("解析管道名失败：{e}"))?;
        let listener = ListenerOptions::new()
            .name(ns)
            .create_sync()
            .map_err(|e| format!("创建管道 {name} 失败：{e}"))?;
        Ok(Self {
            listener,
            name: name.to_string(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// 阻塞等待 GUI 连上，返回 (写端, 读端)。
    pub fn accept(&mut self) -> Result<(PipeWriter, PipeReader), String> {
        let stream = self
            .listener
            .accept()
            .map_err(|e| format!("等待 GUI 连接失败：{e}"))?;
        let writer_stream = stream
            .try_clone()
            .map_err(|e| format!("克隆管道流失败：{e}"))?;
        Ok((
            PipeWriter::spawn(writer_stream),
            PipeReader::spawn(stream),
        ))
    }
}

/// GUI 侧：连接 Worker。
pub struct PipeClient {
    pub writer: PipeWriter,
    pub reader: PipeReader,
}

impl PipeClient {
    /// 连接。失败时由调用方重试（Worker 可能还没建好服务端）。
    pub fn connect(name: &str) -> Result<Self, String> {
        let ns = make_name(name).map_err(|e| format!("解析管道名失败：{e}"))?;
        let stream = Stream::connect(ns).map_err(|e| format!("连接管道 {name} 失败：{e}"))?;
        let writer_stream = stream
            .try_clone()
            .map_err(|e| format!("克隆管道流失败：{e}"))?;
        Ok(Self {
            writer: PipeWriter::spawn(writer_stream),
            reader: PipeReader::spawn(stream),
        })
    }

    pub fn send(&mut self, msg: &Msg) -> Result<(), String> {
        self.writer.send(msg)
    }

    /// 阻塞读一条。
    pub fn recv(&mut self) -> Result<Option<Msg>, String> {
        Ok(self.reader.recv())
    }

    /// 发一行原始 JSON（给用别的消息结构的服务，比如 `vision-svc`）。
    ///
    /// 为什么在 `bot-ipc` 里开这个口：`vision-svc` 的协议字段（`words`/`ev`/`id`）
    /// 与 GUI↔Worker 的 `Msg` 不同，但**传输层是同一个**（JSON Lines over named pipe）。
    /// 复制一份传输实现会造成两套管道代码各自演化。
    pub fn send_line(&mut self, line: &str) -> Result<(), String> {
        self.writer.send_raw(line)
    }

    /// 读一行原始 JSON。对端关闭返回 `Ok(None)`。
    pub fn recv_raw_line(&mut self) -> Result<Option<String>, String> {
        Ok(self.reader.recv_raw_line())
    }
}
