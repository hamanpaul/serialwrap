//! issue 182：重讀先在鎖外準備，再於 manager 的 ownership 鎖內交換。
use super::*;
use crate::profile_catalog::{ProfileCandidate, ProfileCatalog, ProfileSource};

/// 只持有排隊資格，讀檔、解析與編譯期間不持有任何鎖；drop 必定放行下一位。
struct ReloadTurn<'a>(&'a Shared);
impl Drop for ReloadTurn<'_> {
    fn drop(&mut self) {
        lock(&self.0.reload_queue).1 += 1;
        self.0.reload_cv.notify_all();
    }
}
/// 只用目前掃描的名稱與實體路徑證據；不解析檔案系統，也不把不同未知路徑視為同板。
fn same_device_claim(inner: &Inner, left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let left_paths: HashSet<&str> = inner
        .devices
        .iter()
        .filter(|(key, info)| scan_names(key, info).contains(&left))
        .filter(|(_, info)| !info.real_path.is_empty())
        .map(|(_, info)| info.real_path.as_str())
        .collect();
    inner.devices.iter().any(|(key, info)| {
        let names = scan_names(key, info);
        names.contains(&right)
            && (names.contains(&left)
                || (!info.real_path.is_empty() && left_paths.contains(info.real_path.as_str())))
    })
}

impl SessionManager {
    /// 啟動組裝專用：來源與初次載入快照必須由同一次讀取取得，bootstrap 前設定。
    pub fn set_profile_source(&self, source: Arc<dyn ProfileSource>, initial: ProfileCandidate) {
        let _inner = lock(&self.shared.inner);
        let old = self.shared.catalog();
        *lock(&self.shared.catalog) = Arc::new(ProfileCatalog::new(
            initial,
            old.generation,
            old.loaded_at.clone(),
        ));
        *lock(&self.shared.profile_source) = Some(source);
    }
    pub fn profile_catalog(&self) -> Arc<ProfileCatalog> {
        self.shared.catalog()
    }
    #[cfg(feature = "test-fakes")]
    pub fn profile_for_test(&self, sid: &str) -> Option<SessionProfile> {
        lock(&self.shared.inner)
            .sessions
            .get(sid)
            .map(|e| e.profile.clone())
    }
    /// L8 測試同步點：確認指定數量的請求已取得 ticket，不以經過時間推測到達順序。
    #[cfg(feature = "test-fakes")]
    pub fn wait_reload_requests_for_test(&self, expected: u64) {
        let queue = lock(&self.shared.reload_queue);
        let (queue, timeout) = self.shared.reload_cv.wait_timeout_while(
            queue, Duration::from_secs(30), |q| q.0 < expected,
        ).unwrap_or_else(|e| e.into_inner());
        assert!(!timeout.timed_out() && queue.0 >= expected, "reload 請求尚未到達");
    }
    pub fn reload_profiles(&self) -> PyDict {
        let shared = &self.shared;
        let mut queue = lock(&shared.reload_queue);
        let ticket = queue.0;
        queue.0 += 1;
        #[cfg(feature = "test-fakes")]
        shared.reload_cv.notify_all();
        while queue.1 != ticket {
            queue = shared
                .reload_cv
                .wait(queue)
                .unwrap_or_else(|e| e.into_inner());
        }
        drop(queue);
        let _turn = ReloadTurn(shared);
        let Some(source) = lock(&shared.profile_source).clone() else {
            return crate::profile_catalog::ReloadError::invalid("", "未設定 profile 載入來源")
                .response();
        };
        let candidate = match source.read() {
            Ok(c) => c,
            Err(e) => return e.response(),
        };
        let old = shared.catalog();
        if let Some(missing) = old
            .refs
            .iter()
            .find(|r| !candidate.refs.iter().any(|n| n.path == r.path))
        {
            return crate::profile_catalog::ReloadError::invalid(
                &missing.path,
                "先前載入的 profile 檔案已消失",
            )
            .response();
        }
        let mut next = ProfileCatalog::new(candidate, old.generation + 1, shared.now_iso());
        let mut conflicts = Vec::new();
        let files = || {
            PyValue::List(
                next.refs
                    .iter()
                    .map(|r| PyValue::from(r.path.clone()))
                    .collect(),
            )
        };
        let conflict = |session: String, reason: &str| {
            PyValue::Dict(pydict! {
                "session" => session, "reason" => reason.to_string(), "files" => files()
            })
        };
        let mut coms = HashSet::new();
        let mut devices = HashSet::new();
        for p in &next.load.profiles {
            if !coms.insert(&p.com) || !devices.insert(&p.device_by_id) {
                conflicts.push(conflict(p.com.clone(), "重複 COM 或裝置宣告"));
            }
        }
        // 既有 YAML owner 不得刪除或改指；template 欄位可修改，但 owner 用 COM＋原始裝置判斷。
        for p in &old.load.profiles {
            if old.yaml_declared.get(&target_sid(p)) != Some(&p.device_by_id) {
                continue;
            }
            if !next
                .load
                .profiles
                .iter()
                .any(|n| n.com == p.com && n.device_by_id == p.device_by_id)
            {
                conflicts.push(conflict(p.com.clone(), "既有 target 被刪除或 owner 改變"));
            }
        }
        // 結構驗證已在鎖外完成；此後只重驗會隨 attach／bind 改變的 ownership。
        let mut inner = lock(&shared.inner);
        for (index, profile) in next.load.profiles.iter().enumerate() {
            if next.load.profiles[..index]
                .iter()
                .any(|other| same_device_claim(&inner, &profile.device_by_id, &other.device_by_id))
            {
                conflicts.push(conflict(profile.com.clone(), "重複宣告同一裝置的不同名稱"));
            }
        }
        for (device, pin) in &shared.model_snapshot().profile_pins {
            if inner.session_by_id(device).is_some()
                && !next.load.templates.iter().any(|t| &t.profile_name == pin)
            {
                conflicts.push(conflict(device.clone(), "既有 pin 的 template 已不存在"));
            }
        }
        let mut additions = Vec::new();
        for p in &next.load.profiles {
            let existing = old
                .load
                .profiles
                .iter()
                .any(|o| o.com == p.com && o.device_by_id == p.device_by_id);
            if existing {
                continue;
            }
            let holders: Vec<_> = inner
                .sessions
                .values()
                .filter(|e| {
                    e.profile.com == p.com
                        || e.profile.device_by_id == p.device_by_id
                        || same_device_claim(&inner, &p.device_by_id, &e.profile.device_by_id)
                })
                .collect();
            let reserved: Vec<_> = inner.pending_com.iter().filter(|(device, com)| {
                *com == &p.com || same_device_claim(&inner, device, &p.device_by_id)
            }).collect();
            for (device, com) in &reserved {
                conflicts.push(conflict(format!("pending:{com}:{device}"), "新 target 的 COM 或裝置已由動態偵測預配"));
            }
            if holders.is_empty() && reserved.is_empty() {
                additions.push(p.clone());
            } else {
                for holder in holders {
                    conflicts.push(conflict(
                        holder.sid.clone(),
                        "新 target 的 COM 或裝置已有 owner",
                    ));
                }
            }
        }
        if inner.sessions.len() + additions.len() > next.max_sessions {
            conflicts.push(conflict(
                "max_sessions".into(),
                "新增 target 超過 session 上限",
            ));
        }
        if !conflicts.is_empty() {
            return pydict! { "ok" => false, "error_code" => sw_proto::error_codes::ErrorCode::ProfileReloadConflict.as_str(), "conflicts" => PyValue::List(conflicts) };
        }
        // 新 catalog 的宣告 index 沿用既有 actor sid，避免 template 名稱更新後丟失 YAML ownership。
        for p in &old.load.profiles {
            if let Some(e) = inner
                .sessions
                .values()
                .find(|e| e.profile.com == p.com && e.profile_source == "yaml-target")
            {
                next.yaml_declared
                    .insert(e.sid.clone(), p.device_by_id.clone());
            }
        }
        let mut created = Vec::new();
        for profile in additions {
            let presence = inner.devices.iter()
                .find(|(key, info)| scan_names(key, info).contains(&profile.device_by_id.as_str()))
                .map(|(_, info)| (profile.device_by_id.clone(), info.real_path.clone()));
            match shared.create_session_locked(
                &mut inner,
                profile,
                "yaml-target",
                false,
                None,
                None,
                None,
                None,
                None,
            ) {
                Some(sid) => {
                    // 只提供同一掃描快照的 presence，不送 DeviceAttached，不啟動開埠。
                    if let Some((by_id, real_path)) = presence {
                        let _ = inner.sessions[&sid].actor.control.send(ControlEvent::DevicePresent { by_id, real_path });
                    }
                    created.push(sid);
                }
                None => {
                    for sid in created {
                        if let Some(e) = inner.sessions.shift_remove(&sid) {
                            let (reply, _) = crossbeam_channel::bounded(1);
                            let _ = e.actor.control.send(ControlEvent::Shutdown { reply });
                        }
                    }
                    return crate::profile_catalog::ReloadError::invalid(
                        "",
                        "建立新 target actor 失敗，catalog 未交換",
                    )
                    .response();
                }
            }
        }
        // 所有 actor 都建立成功後才登錄 alias；失敗回滾不留下 registry 半套更新。
        let now = shared.now_iso();
        for sid in &created {
            let entry = &inner.sessions[sid];
            shared.model_apply(StateDelta::AliasSet {
                alias: entry.profile.alias.clone(),
                row: Some(yaml_alias_row(sid, &entry.profile.alias, &now)),
            });
        }
        let status = next.status();
        *lock(&shared.catalog) = Arc::new(next);
        let mut result = pydict! { "ok" => true };
        for (key, value) in status.0.iter() {
            result.insert(key, value.clone());
        }
        result
    }
}
