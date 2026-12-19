//! Stage 3 T16-a1（T16A-8，T-14／T-15／T-16）：退役 release manifest 的安裝驗證、version_pairing 與 doctor。
//!
//! 退役 bundle 形狀（design-5b3-t16a §4 T16A-3、§12 D4 (a)）：版本根只有 `bin/serialwrap`、`bin/serialwrapd`、
//! `assets/skill/SKILL.md`、`assets/skill/SKILL_WINDOWS.md`、`assets/profiles/**`、`release-manifest.json`、
//! `SHA256SUMS`，沒有 `py/`。manifest 為 `stage:"3"`＋`retirement:{"python_daemon":"removed"}`，daemon 只有
//! Rust launcher（與 `code_fingerprint`），不帶 `python_cli_delegate`，daemon 不帶 entry／runtime／package。
//! `components.supervisor.definition_sha256` 的算法不變，但該檔不出貨、不核對（D4 (a)，留 T16-b）。
//!
//! 期望（§5.3）：
//! - T-14：退役 bundle 通過 `stage_version`；刪一個資產檔 → `BundleVerificationFailed` 並列出該資產；
//!   未退役（Stage 2）bundle 的差異清單與改動前逐項相同。
//! - T-15：退役 bundle 的 version_pairing `ok:true`，不出現 runtime／package／delegate 差異；
//!   改 launcher 一個位元組 → `ok:false`，差異含 launcher。
//! - T-16（D2 (a)）：`python`、`pyyaml` 為 `ok:true`、`advisory:true`，項目名稱與順序不變；
//!   doctor 的 `validate_manifest` 接受 Stage 3 形狀，拒絕「Stage 3＋delegate」。
mod support;

use std::path::Path;

use support::{json, sha256_hex, write_complete_bundle, TestEnv};
use sw_cli::doctor_cmd::{PYYAML_CODE, PY_VERSION_CODE};
use sw_cli::install_layout::{
    resolve_install_root, stage_version, verify_bundle_with_warnings, LayoutError,
};
use sw_cli::pairing::{pairing_item, PairingDiff};
use sw_proto::pyjson::{self, PyDict, PyValue};
use sw_proto::release_manifest::{parse_manifest, ReleaseManifest};

const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
const RETIRED_VERSION: &str = "1.0.0";
const RETIRED_PARSE: &str = "退役 manifest 必須可解析（T16A-5）";

/// 退役 bundle 的檔案（D4 (a) 的實際資產路徑；沒有 `py/`）。
fn retired_files(v: &str) -> Vec<(String, Vec<u8>)> {
    vec![
        (
            "bin/serialwrap".to_string(),
            format!("cli-{v}\n").into_bytes(),
        ),
        (
            "bin/serialwrapd".to_string(),
            format!("launcher-{v}\n").into_bytes(),
        ),
        ("assets/skill/SKILL.md".to_string(), b"skill\n".to_vec()),
        (
            "assets/skill/SKILL_WINDOWS.md".to_string(),
            b"skill windows\n".to_vec(),
        ),
        (
            "assets/profiles/default.yaml".to_string(),
            b"profile: default\n".to_vec(),
        ),
    ]
}

/// 與 `tree_digest` 相同的樹摘要：相對路徑 `\0` 檔案 SHA-256 `\n`，依位元組序；排除 `__pycache__` 與 `*.pyc`。
fn tree_digest(root: &Path, rel_prefix: &str) -> String {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, String)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("列舉 {}：{error}", dir.display()))
            .map(|entry| entry.expect("目錄項目").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name == "__pycache__") {
                    continue;
                }
                walk(&path, base, out);
            } else {
                let relative = path
                    .strip_prefix(base)
                    .expect("相對路徑")
                    .to_string_lossy()
                    .replace('\\', "/");
                if relative.ends_with(".pyc") {
                    continue;
                }
                out.push((
                    relative,
                    sha256_hex(std::fs::read(&path).expect("讀取檔案")),
                ));
            }
        }
    }
    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut material = String::new();
    for (relative, digest) in entries {
        material.push_str(&format!("{rel_prefix}{relative}\0{digest}\n"));
    }
    sha256_hex(material.as_bytes())
}

/// 依 bundle 實際檔案重寫 `SHA256SUMS`（排除根目錄的 `release-manifest.json` 與 `SHA256SUMS`）。
fn rewrite_sums(dir: &Path) {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).expect("列舉 bundle") {
            let path = entry.expect("目錄項目").path();
            if path.is_dir() {
                walk(&path, base, out);
            } else {
                let relative = path
                    .strip_prefix(base)
                    .expect("相對路徑")
                    .to_string_lossy()
                    .replace('\\', "/");
                if relative == "release-manifest.json" || relative == "SHA256SUMS" {
                    continue;
                }
                out.push((
                    relative,
                    sha256_hex(std::fs::read(&path).expect("讀取檔案")),
                ));
            }
        }
    }
    let mut sums = Vec::new();
    walk(dir, dir, &mut sums);
    sums.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let text: String = sums
        .iter()
        .map(|(path, digest)| format!("{digest}  {path}\n"))
        .collect();
    std::fs::write(dir.join("SHA256SUMS"), text).expect("寫入 SHA256SUMS");
}

struct RetiredBundle {
    manifest: String,
    launcher_sha: String,
    skill_sha: String,
}

/// 寫出退役 bundle（形狀見檔頭）；`extra_components` 以原樣 JSON 併入 `components`。
fn write_retired_bundle(dir: &Path, v: &str, extra_components: &[(&str, &str)]) -> RetiredBundle {
    let files = retired_files(v);
    for (relative, body) in &files {
        let path = dir.join(relative);
        std::fs::create_dir_all(path.parent().expect("上層目錄")).expect("建立目錄");
        std::fs::write(path, body).expect("寫入 bundle 檔案");
    }
    let body_of = |relative: &str| -> &[u8] {
        files
            .iter()
            .find(|(path, _)| path == relative)
            .map(|(_, body)| body.as_slice())
            .unwrap_or_else(|| panic!("bundle 缺少檔案：{relative}"))
    };
    let cli_sha = sha256_hex(body_of("bin/serialwrap"));
    let launcher_sha = sha256_hex(body_of("bin/serialwrapd"));
    let skill_sha = sha256_hex(body_of("assets/skill/SKILL.md"));
    let skill_windows_sha = sha256_hex(body_of("assets/skill/SKILL_WINDOWS.md"));
    let profiles_sha = tree_digest(&dir.join("assets/profiles"), "");
    // 算法同 Stage 1／2（sha256(sw_core/systemd_units.py)）；退役 bundle 不出貨該檔（D4 (a)）。
    let supervisor_sha = sha256_hex(b"UNITS = []\n");
    let task_xml_sha = sha256_hex(sw_pal::service_ctl::TASK_XML_TEMPLATE);
    let fingerprint = &launcher_sha[..12];
    let extra: String = extra_components
        .iter()
        .map(|(key, value)| format!(r#","{key}":{value}"#))
        .collect();
    let manifest = format!(
        r#"{{"schema_version":1,"bundle_version":"{v}","stage":"3","created_at":"2026-12-19T00:00:00+00:00","target":"x86_64-unknown-linux-gnu","git_revision":"{REVISION}","contract_revision":"{REVISION}","retirement":{{"python_daemon":"removed"}},"components":{{"cli":{{"implementation":"rust","version":"{v}","git_revision":"{REVISION}","path":"bin/serialwrap","sha256":"{cli_sha}"}},"daemon":{{"implementation":"rust","version":"{v}","git_revision":"{REVISION}","launcher":{{"path":"bin/serialwrapd","sha256":"{launcher_sha}"}},"code_fingerprint":"{fingerprint}"}},"assets":{{"skill_sha256":"{skill_sha}","skill_windows_sha256":"{skill_windows_sha}","profiles_sha256":"{profiles_sha}"}},"supervisor":{{"default_mode":"on-demand","definition_sha256":"{supervisor_sha}","task_xml_template_sha256":"{task_xml_sha}"}}{extra}}},"pairing":{{"rule":"exact","cli_version":"{v}","daemon_version":"{v}"}}}}"#
    );
    std::fs::write(dir.join("release-manifest.json"), &manifest).expect("寫入 manifest");
    rewrite_sums(dir);
    RetiredBundle {
        manifest,
        launcher_sha,
        skill_sha,
    }
}

fn flip_last_byte(path: &Path) {
    let mut body = std::fs::read(path).expect("讀取檔案");
    let last = body.len() - 1;
    body[last] ^= 0x01;
    std::fs::write(path, body).expect("寫回檔案");
}

fn diff(field: &str, expected: &str, actual: &str) -> PairingDiff {
    PairingDiff {
        field: field.to_string(),
        expected: expected.to_string(),
        actual: actual.to_string(),
    }
}

fn str_list(value: Option<&PyValue>) -> Vec<String> {
    match value {
        Some(PyValue::List(items)) => items
            .iter()
            .map(|item| match item {
                PyValue::Str(s) => s.clone(),
                other => panic!("mismatches 應為字串：{other:?}"),
            })
            .collect(),
        other => panic!("mismatches 應為 list：{other:?}"),
    }
}

fn as_str<'a>(dict: &'a PyDict, key: &str) -> &'a str {
    match dict.get(key) {
        Some(PyValue::Str(s)) => s,
        other => panic!("{key} 應為字串：{other:?}"),
    }
}

fn as_bool(dict: &PyDict, key: &str) -> bool {
    match dict.get(key) {
        Some(PyValue::Bool(b)) => *b,
        other => panic!("{key} 應為布林：{other:?}"),
    }
}

fn checks(doc: &PyValue) -> Vec<PyDict> {
    let PyValue::Dict(root) = doc else {
        panic!("doctor 輸出應為物件：{doc:?}");
    };
    match root.get("checks") {
        Some(PyValue::List(items)) => items
            .iter()
            .map(|item| match item {
                PyValue::Dict(d) => d.clone(),
                other => panic!("check 應為物件：{other:?}"),
            })
            .collect(),
        other => panic!("checks 應為 list：{other:?}"),
    }
}

fn check_names(doc: &PyValue) -> Vec<String> {
    checks(doc)
        .iter()
        .map(|check| as_str(check, "check").to_string())
        .collect()
}

fn find_check(doc: &PyValue, name: &str) -> PyDict {
    checks(doc)
        .into_iter()
        .find(|check| as_str(check, "check") == name)
        .unwrap_or_else(|| panic!("doctor 輸出缺 {name}"))
}

// ---------------------------------------------------------------- T-14 安裝驗證

#[test]
fn retired_bundle_passes_stage_version() {
    let t = TestEnv::posix();
    let bundle = t.bundle_dir();
    let fx = write_retired_bundle(&bundle, RETIRED_VERSION, &[]);
    let m = parse_manifest(&fx.manifest).expect(RETIRED_PARSE);
    t.with_cli_ctx(|ctx| {
        assert_eq!(
            verify_bundle_with_warnings(ctx, &bundle, &m),
            Ok(Vec::new()),
            "退役 bundle 不得因缺 runtime／package／delegate 或 py/ 資產而驗證失敗"
        );
        let root = resolve_install_root(ctx);
        let staged =
            stage_version(ctx, &root, &bundle, &m).expect("退役 bundle 必須通過 stage_version");
        assert_eq!(staged, root.versions.join(RETIRED_VERSION));
        for relative in [
            "bin/serialwrap",
            "bin/serialwrapd",
            "assets/skill/SKILL.md",
            "assets/skill/SKILL_WINDOWS.md",
            "assets/profiles/default.yaml",
            "release-manifest.json",
            "SHA256SUMS",
        ] {
            assert!(staged.join(relative).is_file(), "版本目錄缺 {relative}");
        }
        assert!(!staged.join("py").exists(), "退役版本目錄不得有 py/");
    });
}

#[test]
fn retired_bundle_missing_asset_rejected() {
    let t = TestEnv::posix();
    let bundle = t.bundle_dir();
    let fx = write_retired_bundle(&bundle, RETIRED_VERSION, &[]);
    let m = parse_manifest(&fx.manifest).expect(RETIRED_PARSE);
    // 刪資產並重寫 SHA256SUMS：只有資產核對（D4 (a)）能抓到缺檔。
    std::fs::remove_file(bundle.join("assets/skill/SKILL.md")).expect("刪除 SKILL.md");
    rewrite_sums(&bundle);
    t.with_cli_ctx(|ctx| {
        let root = resolve_install_root(ctx);
        let error =
            stage_version(ctx, &root, &bundle, &m).expect_err("缺資產的退役 bundle 必須拒絕");
        let (path, diffs) = match error {
            LayoutError::BundleVerificationFailed { path, diffs } => (path, diffs),
            other => panic!("必須回 BundleVerificationFailed：{other:?}"),
        };
        assert_eq!(diffs.len(), 1, "差異只應有缺少的資產：{diffs:?}");
        assert_eq!(
            diffs[0].field, "sha256:assets/skill/SKILL.md",
            "差異欄位須指出該資產：{diffs:?}"
        );
        assert_eq!(diffs[0].expected, fx.skill_sha);
        assert!(
            diffs[0].actual.starts_with("unreadable:"),
            "缺檔應回 unreadable：{diffs:?}"
        );
        assert!(
            !path.exists(),
            "驗證失敗後須移除 staging：{}",
            path.display()
        );
        assert!(
            !root.versions.join(RETIRED_VERSION).exists(),
            "驗證失敗時不得建立版本目錄"
        );
    });
}

/// 現行 Stage 2 形狀（`mkbundle.sh --dev --stage 2`：stage `rust-2-dev`、rust daemon、entry 指向 launcher，
/// 保留 runtime／package／delegate 與 `py/sw_core` 資產）。回傳 manifest 文字。
fn write_stage2_bundle(dir: &Path, v: &str) -> String {
    let fx = write_complete_bundle(dir, v, "x86_64-unknown-linux-gnu", false, &[], &[]);
    let PyValue::Dict(mut root) = json(&fx.manifest) else {
        panic!("manifest 應為物件");
    };
    root.insert("stage", PyValue::Str("rust-2-dev".to_string()));
    let Some(PyValue::Dict(components)) = root.0.get_mut("components") else {
        panic!("缺 components");
    };
    let Some(PyValue::Dict(daemon)) = components.0.get_mut("daemon") else {
        panic!("缺 components.daemon");
    };
    daemon.insert("implementation", PyValue::Str("rust".to_string()));
    daemon.insert(
        "entry",
        PyValue::List(vec![PyValue::Str("bin/serialwrapd".to_string())]),
    );
    daemon.insert(
        "code_fingerprint",
        PyValue::Str(fx.launcher_sha[..12].to_string()),
    );
    let text = pyjson::dumps_dict(&root, &pyjson::DISK_STABLE);
    std::fs::write(dir.join("release-manifest.json"), &text).expect("寫入 Stage 2 manifest");
    text
}

fn file_sha(path: &Path) -> String {
    sha256_hex(std::fs::read(path).expect("讀取檔案"))
}

#[test]
fn unretired_verification_unchanged() {
    // 對照列：未退役 manifest 的安裝驗證差異清單（欄位、期望、實際與順序）逐項不變。
    let t = TestEnv::posix();
    let bundle = t.bundle_dir();
    let text = write_stage2_bundle(&bundle, "0.4.0");
    let m: ReleaseManifest = parse_manifest(&text).expect("Stage 2 manifest 必須可解析");
    t.with_cli_ctx(|ctx| {
        assert_eq!(
            verify_bundle_with_warnings(ctx, &bundle, &m),
            Ok(Vec::new()),
            "原始 Stage 2 bundle 必須通過驗證"
        );
    });

    let launcher = bundle.join("bin/serialwrapd");
    let runtime = bundle.join("py/bin/python3");
    let skill = bundle.join("py/sw_core/assets/skill/SKILL.md");
    let cli_py = bundle.join("py/sw_core/cli.py");
    let before_launcher = file_sha(&launcher);
    let before_runtime = file_sha(&runtime);
    let before_skill = file_sha(&skill);
    let before_cli_py = file_sha(&cli_py);
    let before_tree = tree_digest(&bundle.join("py/sw_core"), "sw_core/");
    flip_last_byte(&launcher);
    flip_last_byte(&runtime);
    flip_last_byte(&skill);
    flip_last_byte(&cli_py);
    std::fs::write(bundle.join("py/sw_core/extra.py"), b"# unlisted\n").expect("新增未列檔");
    let after_tree = tree_digest(&bundle.join("py/sw_core"), "sw_core/");

    let expected = vec![
        diff(
            "sha256:bin/serialwrapd",
            &before_launcher,
            &file_sha(&launcher),
        ),
        diff(
            "sha256:py/bin/python3",
            &before_runtime,
            &file_sha(&runtime),
        ),
        diff(
            "sha256:py/sw_core/assets/skill/SKILL.md",
            &before_skill,
            &file_sha(&skill),
        ),
        diff("tree_sha256:daemon", &before_tree, &after_tree),
        diff("tree_sha256:python_cli_delegate", &before_tree, &after_tree),
        diff(
            "sha256:bin/serialwrapd",
            &before_launcher,
            &file_sha(&launcher),
        ),
        diff(
            "sha256:py/bin/python3",
            &before_runtime,
            &file_sha(&runtime),
        ),
        diff(
            "sha256:py/sw_core/assets/skill/SKILL.md",
            &before_skill,
            &file_sha(&skill),
        ),
        diff(
            "sha256:py/sw_core/cli.py",
            &before_cli_py,
            &file_sha(&cli_py),
        ),
        diff("sha256:py/sw_core/extra.py", "checksum 項目", "missing"),
    ];
    t.with_cli_ctx(|ctx| {
        assert_eq!(
            verify_bundle_with_warnings(ctx, &bundle, &m),
            Err(expected.clone()),
            "未退役 bundle 的差異清單必須與改動前逐項相同"
        );
        let root = resolve_install_root(ctx);
        let error =
            stage_version(ctx, &root, &bundle, &m).expect_err("被竄改的 Stage 2 bundle 必須拒絕");
        let diffs = match error {
            LayoutError::BundleVerificationFailed { diffs, .. } => diffs,
            other => panic!("必須回 BundleVerificationFailed：{other:?}"),
        };
        assert_eq!(diffs, expected);
    });
}

// ---------------------------------------------------------------- T-15 version_pairing

#[test]
fn version_pairing_retired_ok() {
    let tmp = tempfile::tempdir().expect("暫存目錄");
    let fx = write_retired_bundle(tmp.path(), RETIRED_VERSION, &[]);
    let m = parse_manifest(&fx.manifest).expect(RETIRED_PARSE);

    let item = pairing_item(&m, tmp.path(), RETIRED_VERSION, Some(RETIRED_VERSION));
    assert_eq!(
        item.0.keys().map(String::as_str).collect::<Vec<_>>(),
        ["advisory", "check", "detail", "mismatches", "ok"]
    );
    assert_eq!(as_str(&item, "check"), "version_pairing");
    assert_eq!(
        str_list(item.get("mismatches")),
        Vec::<String>::new(),
        "退役 bundle 不得出現 runtime／package／delegate 差異"
    );
    assert!(as_bool(&item, "ok"));
    assert!(!as_bool(&item, "advisory"));
    assert_eq!(as_str(&item, "detail"), "ok");

    // daemon 不可達：只有 daemon_unreachable。
    let down = pairing_item(&m, tmp.path(), RETIRED_VERSION, None);
    assert_eq!(str_list(down.get("mismatches")), ["daemon_unreachable"]);

    // 資產仍核對實際檔（D4 (a)）：改 SKILL.md → skill_sha256。
    flip_last_byte(&tmp.path().join("assets/skill/SKILL.md"));
    let tampered = pairing_item(&m, tmp.path(), RETIRED_VERSION, Some(RETIRED_VERSION));
    assert_eq!(str_list(tampered.get("mismatches")), ["skill_sha256"]);
    assert!(!as_bool(&tampered, "ok"));
}

#[test]
fn version_pairing_retired_launcher_tampered() {
    let tmp = tempfile::tempdir().expect("暫存目錄");
    let fx = write_retired_bundle(tmp.path(), RETIRED_VERSION, &[]);
    let m = parse_manifest(&fx.manifest).expect(RETIRED_PARSE);
    let launcher = tmp.path().join("bin/serialwrapd");
    flip_last_byte(&launcher);
    assert_ne!(file_sha(&launcher), fx.launcher_sha);

    let item = pairing_item(&m, tmp.path(), RETIRED_VERSION, Some(RETIRED_VERSION));
    assert!(!as_bool(&item, "ok"));
    assert_eq!(
        str_list(item.get("mismatches")),
        ["launcher_sha256"],
        "差異只應有 launcher，不得出現 runtime／package／delegate"
    );
    assert_eq!(as_str(&item, "detail"), "launcher_sha256");
}

#[test]
fn version_pairing_retired_profiles_tampered() {
    // 審查 STAGE3-ab6ee7c-1：退役 bundle 的 version_pairing 須核對 `assets/profiles/**` 的實際內容（D4 (a)），
    // 不能只驗 `profiles_sha256` 的格式；安裝後被改、被刪或多出檔案都要回 `ok:false`。
    type Tamper = fn(&Path);
    let cases: [(&str, Tamper); 4] = [
        ("改 default.yaml 一個位元組", |root| {
            flip_last_byte(&root.join("assets/profiles/default.yaml"))
        }),
        ("刪 default.yaml（目錄留著、變空）", |root| {
            std::fs::remove_file(root.join("assets/profiles/default.yaml")).expect("刪除 profile")
        }),
        ("刪整個 assets/profiles", |root| {
            std::fs::remove_dir_all(root.join("assets/profiles")).expect("刪除 profiles 目錄")
        }),
        ("多出未宣告的 profile", |root| {
            std::fs::write(root.join("assets/profiles/extra.yaml"), b"profile: extra\n")
                .expect("新增 profile")
        }),
    ];
    for (label, tamper) in cases {
        let tmp = tempfile::tempdir().expect("暫存目錄");
        let fx = write_retired_bundle(tmp.path(), RETIRED_VERSION, &[]);
        let m = parse_manifest(&fx.manifest).expect(RETIRED_PARSE);
        let clean = pairing_item(&m, tmp.path(), RETIRED_VERSION, Some(RETIRED_VERSION));
        assert_eq!(
            str_list(clean.get("mismatches")),
            Vec::<String>::new(),
            "{label}：竄改前必須全綠"
        );

        tamper(tmp.path());
        let item = pairing_item(&m, tmp.path(), RETIRED_VERSION, Some(RETIRED_VERSION));
        assert_eq!(
            str_list(item.get("mismatches")),
            ["profiles_sha256"],
            "{label}：差異只應有 profiles 實檔摘要"
        );
        assert!(!as_bool(&item, "ok"), "{label}：必須 ok:false");
        assert_eq!(as_str(&item, "detail"), "profiles_sha256", "{label}");
    }
}

// ---------------------------------------------------------------- T-16 doctor（D2 (a)）

#[test]
fn doctor_retired_manifest_checks() {
    // 基準：現行未退役 bundle 的 doctor 項目名稱與順序。
    let baseline = TestEnv::posix().with_doctor_bundle("3.12.7");
    let (rc, out, _) = baseline.run(&["doctor"]);
    assert_eq!(rc, 0);
    let baseline_names = check_names(&json(&out));
    assert_eq!(
        baseline_names.len(),
        21,
        "Linux doctor 為 20 項＋version_pairing"
    );

    let t = TestEnv::posix();
    write_retired_bundle(&t.bundle_dir(), sw_cli::CLI_VERSION, &[]);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    assert_eq!(
        check_names(&doc),
        baseline_names,
        "退役 manifest 下項目名稱、數量、順序不變"
    );
    for name in ["python", "pyyaml"] {
        let check = find_check(&doc, name);
        assert!(
            as_bool(&check, "ok"),
            "{name} 在退役 manifest 下必須 ok:true：{check:?}"
        );
        assert!(
            as_bool(&check, "advisory"),
            "{name} 在退役 manifest 下必須 advisory:true：{check:?}"
        );
        assert_eq!(as_str(&check, "detail"), "python daemon retired");
        assert_eq!(as_str(&check, "fix"), "");
    }
    let calls = t.calls();
    assert!(
        !calls.iter().any(|argv| argv
            .iter()
            .any(|arg| arg == PY_VERSION_CODE || arg == PYYAML_CODE)),
        "退役 manifest 下不得執行 Python runtime 查詢：{calls:?}"
    );
    // validate_manifest 接受 Stage 3 形狀：daemon 未啟動時只有 daemon_unreachable。
    let pairing = find_check(&doc, "version_pairing");
    assert_eq!(str_list(pairing.get("mismatches")), ["daemon_unreachable"]);

    // daemon 回報同版本 → version_pairing ok、無差異。
    let ep = t.default_socket();
    let line = format!(r#"{{"ok":true,"version":"{}"}}"#, sw_cli::CLI_VERSION);
    let t = t.with_rpc_ok(&ep, "health.status", &line);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let pairing = find_check(&json(&out), "version_pairing");
    assert!(
        as_bool(&pairing, "ok"),
        "退役 bundle 的 version_pairing 必須 ok：{pairing:?}"
    );
    assert_eq!(as_str(&pairing, "detail"), "ok");
    assert_eq!(str_list(pairing.get("mismatches")), Vec::<String>::new());

    // 「Stage 3＋delegate」不是合法退役形狀：validate_manifest 拒絕，python 不得降級為 advisory。
    let bad = TestEnv::posix();
    let delegate = format!(
        r#"{{"entry":["py/bin/python3","-I","-B","-m","sw_core.cli"],"tree_sha256":"{}"}}"#,
        "0".repeat(64)
    );
    write_retired_bundle(
        &bad.bundle_dir(),
        sw_cli::CLI_VERSION,
        &[("python_cli_delegate", delegate.as_str())],
    );
    let (rc, out, _) = bad.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    assert_eq!(check_names(&doc), baseline_names);
    let pairing = find_check(&doc, "version_pairing");
    assert!(!as_bool(&pairing, "ok"));
    assert!(
        as_str(&pairing, "detail").starts_with("invalid release manifest: "),
        "Stage 3＋delegate 必須被 validate_manifest 拒絕：{pairing:?}"
    );
    assert_eq!(str_list(pairing.get("mismatches")), Vec::<String>::new());
    let python = find_check(&doc, "python");
    assert!(
        !as_bool(&python, "ok"),
        "不一致的退役 manifest 不得讓 python 通過：{python:?}"
    );
    assert!(
        !as_bool(&python, "advisory"),
        "不一致的退役 manifest 不得降級為 advisory：{python:?}"
    );
}
