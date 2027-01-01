//! 登入錯誤、回放佇列與事件日誌的邊界；只用記憶體替身和測試暫存目錄。
use crate::deferred::{ClassifiedReplay, DeferredBuffer, OrphanDrop, OrphanMark, Replay};
use crate::human_console::human_tx::{BacklogItem, BacklogKind, HumanLane, HumanTxTag};
use crate::tx_writer::{SecretTx, TxClass};
use sw_proto::pyjson::PyValue;

#[test]
fn login_detail_filters_codes_cleans_terminal_and_counts_unicode_characters() {
    use crate::login_fsm::login_error_detail;
    use crate::uart_bridge::RxShared;
    let rx = RxShared::new(4096, 0);
    assert_eq!(login_error_detail(&rx, "LOGIN_REQUIRED"), None);
    rx.append(b"\x1b[31m\x1b[0m", 0, 0, 1);
    assert_eq!(login_error_detail(&rx, "LOGIN_REQUIRED"), None);
    let text = format!("{}\x1b[31m末尾\x1b[0m", "漢".repeat(350));
    rx.append(text.as_bytes(), 0, 0, 2);
    assert_eq!(login_error_detail(&rx, "DEVICE_REMOVED"), None);
    assert_eq!(
        login_error_detail(&rx, "READY_NONCE_TIMEOUT"),
        Some(format!("{}末尾", "漢".repeat(298)))
    );
}

#[test]
fn removing_one_clients_replays_preserves_raw_input_other_client_and_capacity() {
    let mut lane = HumanLane::default();
    let rows = [
        ("a", BacklogKind::Input, b"raw".as_slice()),
        ("a", BacklogKind::Replay { hold: 8 }, b"first".as_slice()),
        ("b", BacklogKind::Replay { hold: 9 }, b"other".as_slice()),
        ("a", BacklogKind::Replay { hold: 8 }, b"last".as_slice()),
    ];
    for (seq, (client, kind, bytes)) in rows.into_iter().enumerate() {
        lane.push_backlog(BacklogItem {
            tag: HumanTxTag::new_for_test(
                seq as u64,
                client,
                1,
                0,
                TxClass::HumanReplay,
                bytes.len(),
            ),
            payload: bytes.to_vec(),
            kind,
        })
        .unwrap();
    }
    let removed = lane.remove_replays_for_client("a");
    assert_eq!(
        removed
            .iter()
            .map(|item| (&item.payload, &item.kind))
            .collect::<Vec<_>>(),
        vec![
            (&b"first".to_vec(), &BacklogKind::Replay { hold: 8 }),
            (&b"last".to_vec(), &BacklogKind::Replay { hold: 8 })
        ]
    );
    assert!(lane.remove_replays_for_client("a").is_empty());
    let first = lane.pop_front().unwrap();
    assert_eq!(
        (
            first.tag.client_id.as_str(),
            first.payload.as_slice(),
            first.kind
        ),
        ("a", b"raw".as_slice(), BacklogKind::Input)
    );
    let second = lane.pop_front().unwrap();
    assert_eq!(
        (second.tag.client_id.as_str(), second.payload.as_slice()),
        ("b", b"other".as_slice())
    );
    assert!(lane.pop_front().is_none());
    let bytes = vec![b'x'; sw_proto::constants::HUMAN_TX_BACKLOG_MAX_BYTES];
    lane.push_backlog(BacklogItem {
        tag: HumanTxTag::new_for_test(100, "new", 1, 0, TxClass::HumanRaw, bytes.len()),
        payload: bytes.clone(),
        kind: BacklogKind::Input,
    })
    .unwrap();
    assert_eq!(
        lane.pop_front().unwrap().payload,
        bytes,
        "移除項目必須同步歸還容量"
    );
}

fn classified(
    client: &str,
    lifetime: u64,
    bytes: &[u8],
    mark: Option<OrphanMark>,
    secret: Option<SecretTx>,
) -> ClassifiedReplay {
    ClassifiedReplay {
        replay: Replay {
            client_id: client.into(),
            client_lifetime: lifetime,
            source: format!("human:{client}"),
            bytes: bytes.to_vec(),
        },
        orphan: mark,
        secret_tx: secret,
    }
}

fn drops(dropped: Vec<(OrphanDrop, &'static str)>) -> Vec<(String, u64, usize, &'static str)> {
    dropped.into_iter().map(|(drop, reason)| (drop.client_id, drop.input_epoch, drop.bytes, reason)).collect()
}

#[test]
fn classified_restore_replaces_old_lifetime_merges_orphans_and_preserves_secret_spans() {
    let mut buffer = DeferredBuffer::new(64);
    let secret = SecretTx {
        meta_len: Some(2),
        ..SecretTx::default()
    };
    buffer.append_with_secret("a", 2, 7, 7, b"tail", Some(secret.clone()));
    buffer.append("keep", 1, 7, 7, b"K");
    let mark = OrphanMark {
        at: 20,
        conn_epoch: Some(3),
        line_console: false,
    };
    let items = vec![
        (classified("stale", 1, b"discard", None, None), 6),
        (classified("a", 1, b"old", None, None), 7),
        (classified("a", 2, b"new", None, Some(secret.clone())), 7),
        (classified("orphan", 1, b"one", Some(mark), None), 7),
        (
            classified(
                "orphan",
                1,
                b"two",
                Some(OrphanMark { at: 10, ..mark }),
                None,
            ),
            7,
        ),
    ];
    assert_eq!(
        drops(buffer.restore_classified_front(items, 7)),
        [("stale".to_string(), 6, 7, "stale_epoch"), ("a".to_string(), 7, 3, "unknown_client")]
    );
    assert_eq!(buffer.total_bytes(), 14);
    let restored = buffer.take_classified_replay(7, &|_, _| true);
    assert_eq!(restored.len(), 3);
    assert_eq!(restored[0].replay.bytes, b"newtail");
    assert_eq!(restored[0].secret_tx, Some(secret));
    assert_eq!(restored[1].replay.bytes, b"onetwo");
    assert_eq!(restored[1].orphan, Some(OrphanMark { at: 10, ..mark }));
    assert_eq!(restored[2].replay.bytes, b"K");
    assert_eq!(buffer.total_bytes(), 0);
}

#[test]
fn classified_restore_keeps_earliest_existing_orphan_and_discards_whole_overflow() {
    let mark = OrphanMark {
        at: 5,
        conn_epoch: Some(3),
        line_console: true,
    };
    let mut buffer = DeferredBuffer::new(8);
    assert_eq!(
        buffer.restore_classified_front(vec![(classified("a", 1, b"old", Some(mark), None), 4)], 4),
        []
    );
    assert_eq!(
        buffer.restore_classified_front(
            vec![(
                classified("a", 1, b"new", Some(OrphanMark { at: 9, ..mark }), None),
                4
            )],
            4
        ),
        []
    );
    let rows = buffer.take_classified_replay(4, &|_, _| false);
    assert_eq!(rows[0].replay.bytes, b"newold");
    assert_eq!(rows[0].orphan, Some(mark));
    buffer.append("a", 1, 4, 4, b"old");
    assert_eq!(
        drops(buffer.restore_classified_front(vec![(classified("a", 2, b"replacement", None, None), 4)], 4)),
        [("a".to_string(), 4, 3, "unknown_client"), ("a".to_string(), 4, 11, "deferred_overflow")]
    );
    assert_eq!(buffer.total_bytes(), 0);
}

/// 同一次連線再次變成孤兒輸入：接在前一批後面（位置與離線時刻照前一批、密碼範圍不變）；合計超過上限時丟新的一批並回報。
#[test]
fn second_orphan_batch_of_one_connection_follows_the_first() {
    let mark = OrphanMark { at: 5, conn_epoch: Some(3), line_console: false };
    let secret = SecretTx { meta_len: Some(2), ..SecretTx::default() };
    let mut buffer = DeferredBuffer::new(10);
    buffer.append("a", 1, 4, 4, b"one\r");
    buffer.append("b", 1, 4, 4, b"B");
    buffer.orphan_client("a", mark).expect("第一批");
    buffer.append_with_secret("a", 1, 4, 4, b"two\rx", Some(secret.clone()));
    let late = OrphanMark { at: 9, line_console: true, ..mark };
    let split = buffer.orphan_client("a", late).expect("第二批");
    assert_eq!((split.kept, split.fragment, split.overflow), (4, 1, 0));
    buffer.append("a", 1, 4, 4, b"abc\r");
    let split = buffer.orphan_client("a", late).expect("第三批");
    assert_eq!((split.kept, split.fragment, split.overflow), (0, 0, 4));
    let rows = buffer.take_classified_replay(4, &|client, _| client == "b");
    let rows: Vec<_> = rows.into_iter().map(|row| (row.replay.bytes, row.secret_tx, row.orphan)).collect();
    let both = Some(OrphanMark { at: 5, ..late });
    assert_eq!(
        rows,
        [(b"one\r".to_vec(), None, both), (b"two\r".to_vec(), Some(secret), both), (b"B".to_vec(), None, None)]
    );
}

#[test]
fn event_tail_propagates_read_and_recursion_errors_and_skips_only_bad_json() {
    use crate::event_engine::event_log::EventLogger;
    use sw_pal::fakes::FakeClock;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.ndjson");
    let logger = EventLogger::new(path.clone(), sw_pal::native().fs, FakeClock::new()).unwrap();
    assert!(logger.tail(None, None, None, None).unwrap().is_empty());
    std::fs::write(&path, b"bad JSON\n{\"marker\":\"kept\"}\n").unwrap();
    let rows = logger.tail(None, None, None, None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("marker").and_then(PyValue::as_str),
        Some("kept")
    );
    std::fs::write(
        &path,
        format!(
            "{}0{}",
            "[".repeat(sw_proto::pyjson::JSON_MAX_DEPTH + 1),
            "]".repeat(sw_proto::pyjson::JSON_MAX_DEPTH + 1)
        ),
    )
    .unwrap();
    assert_eq!(
        logger.tail(None, None, None, None).unwrap_err().message,
        "maximum recursion depth exceeded"
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let error = logger.tail(None, None, None, None).unwrap_err();
    assert!(error
        .message
        .ends_with(&sw_proto::pyfmt::py_repr_str(&path.to_string_lossy())));
    assert!(error.message.contains(": "), "讀檔錯誤必須包含原因與檔案");
}
