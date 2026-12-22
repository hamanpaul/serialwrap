//! 印出編譯進 sw-proto 的對外版本；`tests/test_rust_mkbundle.py` 用它驗證 `SW_BUNDLE_VERSION` 的編譯期效果，
//! 不必為此建整個 bundle。

fn main() {
    println!("{}", sw_proto::version::version());
}
