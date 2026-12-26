//! Python oracle 的輸入、期望與重建命令見 fixtures/v053_generate.py。
use pj::{PyDict, PyValue as V};
use sw_proto::{endpoint, pycompat as pc, pyjson as pj, pyre, rpc_types::Params, yaml11};

fn equivalent(actual: &V, expected: &V) -> bool {
    match (actual, expected) {
        (V::Float(a), V::Float(b)) => a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()),
        (V::List(a), V::List(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equivalent(a, b))
        }
        (V::Dict(a), V::Dict(b)) => {
            a.0.len() == b.0.len()
                && a.0.iter().all(|(key, value)| {
                    b.get(key)
                        .is_some_and(|expected| equivalent(value, expected))
                })
        }
        _ => actual == expected,
    }
}

fn verify(prefix: &str, run: impl Fn(&V) -> V) {
    let rows = pj::loads(include_str!("fixtures/v053_oracles.json")).unwrap();
    let mut failures = Vec::new();
    let mut count = 0;
    for (index, row) in rows.as_array().unwrap().iter().enumerate() {
        if !row["op"].as_str().unwrap().starts_with(prefix) {
            continue;
        }
        count += 1;
        let got = run(row);
        // 不透過受測 serializer 比較；NaN、型別、正負零與巢狀結構各自驗證。
        if !equivalent(&got, &row["expected"]) {
            failures.push(format!(
                "列 {index} {} {:?}: 實際 {got:?}，期望 {:?}",
                row["op"].as_str().unwrap(),
                row["input"],
                row["expected"]
            ));
        }
    }
    assert!(count > 0, "未選到任何 {prefix} 案例");
    assert!(
        failures.is_empty(),
        "{} 筆不符：\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn yaml_load_constructors_and_rejections() {
    verify("yaml_load", |row| {
        match yaml11::safe_load(row["input"].as_str().unwrap()) {
            Ok(value) => yaml11::to_tagged_json(&value),
            Err(_) => pj::loads(r#"{"t":"error"}"#).unwrap(),
        }
    });
}

#[test]
fn yaml_dump_nested_collections_and_escaping() {
    verify("yaml_dump", |row| {
        let value = yaml11::safe_load(row["input"].as_str().unwrap()).unwrap();
        yaml11::emit::safe_dump(
            &value,
            row["unicode"].as_bool().unwrap(),
            row["sort"].as_bool().unwrap(),
        )
        .into()
    });
}

#[test]
fn punctuation_shlex_preserves_quotes_and_errors() {
    verify("shlex", |row| {
        match pc::shlex_split_punctuation(row["input"].as_str().unwrap()) {
            Ok(words) => V::List(words.into_iter().map(V::from).collect()),
            Err(error) => error.message.into(),
        }
    });
}

#[test]
fn fixed_calendar_formats_iso_year_and_all_directives() {
    verify("strftime", |row| {
        pc::strftime_utc(
            row["stamp"].as_i64().unwrap() * 1_000_000,
            row["input"].as_str().unwrap(),
        )
        .into()
    });
}

#[test]
fn round_extreme_digits_and_nonfinite_values_match_python() {
    verify("round", |row| {
        let value = row["input"].as_str().unwrap().parse::<f64>().unwrap();
        pj::repr_float(pc::py_round(value, row["digits"].as_i64().unwrap() as i32)).into()
    });
}

#[test]
fn regex_flags_conditionals_width_and_captures() {
    verify("regex", |row| {
        let pattern = row["input"].as_str().unwrap();
        match pyre::compile_capturing(pattern, pyre::PyFlags::default()) {
            Err(pyre::CompileError::Re(error)) => {
                assert_eq!(row["op"].as_str(), Some("regex_error"), "{pattern:?}");
                error.to_string().into()
            }
            Err(pyre::CompileError::Overflow(error)) => {
                assert_eq!(row["op"].as_str(), Some("regex_overflow"), "{pattern:?}");
                error.into()
            }
            Err(error) => format!("{error:?}").into(),
            Ok(regex) => {
                assert_eq!(row["op"].as_str(), Some("regex"), "{pattern:?}");
                let Some(hay) = row["hay"].as_str() else {
                    return "非預期的編譯成功".into();
                };
                for (pos, expected) in row["positions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .zip(row["spans"].as_array().unwrap())
                {
                    let actual = regex
                        .search_from(hay, pos.as_i64().unwrap() as usize)
                        .map(|m| V::List(vec![V::from(m.start as i64), V::from(m.end as i64)]))
                        .unwrap_or(V::Null);
                    assert_eq!(&actual, expected, "{pattern:?} {hay:?} pos={pos:?}");
                }
                match regex.search(hay) {
                    None => {
                        assert_eq!(regex.search_groups(hay), None);
                        V::Null
                    }
                    Some(found) => {
                        let (whole, groups) = regex.search_groups(hay).unwrap();
                        V::List(vec![
                            V::from(found.start as i64),
                            V::from(found.end as i64),
                            whole.into(),
                            V::List(
                                groups
                                    .into_iter()
                                    .map(|v| v.map(V::from).unwrap_or(V::Null))
                                    .collect(),
                            ),
                        ])
                    }
                }
            }
        }
    });
}

#[test]
fn endpoint_ipv6_and_bracket_validation() {
    verify("endpoint", |row| {
        match endpoint::parse_endpoint(row["input"].as_str().unwrap()) {
            Ok(endpoint::Endpoint::Tcp { host, port }) => {
                V::List(vec![host.into(), V::from(i64::from(port))])
            }
            Ok(other) => format!("{other:?}").into(),
            Err(error) => error.0.into(),
        }
    });
}

#[test]
fn rpc_numeric_coercion_rejects_wrong_types() {
    verify("rpc", |row| {
        let value = pj::loads(row["input"].as_str().unwrap()).unwrap();
        let dict = PyDict::from_pairs(vec![("v".into(), value)]);
        let params = Params::new(&dict);
        if row["op"].as_str().unwrap().starts_with("rpc_int") {
            match params.int_or("v", 7) {
                Ok(value) => V::Int(pj::PyInt::Small(value)),
                Err(error) => error.message.into(),
            }
        } else {
            match params.float_or("v", 7.0) {
                Ok(value) => V::Float(value),
                Err(error) => error.message.into(),
            }
        }
    });
}

#[test]
fn json_errors_and_ascii_dump_are_python_compatible() {
    verify("json", |row| {
        match pj::loads(row["input"].as_str().unwrap()) {
            Ok(value) => pj::dumps(
                &value,
                &pj::DumpOpts {
                    ensure_ascii: row["ascii"].as_bool().unwrap_or(true),
                    sort_keys: row["sort"].as_bool().unwrap_or(pj::CLI_STDOUT.sort_keys),
                    sep: row["indent"]
                        .as_i64()
                        .map(|n| pj::Sep::Indent(n as u8))
                        .unwrap_or(pj::CLI_STDOUT.sep),
                    ..pj::CLI_STDOUT
                },
            )
            .into(),
            Err(error) => error.to_string().into(),
        }
    });
}
