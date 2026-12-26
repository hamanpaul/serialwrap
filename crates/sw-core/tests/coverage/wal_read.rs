//! 以逐 byte 的真正分類器輸入，核對分塊邊界、代理字元與無效 JSON 的結果。
use super::*;

fn classify(bytes: &[u8], com: Option<&str>) -> StreamClass {
    let mut parser = StreamLineClassifier::new(com);
    for byte in bytes {
        parser.feed(std::slice::from_ref(byte));
    }
    parser.finish()
}

#[test]
fn streamed_unicode_escapes_match_decoded_com_across_every_byte_boundary() {
    for (encoded, wanted) in [
        (r#"\uD83D\uDE80"#, "🚀"),
        (r#"\ud800\u0041"#, "�A"),
        (r#"\ud800\uD801\uDC00"#, "�𐐀"),
        (r#"\uDC00"#, "�"),
        (r#"\"\\\/\b\f\n\r\t"#, "\"\\/\u{8}\u{c}\n\r\t"),
    ] {
        let row = format!(r#"{{"nested":{{}},"seq":-12,"com":"{encoded}"}}"#);
        assert_eq!(
            classify(row.as_bytes(), Some(wanted)),
            StreamClass::Dict {
                seq: SeqTok::Small(-12),
                com_matches: true,
            },
            "{encoded}"
        );
        assert_eq!(
            classify(row.as_bytes(), Some("別台")),
            StreamClass::Dict {
                seq: SeqTok::Small(-12),
                com_matches: false,
            }
        );
    }
}

#[test]
fn streamed_numbers_literals_and_nested_containers_preserve_top_level_sequence() {
    for value in [
        "-Infinity",
        "0e2",
        "0.1",
        "12e-3",
        "12.5E+3",
        "[{},[],true,false,null,NaN,Infinity]",
        "{}",
    ] {
        let row = format!(r#"{{"value":{value},"seq":27,"com":"COM0"}}"#);
        assert_eq!(
            classify(row.as_bytes(), Some("COM0")),
            StreamClass::Dict {
                seq: SeqTok::Small(27),
                com_matches: true,
            },
            "{value}"
        );
    }
    for value in ["-Infinity", "0e2", "12.5E+3", "{}", "[]", "true"] {
        let row = format!(r#"{{"seq":{value},"com":"COM0"}}"#);
        assert_eq!(
            classify(row.as_bytes(), Some("COM0")),
            StreamClass::Dict {
                seq: SeqTok::NotInt,
                com_matches: true,
            },
            "{value}"
        );
    }
}

#[test]
fn malformed_streams_cannot_be_mistaken_for_complete_records() {
    for row in [
        r#"{?}"#,
        r#"{"x":{?}}"#,
        r#"{"seq":-?}"#,
        r#"{"seq":0.}"#,
        r#"{"seq":12e?}"#,
        r#"{"seq":12e+?}"#,
        r#"{"seq":12.3e?}"#,
        r#"{"seq":1,"com":"\q"}"#,
        r#"{"seq":1,"com":"\u12?4"}"#,
        r#"{"seq":1,"com":"\u12"}"#,
        r#"{"x":tru?}"#,
        "{\"com\":\"\u{1}\"}",
        r#"{"x":1,"com":"\uD800"}extra"#,
        r#"{"x":[1,]}"#,
    ] {
        assert_eq!(
            classify(row.as_bytes(), Some("COM0")),
            StreamClass::NotDict,
            "{row:?}"
        );
    }
    let mut parser = StreamLineClassifier::new(None);
    parser.feed(b"{?");
    assert!(parser.is_invalid());
    parser.step(b'}');
    assert!(parser.is_invalid(), "無效狀態不得被後續括號救回");
    assert_eq!(parser.finish(), StreamClass::NotDict);
}
