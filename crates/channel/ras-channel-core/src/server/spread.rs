//! Random waiting times, so that many channels do not do the same thing at once.

use std::{
    hash::{BuildHasher, Hasher, RandomState},
    time::Duration,
};

/// A random duration between two others.
///
/// The randomness is that of the standard library's hash maps. It keeps channels apart, and
/// nothing depends on it being hard to guess.
pub(super) fn between(low: Duration, high: Duration) -> Duration {
    let random = RandomState::new().build_hasher().finish();
    let share = random as f64 / u64::MAX as f64;
    low + high.saturating_sub(low).mul_f64(share)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_durations_are_in_the_range_and_spread_over_it() {
        let [low, high] = [10, 20].map(Duration::from_secs);
        let mut fifths = [0; 5];
        for _ in 0..1000 {
            let duration = between(low, high);
            assert!(low <= duration && duration <= high, "{duration:?}");
            fifths[((duration - low).as_secs_f64() / 2.0).min(4.0) as usize] += 1;
        }
        // 200 each are expected. Below 100 is about eight standard deviations away.
        assert!(fifths.iter().all(|count| *count > 100), "{fifths:?}");
        assert_eq!(between(low, low), low);
    }
}
