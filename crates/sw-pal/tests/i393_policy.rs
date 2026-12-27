//! issue 393：O2、O6、O7、O8 的平台無關策略。
use sw_pal::console_com0com::{classify_write, WriteDisposition};
use sw_pal::traits::{PalError, PalErrorKind};

#[test]
fn o2_o6_write_completion_classification() {
    assert_eq!(classify_write(&Ok(0)), WriteDisposition::DropDisplay);
    assert_eq!(classify_write(&Ok(7)), WriteDisposition::Progress(7));
    assert_eq!(classify_write(&Err(PalError::plain(PalErrorKind::TimedOut, "timeout"))), WriteDisposition::DropDisplay);
    assert_eq!(classify_write(&Err(PalError::plain(PalErrorKind::Io, "removed"))), WriteDisposition::Remove);
    assert_eq!(classify_write(&Err(PalError::plain(PalErrorKind::AccessDenied, "denied"))), WriteDisposition::Remove);
}

#[test]
fn o7_setupc_failure_keeps_stdout_and_stderr() {
    let error = sw_pal::com0com::setupc_result(false, 1, b"COM22 is logged as in use", b"install failed").unwrap_err();
    assert!(error.py_message.contains("COM22 is logged as in use"));
    assert!(error.py_message.contains("install failed"));
    assert_eq!(sw_pal::com0com::setupc_result(true, 0, b"ok", b""), Ok("ok".into()));
}

#[test]
fn o8_friendly_names_are_validated_and_failed_updates_only_warn() {
    let pair = sw_pal::com0com::PairInfo { index: 0, a_name: "COM22".into(), b_name: "COM23".into() };
    let mut changes = Vec::new();
    let warnings = sw_pal::com0com::set_friendly_names_with(&pair, "COM3", &mut |port, name| {
        changes.push((port.to_string(), name.to_string()));
        Err(PalError::plain(PalErrorKind::AccessDenied, "需系統管理員"))
    }).unwrap();
    assert_eq!(changes, [("COM22".into(), "c0c-COM3".into()), ("COM23".into(), "c0c-swrap-COM22-COM3".into())]);
    assert_eq!(warnings.len(), 2);
    assert!(sw_pal::com0com::set_friendly_names_with(&pair, "COM3/invalid", &mut |_, _| panic!("無效埠不得寫入")).is_err());
}
