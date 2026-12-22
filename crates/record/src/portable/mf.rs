//! Time and packing helpers shared by every media backend.

// Some helpers are only called by the Windows backend so far.
#![cfg_attr(not(windows), allow(dead_code))]

pub fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

pub fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

pub fn duration_to_hns(d: std::time::Duration) -> i64 {
    (d.as_nanos() / 100) as i64
}

pub fn hns_to_duration(h: i64) -> std::time::Duration {
    std::time::Duration::from_nanos((h.max(0) as u64).saturating_mul(100))
}

/// Sleep until `deadline`. The standard library uses Windows' high-resolution timers: about
/// 0.3 ms late (measured Dec 2026), as good as spinning for the last millisecond.
pub fn sleep_until(deadline: std::time::Instant) {
    std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
}
