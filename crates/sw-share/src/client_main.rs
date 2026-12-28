//! W4 連線代理：秘密只由私有 stdin 進入，續連權只留在本程序記憶體。
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use sw_pal::share_client::{self as local, LocalListener, LocalStream};
use sw_share::link::{outer, Outer};
use sw_share::wire::{Client, ConnectionCode};
use zeroize::{Zeroize, Zeroizing};

const UNREACHABLE: &str = "SHARE_TUNNEL_UNREACHABLE";
const CLEANUP_PENDING: &str = "SHARE_CLEANUP_PENDING";
fn denied(code: &str) -> Value {
    json!({"ok":false,"error_code":code})
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    op: String,
    code: String,
    run_dir: PathBuf,
    state_path: PathBuf,
    benches_path: PathBuf,
    #[cfg(feature = "test-fakes")]
    test_provider: Option<String>,
}
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    alias: String,
    endpoint: PathBuf,
    share_id: String,
    host: String,
    pin: String,
}
fn read_json(input: &mut impl BufRead) -> Result<Value, ()> {
    let mut raw = Zeroizing::new(Vec::new());
    let n = input
        .take(8193)
        .read_until(b'\n', &mut raw)
        .map_err(|_| ())?;
    if n == 0 || n > 8192 || !raw.ends_with(b"\n") {
        return Err(());
    }
    serde_json::from_slice(&raw).map_err(|_| ())
}
fn send(output: &mut impl Write, value: &Value) -> Result<(), ()> {
    serde_json::to_writer(&mut *output, value).map_err(|_| ())?;
    output
        .write_all(b"\n")
        .and_then(|_| output.flush())
        .map_err(|_| ())
}
fn report(value: &Value) -> Result<(), ()> {
    send(&mut io::stdout().lock(), value)
}
fn random(bytes: usize) -> Result<String, ()> {
    let mut raw = Zeroizing::new(vec![0; bytes]);
    getrandom::fill(&mut raw).map_err(|_| ())?;
    Ok(raw.iter().map(|v| format!("{v:02x}")).collect())
}
fn root(i: &Input) -> PathBuf {
    i.run_dir.join("shares")
}
/// 每個代號固定的本機 endpoint；不必讀記錄檔就能知道。
fn endpoint(i: &Input, alias: &str) -> PathBuf {
    root(i).join(alias).join("rpc.sock")
}
/// 一個代號的記錄；只有確定不存在才是 `None`。讀不到，或寫的不是這個代號與它固定的 endpoint，都是錯誤。
fn record(i: &Input, alias: &str) -> Result<Option<Record>, ()> {
    let path = root(i).join(alias).join("record.json");
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => return Ok(None),
        Err(_) => return Err(()),
    };
    let rec: Record = serde_json::from_slice(&raw).map_err(|_| ())?;
    if rec.alias != alias || rec.endpoint != endpoint(i, alias) {
        return Err(());
    }
    Ok(Some(rec))
}
fn records(i: &Input) -> Result<Vec<Record>, ()> {
    let mut rows = Vec::new();
    let dir = root(i);
    if !dir.exists() {
        return Ok(rows);
    }
    local::private_dir(&dir).map_err(|_| ())?;
    for entry in fs::read_dir(&dir).map_err(|_| ())? {
        let entry = entry.map_err(|_| ())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !valid_alias(&name) {
            continue;
        }
        local::private_dir(&entry.path()).map_err(|_| ())?;
        rows.extend(record(i, &name)?);
    }
    rows.sort_by(|a, b| a.alias.cmp(&b.alias));
    Ok(rows)
}
fn valid_alias(s: &str) -> bool {
    s.strip_prefix("share-").is_some_and(|v| {
        v.len() == 16
            && v.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
fn request_local(endpoint: &Path, method: &str) -> Result<Value, ()> {
    let mut stream = LocalStream::connect(endpoint).map_err(|_| ())?;
    stream.timeout(Duration::from_secs(3)).map_err(|_| ())?;
    send(&mut stream, &json!({"method":method,"params":{}}))?;
    read_json(&mut BufReader::new(stream))
}
fn fsops() -> sw_pal::ClientPlatform {
    sw_pal::native_client()
}
fn read_state(path: &Path) -> Result<Value, ()> {
    match fs::read(path) {
        Ok(raw) => {
            let v: Value = serde_json::from_slice(&raw).map_err(|_| ())?;
            if !v.is_object() {
                return Err(());
            }
            Ok(v)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(json!({})),
        _ => Err(()),
    }
}
fn entries(doc: &mut Value) -> Result<&mut serde_json::Map<String, Value>, ()> {
    if doc.get("benches").is_some_and(|v| !v.is_null()) {
        doc.get_mut("benches")
            .and_then(Value::as_object_mut)
            .ok_or(())
    } else {
        doc.as_object_mut().ok_or(())
    }
}
/// 與原本 remember／forget 使用同一把跨行程檔案鎖；只改仍屬於自己的列。
fn remember(i: &Input, alias: &str, add: bool) -> Result<(), ()> {
    let own = json!(endpoint(i, alias));
    let p = fsops();
    let parent = i.state_path.parent().ok_or(())?;
    fs::create_dir_all(parent).map_err(|_| ())?;
    let lock = PathBuf::from(format!("{}.lock", i.state_path.display()));
    let _guard = p.fs.file_lock_exclusive(&lock, true).map_err(|_| ())?;
    let mut doc = read_state(&i.state_path)?;
    let benches = entries(&mut doc)?;
    if add {
        if benches.get(alias) == Some(&own) {
            return Ok(());
        }
        if benches.contains_key(alias) {
            return Err(());
        }
        benches.insert(alias.into(), own);
    } else if benches.get(alias) == Some(&own) {
        benches.remove(alias);
    } else {
        return Ok(());
    }
    p.fs.atomic_write(
        &i.state_path,
        &serde_json::to_vec(&doc).map_err(|_| ())?,
        Some(0o600),
    )
    .map_err(|_| ())
}
fn configured(
    i: &Input,
) -> Result<std::collections::BTreeMap<String, sw_proto::bench_registry::BenchEntry>, ()> {
    match fs::read_to_string(&i.benches_path) {
        Ok(raw) => sw_proto::bench_registry::load_benches(&raw).map_err(|_| ()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
        _ => Err(()),
    }
}
/// 清掉一個代號；呼叫端必須持有它的 lease。失敗時可以再呼叫一次。
/// 沒有記錄是清到一半的代號，照常清完；有記錄就必須是這個代號的，否則什麼都不動。
fn clean(i: &Input, alias: &str) -> Result<(), ()> {
    record(i, alias)?;
    // 先確認 bench 記憶裡沒有指向這裡的列，才刪除目錄：代號只能由目錄辨認，順序相反就無從重試。
    if remember(i, alias, false).is_err() {
        // 更新不了時，讀得到而且本來就沒有這一列，也算確認。
        let mut state = read_state(&i.state_path)?;
        if entries(&mut state)?.get(alias) == Some(&json!(endpoint(i, alias))) {
            return Err(());
        }
    }
    // 不掃 PID、不追 symlink、不遞迴刪除；三個名稱都是本次在私有目錄建立的。
    let dir = root(i).join(alias);
    local::private_dir(&dir).map_err(|_| ())?;
    for name in ["rpc.sock", "lease.lock", "record.json"] {
        let path = dir.join(name);
        match fs::remove_file(path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(()),
        }
    }
    fs::remove_dir(dir).map_err(|_| ())
}
/// 停止代理並清掉代號。沒有記錄檔也可以：清到一半中斷的代號能用同一個命令做完。
fn close(i: &Input) -> Result<(), ()> {
    let alias = i.code.as_str();
    if !valid_alias(alias) {
        return Err(());
    }
    let dir = root(i).join(alias);
    let pending = || {
        let mut reply = denied(CLEANUP_PENDING);
        let why = if record(i, alias).is_err() {
            format!("{} 讀不到，或寫的不是 {alias}；沒有刪除任何東西，連線可能仍在。請檢查這個檔案", dir.join("record.json").display())
        } else {
            format!("連線已中斷，但 {alias} 還沒有清完；請確認可以寫入 {} 與 {}", i.state_path.display(), dir.display())
        };
        reply["message"] = json!(format!("{why}，再執行一次 serialwrap connect {alias} --close"));
        report(&reply)
    };
    if dir.exists() {
        local::private_dir(&dir).map_err(|_| ())?;
        // 停止代理之前就要證明這是它的目錄。
        if record(i, alias).is_err() {
            return pending();
        }
        let _ = request_local(&endpoint(i, alias), "_share.close");
    }
    let p = fsops();
    // 代理的網路作業可能還在有上限的等待中；它持有 lease 的期間不能當成已結束，也不能代它清理。
    for _ in 0..1500 {
        if !dir.exists() {
            return if remember(i, alias, false).is_ok() { report(&json!({"ok":true})) } else { pending() };
        }
        // 代理持有 lease 到自己清完為止；拿得到而目錄還在，就是它異常結束或沒有清完。不依 PID 猜測。
        match p.fs.file_lock_exclusive(&dir.join("lease.lock"), false) {
            Ok(_lease) => return if clean(i, alias).is_ok() { report(&json!({"ok":true})) } else { pending() },
            Err(e) if e.kind != sw_pal::PalErrorKind::WouldBlock && dir.exists() => return pending(),
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    report(&denied(UNREACHABLE))
}
fn transport(i: &Input, c: &ConnectionCode) -> Result<Client<Outer>, ()> {
    #[cfg(feature = "test-fakes")]
    let fake = i.test_provider.as_deref();
    #[cfg(not(feature = "test-fakes"))]
    let fake = { let _ = i; None };
    Client::connect(outer(&c.host, fake)?, &c.host, &c.server_cert_sha256)
}
fn auth(
    client: &mut Client<Outer>,
    c: &ConnectionCode,
    secret: &str,
    claim: bool,
) -> Result<Value, ()> {
    let params = if claim {
        json!({"share_id":c.share_id,"invite":c.invite,"resume_secret":secret})
    } else {
        json!({"share_id":c.share_id,"resume_secret":secret})
    };
    client.call(json!({"method":if claim { "claim" } else { "resume" },"params":params}))
}
/// 退避序列 1、2、4…30 秒；每次加 0..250ms OS 亂數抖動。
fn delay(attempt: u32) -> Duration {
    let mut b = [0; 2];
    let _ = getrandom::fill(&mut b);
    Duration::from_secs((1u64 << attempt.min(5)).min(30))
        + Duration::from_millis(u16::from_ne_bytes(b) as u64 % 251)
}
fn connect(mut i: Input) -> Result<(), ()> {
    let mut c = match ConnectionCode::decode(&i.code) {
        Ok(c) => c,
        Err(_) => return report(&denied("SHARE_INVITE_INVALID")),
    };
    i.code.zeroize();
    if !local::supported() {
        return report(&denied(UNREACHABLE));
    }
    fs::create_dir_all(&i.run_dir).map_err(|_| ())?;
    let dir = root(&i);
    local::private_dir(&dir).map_err(|_| ())?;
    let p = fsops();
    let guard =
        p.fs.file_lock_exclusive(&dir.join(".lock"), true)
            .map_err(|_| ())?;
    for r in records(&i)? {
        if r.share_id == c.share_id && r.host == c.host && r.pin == c.server_cert_sha256 {
            let running = || request_local(&r.endpoint, "_share.status").ok().filter(|state| state["ok"] == true);
            if running().is_some() {
                remember(&i, &r.alias, true)?;
                // 代理先停止受理才清理：補上記憶之後仍有回應，那一列就會由它自己清掉，不會留下來。
                if let Some(state) = running() {
                    return report(
                        &json!({"ok":true,"already_running":true,"code":r.alias,"com":state["com"],"state":state["state"]}),
                    );
                }
                remember(&i, &r.alias, false)?;
            }
        }
    }
    let configured = configured(&i)?;
    let mut state = read_state(&i.state_path)?;
    let remembered = entries(&mut state)?;
    let alias = loop {
        let candidate = format!("share-{}", random(8)?);
        if !configured.contains_key(&candidate)
            && !remembered.contains_key(&candidate)
            && !dir.join(&candidate).exists()
        {
            break candidate;
        }
    };
    let work = dir.join(&alias);
    local::private_dir(&work).map_err(|_| ())?;
    let r = Record {
        endpoint: endpoint(&i, &alias),
        alias,
        share_id: c.share_id.clone(),
        host: c.host.clone(),
        pin: c.server_cert_sha256.clone(),
    };
    // 持有到清理完成：在那之前，close 不會同時動手。
    let mut lease = None;
    let result = (|| {
        lease = Some(
            p.fs.file_lock_exclusive(&work.join("lease.lock"), false)
                .map_err(|_| ())?,
        );
        let listener = LocalListener::bind(&r.endpoint).map_err(|_| ())?;
        let secret = Zeroizing::new(random(32)?);
        let mut client = transport(&i, &c)?;
        // claim 回覆遺失只能用同一記憶體秘密 resume，絕不重送 claim。
        let claimed = match auth(&mut client, &c, &secret, true) {
            Ok(v) => v,
            Err(_) => {
                client = transport(&i, &c)?;
                auth(&mut client, &c, &secret, false)?
            }
        };
        c.invite.zeroize();
        if claimed["ok"] != true {
            report(&denied("SHARE_INVITE_INVALID"))?;
            return Ok(());
        }
        let com = claimed["com"].as_str().ok_or(())?.to_string();
        p.fs.atomic_write(
            &work.join("record.json"),
            &serde_json::to_vec(&r).map_err(|_| ())?,
            Some(0o600),
        )
        .map_err(|_| ())?;
        remember(&i, &r.alias, true)?;
        local::detach().map_err(|_| ())?;
        report(&json!({"ok":true,"code":r.alias,"com":com,"temporary":true,"state":"connected"}))?;
        drop(guard);
        serve(&i, &c, &secret, &com, listener, client)
    })();
    // 啟動失敗也走同一清理，只刪確定的本次路徑。
    let cleanup = clean(&i, &r.alias);
    drop(lease);
    result.and(cleanup)
}
fn serve(
    i: &Input,
    c: &ConnectionCode,
    secret: &str,
    com: &str,
    listener: LocalListener,
    client: Client<Outer>,
) -> Result<(), ()> {
    let mut transport_client = Some(client);
    let mut state = "connected".to_string();
    let mut next = Instant::now() + Duration::from_secs(1);
    let mut attempt = 0;
    let born = Instant::now();
    loop {
        if born.elapsed() >= Duration::from_secs(28800) {
            state = "authorization_expired".into();
            transport_client = None;
        }
        if Instant::now() >= next
            && !matches!(
                state.as_str(),
                "authorization_expired" | "revoked" | "ended" | "daemon_down"
            )
        {
            let result = if let Some(client) = &mut transport_client {
                client.call(json!({"method":"session.list","params":{}}))
            } else {
                match transport(i, c) {
                    Ok(mut client) => {
                        let res = auth(&mut client, c, secret, false);
                        if res.as_ref().is_ok_and(|v| v["ok"] == true) {
                            transport_client = Some(client);
                        }
                        res
                    }
                    Err(_) => Err(()),
                }
            };
            match result {
                Ok(v) if v["ok"] == true => {
                    state = "connected".into();
                    attempt = 0;
                    next = Instant::now() + Duration::from_secs(1);
                }
                Ok(v) => {
                    state = evidence(&v).into();
                    transport_client = None;
                    next = Instant::now() + delay(attempt);
                    attempt = attempt.saturating_add(1);
                }
                Err(_) => {
                    state = "unreachable".into();
                    transport_client = None;
                    next = Instant::now() + delay(attempt);
                    attempt = attempt.saturating_add(1);
                }
            }
        }
        match listener.accept() {
            Ok(mut stream) => {
                stream.timeout(Duration::from_secs(2)).map_err(|_| ())?;
                let req = match read_json(&mut BufReader::new(&mut stream)) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let method = req["method"].as_str().unwrap_or("");
                let mut close = false;
                let mut reply = match method {
                    "_share.status" => json!({"ok":true,"state":state,"com":com}),
                    "_share.close" => {
                        close = true;
                        json!({"ok":true})
                    }
                    _ => {
                        if let Some(client) = &mut transport_client {
                            // id 是本機 CLI RPC envelope；公開 wire 沒有 id，回覆在本機補回。
                            let request = json!({"method":req["method"],"params":req.get("params").cloned().unwrap_or(json!({}))});
                            match client.call(request) {
                                Ok(v) => {
                                    let observed = evidence(&v);
                                    if matches!(observed, "daemon_down" | "ended" | "revoked") {
                                        state = observed.into();
                                        transport_client = None;
                                    }
                                    // ended 是整場分享的證據，不代表此筆 submit 未派送。
                                    if method == "command.submit" && observed == "ended" {
                                        denied("SHARE_OUTCOME_UNKNOWN")
                                    } else { v }
                                }
                                Err(_) => {
                                    transport_client = None;
                                    state = "unreachable".into();
                                    next = Instant::now() + delay(0);
                                    denied(if method == "command.submit" {
                                        "SHARE_OUTCOME_UNKNOWN"
                                    } else {
                                        UNREACHABLE
                                    })
                                }
                            }
                        } else {
                            denied(match state.as_str() {
                                "ended" => "SHARE_ENDED",
                                "daemon_down" => "SHARE_DAEMON_DOWN",
                                "revoked" => "SHARE_INVITE_INVALID",
                                _ => UNREACHABLE,
                            })
                        }
                    }
                };
                if let Some(id) = req.get("id") {
                    reply["id"] = id.clone();
                }
                let _ = send(&mut stream, &reply);
                if close {
                    return Ok(());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(_) => return Err(()),
        }
    }
}
fn evidence(reply: &Value) -> &'static str {
    match reply["error_code"].as_str() {
        Some("SHARE_ENDED") => "ended",
        Some("SHARE_DAEMON_DOWN") => "daemon_down",
        Some("SHARE_INVITE_INVALID") => "revoked",
        _ => "unreachable",
    }
}
/// CLI 使用既有前景 pipe 執行器；本次啟動器只等待第一份回覆，代理另持有自己的 session。
fn launch(mut input: Value) -> Result<(), ()> {
    input["op"] = json!("connect");
    let mut child = Command::new(std::env::current_exe().map_err(|_| ())?)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    let result = (|| {
        send(&mut child.stdin.take().ok_or(())?, &input)?;
        if let Value::String(mut code) = input["code"].take() {
            code.zeroize();
        }
        read_json(&mut BufReader::new(child.stdout.take().ok_or(())?))
    })();
    if !result.as_ref().is_ok_and(|v| v["ok"] == true && v["already_running"] != true) {
        let _ = child.wait();
    }
    report(&result?)
}
fn run() -> Result<(), ()> {
    if std::env::args_os().len() != 1 {
        return Err(());
    }
    let mut raw = read_json(&mut io::stdin().lock())?;
    if raw["op"] == "launch" {
        return launch(raw);
    }
    let input: Input = serde_json::from_value(raw.take()).map_err(|_| ())?;
    match input.op.as_str() {
        "connect" => connect(input),
        "list" => {
            let mut rows = Vec::new();
            for r in records(&input)? {
                let state = request_local(&r.endpoint, "_share.status").ok();
                rows.push(json!({"code":r.alias,"endpoint":r.endpoint,"temporary":true,"alive":state.is_some(),"state":state.map(|v| v["state"].clone()).unwrap_or(json!("unreachable"))}));
            }
            report(&json!({"ok":true,"benches":rows}))
        }
        "close" => close(&input),
        _ => Err(()),
    }
}
fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    if run().is_err() {
        let _ = report(&denied(UNREACHABLE));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disconnect_diagnosis_requires_authenticated_evidence() {
        assert_eq!(evidence(&json!({"error_code":"SHARE_ENDED"})), "ended");
        assert_eq!(
            evidence(&json!({"error_code":"SHARE_DAEMON_DOWN"})),
            "daemon_down"
        );
        assert_eq!(
            evidence(&json!({"error_code":"SHARE_INVITE_INVALID"})),
            "revoked"
        );
        for reply in [
            json!({}),
            json!({"error_code":"HTTP_502"}),
            denied(UNREACHABLE),
        ] {
            assert_eq!(evidence(&reply), "unreachable");
        }
    }
    #[test]
    fn network_recovers_with_same_alias_and_console_url_backoff_bounds() {
        for attempt in 0..12 {
            let expected = Duration::from_secs((1u64 << attempt.min(5)).min(30));
            let actual = delay(attempt);
            assert!(actual >= expected && actual <= expected + Duration::from_millis(250));
        }
    }
}
