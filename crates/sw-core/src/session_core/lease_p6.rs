//! P6 Task 7：interactive lease 差量（07 Task 7、D-08、D-16、D-22、parity-amendments #56）。
//!
//! 06 T14 已交付 agent lease 的 open／send／status／close、tick 與 `LeaseExpiry`；本檔補 human lease、
//! soft preempt 的 stash 還原、`_PostCloseAction`、peer-loss grace、self-heal、retained human 與全域 LeaseIndex 效果。

use std::sync::Arc;

use sw_proto::constants::{ATTACHED_CONSOLE_LEASE_TIMEOUT_S, HUMAN_PEER_GRACE_S};
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyValue};

use super::*;
use crate::lease::{lease_context, PostClose};
use crate::rescue::{classify_attached_rescue_with, RescueClass};
use crate::uart_bridge::WorkerSnapshot;

pub(super) fn secs_to_ns(s: f64) -> u64 {
    (s.max(0.0) * 1_000_000_000.0) as u64
}

/// agent lease 關閉時，期間暫存的字何時補送。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplayOnClose {
    Now,
    /// 由顯式 tick 關閉：補送的 hold 另外記下。
    Tick,
    /// 這裡不補送，留給下一個回放點。
    Skip,
}

impl SessionCore {
    // ---------------- 公開存取子 ----------------

    /// 目前 active lease（唯讀）。
    pub fn active_lease(&self) -> Option<&InteractiveLease> {
        self.lease.as_ref()
    }

    /// soft preempt／ATTACHED 救援時 stash 的 human lease。
    pub fn stashed_human_lease(&self) -> Option<&InteractiveLease> {
        self.stashed_human.as_ref()
    }

    /// `_lease_context(lease, bridge)`（02 §6.2）。
    pub fn lease_context_now(&self, now: Mono) -> PyDict {
        lease_context(
            self.lease.as_ref(),
            self.human.ownership.last_human_input_at,
            now,
        )
    }

    /// worker 健康覆寫（`snapshot()["running"]`／`["serial_alive"]`；只供測試注入）。正式路徑取
    /// `SelfTestProbes::bridge_snapshot`（manager 注入）；兩者皆未設定時視為健康。
    pub fn set_worker_health(&mut self, probe: Arc<dyn Fn() -> WorkerSnapshot + Send + Sync>) {
        self.worker_health = Some(probe);
    }

    // ---------------- 緩衝效果 ----------------

    pub(super) fn lease_index(&mut self, op: LeaseIndexOp) {
        self.fx_buf.push(Effect::LeaseIndex(op));
    }

    fn insert_lease_index(&mut self, lease: &InteractiveLease) {
        let interactive_id = lease.interactive_id.clone();
        let op = if lease.mirror_client_lifetime.is_some() {
            LeaseIndexOp::InsertTcpMirror { interactive_id }
        } else {
            LeaseIndexOp::Insert { interactive_id }
        };
        self.lease_index(op);
    }

    /// 併入本事件緩衝的效果：`LeaseIndex` 一律排在本批最前（必然先於 `Reply` 與 `StartOp`，07 Task 7 效果順序不變式），其餘附加在尾端。
    pub(super) fn drain_fx_buf(&mut self, effects: &mut Vec<Effect>) {
        if self.fx_buf.is_empty() {
            return;
        }
        let buf = std::mem::take(&mut self.fx_buf);
        let (index, rest): (Vec<Effect>, Vec<Effect>) =
            buf.into_iter().partition(|e| matches!(e, Effect::LeaseIndex(_)));
        effects.splice(0..0, index);
        effects.extend(rest);
    }

    // ---------------- close（`_close_interactive_locked`＋`_PostCloseAction.execute`） ----------------

    pub(super) fn close_lease_tick(&mut self) {
        self.close_lease_inner(true, ReplayOnClose::Tick);
        self.sync_tcp_console_lease(self.now_cache);
    }

    pub(super) fn close_lease_p6(&mut self, expired: bool) {
        self.close_lease_inner(expired, ReplayOnClose::Now);
        self.sync_tcp_console_lease(self.now_cache);
    }

    fn close_lease_inner(&mut self, expired: bool, replay: ReplayOnClose) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        let preempted_tcp_mirror_lifetime = lease.preempted_tcp_mirror_lifetime;
        let now = self.now_cache;
        self.bump_owner_gen();
        if expired {
            for evicted in self.tombstones.push_evicting(lease.interactive_id.clone(), "expired") {
                self.lease_index(LeaseIndexOp::Remove { interactive_id: evicted });
            }
        } else {
            self.lease_index(LeaseIndexOp::Remove {
                interactive_id: lease.interactive_id.clone(),
            });
        }
        if let Some((client_id, lifetime)) = lease.suspended_direct.clone() {
            // issue 503：開 lease 時暫停的是沒有 lease 的直接輸入者。同一個 console（client_id 與 lifetime 都相同）還在線就把直接
            // 輸入權還給他（仍然沒有 lease），暫存的字走既有的回放點；離線或換了新連線則輸入權不還，暫存已在離線時照孤兒輸入處理。
            self.human_set_owner(None);
            let live = self.human.is_live(&client_id, lifetime);
            let post = PostClose {
                needs_resume: true,
                clear_owner_after_resume: !live,
                ..PostClose::default()
            };
            self.execute_post_close(post, replay);
            return;
        }
        if !lease.suspended_human {
            // 一般 close：`bridge.set_interactive_owner(None)`。
            self.human_set_owner(None);
            if !lease.is_human() {
                let mut fx = Vec::new();
                self.replay_on_close(false, replay, &mut fx);
                self.fx_buf.extend(fx);
            }
            return;
        }
        let mut post = PostClose {
            needs_resume: true,
            ..PostClose::default()
        };
        let stash = self.stashed_human.as_ref().cloned();
        let live_tcp_owner = self.human.live_tcp_raw_owner();
        let mut restored = false;
        if let Some(stash) = stash.as_ref() {
            let cid = stash.human_client_id().unwrap_or("").to_string();
            let mirror_still_owned = stash.mirror_client_lifetime.is_some_and(|lifetime| {
                live_tcp_owner.as_ref().is_some_and(|(owner, live_lifetime)| {
                    owner == &stash.owner && *live_lifetime == lifetime
                })
            });
            let stash_alive = if stash.mirror_client_lifetime.is_some() {
                mirror_still_owned
            } else {
                !stash.expired(now) && self.human_peer_present(&cid)
            };
            if stash_alive {
                self.clear_tcp_mirror_revocation_for_human_owner(&stash.owner);
            }
            if stash.mirror_client_lifetime.is_some() && stash_alive {
                // TCP mirror 只作簿記；raw handback 與回放沿既有 PostClose／resume 路徑。
                // resume 後的 sync 依當下存活 client 重建鏡像，guard 關閉時則只撤簿記。
                self.forget_stashed_tcp_mirror();
            } else if stash_alive {
                self.stashed_human.take();
                self.lease = Some(stash.clone());
                self.insert_lease_index(stash);
                self.human_set_owner(Some(&stash.owner));
                restored = true;
                post.replay_allowed = true;
            }
        }
        if !restored {
            let live_tcp_preempted_owner = preempted_tcp_mirror_lifetime.is_some()
                && live_tcp_owner.is_some();
            let live_stashed_tcp_owner = stash.as_ref().is_some_and(|old| {
                old.mirror_client_lifetime.is_some()
                    && live_tcp_owner.as_ref().is_some_and(|(owner, lifetime)| {
                        old.owner == *owner && old.mirror_client_lifetime == Some(*lifetime)
                    })
            });
            if live_tcp_preempted_owner {
                // 有效 TCP stash 保留 deferred；失效 stash 才清除舊 client 的輸入。
                if !live_stashed_tcp_owner {
                    post.dropped_stash_client = stash
                        .as_ref()
                        .and_then(|old| old.human_client_id())
                        .map(str::to_string);
                }
                // 巢狀 suspend 尚有其他 operation 時，先移除已關閉 agent 的 raw owner；
                // 最外層 owner 仍只能由 resume_human 恢復。
                if self.human.ownership.suspend_depth > 1 {
                    self.human_set_owner(None);
                }
                post.clear_owner_after_resume = false;
            } else {
                if let Some(stash) = stash.as_ref() {
                    if stash.mirror_client_lifetime.is_some() {
                        self.forget_stashed_tcp_mirror();
                    } else {
                        self.stashed_human.take();
                    }
                    post.dropped_stash_client = stash.human_client_id().map(str::to_string);
                }
                self.human_set_owner(None);
                post.clear_owner_after_resume = true;
            }
        }
        self.execute_post_close(post, replay);
    }

    /// `_PostCloseAction.execute` 等價；D-16：stash 未還原時先刪除該 client 的 deferred 再 resume。
    fn execute_post_close(&mut self, post: PostClose, replay: ReplayOnClose) {
        if !post.needs_resume {
            return;
        }
        let mut fx = Vec::new();
        if let Some(cid) = post.dropped_stash_client.as_deref() {
            // issue 355（O8）：stash 未還原的 client 照離線處理（O2、O5）；其 deferred 來自 raw 擷取。
            if self.orphan_client_input(cid, Some(false), &mut fx) > 0 {
                self.notify_stored_input_expired(cid, &mut fx);
            }
        }
        let resumed = self.resume_human();
        if post.clear_owner_after_resume {
            self.human_set_owner(None);
        }
        self.replay_on_close(resumed, replay, &mut fx);
        self.fx_buf.extend(fx);
    }

    /// agent lease 關閉是回放點：期間暫存的字不必等下一次按鍵，開啟 lease 時有沒有人可暫停、那個人是否已離線都一樣。輸入權已
    /// 切換完才呼叫。
    fn replay_on_close(&mut self, resumed: bool, replay: ReplayOnClose, fx: &mut Vec<Effect>) {
        if replay == ReplayOnClose::Skip {
            return;
        }
        let before_hold = self.human.replay_hold.as_ref().map(|h| h.hold_id);
        if resumed || self.deferred_replay_context_open() {
            self.replay_point(fx);
        }
        if replay == ReplayOnClose::Tick {
            let after = self.human.replay_hold.as_ref().filter(|h| !h.revoked).map(|h| h.hold_id);
            if after.is_some() && after != before_hold {
                self.tick_close_hold = after;
            }
        }
    }

    /// DF-20（OD-37 範圍，rulings/p6.md round4-cont OWNER-BATCH #4）：`session recover` 受理與重新開機 banner 時，
    /// 既有 agent lease 失效（一般 close：不留 expired tombstone，舊 id 之後回 `INTERACTIVE_NOT_FOUND`；stash 的
    /// human lease 依 PostClose 還原）。human console lease 跟隨仍掛著的 console，不在此失效。Python 現行照送。
    pub(super) fn invalidate_agent_lease_df20(&mut self) {
        if self.lease.as_ref().is_some_and(|lease| !lease.is_human()) {
            // 接著就是救援或重探：暫存的字不搶在救援鍵之前寫到板子。救援開始時照舊作廢，重探結束時照順序送出。
            self.close_lease_inner(false, ReplayOnClose::Skip);
            self.sync_tcp_console_lease(self.now_cache);
        }
    }

    /// drain Phase 1：lease 移除、stash 丟棄（無 resume／回放）。
    pub(super) fn clear_interactive_p6(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.bump_owner_gen();
            self.lease_index(LeaseIndexOp::Remove {
                interactive_id: lease.interactive_id,
            });
            self.human_set_owner(None);
        }
        if let Some(stash) = self.stashed_human.take() {
            self.lease_index(LeaseIndexOp::Remove {
                interactive_id: stash.interactive_id,
            });
        }
    }

    // ---------------- refresh（`_refresh_interactive_locked`） ----------------

    pub(super) fn human_peer_present(&self, client_id: &str) -> bool {
        self.human.consoles.contains_key(client_id)
            && self.human.peer_present.get(client_id).copied().unwrap_or(true)
    }

    /// RPC 路徑的完整 refresh。
    pub(super) fn refresh_lease_p6(&mut self, now: Mono) {
        self.sync_tcp_console_lease(now);
        self.refresh_inner(now, true);
        self.sync_tcp_console_lease(now);
    }

    /// TCP raw owner 的 session lease 鏡像。只更新 Lease／LeaseIndex，不授 raw owner、不改 owner_gen。
    pub(super) fn sync_tcp_console_lease(&mut self, now: Mono) {
        self.prune_tcp_mirror_revocations();
        if !self.tcp_mirror_guard_allows_new() {
            if self.lease.as_ref().is_some_and(|lease| lease.mirror_client_lifetime.is_some()) {
                self.forget_active_tcp_mirror();
            }
            if self
                .stashed_human
                .as_ref()
                .is_some_and(|lease| lease.mirror_client_lifetime.is_some())
            {
                self.forget_stashed_tcp_mirror();
            }
            return;
        }

        let active_was_explicitly_revoked = self.lease.as_ref().is_some_and(|lease| {
            lease.mirror_client_lifetime.is_some_and(|lifetime| {
                self.tcp_mirror_is_revoked(&lease.owner, lifetime)
            })
        });
        if active_was_explicitly_revoked {
            self.forget_active_tcp_mirror();
        }
        let stashed_was_explicitly_revoked = self.stashed_human.as_ref().is_some_and(|lease| {
            lease.mirror_client_lifetime.is_some_and(|lifetime| {
                self.tcp_mirror_is_revoked(&lease.owner, lifetime)
            })
        });
        if stashed_was_explicitly_revoked {
            self.forget_stashed_tcp_mirror();
        }

        let logical_owner = self.human.live_tcp_raw_owner();
        let active_matches = self.lease.as_ref().is_some_and(|lease| {
            logical_owner.as_ref().is_some_and(|(owner, lifetime)| {
                lease.mirror_client_lifetime == Some(*lifetime) && lease.owner == *owner
            })
        });
        let stashed_matches = self.stashed_human.as_ref().is_some_and(|lease| {
            logical_owner.as_ref().is_some_and(|(owner, lifetime)| {
                lease.mirror_client_lifetime == Some(*lifetime) && lease.owner == *owner
            })
        });

        if self.lease.as_ref().is_some_and(|lease| lease.mirror_client_lifetime.is_some()) && !active_matches {
            self.forget_active_tcp_mirror();
        }
        if self
            .stashed_human
            .as_ref()
            .is_some_and(|lease| lease.mirror_client_lifetime.is_some())
            && !stashed_matches
        {
            self.forget_stashed_tcp_mirror();
        }
        if active_matches || stashed_matches {
            return;
        }
        let Some((owner, lifetime)) = logical_owner else {
            return;
        };
        if self.tcp_mirror_is_revoked(&owner, lifetime) {
            return;
        }

        // 新鏡像沿用既有的交接 admission 與 bridge／state／stop／flash guards；它不接觸 ownership。
        if !self.tcp_mirror_guard_allows_new() {
            return;
        }
        let gate = self.deps.registry.admission_gate();
        let Some(ticket) = gate.admit("session.interactive_open", Some(&self.profile.com)) else {
            return;
        };
        let _admission = crate::admission::AdmissionTicket::new(gate, ticket);
        if !self.tcp_mirror_guard_allows_new()
            || !self.human.live_tcp_raw_owner().is_some_and(|(current_owner, current_lifetime)| {
                current_owner == owner && current_lifetime == lifetime
            })
        {
            return;
        }

        let id = self.next_uuid();
        let timeout = self
            .profile
            .template
            .hard_timeout_s
            .max(ATTACHED_CONSOLE_LEASE_TIMEOUT_S);
        let mut mirror = InteractiveLease::new(
            id.clone(),
            owner,
            self.wall_iso(),
            timeout,
            now,
            false,
        );
        mirror.mirror_client_lifetime = Some(lifetime);
        match self.lease.as_ref() {
            None if self.stashed_human.is_none() => {
                self.lease = Some(mirror);
                let mirror = self.lease.as_ref().expect("剛建立 TCP mirror").clone();
                self.insert_lease_index(&mirror);
            }
            Some(active) if !active.is_human() && active.suspended_human && self.stashed_human.is_none() => {
                self.stashed_human = Some(mirror);
                let mirror = self.stashed_human.as_ref().expect("剛 stash TCP mirror").clone();
                self.insert_lease_index(&mirror);
            }
            // Agent／一般 human lease 與非 mirror stash 都是既有權威，不由 TCP mirror 覆蓋。
            _ => {}
        }
    }

    /// TCP self-heal 與 lease mirror 必須在同一組 lifecycle／flash／handoff 條件下才可授權或建帳。
    ///
    /// issue 325（BC-38 R8，V053-f8730cc-4）：同步 reboot 的 RECOVERING（reboot 恢復進行中）也保留鏡像，與 PTY human lease
    /// 一致：這段期間 agent 可以開 boot_interrupt lease，human 優先的判定與 soft preempt 的還原都要看得到 TCP raw owner。
    /// self-heal 另有 READY／ATTACHED 的狀態條件，RECOVERING 不新授 raw owner。
    fn tcp_mirror_guard_allows_new(&self) -> bool {
        self.generations.conn_epoch.is_some()
            && (matches!(self.state, SessionState::Ready | SessionState::Attached)
                || (self.state == SessionState::Recovering && self.reboot_recovery.is_some()))
            && self.stop.is_none()
            && self.pending_open_stop.is_none()
            && !self.shutdown_requested
            && !self.shutdown_complete
            && !self.flash_busy()
            && !self.handoff_frozen()
    }

    fn tcp_mirror_is_revoked(&self, owner: &str, lifetime: u64) -> bool {
        owner
            .strip_prefix("human:")
            .is_some_and(|client_id| self.tcp_mirror_revocations.contains(&(client_id.to_string(), lifetime)))
    }

    /// 記錄明確 close／detach 對應的 TCP client lifetime；不動 raw ownership、admission 或輸入佇列。
    pub(super) fn mark_tcp_mirror_revoked_for_client(&mut self, client_id: &str, lifetime: u64) {
        self.tcp_mirror_revocations
            .insert((client_id.to_string(), lifetime));
    }

    pub(super) fn mark_tcp_mirror_revoked_for_lease(&mut self, lease: &InteractiveLease) {
        let Some(client_id) = lease.human_client_id() else {
            return;
        };
        let lifetime = lease.mirror_client_lifetime.or_else(|| {
            self.human
                .consoles
                .get(client_id)
                .filter(|console| {
                    console.kind == crate::human_console::ConsoleTransportKind::TcpTelnet
                })
                .map(|console| console.client_lifetime)
        });
        if let Some(lifetime) = lifetime {
            self.mark_tcp_mirror_revoked_for_client(client_id, lifetime);
        }
    }

    /// 既有授權路徑重授仍登記的 TCP human owner 時清除該 console 目前 lifetime 的撤權。
    pub(super) fn clear_tcp_mirror_revocation_for_human_owner(&mut self, owner: &str) {
        let Some(client_id) = owner.strip_prefix("human:") else {
            return;
        };
        let lifetime = self
            .human
            .consoles
            .get(client_id)
            .filter(|console| {
                console.kind == crate::human_console::ConsoleTransportKind::TcpTelnet
            })
            .map(|console| console.client_lifetime);
        if let Some(lifetime) = lifetime {
            self.clear_tcp_mirror_revocation_for_client_lifetime(client_id, lifetime);
        }
    }

    /// 新 accept 代表同一 client id 已進入新的 lifetime，舊撤權不延伸至新連線。
    pub(super) fn clear_tcp_mirror_revocations_for_client(&mut self, client_id: &str) {
        self.tcp_mirror_revocations
            .retain(|(revoked_client, _)| revoked_client != client_id);
    }

    /// EOF 只清除完全相符的 client lifetime，遲到的舊 EOF 不會碰新連線的記錄。
    pub(super) fn clear_tcp_mirror_revocation_for_client_lifetime(
        &mut self,
        client_id: &str,
        lifetime: u64,
    ) {
        self.tcp_mirror_revocations
            .remove(&(client_id.to_string(), lifetime));
    }

    /// 撤權只對仍登記中的精確 client lifetime 有效；主動 close 後不送 EOF 的連線也在此回收。
    pub(super) fn prune_tcp_mirror_revocations(&mut self) {
        let consoles = &self.human.consoles;
        self.tcp_mirror_revocations.retain(|(client_id, lifetime)| {
            consoles
                .get(client_id)
                .is_some_and(|console| console.client_lifetime == *lifetime)
        });
    }

    /// 測試專用：目前記錄的 TCP mirror 撤權 lifetime 數量。
    #[cfg(feature = "test-fakes")]
    pub fn tcp_mirror_revocation_count_for_test(&self) -> usize {
        self.tcp_mirror_revocations.len()
    }

    /// 自 EOF／owner 替換移除指定 client lifetime 的 mirror；不呼叫 human_set_owner。
    pub(super) fn forget_tcp_console_mirror_for_client(&mut self, client_id: &str, lifetime: u64) {
        let owner = format!("human:{client_id}");
        if self.lease.as_ref().is_some_and(|lease| {
            lease.owner == owner && lease.mirror_client_lifetime == Some(lifetime)
        }) {
            self.forget_active_tcp_mirror();
        }
        if self.stashed_human.as_ref().is_some_and(|lease| {
            lease.owner == owner && lease.mirror_client_lifetime == Some(lifetime)
        }) {
            self.forget_stashed_tcp_mirror();
        }
    }

    fn forget_active_tcp_mirror(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.lease_index(LeaseIndexOp::Remove {
                interactive_id: lease.interactive_id,
            });
        }
    }

    fn forget_stashed_tcp_mirror(&mut self) {
        if let Some(lease) = self.stashed_human.take() {
            self.lease_index(LeaseIndexOp::Remove {
                interactive_id: lease.interactive_id,
            });
        }
    }

    /// `owner_check`：RPC 路徑比照 Python 檢查 `snapshot()["interactive_owner"] == lease.owner`；
    /// hub 掃描路徑只在未 suspend 時檢查（Python 不會在 agent 命令期間週期 refresh，否則會誤拆 human lease）。
    fn refresh_inner(&mut self, now: Mono, rpc: bool) {
        let Some(lease) = self.lease.as_ref() else {
            return;
        };
        if lease.mirror_client_lifetime.is_some() {
            // TCP EOF／重連由 data lane 的 exact lifetime 與 sync_tcp_console_lease 結算；不可套
            // PTY peer grace 或 active-owner-only 檢查，否則 agent 命令 suspend 期間會拆掉 mirror。
            return;
        }
        if !lease.is_human() {
            if lease.expired(now) {
                self.close_lease_p6(true);
            }
            return;
        }
        if self.generations.conn_epoch.is_none() {
            self.close_lease_p6(false);
            return;
        }
        let cid = lease.human_client_id().unwrap_or("").to_string();
        if !self.human_peer_present(&cid) {
            let lost = lease.peer_lost_at;
            match lost {
                None => {
                    if let Some(l) = self.lease.as_mut() {
                        l.peer_lost_at = Some(now);
                    }
                }
                Some(at) if now.saturating_sub(at) <= secs_to_ns(HUMAN_PEER_GRACE_S) => {}
                Some(_) => {
                    // 超過 grace：`bridge.detach_console(client_id)` 後一般 close。
                    self.detach_console_p6(&cid);
                    if !self.is_console_removal_pending(&cid) {
                        self.close_lease_p6(false);
                    }
                }
            }
            return;
        }
        if let Some(l) = self.lease.as_mut() {
            l.peer_lost_at = None;
        }
        let ownership = &self.human.ownership;
        let lease_owner = self.lease.as_ref().map(|l| l.owner.as_str());
        // issue 499：輸入閘門已開、還在等自己排隊的整行跑完的人，lease 照樣是他的。
        let waiting = !ownership.admission_blocked && ownership.pending_owner.as_deref() == lease_owner;
        let owner_ok = waiting || lease_owner == ownership.interactive_owner.as_deref();
        let check = rpc || (self.human.ownership.suspend_depth == 0 && !self.human.ownership.admission_blocked);
        if check && !owner_ok {
            self.close_lease_p6(false);
        }
    }

    /// `bridge.detach_console`（#78）＋關閉該 console。
    pub(super) fn detach_console_p6(&mut self, client_id: &str) -> bool {
        // issue 416：清理程序已移除、仍在結算佇列者回 CONSOLE_NOT_FOUND，不改變其結算；human lease 不在此關閉
        // （呼叫端見 pending 即略過），由結算完成後的 lease 刷新收尾。
        if !self.human.consoles.contains_key(client_id) || self.is_console_hidden(client_id) {
            return false;
        }
        let lifetime = self
            .human
            .consoles
            .get(client_id)
            .map(|record| record.client_lifetime);
        // issue 355（O2、O3）：與斷線同一套處理；延後移除 console 紀錄時也在此刻切割並記住離線時刻。
        let mut fx = Vec::new();
        self.orphan_client_input(client_id, None, &mut fx);
        self.fx_buf.extend(fx);
        if let Some(lifetime) = lifetime.filter(|lifetime| {
            self.start_pending_console_removal(
                client_id,
                *lifetime,
                super::PendingConsoleRemoval::Detach,
            )
        }) {
            self.human.peer_present.insert(client_id.to_string(), false);
            self.forget_tcp_console_mirror_for_client(client_id, lifetime);
            self.prune_tcp_mirror_revocations();
            self.sync_tcp_console_lease(self.now_cache);
            self.fx_buf.push(Effect::ConsoleClose {
                client_id: client_id.to_string(),
            });
            return true;
        }
        let before = self.human.ownership.interactive_owner.clone();
        self.human.ownership.on_detach(client_id);
        self.after_owner_change(before);
        if let Some(lifetime) = lifetime {
            self.forget_tcp_console_mirror_for_client(client_id, lifetime);
        }
        let removed = self.human.lane.remove_client(client_id);
        self.settle_removed_replays(&removed);
        self.human.remove_console(client_id);
        self.prune_tcp_mirror_revocations();
        self.fx_buf.push(Effect::ConsoleClose {
            client_id: client_id.to_string(),
        });
        true
    }

    /// hub 掃描後：human lease 的 peer grace（D-14 `ConsolePeerGraceExpired`）與 self-heal（`session_manager.py` reaper 段）。
    pub(super) fn after_console_scan(&mut self, now: Mono) {
        self.sync_tcp_console_lease(now);
        self.refresh_inner(now, false);
        self.sync_tcp_console_lease(now);
        self.self_heal(now);
        self.sync_tcp_console_lease(now);
    }

    fn self_heal(&mut self, now: Mono) {
        self.grant_waiting_owner();
        let o = &self.human.ownership;
        if o.interactive_owner.is_some() || o.suspended_owner.is_some() || o.agent_active || o.flash_mode {
            return;
        }
        let Some(primary) = self.human.primary_client_id.clone() else {
            return;
        };
        let primary_is_tcp = self
            .human
            .consoles
            .get(&primary)
            .is_some_and(|console| console.kind == crate::human_console::ConsoleTransportKind::TcpTelnet);
        if primary_is_tcp && !self.tcp_mirror_guard_allows_new() {
            return;
        }
        if !self.human_peer_present(&primary) {
            return;
        }
        if !matches!(self.state, SessionState::Ready | SessionState::Attached) || self.lease.is_some() {
            return;
        }
        let gate = self.deps.registry.admission_gate();
        let Some(ticket) = gate.admit("session.interactive_open", Some(&self.profile.com)) else {
            return;
        };
        let _admission = crate::admission::AdmissionTicket::new(gate, ticket);
        if self.handoff_frozen() || (primary_is_tcp && !self.tcp_mirror_guard_allows_new()) {
            return;
        }
        let owner = format!("human:{primary}");
        if self.queued_lines_go_first(&owner) || !self.human.ownership.try_grant_if_idle(&owner) {
            return;
        }
        // grant 屬 owner 變更（arch §5.3）；lease 只補記錄，不再 set_interactive_owner（`_record_self_heal_lease_locked`）。
        self.bump_owner_gen();
        let tcp_lifetime = self
            .human
            .live_tcp_raw_owner()
            .filter(|(live_owner, _)| live_owner == &owner)
            .map(|(_, lifetime)| lifetime);
        if let Some(lifetime) = tcp_lifetime {
            // self-heal 是既有的 raw owner 授權路徑；重新授予後沿修前行為補記 human lease。
            self.clear_tcp_mirror_revocation_for_client_lifetime(&primary, lifetime);
        }
        let id = self.next_uuid();
        let timeout = self
            .profile
            .template
            .hard_timeout_s
            .max(ATTACHED_CONSOLE_LEASE_TIMEOUT_S);
        let mut lease = InteractiveLease::new(id.clone(), owner.clone(), self.wall_iso(), timeout, now, false);
        if let Some(lifetime) = tcp_lifetime {
            lease.mirror_client_lifetime = Some(lifetime);
            self.lease = Some(lease.clone());
            self.insert_lease_index(&lease);
        } else {
            self.lease = Some(lease);
            self.lease_index(LeaseIndexOp::Insert { interactive_id: id });
        }
    }

    // ---------------- open（`interactive_open` 的 READY／ATTACHED 分支） ----------------

    pub(super) fn busy_reply(&self) -> PyDict {
        let mut busy = pydict! { "ok" => false, "error_code" => "SESSION_INTERACTIVE_BUSY" };
        busy.insert(
            "interactive_session_id",
            self.lease
                .as_ref()
                .map(|l| PyValue::from(l.interactive_id.clone()))
                .unwrap_or(PyValue::Null),
        );
        busy
    }

    fn open_lease_full(&mut self, owner: &str, timeout_s: f64, recovery_mode: bool, suspended_human: bool, now: Mono) -> String {
        let id = self.open_lease(owner, timeout_s, recovery_mode, now);
        if let Some(l) = self.lease.as_mut() {
            l.suspended_human = suspended_human;
        }
        id
    }

    /// 把目前 human lease 移入 stash 並 suspend human（#53／救援）。
    fn stash_human_and_suspend(&mut self) -> Option<u64> {
        let mut mirror_lifetime = None;
        if let Some(existing) = self.lease.take() {
            mirror_lifetime = existing.mirror_client_lifetime;
            self.lease_index(LeaseIndexOp::Remove {
                interactive_id: existing.interactive_id.clone(),
            });
            self.stashed_human = Some(existing);
        }
        let before = self.human.ownership.interactive_owner.clone();
        self.human.ownership.suspend();
        self.after_owner_change(before);
        mirror_lifetime
    }

    /// issue 503：目前沒有任何 lease、但有沒有 lease 的直接輸入者（`interactive_owner` 指到的在線 console）時，比照 soft preempt
    /// 暫停他的輸入（期間打的字進暫存），回傳他的 (client_id, lifetime)；沒有這種人回 None、什麼都不動。`requester` 是 human 時不暫停。
    fn suspend_direct_typist(&mut self, requester: &str) -> Option<(String, u64)> {
        if self.lease.is_some() || self.stashed_human.is_some() || requester.starts_with("human:") {
            return None;
        }
        let client_id = self
            .human
            .ownership
            .interactive_owner
            .as_deref()?
            .strip_prefix("human:")?
            .to_string();
        if self.is_console_hidden(&client_id) {
            return None;
        }
        let lifetime = self.human.consoles.get(&client_id)?.client_lifetime;
        self.revoke_replay();
        let before = self.human.ownership.interactive_owner.clone();
        self.human.ownership.suspend();
        self.after_owner_change(before);
        Some((client_id, lifetime))
    }

    /// 開 agent lease（沒有任何既有 lease）：有沒有 lease 的直接輸入者時先暫停他，lease 記下他是誰。回 (lease id, 是否暫停了人)。
    fn open_lease_over_direct_typist(&mut self, owner: &str, timeout_s: f64, recovery_mode: bool, now: Mono) -> (String, bool) {
        let direct = self.suspend_direct_typist(owner);
        let id = self.open_lease(owner, timeout_s, recovery_mode, now);
        let suspended = direct.is_some();
        if let Some(lease) = self.lease.as_mut() {
            lease.suspended_direct = direct;
        }
        (id, suspended)
    }

    fn mark_preempted_tcp_mirror(&mut self, lifetime: Option<u64>) {
        if let (Some(lease), Some(lifetime)) = (self.lease.as_mut(), lifetime) {
            lease.preempted_tcp_mirror_lifetime = Some(lifetime);
        }
    }

    // ---------------- issue 325（BC-38）：開機週期的 boot_interrupt lease ----------------

    /// 作用中的 lease 是 agent 的救援 lease（`recovery_mode`：ATTACHED 救援、或開機週期內以 allow_attached 開的
    /// boot_interrupt lease）。BC-38 R5／R10：banner、倒數行與 bootloader 自己的輸出不撤銷它；R3／R7：其間 daemon 不起
    /// READY 再確認、自動重探與 reboot 恢復的 TX。
    pub(super) fn rescue_lease_active(&self) -> bool {
        self.lease
            .as_ref()
            .is_some_and(|lease| !lease.is_human() && lease.recovery_mode)
    }

    /// 作用中的 lease 是開機週期內開的 boot_interrupt lease（BC-38 R1、R3）。其間 daemon 不起 READY 再確認、自動重探與
    /// reboot 恢復的 TX（R3、R7；審查第 3 項）。ATTACHED 救援 lease（R10）不在此列，自動重探照既有規則（issue 361 守門）。
    pub(super) fn boot_interrupt_lease_active(&self) -> bool {
        self.lease
            .as_ref()
            .is_some_and(|lease| !lease.is_human() && lease.recovery_mode && lease.boot_interrupt)
    }

    /// BC-38 R7：boot_interrupt lease 作用中，或已結束但還沒重新評估（[`Self::resume_after_boot_lease`]）。其間 READY 再確認
    /// 的期限暫停：非強制的 `QuietState::expire` 一律不執行（tick、submit／execute 的 gate、file 傳輸的 gate），也不因已判
    /// 失敗而在 lease 期間收斂（V053-f8730cc-3）。
    pub(super) fn boot_lease_holds(&self) -> bool {
        self.boot_lease_resume || self.boot_interrupt_lease_active()
    }

    /// BC-38 R1：READY 但仍在開機週期——quiet armed、`ready_reconfirm_pending` 或非同步 reboot 的開機證據等待中。
    fn ready_boot_cycle(&self, now: Mono) -> bool {
        self.state == SessionState::Ready
            && (self.quiet.quiet_active(now)
                || self.quiet.pending
                || self.quiet.boot_evidence_wait_active(now))
    }

    /// BC-38 R6（V053-f8730cc-1）：已確認 READY 且不在開機週期內——沒有 quiet、READY 再確認待決或開機證據等待，再確認也
    /// 沒有以失敗結束（`READY_UNCONFIRMED` 不算已確認）。這時還開著的救援 lease（例如 ATTACHED 開的、之後自動重探或手動
    /// attach 確認為 READY）已不屬於任何開機週期，之後的重開機照 DF-20 使它失效。
    pub(super) fn confirmed_ready_outside_boot_cycle(&self, now: Mono) -> bool {
        self.state == SessionState::Ready && !self.ready_boot_cycle(now) && !self.quiet.failed
    }

    /// BC-38 R3：RECOVERING 且在 reboot 恢復的被動等待段（沒有 login run、沒有停止待決）。
    pub(super) fn reboot_passive_wait(&self) -> bool {
        self.state == SessionState::Recovering
            && self.recovering
            && self.reboot_recovery.is_some()
            && self.login_run.is_none()
            && self.stop.is_none()
            && self.pending_open_stop.is_none()
            && !self.shutdown_requested
            && self.generations.conn_epoch.is_some()
    }

    /// BC-38 R1／R3：開機週期內帶 allow_attached 的 open 走救援判定——回 `recovery_mode:true`、`boot_interrupt:true`，期限
    /// 上限 [`MAX_RECOVERY_LEASE_S`]。只給 agent（呼叫端已排除 human owner，R9）。不看 RX 尾行：開機證據等待中（還沒有 banner）也授予，倒數窗內不必等 banner 才開。
    ///
    /// - READY 再確認的 login run 在途（R1）→ `SESSION_INTERACTIVE_BUSY`（同 ATTACHED 的 readiness run 規則，不讓 lease 的
    ///   按鍵與 probe 交錯）；RECOVERING 有 login run 時由呼叫端回 `SESSION_RECOVERING`（R4）。
    /// - tick 還原的回放 hold（#56）與前景 op 照 READY 分支回 busy。
    /// - R8：既有 human lease 且 human 活躍（未卡住）→ `SESSION_INTERACTIVE_BUSY`（READY 分支的 human 優先規則）；否則
    ///   stash human lease 並 suspend（與 soft preempt 同一套還原，回應同樣帶 `soft_preempted:true`）。既有 agent lease → busy。
    fn boot_interrupt_open(
        &mut self,
        owner: &str,
        timeout_s: f64,
        now: Mono,
    ) -> Result<PyDict, PyDict> {
        if self.tick_close_hold.is_some() {
            return Err(self.busy_reply());
        }
        if self.fg_slot_busy() {
            return Err(self.selector_error("SESSION_BUSY"));
        }
        if self.login_run.is_some() {
            return Err(self.busy_reply());
        }
        self.refresh_lease_p6(now);
        if self.tick_close_hold.is_some() {
            return Err(self.busy_reply());
        }
        if self.fg_slot_busy() {
            return Err(self.selector_error("SESSION_BUSY"));
        }
        let clamped = timeout_s.min(MAX_RECOVERY_LEASE_S);
        let mut soft_preempted = false;
        let id = match self.lease.as_ref() {
            None => {
                self.revoke_replay();
                let (id, suspended) = self.open_lease_over_direct_typist(owner, clamped, true, now);
                soft_preempted = suspended;
                id
            }
            Some(existing) if existing.is_human() => {
                let human_active = self
                    .lease_context_now(now)
                    .get("human_active")
                    .and_then(PyValue::as_bool)
                    .unwrap_or(false);
                let stuck = self.human_line_stuck(now).is_some();
                if human_active && !stuck {
                    return Err(self.busy_reply());
                }
                self.revoke_replay();
                let stashed_tcp_lifetime = self.stash_human_and_suspend();
                let id = self.open_lease_full(owner, clamped, true, true, now);
                self.mark_preempted_tcp_mirror(stashed_tcp_lifetime);
                soft_preempted = true;
                id
            }
            Some(_) => return Err(self.busy_reply()),
        };
        if let Some(lease) = self.lease.as_mut() {
            lease.boot_interrupt = true;
        }
        self.boot_lease_resume = true;
        let mut result = pydict! {
            "ok" => true,
            "interactive_id" => id,
            "session" => self.session_value(now),
            "recovery_mode" => true,
        };
        if soft_preempted {
            // R8：與 READY 分支的 soft preempt 同一回應欄位（human 輸入進 deferred，close 後還原並回放）。
            result.insert("soft_preempted", PyValue::Bool(true));
        }
        result.insert("boot_interrupt", PyValue::Bool(true));
        Ok(result)
    }

    /// BC-38 R7：開機週期內開的 boot_interrupt lease 結束（close、到期、撤銷）之後的重新評估。每個事件分派結束時（含
    /// tick）呼叫，lease 結束的同一個事件內就評估（V053-f8730cc-5），不留到下一個 tick。
    ///
    /// - lease 的 op（interactive_send、open 帶命令）、登入 run 或 READY recover 仍在途時先不評估：旗標保留，其間 READY
    ///   再確認的期限照樣暫停、reboot 恢復與自動重探照樣不起跑；等它們結束的那個事件再評估（V053-f8730cc-2）。交接凍結
    ///   期間同樣延後（tick 也不跑）。
    ///
    /// - 仍在開機週期（READY 且再確認待決或已以失敗結束，或 RECOVERING 的 reboot 恢復），尾行是 bootloader 尾行 → 依 U1／U5 立即收斂為
    ///   ATTACHED＋`BOOTLOADER_STUCK` 並鎖定，零 TX（不先送空 Enter：U-Boot 會重複上一個命令）。
    /// - 否則恢復確認：READY 由 `reprobe_tick` 照原條件再確認，READY 再確認的期限自此重新起算（lease 期間暫停，見
    ///   [`Self::boot_lease_holds`]、`QuietState::restart_reconfirm_deadline`）；RECOVERING 的 reboot 恢復期限同樣重新起算
    ///   （lease 期間不判逾時），並立即可再試。
    /// - 已轉為 ATTACHED（例如 lease 期間再確認以期限結束而鎖定）時不動：R11 維持鎖定、零 TX。停止中或 shutdown 不動（L8）。
    pub(super) fn resume_after_boot_lease(&mut self, now: Mono) {
        if !self.boot_lease_resume || self.boot_interrupt_lease_active() {
            return;
        }
        if self.login_run.is_some()
            || self.foreground.is_some()
            || self.ready_recover_in_flight()
            || self.handoff_frozen()
        {
            return;
        }
        self.evaluate_boot_lease_end(now);
    }

    /// READY 的 `session recover` 使 boot_interrupt lease 失效而 `interactive_send` 仍在途：[`Self::resume_after_boot_lease`]
    /// 會延後，但尾行已是 bootloader 尾行時不等它——救援鍵不得送進 bootloader，鎖定後也不再有任何自動 TX
    /// （V053-5ed3fed-2）。在途的是前景命令或檔案傳輸時照舊等它結束。
    pub(super) fn converge_boot_lease_end_before_rescue(&mut self, now: Mono) {
        let lease_op_in_flight = self.foreground.as_ref().is_some_and(|grant| {
            matches!(
                self.pending_ops.get(&grant.op_id),
                Some(PendingOp::InteractiveSend { .. } | PendingOp::InteractiveOpen { .. })
            )
        });
        if self.boot_lease_resume
            && lease_op_in_flight
            && self.login_run.is_none()
            && !self.ready_recover_in_flight()
            && !self.handoff_frozen()
            && self.bootloader_evidence().is_some()
        {
            self.evaluate_boot_lease_end(now);
        }
    }

    /// R7 的評估本身（見 [`Self::resume_after_boot_lease`]）；呼叫端已確認可以評估。
    fn evaluate_boot_lease_end(&mut self, now: Mono) {
        self.boot_lease_resume = false;
        if self.shutdown_requested
            || self.stop.is_some()
            || self.pending_open_stop.is_some()
            || self.generations.conn_epoch.is_none()
        {
            return;
        }
        let ready_cycle =
            self.state == SessionState::Ready && (self.quiet.pending || self.quiet.failed);
        let recovering = self.state == SessionState::Recovering && self.reboot_recovery.is_some();
        if !(ready_cycle || recovering) {
            return;
        }
        // passthrough 的 bootloader prompt 就是正常 prompt（BC-37 U8）：不收斂，但期限照樣重新起算。
        if !self.is_passthrough() && self.bootloader_evidence().is_some() {
            self.converge_bootloader_stuck(now);
            return;
        }
        self.quiet.restart_reconfirm_deadline(now);
        if let Some(rr) = self.reboot_recovery.as_mut() {
            rr.deadline = rr.deadline.max(now.saturating_add(rr.timeout_ns));
            rr.cap = rr.cap.max(
                now.saturating_add(BOOT_QUIET_WINDOW_NS)
                    .saturating_add(rr.timeout_ns),
            );
            rr.next_attempt = rr.next_attempt.min(now);
        }
    }

    pub(super) fn interactive_open_branches(
        &mut self,
        owner: &str,
        timeout_s: f64,
        allow_attached: bool,
        now: Mono,
    ) -> Result<PyDict, PyDict> {
        // issue 325（BC-38 R1、R3）：開機週期內帶 allow_attached → boot_interrupt 救援 lease；沒有開機週期狀態的 READY
        // （R2）、不帶 allow_attached 與 human owner（R9）照舊：lease 期間的保護只給 agent 的救援 lease。
        if allow_attached
            && !owner.starts_with("human:")
            && (self.ready_boot_cycle(now) || self.state == SessionState::Recovering)
        {
            return self.boot_interrupt_open(owner, timeout_s, now);
        }
        if self.state == SessionState::Ready {
            // #56：tick 到期還原的 hold 期間回 SESSION_INTERACTIVE_BUSY（Python 此時前景 token 未持有）。
            if self.tick_close_hold.is_some() {
                return Err(self.busy_reply());
            }
            if self.fg_slot_busy() {
                return Err(self.selector_error("SESSION_BUSY"));
            }
            self.refresh_lease_p6(now);
            // Python `post.needs_resume → retry`：refresh 若惰性結束過期 lease 並建立回放 hold（或 tick 還原），
            // 本次不再 soft preempt（否則 revoke 會撤銷剛建立的回放），依 D-22(2) 回 busy；結算後下一次 open 再評估。
            if self.tick_close_hold.is_some() {
                return Err(self.busy_reply());
            }
            if self.fg_slot_busy() {
                return Err(self.selector_error("SESSION_BUSY"));
            }
            let mut result;
            match self.lease.as_ref() {
                Some(existing) => {
                    let human_active = self
                        .lease_context_now(now)
                        .get("human_active")
                        .and_then(PyValue::as_bool)
                        .unwrap_or(false);
                    // issue 364 S5（編排者更正第 7 點）：human 行卡住（S1）時不以 human 活躍視窗阻擋 soft preempt，
                    // 讓 agent 以 lease 協助排除；其餘條件（既有 lease 為 human、請求者不是 `human:`）不變。
                    let stuck = self.human_line_stuck(now).is_some();
                    if existing.is_human() && (!human_active || stuck) && !owner.starts_with("human:") {
                        // #53 soft preempt：非破壞性降級，human 輸入進 deferred，close 後還原並回放。
                        self.revoke_replay();
                        let stashed_tcp_lifetime = self.stash_human_and_suspend();
                        let id = self.open_lease_full(owner, timeout_s, false, true, now);
                        self.mark_preempted_tcp_mirror(stashed_tcp_lifetime);
                        result = pydict! {
                            "ok" => true,
                            "interactive_id" => id,
                            "session" => self.session_value(now),
                            "recovery_mode" => false,
                        };
                        result.insert("soft_preempted", PyValue::Bool(true));
                    } else {
                        return Err(self.busy_reply());
                    }
                }
                None => {
                    let (id, suspended) = self.open_lease_over_direct_typist(owner, timeout_s, false, now);
                    result = pydict! {
                        "ok" => true,
                        "interactive_id" => id,
                        "session" => self.session_value(now),
                        "recovery_mode" => false,
                    };
                    if suspended {
                        result.insert("soft_preempted", PyValue::Bool(true));
                    }
                }
            }
            return Ok(result);
        }
        if !allow_attached {
            return Err(self.selector_error("SESSION_NOT_READY"));
        }
        if self.state != SessionState::Attached {
            return Err(self.selector_error("SESSION_NOT_READY"));
        }
        // Python `bridge.snapshot()` 的 running／serial_alive：正式路徑取 manager 注入的現行 epoch IoWorker 快照
        // （`SelfTestProbes::bridge_snapshot`，與 self-test 共用；接線稽核 R3-8）；探針有設但查無該 epoch 的 worker
        // 視為未運行。兩者皆未注入（單元 harness）時視為健康。
        let health = match self.worker_health.as_ref() {
            Some(probe) => Some(probe()),
            None => match (self.self_test_probes.bridge_snapshot.as_ref(), self.generations.conn_epoch) {
                (Some(snapshot), Some(epoch)) => Some(snapshot(epoch).unwrap_or(WorkerSnapshot {
                    serial_alive: false,
                    running: false,
                })),
                _ => None,
            },
        };
        let worker_ok = health.is_none_or(|h| h.running && h.serial_alive);
        if !worker_ok || self.vtty_alive() == Some(false) {
            return Err(self.selector_error("SESSION_NOT_READY"));
        }
        let tail = self.deps.rx.tail(BOOTLOADER_RX_TAIL_CHARS);
        let class = classify_attached_rescue_with(&tail, &self.patterns);
        if class == RescueClass::NotBootloader {
            let mut out = self.selector_error("SESSION_NOT_READY");
            out.insert("error_detail", PyValue::from("NOT_BOOTLOADER"));
            return Err(out);
        }
        if self.tick_close_hold.is_some() {
            return Err(self.busy_reply());
        }
        self.refresh_lease_p6(now);
        // tick 到期還原的 hold 期間回 SESSION_INTERACTIVE_BUSY（#56）；其餘依 D-22(4) 撤銷回放後照常開 lease
        // （Python ATTACHED 分支無 SESSION_BUSY 出口，審查 7acf7f6 Medium）。
        if self.tick_close_hold.is_some() {
            return Err(self.busy_reply());
        }
        let clamped = timeout_s.min(MAX_RECOVERY_LEASE_S);
        // D-22(4)：ATTACHED 救援分支不判前景（Python parity），確定開 lease 時才撤銷回放授權。
        let revoke = !owner.starts_with("human:");
        let id = match self.lease.as_ref() {
            None => {
                if revoke {
                    self.revoke_replay();
                }
                self.open_lease_over_direct_typist(owner, clamped, true, now).0
            }
            Some(existing) if existing.is_human() => {
                if revoke {
                    self.revoke_replay();
                }
                let stashed_tcp_lifetime = self.stash_human_and_suspend();
                let id = self.open_lease_full(owner, clamped, true, true, now);
                self.mark_preempted_tcp_mirror(stashed_tcp_lifetime);
                id
            }
            Some(_) => return Err(self.busy_reply()),
        };
        let mut result = pydict! {
            "ok" => true,
            "interactive_id" => id,
            "session" => self.session_value(now),
            "recovery_mode" => true,
        };
        match class {
            RescueClass::BootInterrupt => result.insert("boot_interrupt", PyValue::Bool(true)),
            RescueClass::LoginRequired => result.insert("login_required", PyValue::Bool(true)),
            _ => {}
        }
        Ok(result)
    }

    /// issue 419（BC-35，裁決 v053 表 B1～B10）：`command.submit mode=interactive` 出列時的 lease 判斷。
    ///
    /// - agent：與 `session.interactive_open` 共用 [`Self::interactive_open_branches`]（B1 開 lease、B3／B4 回
    ///   `SESSION_INTERACTIVE_BUSY`、B5 soft preempt、B10 tick 還原中回 busy）；成功時 lease 已開好。
    /// - 可信 human：B9 遇 agent lease 回 busy（與 `line` 一致）、B10 tick 還原中回 busy；其餘（B1、B7、B8）照舊由
    ///   呼叫端在關閉 admission 之後換開新 lease，raw owner 的處理不變。
    ///
    /// 停放在回放 hold 之後再出列的命令跳過了 execute-time 判斷，這裡先以最新狀態 refresh；refresh 惰性結束過期
    /// lease 而建立回放 hold 時，比照既有做法重新停放（不以 `SESSION_BUSY` 結算佇列中的命令）。
    pub(super) fn interactive_command_lease(
        &mut self,
        req: &SubmitReq,
        timeout_s: f64,
        now: Mono,
    ) -> InteractiveCommandLease {
        self.refresh_lease_p6(now);
        if self.fg_slot_busy() {
            return InteractiveCommandLease::Park;
        }
        if req.is_trusted_human() {
            if self.tick_close_hold.is_some() || self.lease.as_ref().is_some_and(|l| !l.is_human()) {
                return InteractiveCommandLease::Refused(self.busy_reply());
            }
            return InteractiveCommandLease::HumanOpen;
        }
        match self.interactive_open_branches(&req.source, timeout_s, false, now) {
            Ok(_) => match self.lease.as_ref() {
                Some(lease) => InteractiveCommandLease::Opened(lease.interactive_id.clone()),
                None => InteractiveCommandLease::Refused(self.busy_reply()),
            },
            Err(refused) => InteractiveCommandLease::Refused(refused),
        }
    }

    // ---------------- retained human、human reboot ----------------

    /// `_restore_retained_human_console_locked`：新 epoch 進 READY 或 ATTACHED 時重開 human lease（`session_manager.py:2728`）。
    pub(super) fn restore_retained_human(&mut self, now: Mono) {
        if self.retained_human.is_none()
            || self.generations.conn_epoch.is_none()
            || self.stop.is_some()
            || !matches!(self.state, SessionState::Ready | SessionState::Attached)
            || self.tick_close_hold.is_some()
        {
            return;
        }
        let Some((owner, timeout_s, retained_tcp_lifetime)) = self.retained_human.take() else {
            return;
        };
        if retained_tcp_lifetime.is_some() {
            // Recover 後依 live TCP ownership 同步建鏡；不以 retained 快照在 guard 關閉時重授。
            if let (Some(lifetime), Some(client_id)) =
                (retained_tcp_lifetime, owner.strip_prefix("human:"))
            {
                if self.tcp_mirror_guard_allows_new()
                    && self.human.live_tcp_raw_owner().is_some_and(|(live_owner, live_lifetime)| {
                        live_owner == owner && live_lifetime == lifetime
                    })
                {
                    self.clear_tcp_mirror_revocation_for_client_lifetime(client_id, lifetime);
                }
            }
            self.sync_tcp_console_lease(now);
            return;
        }
        let Some(cid) = owner.strip_prefix("human:").filter(|c| !c.is_empty()) else {
            return;
        };
        if !self.human.consoles.contains_key(cid) {
            return;
        }
        let mirror_lifetime = None;
        self.refresh_lease_p6(now);
        if self.lease.is_none() {
            self.open_lease_with_tcp_mirror(&owner, timeout_s, false, now, mirror_lifetime);
        }
    }

    /// 目前前景命令是否為可信 human（OD-74、rulings s2 D5）：line editor 的 `HumanConsole` OR 請求的 `trusted_human`
    /// 快照（與 `SubmitReq::is_trusted_human()` 同式）；永不由 `source` 字首或 `source_class` 推定。
    pub(super) fn fg_origin_is_human(&self) -> bool {
        matches!(self.fg_origin, Some(SubmitOrigin::HumanConsole { .. })) || self.fg_trusted_human
    }

    /// human 來源 open-or-refresh lease（`_refresh_interactive_locked`＋`_open_interactive_locked`）；
    /// `#56` tick 還原結算前回 `Err(SESSION_INTERACTIVE_BUSY)`。
    fn human_promote_lease(&mut self, timeout_s: f64, now: Mono) -> Result<String, PyDict> {
        if self.tick_close_hold.is_some() {
            return Err(pydict! { "ok" => false, "error_code" => "SESSION_INTERACTIVE_BUSY" });
        }
        self.refresh_lease_p6(now);
        // Python `owner=source`：console 為 `human:<client_id>`；可信 RPC 為保存的正規化 source（bare human → `human:cli`）。
        let source = match (&self.fg_origin, &self.fg_source) {
            (Some(SubmitOrigin::HumanConsole { client_id }), _) => format!("human:{client_id}"),
            (_, Some(source)) if self.fg_trusted_human => source.clone(),
            _ => "human:".to_string(),
        };
        if self.lease.is_none() {
            self.open_lease(&source, timeout_s, false, now);
        }
        if let Some(lease) = self.lease.as_mut().filter(|lease| lease.owner == source) {
            lease.for_running_program = true;
        }
        Ok(self.lease.as_ref().map(|l| l.interactive_id.clone()).unwrap_or_default())
    }

    /// human 來源命令逾時（`_recover_after_failure` human 分支，DF-02）：不送救援鍵、不改 state。
    pub(super) fn human_timeout_promote(&mut self, cmd_timeout_s: f64, now: Mono) -> PyDict {
        let timeout = cmd_timeout_s.max(self.profile.template.hard_timeout_s);
        let lease_id = match self.human_promote_lease(timeout, now) {
            Ok(id) => id,
            Err(busy) => return busy,
        };
        pydict! {
            "ok" => true,
            "execution_mode" => "interactive",
            "interactive_session_id" => lease_id,
            "status" => "interactive",
            "stdout" => "",
            "partial" => true,
            "recovery_action" => "PROMOTE_HUMAN_INTERACTIVE",
        }
    }

    /// human 來源 reboot 的 `PROMOTE_HUMAN_INTERACTIVE`（`_execute_command_inner` human 分支）。
    pub(super) fn human_reboot_promote(&mut self, now: Mono) -> PyDict {
        let timeout = self
            .profile
            .template
            .hard_timeout_s
            .max(ATTACHED_CONSOLE_LEASE_TIMEOUT_S);
        let lease_id = match self.human_promote_lease(timeout, now) {
            Ok(id) => id,
            Err(busy) => return busy,
        };
        // C2（BC-47）：READY 時的佇列沖刷與解除註冊由 `set_state` 處理。
        self.set_state(SessionState::Attached, now);
        self.set_last_error(Some("REBOOTING".to_string()), None);
        self.recovering = false;
        self.pending_auto_login = false;
        pydict! {
            "ok" => true,
            "execution_mode" => "interactive",
            "interactive_session_id" => lease_id,
            "status" => "interactive",
            "stdout" => "",
            "partial" => true,
            "recovery_action" => "PROMOTE_HUMAN_INTERACTIVE",
        }
    }

    // ---------------- console_detach／console_list ----------------

    /// `session.vtty_path = bridge.vtty_path`（primary 的 slave path；D-20 快取更新點）。
    pub(super) fn recompute_vtty_cache(&mut self) {
        self.human.vtty_cache = self
            .human
            .primary_client_id
            .as_ref()
            .and_then(|p| self.human.consoles.get(p))
            .map(|c| c.vtty.clone());
    }

    /// `detach_console`（`session_manager.py:6775-6797`）。
    pub(super) fn console_detach_request(&mut self, client_id: &str, now: Mono) -> PyDict {
        if self.generations.conn_epoch.is_none() {
            return self.selector_error("SESSION_NOT_READY");
        }
        let tcp_lifetime = self
            .human
            .consoles
            .get(client_id)
            .filter(|console| console.kind == crate::human_console::ConsoleTransportKind::TcpTelnet)
            .map(|console| console.client_lifetime);
        if let Some(lifetime) = tcp_lifetime {
            self.mark_tcp_mirror_revoked_for_client(client_id, lifetime);
        }
        let human_owner = format!("human:{client_id}");
        self.refresh_lease_p6(now);
        let ok = self.detach_console_p6(client_id);
        if !self.is_console_removal_pending(client_id)
            && self.lease.as_ref().is_some_and(|l| l.owner == human_owner)
        {
            // human lease 的 suspended_human 恆為 false → 一般 close（post 為 no-op）。
            self.close_lease_p6(false);
        }
        self.recompute_vtty_cache();
        if !ok {
            return pydict! { "ok" => false, "error_code" => "CONSOLE_NOT_FOUND", "client_id" => client_id };
        }
        pydict! { "ok" => true, "client_id" => client_id, "session" => self.session_value(now) }
    }

    /// `list_consoles`：先 `_prune_stale_consoles_locked`（非 primary、已過 grace、無 peer）再依 (label, client_id) 排序。
    pub(super) fn console_list_request(&mut self, now: Mono) -> PyDict {
        if self.generations.conn_epoch.is_none() {
            return self.selector_error("SESSION_NOT_READY");
        }
        let grace = secs_to_ns(sw_proto::constants::STALE_CONSOLE_GRACE_S);
        let stale: Vec<String> = self
            .human
            .consoles
            .values()
            .filter(|c| Some(&c.client_id) != self.human.primary_client_id.as_ref())
            .filter(|c| !self.is_console_removal_pending(&c.client_id))
            .filter(|c| now.saturating_sub(c.attached_at) >= grace)
            .filter(|c| !self.human_peer_present(&c.client_id))
            .map(|c| c.client_id.clone())
            .collect();
        for cid in stale {
            // issue 355（O2、O3）、issue 416：與斷線同一套處理；lane 仍有佇列項目時先結算再移除（回應照樣不列）。
            let lifetime = self
                .human
                .consoles
                .get(&cid)
                .map(|console| console.client_lifetime)
                .unwrap_or_default();
            let mut fx = Vec::new();
            let deferred =
                self.begin_offline_removal(&cid, lifetime, super::PendingConsoleRemoval::Cleanup, &mut fx);
            self.fx_buf.extend(fx);
            if deferred {
                continue;
            }
            let before = self.human.ownership.interactive_owner.clone();
            self.human.ownership.on_prune(&cid);
            self.after_owner_change(before);
            let removed = self.human.lane.remove_client(&cid);
            self.settle_removed_replays(&removed);
            self.human.remove_console(&cid);
            self.prune_tcp_mirror_revocations();
            self.fx_buf.push(Effect::ConsoleClose { client_id: cid });
        }
        let owner = self.human.ownership.interactive_owner.clone();
        let mut rows: Vec<&crate::human_console::ConsoleRecord> = self
            .human
            .consoles
            .values()
            .filter(|c| !self.is_console_hidden(&c.client_id))
            .collect();
        sw_proto::sort::stable_sort_by(&mut rows, |a, b| (a.label.as_str(), a.client_id.as_str()).cmp(&(b.label.as_str(), b.client_id.as_str())));
        let list: Vec<PyValue> = rows
            .into_iter()
            .map(|c| {
                PyValue::Dict(pydict! {
                    "client_id" => c.client_id.clone(),
                    "label" => c.label.clone(),
                    "vtty" => c.vtty.clone(),
                    "interactive_owner" => owner.as_deref() == Some(format!("human:{}", c.client_id).as_str()),
                })
            })
            .collect();
        pydict! { "ok" => true, "consoles" => PyValue::List(list), "session" => self.session_value(now) }
    }
}
