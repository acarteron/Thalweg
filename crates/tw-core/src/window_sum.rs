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
    /// remains is returned. Updates must come in non-decreasing `now` order (the engine requires
    /// it per subject).
    ///
    /// The sum is recomputed from the kept items in a fixed order, oldest first, instead of being
    /// nudged by additions and subtractions: a running total drifts in its last bits as items come
    /// and go, and the same ticks must give the same sum bit for bit, on every target.
    pub fn update(&mut self, now: i64, value: f64, span: f64) -> f64 {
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
        self.items.iter().map(|(_, v)| v).sum()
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
}
