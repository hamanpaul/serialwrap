//! 檔案傳輸板端命令樣板（逐字承接 `sw_core/file_transfer.py`）。

pub const SENTINEL_BEGIN: &str = "===SW_XFER_BEGIN===";
pub const SENTINEL_END: &str = "===SW_XFER_END===";
pub const TOOL_PROBE_PAYLOAD: &str = "c3ctcHJvYmU=";
pub const DECODER_B64_SENTINEL: &str = "SW_XFER_DECODER_B64_42";
pub const DECODER_OPENSSL_SENTINEL: &str = "SW_XFER_DECODER_OPENSSL_42";
pub const ENCODER_B64_SENTINEL: &str = "SW_XFER_ENCODER_B64_42";
pub const ENCODER_OPENSSL_SENTINEL: &str = "SW_XFER_ENCODER_OPENSSL_42";
pub const CHUNK_SENTINEL: &str = "SW_XFER_CHUNK_42";
pub const MD5_SENTINEL: &str = "SW_XFER_MD5_42";
pub const MV_SENTINEL: &str = "SW_XFER_MV_42";
pub const CLEANUP_SENTINEL: &str = "SW_XFER_CLEANUP_42";
pub const ENCODER_FAILURE_SENTINEL: &str = "SW_XFER_ENCODER_FAILED_42";
pub const DECODERS: [&str; 2] = ["base64", "openssl"];
pub const ENCODERS: [&str; 2] = ["base64", "openssl"];
pub const ACK_MODES: [&str; 3] = ["auto", "echo", "none"];
pub const DEFAULT_CHUNK_SIZE: i128 = 512;
pub const DEFAULT_ECHO_SLICE_SIZE: usize = 64;
pub const DEFAULT_ECHO_TIMEOUT_S: f64 = 5.0;

#[derive(Debug, PartialEq, Eq)]
pub enum TemplateError {
    UnsupportedMarker(String),
    UnknownTool(String),
}

use md5::{Digest, Md5};
use sw_proto::pycompat::{b2a_base64, shlex_quote};

/// `printf '%s\n' '<prefix>'$((6*7))`：只在 target 執行後才出現完整值的 sentinel。
pub fn runtime_sentinel(prefix: &str) -> String {
    format!("printf '%s\\n' '{prefix}'$((6*7))")
}

/// 把樣板（與 Python 同形，成功才印標記）改成 Rust 實際送出的命令：不論成敗都印標記，數字是「42 + 結束碼」，所以失敗也有
/// 這筆命令自己的證據，不必從 prompt 推論。pull 本體本來就有失敗標記，不需要轉換。
///
/// - 命令後面的 `&& :` 讓失敗的命令不是最後一個：操作者的 shell 開了 `set -e` 時不會因此退出，`$?` 仍是命令的結束碼。
/// - `:` 的參數沒有作用，只是讓長度與樣板相同（工具探測短 3 個字元）：`max_console_line_chars` 的門檻與由它算出的 chunk
///   大小都不變。
pub fn with_status(template: &str) -> String {
    let status = |run: &str, mark: &str| {
        let mark = mark.replace("printf '%s\\n' ", "echo ").replace("$((6*7))", "$((42+$?))");
        format!("{run} && : end; {mark}")
    };
    // 工具探測：最後一個工具的測試結果就是整筆命令的結果。
    if template.starts_with("if test ") {
        let (head, last) = template.split_once("; elif test ").expect("探測樣板的形狀固定");
        let (test, mark) = last.split_once("; then ").expect("探測樣板的形狀固定");
        return format!("{head}; else {}", status(&format!("test {test}"), mark));
    }
    let (run, mark) = template.rsplit_once(" && ").expect("樣板以 && 接標記");
    status(run, mark)
}

/// 以 quote-split 生成 marker，避免完整 marker 出現在 command echo。
pub fn marker_expression(marker: &str) -> Result<String, TemplateError> {
    const HEAD: &str = "===SW_XFER_";
    const TAIL: &str = "===";
    if !(marker.starts_with(HEAD) && marker.ends_with(TAIL)) {
        return Err(TemplateError::UnsupportedMarker(marker.to_string()));
    }
    // Python 以 `marker[len(HEAD):-3]` 切片；兩端重疊（如 "===SW_XFER_==="之外的短字串）時為空字串。
    let start = HEAD.len();
    let end = marker.len().saturating_sub(TAIL.len());
    let middle = if start <= end { &marker[start..end] } else { "" };
    Ok(format!("'===SW_XFER_'{middle}'==='"))
}

pub fn decoder_probe_command() -> String {
    format!(
        "if test \"$(printf '%s' '{TOOL_PROBE_PAYLOAD}' | base64 -d 2>/dev/null)\" = 'sw-probe'; \
         then {}; \
         elif test \"$(printf '%s' '{TOOL_PROBE_PAYLOAD}' | openssl enc -base64 -d -A 2>/dev/null)\" = 'sw-probe'; \
         then {}; fi",
        runtime_sentinel("SW_XFER_DECODER_B64_"),
        runtime_sentinel("SW_XFER_DECODER_OPENSSL_"),
    )
}

pub fn encoder_probe_command() -> String {
    format!(
        "if test \"$(printf '%s' 'sw-probe' | base64 2>/dev/null)\" = 'c3ctcHJvYmU='; \
         then {}; \
         elif test \"$(printf '%s' 'sw-probe' | openssl enc -base64 2>/dev/null)\" = 'c3ctcHJvYmU='; \
         then {}; fi",
        runtime_sentinel("SW_XFER_ENCODER_B64_"),
        runtime_sentinel("SW_XFER_ENCODER_OPENSSL_"),
    )
}

pub fn decoder_command_name(decoder: &str) -> Result<&'static str, TemplateError> {
    match decoder {
        "base64" => Ok("base64 -d"),
        "openssl" => Ok("openssl enc -base64 -d -A"),
        other => Err(TemplateError::UnknownTool(other.to_string())),
    }
}

pub fn encoder_command_name(encoder: &str) -> Result<&'static str, TemplateError> {
    match encoder {
        "base64" => Ok("base64"),
        // 保留 OpenSSL 的換行，避免大型 pull 輸出變成單一超長 console line。
        "openssl" => Ok("openssl enc -base64"),
        other => Err(TemplateError::UnknownTool(other.to_string())),
    }
}

pub fn chunk_command(encoded: &str, decoder: &str, op: &str, path: &str) -> Result<String, TemplateError> {
    Ok(format!(
        "printf '%s' {} | {} {op} {} && {}",
        shlex_quote(encoded),
        decoder_command_name(decoder)?,
        shlex_quote(path),
        runtime_sentinel("SW_XFER_CHUNK_"),
    ))
}

/// Python 的樣板，只供 golden 對照；引擎送的是 [`checksum_command`]。
pub fn md5_command(path: &str) -> String {
    format!("md5sum {} && {}", shlex_quote(path), runtime_sentinel("SW_XFER_MD5_"))
}

/// 引擎讀 checksum 的命令：先印這次傳輸的標記，緊接著是 `md5sum` 的輸出，照原樣；最後是結果標記（[`checksum_marks`]）。板端
/// 不解讀輸出，取值在 [`super::rx_match::checksum_in`]。`id` 為本次傳輸的 cmd_id 前綴 `ft-<8 位隨機 hex>`。
///
/// - 標記與 `md5sum` 的輸出由同一個 `printf` 印出：先印標記再執行 `md5sum`，計算大檔期間的 log 就會插在兩者中間。
/// - `md5sum` 讀 stdin：輸出與遠端路徑無關。
/// - 整筆在子 shell 裡，先關掉操作者的 `-e`（失敗的 `md5sum` 會直接結束子 shell）與 `-x`（追蹤會先印出結果標記）。所有展開
///   都在雙引號內，也不使用變數，所以與 `IFS`、檔名展開和唯讀變數無關。
/// - 引號開在隨機值的正中間，命令文字裡沒有連在一起的隨機值：回顯不論折行或被幾段 log 打斷，都湊不出標記。
pub fn checksum_command(path: &str, id: &str) -> String {
    let (path, (head, tail)) = (shlex_quote(path), id.split_at(id.len() - 4));
    let hex = head.trim_start_matches("ft-");
    format!("(set +ex; printf SW_{head}'{tail}=%s\\n' \"$(md5sum < {path}; echo SW_{hex}\"{tail}_$((42+$?))\")\")")
}

/// [`checksum_command`] 的 `[輸出開頭的標記, 結果標記]`，後者緊接 42 加上結束碼。都帶這次傳輸的隨機值，檔名、log 與 `md5sum`
/// 自己印的文字不會剛好相同；命令文字裡都是拆開寫的，回顯裡不會有。
pub fn checksum_marks(id: &str) -> [String; 2] {
    [format!("SW_{id}="), format!("SW_{}_", id.trim_start_matches("ft-"))]
}

pub fn mv_command(source_path: &str, remote_path: &str) -> String {
    format!(
        "mv {} {} && {}",
        shlex_quote(source_path),
        shlex_quote(remote_path),
        runtime_sentinel("SW_XFER_MV_")
    )
}

pub fn cleanup_command(path: &str) -> String {
    format!("rm -f {} && {}", shlex_quote(path), runtime_sentinel("SW_XFER_CLEANUP_"))
}

pub fn pull_command(remote_path: &str, encoder: &str) -> Result<String, TemplateError> {
    // Python 先求值 begin marker（恆成立），再求值 encoder 名稱（未知 → ValueError）。
    let begin = marker_expression(SENTINEL_BEGIN)?;
    let end = marker_expression(SENTINEL_END)?;
    Ok(format!(
        "printf '%s\\n' {begin} && {} < {} && printf '%s\\n' {end} || {}",
        encoder_command_name(encoder)?,
        shlex_quote(remote_path),
        runtime_sentinel("SW_XFER_ENCODER_FAILED_"),
    ))
}

/// 切成 `chunk_size` 大小的分段；空資料回傳一段空 bytes。`chunk_size` 必須 > 0（呼叫端先驗證）。
pub fn split_chunks(data: &[u8], chunk_size: usize) -> Vec<&[u8]> {
    if data.is_empty() {
        return vec![data];
    }
    data.chunks(chunk_size).collect()
}

/// 任一命令的 UTF-8 bytes 長度超過 budget 即 true；`None` 表示不限。
pub fn line_budget_exceeded(commands: &[&str], budget: Option<i128>) -> bool {
    match budget {
        None => false,
        Some(b) => commands.iter().any(|c| (c.len() as i128) > b),
    }
}

/// `base64.b64encode(data).decode()`（無換行）。
pub fn b64encode(data: &[u8]) -> String {
    let mut s = b2a_base64(data);
    if s.ends_with('\n') {
        s.pop();
    }
    s
}

/// `hashlib.md5(data).hexdigest()`。
pub fn md5_hex(data: &[u8]) -> String {
    let digest = Md5::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 讀 checksum 的命令比 Python 的樣板長，但不會是一次傳輸裡最長的一筆：`max_console_line_chars` 的門檻不變。
    #[test]
    fn checksum_command_is_never_the_longest_one() {
        let id = "ft-0123abcd";
        assert_eq!(
            checksum_command("/tmp/a b", id),
            r#"(set +ex; printf SW_ft-0123'abcd=%s\n' "$(md5sum < '/tmp/a b'; echo SW_0123"abcd_$((42+$?))")")"#
        );
        for path in ["/a".to_string(), "/tmp/it's".into(), "/tmp/a b".into(), "x".repeat(4000)] {
            let cmd = checksum_command(&path, id);
            assert!(cmd.len() < pull_command(&path, "base64").unwrap().len(), "{cmd}");
            assert_eq!(cmd.matches(&shlex_quote(&path)).count(), 1, "路徑只出現一次：{cmd}");
        }
        let push = checksum_command("/tmp/.sw_upload_0123456789ab", id);
        assert!(push.len() < with_status(&decoder_probe_command()).len(), "{push}");
    }

    #[test]
    fn with_status_only_changes_how_the_result_is_printed() {
        // 檔名含有樣板裡的分隔文字時，只有結尾的標記會變。
        let path = "/tmp/a && b; elif test x; then $((6*7))";
        let quoted = shlex_quote(path);
        assert_eq!(
            with_status(&mv_command("/tmp/x", path)),
            format!("mv /tmp/x {quoted} && : end; echo 'SW_XFER_MV_'$((42+$?))")
        );
        for template in [
            md5_command(path),
            mv_command(path, path),
            cleanup_command(path),
            chunk_command("QUJD", "base64", ">", path).unwrap(),
            chunk_command("", "openssl", ">>", path).unwrap(),
        ] {
            assert_eq!(with_status(&template).len(), template.len(), "{template}");
        }
        for (template, tool) in [(decoder_probe_command(), "DECODER"), (encoder_probe_command(), "ENCODER")] {
            let cmd = with_status(&template);
            assert_eq!(cmd.len(), template.len() - 3, "{cmd}");
            assert!(cmd.contains(&format!("; then printf '%s\\n' 'SW_XFER_{tool}_B64_'$((6*7)); else test ")), "{cmd}");
            assert!(cmd.ends_with(&format!(" && : end; echo 'SW_XFER_{tool}_OPENSSL_'$((42+$?)); fi")), "{cmd}");
        }
    }
}
