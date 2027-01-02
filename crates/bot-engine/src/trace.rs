//! Bounded per-session evidence. An observed result does not imply causation.
use crate::{replay_seq, EngineIo, Observation, Screen};
use serde::Serialize;
use std::{collections::VecDeque,sync::{Arc,Mutex},time::{SystemTime,UNIX_EPOCH}};

#[derive(Clone,Serialize,Default)]
pub struct View {
    pub module:String,
    pub frame:u64,
    pub captured_ms:Option<u64>,
    pub screen:String,
    pub words:usize,
    pub detections:usize,
    pub confidence:f64,
    pub basis:String,
    pub waiting:Option<&'static str>,
}
#[derive(Clone,Serialize)]
pub struct Event {
    pub id:u64,
    pub at_ms:u64,
    pub before:View,
    pub action:String,
    pub reason:String,
    pub receipt:&'static str,
    pub released_ms:Option<u64>,
    pub after:Option<View>,
}
#[derive(Clone)]
pub struct Image {
    pub frame:u64,
    pub captured_ms:u64,
    pub width:u32,
    pub height:u32,
    pub pixels:Arc<Vec<u8>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FaultKind {
    CaptureInterrupted,
    OcrError,
    ScreenUncertain,
    InputUnresponsive,
    FocusMoveFailed,
    NavigationLoop,
    ServerMaintenance,
    NetworkError,
    PendingTransaction,
    Other,
}

impl FaultKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::CaptureInterrupted => "画面捕获中断",
            Self::OcrError => "OCR 推理异常",
            Self::ScreenUncertain => "页面识别不确定",
            Self::InputUnresponsive => "手柄输入未观察到响应",
            Self::FocusMoveFailed => "焦点移动失败",
            Self::NavigationLoop => "页面重复往返",
            Self::ServerMaintenance => "游戏服务器维护",
            Self::NetworkError => "网络连接异常",
            Self::PendingTransaction => "存在未核对交易",
            Self::Other => "其他异常",
        }
    }

    pub fn classify(reason: &str, recent_events: &VecDeque<Event>) -> Self {
        let lower = reason.to_ascii_lowercase();
        if reason.contains("维护") || lower.contains("maintenance") {
            return Self::ServerMaintenance;
        }
        if reason.contains("未核对交易") || reason.contains("未确认交易") || reason.contains("交易记录") {
            return Self::PendingTransaction;
        }
        if reason.contains("网络") || reason.contains("重连") || reason.contains("服务器") || reason.contains("连接失败") {
            return Self::NetworkError;
        }
        if reason.contains("全黑") || reason.contains("抓帧") || reason.contains("捕获") || reason.contains("断流") {
            return Self::CaptureInterrupted;
        }
        if reason.contains("OCR") || lower.contains("ocr") || reason.contains("推理") {
            return Self::OcrError;
        }
        if reason.contains("手柄") || reason.contains("Steam Input") || reason.contains("无响应") || reason.contains("按键") {
            return Self::InputUnresponsive;
        }
        if reason.contains("焦点") || reason.contains("挑战卡") || reason.contains("卡片") {
            return Self::FocusMoveFailed;
        }
        if reason.contains("循环") || reason.contains("往返") || reason.contains("反复") {
            return Self::NavigationLoop;
        }
        if reason.contains("复核") || reason.contains("识别") || reason.contains("未知") || reason.contains("超时") {
            return Self::ScreenUncertain;
        }
        // 回退结合最近事件辅助判断
        if recent_events.iter().rev().take(6).any(|e| e.receipt == "failed") {
            return Self::InputUnresponsive;
        }
        Self::Other
    }
}

#[derive(Default,Clone,Serialize)]
pub struct Snapshot {
    pub started_unix_ms:u64,
    pub events:VecDeque<Event>,
    pub current:View,
    pub fault:Option<String>,
    pub fault_kind:Option<FaultKind>,
    pub fault_label:Option<&'static str>,
    #[serde(skip)]
    pub images:VecDeque<Image>,
}
#[derive(Default)]
struct State {
    snap:Snapshot,
    seq:u64,
    detail:String,
    step:String,
    since:u64,
    now:u64,
    // 最近 16 帧轻量时序快照（仅用于异常停机时自动导出可回放事故包，不写盘不拷贝像素）。
    frames: VecDeque<replay_seq::SequenceFrame>,
}

#[derive(Default,Clone)]
pub struct Trace(Arc<Mutex<State>>);

impl Trace {
    pub fn snapshot(&self)->Snapshot {self.0.lock().unwrap().snap.clone()}
    pub fn status(&self)->String {
        let t=self.0.lock().unwrap();
        let secs=t.now.saturating_sub(t.since)/1000;
        if secs < 2 || t.step.is_empty(){t.step.clone()}else{format!("{} · {} 秒",t.step,secs)}
    }
    pub(crate) fn reset(&self){
        let mut t=self.0.lock().unwrap();
        *t=State::default();
        t.snap.started_unix_ms=SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    }
    pub(crate) fn observe(&self,module:&str,obs:&Observation,now:u64,io:&mut impl EngineIo){
        let mut t=self.0.lock().unwrap();
        t.now=now;
        let waiting=if obs.blind {Some("画面全黑，等待恢复")} else {obs.hold};
        let view=View{module:module.into(),frame:obs.frame_seq,captured_ms:io.frame_time_ms(),
            screen:obs.screen.label().into(),words:obs.words,detections:obs.dets,confidence:obs.score,
            basis:obs.evidence.chars().take(180).collect(),waiting};
        let changed=view.screen!=t.snap.current.screen || view.waiting!=t.snap.current.waiting
            || view.module!=t.snap.current.module;
        t.snap.current=view.clone();
        t.detail.clear();
        if waiting.is_none() {
            t.record_replay_frame(obs, now, io);
            let mut observed=false;
            for ev in t.snap.events.iter_mut().rev() {
                if ev.receipt!="submitted" {continue}
                if ev.after.is_some(){break}
                if let (Some(stamp),Some(end))=(view.captured_ms,ev.released_ms) {
                    if stamp>end && view.frame>ev.before.frame && ev.before.module==module {
                        ev.after=Some(view.clone());
                        observed=true;
                    }
                }
            }
            if observed { t.save_image(io); }
        }
        if changed {
            let msg=waiting.unwrap_or(match obs.screen {
                Screen::InMatch=>"比赛进行中", Screen::Loading=>"等待游戏加载",
                Screen::Unknown=>"等待识别当前页面", _=>"正在核对页面与焦点"
            });
            t.push("",msg,"observed",None);
        }
    }
    pub(crate) fn detail(&self,reason:&str) {
        let mut t=self.0.lock().unwrap();
        t.detail=reason.chars().take(150).collect();
    }
    pub(crate) fn input(&self,action:&str,ok:bool,start:u64,end:u64,io:&mut impl EngineIo) {
        let mut t=self.0.lock().unwrap();
        t.save_image(io);
        t.now=start;
        let reason=t.detail.clone();
        t.push(action,&reason,if ok{"submitted"}else{"failed"},Some(end));
        t.set_step(if ok{format!("已发送 {action}，等待画面复核")}else{"输入提交失败".into()});
    }
    pub(crate) fn note(&self,msg:&str,receipt:&'static str) {
        let mut t=self.0.lock().unwrap();
        t.push("",msg,receipt,None);
    }
    pub(crate) fn fault(&self,msg:&str,io:&mut impl EngineIo){
        let mut t=self.0.lock().unwrap();
        t.save_image(io);
        let kind = FaultKind::classify(msg, &t.snap.events);
        t.snap.fault=Some(msg.chars().take(240).collect());
        t.snap.fault_kind=Some(kind);
        t.snap.fault_label=Some(kind.label());
        t.push("",msg,"fault",None);
    }

    /// 把最近 16 帧观测轨迹打包为可直接交由 `--replay-seq` 复现的事故回归案例。
    pub fn build_incident_case(&self, module: &str, reason: Option<&str>) -> Option<replay_seq::SequenceCase> {
        let t = self.0.lock().unwrap();
        if t.frames.is_empty() {
            return None;
        }
        let fault = reason
            .map(str::to_owned)
            .or_else(|| t.snap.fault.clone());
        let name = t
            .snap
            .fault_kind
            .map(|k| format!("{module}-{k:?}"))
            .unwrap_or_else(|| format!("{module}-incident"));
        Some(replay_seq::SequenceCase {
            version: replay_seq::SEQUENCE_VERSION,
            name,
            module: module.to_owned(),
            description: t
                .snap
                .fault_label
                .map(|l| format!("实机自动捕获：{l}"))
                .unwrap_or_else(|| "实机异常停机自动捕获".into()),
            fault_reason: fault,
            frames: t.frames.iter().cloned().collect(),
            expect: replay_seq::SequenceExpect::default(),
        })
    }
}

impl State {
    fn record_replay_frame(&mut self, obs: &Observation, now: u64, io: &mut impl EngineIo) {
        let at_ms = io.frame_time_ms().unwrap_or(now);
        if self.frames.back().is_some_and(|f| f.at_ms == at_ms && f.screen == replay_seq::screen_name(obs.screen)) {
            return;
        }
        let words = io
            .ocr_result()
            .map(|snap| snap.words.iter().take(64).map(replay_seq::SequenceWord::from).collect())
            .unwrap_or_default();
        let dets = io
            .det_boxes()
            .iter()
            .take(24)
            .map(replay_seq::SequenceDet::from)
            .collect();
        if self.frames.len() >= 16 {
            self.frames.pop_front();
        }
        self.frames.push_back(replay_seq::SequenceFrame {
            at_ms,
            screen: replay_seq::screen_name(obs.screen).to_string(),
            words,
            dets,
            ui_hash: obs.ui_hash,
            blind: obs.blind,
            weak_fallback: obs.weak_fallback,
            score: obs.score,
        });
    }

    fn set_step(&mut self,msg:String) {
        let msg:String=msg.chars().take(65).collect();
        if self.step!=msg {self.since=self.now;self.step=msg;}
    }
    fn push(&mut self,action:&str,reason:&str,receipt:&'static str,end:Option<u64>){
        self.seq+=1;
        self.set_step(reason.to_owned());
        if self.snap.events.len()>=64{self.snap.events.pop_front();}
        self.snap.events.push_back(Event{id:self.seq,at_ms:self.now,before:self.snap.current.clone(),
            action:action.to_string(),reason:reason.chars().take(180).collect(),receipt,released_ms:end,after:None});
    }
    fn save_image(&mut self,io:&mut impl EngineIo) {
        let view=&self.snap.current;
        let Some(stamp)=view.captured_ms else{return};
        if view.waiting.is_some() || io.frame_time_ms()!=Some(stamp) || self.snap.images.back().is_some_and(|i|i.captured_ms==stamp) {return}
        let Some((buf,w,h))=io.frame_bgra() else{return};
        if w==0||h==0||w>8192||h>8192||buf.len()!=w as usize*h as usize*4{return}
        // At most four 1280x720 frames. No PNG work or disk IO on the input path.
        let stride=w.div_ceil(1280).max(h.div_ceil(720));
        let (width,height)=(w/stride,h/stride);
        if width==0||height==0{return}
        let pixels=if stride==1 {buf.to_vec()} else {
            let mut data=Vec::with_capacity((width*height*4) as usize);
            for y in 0..height {for x in 0..width {
                let pos=((y*w+x)*stride*4) as usize;
                data.extend_from_slice(&buf[pos..pos+4]);
            }}
            data
        };
        if self.snap.images.len()==4{self.snap.images.pop_front();}
        self.snap.images.push_back(Image{frame:view.frame,captured_ms:stamp,width,height,pixels:Arc::new(pixels)});
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActionKind, EngineStats};

    struct DummyIo {
        frame_ms: Option<u64>,
        bgra: Vec<u8>,
    }

    impl EngineIo for DummyIo {
        fn observe(&mut self) -> anyhow::Result<Observation> { Ok(Observation::default()) }
        fn frame_time_ms(&self) -> Option<u64> { self.frame_ms }
        fn tap(&mut self, _: ActionKind, _: u32) -> anyhow::Result<()> { Ok(()) }
        fn log(&mut self, _: &str, _: &str) {}
        fn report_stats(&mut self, _: &EngineStats) {}
        fn now_ms(&mut self) -> u64 { self.frame_ms.unwrap_or(0) }
        fn frame_bgra(&mut self) -> Option<(&[u8], u32, u32)> {
            if self.bgra.is_empty() { None } else { Some((&self.bgra, 4, 2)) }
        }
    }

    #[test]
    fn pairs_after_view_only_with_strictly_newer_frame_after_release() {
        let trace = Trace::default();
        trace.reset();
        let mut io = DummyIo { frame_ms: Some(100), bgra: vec![20; 4 * 2 * 4] };
        let mut obs1 = Observation { screen: Screen::LeaguePage, frame_seq: 1, ..Default::default() };
        trace.observe("intl", &obs1, 100, &mut io);
        trace.detail("确认进入");
        trace.input("A", true, 120, 180, &mut io);

        // 旧时间戳 / 同帧不配对
        io.frame_ms = Some(170);
        obs1.frame_seq = 2;
        trace.observe("intl", &obs1, 190, &mut io);
        assert!(trace.snapshot().events.iter().all(|e| e.after.is_none()));

        // 释放后捕获的新帧正确配对
        io.frame_ms = Some(260);
        let obs2 = Observation { screen: Screen::MatchHub, frame_seq: 3, ..Default::default() };
        trace.observe("intl", &obs2, 260, &mut io);
        let snap = trace.snapshot();
        let input_ev = snap.events.iter().find(|e| e.action == "A").unwrap();
        let after = input_ev.after.as_ref().expect("应配对动作后新画面");
        assert_eq!(after.frame, 3);
        assert_eq!(after.screen, Screen::MatchHub.label());
        assert_eq!(snap.images.len(), 2);
    }

    #[test]
    fn classifies_known_fault_kinds_and_bounds_ring_buffer() {
        let trace = Trace::default();
        trace.reset();
        let mut io = DummyIo { frame_ms: Some(100), bgra: Vec::new() };
        for i in 0..80 {
            trace.note(&format!("step-{i}"), "step");
        }
        trace.fault("画面持续全黑，重建采集后仍未恢复", &mut io);
        let snap = trace.snapshot();
        assert_eq!(snap.events.len(), 64);
        assert_eq!(snap.fault_kind, Some(FaultKind::CaptureInterrupted));
        assert_eq!(snap.fault_label, Some("画面捕获中断"));

        assert_eq!(
            FaultKind::classify("服务器维护中", &VecDeque::new()),
            FaultKind::ServerMaintenance
        );
        assert_eq!(
            FaultKind::classify("存在未核对交易，已停机等待确认", &VecDeque::new()),
            FaultKind::PendingTransaction
        );
        assert_eq!(
            FaultKind::classify("连续检测到 Steam Input 拦截", &VecDeque::new()),
            FaultKind::InputUnresponsive
        );
    }
}

