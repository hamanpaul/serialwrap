//! 一般 agent line 命令的靜置觀察時間。
//!
//! 0.5.1 產品不啟用靜置（擁有者決定 2026-12-08）：公式與機制保留給 0.5.2，與人機仲裁閘門一起重新設計。

use sw_proto::config_types::UartProfile;
use sw_proto::pyjson::PyInt;

pub fn quiet_ns(baud: u64, data_bits: u64, parity: bool, stop_bits: u64) -> u64 {
    let bits = 1_u64
        .saturating_add(data_bits)
        .saturating_add(u64::from(parity))
        .saturating_add(stop_bits);
    let serial_ns = 64_u64
        .saturating_mul(bits)
        .saturating_mul(1_000_000_000)
        .checked_div(baud)
        .unwrap_or(0);
    50_000_000_u64.saturating_add(serial_ns)
}

/// 0.5.1 產品的 line 靜置值（ns）：一律為 0（所有鮑率）＝不啟用靜置觀察期。
///
/// 擁有者 2026-12-08 決定「0.5.1 關掉靜置期」：公式 Q（115200 約 55.6 ms）在 console 持續印 log、間隔短於 Q 時，
/// 會讓每筆 line 命令等滿期限並回 `PROMPT_TIMEOUT`＋partial。靜置與非同步 log 的處理移到 0.5.2，
/// 公式（[`quiet_ns`]／[`quiet_ns_for_uart`]）與整套等待機制保留，測試以 override 注入公式值驗證。
pub const PRODUCT_LINE_QUIET_NS_0_5_1: u64 = 0;

/// 產品實際採用的 line 靜置值：0.5.1 不啟用，與 UART 設定無關（保留給 0.5.2 重新決定）。
pub(crate) fn product_quiet_ns_for_uart(_uart: &UartProfile) -> u64 {
    PRODUCT_LINE_QUIET_NS_0_5_1
}

/// 使用 session 已定案的 UART 資料以公式計算觀察時間（0.5.1 產品不採用；測試以 override 注入、0.5.2 重新啟用時使用）。
pub fn quiet_ns_for_uart(uart: &UartProfile) -> u64 {
    fn number(value: &PyInt) -> Option<u64> {
        match value {
            PyInt::Small(value) => u64::try_from(*value).ok(),
            PyInt::Big(value) => value.parse().ok(),
        }
    }
    quiet_ns(
        number(&uart.baud).unwrap_or(0),
        number(&uart.data_bits).unwrap_or(u64::MAX),
        !uart.parity.eq_ignore_ascii_case("N"),
        number(&uart.stop_bits).unwrap_or(u64::MAX),
    )
}

#[cfg(test)]
mod tests {
    use super::{product_quiet_ns_for_uart, quiet_ns, quiet_ns_for_uart};
    use sw_proto::config_types::UartProfile;
    use sw_proto::pyjson::PyInt;

    #[test]
    fn bc22_line_quiet_formula() {
        assert_eq!(quiet_ns(115_200, 8, false, 1), 55_555_555);
        assert_eq!(quiet_ns(38_400, 8, false, 1), 66_666_666);
        assert_eq!(quiet_ns(9_600, 8, false, 1), 116_666_666);
        assert_eq!(quiet_ns(0, 8, false, 1), 50_000_000);
        assert_eq!(quiet_ns(9_600, 7, true, 2), 123_333_333);
        assert_eq!(quiet_ns(1, u64::MAX, true, u64::MAX), u64::MAX);

        let mut uart = UartProfile::default();
        assert_eq!(quiet_ns_for_uart(&uart), 55_555_555);
        uart.baud = PyInt::Small(9_600);
        assert_eq!(quiet_ns_for_uart(&uart), 116_666_666);
        uart.data_bits = PyInt::Small(7);
        uart.parity = "E".to_string();
        uart.stop_bits = PyInt::Small(2);
        assert_eq!(quiet_ns_for_uart(&uart), 123_333_333);
        uart.baud = PyInt::Small(0);
        assert_eq!(quiet_ns_for_uart(&uart), 50_000_000);
    }

    /// 0.5.1 產品值：不論鮑率與框格式一律為 0；公式本身（上一個測試）不受影響。
    #[test]
    fn bc22_product_line_quiet_is_off_in_0_5_1() {
        let mut uart = UartProfile::default();
        assert_eq!(product_quiet_ns_for_uart(&uart), 0);
        for baud in [0, 1, 9_600, 38_400, 115_200, 921_600] {
            uart.baud = PyInt::Small(baud);
            assert_eq!(product_quiet_ns_for_uart(&uart), 0, "baud={baud}");
            assert_ne!(quiet_ns_for_uart(&uart), 0, "公式保留：baud={baud}");
        }
        uart.data_bits = PyInt::Small(7);
        uart.parity = "E".to_string();
        uart.stop_bits = PyInt::Small(2);
        assert_eq!(product_quiet_ns_for_uart(&uart), 0);
    }
}
