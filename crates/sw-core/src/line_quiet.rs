//! 一般 agent line 命令的靜置觀察時間。

#[allow(dead_code)]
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

#[cfg(test)]
mod tests {
    use super::quiet_ns;

    #[test]
    fn bc22_line_quiet_formula() {
        assert_eq!(quiet_ns(115_200, 8, false, 1), 55_555_555);
        assert_eq!(quiet_ns(38_400, 8, false, 1), 66_666_666);
        assert_eq!(quiet_ns(9_600, 8, false, 1), 116_666_666);
        assert_eq!(quiet_ns(0, 8, false, 1), 50_000_000);
        assert_eq!(quiet_ns(9_600, 7, true, 2), 123_333_333);
        assert_eq!(quiet_ns(1, u64::MAX, true, u64::MAX), u64::MAX);
    }
}
