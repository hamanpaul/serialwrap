//! U7 B-1：以交握固定 observer 執行中、control 已滿；只使用記憶體替身。
#![cfg(feature = "test-fakes")]
mod support;
use support::*;
use std::{sync::Arc, time::Duration};
use sw_core::{mailbox::ControlEvent, session_core::SessionRequest, uart_bridge::RxObserver};
struct Observer { entered: crossbeam_channel::Sender<()>, resume: crossbeam_channel::Receiver<()> }
impl RxObserver for Observer {
    fn on_rx(&self, _: &str, _: &[u8], _: u64) {}
    fn on_session_event(&self, _: &str, _: &str) -> bool { self.entered.send(()).unwrap(); self.resume.recv_timeout(Duration::from_secs(10)).unwrap(); true }
}
#[test]
fn u7_full_control_during_observer_does_not_block_actor() {
    let r=ManagerRig::single_target(SHELL_NO_PROBE_PROFILE);
    let sid=r.mgr.resolve("COM0").unwrap();
    let (entered, observed)=crossbeam_channel::bounded(1);
    let (go,resume)=crossbeam_channel::bounded(1);
    r.mgr.add_rx_observer(Arc::new(Observer { entered,resume }));
    let ctrl=r.mgr.actor_control_for_test(&sid).unwrap();
    let (reply,rx)=crossbeam_channel::bounded(1);
    ctrl.send(ControlEvent::Request { req:SessionRequest::EmitSessionEventForTest,reply }).unwrap();
    observed.recv_timeout(Duration::from_secs(10)).unwrap();
    let mut count=0;
    while ctrl.try_send(ControlEvent::ConsoleCountChanged { count:0 }).is_ok() { count+=1; }
    assert!(count>0);
    go.send(()).unwrap();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let (query, response)=crossbeam_channel::bounded(1);
    ctrl.send_timeout(ControlEvent::Request { req:SessionRequest::GetState, reply:query },Duration::from_secs(2)).ok();
    let progressed=response.recv_timeout(Duration::from_secs(2));
    // 紅燈時也能解除阻塞並結束測試，避免遺留測試 actor。
    if progressed.is_err() { r.mgr.actor_control_for_test(&sid).unwrap().clone(); }
    assert!(progressed.is_ok(), "observer 返回後 actor 仍卡在送回自己的滿載信箱");
}
