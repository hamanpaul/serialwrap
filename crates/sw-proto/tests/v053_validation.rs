//! 純記憶體替身驗證設定錯誤與 release 安全邊界；不存取主機服務。
use std::cell::RefCell;
use sw_proto::config_types::{self as config, ConfigError, ProfileFs, RuntimeConfig};
use sw_proto::pycompat::{self as pc, PyOsError};
use sw_proto::pyjson::{self as pj, PyDict, PyInt, PyValue as V};
use sw_proto::pypath::PathFlavor;
use sw_proto::release_manifest::{self as manifest, ManifestError};

struct MemoryFs {
    data: Vec<u8>,
    calls: RefCell<Vec<String>>,
}

impl ProfileFs for MemoryFs {
    fn flavor(&self) -> PathFlavor {
        PathFlavor::Posix
    }
    fn is_dir(&self, path: &str) -> bool {
        assert_eq!(path, "/fixture");
        true
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, PyOsError> {
        self.calls.borrow_mut().push(format!("list:{path}"));
        Ok(vec!["profiles.yaml".into(), "ignored.txt".into()])
    }
    fn read_bytes(&self, path: &str) -> Result<Vec<u8>, PyOsError> {
        self.calls.borrow_mut().push(format!("read:{path}"));
        Ok(self.data.clone())
    }
    fn expanduser(&self, path: &str) -> String {
        path.to_string()
    }
}

fn profiles(text: &str) -> Result<config::LoadResult, ConfigError> {
    let fs = MemoryFs {
        data: text.as_bytes().to_vec(),
        calls: RefCell::new(Vec::new()),
    };
    let result = config::load_profiles("/fixture", &fs);
    assert_eq!(
        *fs.calls.borrow(),
        ["list:/fixture", "read:/fixture/profiles.yaml"]
    );
    result
}

#[test]
fn config_numeric_and_binary_coercions_preserve_defaults() {
    for (input, baud, timeout) in [
        ("true", PyInt::Small(1), 1.0),
        ("false", PyInt::Small(0), 0.0),
        ("1.75", PyInt::Small(1), 1.75),
        ("!!binary MTI=", PyInt::Small(12), 12.0),
        ("!!binary /w==", PyInt::Small(115200), 10.0),
        ("!!binary YmFk", PyInt::Small(115200), 10.0),
        ("'bad'", PyInt::Small(115200), 10.0),
        ("1.0e+50", PyInt::Big(format!("{:.0}", 1e50_f64)), 1e50),
        (
            "340282366920938463463374607431768211456",
            PyInt::Big("340282366920938463463374607431768211456".into()),
            340282366920938463463374607431768211456_f64,
        ),
    ] {
        let result = profiles(&format!(
            "profiles:\n  p:\n    timeout_s: {input}\n    uart:\n      baud: {input}\n"
        ))
        .unwrap();
        assert_eq!(result.templates.len(), 1);
        assert_eq!(result.templates[0].uart.baud, baud, "{input}");
        assert_eq!(result.templates[0].timeout_s, timeout, "{input}");
    }
    for input in [".nan", ".inf", "-.inf"] {
        let result = profiles(&format!(
            "profiles:\n  p:\n    uart:\n      baud: {input}\n"
        ))
        .unwrap();
        assert_eq!(result.templates[0].uart.baud, PyInt::Small(115200));
    }
}

#[test]
fn config_unlock_idle_rejects_nonfinite_and_nonpositive_values() {
    for input in [
        "true",
        "false",
        "0",
        "-1",
        ".nan",
        ".inf",
        "1".repeat(400).as_str(),
        "'bad'",
        "'0'",
        "!!binary /w==",
        "!!binary MA==",
        "!!binary YmFk",
        "[]",
        "{}",
    ] {
        let text = format!("profiles:\n  p:\n    console_unlock_idle_s: {input}\n");
        let error = profiles(&text).unwrap_err();
        assert_eq!(
            error.to_string(),
            "ValueError: console_unlock_idle_s 必須是有限正數",
            "{input}"
        );
        assert!(matches!(error, ConfigError::Value(_)));
    }
    for (input, expected) in [
        ("'1.25'", 1.25),
        ("!!binary Mi41", 2.5),
        ("2", 2.0),
        ("null", 5.0),
    ] {
        let result = profiles(&format!(
            "profiles:\n  p:\n    console_unlock_idle_s: {input}\n"
        ))
        .unwrap();
        assert_eq!(
            result.templates[0].console_unlock_idle_s, expected,
            "{input}"
        );
    }
}

#[test]
fn config_big_act_no_borrows_across_zeroes_and_target_validates_limits() {
    for (number, com) in [
        (
            "10000000000000000000000000000000000000000",
            "COM9999999999999999999999999999999999999999",
        ),
        (
            "10000000000000000000000000000000000000001",
            "COM10000000000000000000000000000000000000000",
        ),
        ("-10000000000000000000000000000000000000000", "COM0"),
    ] {
        let result = profiles(&format!("profiles:\n  p: {{}}\ntargets:\n  - act_no: {number}\n    device_by_id: fixture-device\n")).unwrap();
        assert_eq!(result.profiles.len(), 1);
        assert_eq!(result.profiles[0].com, com);
        assert_eq!(result.profiles[0].alias, format!("p+{number}"));
    }
    for value in [
        "false",
        "0",
        "-1",
        "1.5",
        "'2'",
        "-10000000000000000000000000000000000000000",
    ] {
        let error = profiles(&format!("profiles:\n  p: {{}}\ntargets:\n  - device_by_id: fixture-device\n    max_console_line_chars: {value}\n")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "ValueError: max_console_line_chars 必須是正整數或 null"
        );
    }
    let result = profiles("profiles:\n  p: {}\ntargets:\n  - device_by_id: fixture-device\n    console_unlock_idle_s: 2.5\n").unwrap();
    assert_eq!(result.profiles[0].template.console_unlock_idle_s, 2.5);
    assert_eq!(
        profiles("targets: [null, {profile: absent}]")
            .unwrap()
            .profiles,
        vec![]
    );
}

#[test]
fn config_error_sources_keep_class_and_display() {
    let yaml = sw_proto::yaml11::YamlError {
        message: "bad".into(),
        position: Some((2, 3)),
    };
    let converted = ConfigError::from(yaml.clone());
    assert!(matches!(converted, ConfigError::Yaml(ref actual) if actual == &yaml));
    assert_eq!(converted.to_string(), "YamlError: bad (line 2, column 3)");
    let decode = pc::decode_utf8_strict(&[255]).unwrap_err();
    let converted = ConfigError::from(decode.clone());
    assert!(matches!(converted, ConfigError::Decode(ref actual) if actual == &decode));
    assert_eq!(converted.to_string(), format!("DecodeError: {decode}"));
    let os = PyOsError {
        errno: Some(13),
        winerror: None,
        strerror: Some("denied".into()),
        filename: None,
        plain: None,
    };
    assert_eq!(
        ConfigError::from(os).to_string(),
        "OSError: [Errno 13] denied"
    );
    let fs = MemoryFs {
        data: vec![255],
        calls: RefCell::new(Vec::new()),
    };
    assert!(matches!(
        config::load_profiles("/fixture", &fs),
        Err(ConfigError::Decode(_))
    ));
    assert!(
        RuntimeConfig::from_text(Some("windows: {test_device_allowlist: [COM20, 22]}"))
            .unwrap()
            .windows_test_device_allowlist()
            .is_err()
    );
}

#[test]
fn runtime_paths_and_uart_defaults_are_explicit_values() {
    let mut runtime = RuntimeConfig::from_text(None).unwrap();
    runtime.set_wal_dir("fixture/wal");
    runtime.set_wal_dir("fixture/updated");
    assert_eq!(
        runtime.wal_dir(),
        Some(&sw_proto::yaml11::YValue::Str("fixture/updated".into()))
    );
    assert_eq!(runtime.to_yaml(), "wal_dir: fixture/updated\n");
    assert_eq!(
        RuntimeConfig::from_text(Some("windows: false"))
            .unwrap()
            .windows_exclude_coms(),
        Vec::<String>::new()
    );
    let uart = config::UartProfile::default();
    assert_eq!(uart.baud, PyInt::Small(115200));
    assert_eq!(uart.data_bits, PyInt::Small(8));
    assert_eq!(uart.parity, "N");
    assert_eq!(uart.stop_bits, PyInt::Small(1));
    assert_eq!(uart.flow_control, "none");
    assert!(!uart.xonxoff);
    for (key, name, payload) in [
        (config::TimeoutRecoveryKey::CtrlC, "CTRL_C", &[3_u8][..]),
        (config::TimeoutRecoveryKey::CtrlD, "CTRL_D", &[4_u8][..]),
    ] {
        assert_eq!(key.name(), name);
        assert_eq!(key.payload(), payload);
    }
    assert!(profiles("profiles: {p: {}}").unwrap().templates[0].command_capable());
    assert!(!profiles("profiles: {p: {ready_probe: ''}}")
        .unwrap()
        .templates[0]
        .command_capable());
}

#[test]
fn manifest_optional_accessors_preserve_values_and_absence() {
    let mut root = pj::loads(include_str!("fixtures/stage3_retired_rust.json")).unwrap();
    set(
        &mut root,
        &["components", "daemon", "state_schema"],
        "fixture-v1".into(),
    );
    let mut parsed = manifest::parse_manifest(&pj::dumps(&root, &pj::CLI_STDOUT)).unwrap();
    assert_eq!(parsed.state_schema(), Some("fixture-v1"));
    assert_eq!(parsed.code_fingerprint(), Some("bbbbbbbbbbbb"));
    let expected_hash = "9".repeat(64);
    assert_eq!(
        parsed.task_xml_template_sha256(),
        Some(expected_hash.as_str())
    );
    assert_eq!(parsed.com0com(), None);
    parsed.raw = PyDict::new();
    assert_eq!(parsed.com0com(), None);
}

fn set(value: &mut V, path: &[&str], replacement: V) {
    let V::Dict(dict) = value else {
        panic!("fixture 路徑必須是物件")
    };
    if path.len() == 1 {
        dict.insert(path[0], replacement);
    } else {
        set(dict.0.get_mut(path[0]).unwrap(), &path[1..], replacement);
    }
}

fn manifest_with_component(component: V) -> V {
    let mut root = pj::loads(include_str!("fixtures/stage3_retired_rust.json")).unwrap();
    set(&mut root, &["components", "com0com"], component);
    root
}

fn com0com() -> V {
    pj::loads(&format!(r#"{{"optional":true,"default_selected":false,"requires_elevation":true,"experimental":true,"version":"3.0.0.0","path":"optional/com0com/","sha256":"{digest}","license":"GPL-2.0","license_file":"optional/com0com/LICENSE-GPLv2.txt","source_offer_file":"optional/com0com/SOURCE.md","provenance_file":"optional/com0com/PROVENANCE.json","helper":{{"path":"bin/sw-com0com-helper.exe","sha256":"{digest}"}},"default_pair":["COM20","COM21"]}}"#, digest="a".repeat(64))).unwrap()
}

#[test]
fn manifest_com0com_validates_every_field_and_safe_relative_paths() {
    let root = manifest_with_component(com0com());
    let parsed = manifest::parse_manifest(&pj::dumps(&root, &pj::CLI_STDOUT)).unwrap();
    let component = parsed.com0com().unwrap();
    assert_eq!(component.default_pair, ("COM20".into(), "COM21".into()));
    assert_eq!(component.helper.path, "bin/sw-com0com-helper.exe");
    assert_eq!(component.sha256, "a".repeat(64));
    assert!(
        component.optional
            && component.requires_elevation
            && component.experimental
            && !component.default_selected
    );
    let invalid = [
        (vec!["optional"], V::Null),
        (vec!["experimental"], V::from("true")),
        (vec!["optional"], false.into()),
        (vec!["default_selected"], true.into()),
        (vec!["requires_elevation"], false.into()),
        (vec!["version"], "4.0".into()),
        (vec!["path"], "../com0com/".into()),
        (vec!["sha256"], "A".repeat(64).into()),
        (vec!["helper", "sha256"], "bad".into()),
        (vec!["license"], "MIT".into()),
        (vec!["license_file"], "../LICENSE".into()),
        (vec!["source_offer_file"], "/SOURCE.md".into()),
        (vec!["provenance_file"], "../PROVENANCE.json".into()),
        (vec!["helper", "path"], "../helper".into()),
        (vec!["helper"], V::Null),
        (vec!["default_pair"], pj::loads(r#"["COM20",20]"#).unwrap()),
        (vec!["default_pair"], pj::loads(r#"["COM20"]"#).unwrap()),
        (
            vec!["default_pair"],
            pj::loads(r#"["COM20","COM20"]"#).unwrap(),
        ),
        (
            vec!["default_pair"],
            pj::loads(r#"["COM","COM21"]"#).unwrap(),
        ),
        (
            vec!["default_pair"],
            pj::loads(r#"["com20","COM21"]"#).unwrap(),
        ),
        (
            vec!["default_pair"],
            pj::loads(r#"["COM2x","COM21"]"#).unwrap(),
        ),
        (vec!["version"], "".into()),
    ];
    for (path, value) in invalid {
        let mut component = com0com();
        set(&mut component, &path, value);
        let error = manifest::parse_manifest(&pj::dumps(
            &manifest_with_component(component),
            &pj::CLI_STDOUT,
        ))
        .unwrap_err();
        assert!(
            matches!(error, ManifestError::Schema(_)),
            "{path:?}: {error}"
        );
        assert!(
            error.to_string().contains("components.com0com"),
            "{path:?}: {error}"
        );
    }
}

#[test]
fn manifest_structure_and_retirement_errors_remain_distinct() {
    let base = pj::loads(include_str!("fixtures/stage3_retired_rust.json")).unwrap();
    for (path, value, expected) in [
        (vec!["retirement"], V::Null, "欄位 retirement 必須為物件"),
        (
            vec!["retirement"],
            pj::loads("{}").unwrap(),
            "欄位 retirement 只能有 python_daemon 一鍵",
        ),
        (
            vec!["retirement", "python_daemon"],
            "present".into(),
            "欄位 retirement.python_daemon 必須為 removed",
        ),
        (vec!["pairing"], true.into(), "欄位 pairing 必須為物件"),
        (
            vec!["components", "com0com"],
            false.into(),
            "欄位 components.com0com 必須為物件",
        ),
        (
            vec!["dev_build"],
            "true".into(),
            "欄位 dev_build 必須為布林",
        ),
    ] {
        let mut root = base.clone();
        set(&mut root, &path, value);
        assert_eq!(
            manifest::parse_manifest(&pj::dumps(&root, &pj::CLI_STDOUT)),
            Err(ManifestError::Schema(expected.into()))
        );
    }
    for (path, value, expected) in [
        (
            vec!["stage"],
            "2".into(),
            "Python daemon 退役標記只適用於 stage \"3\"",
        ),
        (
            vec!["components", "daemon", "implementation"],
            V::Null,
            "退役 manifest 的 components.daemon.implementation 必須為 rust",
        ),
        (
            vec!["components", "python_cli_delegate"],
            V::Null,
            "退役 manifest 不得帶 components.python_cli_delegate",
        ),
        (
            vec!["components", "daemon", "entry"],
            V::Null,
            "退役 manifest 的 components.daemon 不得帶 entry／runtime／package",
        ),
    ] {
        let mut root = base.clone();
        set(&mut root, &path, value);
        assert_eq!(
            manifest::parse_manifest(&pj::dumps(&root, &pj::CLI_STDOUT)),
            Err(ManifestError::RetirementInconsistent(expected))
        );
    }
    assert_eq!(
        manifest::parse_current_release("[]"),
        Err(ManifestError::Schema("頂層必須為 JSON 物件".into()))
    );
    assert_eq!(
        manifest::parse_current_release(r#"{"bundle_version":false}"#),
        Err(ManifestError::Schema(
            "欄位 bundle_version 缺少或非字串".into()
        ))
    );
    let mut parsed = manifest::parse_manifest(&pj::dumps(&base, &pj::CLI_STDOUT)).unwrap();
    parsed.retirement = None;
    assert_eq!(
        manifest::validate_retirement(&parsed),
        Err(ManifestError::RetirementInconsistent(
            "retirement 標記與解析結果不一致"
        ))
    );
    parsed.raw = PyDict::new();
    assert_eq!(
        manifest::validate_retirement(&parsed),
        Err(ManifestError::RetirementInconsistent(
            "stage \"3\" 必須帶 Python daemon 退役標記"
        ))
    );
}
