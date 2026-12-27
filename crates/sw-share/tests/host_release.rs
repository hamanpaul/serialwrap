//! issue 414 W5：測試用的位置覆寫會略過隧道程式的釘定摘要，不得出現在不帶 `test-fakes` 的執行檔。
#![cfg(not(feature = "test-fakes"))]

// 守門只看 feature，與平台無關；交叉編譯的測試檔在 Windows 執行時讀不到建置端的執行檔路徑。
#[cfg(all(test, unix))]
#[test]
fn shipped_supervisor_cannot_be_redirected_to_a_test_site() {
    let binary = std::fs::read(env!("CARGO_BIN_EXE_serialwrap-share")).unwrap();
    let contains = |text: &str| binary.windows(text.len()).any(|w| w == text.as_bytes());
    assert!(contains(sw_share::host::native::PROVIDER_SHA256), "掃描範圍必須涵蓋字串常值");
    assert!(!contains("SERIALWRAP_TEST_SHARE_SITE"));
}
