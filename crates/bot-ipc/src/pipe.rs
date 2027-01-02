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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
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

/// 读端队列容量上限（每通道）。
///
/// 防调用方长时间不消费、或 `Both` 模式下只消费其中一路时内存无限积压。
/// 满时后台读线程采用非阻塞 `try_send` 丢弃新到条目并累计丢弃计数，
/// 绝不阻塞另一路消费或整条读线程。
pub const READ_QUEUE: usize = 1024;

/// 读端消费模式：控制后台读线程启用哪些接收队列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadMode {
    /// 同时投递解析后的 [`Msg`] 与原始行（兼容旧调用方默认行为）。
    ///
    /// 两路均为有界 `sync_channel` 且使用非阻塞 `try_send`：即使调用方只消费其中一路，
    /// 另一路最多保留 [`READ_QUEUE`] 条，不会无限增长，也绝不会阻塞读线程或另一路消费。
    #[default]
    Both,
    /// 仅投递解析后的 [`Msg`]，不创建也不写入原始行通道。
    MsgOnly,
    /// 仅投递原始行（如 `vision-svc` 专用协议），不做 `Msg` 反序列化，也不创建/写入 `Msg` 通道。
    RawOnly,
}

/// 读端：后台线程持续读，主线程用 `try_recv` 非阻塞取。
pub struct PipeReader {
    mode: ReadMode,
    rx: Option<Receiver<Msg>>,
    /// 原始行通道（给用别的消息结构的服务）。
    rx_raw: Option<Receiver<String>>,
    /// 读线程已结束（对端关闭或读错误）。**只有这种情况才算断开**。
    closed: Arc<AtomicBool>,
    /// `Msg` 队列满导致非阻塞丢弃的条数。
    dropped_msg: Arc<AtomicUsize>,
    /// 原始行队列满导致非阻塞丢弃的条数。
    dropped_raw: Arc<AtomicUsize>,
}

/// 将单行文本按已启用通道非阻塞派发。
///
/// 返回 `false` 表示接收端已被释放（`PipeReader` 已 drop），读线程可直接退出。
fn dispatch_line(
    text: &str,
    tx: &mut Option<SyncSender<Msg>>,
    tx_raw: &mut Option<SyncSender<String>>,
    dropped_msg: &AtomicUsize,
    dropped_raw: &AtomicUsize,
) -> bool {
    if let Some(sender) = tx_raw.as_ref() {
        match sender.try_send(text.to_string()) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                dropped_raw.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {
                // `rx` 与 `rx_raw` 均私有归属于同一个 `PipeReader`，任一路 Disconnected
                // 即意味着调用方已释放 `PipeReader`，直接结束读线程避免残留。
                *tx_raw = None;
                *tx = None;
                return false;
            }
        }
    }
    if let Some(sender) = tx.as_ref() {
        if let Some(msg) = Msg::from_line(text) {
            match sender.try_send(msg) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    dropped_msg.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => {
                    *tx = None;
                    *tx_raw = None;
                    return false;
                }
            }
        }
    }
    tx.is_some() || tx_raw.is_some()
}

impl PipeReader {
    fn spawn_with_mode(stream: Stream, mode: ReadMode) -> Self {
        Self::spawn_from_reader(BufReader::new(stream), mode, READ_QUEUE)
    }

    fn spawn_from_reader<R>(mut reader: R, mode: ReadMode, capacity: usize) -> Self
    where
        R: BufRead + Send + 'static,
    {
        let cap = capacity.max(1);
        let (mut tx, rx) = match mode {
            ReadMode::Both | ReadMode::MsgOnly => {
                let (s, r) = sync_channel::<Msg>(cap);
                (Some(s), Some(r))
            }
            ReadMode::RawOnly => (None, None),
        };
        let (mut tx_raw, rx_raw) = match mode {
            ReadMode::Both | ReadMode::RawOnly => {
                let (s, r) = sync_channel::<String>(cap);
                (Some(s), Some(r))
            }
            ReadMode::MsgOnly => (None, None),
        };

        let closed = Arc::new(AtomicBool::new(false));
        let dropped_msg = Arc::new(AtomicUsize::new(0));
        let dropped_raw = Arc::new(AtomicUsize::new(0));

        let closed_for_thread = closed.clone();
        let dropped_msg_for_thread = dropped_msg.clone();
        let dropped_raw_for_thread = dropped_raw.clone();

        let spawned = thread::Builder::new()
            .name("pipe-reader".into())
            .spawn(move || {
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => break, // 对端关闭
                        Ok(_) => {
                            let text = line.trim_end_matches(['\r', '\n']);
                            if text.is_empty() {
                                continue;
                            }
                            if !dispatch_line(
                                text,
                                &mut tx,
                                &mut tx_raw,
                                &dropped_msg_for_thread,
                                &dropped_raw_for_thread,
                            ) {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                // 先标记 closed 再释放 sender，保证 recv() 返回 None 时 is_closed() 已为 true。
                closed_for_thread.store(true, Ordering::SeqCst);
                drop(tx);
                drop(tx_raw);
            });

        if spawned.is_err() {
            closed.store(true, Ordering::SeqCst);
        }

        Self {
            mode,
            rx,
            rx_raw,
            closed,
            dropped_msg,
            dropped_raw,
        }
    }

    /// 当前读端启用的消费模式。
    pub fn mode(&self) -> ReadMode {
        self.mode
    }

    /// 因 `Msg` 队列满而被非阻塞丢弃的消息数。
    pub fn dropped_msg_count(&self) -> usize {
        self.dropped_msg.load(Ordering::Relaxed)
    }

    /// 因原始行队列满而被非阻塞丢弃的行数。
    pub fn dropped_raw_count(&self) -> usize {
        self.dropped_raw.load(Ordering::Relaxed)
    }

    /// 非阻塞取一条。返回 None 表示暂时没有（**不代表断开**）或当前模式未启用 `Msg` 通道。
    ///
    /// 队列里可能有消息排队，但读线程已经结束——所以 `None` 要配合
    /// [`Self::is_closed`] 才能区分「暂时没数据」和「真的断了」。
    pub fn try_recv(&mut self) -> Option<Msg> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(m) => Some(m),
            // Empty 和 Disconnected 都返回 None；是否断开由 is_closed 判断。
            Err(_) => None,
        }
    }

    /// 读线程是否已结束（对端关闭或读错误）。
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// 阻塞取一条（GUI 侧用）。返回 None 表示对端关闭或当前模式未启用 `Msg` 通道。
    pub fn recv(&mut self) -> Option<Msg> {
        self.rx.as_ref()?.recv().ok()
    }

    /// 阻塞读一行原始 JSON。返回 None 表示对端关闭或当前模式未启用原始行通道。
    pub fn recv_raw_line(&mut self) -> Option<String> {
        self.rx_raw.as_ref()?.recv().ok()
    }

    /// 非阻塞读一行原始 JSON。没有数据或当前模式未启用原始行通道时立即返回 None。
    ///
    /// 为什么需要它：`recv_raw_line` 是阻塞的，
    /// 配 `while Instant::now() < deadline` 毫无意义——一旦进入阻塞就永远检查不到 deadline。
    /// 实测（第 22 轮 --smoke）：调用方卡死 10 分钟。
    pub fn try_recv_raw_line(&mut self) -> Option<String> {
        self.rx_raw.as_ref()?.try_recv().ok()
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

    /// 阻塞等待 GUI 连上，返回 (写端, 读端)（默认 [`ReadMode::Both`]，保持向后兼容）。
    pub fn accept(&mut self) -> Result<(PipeWriter, PipeReader), String> {
        self.accept_with_mode(ReadMode::Both)
    }

    /// 阻塞等待对端连上，并按指定 [`ReadMode`] 启动读端。
    pub fn accept_with_mode(&mut self, mode: ReadMode) -> Result<(PipeWriter, PipeReader), String> {
        let stream = self
            .listener
            .accept()
            .map_err(|e| format!("等待 GUI 连接失败：{e}"))?;
        let writer_stream = stream
            .try_clone()
            .map_err(|e| format!("克隆管道流失败：{e}"))?;
        Ok((
            PipeWriter::spawn(writer_stream),
            PipeReader::spawn_with_mode(stream, mode),
        ))
    }
}

/// GUI 侧：连接 Worker。
pub struct PipeClient {
    pub writer: PipeWriter,
    pub reader: PipeReader,
}

impl PipeClient {
    /// 连接（默认 [`ReadMode::Both`]，保持向后兼容）。失败时由调用方重试（Worker 可能还没建好服务端）。
    pub fn connect(name: &str) -> Result<Self, String> {
        Self::connect_with_mode(name, ReadMode::Both)
    }

    /// 按指定 [`ReadMode`] 连接服务端。
    pub fn connect_with_mode(name: &str, mode: ReadMode) -> Result<Self, String> {
        let ns = make_name(name).map_err(|e| format!("解析管道名失败：{e}"))?;
        let stream = Stream::connect(ns).map_err(|e| format!("连接管道 {name} 失败：{e}"))?;
        let writer_stream = stream
            .try_clone()
            .map_err(|e| format!("克隆管道流失败：{e}"))?;
        Ok(Self {
            writer: PipeWriter::spawn(writer_stream),
            reader: PipeReader::spawn_with_mode(stream, mode),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::{Cursor, Read};
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    /// 内存流式 Reader：按测试端推送逐段吐出字节，用于验证实时消费与单侧积压不阻塞读线程。
    struct ChannelReader {
        rx: Receiver<Vec<u8>>,
        buf: VecDeque<u8>,
    }

    impl ChannelReader {
        fn pair() -> (std::sync::mpsc::Sender<Vec<u8>>, BufReader<Self>) {
            let (tx, rx) = channel();
            (
                tx,
                BufReader::new(Self {
                    rx,
                    buf: VecDeque::new(),
                }),
            )
        }
    }

    impl Read for ChannelReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            while self.buf.is_empty() {
                match self.rx.recv() {
                    Ok(chunk) => self.buf.extend(chunk),
                    Err(_) => return Ok(0),
                }
            }
            let n = out.len().min(self.buf.len());
            for slot in out.iter_mut().take(n) {
                *slot = self.buf.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    fn wait_closed(reader: &PipeReader) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !reader.is_closed() {
            assert!(
                Instant::now() < deadline,
                "读线程在超时时间内未结束，可能发生了阻塞或死锁"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn msg_only_mode_does_not_write_raw_channel() {
        let lines = format!(
            "{}\n{}\n",
            Msg::ev_pong().to_line().unwrap(),
            Msg::ev_stats(3, 1).to_line().unwrap(),
        );
        let mut reader = PipeReader::spawn_from_reader(
            Cursor::new(lines.into_bytes()),
            ReadMode::MsgOnly,
            16,
        );
        assert_eq!(reader.mode(), ReadMode::MsgOnly);

        let first = reader.recv().expect("第一条 Msg 必须可读");
        let second = reader.recv().expect("第二条 Msg 必须可读");
        assert!(reader.recv().is_none());
        assert!(reader.is_closed());
        assert_eq!(first, Msg::ev_pong());
        assert_eq!(second, Msg::ev_stats(3, 1));

        // MsgOnly 不写 raw 通道
        assert!(reader.try_recv_raw_line().is_none());
        assert!(reader.recv_raw_line().is_none());
        assert_eq!(reader.dropped_msg_count(), 0);
        assert_eq!(reader.dropped_raw_count(), 0);
    }

    #[test]
    fn raw_only_mode_does_not_write_msg_channel() {
        let raw_custom = r#"{"ev":"ocr","words":["开赛","继续"]}"#;
        let msg_line = Msg::ev_pong().to_line().unwrap();
        let payload = format!("{raw_custom}\n{msg_line}\n");
        let mut reader = PipeReader::spawn_from_reader(
            Cursor::new(payload.into_bytes()),
            ReadMode::RawOnly,
            16,
        );
        assert_eq!(reader.mode(), ReadMode::RawOnly);

        let first = reader.recv_raw_line().expect("第一行原始 JSON 必须可读");
        let second = reader.recv_raw_line().expect("第二行原始 JSON 必须可读");
        assert!(reader.recv_raw_line().is_none());
        assert!(reader.is_closed());
        assert_eq!(first, raw_custom);
        assert_eq!(second, msg_line);

        // RawOnly 不写 Msg 通道
        assert!(reader.try_recv().is_none());
        assert!(reader.recv().is_none());
        assert_eq!(reader.dropped_msg_count(), 0);
        assert_eq!(reader.dropped_raw_count(), 0);
    }

    #[test]
    fn bounded_queue_drops_excess_without_blocking_reader_loop() {
        const CAP: usize = 4;
        const TOTAL: usize = 20;

        let mut payload = String::new();
        for i in 0..TOTAL {
            payload.push_str(&Msg::ev_stats(i as i32, 0).to_line().unwrap());
            payload.push('\n');
        }

        let mut reader = PipeReader::spawn_from_reader(
            Cursor::new(payload.into_bytes()),
            ReadMode::Both,
            CAP,
        );

        // 即使消费端完全不读，读线程也必须迅速读完并退出（不会因队列满而死锁）
        wait_closed(&reader);

        let mut msgs = Vec::new();
        while let Some(m) = reader.try_recv() {
            msgs.push(m);
        }
        let mut raws = Vec::new();
        while let Some(line) = reader.try_recv_raw_line() {
            raws.push(line);
        }

        assert_eq!(msgs.len(), CAP, "Msg 队列长度必须受上限约束");
        assert_eq!(raws.len(), CAP, "raw 队列长度必须受上限约束");
        assert_eq!(reader.dropped_msg_count(), TOTAL - CAP);
        assert_eq!(reader.dropped_raw_count(), TOTAL - CAP);
        assert_eq!(msgs[0], Msg::ev_stats(0, 0));
        assert_eq!(msgs[CAP - 1], Msg::ev_stats((CAP - 1) as i32, 0));
    }

    #[test]
    fn both_mode_unread_msg_channel_never_blocks_raw_consumer() {
        const CAP: usize = 4;
        const TOTAL: usize = 20;

        let (feed, stream) = ChannelReader::pair();
        let mut reader = PipeReader::spawn_from_reader(stream, ReadMode::Both, CAP);

        // 逐条推送并同步消费 raw（完全不消费 Msg），确定性地触发 Msg 队列满载
        // 且验证 raw 消费端绝不被阻塞或误丢。
        let mut received_raw = Vec::new();
        for i in 0..TOTAL {
            let mut line = Msg::ev_stats(i as i32, 0).to_line().unwrap();
            line.push('\n');
            feed.send(line.into_bytes()).unwrap();
            let got = reader
                .recv_raw_line()
                .expect("单侧只读 raw 时不得被满载的 Msg 队列阻塞");
            received_raw.push(got);
        }
        drop(feed);
        assert!(reader.recv_raw_line().is_none());
        assert!(reader.is_closed());

        assert_eq!(received_raw.len(), TOTAL);
        assert_eq!(reader.dropped_raw_count(), 0);
        assert_eq!(reader.dropped_msg_count(), TOTAL - CAP);

        // 未消费的 Msg 队列有界，最多残留 CAP 条
        let mut leftover_msgs = 0;
        while reader.try_recv().is_some() {
            leftover_msgs += 1;
        }
        assert_eq!(leftover_msgs, CAP);
    }

    #[test]
    fn both_mode_unread_raw_channel_never_blocks_msg_consumer() {
        const CAP: usize = 4;
        const TOTAL: usize = 20;

        let (feed, stream) = ChannelReader::pair();
        let mut reader = PipeReader::spawn_from_reader(stream, ReadMode::Both, CAP);

        // 逐条推送并同步消费 Msg（完全不消费 raw），确定性地触发 raw 队列满载
        // 且验证 Msg 消费端绝不被阻塞或误丢。
        let mut received_msgs = Vec::new();
        for i in 0..TOTAL {
            let mut line = Msg::ev_stats(i as i32, 0).to_line().unwrap();
            line.push('\n');
            feed.send(line.into_bytes()).unwrap();
            let msg = reader
                .recv()
                .expect("单侧只读 Msg 时不得被满载的 raw 队列阻塞");
            received_msgs.push(msg);
        }
        drop(feed);
        assert!(reader.recv().is_none());
        assert!(reader.is_closed());

        assert_eq!(received_msgs.len(), TOTAL);
        assert_eq!(reader.dropped_msg_count(), 0);
        assert_eq!(reader.dropped_raw_count(), TOTAL - CAP);

        let mut leftover_raws = 0;
        while reader.try_recv_raw_line().is_some() {
            leftover_raws += 1;
        }
        assert_eq!(leftover_raws, CAP);
    }

    #[test]
    fn skips_empty_lines_and_keeps_non_msg_lines_in_raw() {
        let valid = Msg::ev_pong().to_line().unwrap();
        let payload = format!("\r\n\n{{not-json}}\r\n{valid}\n");
        let mut reader = PipeReader::spawn_from_reader(
            Cursor::new(payload.into_bytes()),
            ReadMode::Both,
            8,
        );

        wait_closed(&reader);

        assert_eq!(reader.try_recv_raw_line().as_deref(), Some("{not-json}"));
        assert_eq!(reader.try_recv_raw_line().as_deref(), Some(valid.as_str()));
        assert!(reader.try_recv_raw_line().is_none());

        assert_eq!(reader.try_recv(), Some(Msg::ev_pong()));
        assert!(reader.try_recv().is_none());
    }
}
