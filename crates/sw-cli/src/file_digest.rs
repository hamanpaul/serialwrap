//! C8 Y2：每次 CLI 命令獨立的雜湊快取，不跨命令、不快取讀取失敗。
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use sw_pal::traits::{DigestStamp, FsRead, PalResult};
use sw_proto::pycompat::sha256_hex;

pub(crate) struct Content { pub(crate) bytes: Vec<u8>, pub(crate) digest: String, pub(crate) size: u64 }
#[derive(Default)]
struct Digests {
    files: Vec<(PathBuf, DigestStamp, Rc<Content>)>,
    components: Vec<(Vec<u8>, Vec<Rc<Content>>, String)>,
}
thread_local! { static DIGESTS: Cell<Option<Box<Digests>>> = const { Cell::new(None) }; }

pub(crate) struct CommandDigests(Option<Box<Digests>>);
impl CommandDigests {
    pub(crate) fn enter() -> Self {
        Self(DIGESTS.with(|cache| cache.replace(Some(Box::default()))))
    }
}
impl Drop for CommandDigests {
    fn drop(&mut self) { DIGESTS.with(|cache| cache.replace(self.0.take())); }
}

// 快取操作不含 I/O；只在此短暫取出所有權，避免重複的動態借用檢查與大結構搬移。
fn with_digests<T>(f: impl FnOnce(Option<&mut Digests>) -> T) -> T {
    DIGESTS.with(|cache| {
        let mut digests = cache.take();
        let result = f(digests.as_deref_mut());
        cache.set(digests);
        result
    })
}

fn cached(path: &Path, before: &Option<DigestStamp>) -> Option<Rc<Content>> {
    if let Some(stamp) = before {
        if let Some(content) = with_digests(|cache| cache
            .and_then(|cache| cache.files.iter().find(|(old_path, old, _)| old_path == path && old == stamp))
            .map(|(_, _, content)| Rc::clone(content))) { return Some(content); }
    }
    None
}

fn remember(path: &Path, before: Option<DigestStamp>, bytes: Vec<u8>, keep_bytes: bool) -> Rc<Content> {
    let content = Rc::new(Content { digest: sha256_hex(&bytes), size: bytes.len() as u64,
        bytes: if keep_bytes { bytes } else { Vec::new() } });
    // 呼叫端已確認查詢鍵與同一 handle 的穩定身分一致；不重複開路徑查詢。
    if let Some(stamp) = before {
        with_digests(|cache| { if let Some(cache) = cache {
            if let Some((_, old_stamp, old_content)) = cache.files.iter_mut().find(|(old_path, _, _)| old_path == path) {
                *old_stamp = stamp;
                *old_content = Rc::clone(&content);
            } else {
                cache.files.push((path.to_path_buf(), stamp, Rc::clone(&content)));
            }
        }});
    }
    content
}

fn read_content(fs: &dyn FsRead, path: &Path, keep_bytes: bool) -> PalResult<Rc<Content>> {
    let before = fs.digest_stamp(path);
    if let Some(content) = cached(path, &before) {
        if !keep_bytes || content.bytes.len() as u64 == content.size { return Ok(content); }
    }
    let mut handle_stamp = None;
    let bytes = fs.read_stamped(path, &mut handle_stamp)?;
    Ok(remember(path, before.filter(|stamp| handle_stamp.as_ref() == Some(stamp)), bytes, keep_bytes))
}

pub(crate) fn content(fs: &dyn FsRead, path: &Path) -> PalResult<Rc<Content>> {
    read_content(fs, path, true)
}

pub(crate) fn summary(fs: &dyn FsRead, path: &Path) -> PalResult<Rc<Content>> {
    read_content(fs, path, false)
}

pub(crate) fn file(fs: &dyn FsRead, path: &Path) -> PalResult<String> {
    Ok(summary(fs, path)?.digest.clone())
}

pub(crate) fn native(path: &Path) -> std::io::Result<String> {
    let fs = sw_pal::fs_ops::native_reader();
    let before = fs.digest_stamp(path);
    if let Some(content) = cached(path, &before) { return Ok(content.digest.clone()); }
    // 原生配對路徑保留 std::io::Error 的既有文字，不經 PAL errno 轉換。
    let mut handle_stamp = None;
    let bytes = sw_pal::fs_ops::native_read_stamped(path, &mut handle_stamp)?;
    Ok(remember(path, before.filter(|stamp| handle_stamp.as_ref() == Some(stamp)), bytes, false).digest.clone())
}

/// com0com 的既有「路徑、NUL、原始內容」算法；清單與每個檔案身分都相同才重用。
pub(crate) fn component(fs: &dyn FsRead, prefix: &str, files: &[(String, PathBuf)]) -> PalResult<String> {
    // 每個內容先驗證完整檔案鍵；清單用長度分隔，避免每個路徑各配置 String。
    let mut names = Vec::new();
    names.extend_from_slice(&(prefix.len() as u64).to_le_bytes());
    names.extend_from_slice(prefix.as_bytes());
    let mut contents = Vec::with_capacity(files.len());
    for (relative, path) in files {
        names.extend_from_slice(&(relative.len() as u64).to_le_bytes());
        names.extend_from_slice(relative.as_bytes());
        contents.push(content(fs, path)?);
    }
    if let Some(digest) = with_digests(|cache| cache
        .and_then(|cache| cache.components.iter().find(|(old_names, old, _)| old_names == &names
            && old.len() == contents.len() && old.iter().zip(&contents).all(|(x, y)| Rc::ptr_eq(x, y))))
        .map(|(_, _, digest)| digest.clone())) { return Ok(digest); }
    let mut material = Vec::new();
    for ((relative, _), content) in files.iter().zip(&contents) {
        material.extend_from_slice(prefix.as_bytes());
        material.extend_from_slice(relative.as_bytes());
        material.push(0);
        material.extend_from_slice(&content.bytes);
    }
    let digest = sha256_hex(&material);
    with_digests(|cache| { if let Some(cache) = cache {
        cache.components.push((names, contents, digest.clone()));
    }});
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use sw_pal::traits::{PalError, PalErrorKind};

    struct CountFs {
        stamp: Mutex<Option<DigestStamp>>,
        reads: Mutex<(usize, usize)>,
        change_during_read: bool,
        swap_during_read: bool,
        fail: bool,
    }
    impl CountFs {
        fn new() -> Self {
            Self { stamp: Mutex::new(Some(DigestStamp { device: 1, inode: 2, size: 4, mtime_ns: 3, ctime_ns: 4 })),
                reads: Mutex::new((0, 0)), change_during_read: false, swap_during_read: false, fail: false }
        }
    }
    impl FsRead for CountFs {
        fn digest_stamp(&self, _: &Path) -> Option<DigestStamp> { self.stamp.lock().unwrap().clone() }
        fn read_stamped(&self, path: &Path, stamp: &mut Option<DigestStamp>) -> PalResult<Vec<u8>> {
            let before = self.digest_stamp(path);
            let bytes = self.read(path)?;
            *stamp = before.filter(|stamp| self.digest_stamp(path).as_ref() == Some(stamp) && bytes != b"swap");
            Ok(bytes)
        }
        fn read(&self, _: &Path) -> PalResult<Vec<u8>> {
            let mut counts = self.reads.lock().unwrap();
            counts.0 += 1;
            if self.fail { return Err(PalError::plain(PalErrorKind::Io, "注入讀取失敗")); }
            counts.1 += 4;
            if self.change_during_read { self.stamp.lock().unwrap().as_mut().unwrap().ctime_ns += 1; }
            Ok(if self.swap_during_read && counts.0 == 1 { b"swap" } else { b"test" }.to_vec())
        }
        fn exists(&self, _: &Path) -> bool { true }
        fn is_dir(&self, _: &Path) -> bool { false }
        fn is_file(&self, _: &Path) -> bool { true }
        fn list_dir(&self, _: &Path) -> PalResult<Vec<String>> { Ok(Vec::new()) }
    }

    #[test]
    fn y2_path_swap_back_does_not_poison_later_digest() {
        let mut fs = CountFs::new();
        fs.swap_during_read = true;
        let _scope = CommandDigests::enter();
        let path = Path::new("parent/config.yaml");
        assert_eq!(file(&fs, path).unwrap(), sha256_hex(b"swap"));
        assert_eq!(file(&fs, path).unwrap(), sha256_hex(b"test"),
            "Y2：讀取時 A→B→A，B 的內容不可掛在 A 的身分上");
        assert_eq!(fs.reads.lock().unwrap().0, 2);
    }

    #[test]
    fn y2_digest_only_entries_retain_no_payload() {
        let fs = CountFs::new();
        let _scope = CommandDigests::enter();
        for name in ["bundle/a", "bundle/b", "staging/a", "staging/b"] {
            file(&fs, Path::new(name)).unwrap();
        }
        let retained = with_digests(|cache| cache.unwrap().files.iter()
            .map(|(_, _, content)| content.bytes.len()).sum::<usize>());
        assert_eq!(retained, 0, "Y2：純摘要驗證不保留整包原文");
        assert_eq!(*fs.reads.lock().unwrap(), (4, 16));
    }

    #[test]
    fn y2_all_six_key_fields_invalidate_and_commands_do_not_share() {
        let fs = CountFs::new();
        let path = Path::new("source");
        {
            let _scope = CommandDigests::enter();
            for _ in 0..6 { file(&fs, path).unwrap(); }
            assert_eq!(*fs.reads.lock().unwrap(), (1, 4), "Y2：六次驗證只讀四個位元組一次");
            file(&fs, Path::new("installed")).unwrap();
            assert_eq!(*fs.reads.lock().unwrap(), (2, 8), "Y2：即使 metadata 相同，新位置必須重讀");
            for index in 0..5 {
                {
                    let mut stamp = fs.stamp.lock().unwrap();
                    let stamp = stamp.as_mut().unwrap();
                    match index { 0 => stamp.device += 1, 1 => stamp.inode += 1, 2 => stamp.size += 1,
                        3 => stamp.mtime_ns += 1, _ => stamp.ctime_ns += 1 }
                }
                file(&fs, path).unwrap();
                file(&fs, path).unwrap();
                assert_eq!(fs.reads.lock().unwrap().0, index + 3);
            }
        }
        let _scope = CommandDigests::enter();
        file(&fs, path).unwrap();
        assert_eq!(*fs.reads.lock().unwrap(), (8, 32), "Y2：下一次命令必須重新讀");
    }

    #[test]
    fn y2_read_mutation_missing_identity_and_failures_never_cache() {
        let _scope = CommandDigests::enter();
        for mode in 0..3 {
            let mut fs = CountFs::new();
            match mode { 0 => fs.change_during_read = true, 1 => *fs.stamp.lock().unwrap() = None, _ => fs.fail = true }
            for _ in 0..2 { assert_eq!(file(&fs, Path::new("race")).is_err(), fs.fail); }
            assert_eq!(fs.reads.lock().unwrap().0, 2, "Y2：讀取中換檔、身分不全及錯誤皆不快取");
        }
    }
    #[test]
    fn y2_y5_component_reuses_bytes_and_invalidates_each_input() {
        let fs = CountFs::new();
        let _scope = CommandDigests::enter();
        let path = PathBuf::from("optional/com0com/helper.exe");
        let files = vec![("helper.exe".to_string(), path.clone())];
        content(&fs, &path).unwrap();
        file(&fs, &path).unwrap();
        let expected = sha256_hex(b"optional/com0com/helper.exe\0test");
        for _ in 0..3 { assert_eq!(component(&fs, "optional/com0com/", &files).unwrap(), expected); }
        assert_eq!(*fs.reads.lock().unwrap(), (1, 4));
        fs.stamp.lock().unwrap().as_mut().unwrap().ctime_ns += 1;
        assert_eq!(component(&fs, "optional/com0com/", &files).unwrap(), expected);
        assert_eq!(*fs.reads.lock().unwrap(), (2, 8));
        assert_ne!(component(&fs, "other/", &files).unwrap(), expected);
        let renamed = vec![("renamed.exe".to_string(), path)];
        assert_ne!(component(&fs, "optional/com0com/", &renamed).unwrap(), expected);
        let installed = vec![("helper.exe".to_string(), PathBuf::from("installed/helper.exe"))];
        component(&fs, "optional/com0com/", &installed).unwrap();
        assert_eq!(*fs.reads.lock().unwrap(), (3, 12), "Y2/Y5：複製到新位置重新讀取");
    }

}
