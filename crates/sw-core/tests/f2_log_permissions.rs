//! F2（FR-io-02）：跨平台記錄檔權限與收緊失敗行為驗收（無 `test-fakes` 門檻，於 Linux 與 Windows CI 原生執行）。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sw_core::daemon_log::{FileSink, Level, SinkOptions, LOG_FILE_NAME};
use sw_pal::traits::{AppendFile, FsOps, FsRead, PalError, PalErrorKind, PalResult};

const FLUSH_WAIT: Duration = Duration::from_secs(30);

struct TightenFailFs {
    inner: Arc<dyn FsOps>,
}

impl FsRead for TightenFailFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        self.inner.read(p)
    }
    fn exists(&self, p: &Path) -> bool {
        self.inner.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        self.inner.is_dir(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.inner.is_file(p)
    }
    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> {
        self.inner.list_dir(p)
    }
}

impl FsOps for TightenFailFs {
    fn atomic_write(&self, p: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        self.inner.atomic_write(p, data, mode)
    }
    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.replace(from, to)
    }
    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()> {
        self.inner.set_mode(p, mode)
    }
    fn open_append(&self, p: &Path) -> PalResult<Box<dyn AppendFile>> {
        self.inner.open_append(p)
    }
    fn open_append_private(&self, _p: &Path, _mode: u32) -> PalResult<(Box<dyn AppendFile>, u64)> {
        Err(PalError::plain(
            PalErrorKind::PermissionDenied,
            "無法收緊記錄檔權限",
        ))
    }
    fn file_size(&self, p: &Path) -> PalResult<Option<u64>> {
        self.inner.file_size(p)
    }
    fn remove_file_if_exists(&self, p: &Path) -> PalResult<bool> {
        self.inner.remove_file_if_exists(p)
    }
}

/// F2(c)：權限收緊失敗時，不得寫入這個 sink（既有檔內容完全不動），並照契約在 stderr 提示一次。
#[test]
fn f2_tighten_failure_refuses_sink_without_writing_and_notices_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    std::fs::write(&path, "untouched-existing\n").unwrap();

    let notices = Arc::new(Mutex::new(Vec::<String>::new()));
    let n2 = notices.clone();
    let fs: Arc<dyn FsOps> = Arc::new(TightenFailFs {
        inner: sw_pal::native().fs,
    });
    let sink = FileSink::with_options(
        path.clone(),
        fs,
        sw_pal::native().clock,
        SinkOptions {
            notice: Some(Arc::new(move |msg: &str| {
                n2.lock().unwrap().push(msg.to_string());
            })),
            ..SinkOptions::default()
        },
    );

    sink.write_record(Level::Warning, "must-not-be-written-1");
    sink.write_record(Level::Error, "must-not-be-written-2");
    assert!(sink.flush(FLUSH_WAIT), "sink flush 逾時");

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "untouched-existing\n",
        "權限收緊失敗時不得寫入任何位元組"
    );
    let seen = notices.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "須照契約只提示一次：{seen:?}");
    assert!(
        seen[0].starts_with("serialwrapd: 無法寫入記錄檔 ")
            && seen[0].contains(&path.display().to_string())
            && seen[0].contains("無法收緊記錄檔權限"),
        "提示格式須符合契約：{seen:?}"
    );
    assert_eq!(sink.notices(), 1);
}

/// F2(a)＋(b)：經 `FileSink` 新建與續寫既有記錄檔（Linux 與 Windows CI 皆原生執行；POSIX 額外驗證 0600）。
#[test]
fn f2_file_sink_creates_and_tightens_existing_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let notices = Arc::new(Mutex::new(Vec::<String>::new()));
    let n2 = notices.clone();

    let sink = FileSink::with_options(
        path.clone(),
        sw_pal::native().fs,
        sw_pal::native().clock,
        SinkOptions {
            notice: Some(Arc::new(move |msg: &str| {
                n2.lock().unwrap().push(msg.to_string());
            })),
            ..SinkOptions::default()
        },
    );
    sink.write_record(Level::Warning, "created-via-sink");
    assert!(sink.flush(FLUSH_WAIT));
    drop(sink);

    let first = std::fs::read_to_string(&path).unwrap();
    assert!(first.contains("created-via-sink"), "{first:?}");
    assert!(notices.lock().unwrap().is_empty());

    let sink2 = FileSink::new(path.clone(), sw_pal::native().fs, sw_pal::native().clock);
    sink2.write_record(Level::Warning, "appended-via-sink2");
    assert!(sink2.flush(FLUSH_WAIT));
    drop(sink2);

    let second = std::fs::read_to_string(&path).unwrap();
    assert!(second.starts_with(&first), "既有內容須保留：{second:?}");
    assert!(second.contains("appended-via-sink2"), "{second:?}");

    #[cfg(all(test, unix))]
    {
        let out = std::process::Command::new("stat")
            .arg("-c")
            .arg("%a")
            .arg(&path)
            .output()
            .expect("執行 stat");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "600");
    }
}
