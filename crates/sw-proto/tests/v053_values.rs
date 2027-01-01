//! 錯誤字串由權威目錄逐項對照，包含 terminal 與動態原因。
use sw_proto::session_last_errors::SessionLastError as E;

#[test]
fn sha256_stream_preserves_chunk_order_and_empty_updates() {
    use sw_proto::digest::Sha256Stream;
    // Python 3.12：hashlib.sha256(b'').hexdigest()、hashlib.sha256(b'abc').hexdigest()。
    assert_eq!(
        Sha256Stream::default().hex(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let mut stream = Sha256Stream::new();
    stream.update(b"a");
    stream.update(b"");
    stream.update(b"bc");
    assert_eq!(
        stream.hex(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sw_proto::digest::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn json_dictionary_update_preserves_position_and_setdefault_keeps_null() {
    use sw_proto::pyjson::{self as p, PyDict, PyValue as V};
    let mut dictionary = PyDict::from_pairs(vec![
        ("first".into(), V::Null),
        ("second".into(), 2_i64.into()),
    ]);
    dictionary.setdefault("first", 99_i64.into());
    dictionary.setdefault("third", 3_i64.into());
    assert_eq!(dictionary["first"], V::Null);
    assert!(!dictionary.get_truthy("first"));
    assert!(!dictionary.get_truthy("absent"));
    assert!(dictionary.get_truthy("third"));
    dictionary.update(&PyDict::from_pairs(vec![
        ("second".into(), 4_i64.into()),
        ("fourth".into(), 5_i64.into()),
    ]));
    // Python：d={'first':None,'second':2}; d.setdefault('first',99); d.setdefault('third',3);
    // d.update(second=4,fourth=5); json.dumps(d,separators=(',',':'))。
    assert_eq!(
        p::dumps_dict(&dictionary, &p::RPC_WIRE),
        r#"{"first":null,"second":4,"third":3,"fourth":5}"#
    );
    let value = V::Dict(dictionary);
    assert_eq!(value.get("third"), Some(&3_i64.into()));
    assert_eq!(value.get("absent"), None);
    assert_eq!(V::Null.get("absent"), None);
    assert!(V::Null.is_null());
    assert!(!value.is_null());
    assert_eq!(value.as_array(), None);
    assert_eq!(V::from(3_i64).as_i64(), Some(3));
    assert!(V::from(true) == true);
    assert!(V::from(3_i64) == 3_i64);
}

#[test]
fn explicit_json_value_accessors_and_equality_do_not_coerce() {
    use sw_proto::pyjson::{PyDict, PyInt, PyValue as V};
    let text = V::from("abc");
    assert!(text == "abc");
    assert!(text == *"abc");
    assert!(text == String::from("abc"));
    assert!(V::from(1_i64) != "1");
    assert!(V::from(1_i64) != *"1");
    assert!(V::from(1_i64) != String::from("1"));
    assert!(V::from("true") != true);
    assert!(V::from("1") != 1_i64);
    assert_eq!(V::Null.as_bool(), None);
    assert_eq!(text.as_i64(), None);
    assert_eq!(text["missing"], V::Null);
    assert_eq!(text[1], V::Null);
    assert_eq!(V::List(vec![text.clone()])[2], V::Null);
    assert_eq!(
        V::Int(PyInt::Big("340282366920938463463374607431768211456".into())).as_i64(),
        None
    );
    assert!(!sw_proto::pycompat::py_truthy(&V::Int(PyInt::Big(
        "0".into()
    ))));
    let dict = PyDict::from_pairs(vec![("k".into(), 1_i64.into()), ("k".into(), text.clone())]);
    assert_eq!(dict.0.len(), 1);
    assert_eq!(dict["k"], text);
}

#[test]
fn pycompat_ansi_truncation_and_extreme_rounding_are_deterministic() {
    use sw_proto::pycompat as pc;
    for (input, expected) in [
        ("a\x1b", "a\x1b"),
        ("a\x1b]title\x1b\\b", "atitleb"),
        ("a\x1b[31mb", "ab"),
        ("a\x1b[", "a\x1b["),
    ] {
        assert_eq!(pc::strip_ansi(input), expected);
    }
    assert!(pc::py_round(f64::NAN, 0).is_nan());
    assert_eq!(pc::py_round(f64::INFINITY, 0), f64::INFINITY);
    assert_eq!(pc::py_round(1.25, 309), 1.25);
    assert_eq!(pc::py_round(-1.25, -309).to_bits(), (-0.0_f64).to_bits());
    assert!(!pc::coerce_rpc_bool(&sw_proto::pyjson::PyValue::Null));
    assert!(pc::coerce_rpc_bool(&sw_proto::pyjson::PyValue::from(1.25)));
}

#[test]
fn yaml_python_str_and_truthiness_cover_all_value_kinds() {
    use sw_proto::pyjson::PyInt;
    use sw_proto::yaml11::{self as y, YMap, YValue as V};
    let cases = [
        (
            V::Binary(b"'\"\\\t\n\r".to_vec()),
            "b'\\'\"\\\\\\t\\n\\r'",
            true,
        ),
        (V::Binary(vec![]), "b''", false),
        (
            V::Int(PyInt::Big("340282366920938463463374607431768211456".into())),
            "340282366920938463463374607431768211456",
            true,
        ),
        (V::Float(1.5), "1.5", true),
        (V::Bool(true), "True", true),
        (V::Bool(false), "False", false),
        (
            V::Timestamp {
                py_str: "2000-01-01".into(),
            },
            "2000-01-01",
            true,
        ),
        (V::Seq(vec![V::Null, V::Bool(false)]), "[None, False]", true),
        (
            V::Map(YMap(vec![(V::Str("k".into()), V::Binary(b"x".to_vec()))])),
            "{'k': b'x'}",
            true,
        ),
        (V::Map(YMap(vec![])), "{}", false),
        (V::Set(vec![]), "set()", false),
        (V::Set(vec![V::Int(PyInt::Small(1))]), "{1}", true),
    ];
    for (value, expected, truthy) in cases {
        assert_eq!(y::py_str_of(&value), expected);
        assert_eq!(y::py_truthy_of(&value), truthy);
    }
}

#[test]
fn shared_regex_equality_uses_pattern_and_unknown_method_keeps_name() {
    use sw_proto::{pyre::SharedRegex, rpc_types::Method};
    let a = SharedRegex::new("a");
    let b = SharedRegex::compiled_now("a");
    assert_eq!(a, b);
    assert_ne!(a, SharedRegex::new("b"));
    assert_eq!(Method::parse("future.method").as_str(), "future.method");
    let owned = String::from("a");
    for value in [
        SharedRegex::from(owned.clone()),
        SharedRegex::from(owned.as_str()),
        SharedRegex::from(&owned),
    ] {
        assert_eq!(value.pattern(), "a");
        assert_eq!(&*value, "a");
        assert_eq!(format!("{value:?}"), "\"a\"");
        assert!(value.valid_completion());
        let first = value.shared().unwrap();
        let second = value.clone().shared().unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        let mut matcher = first.line_matcher().unwrap();
        assert_eq!(matcher.position(), 0);
        assert!(matcher.extend("a").any);
        assert_eq!(matcher.position(), 1);
    }
    assert!(sw_proto::pyre::valid_completion_regex_strict(None));
    assert!(!sw_proto::pyre::valid_completion_regex_strict(Some(
        &"".into()
    )));
    assert!(sw_proto::pyre::valid_completion_regex_strict(Some(
        &"a".into()
    )));
}

#[test]
fn session_last_errors_preserve_variant_spelling_and_terminal() {
    let cases = [
        (
            "ATTACH_FAILED:reason:detail",
            E::AttachFailed("reason:detail".into()),
            false,
        ),
        ("BCM_PROMPT_TIMEOUT", E::BcmPromptTimeout, false),
        ("BOOTLOADER_STUCK", E::BootloaderStuck, false),
        (
            "BRIDGE_DOWN:reason:detail",
            E::BridgeDown("reason:detail".into()),
            false,
        ),
        ("CLEARED", E::Cleared, false),
        (
            "CONSOLE_UNLOCK_BOOTLOADER",
            E::ConsoleUnlockBootloader,
            true,
        ),
        (
            "CONSOLE_UNLOCK_IDLE_TIMEOUT",
            E::ConsoleUnlockIdleTimeout,
            true,
        ),
        (
            "CONSOLE_UNLOCK_PROMPT_TIMEOUT",
            E::ConsoleUnlockPromptTimeout,
            false,
        ),
        ("CREDENTIALS_UNRESOLVED", E::CredentialsUnresolved, true),
        ("DEVICE_NOT_FOUND", E::DeviceNotFound, false),
        ("DEVICE_REBOUND_REQUIRED", E::DeviceReboundRequired, false),
        ("DEVICE_REMOVED", E::DeviceRemoved, false),
        (
            "DEVICE_REMOVED_DURING_ATTACH",
            E::DeviceRemovedDuringAttach,
            false,
        ),
        ("LOGIN_PROMPT_TIMEOUT", E::LoginPromptTimeout, false),
        ("LOGIN_REQUIRED", E::LoginRequired, true),
        ("LOGIN_USER_REQUIRED", E::LoginUserRequired, true),
        ("PASS_ENV_MISSING", E::PassEnvMissing, true),
        ("PASS_ENV_REQUIRED", E::PassEnvRequired, true),
        ("POST_LOGIN_CMD_TIMEOUT", E::PostLoginCmdTimeout, false),
        ("PROMPT_TIMEOUT", E::PromptTimeout, false),
        ("PROMPT_UNAVAILABLE", E::PromptUnavailable, false),
        ("PRPL_PROMPT_TIMEOUT", E::PrplPromptTimeout, false),
        ("READY_NONCE_TIMEOUT", E::ReadyNonceTimeout, false),
        ("READY_PROMPT_TIMEOUT", E::ReadyPromptTimeout, false),
        ("REBOOTING", E::Rebooting, true),
        ("REBOUND", E::Rebound, false),
        ("RECOVERY_ERROR", E::RecoveryError, true),
        ("RECOVERY_TIMEOUT", E::RecoveryTimeout, true),
        ("RELEASED", E::Released, true),
        (
            "REPROBE_FAILED:reason:detail",
            E::ReprobeFailed("reason:detail".into()),
            true,
        ),
        ("RX_FLOOD", E::RxFlood, false),
        ("SHELL_PROMPT_TIMEOUT", E::ShellPromptTimeout, false),
        ("TRANSPORT_STALL", E::TransportStall, false),
        ("USER_ENV_MISSING", E::UserEnvMissing, true),
    ];
    for (spelling, variant, terminal) in cases {
        assert_eq!(E::parse(spelling), Some(variant.clone()));
        assert_eq!(variant.as_string(), spelling);
        assert_eq!(variant.is_terminal(), terminal, "{spelling}");
    }
    for invalid in [
        "",
        "UNKNOWN",
        "CLEARED:reason",
        "cleared",
        "ATTACH_FAILED:",
        "BRIDGE_DOWN:",
        "REPROBE_FAILED:",
        "UNKNOWN:reason",
    ] {
        assert_eq!(E::parse(invalid), None, "{invalid}");
    }
}
