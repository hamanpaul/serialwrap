//! DeferredBuffer（P6 Task 4；BC-02、07 D-02／D-07／D-15／D-22）。
//!
//! 型別為 `pub` 供 L1 測試直接驗證；產品中只作為 `SessionCore` 的私有欄位存在，
//! 其他 Phase 只能經 `SessionCore::invalidate_human_input` 影響它（07 D-02）。
//!
//! 溢位語意逐字照 P1 T09 規則 1（07 D-07）：某 client 的 entry 附加後長度 > cap 就刪除該 entry（連同本次 bytes），
//! 之後同一 client 的 bytes 開新 entry 照常保留（沒有 poison 狀態）。回放只送 `input_epoch` 等於現值、
//! 且 `client_id`＋`client_lifetime` 仍存活的非空 entry（規則 4）。
//!
//! issue 355（BC-28）：console 離線時，該 client 的 entry 以 [`DeferredBuffer::orphan_client`] 切成「完整行」與「殘片」；
//! 完整行留在原位成為孤兒輸入（以 `client_id`＋NUL＋`client_lifetime` 為 key，不與同 id 的新連線衝突），回放時不需
//! client 存活；殘片由呼叫端記錄後丟棄。

use indexmap::IndexMap;

use crate::tx_writer::SecretTx;

/// 單一 client 的 deferred 位元組（以 `client_id` 為 `IndexMap` key，保持首次插入序）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredEntry {
    pub client_lifetime: u64,
    pub input_epoch: u64,
    pub bytes: Vec<u8>,
    spans: Vec<DeferredSpan>,
    /// issue 355：原 client id（孤兒 entry 的 key 不是 client id）。
    client_id: String,
    /// issue 355：已離線 client 保留下來的完整行。
    orphan: Option<OrphanMark>,
}

/// issue 355：孤兒輸入的標記（離線時刻、離線當下的連線世代、是否為 line-buffer console）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OrphanMark {
    pub at: u64,
    pub conn_epoch: Option<u64>,
    pub line_console: bool,
}

/// issue 355：[`DeferredBuffer::orphan_client`] 的切割結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OrphanSplit {
    pub client_lifetime: u64,
    pub input_epoch: u64,
    /// 保留為孤兒輸入的完整行位元組數。
    pub kept: usize,
    /// 立即丟棄的殘片位元組數。
    pub fragment: usize,
    /// 同一次連線已有保留中的整行、再加上這一批會超過上限：這一批的整行也丟棄（位元組數）。
    pub overflow: usize,
}

/// issue 355：被丟棄的一筆孤兒輸入（不含內容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrphanDrop {
    pub client_id: String,
    pub client_lifetime: u64,
    pub input_epoch: u64,
    pub bytes: usize,
}

/// 到最後一個行終止符（含）為止的長度；沒有終止符為 0。
fn complete_lines_len(bytes: &[u8]) -> usize {
    bytes.iter().rposition(|byte| matches!(byte, b'\r' | b'\n')).map_or(0, |last| last + 1)
}

fn orphan_key(client_id: &str, client_lifetime: u64) -> String {
    format!("{client_id}\u{0}{client_lifetime}")
}

/// 截到前 `kept` 位元組；分段跨過切點時保留段沿用該分段的 secret 判定。
fn truncate_entry(e: &mut DeferredEntry, kept: usize) {
    e.bytes.truncate(kept);
    e.spans.retain_mut(|span| {
        if span.start >= kept {
            return false;
        }
        span.len = span.len.min(kept - span.start);
        true
    });
}

/// 把 `tail` 接在 `e` 後面；每一段的 secret 判定不變。
fn append_entry(e: &mut DeferredEntry, tail: DeferredEntry) {
    let offset = e.bytes.len();
    for span in tail.spans {
        if let Some(last) =
            e.spans.last_mut().filter(|current| classified_spans_can_merge(&current.secret_tx, &span.secret_tx))
        {
            last.len = last.len.saturating_add(span.len);
        } else {
            e.spans.push(DeferredSpan { start: offset + span.start, ..span });
        }
    }
    e.bytes.extend_from_slice(&tail.bytes);
}

fn new_entry(client_id: &str, client_lifetime: u64, input_epoch: u64) -> DeferredEntry {
    DeferredEntry {
        client_lifetime,
        input_epoch,
        bytes: Vec::new(),
        spans: Vec::new(),
        client_id: client_id.to_string(),
        orphan: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeferredSpan {
    /// active secret 的每次 append 各自保留 actor 邊界；相同 secret snapshot 不得跨行合併。
    start: usize,
    len: usize,
    secret_tx: Option<SecretTx>,
}

/// `append` 的結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeferOutcome {
    /// 附加成功；`len` 為該 entry 附加後的長度。
    Appended { len: usize },
    /// 擷取時的 `input_epoch` 不等於現值：不進 buffer。
    StaleEpoch,
    /// 附加後超過上限：刪除整個 entry（連同本次 bytes）；`dropped` 為刪除的 bytes 數（07 D-07）。
    Overflowed { dropped: usize },
}

/// BC-02 失效點（07 D-02）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidateReason {
    BootBanner,
    QuietRearm,
    RebootCommand,
    Recovery,
    Release,
    Flash,
}

impl InvalidateReason {
    /// WARNING 模板用的 reason：`boot_banner`｜`quiet_rearm`｜`reboot_command`｜`recovery`｜`release`｜`flash`。
    pub fn as_str(self) -> &'static str {
        match self {
            InvalidateReason::BootBanner => "boot_banner",
            InvalidateReason::QuietRearm => "quiet_rearm",
            InvalidateReason::RebootCommand => "reboot_command",
            InvalidateReason::Recovery => "recovery",
            InvalidateReason::Release => "release",
            InvalidateReason::Flash => "flash",
        }
    }
}

/// 一筆待回放的 client 輸入（`source` 為 `"human:<client_id>"`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replay {
    pub client_id: String,
    pub client_lifetime: u64,
    pub source: String,
    pub bytes: Vec<u8>,
}

/// 產品回放使用的內部分段；每段保留 actor 接收當下的判定。
pub(crate) struct ClassifiedReplay {
    pub replay: Replay,
    pub secret_tx: Option<SecretTx>,
    /// issue 355：屬於已離線 client 的孤兒輸入（回放不需 client 存活）。
    pub orphan: Option<OrphanMark>,
}

/// 每 client 有上限的 deferred 輸入帳本。
#[derive(Debug)]
pub struct DeferredBuffer {
    entries: IndexMap<String, DeferredEntry>,
    cap: usize,
}

fn replay_of(e: DeferredEntry) -> Replay {
    let client_id = e.client_id;
    Replay {
        source: format!("human:{client_id}"),
        client_lifetime: e.client_lifetime,
        client_id,
        bytes: e.bytes,
    }
}

fn classified_replay_of(e: DeferredEntry) -> Vec<ClassifiedReplay> {
    let client_id = e.client_id;
    let source = format!("human:{client_id}");
    e.spans
        .into_iter()
        .map(|span| ClassifiedReplay {
            replay: Replay {
                source: source.clone(),
                client_lifetime: e.client_lifetime,
                client_id: client_id.clone(),
                bytes: e.bytes[span.start..span.start + span.len].to_vec(),
            },
            secret_tx: span.secret_tx,
            orphan: e.orphan,
        })
        .collect()
}

fn classified_spans_can_merge(
    previous: &Option<SecretTx>,
    incoming: &Option<SecretTx>,
) -> bool {
    previous == incoming
        && !incoming.as_ref().is_some_and(|secret| {
            secret
                .window_snapshot
                .is_some_and(|snapshot| snapshot.generation().is_some())
        })
}

impl DeferredBuffer {
    pub fn new(cap: usize) -> Self {
        DeferredBuffer { entries: IndexMap::new(), cap }
    }

    /// `input_epoch` 為擷取當下的值，`current_epoch` 為現值；不等即 `StaleEpoch`。
    pub fn append(
        &mut self,
        client_id: &str,
        client_lifetime: u64,
        input_epoch: u64,
        current_epoch: u64,
        bytes: &[u8],
    ) -> DeferOutcome {
        self.append_with_secret(
            client_id,
            client_lifetime,
            input_epoch,
            current_epoch,
            bytes,
            None,
        )
    }

    pub(crate) fn append_with_secret(
        &mut self,
        client_id: &str,
        client_lifetime: u64,
        input_epoch: u64,
        current_epoch: u64,
        bytes: &[u8],
        secret_tx: Option<SecretTx>,
    ) -> DeferOutcome {
        self.append_with_secret_segments(
            client_id,
            client_lifetime,
            input_epoch,
            current_epoch,
            &[(bytes, secret_tx)],
        )
    }

    /// 單一 actor 輸入以多個分類 span 附加；容量檢查仍以整筆輸入原子處理。
    pub(crate) fn append_with_secret_segments(
        &mut self,
        client_id: &str,
        client_lifetime: u64,
        input_epoch: u64,
        current_epoch: u64,
        segments: &[(&[u8], Option<SecretTx>)],
    ) -> DeferOutcome {
        if input_epoch != current_epoch {
            return DeferOutcome::StaleEpoch;
        }
        let e = self
            .entries
            .entry(client_id.to_string())
            .or_insert_with(|| new_entry(client_id, client_lifetime, input_epoch));
        if e.client_lifetime != client_lifetime || e.input_epoch != input_epoch {
            // 同 id 新生命週期或新上下文：舊內容作廢。
            *e = new_entry(client_id, client_lifetime, input_epoch);
        }
        let incoming_len = segments
            .iter()
            .fold(0usize, |len, (bytes, _)| len.saturating_add(bytes.len()));
        let merged = e.bytes.len().saturating_add(incoming_len);
        if merged > self.cap {
            self.entries.shift_remove(client_id); // P1 T09 規則 1：刪除整個 entry
            return DeferOutcome::Overflowed { dropped: merged };
        }
        if incoming_len == 0 {
            return DeferOutcome::Appended { len: e.bytes.len() };
        }

        for (bytes, secret_tx) in segments.iter().filter(|(bytes, _)| !bytes.is_empty()) {
            let start = e.bytes.len();
            if let Some(last) = e
                .spans
                .last_mut()
                .filter(|span| classified_spans_can_merge(&span.secret_tx, secret_tx))
            {
                last.len = last.len.saturating_add(bytes.len());
            } else {
                e.spans.push(DeferredSpan {
                    start,
                    len: bytes.len(),
                    secret_tx: secret_tx.clone(),
                });
            }
            e.bytes.extend_from_slice(bytes);
        }
        DeferOutcome::Appended { len: e.bytes.len() }
    }

    /// issue 355：console 離線。該 client 的 entry 在最後一個行終止符（CR 或 LF）處切開：完整行留在原位成為孤兒輸入，
    /// 終止符之後的殘片丟棄；直接輸入與行模式的 console 相同（issue 493：行模式進暫存的也是逐鍵輸入，不一定是整行）。切點落在
    /// 分段中間時，保留段沿用該分段的 secret 判定。沒有 entry 時回 `None`；完整行為 0 時整筆丟棄（`kept == 0`）。
    /// 同一次連線可以有第二批（lease 失效時還連著，之後又打字才離線）：接在前一批後面，離線時刻取較早者。
    pub(crate) fn orphan_client(&mut self, client_id: &str, mark: OrphanMark) -> Option<OrphanSplit> {
        let (index, _, mut e) = self.entries.shift_remove_full(client_id)?;
        let total = e.bytes.len();
        let kept = complete_lines_len(&e.bytes);
        let mut split = OrphanSplit {
            client_lifetime: e.client_lifetime,
            input_epoch: e.input_epoch,
            kept,
            fragment: total - kept,
            overflow: 0,
        };
        if kept > 0 {
            truncate_entry(&mut e, kept);
            e.orphan = Some(mark);
            let key = orphan_key(client_id, e.client_lifetime);
            let mut index = index;
            if let Some((at, _, mut earlier)) = self.entries.shift_remove_full(&key) {
                index = at;
                if earlier.bytes.len().saturating_add(kept) > self.cap {
                    (split.kept, split.overflow) = (0, kept);
                } else {
                    append_entry(&mut earlier, e);
                    earlier.orphan = Some(OrphanMark {
                        at: earlier.orphan.map_or(mark.at, |first| first.at.min(mark.at)),
                        ..mark
                    });
                }
                e = earlier;
            }
            let index = index.min(self.entries.len());
            self.entries.shift_insert(index, key, e);
        }
        Some(split)
    }

    /// issue 355（O2、O8）：回放放回前端後，已離線 client（同一 lifetime）的孤兒 entry 依合併後內容重新切割：
    /// 最後一個行終止符之後的殘片截去並回傳其摘要（不含內容）；沒有完整行時整筆移除。切點落在分段中間時，保留段沿用該
    /// 分段的 secret 判定。沒有殘片時回 `None`。
    pub(crate) fn resplit_orphan(&mut self, client_id: &str, client_lifetime: u64) -> Option<OrphanDrop> {
        let key = orphan_key(client_id, client_lifetime);
        let e = self.entries.get_mut(&key)?;
        e.orphan?;
        let total = e.bytes.len();
        let kept = complete_lines_len(&e.bytes);
        if kept == total {
            return None;
        }
        let drop = OrphanDrop {
            client_id: e.client_id.clone(),
            client_lifetime: e.client_lifetime,
            input_epoch: e.input_epoch,
            bytes: total - kept,
        };
        if kept == 0 {
            self.entries.shift_remove(&key);
        } else {
            truncate_entry(e, kept);
        }
        Some(drop)
    }

    /// issue 355：取出符合條件的孤兒輸入（其他 entry 順序不變），回傳丟棄紀錄所需的摘要。
    pub(crate) fn drain_orphans(&mut self, mut pred: impl FnMut(&OrphanMark) -> bool) -> Vec<OrphanDrop> {
        let keys: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| e.orphan.as_ref().is_some_and(&mut pred))
            .map(|(key, _)| key.clone())
            .collect();
        keys.into_iter()
            .filter_map(|key| self.entries.shift_remove(&key))
            .map(|e| OrphanDrop {
                client_id: e.client_id,
                client_lifetime: e.client_lifetime,
                input_epoch: e.input_epoch,
                bytes: e.bytes.len(),
            })
            .collect()
    }

    /// issue 355：最早的孤兒離線時刻（沒有孤兒輸入時為 `None`）。
    pub(crate) fn earliest_orphan_at(&self) -> Option<u64> {
        self.entries
            .values()
            .filter_map(|e| e.orphan.map(|mark| mark.at))
            .min()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn has_orphan_of(&self, client_id: &str, client_lifetime: u64) -> bool {
        self.entries.contains_key(&orphan_key(client_id, client_lifetime))
    }

    /// 清空全部 entry；回傳丟棄的 bytes 總數。
    pub fn invalidate_all(&mut self) -> usize {
        let n = self.total_bytes();
        self.entries.clear();
        n
    }

    /// detach／drop／reap／lease_dropped：刪除該 client 的 entry；回傳丟棄 bytes 數。
    pub fn remove_client(&mut self, client_id: &str) -> usize {
        self.entries.shift_remove(client_id).map_or(0, |e| e.bytes.len())
    }

    /// 依首次插入序取出全部可回放項目並清空所有 entry（只回 `input_epoch == current_epoch`、client 存活且非空者）。
    pub fn take_replay(&mut self, current_epoch: u64, is_live: &dyn Fn(&str, u64) -> bool) -> Vec<Replay> {
        let drained: Vec<(String, DeferredEntry)> = self.entries.drain(..).collect();
        drained
            .into_iter()
            .filter(|(cid, e)| !e.bytes.is_empty() && e.input_epoch == current_epoch && is_live(cid, e.client_lifetime))
            .map(|(_, e)| replay_of(e))
            .collect()
    }

    pub(crate) fn take_classified_replay(
        &mut self,
        current_epoch: u64,
        is_live: &dyn Fn(&str, u64) -> bool,
    ) -> Vec<ClassifiedReplay> {
        let drained: Vec<(String, DeferredEntry)> = self.entries.drain(..).collect();
        drained
            .into_iter()
            .filter(|(cid, e)| {
                !e.bytes.is_empty()
                    && e.input_epoch == current_epoch
                    && (e.orphan.is_some() || is_live(cid, e.client_lifetime))
            })
            .flat_map(|(_, e)| classified_replay_of(e))
            .collect()
    }

    /// 07 D-15(4)：只取出該 client 的 entry（不論可否回放都移除）；可回放時回 `Some`，其他 entry 順序不變。
    pub fn take_replay_for(
        &mut self,
        client_id: &str,
        current_epoch: u64,
        is_live: &dyn Fn(&str, u64) -> bool,
    ) -> Option<Replay> {
        let e = self.entries.shift_remove(client_id)?;
        if e.bytes.is_empty() || e.input_epoch != current_epoch || !is_live(client_id, e.client_lifetime) {
            return None;
        }
        Some(replay_of(e))
    }

    pub(crate) fn take_classified_replay_for(
        &mut self,
        client_id: &str,
        current_epoch: u64,
        is_live: &dyn Fn(&str, u64) -> bool,
    ) -> Vec<ClassifiedReplay> {
        let Some(e) = self.entries.shift_remove(client_id) else {
            return Vec::new();
        };
        if e.bytes.is_empty() || e.input_epoch != current_epoch || !is_live(client_id, e.client_lifetime) {
            return Vec::new();
        }
        classified_replay_of(e)
    }

    /// 07 D-15(3)／D-22(4)：被撤銷或 `NotSubmitted` 的回放放回前端。`items` 依原送出順序、各帶擷取時的 `input_epoch`；
    /// epoch 不等於 `current_epoch` 者丟棄；其餘依序排在所有既有 entry 之前，同 client 已有 entry 時 bytes 接在該 entry
    /// 前面並把 entry 移到該位置；合併後長度 > cap 依 D-07 刪除整個 entry。回傳丟棄的 bytes 總數。
    /// client 存活與 lifetime 由呼叫端先行判定；既有 entry 的 lifetime 或 epoch 與放回項目不同時，既有內容視為失效一併丟棄。
    pub fn restore_front(&mut self, items: Vec<(Replay, u64)>, current_epoch: u64) -> usize {
        self.restore_classified_front(
            items
                .into_iter()
                .map(|(replay, epoch)| {
                    (
                        ClassifiedReplay {
                            replay,
                            secret_tx: None,
                            orphan: None,
                        },
                        epoch,
                    )
                })
                .collect(),
            current_epoch,
        )
        .iter()
        .map(|(drop, _)| drop.bytes)
        .sum()
    }

    /// 同 [`Self::restore_front`]，保留 secret 判定與孤兒標記；回傳放不回去而丟棄的每一筆與原因，呼叫端必須記錄。
    #[must_use = "放不回去的輸入要留下紀錄"]
    pub(crate) fn restore_classified_front(
        &mut self,
        items: Vec<(ClassifiedReplay, u64)>,
        current_epoch: u64,
    ) -> Vec<(OrphanDrop, &'static str)> {
        let mut dropped: Vec<(OrphanDrop, &'static str)> = Vec::new();
        let summary = |client_id: &str, client_lifetime: u64, input_epoch: u64, bytes: usize| OrphanDrop {
            client_id: client_id.to_string(),
            client_lifetime,
            input_epoch,
            bytes,
        };
        let mut front: IndexMap<String, DeferredEntry> = IndexMap::new();
        for (classified, epoch) in items {
            let ClassifiedReplay {
                replay: r,
                secret_tx,
                orphan,
            } = classified;
            if epoch != current_epoch {
                dropped.push((summary(&r.client_id, r.client_lifetime, epoch, r.bytes.len()), "stale_epoch"));
                continue;
            }
            // issue 355：孤兒輸入放回自己的 key，不與同 id 的新連線合併。
            let key = match orphan {
                Some(_) => orphan_key(&r.client_id, r.client_lifetime),
                None => r.client_id.clone(),
            };
            let e = front
                .entry(key)
                .or_insert_with(|| new_entry(&r.client_id, r.client_lifetime, current_epoch));
            if e.client_lifetime != r.client_lifetime {
                let bytes = e.bytes.len();
                dropped.push((summary(&e.client_id, e.client_lifetime, current_epoch, bytes), "unknown_client"));
                *e = new_entry(&r.client_id, r.client_lifetime, current_epoch);
            }
            if let Some(mark) = orphan {
                e.orphan = Some(e.orphan.map_or(mark, |old| OrphanMark {
                    at: old.at.min(mark.at),
                    ..old
                }));
            }
            let start = e.bytes.len();
            if let Some(last) = e
                .spans
                .last_mut()
                .filter(|span| classified_spans_can_merge(&span.secret_tx, &secret_tx))
            {
                last.len = last.len.saturating_add(r.bytes.len());
            } else {
                e.spans.push(DeferredSpan {
                    start,
                    len: r.bytes.len(),
                    secret_tx,
                });
            }
            e.bytes.extend_from_slice(&r.bytes);
        }
        let mut rebuilt: IndexMap<String, DeferredEntry> = IndexMap::new();
        for (cid, mut e) in front {
            if let Some(old) = self.entries.shift_remove(&cid) {
                if old.client_lifetime == e.client_lifetime && old.input_epoch == current_epoch {
                    if let Some(mark) = old.orphan {
                        e.orphan = Some(e.orphan.map_or(mark, |new| OrphanMark {
                            at: new.at.min(mark.at),
                            ..new
                        }));
                    }
                    append_entry(&mut e, old);
                } else {
                    let stale = old.input_epoch != current_epoch;
                    dropped.push((
                        summary(&old.client_id, old.client_lifetime, old.input_epoch, old.bytes.len()),
                        if stale { "stale_epoch" } else { "unknown_client" },
                    ));
                }
            }
            if e.bytes.len() > self.cap {
                // 07 D-07：刪除整個 entry
                dropped.push((
                    summary(&e.client_id, e.client_lifetime, current_epoch, e.bytes.len()),
                    "deferred_overflow",
                ));
                continue;
            }
            rebuilt.insert(cid, e);
        }
        rebuilt.extend(self.entries.drain(..));
        self.entries = rebuilt;
        dropped
    }

    pub fn total_bytes(&self) -> usize {
        self.entries.values().map(|e| e.bytes.len()).sum()
    }

    pub(crate) fn bytes_for(&self, client_id: &str) -> &[u8] {
        self.entries.get(client_id).map_or(&[], |e| &e.bytes)
    }

    /// 丟掉該 client 暫存開頭的 `n` bytes；切點落在分段中間時，保留段沿用該分段的 secret 判定。
    pub(crate) fn drop_front(&mut self, client_id: &str, n: usize) {
        let Some(e) = self.entries.get_mut(client_id) else {
            return;
        };
        if n >= e.bytes.len() {
            self.entries.shift_remove(client_id);
            return;
        }
        e.bytes.drain(..n);
        e.spans.retain_mut(|span| {
            let end = (span.start + span.len).saturating_sub(n);
            span.start = span.start.saturating_sub(n);
            span.len = end - span.start;
            span.len > 0
        });
    }

    pub fn len_for(&self, client_id: &str) -> usize {
        self.entries.get(client_id).map_or(0, |e| e.bytes.len())
    }

    pub(crate) fn entry_summary_for(&self, client_id: &str) -> Option<(u64, u64, usize)> {
        self.entries
            .get(client_id)
            .map(|entry| (entry.client_lifetime, entry.input_epoch, entry.bytes.len()))
    }
}
