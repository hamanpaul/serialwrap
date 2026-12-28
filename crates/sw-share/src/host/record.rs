//! 工作目錄、分享記錄與 RX 紀錄處置。
//!
//! 處置順序固定，每一步都先落盤才進行下一步：
//! 匯出 → 記下位置與摘要 → 重新確認匯出檔 → 刪除 WAL 以外的內容 → 記下「開始刪除來源」→ 刪除 WAL → 移除記錄。
//! 任何一步失敗或被中止，都還有完整的來源，或一份在工作目錄之外、內容核對過的匯出檔；下次從該步續做。
use super::{options::LogChoice, Failure, CLEANUP_PENDING};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
};
use sw_pal::{
    share_device::canonical_com,
    share_host::{owner_dir, Ending, ProcessMark},
};

pub const HOW: &str = "執行 serialwrap share stop --keep-log <檔案> 保留，或 serialwrap share stop --discard-log 丟棄";
const WAL: &str = "raw.wal.ndjson";

/// 測試用：設定後，在第 n 個步驟之後立即結束行程，模擬中途被終止；正式建置沒有這段程式。
#[cfg(feature = "test-fakes")]
pub static DIE_AFTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 標出「到此已完成一步」。新增會改變磁碟狀態的動作時，後面都要加上。
pub(super) fn step() {
    #[cfg(feature = "test-fakes")]
    if DIE_AFTER.load(std::sync::atomic::Ordering::SeqCst) > 0
        && DIE_AFTER.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1
    {
        std::process::exit(86);
    }
}

/// 沒有秘密的本次分享記錄；supervisor 結束後仍能續做紀錄處置。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Journal {
    pub generation: String,
    /// 還在等使用者選擇時是空字串；這時沒有啟動過任何子程序，也沒有 RX。
    pub com: String,
    /// 匯出過的位置；是否真的保留住，每次都以 `sha256` 重新確認。
    pub exported: Option<PathBuf>,
    /// 匯出內容的摘要，也用來判斷剩下的來源是否仍完整。
    pub sha256: Option<String>,
    /// 來源已開始刪除；之後來源不一定完整。
    pub clearing: bool,
}
pub struct Home(PathBuf);

/// 本次分享啟動過的子程序；supervisor 被終止後，補清以此確認它們都已結束。
#[derive(Clone)]
pub struct Children(PathBuf);
impl Children {
    /// 啟動後立即記下。失敗時呼叫端必須結束該行程，不留下無法證明身分的子程序。
    pub fn add(&self, role: &str, child: &std::process::Child) -> io::Result<()> {
        let mark = ProcessMark::of(child)?;
        let row = json!({"role":role,"pid":mark.pid,"created":mark.created,"image":mark.image});
        let mut file = fs::OpenOptions::new().append(true).create(true).open(&self.0)?;
        file.write_all(format!("{row}\n").as_bytes())?;
        step();
        Ok(())
    }
    /// 確認每一個都已結束；仍在執行的只有證明是同一個行程才終止。全部讀懂之後才開始動手。
    fn settle(&self) -> Result<(), Failure> {
        let unreadable = || pending(format!("無法辨識子程序記錄 {}，沒有終止任何行程，也沒有刪除任何檔案", self.0.display()));
        let text = match fs::read_to_string(&self.0) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(unreadable()),
        };
        let mut children = Vec::new();
        // 沒有換行結尾的最後一列是寫到一半就被終止；那個子程序與 supervisor 同生共死，不需要另外處理。
        for line in text.split_inclusive('\n').filter_map(|l| l.strip_suffix('\n')) {
            let row: Value = serde_json::from_str(line).map_err(|_| unreadable())?;
            let pid = row["pid"].as_u64().and_then(|p| u32::try_from(p).ok()).filter(|p| *p > 0);
            let (Some(role), Some(pid), Some(created), Some(image)) = (row["role"].as_str(), pid, row["created"].as_u64(), row["image"].as_str())
            else { return Err(unreadable()) };
            children.push((role.to_string(), ProcessMark { pid, created, image: image.into() }));
        }
        // 先看完全部：有任何一個無法確認就不刪除檔案，但已確認的仍要結束，COM 才會釋放。
        let unproven: Vec<String> = children.iter().filter(|(_, mark)| mark.end(std::time::Duration::from_secs(10)) == Ending::Unproven)
            .map(|(role, mark)| format!("{role}（pid {}，{}）", mark.pid, mark.image)).collect();
        if unproven.is_empty() {
            return Ok(());
        }
        Err(pending(format!("無法確認 {} 是否為這場分享留下的行程，沒有終止它，也沒有刪除任何檔案；請先自行確認並結束它，再執行一次 serialwrap share stop", unproven.join("、"))))
    }
}

fn pending(message: impl Into<String>) -> Failure {
    Failure::new(CLEANUP_PENDING, message)
}
fn sync_dir(dir: &Path) -> io::Result<()> {
    sw_pal::native_client().fs.sync_dir(dir).map_err(|e| io::Error::other(e.py_message))
}
impl Home {
    pub fn open(base: &Path) -> Result<Self, Failure> {
        owner_dir(base).map_err(|_| pending(format!("分享工作目錄無法建立，或不是只屬於目前使用者：{}", base.display())))?;
        Ok(Self(base.into()))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
    fn file(&self) -> PathBuf {
        self.0.join("journal.json")
    }
    fn draft(&self) -> PathBuf {
        self.0.join("journal.new")
    }
    /// 本次世代專用目錄；停止時整個移除。
    pub fn work(&self, journal: &Journal) -> PathBuf {
        self.0.join(&journal.generation)
    }
    pub fn children(&self, journal: &Journal) -> Children {
        Children(self.work(journal).join("processes.ndjson"))
    }
    /// 匯出位置是否在分享工作目錄內；那裡的檔案會隨清理刪除，或被 [`Self::save`] 改寫。
    /// 比對實際目錄與檔案系統識別，因此連結、`..`、短檔名與網路路徑別名都不能繞過；無法解析時回錯誤，呼叫端不得匯出。
    pub fn holds(&self, path: &Path) -> io::Result<bool> {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?.canonicalize()?;
        if parent.starts_with(self.0.canonicalize()?) {
            return Ok(true);
        }
        let own = sw_pal::share_host::identity(&self.0)?;
        for dir in parent.ancestors() {
            // 上層目錄可能沒有讀取權限；那些目錄不會是本使用者的工作目錄。
            if sw_pal::share_host::identity(dir).is_ok_and(|id| id == own) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// 讀到的內容一律重新驗證：世代名稱會成為刪除路徑的一部分。
    pub fn journal(&self) -> Result<Option<Journal>, Failure> {
        let bad = || pending(format!("分享記錄無法辨識，未刪除任何檔案；請檢查 {}", self.file().display()));
        let text = match fs::read_to_string(self.file()) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(bad()),
        };
        let value: Value = serde_json::from_str(&text).map_err(|_| bad())?;
        let hex = |key: &str, len: usize| value[key].as_str().map(str::to_string)
            .filter(|g| g.len() == len && g.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        let generation = hex("generation", 32).ok_or_else(bad)?;
        // 選定之前不會有 WAL；兩者同時出現的記錄不可信，不得據以刪除。
        let unchosen = |c: &str| c.is_empty() && matches!(fs::symlink_metadata(self.0.join(&generation).join("daemon").join("wal")), Err(e) if e.kind() == io::ErrorKind::NotFound);
        let com = value["com"].as_str().map(str::to_string).filter(|c| canonical_com(c).as_deref() == Some(c.as_str()) || unchosen(c)).ok_or_else(bad)?;
        let exported = match &value["exported"] {
            Value::Null => None,
            Value::String(path) if Path::new(path).is_absolute() => Some(PathBuf::from(path)),
            _ => return Err(bad()),
        };
        Ok(Some(Journal { generation, com, exported, sha256: hex("sha256", 64), clearing: value["clearing"] == true }))
    }
    pub fn save(&self, journal: &Journal) -> Result<(), Failure> {
        let value = json!({"generation":journal.generation,"com":journal.com,"sha256":journal.sha256,"clearing":journal.clearing,
            "exported":journal.exported.as_ref().map(|p| p.to_string_lossy())});
        let write = || -> io::Result<()> {
            let mut file = fs::File::create(self.draft())?;
            file.write_all(value.to_string().as_bytes())?;
            file.sync_all()?;
            drop(file);
            step();
            fs::rename(self.draft(), self.file())?;
            sync_dir(&self.0)?;
            step();
            Ok(())
        };
        write().map_err(|_| pending("無法寫入分享記錄"))
    }
    /// 建立本次專用目錄；回傳 daemon 私有根。
    pub fn create(&self, journal: &Journal) -> Result<PathBuf, Failure> {
        let work = self.work(journal);
        // 世代為新產生的亂數，已存在就不是本次建立的目錄。
        if fs::symlink_metadata(&work).is_ok() {
            return Err(pending("本次分享的工作目錄已存在，未使用"));
        }
        let root = work.join("daemon");
        owner_dir(&work).and_then(|()| owner_dir(&root)).map_err(|_| pending("無法建立本次分享的私有目錄"))?;
        step();
        Ok(root)
    }
    /// 使用者要保留的那一份現在是否真的在：工作目錄之外、讀得回來，而且內容與匯出時相同。
    fn kept(&self, journal: &Journal) -> Result<(), &'static str> {
        let (Some(path), Some(sha256)) = (&journal.exported, &journal.sha256) else { return Err("沒有內容摘要") };
        // 解析檔案本身，不只看所在目錄：它可能是指回工作目錄的連結。
        let real = path.canonicalize().map_err(|_| "檔案不在或無法讀取")?;
        if self.holds(&real).unwrap_or(true) {
            return Err("位置在會被清理的工作目錄內");
        }
        match digest_of(&real) {
            Ok(now) if now == *sha256 => Ok(()),
            Ok(_) => Err("內容與匯出時不同"),
            Err(_) => Err("檔案不在或無法讀取"),
        }
    }
    /// 依選擇處置本次 RX 紀錄並移除工作目錄；失敗時保留來源與記錄，可再執行一次。
    pub fn finish(&self, choice: &LogChoice) -> Result<Value, Failure> {
        let Some(mut journal) = self.journal()? else {
            // 第一次寫入記錄就被終止時只留下草稿；當時還沒有建立任何其他資源。
            return match fs::remove_file(self.draft()) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(pending(format!("{} 無法刪除", self.draft().display()))),
                _ => Ok(json!({"ok":true})),
            };
        };
        // 沒選定 COM 的分享沒有紀錄可以保留；不要匯出一份空的。
        let choice = if journal.com.is_empty() { &LogChoice::Ask } else { choice };
        // 子程序確定結束之後，紀錄才不會再變動，也才能刪除它們用過的檔案。
        self.children(&journal).settle()?;
        let work = self.work(&journal);
        let wal = work.join("daemon").join("wal");
        let mut skipped = 0;
        // 記錄過匯出位置不代表那一份還在；確認不了就回到「尚未處置」，並說明原因。
        let doubt = match &journal.exported {
            Some(path) => self.kept(&journal).err().map(|why| format!("先前匯出的 {} 無法確認（{why}）；", path.display())),
            None => Some(String::new()),
        };
        if let Some(doubt) = doubt {
            let inside = journal.exported.as_ref().is_some_and(|p| p.exists() && self.holds(p).unwrap_or(true));
            match choice {
                LogChoice::Discard => journal.exported = None,
                // 來源已開始刪除而沒有匯出過，表示先前就指定了丟棄；做完它。
                LogChoice::Ask if journal.clearing && journal.exported.is_none() => {}
                LogChoice::Ask => {
                    // 沒有任何 RX 就沒有要選擇的內容；讀不出來則視為有。
                    let any = copy_rx(&wal, &journal.com, &mut io::sink(), true).map_or(true, |(bytes, skipped)| bytes + skipped > 0);
                    if any || inside {
                        return Err(pending(format!("{doubt}本次 RX 紀錄尚未處置；{HOW}")));
                    }
                    journal.exported = None;
                }
                LogChoice::Keep(path) => skipped = self.keep(&mut journal, &wal, path, &doubt)?,
            }
        }
        self.remove(&mut journal, &work, &wal).map_err(|f| pending(match &journal.exported {
            Some(path) => format!("RX 紀錄已匯出到 {}，但{}；請再執行一次 serialwrap share stop", path.display(), f.message),
            None => format!("{}；請再執行一次 serialwrap share stop --discard-log", f.message),
        }))?;
        let mut done = json!({"ok":true});
        if !journal.com.is_empty() {
            done["com"] = json!(journal.com);
        }
        if let Some(path) = &journal.exported {
            done["log"] = json!(path.to_string_lossy());
            done["skipped_records"] = json!(skipped);
        }
        Ok(done)
    }
    /// 匯出並確認；成功返回時，工作目錄之外已有一份落盤、讀回核對過的紀錄。
    fn keep(&self, journal: &mut Journal, wal: &Path, path: &Path, doubt: &str) -> Result<u64, Failure> {
        let failed = |e: io::Error| pending(format!("{doubt}無法匯出 RX 紀錄到 {}（{}），來源仍保留；目的檔不可已存在，請換一個檔名再執行一次", path.display(), e.kind()));
        if self.holds(path).map_err(failed)? {
            return Err(pending(format!("{doubt}RX 紀錄不能放在分享的工作目錄 {} 內，那裡會隨清理移除；來源仍保留，請以 --keep-log 換一個位置再執行一次", self.0.display())));
        }
        if journal.exported.is_some() || journal.clearing {
            // 開始刪除之前的來源一定完整；之後只有內容仍與先前匯出時相同才算，不得把剩下的部分當成完整紀錄。
            let untouched = !journal.clearing && !wal_files(wal).map_err(failed)?.is_empty();
            let whole = untouched || copy_rx_digest(wal, &journal.com, &mut io::sink()).is_ok_and(|(now, _)| Some(now) == journal.sha256);
            if !whole {
                return Err(pending(format!("{doubt}剩下的來源已不完整，沒有匯出；確定不需要時執行 serialwrap share stop --discard-log")));
            }
        }
        let (sha256, skipped) = export(wal, &journal.com, path).map_err(failed)?;
        step();
        (journal.exported, journal.sha256) = (Some(path.into()), Some(sha256));
        self.save(journal)?;
        self.kept(journal).map_err(|why| pending(format!("匯出到 {} 之後無法確認（{why}），來源仍保留；請換一個位置再執行一次", path.display())))?;
        Ok(skipped)
    }
    /// 先確認整棵樹沒有任何連結才刪除，刪除範圍只限本次世代目錄；來源最後才刪。
    fn remove(&self, journal: &mut Journal, work: &Path, wal: &Path) -> Result<(), Failure> {
        let kept = |path: &Path, e: io::Error| pending(format!("{} 無法刪除（{}），可能仍被其他程式使用", path.display(), e.kind()));
        match fs::symlink_metadata(work) {
            Ok(_) => {
                sw_pal::share_root::validate(work)
                    .map_err(|_| pending(format!("{} 含有連結或無法讀取的內容，沒有刪除", work.display())))?;
                clear(work, Some(wal)).map_err(|(path, e)| kept(&path, e))?;
                if wal.is_dir() && !journal.clearing {
                    journal.clearing = true;
                    self.save(journal)?;
                }
                clear(work, None).map_err(|(path, e)| kept(&path, e))?;
                fs::remove_dir(work).map_err(|e| kept(work, e))?;
                step();
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(kept(work, e)),
        }
        // 記錄本身最後才移除；在那之前中止都能續做。
        for file in [self.draft(), self.file()] {
            match fs::remove_file(&file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(kept(&file, e)),
                _ => step(),
            }
        }
        Ok(())
    }
}
/// 逐項刪除目錄內容；`keep` 與它的上層目錄留著。呼叫前已確認樹中沒有連結。
fn clear(dir: &Path, keep: Option<&Path>) -> Result<(), (PathBuf, io::Error)> {
    let at = |e: io::Error| (dir.to_path_buf(), e);
    for entry in fs::read_dir(dir).map_err(at)? {
        let entry = entry.map_err(at)?;
        let path = entry.path();
        if keep == Some(&path) {
            continue;
        }
        let removed = if entry.file_type().map_err(at)?.is_dir() {
            clear(&path, keep)?;
            if keep.is_some_and(|k| k.starts_with(&path)) {
                continue;
            }
            fs::remove_dir(&path)
        } else {
            fs::remove_file(&path)
        };
        removed.map_err(|e| (path, e))?;
        step();
    }
    Ok(())
}

/// 輪替檔依時間與流水號排序，最後才是目前檔。
fn wal_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut rotated = Vec::new();
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    for entry in entries {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name.strip_prefix(WAL).and_then(|r| r.strip_prefix('.')) {
            let (stamp, serial) = rest.split_once('.').unwrap_or((rest, "0"));
            rotated.push((stamp.to_string(), serial.parse::<u32>().unwrap_or(u32::MAX), dir.join(&name)));
        }
    }
    rotated.sort();
    let mut files: Vec<PathBuf> = rotated.into_iter().map(|(_, _, path)| path).collect();
    if dir.join(WAL).exists() {
        files.push(dir.join(WAL));
    }
    Ok(files)
}
/// 只取所選 COM 的 RX；回傳寫出的位元組數與無法解讀的列數。`probe` 只確認有沒有內容。
fn copy_rx(dir: &Path, com: &str, out: &mut dyn Write, probe: bool) -> io::Result<(u64, u64)> {
    let (mut bytes, mut skipped) = (0, 0);
    for path in wal_files(dir)? {
        let mut input = BufReader::new(fs::File::open(path)?);
        let mut line = Vec::new();
        while input.read_until(b'\n', &mut line)? != 0 {
            let row: Option<Value> = serde_json::from_slice(&line).ok();
            match row {
                Some(row) if row["dir"] != "RX" || row["com"] != com => {}
                Some(row) => match row["payload_b64"].as_str().and_then(|p| STANDARD.decode(p).ok()) {
                    Some(payload) => {
                        out.write_all(&payload)?;
                        bytes += payload.len() as u64;
                    }
                    None => skipped += 1,
                },
                None if line.iter().all(u8::is_ascii_whitespace) => {}
                None => skipped += 1,
            }
            if probe && bytes + skipped > 0 {
                return Ok((bytes, skipped));
            }
            line.clear();
        }
    }
    Ok((bytes, skipped))
}
/// 寫出的同時計算摘要。
struct Hashed<'a>(&'a mut dyn Write, Sha256);
impl Write for Hashed<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
/// 寫出所選 COM 的 RX；回傳（內容摘要、無法解讀的列數）。
fn copy_rx_digest(dir: &Path, com: &str, out: &mut dyn Write) -> io::Result<(String, u64)> {
    let mut out = Hashed(out, Sha256::new());
    let (_, skipped) = copy_rx(dir, com, &mut out, false)?;
    out.flush()?;
    Ok((hex(out.1), skipped))
}
fn digest_of(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(hex(hash))
}
fn export(dir: &Path, com: &str, path: &Path) -> io::Result<(String, u64)> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let file = match fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // 上次可能在寫完之後、記下位置之前中止；內容完全相同就是同一份，其他既有檔案一律不動。
            let source = copy_rx_digest(dir, com, &mut io::sink())?;
            if digest_of(path).ok().as_ref() != Some(&source.0) {
                return Err(e);
            }
            fs::OpenOptions::new().write(true).open(path)?.sync_all()?;
            sync_dir(parent)?;
            return Ok(source);
        }
        file => file?,
    };
    step();
    let mut out = io::BufWriter::new(file);
    let result = copy_rx_digest(dir, com, &mut out).and_then(|done| {
        step();
        out.get_ref().sync_all()?;
        sync_dir(parent)?;
        Ok(done)
    });
    if result.is_err() {
        // 目的檔剛由本次建立；不留下看似完整的半份紀錄。
        drop(out);
        let _ = fs::remove_file(path);
    }
    result
}
