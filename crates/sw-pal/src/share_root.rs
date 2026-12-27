//! issue 414：讀取私有設定前拒絕跨根連結；根的建立及 owner ACL 由 supervisor 負責。
use std::io;
use std::path::Path;

pub fn validate(root: &Path) -> io::Result<()> {
    // 先檢查祖先，避免從 root 本身看不出來的 junction／symlink。
    for ancestor in root.ancestors() { reject_link(ancestor)?; }
    if !root.is_dir() { return Err(io::ErrorKind::InvalidInput.into()); }
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let meta = reject_link(&path)?;
        if meta.is_dir() {
            for child in std::fs::read_dir(path)? { pending.push(child?.path()); }
        }
    }
    Ok(())
}
fn reject_link(path: &Path) -> io::Result<std::fs::Metadata> {
    let meta = std::fs::symlink_metadata(path)?;
    let mut linked = meta.file_type().is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_READ_ATTRIBUTES};
        linked |= meta.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT != 0;
        if meta.is_file() && !linked {
            let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).open(path)?;
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: handle 在呼叫期間保持開啟，info 為有效輸出。
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            linked |= info.nNumberOfLinks != 1;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        linked |= meta.is_file() && meta.nlink() != 1;
    }
    if linked { return Err(io::ErrorKind::InvalidInput.into()); }
    Ok(meta)
}
