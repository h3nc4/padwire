/// Whether sequence `a` is newer than `b` in 32-bit serial number arithmetic (RFC 1982).
/// RFC 1982 leaves numbers exactly 2^31 apart undefined, and neither counts as newer here.
pub const fn seq_newer(a: u32, b: u32) -> bool {
    let diff = a.wrapping_sub(b);
    diff != 0 && diff < 1 << 31
}
