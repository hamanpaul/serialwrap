use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{de::{MapAccess, Visitor, value::MapAccessDeserializer}, Deserialize, Deserializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

pub const MAX_REQUEST: usize = 8192;
pub const MAX_REPLY: usize = 65536;
/// 整場分享的上限，重連不延長。
pub(crate) const MAX_SHARE: Duration = Duration::from_secs(28800);
const INVALID: &str = "SHARE_INVITE_INVALID";
const FORBIDDEN: &str = "SHARE_FORBIDDEN";
/// 既有的「暫時不可用，可重試」：daemon 沒有回應，但也沒有已退出的證據。只回給授權仍有效的請求。
const UNANSWERED: &str = "SESSION_RECOVERING";
pub(crate) const ENDED: &str = "SHARE_ENDED";
/// `contracts/rpc_schema.json` 的 `command.submit` 錯誤：只有成功才入列，這些答覆都沒有派送（測試核對兩者一致）。
const SUBMIT_REJECTIONS: [&str; 15] = [
    "INVALID_COMPLETION_REGEX", "SOURCE_RESERVED", "INVALID_EXPECT_REBOOT", "EXPECT_REBOOT_MODE_UNSUPPORTED",
    "INVALID_ARGS", "SESSION_NOT_FOUND", "SESSION_RECOVERING", "FLASHING_BUSY", "PROFILE_NOT_COMMAND_CAPABLE",
    "SESSION_NOT_READY", "READY_UNCONFIRMED", "AUTOBOOT_QUIET", "CMD_TOO_LONG", "CMD_CONTAINS_NEWLINE", "SESSION_QUEUE_FULL",
];

/// 字元在 serde_json 字串中的大小；控制字元會擴成六 bytes。
fn json_cost(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        '\u{0}'..='\u{1f}' => 6,
        _ => ch.len_utf8(),
    }
}
fn denied(code: &str) -> Value {
    json!({"ok":false,"error_code":code})
}
pub trait Clock: Send + Sync {
    fn now(&self) -> Duration;
}
pub struct MonotonicClock(Instant);
impl Default for MonotonicClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}
impl Clock for MonotonicClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}
/// 只能連 supervisor 傳入且監看的私有 daemon；不得 fallback 或重送。
pub trait Daemon: Send {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, DaemonError>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonError {
    Unavailable,
    ReplyTooLarge,
    /// 僅供持有子程序 handle 的 supervisor 提供已確認退出證據；I/O 失敗不得使用。
    ConfirmedExit,
}
impl From<()> for DaemonError {
    fn from(_: ()) -> Self {
        Self::Unavailable
    }
}
/// 僅在私有控制 pipe／主動交付連線碼時傳遞；刻意不實作 Debug。
pub struct Credentials {
    pub share_id: String,
    pub invite: String,
    pub probe: String,
}
impl Drop for Credentials {
    fn drop(&mut self) {
        self.invite.zeroize();
        self.probe.zeroize();
    }
}
fn random_hex(bytes: usize) -> String {
    let mut data = Zeroizing::new(vec![0; bytes]);
    getrandom::fill(&mut data).expect("作業系統亂數不可用");
    data.iter().map(|b| format!("{b:02x}")).collect()
}
fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}
fn matches(secret: &str, expected: &[u8; 32]) -> bool {
    bool::from(digest(secret).ct_eq(expected))
}
fn hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// 僅接受具名物件；不經 Value，以保留 Serde 對每層重複欄位的拒絕。
fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("具名 JSON 物件")
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object(std::marker::PhantomData))
}

#[derive(Deserialize)]
#[serde(tag = "method", content = "params", deny_unknown_fields)]
enum Request {
    #[serde(rename = "probe")]
    Probe(#[serde(deserialize_with = "object")] Probe),
    #[serde(rename = "claim")]
    Claim(#[serde(deserialize_with = "object")] Claim),
    #[serde(rename = "resume")]
    Resume(#[serde(deserialize_with = "object")] Resume),
    #[serde(rename = "session.list")]
    List(#[serde(deserialize_with = "object")] Empty),
    #[serde(rename = "command.submit")]
    Submit(#[serde(deserialize_with = "object")] Submit),
    #[serde(rename = "command.get")]
    Get(#[serde(deserialize_with = "object")] Get),
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    share_id: String,
    secret: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    share_id: String,
    invite: String,
    resume_secret: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resume {
    share_id: String,
    resume_secret: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Get {
    cmd_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    selector: String,
    cmd: String,
    source: String,
    #[serde(default = "line")]
    mode: String,
    #[serde(default = "priority")]
    priority: i64,
    #[serde(default = "timeout")]
    timeout_s: f64,
}
fn line() -> String {
    "line".into()
}
fn priority() -> i64 {
    10
}
fn timeout() -> f64 {
    10.0
}
struct State {
    daemon: Box<dyn Daemon>,
    revoked: bool,
    published: Option<Duration>,
    probe: Option<[u8; 32]>,
    probed: bool,
    claimed: bool,
    invite_hash: [u8; 32],
    resume_hash: Option<[u8; 32]>,
    peer: Option<u64>,
    /// 正式停止當下仍有效的連線；只有它能收到結束證據，單獨撤權與到期都不設定。
    ended: Option<u64>,
    tickets: HashSet<String>,
    secrets: Vec<Zeroizing<String>>,
}
enum SessionError {
    /// 沒有取得回覆；原因決定能不能稍後再試。
    Unanswered(DaemonError),
    MalformedReply,
    TargetUnavailable,
}
pub struct Gateway {
    state: Mutex<State>,
    clock: Arc<dyn Clock>,
    start: Duration,
    com: String,
    session: String,
    profile: bool,
    share_id: String,
}
impl Gateway {
    pub fn new(
        daemon: Box<dyn Daemon>,
        clock: Arc<dyn Clock>,
        com: &str,
        session: &str,
        profile: bool,
    ) -> (Arc<Self>, Credentials) {
        assert!(com
            .strip_prefix("COM")
            .and_then(|v| v.parse::<u16>().ok())
            .is_some_and(|n| n > 0 && com == format!("COM{n}")));
        let c = Credentials {
            share_id: random_hex(16),
            invite: random_hex(32),
            probe: random_hex(32),
        };
        let state = State {
            daemon,
            revoked: false,
            published: None,
            probe: Some(digest(&c.probe)),
            probed: false,
            claimed: false,
            invite_hash: digest(&c.invite),
            resume_hash: None,
            peer: None,
            ended: None,
            tickets: HashSet::new(),
            secrets: vec![
                Zeroizing::new(c.invite.clone()),
                Zeroizing::new(c.probe.clone()),
            ],
        };
        (
            Arc::new(Self {
                state: Mutex::new(state),
                start: clock.now(),
                clock,
                com: com.into(),
                session: session.into(),
                profile,
                share_id: c.share_id.clone(),
            }),
            c,
        )
    }
    pub fn publish(&self, host: &str, fingerprint: &str, expires_at: u64) -> Result<String, ()> {
        let label = host.strip_suffix(".trycloudflare.com").ok_or(())?;
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || !hex(fingerprint, 64)
        {
            return Err(());
        }
        let mut s = self.state.lock().map_err(|_| ())?;
        if s.revoked
            || !s.probed
            || s.published.is_some()
            || self.clock.now().saturating_sub(self.start) >= MAX_SHARE
        {
            return Err(());
        }
        s.published = Some(self.clock.now());
        let code = json!({"v":1,"provider":"quick","host":host,"share_id":self.share_id,"server_cert_sha256":fingerprint,"invite":s.secrets[0].as_str(),"expires_at":expires_at});
        let code = format!("sw1:{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(&code).map_err(|_| ())?));
        // 保留實際主動交付的編碼形態，避免誤貼命令後經私有 daemon 寫入 WAL。
        s.secrets.push(Zeroizing::new(code.clone()));
        Ok(code)
    }
    /// 撤銷與派送共用一把鎖；返回後不會再有新 daemon 呼叫。
    pub fn revoke(&self) {
        if let Ok(mut s) = self.state.lock() {
            Self::clear(&mut s);
        }
    }
    /// 正式停止：同一撤權鎖內選定可收結束通知的連線並關閉受理；通知本身不延後撤權。
    pub(crate) fn revoke_peer(&self, stopped: impl FnOnce(Option<u64>)) {
        if let Ok(mut s) = self.state.lock() {
            let peer = s.peer.filter(|peer| self.authorized(&s, *peer));
            Self::clear(&mut s);
            s.ended = peer;
            stopped(peer);
        } else {
            stopped(None);
        }
    }
    fn clear(s: &mut State) {
        s.revoked = true;
        s.peer = None;
        s.probe = None;
        s.resume_hash = None;
        s.invite_hash.fill(0);
        s.secrets.clear();
        s.tickets.clear();
    }
    fn authorized(&self, s: &State, peer: u64) -> bool {
        !s.revoked && s.peer == Some(peer)
            && self.clock.now().saturating_sub(self.start) < MAX_SHARE
    }
    pub fn active(&self, peer: u64) -> bool {
        self.state.lock().is_ok_and(|s| self.authorized(&s, peer))
    }
    pub(crate) fn ended(&self, peer: u64) -> bool {
        self.state.lock().is_ok_and(|s| s.ended == Some(peer))
    }
    fn session(&self, s: &mut State) -> Result<Value, SessionError> {
        let reply = s.daemon.call("session.list", json!({})).map_err(SessionError::Unanswered)?;
        if reply["ok"] != true {
            return Err(SessionError::MalformedReply);
        }
        let row = reply["sessions"]
            .as_array()
            .ok_or(SessionError::MalformedReply)?
            .iter()
            .find(|row| row["session_id"] == self.session && row["com"] == self.com)
            .cloned()
            .ok_or(SessionError::TargetUnavailable)?;
        if ![
            "DETACHED",
            "ATTACHING",
            "ATTACHED",
            "READY",
            "RECOVERING",
            "RELEASED",
            "FLASHING",
        ]
        .contains(&row["state"].as_str().ok_or(SessionError::MalformedReply)?)
        {
            return Err(SessionError::MalformedReply);
        }
        let platform = row["platform"].as_str().ok_or(SessionError::MalformedReply)?;
        if platform.len() > 32
            || platform.chars().any(|c| c.is_control())
            || s.secrets
                .iter()
                .any(|secret| platform.contains(secret.as_str()))
        {
            return Err(SessionError::MalformedReply);
        }
        Ok(row)
    }
    /// 已授權的請求沒有取得 daemon 回覆，而且沒有派送任何命令。
    fn unanswered(&self, s: &mut State, why: DaemonError) -> Value {
        // 等候回覆時可能跨過整場期限；授權已不存在，就不再透露 daemon 狀態。
        if self.clock.now().saturating_sub(self.start) >= MAX_SHARE {
            Self::clear(s);
            return denied(INVALID);
        }
        denied(match why {
            DaemonError::Unavailable => UNANSWERED,
            DaemonError::ConfirmedExit => "SHARE_DAEMON_DOWN",
            // 再試一次也一樣長，不是暫時狀況。
            DaemonError::ReplyTooLarge => FORBIDDEN,
        })
    }
    pub fn handle(&self, peer: u64, raw: &[u8]) -> Value {
        let Ok(mut s) = self.state.lock() else {
            return denied(INVALID);
        };
        // 先取得鎖的請求保留原結果；停止先取得鎖時，選定連線的請求從未派送，直接回結束證據。
        if s.ended == Some(peer) {
            return denied(ENDED);
        }
        if self.clock.now().saturating_sub(self.start) >= MAX_SHARE {
            Self::clear(&mut s);
        }
        let auth = !s.revoked && s.peer == Some(peer);
        let reject = if auth { FORBIDDEN } else { INVALID };
        if s.revoked || raw.len() > MAX_REQUEST {
            return denied(reject);
        }
        // 直接具型別解碼：serde 拒絕重複欄位，不經會覆蓋同名鍵的 Value。
        let mut decoder = serde_json::Deserializer::from_slice(raw);
        let request: Request = match object(&mut decoder) {
            Ok(request) if decoder.end().is_ok() => request,
            _ => return denied(reject),
        };
        match request {
            Request::Probe(p) => {
                if p.share_id != self.share_id || !s.probe.is_some_and(|h| matches(&p.secret, &h)) {
                    return denied(INVALID);
                }
                s.probe = None;
                match self.session(&mut s) {
                    Ok(row) => {
                        s.probed = true;
                        json!({"ok":true,"com":self.com,"state":row["state"]})
                    }
                    Err(_) => denied(INVALID),
                }
            }
            Request::Claim(c) => {
                if c.share_id != self.share_id
                    || s.claimed
                    || !s.published.is_some_and(|t| {
                        self.clock.now().saturating_sub(t) < Duration::from_secs(300)
                    })
                    || !hex(&c.resume_secret, 64)
                    || !matches(&c.invite, &s.invite_hash)
                {
                    return denied(INVALID);
                }
                s.claimed = true;
                s.resume_hash = Some(digest(&c.resume_secret));
                s.peer = Some(peer);
                s.secrets.push(Zeroizing::new(c.resume_secret));
                json!({"ok":true,"com":self.com})
            }
            Request::Resume(r) => {
                if r.share_id != self.share_id
                    || !s.resume_hash.is_some_and(|h| matches(&r.resume_secret, &h))
                {
                    return denied(INVALID);
                }
                s.peer = Some(peer);
                json!({"ok":true,"com":self.com})
            }
            _ if !auth => denied(INVALID),
            Request::List(_) => match self.session(&mut s) {
                Ok(row) => {
                    json!({"ok":true,"sessions":[{"session_id":self.com,"com":self.com,"state":row["state"],"platform":row["platform"],"capabilities":{"command":self.profile && row["state"]=="READY"}}]})
                }
                Err(SessionError::Unanswered(why)) => self.unanswered(&mut s, why),
                Err(_) => denied(FORBIDDEN),
            },
            Request::Submit(c) => {
                let source = c.source.strip_prefix("agent:").unwrap_or("");
                if !self.profile
                    || c.selector != self.com
                    || c.cmd.is_empty()
                    || c.cmd.len() > 4096
                    || c.cmd.chars().any(|c| c.is_control())
                    || !(c.source == "agent" || (!source.is_empty()
                        && source.len() <= 64
                        && source.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))))
                    || c.mode != "line"
                    || c.priority != 10
                    || !c.timeout_s.is_finite()
                    || !(1.0..=60.0).contains(&c.timeout_s)
                    || s.tickets.len() >= 4096
                    || s.secrets
                        .iter()
                        .any(|v| c.cmd.contains(v.as_str()) || c.source.contains(v.as_str()))
                {
                    return denied(FORBIDDEN);
                }
                match self.session(&mut s) {
                    Ok(row) if row["state"] == "READY" => {}
                    Err(SessionError::Unanswered(why)) => return self.unanswered(&mut s, why),
                    _ => return denied(FORBIDDEN),
                }
                // READY 查詢可能跨過期限；仍持同一把鎖，在第二次派送前重驗。
                if self.clock.now().saturating_sub(self.start) >= MAX_SHARE {
                    Self::clear(&mut s);
                    return denied(INVALID);
                }
                // 逐欄建立全新 request；指定 session id，而非外部 selector 或 JSON。
                let params = json!({"selector":self.session,"cmd":c.cmd,"source":c.source,"mode":"line","priority":10,"timeout_s":c.timeout_s});
                let Ok(reply) = s.daemon.call("command.submit", params) else {
                    return denied("SHARE_OUTCOME_UNKNOWN");
                };
                if reply["ok"] != true {
                    // 只映射契約保證在入列前拒絕的錯碼；其他答覆不推定零 TX。
                    let rejected = reply["ok"] == false
                        && reply["error_code"].as_str().is_some_and(|code| SUBMIT_REJECTIONS.contains(&code));
                    return denied(if rejected { FORBIDDEN } else { "SHARE_OUTCOME_UNKNOWN" });
                }
                let Some(ticket) = reply["cmd_id"]
                    .as_str()
                    .filter(|v| !v.is_empty() && v.len() <= 128)
                else {
                    return denied("SHARE_OUTCOME_UNKNOWN");
                };
                if s.secrets.iter().any(|v| ticket.contains(v.as_str())) {
                    return denied("SHARE_OUTCOME_UNKNOWN");
                }
                s.tickets.insert(ticket.into());
                json!({"ok":true,"cmd_id":ticket})
            }
            Request::Get(g) => {
                if !s.tickets.contains(&g.cmd_id) {
                    return denied(FORBIDDEN);
                }
                let reply = match s.daemon.call("command.get", json!({"cmd_id":g.cmd_id})) {
                    Ok(reply) => reply,
                    Err(DaemonError::ReplyTooLarge) => {
                        return json!({"ok":false,"error_code":FORBIDDEN,"truncated":true})
                    }
                    Err(why) => return self.unanswered(&mut s, why),
                };
                if reply["ok"] != true || reply["command"]["cmd_id"] != g.cmd_id {
                    return denied(FORBIDDEN);
                }
                let mut out = serde_json::Map::new();
                for key in [
                    "cmd_id",
                    "status",
                    "state",
                    "rc",
                    "exit_code",
                    "error_code",
                    "output",
                    "stdout",
                    "stderr",
                    "started_at",
                    "completed_at",
                    "created_at",
                    "accepted_at",
                    "done_at",
                    "duration_s",
                    "mode",
                    "source",
                    "partial",
                ] {
                    let v = &reply["command"][key];
                    if v.is_string() || v.is_number() || v.is_boolean() || v.is_null() {
                        if !v.is_null() {
                            out.insert(key.into(), v.clone());
                        }
                    }
                }
                let mut truncated = false;
                for key in ["output", "stdout", "stderr"] {
                    if let Some(Value::String(text)) = out.get_mut(key) {
                        if text.len() > 16000 {
                            let mut n = 16000;
                            while !text.is_char_boundary(n) {
                                n -= 1;
                            }
                            text.truncate(n);
                            truncated = true;
                        }
                    }
                }
                // 原文上限之外，再看最終 JSON 大小：放得下就保留全文；放不下才分配，由需求小的欄位先拿，沒用完的留給長欄。
                let mut empty = out.clone();
                let mut wanted = Vec::with_capacity(3);
                for key in ["output", "stdout", "stderr"] {
                    if let Some(Value::String(text)) = empty.get_mut(key) {
                        wanted.push((text.chars().map(json_cost).sum::<usize>(), key));
                        text.clear();
                    }
                }
                let overhead = json!({"ok":true,"command":empty,"truncated":false}).to_string().len();
                if overhead > MAX_REPLY {
                    return denied(FORBIDDEN);
                }
                let mut left = MAX_REPLY - overhead;
                wanted.sort_unstable();
                for (i, &(want, key)) in wanted.iter().enumerate() {
                    let share = left / (wanted.len() - i);
                    if want <= share {
                        left -= want;
                        continue;
                    }
                    if let Some(Value::String(text)) = out.get_mut(key) {
                        let mut used = 0;
                        let end = text.char_indices().find(|&(_, ch)| {
                            used += json_cost(ch);
                            used > share
                        }).map_or(text.len(), |(offset, _)| offset);
                        text.truncate(end);
                        truncated = true;
                    }
                    left -= share;
                }
                let result = json!({"ok":true,"command":out,"truncated":truncated});
                let encoded = result.to_string();
                if encoded.len() > MAX_REPLY
                    || s.secrets.iter().any(|v| encoded.contains(v.as_str()))
                {
                    return denied(FORBIDDEN);
                }
                result
            }
        }
    }
}

#[cfg(test)]
mod stop_deadline_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    struct FakeClock(AtomicU64);
    impl Clock for FakeClock {
        fn now(&self) -> Duration { Duration::from_secs(self.0.load(Ordering::SeqCst)) }
    }
    struct UnusedDaemon;
    impl Daemon for UnusedDaemon {
        fn call(&mut self, _: &str, _: Value) -> Result<Value, DaemonError> { panic!("撤權不得派送") }
    }
    #[test]
    fn stop_revokes_live_and_resuming_peers_authorization_deadline_is_exclusive() {
        for (seconds, expected) in [(28799, Some(7)), (28800, None)] {
            let clock = Arc::new(FakeClock(AtomicU64::new(0)));
            let (g, _) = Gateway::new(Box::new(UnusedDaemon), clock.clone(), "COM20", "s", true);
            g.state.lock().unwrap().peer = Some(7);
            clock.0.store(seconds, Ordering::SeqCst);
            assert_eq!(g.active(7), expected.is_some());
            g.revoke_peer(|peer| assert_eq!(peer, expected));
            assert!(!g.active(7));
            assert_eq!(g.ended(7), expected.is_some());
        }
    }
    /// 情況表：停止前完成／停止先取鎖／未選定的連線／單獨撤權；UnusedDaemon 證明零派送。
    #[test]
    fn stop_revokes_live_and_resuming_peers_admission_order_decides_reply() {
        let code = |g: &Gateway, peer: u64, raw: &[u8]| g.handle(peer, raw)["error_code"].as_str().unwrap().to_string();
        let list: &[u8] = br#"{"method":"session.list","params":{}}"#;
        let submit: &[u8] = br#"{"method":"command.submit","params":{"selector":"COM20","cmd":"x","source":"agent"}}"#;
        let claim = json!({"method":"claim","params":{"share_id":"a","invite":"b","resume_secret":"c"}}).to_string();
        let resume = json!({"method":"resume","params":{"share_id":"a","resume_secret":"c"}}).to_string();
        for formal in [true, false] {
            let clock = Arc::new(FakeClock(AtomicU64::new(0)));
            let (g, _) = Gateway::new(Box::new(UnusedDaemon), clock.clone(), "COM20", "s", true);
            g.state.lock().unwrap().peer = Some(7);
            // 停止前已完成的請求保留原結果，包括對有效連線回覆的拒絕。
            assert_eq!(code(&g, 7, claim.as_bytes()), INVALID);
            assert_eq!(code(&g, 7, b"{}"), FORBIDDEN);
            if formal { g.revoke_peer(|_| ()) } else { g.revoke() }
            let expected = if formal { ENDED } else { INVALID };
            for raw in [list, submit, claim.as_bytes(), b"{}"] {
                assert_eq!(code(&g, 7, raw), expected);
                assert_eq!(code(&g, 8, raw), INVALID, "未選定的連線不得取得結束證據");
            }
            assert_eq!(code(&g, 8, resume.as_bytes()), INVALID, "停止後續連一律拒絕");
            // 結束證據不因之後到期或再次撤權而改變。
            clock.0.store(28800, Ordering::SeqCst);
            assert_eq!(code(&g, 7, list), expected);
            g.revoke();
            assert_eq!(code(&g, 7, list), expected);
        }
    }
}
