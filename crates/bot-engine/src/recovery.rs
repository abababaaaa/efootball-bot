//! One pass per stalled step. Never confirm or dismiss a dialog as a probe.
use crate::{trace::Trace,EngineIo};

#[derive(Default)]
pub(crate) struct Recovery {
    keys:[Option<(u64,u8)>;2],
}
impl Recovery {
    fn advance(&mut self,now:u64,since:u64,menu:bool)->Option<u8> {
        let slot=&mut self.keys[menu as usize];
        let age=now.saturating_sub(since);
        let stage=[5000,10000,20000,30000].iter().take_while(|&&ms|age>=ms).count() as u8;
        if stage==0 || slot.is_some_and(|(base,done)|base==since && done>=stage) {return None}
        *slot=Some((since,stage));
        Some(stage)
    }

    pub(crate) fn review(&mut self,now:u64,since:u64,reason:&str,trace:&Trace,io:&mut impl EngineIo)->bool {
        let Some(stage)=self.advance(now,since,reason=="菜单无进展") else {return false};
        let action=match stage {
            3 if io.rebuild_capture()=>"已验证新画面并重建捕获",
            3=>"保留原捕获，等待有效新帧",
            4=>"最后一次整屏复核，超时将停止",
            _=>"请求新帧和整屏识别",
        };
        io.refresh_navigation();
        let msg=format!("{reason} {} 秒 · {action}",now.saturating_sub(since)/1000);
        io.log("Warn",&msg);
        trace.note(&msg,"recovery");
        true
    }
}

#[test]
fn staged_recovery_respects_budget_and_survives_interleaved_ocr_holds(){
    let mut r=Recovery::default();
    assert_eq!(r.advance(5000,1,true),None);
    for (i,t) in [5001,10001,20001,30001].into_iter().enumerate(){
        assert_eq!(r.advance(t,1,true),Some(i as u8+1));
        r.advance(t,100,false);
        assert_eq!(r.advance(t,1,true),None);
    }
    assert_eq!(r.advance(45000,1,true),None);
    assert_eq!(r.advance(45000,40000,true),Some(1));
}

