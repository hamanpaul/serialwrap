//! 一般 agent line 命令的靜置觀察時間 Q 與飢餓上限 C。
//!
//! 0.5.1 產品不啟用靜置（擁有者決定 2026-12-08）；0.5.2 起恢復公式 Q，並加上飢餓上限（BC-30，issue 363，OD-119）：
//! console 持續印 log、間隔短於 Q 時，靜置永遠不滿，改在第一個合格候選出現後 C 照 Q=0 的分類採用。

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

/// 飢餓上限 C 的固定值（ns，OD-119 DEC-02 乙）；不可由 profile、CLI、RPC 或環境變數設定。
const STARVATION_CAP_NS: u64 = 500_000_000;

/// 飢餓上限 C：固定 500 ms，且不小於 2Q（低鮑率時由 2Q 決定），否則上限會搶在靜置之前觸發。
pub fn starvation_cap_ns(quiet_ns: u64) -> u64 {
    STARVATION_CAP_NS.max(quiet_ns.saturating_mul(2))
}

/// 產品實際採用的 line 靜置值：0.5.2 起為公式值（0.5.1 為 0，不啟用）。
pub(crate) fn product_quiet_ns_for_uart(uart: &UartProfile) -> u64 {
    quiet_ns_for_uart(uart)
}

/// 使用 session 已定案的 UART 資料以公式計算觀察時間。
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
    use super::{product_quiet_ns_for_uart, quiet_ns, quiet_ns_for_uart, starvation_cap_ns};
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

    /// 0.5.1 的產品值一律為 0；0.5.2 起（BC-30，issue 363，OD-119）產品值恢復為公式值。測試名稱沿用登記名。
    #[test]
    fn bc22_product_line_quiet_is_off_in_0_5_1() {
        let mut uart = UartProfile::default();
        assert_eq!(product_quiet_ns_for_uart(&uart), 55_555_555);
        for baud in [0, 1, 9_600, 38_400, 115_200, 921_600] {
            uart.baud = PyInt::Small(baud);
            let product = product_quiet_ns_for_uart(&uart);
            assert_ne!(product, 0, "產品啟用靜置：baud={baud}");
            assert_eq!(product, quiet_ns_for_uart(&uart), "產品值等於公式值：baud={baud}");
        }
        uart.baud = PyInt::Small(9_600);
        uart.data_bits = PyInt::Small(7);
        uart.parity = "E".to_string();
        uart.stop_bits = PyInt::Small(2);
        assert_eq!(product_quiet_ns_for_uart(&uart), 123_333_333);
    }

    /// 飢餓上限：固定 500 ms，且不小於 2Q。
    #[test]
    fn i363_starvation_cap_is_500ms_and_at_least_two_q() {
        for (quiet, cap) in [
            (0, 500_000_000),
            (55_555_555, 500_000_000),
            (116_666_666, 500_000_000),
            (250_000_000, 500_000_000),
            (250_000_001, 500_000_002),
            (583_333_333, 1_166_666_666),
            (u64::MAX, u64::MAX),
        ] {
            assert_eq!(starvation_cap_ns(quiet), cap, "quiet={quiet}");
        }
    }
}
