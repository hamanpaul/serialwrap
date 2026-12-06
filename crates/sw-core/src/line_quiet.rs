//! 一般 agent line 命令的靜置觀察時間。

use sw_proto::config_types::UartProfile;
use sw_proto::pyjson::PyInt;

pub(crate) fn quiet_ns(baud: u64, data_bits: u64, parity: bool, stop_bits: u64) -> u64 {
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

/// 使用 session 已定案的 UART 資料計算本連線世代的觀察時間。
pub(crate) fn quiet_ns_for_uart(uart: &UartProfile) -> u64 {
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
    use super::{quiet_ns, quiet_ns_for_uart};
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
}
