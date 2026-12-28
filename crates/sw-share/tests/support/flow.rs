//! 一場完整的分享：起動、受邀端命令、本機 console 同步、停止、COM 釋放。
//! Linux 與原生 Windows 執行同一段；平台只決定程式、COM 與怎麼檢查埠。
use crate::{board::Board, site::*};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

/// `during` 在分享期間、`after` 在停止之後檢查埠由誰獨占。
pub fn share_from_start_to_released_port(site: &Site, program: PathBuf, com: &str, board: &Board, during: &dyn Fn(), after: &dyn Fn()) {
    let mut share = site.start(site.command_of(program.clone(), &[com, "--profile", "op3-template", "--json"]));
    let invitation = share.invitation();
    assert_eq!((&invitation["com"], &invitation["capabilities"]["command"]), (&json!(com), &json!(true)), "{invitation}");
    during();
    let mut console = Console::open(&invitation["console_url"]);
    // TCP 連上不等於已接到 daemon；收到它的 telnet 協商才算，之後的輸出才保證看得到。
    console.sees("\u{1}");
    let (_, code) = code_of(&invitation);
    let (mut guest, reply) = claim(site, &code, &"a".repeat(64));
    assert_eq!(reply["ok"], true, "{reply}");
    ready(&mut guest);
    let ticket = guest.call(submit(com, "sum 17 25")).unwrap();
    assert_eq!(ticket["ok"], true, "{ticket}");
    let mut last = Value::Null;
    eventually("命令完成", || {
        last = guest.call(json!({"method":"command.get","params":{"cmd_id":ticket["cmd_id"]}})).unwrap();
        last["command"]["status"] == "done"
    });
    assert!(last["command"]["stdout"].as_str().unwrap().contains("total=42"), "{last}");
    console.sees("total=42");
    during();

    let kept = site.at("rx.log");
    let stopped = site.command_of(program, &["stop", "--keep-log", kept.to_str().unwrap()]).output().unwrap();
    assert!(stopped.status.success(), "{}", String::from_utf8_lossy(&stopped.stdout));
    let (exit, _, log) = share.finish();
    assert_eq!(exit, Some(0), "{log}");
    after();
    site.everything_ended();
    // 舊連線先讀到結束通知，之後就是斷線；沒有任何一種情況會有成功的回覆。
    let late = guest.call(submit(com, "sum 1 1"));
    assert!(late.as_ref().map_or(true, |r| r["error_code"] == "SHARE_ENDED"), "{late:?}");
    assert!(guest.call(list()).is_err() && dial(site, &code).is_err(), "停止後舊連線與舊碼都不能再用");
    assert!(fs::read_to_string(&kept).unwrap().contains("total=42"), "保留的紀錄就是這個 COM 的 RX");
    assert_eq!((board.ran("sum 17 25"), board.ran("sum 1 1")), (1, 0));
}
