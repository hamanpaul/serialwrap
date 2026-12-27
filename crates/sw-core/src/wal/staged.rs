//! 0.5.3 C9：低速接收合併期間尚未寫出的 RX 列。
//!
//! 保留中的 RX 在到達當下就排進 WAL 的先後：同一時間只有一列開放，同一個擁有者（一次 UART 連線）接著到的內容續寫在
//! 這一列；其他任何寫入（別的 COM、TX、META）、`reset`、延後輪替與關閉，都先寫出開放列再做自己的事。檔案內的先後因此與
//! 逐段寫入相同，也不必叫醒擁有者。寫出時照一般板端 RX 走 [`WalWriter::append`] 的檢查規則。
//!
//! 只用 `WalWriter::inner` 一把鎖，不取呼叫端的鎖。

use super::{EncodedPayload, WalAppendReq, WalInner, WalWriter};

/// 一列已寫出、等擁有者結清的 RX。
pub(crate) struct StagedRow {
    owner: u64,
    pub(crate) len: usize,
    pub(crate) seq: u64,
    /// 寫入失敗的原因；由擁有者記入自己的缺口紀錄。
    pub(crate) error: Option<String>,
}

#[derive(Default)]
pub(super) struct StagedRx {
    last_owner: u64,
    owner: u64,
    com: String,
    /// 開放列的內容；空的表示沒有開放列。
    bytes: Vec<u8>,
    written: Vec<StagedRow>,
}

impl WalWriter {
    /// 取得一個擁有者編號（每次 UART 連線一個）。
    pub(crate) fn rx_owner(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.staged.last_owner += 1;
        inner.staged.last_owner
    }

    /// 剛到達、暫不寫出的一段 RX。別的擁有者有較早到達的開放列時先寫出。
    pub(crate) fn stage_rx(&self, owner: u64, com: &str, payload: &[u8]) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.staged.owner != owner {
            self.write_staged_locked(&mut inner);
            inner.staged.owner = owner;
            inner.staged.com.clear();
            inner.staged.com.push_str(com);
        }
        inner.staged.bytes.extend_from_slice(payload);
    }

    /// 寫出 `owner` 的開放列，並取走它自上次結清以來的每一列（可能已由別的寫入者代為寫出）。
    pub(crate) fn settle_rx(&self, owner: u64) -> Vec<StagedRow> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.staged.owner == owner {
            self.write_staged_locked(&mut inner);
        }
        let (mine, others) = std::mem::take(&mut inner.staged.written)
            .into_iter()
            .partition(|row| row.owner == owner);
        inner.staged.written = others;
        mine
    }

    pub(super) fn write_staged_locked(&self, inner: &mut WalInner) {
        if inner.staged.bytes.is_empty() {
            return;
        }
        let com = std::mem::take(&mut inner.staged.com);
        let mut bytes = std::mem::take(&mut inner.staged.bytes);
        let request = WalAppendReq::device_rx(&com, &bytes);
        let appended = self.append_locked(inner, request, EncodedPayload::new(&bytes));
        let error = appended.loss_flag.then(|| {
            inner.last_write_error.clone().unwrap_or_else(|| "RX WAL append failed".to_string())
        });
        let row = StagedRow { owner: inner.staged.owner, len: bytes.len(), seq: appended.seq, error };
        inner.staged.written.push(row);
        // 沿用兩個緩衝，連續合併時不重新配置。
        bytes.clear();
        inner.staged.com = com;
        inner.staged.bytes = bytes;
    }
}
