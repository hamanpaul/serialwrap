//! Stage 3 T16-a1（T16A-5）：release manifest 的 Python daemon 退役一致性（T-11）。
//!
//! 規則（plan Task 16 Interfaces、design-5b3-t16a §4 T16A-5）：
//! - retired ⇒ `stage == "3"`、`components.daemon.implementation == "rust"`、沒有
//!   `components.python_cli_delegate`、daemon 沒有 `entry`／`runtime`／`package`；
//! - `stage == "3"` ⇒ retired；
//! - `python_cli_delegate_entry` 為 `None` ⇒ retired（否則 `Schema`，維持 P3 行為）；
//! - `ReleaseManifest::parse` 與 `parse_manifest` 解析成功後都呼叫 `validate_retirement`。
//!
//! 不一致的退役 manifest 一律是解析錯誤，不得降級為「當成未退役」。

mod common;

use sw_proto::pyjson::{self, PyDict, PyValue};
use sw_proto::release_manifest::{
    parse_manifest, validate_retirement, ManifestError, ReleaseManifest,
};

fn fixture_text(name: &str) -> String {
    let path = common::data_root()
        .join("crates/sw-proto/tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("讀取 fixture {}：{error}", path.display()))
}

/// 兩個入口必須給出相同結果（兩者都在解析成功後呼叫 `validate_retirement`）。
fn parse_both(text: &str) -> Result<ReleaseManifest, ManifestError> {
    let via_method = ReleaseManifest::parse(text);
    let via_fn = parse_manifest(text);
    assert_eq!(
        via_method, via_fn,
        "ReleaseManifest::parse 與 parse_manifest 必須一致"
    );
    via_method
}

fn load(name: &str) -> Result<ReleaseManifest, ManifestError> {
    parse_both(&fixture_text(name))
}

fn fixture_dict(name: &str) -> PyDict {
    match pyjson::loads(&fixture_text(name)).expect("fixture 必須是合法 JSON") {
        PyValue::Dict(dict) => dict,
        other => panic!("fixture {name} 頂層必須是物件：{other:?}"),
    }
}

fn child<'a>(dict: &'a mut PyDict, key: &str) -> &'a mut PyDict {
    match dict.0.get_mut(key) {
        Some(PyValue::Dict(inner)) => inner,
        other => panic!("{key} 必須是物件：{other:?}"),
    }
}

fn daemon(dict: &mut PyDict) -> &mut PyDict {
    child(child(dict, "components"), "daemon")
}

fn text(dict: &PyDict) -> String {
    pyjson::dumps_dict(dict, &pyjson::DISK_STABLE)
}

/// 由未退役 fixture 取出指定 daemon 欄位或 delegate，用來注入退役 manifest。
fn unretired_daemon_field(key: &str) -> PyValue {
    let mut source = fixture_dict("stage3_not_retired.json");
    daemon(&mut source)
        .get(key)
        .cloned()
        .unwrap_or_else(|| panic!("stage3_not_retired.json 缺 daemon.{key}"))
}

fn unretired_delegate() -> PyValue {
    let mut source = fixture_dict("stage3_not_retired.json");
    child(&mut source, "components")
        .get("python_cli_delegate")
        .cloned()
        .expect("stage3_not_retired.json 缺 python_cli_delegate")
}

fn assert_inconsistent(result: Result<ReleaseManifest, ManifestError>, case: &str) {
    assert!(
        matches!(result, Err(ManifestError::RetirementInconsistent(_))),
        "{case}：必須回 RetirementInconsistent，不得降級為未退役；實際 {result:?}"
    );
}

#[test]
fn retired_manifest_requires_rust_daemon() {
    // plan：退役標記＋python daemon → RetirementInconsistent。
    assert_inconsistent(
        load("stage3_retired_python_daemon.json"),
        "退役標記＋implementation=python",
    );

    // 退役標記＋rust daemon，但仍帶 python_cli_delegate → 不一致。
    let mut with_delegate = fixture_dict("stage3_retired_rust.json");
    child(&mut with_delegate, "components").insert("python_cli_delegate", unretired_delegate());
    assert_inconsistent(
        parse_both(&text(&with_delegate)),
        "退役標記＋python_cli_delegate",
    );

    // 退役標記＋rust daemon，但 daemon 帶 entry／runtime／package 任一 → 不一致。
    for key in ["entry", "runtime", "package"] {
        let mut injected = fixture_dict("stage3_retired_rust.json");
        daemon(&mut injected).insert(key, unretired_daemon_field(key));
        assert_inconsistent(
            parse_both(&text(&injected)),
            &format!("退役標記＋daemon.{key}"),
        );
    }
}

#[test]
fn stage3_without_marker_is_invalid() {
    // plan：stage "3" 而沒有退役標記（未退役形狀，帶 delegate）→ RetirementInconsistent。
    assert_inconsistent(load("stage3_not_retired.json"), "stage 3 無退役標記");

    // 退役標記但 stage 不是 "3" → 不一致（退役形狀只屬 Stage 3）。
    let mut wrong_stage = fixture_dict("stage3_retired_rust.json");
    wrong_stage.insert("stage", PyValue::Str("2.4".to_string()));
    assert_inconsistent(parse_both(&text(&wrong_stage)), "退役標記＋stage 2.4");

    // 退役標記的值不是 "removed" → 不算退役；stage 3 因此不一致，不得靠其他欄位推定退役。
    let mut kept = fixture_dict("stage3_retired_rust.json");
    child(&mut kept, "retirement").insert("python_daemon", PyValue::Str("kept".to_string()));
    let result = parse_both(&text(&kept));
    assert!(
        result.is_err(),
        "retirement.python_daemon 不是 removed 的 stage 3 manifest 必須是解析錯誤：{result:?}"
    );
}

#[test]
fn retired_rust_only_manifest_is_valid_without_delegate() {
    let m = load("stage3_retired_rust.json").expect("Stage 3 退役 Rust manifest 必須可解析");
    assert!(validate_retirement(&m).is_ok());
    assert!(m.python_daemon_retired());
    assert!(m.python_cli_delegate_entry.is_none());
    assert_eq!(
        m.retirement()
            .map(|retirement| retirement.python_daemon.as_str()),
        Some("removed")
    );
    assert_eq!(m.stage, "3");
}

#[test]
fn unretired_manifest_still_requires_delegate_entry() {
    // P3 既有行為不變：未退役 manifest 缺 delegate → Schema。
    assert!(
        matches!(
            load("stage1b_missing_delegate.json"),
            Err(ManifestError::Schema(_))
        ),
        "未退役 manifest 缺 python_cli_delegate 必須維持 Schema 錯誤"
    );

    // 對照：補上 delegate 的同一份未退役 manifest 照常解析，且不視為退役。
    let mut with_delegate = fixture_dict("stage1b_missing_delegate.json");
    child(&mut with_delegate, "components").insert("python_cli_delegate", unretired_delegate());
    let m = parse_both(&text(&with_delegate)).expect("帶 delegate 的未退役 manifest 必須可解析");
    assert!(validate_retirement(&m).is_ok());
    assert!(!m.python_daemon_retired());
    assert!(m.retirement().is_none());
    assert_eq!(
        m.python_cli_delegate_entry,
        Some(vec![
            "py/bin/python3".to_string(),
            "-I".to_string(),
            "-B".to_string(),
            "-m".to_string(),
            "sw_core.cli".to_string(),
        ])
    );
}

/// 頂層 `dev_build` 是選填布林（`contracts/release_manifest.schema.json`，D11 (b)）。
/// 規則：不帶此鍵、`true`、`false` 都可解析；帶了但不是 JSON 布林就是 `Schema` 錯誤。
/// 退役與未退役 manifest 一體適用。是否拒收 dev 建置屬 T3（`ab_manifest.py`），不在解析器。
#[test]
fn dev_build_must_be_boolean_when_present() {
    // 未退役基準：stage1b fixture 補上 delegate（同 unretired_manifest_still_requires_delegate_entry 的對照列）。
    let base_manifest = |base: &str| -> PyDict {
        let mut dict = fixture_dict(base);
        if base == "stage1b_missing_delegate.json" {
            child(&mut dict, "components").insert("python_cli_delegate", unretired_delegate());
        }
        dict
    };
    let bases = [
        ("stage3_retired_rust.json", true),
        ("stage1b_missing_delegate.json", false),
    ];
    for (base, retired) in bases {
        for value in [PyValue::Bool(true), PyValue::Bool(false)] {
            let mut manifest = base_manifest(base);
            manifest.insert("dev_build", value.clone());
            let m = parse_both(&text(&manifest)).unwrap_or_else(|error| {
                panic!("{base} 帶 dev_build={value:?} 必須可解析：{error:?}")
            });
            assert_eq!(m.python_daemon_retired(), retired, "{base}");
        }
        for value in [
            PyValue::Str("yes".to_string()),
            PyValue::Str("true".to_string()),
            PyValue::Int(pyjson::PyInt::Small(1)),
            PyValue::Null,
            PyValue::List(vec![PyValue::Bool(true)]),
        ] {
            let mut manifest = base_manifest(base);
            manifest.insert("dev_build", value.clone());
            let result = parse_both(&text(&manifest));
            assert!(
                matches!(result, Err(ManifestError::Schema(_))),
                "{base} 帶非布林 dev_build={value:?} 必須是 Schema 錯誤；實際 {result:?}"
            );
        }
    }
}
