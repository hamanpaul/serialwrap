//! issue 182：不可變 profile catalog 與重讀來源；設定檔內容不暴露到 RPC。
use crate::template_patterns::TemplatePatterns;
use std::collections::HashMap;
use std::sync::Arc;
use sw_proto::config_types::LoadResult;
use sw_proto::pyjson::{PyDict, PyValue};

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileRef {
    pub path: String,
    pub mtime_ns: i128,
    pub digest: String,
    /// 這個檔宣告的 target（COM、裝置）；重讀衝突時用來指出是哪個檔，不經 RPC 暴露。
    pub targets: Vec<(String, String)>,
}
#[derive(Clone)]
pub struct ProfileCandidate {
    pub load: LoadResult,
    pub refs: Vec<ProfileRef>,
}
pub trait ProfileSource: Send + Sync {
    fn read(&self) -> Result<ProfileCandidate, ReloadError>;
}
#[derive(Debug)]
pub struct ReloadError {
    pub file: String,
    pub reason: String,
}
impl ReloadError {
    pub fn invalid(file: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            reason: reason.into(),
        }
    }
    pub fn response(&self) -> PyDict {
        sw_proto::pydict! { "ok" => false, "error_code" => sw_proto::error_codes::ErrorCode::ProfileReloadInvalid.as_str(), "file" => self.file.clone(), "reason" => self.reason.clone() }
    }
}
pub struct ProfileCatalog {
    pub generation: u64,
    pub loaded_at: String,
    pub load: LoadResult,
    pub refs: Vec<ProfileRef>,
    pub(crate) patterns: Vec<Arc<TemplatePatterns>>,
    /// 保留 target override 已編譯的樣式，建立 DETACHED actor 時只查快取，不在 ownership 鎖內編譯。
    _target_patterns: Vec<Arc<TemplatePatterns>>,
    pub(crate) yaml_declared: HashMap<String, String>,
    pub(crate) max_sessions: usize,
}
impl ProfileCatalog {
    pub(crate) fn new(candidate: ProfileCandidate, generation: u64, loaded_at: String) -> Self {
        let mut yaml_declared = HashMap::new();
        for profile in &candidate.load.profiles {
            yaml_declared
                .entry(format!("{}:{}", profile.template.profile_name, profile.com))
                .or_insert_with(|| profile.device_by_id.clone());
        }
        let patterns = candidate
            .load
            .templates
            .iter()
            .map(TemplatePatterns::for_template)
            .collect();
        let target_patterns = candidate
            .load
            .profiles
            .iter()
            .map(|p| TemplatePatterns::for_template(&p.template))
            .collect();
        let max_sessions = match &candidate.load.max_sessions {
            sw_proto::pyjson::PyInt::Small(n) => usize::try_from(*n).unwrap_or(16),
            sw_proto::pyjson::PyInt::Big(n) => n.parse().unwrap_or(16),
        };
        Self {
            load: candidate.load,
            refs: candidate.refs,
            generation,
            loaded_at,
            patterns,
            _target_patterns: target_patterns,
            yaml_declared,
            max_sessions,
        }
    }
    pub fn status(&self) -> PyDict {
        let refs = self.refs.iter().map(|r| PyValue::Dict(sw_proto::pydict! {
            "path" => r.path.clone(), "mtime_ns" => PyValue::Int(sw_proto::pyjson::PyInt::Small(r.mtime_ns)), "digest" => r.digest.clone()
        })).collect();
        sw_proto::pydict! { "profile_generation" => PyValue::Int(sw_proto::pyjson::PyInt::Small(self.generation as i128)), "profile_loaded_at" => self.loaded_at.clone(), "profile_refs" => PyValue::List(refs) }
    }
}

/// 在鎖外讀取同一組檔案兩次；解析只使用第一份不可變位元組，第二次用來拒絕讀取期間的消失或改寫。
/// `config.yaml` 不會被枚舉；傳入目錄必須是 daemon 啟動時的 profile-dir。
pub fn read_candidate(
    dir: &str,
    fs: &dyn sw_proto::config_types::ProfileFs,
    mtime: &dyn Fn(&str) -> Result<i128, ReloadError>,
) -> Result<ProfileCandidate, ReloadError> {
    read_snapshot(dir, fs, mtime, true)
}

/// 啟動保留既有 loader 的寬鬆語意；來源時間戳仍由一致的位元組快照產生。
pub fn read_initial_candidate(
    dir: &str,
    fs: &dyn sw_proto::config_types::ProfileFs,
    mtime: &dyn Fn(&str) -> Result<i128, ReloadError>,
) -> Result<ProfileCandidate, ReloadError> {
    read_snapshot(dir, fs, mtime, false)
}

fn read_snapshot(
    dir: &str,
    fs: &dyn sw_proto::config_types::ProfileFs,
    mtime: &dyn Fn(&str) -> Result<i128, ReloadError>,
    validate: bool,
) -> Result<ProfileCandidate, ReloadError> {
    use std::collections::BTreeMap;
    use sw_proto::config_types::{load_profiles, ProfileFs};
    use sw_proto::pycompat::PyOsError;
    use sw_proto::pypath::PathFlavor;
    struct Snapshot<'a> {
        source: &'a dyn ProfileFs,
        files: BTreeMap<String, Vec<u8>>,
        dir: &'a str,
    }
    impl ProfileFs for Snapshot<'_> {
        fn flavor(&self) -> PathFlavor {
            self.source.flavor()
        }
        fn is_dir(&self, p: &str) -> bool {
            p == self.dir
        }
        fn list_dir(&self, _: &str) -> Result<Vec<String>, PyOsError> {
            Ok(self.files.keys().cloned().collect())
        }
        fn read_bytes(&self, p: &str) -> Result<Vec<u8>, PyOsError> {
            let name = sw_proto::pypath::basename(self.flavor(), p);
            Ok(self
                .files
                .get(&name)
                .expect("snapshot 只枚舉已讀檔案")
                .clone())
        }
        fn expanduser(&self, p: &str) -> String {
            self.source.expanduser(p)
        }
    }
    let names = || -> Result<Vec<String>, ReloadError> {
        if !fs.is_dir(dir) {
            return Err(ReloadError::invalid(dir, "profile 目錄不存在"));
        }
        let mut n = fs
            .list_dir(dir)
            .map_err(|e| ReloadError::invalid(dir, e.to_string()))?;
        n.retain(|n| n.ends_with(".yaml") || n.ends_with(".yml"));
        sw_proto::sort::stable_sort(&mut n);
        Ok(n)
    };
    let first = names()?;
    let mut snapshot = Snapshot {
        source: fs,
        files: BTreeMap::new(),
        dir,
    };
    let mut refs = Vec::new();
    for name in &first {
        let path = sw_proto::pypath::join(fs.flavor(), dir, &[name]);
        let before = mtime(&path)?;
        let bytes = fs
            .read_bytes(&path)
            .map_err(|e| ReloadError::invalid(&path, e.to_string()))?;
        let after = mtime(&path)?;
        if before != after {
            return Err(ReloadError::invalid(path, "讀取期間 mtime 改變"));
        }
        let mut one = Snapshot {
            source: fs,
            files: BTreeMap::new(),
            dir,
        };
        one.files.insert(name.clone(), bytes.clone());
        let parsed = load_profiles(dir, &one);
        if validate {
            // 逐檔解析以保留精確錯誤來源，拒絕 loader 的寬鬆略過分支。
            let text = std::str::from_utf8(&bytes)
                .map_err(|e| ReloadError::invalid(&path, e.to_string()))?;
            let document = sw_proto::yaml11::safe_load(text)
                .map_err(|e| ReloadError::invalid(&path, e.summary()))?;
            let sw_proto::yaml11::YValue::Map(map) = document else {
                return Err(ReloadError::invalid(path, "YAML 根節點必須為 mapping"));
            };
            use sw_proto::yaml11::YValue;
            if map.get_str("defaults").is_some_and(|v| !matches!(v, YValue::Map(_) | YValue::Null)) {
                return Err(ReloadError::invalid(&path, "defaults 必須為 mapping"));
            }
            // 沿用啟動 loader 的 mapping／具名序列形式；defaults 的限制獨立驗證。
            if map.get_str("profiles").is_some_and(|v| !matches!(v, YValue::Map(_) | YValue::Seq(_) | YValue::Null)) {
                return Err(ReloadError::invalid(&path, "profiles 必須為 mapping 或具名清單"));
            }
            let expected_targets = match map.get_str("targets") {
                None | Some(sw_proto::yaml11::YValue::Null) => 0,
                Some(sw_proto::yaml11::YValue::Seq(targets)) => targets.len(),
                _ => return Err(ReloadError::invalid(path, "targets 必須為清單")),
            };
            let parsed = parsed
                .as_ref()
                .map_err(|e| ReloadError::invalid(&path, e.to_string()))?;
            if parsed.profiles.len() != expected_targets {
                return Err(ReloadError::invalid(
                    path,
                    "target 缺少有效的 template、COM 或裝置宣告",
                ));
            }
            for template in parsed
                .templates
                .iter()
                .chain(parsed.profiles.iter().map(|p| &p.template))
            {
                for pattern in [
                    &template.prompt_regex,
                    &template.login_regex,
                    &template.password_regex,
                    &template.boot_done_regex,
                ]
                .into_iter()
                .chain(template.bootloader_prompts.iter())
                {
                    sw_proto::pyre::compile(pattern, sw_proto::pyre::PyFlags(0)).map_err(|e| {
                        ReloadError::invalid(
                            &path,
                            format!("{} 的 regex 無效：{e:?}", template.profile_name),
                        )
                    })?;
                }
            }
        }
        refs.push(ProfileRef {
            path,
            mtime_ns: after,
            digest: sw_proto::digest::sha256_hex(&bytes),
            targets: parsed.map_or_else(
                |_| Vec::new(),
                |load| load.profiles.into_iter().map(|p| (p.com, p.device_by_id)).collect(),
            ),
        });
        snapshot.files.insert(name.clone(), bytes);
    }
    for (name, reference) in first.iter().zip(&refs) {
        let bytes = fs
            .read_bytes(&reference.path)
            .map_err(|e| ReloadError::invalid(&reference.path, e.to_string()))?;
        if mtime(&reference.path)? != reference.mtime_ns || snapshot.files.get(name) != Some(&bytes)
        {
            return Err(ReloadError::invalid(
                &reference.path,
                "讀取期間內容或 mtime 改變",
            ));
        }
    }
    if names()? != first {
        return Err(ReloadError::invalid(dir, "讀取期間 profile 檔案集合改變"));
    }
    let load =
        load_profiles(dir, &snapshot).map_err(|e| ReloadError::invalid(dir, e.to_string()))?;
    Ok(ProfileCandidate { load, refs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_proto::config_types::{load_profiles, ProfileFs};
    use sw_proto::pycompat::PyOsError;
    use sw_proto::pypath::PathFlavor;

    struct Document;
    impl ProfileFs for Document {
        fn flavor(&self) -> PathFlavor {
            PathFlavor::Posix
        }
        fn is_dir(&self, _: &str) -> bool {
            true
        }
        fn list_dir(&self, _: &str) -> Result<Vec<String>, PyOsError> {
            Ok(vec!["a.yaml".into()])
        }
        fn read_bytes(&self, _: &str) -> Result<Vec<u8>, PyOsError> {
            Ok(b"profiles:\n  t: {platform: passthrough}\ntargets:\n  - {com: COM0, profile: t, device_by_id: /fake/A}\n  - {com: COM0, profile: t, device_by_id: /fake/B}\n".to_vec())
        }
        fn expanduser(&self, p: &str) -> String {
            p.into()
        }
    }

    /// L6：啟動沿用既有第一列 owner 語意；reload 的新重複宣告另由衝突檢查拒絕。
    #[test]
    fn initial_duplicate_target_retains_first_owner() {
        let load = load_profiles("/profiles", &Document).unwrap();
        assert_eq!(load.profiles.len(), 2);
        let catalog = ProfileCatalog::new(
            ProfileCandidate {
                load,
                refs: Vec::new(),
            },
            1,
            "now".into(),
        );
        assert_eq!(
            catalog.yaml_declared.get("t:COM0").map(String::as_str),
            Some("/fake/A")
        );
    }
}
