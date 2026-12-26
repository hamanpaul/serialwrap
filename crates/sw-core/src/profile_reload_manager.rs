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
        // 只列出與這筆衝突有關的檔；`hit` 判斷某個 target（COM、裝置）是否相關。
        let files_in = |refs: &[&[crate::profile_catalog::ProfileRef]], hit: &dyn Fn(&str, &str) -> bool| {
            let mut paths: Vec<String> = Vec::new();
            for r in refs.iter().flat_map(|refs| refs.iter()) {
                if !paths.contains(&r.path) && r.targets.iter().any(|(com, device)| hit(com, device)) {
                    paths.push(r.path.clone());
                }
            }
            paths
        };
        let conflict_in = |session: String, reason: &str, files: Vec<String>| {
            PyValue::Dict(pydict! {
                "session" => session, "reason" => reason.to_string(),
                "files" => PyValue::List(files.into_iter().map(PyValue::from).collect())
            })
        };
        // 新設定裡宣告 `com` 的檔。
        let conflict = |session: String, reason: &str, com: &str| {
            conflict_in(session, reason, files_in(&[&next.refs], &|c, _| c == com))
        };
        let mut coms = HashSet::new();
        let mut devices = HashSet::new();
        for p in &next.load.profiles {
            if !coms.insert(&p.com) || !devices.insert(&p.device_by_id) {
                let files = files_in(&[&next.refs], &|com, device| com == p.com || device == p.device_by_id);
                conflicts.push(conflict_in(p.com.clone(), "重複 COM 或裝置宣告", files));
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
                // 原本宣告它的檔，以及新設定裡改用同一個 COM 或裝置的檔。
                let files = files_in(&[&old.refs, &next.refs], &|com, device| com == p.com || device == p.device_by_id);
                conflicts.push(conflict_in(p.com.clone(), "既有 target 被刪除或 owner 改變", files));
            }
        }
        // 結構驗證已在鎖外完成；此後只重驗會隨 attach／bind 改變的 ownership。
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = lock(&shared.alias_pre_lock_hook).clone() { hook(); }
        // 與 alias.assign 相同鎖序；防止鎖外算好的舊 registry 在交換後覆寫新 YAML owner。
        #[cfg(not(feature = "test-fakes"))]
        let _alias_operation = lock(&shared.alias_operation_lock);
        #[cfg(feature = "test-fakes")]
        let _alias_operation = match shared.alias_operation_lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let hook = lock(&shared.reload_alias_blocked_hook).take();
                if let Some(hook) = hook { hook(); }
                lock(&shared.alias_operation_lock)
            }
        };
        let mut inner = lock(&shared.inner);
        for entry in inner.sessions.values() {
            if entry.io.pending_detection.load(Ordering::SeqCst) {
                conflicts.push(conflict(entry.profile.com.clone(), "正在重新偵測 profile，完成後再重讀", &entry.profile.com));
            }
        }
        for (index, profile) in next.load.profiles.iter().enumerate() {
            if let Some(other) = next.load.profiles[..index]
                .iter()
                .find(|other| same_device_claim(&inner, &profile.device_by_id, &other.device_by_id))
            {
                let files = files_in(&[&next.refs], &|com, _| com == profile.com || com == other.com);
                conflicts.push(conflict_in(profile.com.clone(), "重複宣告同一裝置的不同名稱", files));
            }
        }
        let model = shared.model_snapshot();
        for (device, pin) in &model.profile_pins {
            if inner.session_by_id(device).is_some()
                && !next.load.templates.iter().any(|t| &t.profile_name == pin)
            {
                // template 可能原本在任何一個檔，無法歸到單一檔案時列出全部。
                let files = next.refs.iter().map(|r| r.path.clone()).collect();
                conflicts.push(conflict_in(device.clone(), "既有 pin 的 template 已不存在", files));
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
                conflicts.push(conflict(format!("pending:{com}:{device}"), "新 target 的 COM 或裝置已由動態偵測預配；請選擇未預配的 COM／裝置，或重啟 daemon 讓新 target 生效", &p.com));
            }
            let online = inner.devices.iter().any(|(key, info)| {
                scan_names(key, info).contains(&p.device_by_id.as_str())
            });
            if online {
                conflicts.push(conflict(p.com.clone(),
                    "新 target 的裝置已在線；請改用 session pin＋session clear 套用 template，或重啟 daemon 讓新 target 生效", &p.com));
            }
            let alias_taken = model.aliases.contains_key(&p.alias)
                || inner.sessions.values().any(|e| e.profile.alias == p.alias)
                || next.load.profiles.iter().any(|other| other.com != p.com && other.alias == p.alias);
            if alias_taken {
                conflicts.push(conflict(p.com.clone(),
                    "新 target 的 alias 已有指派（含離線持久化指派）；請選擇未指派的 alias 或明確解除既有指派後重讀", &p.com));
            }
            if holders.is_empty() && reserved.is_empty() && !online && !alias_taken {
                additions.push(p.clone());
            } else {
                for holder in holders {
                    conflicts.push(conflict(
                        holder.sid.clone(),
                        "新 target 的 COM 或裝置已有 owner；請選擇未占用的 COM／裝置，或重啟 daemon 讓新 target 生效",
                        &p.com,
                    ));
                }
            }
        }
        if inner.sessions.len() + additions.len() > next.max_sessions {
            let files = files_in(&[&next.refs], &|com, _| additions.iter().any(|p| p.com == com));
            conflicts.push(conflict_in("max_sessions".into(), "新增 target 超過 session 上限", files));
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
        // 宣告換了，裝置監看的下一次期限要跟著重算。
        let _ = shared.watcher_changed.0.try_send(());
        let mut result = pydict! { "ok" => true };
        for (key, value) in status.0.iter() {
            result.insert(key, value.clone());
        }
        result
    }
}
