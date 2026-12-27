//! J13：隔離假序列埠、真實時鐘及暫存目錄 inotify 的單次閒置參考量測。
#![cfg(feature = "test-fakes")]
mod support;
#[cfg(all(test, unix))]
mod posix {
use super::support::*;
use std::collections::BTreeMap;
use std::fs;
use std::time::{Duration, Instant};
use sw_pal::traits::DeviceInfo;

fn switches() -> BTreeMap<String, (String, u64)> {
    fs::read_dir("/proc/self/task").unwrap().filter_map(|entry| {
        let entry = entry.ok()?;
        let text = fs::read_to_string(entry.path().join("status")).ok()?;
        let name = text.lines().find_map(|l| l.strip_prefix("Name:\t"))?.to_string();
        let count = text.lines().find_map(|l| l.strip_prefix("voluntary_ctxt_switches:\t"))?.parse().ok()?;
        Some((entry.file_name().to_string_lossy().into_owned(), (name, count)))
    }).collect()
}
fn cpu_ticks() -> u64 {
    let text = fs::read_to_string("/proc/self/stat").unwrap();
    let fields: Vec<_> = text.rsplit_once(')').unwrap().1.split_whitespace().collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

#[test]
#[ignore = "J13 單次參考量測，由操作者單獨執行"]
fn j13_idle_thread_wakes_and_cpu_reference() {
    for sessions in [0, 1] {
        let env = isolated_env();
        let byid = env.root.join("by-id");
        let bypath = env.root.join("by-path");
        fs::create_dir_all(&byid).unwrap();
        fs::create_dir_all(&bypath).unwrap();
        let node = env.root.join("fake-dut");
        let link = byid.join("dut");
        fs::write(&node, "假 DUT，絕不開真序列埠").unwrap();
        let devices = if sessions == 1 {
            sw_pal::test_support::idle::symlink_file(&node, &link).unwrap();
            vec![(link.display().to_string(), DeviceInfo::new(link.display().to_string(), node.display().to_string()))]
        } else { Vec::new() };
        let mut vars = env.vars.clone();
        vars.insert("SERIALWRAP_BY_ID_DIR".into(), byid.display().to_string());
        vars.insert("SERIALWRAP_BY_PATH_DIR".into(), bypath.display().to_string());
        vars.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), link.display().to_string());
        let mut platform = in_process_platform(&vars, devices, if sessions == 1 { Fixture::ReadyShellBootNonceOnly } else { Fixture::None });
        // 來源只掃暫存目錄；serial 仍是 in_process_platform 登錄的 FakeSerialBackend。
        platform.devices = sw_pal::native_devices();
        platform.console = sw_pal::native_daemon().console;
        let endpoint = env.socket.clone();
        let client = spawn_stop_guarded_client(endpoint.clone(), move || {
            wait_socket(&endpoint, LONG);
            if sessions == 1 { wait_until("COM0 READY", || get_state(&endpoint, "COM0")["state"] == "READY"); }
            let peers: Vec<_> = (0..if sessions == 1 { 4 } else { 0 }).map(|_| {
                let mut peer = sw_pal::test_support::idle::UnixStream::connect(&endpoint).unwrap();
                use std::io::{BufRead, Write};
                peer.write_all(b"{\"id\":1,\"method\":\"daemon.status\"}\n").unwrap();
                let mut line = String::new();
                std::io::BufReader::new(&mut peer).read_line(&mut line).unwrap();
                assert!(!line.is_empty());
                peer
            }).collect();
            // 啟動／登入不計入閒置參考；此等待也不輪詢 daemon。
            std::thread::sleep(Duration::from_secs(1));
            let before = switches();
            let cpu = cpu_ticks();
            let started = Instant::now();
            std::thread::sleep(Duration::from_secs(10));
            let seconds = started.elapsed().as_secs_f64();
            let after = switches();
            let hz = sw_pal::test_support::idle::clock_ticks_per_second();
            eprintln!("J13 sessions={sessions} idle_connections={} seconds={seconds:.3} cpu_ms={:.3}", peers.len(), (cpu_ticks()-cpu) as f64*1000.0/hz);
            let mut total = 0.0;
            for (tid, (name, end)) in after {
                if let Some((_, start)) = before.get(&tid) {
                    let rate = end.saturating_sub(*start) as f64 / seconds;
                    total += rate;
                    eprintln!("J13 tid={tid} thread={name} wakes={} wakes_per_s={rate:.3}", end.saturating_sub(*start));
                }
            }
            eprintln!("J13 sessions={sessions} total_wakes_per_s={total:.3}");
            drop(peers);
            rpc_once(&endpoint, STOP);
        });
        let code = run_with_hooks(vec!["serialwrapd".into()], platform, DaemonHooks::default());
        client.join().unwrap();
        assert_eq!(code, 0);
    }
}

}
