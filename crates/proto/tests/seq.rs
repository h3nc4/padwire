use padwire_proto::seq_newer;

#[test]
fn orders_plain_numbers() {
    assert!(seq_newer(2, 1));
    assert!(!seq_newer(1, 2));
    assert!(!seq_newer(5, 5));
}

#[test]
fn orders_across_wraparound() {
    assert!(seq_newer(0, u32::MAX));
    assert!(seq_newer(1, u32::MAX - 1));
    assert!(!seq_newer(u32::MAX, 0));
    let mut last = u32::MAX - 1000;
    for _ in 0..2000 {
        let next = last.wrapping_add(1);
        assert!(
            seq_newer(next, last) && !seq_newer(last, next),
            "{last} to {next}"
        );
        last = next;
    }
}

#[test]
fn half_range_is_the_limit() {
    let base = 0xffff_fff0_u32;
    assert!(seq_newer(base.wrapping_add((1 << 31) - 1), base));
    assert!(!seq_newer(base.wrapping_add(1 << 31), base));
    assert!(!seq_newer(base, base.wrapping_add(1 << 31)));
    assert!(seq_newer(base, base.wrapping_add((1 << 31) + 1)));
}
