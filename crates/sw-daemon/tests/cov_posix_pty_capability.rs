//! 不依賴主機平台，核對 PTY 能力分流與可稽核的訊息。
#![cfg(feature = "test-fakes")]
mod support;

#[test]
fn missing_pty_reports_inapplicability_and_present_pty_keeps_execution() {
    let mut output = Vec::new();
    assert!(!support::posix_pty_applicable(
        "pty_case",
        false,
        &mut output
    ));
    assert_eq!(output, b"NOT_APPLICABLE pty_case: cap_missing:posix_pty\n");
    output.clear();
    assert!(support::posix_pty_applicable("pty_case", true, &mut output));
    assert!(output.is_empty());
    assert_eq!(
        support::require_posix_pty("native_case"),
        sw_pal::console_pty::native_has_pty()
    );
}
