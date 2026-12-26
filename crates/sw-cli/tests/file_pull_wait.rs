//! issue 441（BC-46 P6）：`file pull` 沒有指定 `--timeout` 時 CLI 等到 daemon 回覆；有指定時照使用者的值。
//!
//! daemon 端 file.* 的回覆等待上限是 600 s（`FILE_TRANSFER_REPLY_TIMEOUT`）：CLI 的預設等待必須比它長（daemon 的回覆
//! 或它自己的逾時錯誤一定先到），同時仍是有限值（daemon 卡住或連線靜默中斷時不會永遠卡住）。daemon 停止、連線中斷
//! 時連線關閉或出錯，CLI 立即返回。
//!
//! 假 RPC 替身不會依 socket 逾時值讓 recv 逾時，故「等多久」以替身記錄的 socket 逾時值斷言；「超過預設 RPC 逾時
//! 仍等到回覆」「指定 1 秒即逾時」「daemon 關閉連線立即返回」另以真實執行檔連到測試自己的 loopback TCP endpoint 驗證。
mod support;

use support::TestEnv;

/// daemon 端 file.* 的回覆等待上限（秒）。
const DAEMON_REPLY_CAP_S: f64 = sw_proto::constants::FILE_TRANSFER_REPLY_TIMEOUT_S as f64;

fn pull_argv<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut argv = extra.to_vec();
    argv.extend(["file", "pull", "--selector", "COM0", "--remote", "/tmp/big.bin"]);
    argv
}

fn run_with_fake(argv: &[&str], method: &str) -> (i32, String, Vec<f64>) {
    let t = TestEnv::posix();
    let sock = t.default_socket();
    t.rpc().respond(
        &t.isolated_endpoint(&sock),
        method,
        r#"{"ok":true,"bytes":1,"md5":"x","local_path":"big.bin"}"#,
    );
    let (rc, out, err) = t.run(argv);
    (rc, format!("{out}\n{err}"), t.rpc().timeouts_s())
}

#[test]
fn bc46_p6_pull_without_timeout_waits_longer_than_daemon_reply_cap() {
    let (rc, out, timeouts) = run_with_fake(&pull_argv(&[]), "file.pull");
    assert_eq!(rc, 0, "{out}");
    assert_eq!(timeouts.len(), 1, "只連一次：{timeouts:?}");
    let t = timeouts[0];
    assert!(
        t > DAEMON_REPLY_CAP_S && t.is_finite() && t < 3600.0,
        "沒有指定 --timeout：等待須長於 daemon 的回覆上限且為有限值，實際 {t}"
    );
}

#[test]
fn bc46_p6_pull_with_timeout_uses_user_value() {
    let (rc, out, timeouts) = run_with_fake(&pull_argv(&["--timeout", "1"]), "file.pull");
    assert_eq!(rc, 0, "{out}");
    assert_eq!(timeouts, vec![1.0]);
}

#[test]
fn bc46_p6_push_default_timeout_unchanged() {
    let argv = ["file", "push", "--selector", "COM0", "--local", "/tmp/l.bin", "--remote", "/tmp/r.bin"];
    let (_, out, timeouts) = run_with_fake(&argv, "file.push");
    assert_eq!(timeouts, vec![5.0], "file push 不變：{out}");
}

#[cfg(all(test, unix))]
mod real_socket {
    //! 以真實執行檔連到測試自己的 loopback TCP endpoint（不碰任何 production daemon；HOME 在暫存目錄、port 由 OS 配發）。
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// file.pull 的行為：延遲後回覆，或讀完請求即關閉連線（daemon 停止）。
    #[derive(Clone, Copy)]
    enum Pull {
        ReplyAfter(Duration),
        CloseWithoutReply,
    }

    /// 背景接受連線：health.* 立即回覆；file.pull 依 `pull` 處理。回傳 endpoint。
    fn serve(pull: Pull) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 測試 endpoint");
        let endpoint = format!("tcp://{}", listener.local_addr().expect("local_addr"));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                std::thread::spawn(move || {
                    let mut line = String::new();
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    if reader.read_line(&mut line).is_err() {
                        return;
                    }
                    let reply = if line.contains("\"health.") {
                        r#"{"ok":true,"pong":true}"#
                    } else {
                        match pull {
                            Pull::ReplyAfter(delay) => {
                                std::thread::sleep(delay);
                                r#"{"ok":true,"bytes":1,"md5":"x","local_path":"big.bin"}"#
                            }
                            Pull::CloseWithoutReply => return,
                        }
                    };
                    let _ = stream.write_all(format!("{reply}\n").as_bytes());
                });
            }
        });
        endpoint
    }

    fn real_pull(home: &Path, endpoint: &str, extra: &[&str]) -> (i32, String, String, Duration) {
        let mut args = extra.to_vec();
        args.extend(["--socket", endpoint, "file", "pull", "--selector", "COM0", "--remote", "/tmp/big.bin"]);
        let started = Instant::now();
        let out = Command::new(env!("CARGO_BIN_EXE_serialwrap"))
            .args(&args)
            .env_clear()
            .envs(super::support::coverage_env())
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .expect("執行 serialwrap");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            started.elapsed(),
        )
    }

    /// 傳輸超過預設 RPC 逾時（5 s）：沒有指定 `--timeout` 時仍等到 daemon 回覆。
    #[test]
    fn bc46_p6_real_pull_without_timeout_waits_past_default_rpc_timeout() {
        let home = tempfile::tempdir().unwrap();
        let endpoint = serve(Pull::ReplyAfter(Duration::from_secs(6)));
        let (rc, out, err, elapsed) = real_pull(home.path(), &endpoint, &[]);
        assert_eq!(rc, 0, "{out}\n{err}");
        assert!(out.contains(r#""ok":true"#), "{out}");
        assert!(elapsed >= Duration::from_secs(6), "確實等到 6 s 後的回覆：{elapsed:?}");
    }

    /// 指定 `--timeout 1`：照使用者的值，1 秒逾時。
    #[test]
    fn bc46_p6_real_pull_with_timeout_one_second_times_out() {
        let home = tempfile::tempdir().unwrap();
        let endpoint = serve(Pull::ReplyAfter(Duration::from_secs(6)));
        let (rc, out, err, elapsed) = real_pull(home.path(), &endpoint, &["--timeout", "1"]);
        assert_eq!(rc, 2, "{out}\n{err}");
        assert!(out.contains(r#""error_code":"TIMEOUT""#), "{out}");
        assert!(elapsed < Duration::from_secs(5), "1 秒逾時（含探測），實際 {elapsed:?}");
    }

    /// daemon 停止（讀完請求即關閉連線）：沒有指定 `--timeout` 時也立即返回，不會卡住。
    #[test]
    fn bc46_p6_real_pull_connection_closed_returns_immediately() {
        let home = tempfile::tempdir().unwrap();
        let endpoint = serve(Pull::CloseWithoutReply);
        let (rc, out, err, elapsed) = real_pull(home.path(), &endpoint, &[]);
        assert_eq!(rc, 2, "{out}\n{err}");
        assert!(out.contains(r#""error_code":"EMPTY_RESPONSE""#), "{out}");
        assert!(elapsed < Duration::from_secs(5), "連線關閉即返回，實際 {elapsed:?}");
    }
}
