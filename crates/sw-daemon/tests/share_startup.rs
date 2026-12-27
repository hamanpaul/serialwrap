//! issue 414 W2：啟動參數在任何掃描與開埠之前建立限制。
use sw_daemon::daemon_main::parse_args;
use sw_proto::runtime_paths::{EnvSnapshot, NativeTraits, RuntimePaths};

use sw_proto::pypath::{HomeLookup, PathFlavor};

struct Home;
impl HomeLookup for Home {
    fn current_user_home(&self) -> Option<String> { Some("/isolated".into()) }
    fn user_home(&self, _: &str) -> Option<String> { None }
}
fn parse(extra: &[&str]) -> bool {
    let paths = RuntimePaths::resolve(&EnvSnapshot::from_pairs(Vec::<(String, String)>::new()),
        NativeTraits { default_endpoint_is_tcp: false, path_flavor: PathFlavor::Posix }, &Home).unwrap();
    let argv = std::iter::once("serialwrapd").chain(extra.iter().copied()).map(str::to_string).collect::<Vec<_>>();
    parse_args(&argv, &paths).is_ok()
}
#[test]
fn pick_com_cancel_opens_nothing() {
    for args in [vec!["--share-device"], vec!["--share-device", ""], vec!["--share-device", "COM0"],
        vec!["--share-device", "COM5/../COM6"], vec!["--share-device", "\\\\.\\COM5"]] {
        assert!(!parse(&args), "缺值或非法 COM 必須拒絕：{args:?}");
    }
}
#[test]
fn all_open_attempts_stay_on_physical_com5_startup_accepts_restriction() {
    assert!(parse(&["--share-device", "COM5"]), "合法不可變 COM 限制必須可解析");
}
#[test]
fn no_share_argument_preserves_existing_startup() {
    assert!(parse(&[]));
    assert!(parse(&["--socket", "tcp://127.0.0.1:48799"]));
}
