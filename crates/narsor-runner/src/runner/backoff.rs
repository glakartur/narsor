//! How long the runner waits after a failed request to the control plane.
//!
//! The base is the exponential series of [`RunnerTiming`]: `retry_min`,
//! doubled for every failure in a row, up to `retry_max`. The wait spreads
//! over the upper half of the base (`base/2` up to `base`), so runners that
//! failed at the same moment do not come back at the same moment. A
//! `Retry-After` of `r` seconds in the answer is a lower limit: the wait is
//! the larger of `r` and the spread base, plus a spread of up to `r/2`. The
//! next failure goes on with the next step of the series.

use std::time::Duration;

use crate::api::ClientError;

use super::RunnerTiming;

/// The longest `Retry-After` a runner honours. A larger value would keep a
/// runner away for hours on one answer; it is also far below the point
/// where the time of the next attempt overflows.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

/// The delay a failed request asks for, if its answer carried one.
pub(super) fn retry_after(error: &ClientError) -> Option<Duration> {
    match error {
        ClientError::Degraded { retry_after, .. } => *retry_after,
        _ => None,
    }
}

/// A random value in `[0, 1)`.
pub(super) fn random_unit() -> f64 {
    rand::random::<f64>()
}

/// The wait before the next attempt, after the `failures`-th failure in a
/// row (the first is 1). `unit` gives random values in `[0, 1)`; it is a
/// parameter so a test can drive the spread.
pub(super) fn retry_wait(
    timing: &RunnerTiming,
    failures: u32,
    retry_after: Option<Duration>,
    unit: &mut impl FnMut() -> f64,
) -> Duration {
    let factor = 2u32.saturating_pow(failures.saturating_sub(1).min(16));
    let base = timing
        .retry_min
        .saturating_mul(factor)
        .min(timing.retry_max);
    let spread = base.mul_f64(0.5 * unit());
    let jittered = base / 2 + spread;
    match retry_after {
        None => jittered,
        Some(asked) => {
            let asked = asked.min(MAX_RETRY_AFTER);
            asked.max(jittered) + asked.mul_f64(0.5 * unit())
        }
    }
}
