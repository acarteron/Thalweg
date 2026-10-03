//! A sum over a duration of the host's axis: the primitive behind a domain's `sum of x over 20
//! seconds`. The counterpart of [`crate::Ema`] for counts: where the EMA remembers with a weight
//! that fades, the window sum remembers exactly, then forgets outright.
//!
//! It is written on the AXIS, not in ticks, so a host pushing four times a second and one pushing
//! once a second sum the same values over the same span. A subject younger than the span sums what
//! it has: the missing time counts as zero, which is the only reading that needs no special case
//! and the one a host-side FIFO of zero-filled ticks already had.

use std::collections::VecDeque;

#[derive(Clone, Debug, Default)]
pub struct WindowSum {
    /// `(timestamp, value)` of every update still inside the span, oldest first.
    items: VecDeque<(i64, f64)>,
}

impl WindowSum {
    pub fn new() -> Self {
        WindowSum::default()
    }

    /// Records `value` at `now` and returns the sum of the values recorded in `(now - span, now]`,
    /// `span` in the axis units of `now`. A non-finite `value` is skipped, like a non-finite sample
    /// anywhere else in the core: it neither enters the sum nor poisons it, and the sum of what
    /// remains is returned.
    ///
    /// Updates must come in non-decreasing `now` order (the engine requires it per subject). The
    /// sum does not check: an older `now` is recorded like any other and evicts nothing (no kept
    /// item is `span` older than it), and it leaves only once every item recorded before it has
    /// left, so it can outlive its span. A caller that can see a late sample drops it before
    /// calling, as the shipped domains do.
    ///
    /// The sum is recomputed from the kept items in a fixed order, oldest first, instead of being
    /// nudged by additions and subtractions: a running total drifts in its last bits as items come
    /// and go, and the same ticks must give the same sum bit for bit, on every target. It starts
    /// from `+0.0`, so an empty window (or one holding only zeros) is `+0.0` and never the `-0.0`
    /// that [`Iterator::sum`] starts from: the digests compare bits. Age is measured with
    /// `saturating_sub`, so stamps at either end of `i64` evict without overflowing.
    ///
    /// # Panics
    ///
    /// If `span` is not finite and above 0, like [`crate::Ema`] on its alpha and
    /// [`crate::PageHinkley`] on its parameters: a NaN span compares false and keeps everything
    /// forever, a span at or below 0 evicts the item just recorded.
    pub fn update(&mut self, now: i64, value: f64, span: f64) -> f64 {
        assert!(
            span.is_finite() && span > 0.0,
            "WindowSum span must be finite and > 0, got {span}"
        );
        if value.is_finite() {
            self.items.push_back((now, value));
        }
        while self
            .items
            .front()
            .is_some_and(|(t, _)| (now.saturating_sub(*t)) as f64 >= span)
        {
            self.items.pop_front();
        }
        self.items.iter().fold(0.0, |acc, (_, v)| acc + v)
    }

    /// How many updates the span currently holds.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_the_half_open_span_ending_now() {
        let mut s = WindowSum::new();
        assert_eq!(s.update(0, 1.0, 20.0), 1.0);
        assert_eq!(s.update(10, 2.0, 20.0), 3.0);
        assert_eq!(s.update(19, 0.0, 20.0), 3.0);
        assert_eq!(s.update(20, 0.0, 20.0), 2.0, "the first is 20 old: out");
        assert_eq!(s.update(30, 0.0, 20.0), 0.0);
        assert_eq!(
            s.len(),
            3,
            "the zeros at 19, 20 and 30 are still inside (10, 30]"
        );
    }

    #[test]
    fn the_cadence_does_not_change_the_sum_of_counters() {
        // Three events in the first second, one in the third: per-tick counters at 1 Hz and at
        // 4 Hz sum alike at every whole second of a 2 s span.
        let slow = [3.0, 0.0, 1.0, 0.0, 0.0];
        let fast = [
            1.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0,
        ];
        let (mut a, mut b) = (WindowSum::new(), WindowSum::new());
        let mut sums_a = Vec::new();
        for (i, v) in slow.iter().enumerate() {
            sums_a.push(a.update(1000 * (i as i64 + 1), *v, 2000.0));
        }
        let mut sums_b = Vec::new();
        for (i, v) in fast.iter().enumerate() {
            let sum = b.update(250 * (i as i64 + 1), *v, 2000.0);
            if (i + 1) % 4 == 0 {
                sums_b.push(sum);
            }
        }
        assert_eq!(sums_a, sums_b);
        assert_eq!(sums_a, [3.0, 3.0, 1.0, 1.0, 0.0]);
    }

    #[test]
    fn a_non_finite_value_is_skipped() {
        let mut s = WindowSum::new();
        s.update(0, 2.0, 10.0);
        assert_eq!(s.update(1, f64::NAN, 10.0), 2.0);
        assert_eq!(s.update(2, f64::INFINITY, 10.0), 2.0);
        assert_eq!(s.len(), 1);
    }

    #[test]
    #[should_panic(expected = "span")]
    fn a_nan_span_is_rejected() {
        WindowSum::new().update(0, 1.0, f64::NAN);
    }

    #[test]
    #[should_panic(expected = "span")]
    fn a_zero_span_is_rejected() {
        WindowSum::new().update(0, 1.0, 0.0);
    }

    /// `Iterator::sum` over no f64 is `-0.0`; `-0.0 == 0.0` hides it, `to_bits` does not, and the
    /// golden digests are bits.
    #[test]
    fn an_empty_window_is_positive_zero() {
        let mut s = WindowSum::new();
        let sum = s.update(0, f64::NAN, 10.0);
        assert!(s.is_empty());
        assert_eq!(sum.to_bits(), 0.0f64.to_bits());
        s.update(1, 1.0, 10.0);
        let sum = s.update(20, f64::NAN, 10.0);
        assert!(s.is_empty(), "the 1.0 at t=1 is 19 old: out");
        assert_eq!(sum.to_bits(), 0.0f64.to_bits());
        let sum = s.update(21, -0.0, 10.0);
        assert_eq!(sum.to_bits(), 0.0f64.to_bits(), "nothing but zeros is +0.0");
    }

    /// `now - t` with `t = i64::MIN` overflows in plain arithmetic; the saturating difference is
    /// `i64::MAX`, past any span, so the oldest stamp just leaves.
    #[test]
    fn stamps_at_the_ends_of_i64_evict_without_overflow() {
        let mut s = WindowSum::new();
        assert_eq!(s.update(i64::MIN, 1.0, 10.0), 1.0);
        assert_eq!(
            s.update(i64::MIN + 5, 2.0, 10.0),
            3.0,
            "5 apart: both inside"
        );
        assert_eq!(s.update(i64::MAX, 4.0, 10.0), 4.0, "the old ones are out");
        assert_eq!(s.len(), 1);
        assert_eq!(
            s.update(i64::MAX, 0.5, f64::MAX),
            4.5,
            "a huge span keeps all"
        );
    }

    /// Pins what the doc says about an older `now`: it enters the sum, evicts nothing, and stays
    /// until the items recorded before it have left, even past its own span.
    #[test]
    fn an_older_now_enters_and_outlives_its_span() {
        let mut s = WindowSum::new();
        assert_eq!(s.update(0, 1.0, 10.0), 1.0);
        assert_eq!(s.update(20, 2.0, 10.0), 2.0, "t=0 is out");
        assert_eq!(
            s.update(5, 3.0, 10.0),
            5.0,
            "the late 3.0 enters, nothing leaves"
        );
        assert_eq!(s.len(), 2);
        assert_eq!(
            s.update(29, 0.0, 10.0),
            5.0,
            "t=5 is 24 old but sits behind t=20, which is still inside"
        );
        assert_eq!(
            s.update(30, 0.0, 10.0),
            0.0,
            "t=20 leaves and takes t=5 with it"
        );
        assert_eq!(s.len(), 2, "the zeros at 29 and 30");
    }
}
