pub(super) fn is_hosted_quota(cpu_max: &str, memory_max: &str, memory_swap_max: &str) -> bool {
    let mut cpu = cpu_max.split_ascii_whitespace();
    let (Some(quota), Some(period), None) = (cpu.next(), cpu.next(), cpu.next()) else {
        return false;
    };
    let (Ok(quota), Ok(period)) = (quota.parse::<u64>(), period.parse::<u64>()) else {
        return false;
    };
    quota > 0
        && quota == period
        && memory_max.trim().parse::<u64>() == Ok(2 * 1024 * 1024 * 1024)
        && memory_swap_max.trim().parse::<u64>() == Ok(0)
}
