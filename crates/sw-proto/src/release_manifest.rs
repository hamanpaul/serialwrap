//! Release manifest 與 current-release 解析（P3-T7／P4-T11；arch §10.1）。
//!
//! 保留 manifest 完整欄位供下游檢查，同時驗證必要結構及 P4 新增的 optional metadata 型別。
//!
//! Stage 3（T16-a1，plan Task 16、design-5b3-t16a T16A-5）起另驗 Python daemon 退役一致性
//! （`validate_retirement`）：退役 manifest 不帶 `python_cli_delegate`，`python_cli_delegate_entry` 為 `None`；
//! 不一致的退役形狀一律是解析錯誤，不降級為「當成未退役」。

use crate::pyjson::{self, PyDict, PyInt, PyValue};
use std::fmt::{self, Display, Formatter};

/// 已驗證的 release manifest。
#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseManifest {
    pub schema_version: i64,
    pub bundle_version: String,
    pub stage: String,
    pub target: String,
    pub git_revision: String,
    /// `components.python_cli_delegate.entry`；Python daemon 退役的 Stage 3 manifest 為 `None`。
    pub python_cli_delegate_entry: Option<Vec<String>>,
    /// Python daemon 的狀態格式版本；舊 manifest 可省略。
    pub state_schema: Option<String>,
    /// 同 bundle 內 Python daemon 的 `sw_core` 程式碼指紋；舊 manifest 可省略。
    pub code_fingerprint: Option<String>,
    /// Task Scheduler XML 未代入樣板的 SHA-256；舊 manifest 可省略。
    pub task_xml_template_sha256: Option<String>,
    /// Python daemon 退役標記（頂層 `retirement`）；未退役 manifest 為 `None`。
    pub retirement: Option<Retirement>,
    /// 頂層物件的完整內容（保留未知欄位）。
    pub raw: PyDict,
}

/// Python daemon 退役標記（Stage 3，arch §10.1）：只接受 `{"python_daemon":"removed"}`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retirement {
    pub python_daemon: String,
}

/// 退役標記加 `components.daemon.implementation == "python"` 的不一致原因。
///
/// launcher 以此判定「被竄改成退役標記加 python」的 manifest，改印
/// `serialwrapd: INTERNAL_ERROR: python daemon retired by release manifest`（plan Task 16）。
pub const RETIRED_PYTHON_DAEMON: &str = "python daemon retired by release manifest";

/// `current-release.json` 的內容。
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentRelease {
    pub bundle_version: String,
    pub dir: String,
}

/// manifest 解析錯誤。
#[derive(Clone, Debug, PartialEq)]
pub enum ManifestError {
    /// 非合法 JSON（內容為 `pyjson` 的錯誤訊息）。
    InvalidJson(String),
    /// JSON 合法但不符合結構（內容為說明）。
    Schema(String),
    /// Python daemon 退役形狀不一致（內容為固定說明；見 `validate_retirement`）。
    RetirementInconsistent(&'static str),
}

impl Display for ManifestError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::InvalidJson(message) => write!(f, "manifest JSON 無效：{message}"),
            ManifestError::Schema(message) => write!(f, "manifest 結構無效：{message}"),
            ManifestError::RetirementInconsistent(reason) => {
                write!(f, "manifest 退役形狀不一致：{reason}")
            }
        }
    }
}

fn schema_err(msg: &str) -> ManifestError {
    ManifestError::Schema(msg.to_string())
}

fn parse_json_object(text: &str) -> Result<PyDict, ManifestError> {
    match pyjson::loads(text) {
        Err(e) => Err(ManifestError::InvalidJson(e.to_string())),
        Ok(PyValue::Dict(d)) => Ok(d),
        Ok(_) => Err(schema_err("頂層必須為 JSON 物件")),
    }
}

fn str_field(d: &PyDict, key: &str) -> Result<String, ManifestError> {
    match d.get(key) {
        Some(PyValue::Str(s)) => Ok(s.clone()),
        _ => Err(ManifestError::Schema(format!("欄位 {key} 缺少或非字串"))),
    }
}

fn optional_str_path(root: &PyDict, path: &[&str]) -> Result<Option<String>, ManifestError> {
    let Some((first, rest)) = path.split_first() else {
        return Ok(None);
    };
    let mut value = root.get(first);
    for key in rest {
        let Some(PyValue::Dict(parent)) = value else {
            return Ok(None);
        };
        value = parent.get(key);
    }
    match value {
        None => Ok(None),
        Some(PyValue::Str(s)) => Ok(Some(s.clone())),
        Some(_) => Err(schema_err(&format!("欄位 {} 必須為字串", path.join(".")))),
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .as_bytes()
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

fn is_code_fingerprint(value: &str) -> bool {
    value.len() == 12
        && value
            .as_bytes()
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// 頂層 `retirement`：缺席為未退役；存在時只接受 `{"python_daemon":"removed"}`，其餘一律為結構錯誤。
fn parse_retirement(root: &PyDict) -> Result<Option<Retirement>, ManifestError> {
    let Some(value) = root.get("retirement") else {
        return Ok(None);
    };
    let PyValue::Dict(marker) = value else {
        return Err(schema_err("欄位 retirement 必須為物件"));
    };
    if marker.0.len() != 1 {
        return Err(schema_err("欄位 retirement 只能有 python_daemon 一鍵"));
    }
    match marker.get("python_daemon") {
        Some(PyValue::Str(value)) if value == "removed" => Ok(Some(Retirement {
            python_daemon: value.clone(),
        })),
        _ => Err(schema_err("欄位 retirement.python_daemon 必須為 removed")),
    }
}

/// 解析並驗證 release manifest（JSON 文字）；解析成功後呼叫 `validate_retirement`。
pub fn parse_manifest(text: &str) -> Result<ReleaseManifest, ManifestError> {
    let manifest = parse_manifest_fields(text)?;
    validate_retirement(&manifest)?;
    Ok(manifest)
}

/// 退役一致性規則（plan Task 16 Interfaces）：
/// - retired ⇒ `stage == "3"`、`components.daemon.implementation == "rust"`、沒有
///   `components.python_cli_delegate`、daemon 沒有 `entry`／`runtime`／`package`；
/// - `stage == "3"` ⇒ retired；
/// - `python_cli_delegate_entry` 為 `None` ⇒ retired（否則 `Schema`，維持 P3 行為）。
///
/// 退役標記加 python daemon 最先判定，回 `RETIRED_PYTHON_DAEMON`（launcher 依此輸出固定訊息）。
pub fn validate_retirement(m: &ReleaseManifest) -> Result<(), ManifestError> {
    let components = match m.raw.get("components") {
        Some(PyValue::Dict(components)) => Some(components),
        _ => None,
    };
    let daemon = components.and_then(|components| match components.get("daemon") {
        Some(PyValue::Dict(daemon)) => Some(daemon),
        _ => None,
    });
    let implementation = daemon.and_then(|daemon| match daemon.get("implementation") {
        Some(PyValue::Str(value)) => Some(value.as_str()),
        _ => None,
    });
    if !m.python_daemon_retired() {
        if m.raw.get("retirement").is_some() {
            return Err(ManifestError::RetirementInconsistent(
                "retirement 標記與解析結果不一致",
            ));
        }
        if m.stage == "3" {
            return Err(ManifestError::RetirementInconsistent(
                "stage \"3\" 必須帶 Python daemon 退役標記",
            ));
        }
        if m.python_cli_delegate_entry.is_none() {
            return Err(schema_err("缺少 components.python_cli_delegate 物件"));
        }
        return Ok(());
    }
    if implementation == Some("python") {
        return Err(ManifestError::RetirementInconsistent(RETIRED_PYTHON_DAEMON));
    }
    if m.stage != "3" {
        return Err(ManifestError::RetirementInconsistent(
            "Python daemon 退役標記只適用於 stage \"3\"",
        ));
    }
    if implementation != Some("rust") {
        return Err(ManifestError::RetirementInconsistent(
            "退役 manifest 的 components.daemon.implementation 必須為 rust",
        ));
    }
    if m.python_cli_delegate_entry.is_some()
        || components.is_some_and(|components| components.get("python_cli_delegate").is_some())
    {
        return Err(ManifestError::RetirementInconsistent(
            "退役 manifest 不得帶 components.python_cli_delegate",
        ));
    }
    if daemon.is_some_and(|daemon| {
        ["entry", "runtime", "package"]
            .iter()
            .any(|key| daemon.get(key).is_some())
    }) {
        return Err(ManifestError::RetirementInconsistent(
            "退役 manifest 的 components.daemon 不得帶 entry／runtime／package",
        ));
    }
    Ok(())
}

/// 結構解析（不含退役一致性）；只供 `parse_manifest` 使用。
fn parse_manifest_fields(text: &str) -> Result<ReleaseManifest, ManifestError> {
    let root = parse_json_object(text)?;

    let schema_version = match root.get("schema_version") {
        Some(PyValue::Int(PyInt::Small(1))) => 1,
        // Python 基線 `load_release_manifest` 以 `!= 1` 判定，故 1.0 亦有效（布林已由 PyValue::Bool 分流拒絕）。
        Some(PyValue::Float(f)) if *f == 1.0 => 1,
        Some(_) => return Err(schema_err("schema_version 必須為 1")),
        None => return Err(schema_err("缺少 schema_version")),
    };

    let bundle_version = str_field(&root, "bundle_version")?;
    let stage = str_field(&root, "stage")?;
    let target = str_field(&root, "target")?;
    let git_revision = str_field(&root, "git_revision")?;
    if let Some(pairing) = root.get("pairing") {
        let PyValue::Dict(pairing) = pairing else {
            return Err(schema_err("欄位 pairing 必須為物件"));
        };
        if !matches!(pairing.get("rule"), Some(PyValue::Str(rule)) if rule == "exact") {
            return Err(schema_err("欄位 pairing.rule 必須為 exact"));
        }
    }
    let state_schema = optional_str_path(&root, &["components", "daemon", "state_schema"])?;
    let code_fingerprint = optional_str_path(&root, &["components", "daemon", "code_fingerprint"])?;
    if code_fingerprint
        .as_deref()
        .is_some_and(|value| !is_code_fingerprint(value))
    {
        return Err(schema_err(
            "欄位 components.daemon.code_fingerprint 必須為 12 位小寫十六進位",
        ));
    }
    let task_xml_template_sha256 = optional_str_path(
        &root,
        &["components", "supervisor", "task_xml_template_sha256"],
    )?;
    if task_xml_template_sha256
        .as_deref()
        .is_some_and(|digest| !is_sha256_hex(digest))
    {
        return Err(schema_err(
            "欄位 components.supervisor.task_xml_template_sha256 必須為 64 位小寫十六進位",
        ));
    }

    if let Some(PyValue::Dict(comps)) = root.get("components") {
        if let Some(com0com) = comps.get("com0com") {
            let PyValue::Dict(com0com) = com0com else {
                return Err(schema_err("欄位 components.com0com 必須為物件"));
            };
            let _ = parse_com0com(com0com)?;
        }
    }

    let components = match root.get("components") {
        Some(PyValue::Dict(d)) => d,
        _ => return Err(schema_err("缺少 components 物件")),
    };
    let retirement = parse_retirement(&root)?;
    // 頂層 `dev_build` 是選填布林（schema、D11 (b)）；解析器只驗型別，拒收 dev 建置屬 T3。
    match root.get("dev_build") {
        None | Some(PyValue::Bool(_)) => {}
        Some(_) => return Err(schema_err("欄位 dev_build 必須為布林")),
    }
    // 退役 manifest 不解析 delegate（是否夾帶由 validate_retirement 以原始鍵判定）；
    // 未退役 manifest 照 P3 既有規則必填。
    let python_cli_delegate_entry = match retirement {
        Some(_) => None,
        None => Some(parse_delegate_entry(components)?),
    };

    Ok(ReleaseManifest {
        schema_version,
        bundle_version,
        stage,
        target,
        git_revision,
        python_cli_delegate_entry,
        state_schema,
        code_fingerprint,
        task_xml_template_sha256,
        retirement,
        raw: root,
    })
}

/// `components.python_cli_delegate.entry`（P3 既有規則與錯誤訊息，逐字保留）。
fn parse_delegate_entry(components: &PyDict) -> Result<Vec<String>, ManifestError> {
    let delegate = match components.get("python_cli_delegate") {
        Some(PyValue::Dict(d)) => d,
        _ => return Err(schema_err("缺少 components.python_cli_delegate 物件")),
    };
    let entry = match delegate.get("entry") {
        Some(PyValue::List(items)) => items,
        Some(_) => {
            return Err(schema_err(
                "components.python_cli_delegate.entry 必須為 list",
            ))
        }
        None => return Err(schema_err("缺少 components.python_cli_delegate.entry")),
    };
    if entry.is_empty() {
        return Err(schema_err("components.python_cli_delegate.entry 不得為空"));
    }
    let mut python_cli_delegate_entry = Vec::with_capacity(entry.len());
    for item in entry {
        match item {
            PyValue::Str(s) => python_cli_delegate_entry.push(s.clone()),
            _ => {
                return Err(schema_err(
                    "components.python_cli_delegate.entry 含非字串項目",
                ))
            }
        }
    }
    Ok(python_cli_delegate_entry)
}

/// 解析 `current-release.json`（欄位 `bundle_version`、`dir`，皆為字串）。
pub fn parse_current_release(text: &str) -> Result<CurrentRelease, ManifestError> {
    let root = parse_json_object(text)?;
    Ok(CurrentRelease {
        bundle_version: str_field(&root, "bundle_version")?,
        dir: str_field(&root, "dir")?,
    })
}

/// `components.com0com` 選用元件（P4-T19，SC-36，OD-15）：只在 Windows bundle 出現，缺席為合法狀態。
///
#[derive(Clone, Debug, PartialEq)]
pub struct Com0comComponent {
    pub optional: bool,
    pub default_selected: bool,
    pub requires_elevation: bool,
    pub experimental: bool,
    pub version: String,
    pub path: String,
    pub sha256: String,
    /// 固定為 `"GPL-2.0"`。
    pub license: String,
    pub license_file: String,
    pub source_offer_file: String,
    pub provenance_file: String,
    pub helper: Com0comHelper,
    /// 預設 pair（`("COM20", "COM21")`）。
    pub default_pair: (String, String),
}

/// 提權 helper 的 bundle 路徑與完整性摘要。
#[derive(Clone, Debug, PartialEq)]
pub struct Com0comHelper {
    pub path: String,
    pub sha256: String,
}

fn required_bool(d: &PyDict, key: &str) -> Result<bool, ManifestError> {
    match d.get(key) {
        Some(PyValue::Bool(value)) => Ok(*value),
        _ => Err(ManifestError::Schema(format!(
            "欄位 components.com0com.{key} 缺少或非布林值"
        ))),
    }
}

fn required_string(d: &PyDict, key: &str) -> Result<String, ManifestError> {
    match d.get(key) {
        Some(PyValue::Str(value)) if !value.is_empty() => Ok(value.clone()),
        _ => Err(ManifestError::Schema(format!(
            "欄位 components.com0com.{key} 缺少或非字串"
        ))),
    }
}

fn parse_com0com(d: &PyDict) -> Result<Com0comComponent, ManifestError> {
    let optional = required_bool(d, "optional")?;
    let default_selected = required_bool(d, "default_selected")?;
    let requires_elevation = required_bool(d, "requires_elevation")?;
    let experimental = required_bool(d, "experimental")?;
    let version = required_string(d, "version")?;
    let path = required_string(d, "path")?;
    let sha256 = required_string(d, "sha256")?;
    let license = required_string(d, "license")?;
    let license_file = required_string(d, "license_file")?;
    let source_offer_file = required_string(d, "source_offer_file")?;
    let provenance_file = required_string(d, "provenance_file")?;
    let helper = match d.get("helper") {
        Some(PyValue::Dict(helper)) => Com0comHelper {
            path: required_string(helper, "path")?,
            sha256: required_string(helper, "sha256")?,
        },
        _ => return Err(schema_err("欄位 components.com0com.helper 必須為物件")),
    };
    let default_pair = match d.get("default_pair") {
        Some(PyValue::List(items)) if items.len() == 2 => match (&items[0], &items[1]) {
            (PyValue::Str(a), PyValue::Str(b)) => (a.clone(), b.clone()),
            _ => {
                return Err(schema_err(
                    "欄位 components.com0com.default_pair 必須含兩個字串",
                ))
            }
        },
        _ => {
            return Err(schema_err(
                "欄位 components.com0com.default_pair 必須為兩項陣列",
            ))
        }
    };

    if !optional || default_selected || !requires_elevation {
        return Err(schema_err(
            "components.com0com 必須為選用、預設未選取且需要提權",
        ));
    }
    if version != "3.0.0.0" {
        return Err(schema_err("components.com0com.version 必須為 3.0.0.0"));
    }
    if path != "optional/com0com/" {
        return Err(schema_err(
            "components.com0com.path 必須為 optional/com0com/",
        ));
    }
    if !is_sha256_hex(&sha256) {
        return Err(schema_err(
            "欄位 components.com0com.sha256 必須為 64 位小寫十六進位",
        ));
    }
    if !is_sha256_hex(&helper.sha256) {
        return Err(schema_err(
            "欄位 components.com0com.helper.sha256 必須為 64 位小寫十六進位",
        ));
    }
    if license != "GPL-2.0" {
        return Err(schema_err("components.com0com.license 必須為 GPL-2.0"));
    }
    if license_file != "optional/com0com/LICENSE-GPLv2.txt"
        || source_offer_file != "optional/com0com/SOURCE.md"
        || provenance_file != "optional/com0com/PROVENANCE.json"
        || !matches!(
            helper.path.as_str(),
            "bin/sw-com0com-helper" | "bin/sw-com0com-helper.exe"
        )
    {
        return Err(schema_err("components.com0com 含不安全的 bundle 相對路徑"));
    }
    if default_pair.0.eq_ignore_ascii_case(&default_pair.1)
        || [&default_pair.0, &default_pair.1].iter().any(|port| {
            let Some(digits) = port.strip_prefix("COM") else {
                return true;
            };
            digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return Err(schema_err(
            "components.com0com.default_pair 必須為兩個不同 COM 埠",
        ));
    }

    Ok(Com0comComponent {
        optional,
        default_selected,
        requires_elevation,
        experimental,
        version,
        path,
        sha256,
        license,
        license_file,
        source_offer_file,
        provenance_file,
        helper,
        default_pair,
    })
}

impl ReleaseManifest {
    /// 解析並驗證 release manifest（與 `parse_manifest` 相同，含 `validate_retirement`）。
    pub fn parse(text: &str) -> Result<ReleaseManifest, ManifestError> {
        parse_manifest(text)
    }

    /// 取得 Python daemon 退役標記；未退役 manifest 回傳 `None`。
    pub fn retirement(&self) -> Option<&Retirement> {
        self.retirement.as_ref()
    }

    /// `retirement.python_daemon == "removed"`。
    pub fn python_daemon_retired(&self) -> bool {
        self.retirement
            .as_ref()
            .is_some_and(|retirement| retirement.python_daemon == "removed")
    }

    /// 取得 `components.daemon.state_schema`；舊 manifest 回傳 `None`。
    pub fn state_schema(&self) -> Option<&str> {
        self.state_schema.as_deref()
    }

    /// 取得 `components.daemon.code_fingerprint`；舊 manifest 回傳 `None`。
    pub fn code_fingerprint(&self) -> Option<&str> {
        self.code_fingerprint.as_deref()
    }

    /// 取得 `components.supervisor.task_xml_template_sha256`；舊 manifest 回傳 `None`。
    pub fn task_xml_template_sha256(&self) -> Option<&str> {
        self.task_xml_template_sha256.as_deref()
    }

    /// 取得 `components.com0com`；缺席回 `None`。
    pub fn com0com(&self) -> Option<Com0comComponent> {
        let Some(PyValue::Dict(components)) = self.raw.get("components") else {
            return None;
        };
        let Some(PyValue::Dict(com0com)) = components.get("com0com") else {
            return None;
        };
        parse_com0com(com0com).ok()
    }
}
