//! 工作目錄、分享記錄與 RX 紀錄處置。
//!
//! 處置順序固定：匯出 → 記下已匯出 → 刪除 → 移除記錄。任何一步失敗都保留來源與記錄，下次從該步續做。
use super::{options::LogChoice, Failure, CLEANUP_PENDING};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
};
use sw_pal::{share_device::canonical_com, share_host::owner_dir};

pub const HOW: &str = "執行 serialwrap share stop --keep-log <檔案> 保留，或 serialwrap share stop --discard-log 丟棄";
const WAL: &str = "raw.wal.ndjson";

/// 沒有秘密的本次分享記錄；supervisor 結束後仍能續做紀錄處置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub generation: String,
    pub com: String,
    /// 已成功匯出的位置；再次 stop 不重複匯出。
    pub exported: Option<PathBuf>,
}
pub struct Home(PathBuf);

fn pending(message: impl Into<String>) -> Failure {
    Failure::new(CLEANUP_PENDING, message)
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
    /// 本次世代專用目錄；停止時整個移除。
    pub fn work(&self, journal: &Journal) -> PathBuf {
        self.0.join(&journal.generation)
    }
    /// 匯出位置是否在分享工作目錄內；那裡的檔案會隨清理刪除，或被 [`Self::save`] 改寫。
    /// 比對實際目錄，因此連結與 `..` 不能繞過；所在目錄無法解析時回錯誤，呼叫端不得匯出。
    pub fn holds(&self, path: &Path) -> io::Result<bool> {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        Ok(parent.canonicalize()?.starts_with(self.0.canonicalize()?))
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
        let field = |key: &str| value[key].as_str().map(str::to_string);
        let generation = field("generation")
            .filter(|g| g.len() == 32 && g.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).ok_or_else(bad)?;
        let com = field("com").filter(|c| canonical_com(c).as_deref() == Some(c.as_str())).ok_or_else(bad)?;
        let exported = match &value["exported"] {
            Value::Null => None,
            Value::String(path) if Path::new(path).is_absolute() => Some(PathBuf::from(path)),
            _ => return Err(bad()),
        };
        Ok(Some(Journal { generation, com, exported }))
    }
    pub fn save(&self, journal: &Journal) -> Result<(), Failure> {
        let value = json!({"generation":journal.generation,"com":journal.com,
            "exported":journal.exported.as_ref().map(|p| p.to_string_lossy())});
        let temp = self.0.join("journal.new");
        let write = || -> io::Result<()> {
            let mut file = fs::File::create(&temp)?;
            file.write_all(value.to_string().as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, self.file())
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
        Ok(root)
    }
    /// 依選擇處置本次 RX 紀錄並移除工作目錄；失敗時保留來源與記錄，可再執行一次。
    pub fn finish(&self, choice: &LogChoice) -> Result<Value, Failure> {
        let Some(mut journal) = self.journal()? else { return Ok(json!({"ok":true})) };
        let work = self.work(&journal);
        let wal = work.join("daemon").join("wal");
        let mut skipped = 0;
        if journal.exported.is_none() {
            match choice {
                LogChoice::Discard => {}
                LogChoice::Ask => {
                    // 沒有任何 RX 就沒有要選擇的內容；讀不出來則視為有。
                    let any = copy_rx(&wal, &journal.com, &mut io::sink(), true).map_or(true, |(bytes, skipped)| bytes + skipped > 0);
                    if any {
                        return Err(pending(format!("本次 RX 紀錄尚未處置；{HOW}")));
                    }
                }
                LogChoice::Keep(path) => {
                    let failed = |e: io::Error| pending(format!("無法匯出 RX 紀錄到 {}（{}），來源仍保留；目的檔不可已存在，請換一個檔名再執行一次", path.display(), e.kind()));
                    if self.holds(path).map_err(failed)? {
                        return Err(pending(format!("RX 紀錄不能放在分享的工作目錄 {} 內，那裡會隨清理移除；來源仍保留，請換一個位置再執行一次", self.0.display())));
                    }
                    skipped = export(&wal, &journal.com, path).map_err(failed)?;
                    journal.exported = Some(path.clone());
                    self.save(&journal)?;
                }
            }
        }
        self.remove(&work).map_err(|_| pending(match &journal.exported {
            Some(path) => format!("RX 紀錄已匯出到 {}，但工作目錄尚未清除；請再執行一次 serialwrap share stop", path.display()),
            None => "工作目錄尚未清除；請再執行一次 serialwrap share stop --discard-log".into(),
        }))?;
        let mut done = json!({"ok":true,"com":journal.com});
        if let Some(path) = &journal.exported {
            done["log"] = json!(path.to_string_lossy());
            done["skipped_records"] = json!(skipped);
        }
        Ok(done)
    }
    /// 先確認整棵樹沒有任何連結才刪除，刪除範圍只限本次世代目錄。
    fn remove(&self, work: &Path) -> io::Result<()> {
        match fs::symlink_metadata(work) {
            Ok(_) => {
                sw_pal::share_root::validate(work)?;
                fs::remove_dir_all(work)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        fs::remove_file(self.file())
    }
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
fn export(dir: &Path, com: &str, path: &Path) -> io::Result<u64> {
    let file = fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut out = io::BufWriter::new(file);
    let result = copy_rx(dir, com, &mut out, false).and_then(|(_, skipped)| {
        out.flush()?;
        out.get_ref().sync_all()?;
        Ok(skipped)
    });
    if result.is_err() {
        // 目的檔剛由本次建立；不留下看似完整的半份紀錄。
        drop(out);
        let _ = fs::remove_file(path);
    }
    result
}
