//! background capture 與大量命令輸出的落地檔（0.5.3 D2，記憶體計畫 P5）。
//!
//! 儲存機制（落地檔目錄、寫入執行緒、capture 段索引、命令輸出）在 [`sw_pal::spool`]，這裡重新匯出供 sw-core 與
//! daemon 使用；什麼內容進 capture、遮蔽、上限與淘汰規則仍由 sw-core（`capture.rs`、`arbiter.rs`）決定。

pub use sw_pal::spool::*;

// 佇列中等待寫出的命令輸出上限必須是命令紀錄保留筆數的兩倍（見 `sw_pal::spool::MAX_QUEUED_OUTPUTS`）。
const _: () = assert!(sw_pal::spool::MAX_QUEUED_OUTPUTS == 2 * crate::resources::CMD_HISTORY_MAX);
