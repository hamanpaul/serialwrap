//! C8 收尾：單次 runtime 探測與獨立檢查的屏障回歸。
mod support;
use support::*;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, mpsc};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use sw_pal::traits::{SysEnv, CmdOutput, CmdOutputRaw, PalResult};

struct ProbeEnv {
    inner: Arc<dyn SysEnv>,
    calls: Arc<AtomicUsize>,
    entered: Option<mpsc::Sender<()>>,
    completed: Option<mpsc::Sender<()>>,
    release: Option<Arc<Barrier>>,
}
impl SysEnv for ProbeEnv {
    fn var(&self, k: &str) -> Option<String> { self.inner.var(k) }
    fn vars(&self) -> Vec<(String, String)> { self.inner.vars() }
    fn system_config_dir(&self) -> String { self.inner.system_config_dir() }
    fn current_user_home(&self) -> Option<String> { self.inner.current_user_home() }
    fn user_home(&self, user: &str) -> Option<String> { self.inner.user_home(user) }
    fn current_exe(&self) -> PalResult<PathBuf> { self.inner.current_exe() }
    fn realpath(&self, p: &Path) -> PalResult<PathBuf> { self.inner.realpath(p) }
    fn terminal_columns(&self) -> Option<u16> { self.inner.terminal_columns() }
    fn stdout_is_terminal(&self) -> bool { self.inner.stdout_is_terminal() }
    fn errno_name(&self, code: i32) -> Option<&'static str> { self.inner.errno_name(code) }
    fn pid(&self) -> u32 { self.inner.pid() }
    fn which_all(&self, name: &str) -> Vec<PathBuf> { self.inner.which_all(name) }
    fn has_systemd(&self) -> bool { self.inner.has_systemd() }
    fn is_wsl(&self) -> bool { self.inner.is_wsl() }
    fn user_in_group(&self, g: &str) -> bool { self.inner.user_in_group(g) }
    fn user_identity(&self) -> String { self.inner.user_identity() }
    fn local_appdata(&self) -> Option<PathBuf> { self.inner.local_appdata() }
    fn run_raw(&self, argv: &[String], env: Option<&[(OsString, OsString)]>, timeout: Option<Duration>) -> PalResult<CmdOutputRaw> { self.inner.run_raw(argv, env, timeout) }
    fn which(&self, name: &str) -> Option<PathBuf> {
        let result = self.inner.which(name);
        if name == "minicom" {
            if let Some(done) = &self.completed { let _ = done.send(()); }
        }
        result
    }
    fn run(&self, argv: &[String], timeout: Option<Duration>) -> PalResult<CmdOutput> {
        if argv.iter().any(|s| s == "-I") {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                if let Some(entered) = &self.entered { entered.send(()).unwrap(); }
                if let Some(release) = &self.release { release.wait(); }
            }
            if argv.last().is_some_and(|code| code != sw_cli::doctor_cmd::PY_VERSION_CODE
                && code != sw_cli::doctor_cmd::PYYAML_CODE) {
                return Ok(CmdOutput { rc: 0,
                    stdout: "[[0,\"3.12.7\\n\",\"\"],[0,\"6.0.1\\n\",\"\"]]".into(), stderr: String::new() });
            }
        }
        self.inner.run(argv, timeout)
    }
}
fn run(p: &sw_pal::Platform) -> (i32, Vec<u8>, Vec<u8>) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc = sw_cli::run(vec![OsString::from("serialwrap"), OsString::from("doctor")], p, &mut out, &mut err);
    (rc, out, err)
}
#[test]
fn yd1_python_and_yaml_use_one_execution_with_identical_output() {
    let t = TestEnv::posix().with_doctor_bundle("3.12.7");
    let expected = t.run(&["doctor"]);
    let calls = Arc::new(AtomicUsize::new(0));
    let mut p = t.platform();
    p.env = Arc::new(ProbeEnv { inner: p.env.clone(), calls: calls.clone(), entered: None, completed: None, release: None });
    let actual = run(&p);
    assert_eq!(actual.0, expected.0);
    assert_eq!(actual.1, expected.1.as_bytes(), "YD1：完整輸出必須相同");
    assert_eq!(actual.2, expected.2.as_bytes());
    assert_eq!(calls.load(Ordering::SeqCst), 1, "YD1：Python 執行次數由二降為一");
}
#[test]
fn yd2_blocked_runtime_allows_other_checks_and_keeps_output_order() {
    let t = TestEnv::posix().with_doctor_bundle("3.12.7");
    let expected = t.run(&["doctor"]);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let release = Arc::new(Barrier::new(2));
    let observer_release = release.clone();
    let observer = std::thread::spawn(move || {
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let completed_before_release = done_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        observer_release.wait();
        completed_before_release
    });
    let mut p = t.platform();
    p.env = Arc::new(ProbeEnv { inner: p.env.clone(), calls: Arc::new(AtomicUsize::new(0)),
        entered: Some(entered_tx), completed: Some(done_tx), release: Some(release) });
    let actual = run(&p);
    assert!(observer.join().unwrap(), "YD2：runtime 屏障未釋放前，其他獨立檢查必須完成");
    assert_eq!(actual.0, expected.0);
    assert_eq!(actual.1, expected.1.as_bytes(), "YD2：順序與內容不得隨完成先後改變");
    assert_eq!(actual.2, expected.2.as_bytes());
}
