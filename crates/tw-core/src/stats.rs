//! Small numeric helpers shared by domain indicator computations (mean, std, slope,
//! clamping, last-k window). Domain-agnostic: part of the core's detection toolkit, used
//! by every domain so none of them duplicate it.

use std::collections::VecDeque;

#[allow(clippy::manual_clamp)] // Deliberately max-then-min rather than f64::clamp: NaN-safe (returns 0.0 for NaN).
pub fn clamp01(x: f64) -> f64 {
    x.max(0.0).min(1.0)
}

pub fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        0.0
    } else {
        xs.iter().sum::<f64>() / xs.len() as f64
    }
}

pub fn std_dev(xs: &[f64], m: f64) -> f64 {
    if xs.len() < 2 {
        return 0.0;
    }
    let v = xs.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (xs.len() - 1) as f64;
    v.sqrt()
}

/// Slope of a simple linear regression (indices 0..n as the x-axis).
pub fn slope(ys: &[f64]) -> f64 {
    let n = ys.len();
    if n < 2 {
        return 0.0;
    }
    let (mut sx, mut sy, mut sxx, mut sxy) = (0.0, 0.0, 0.0, 0.0);
    for (i, &y) in ys.iter().enumerate() {
        let x = i as f64;
        sx += x;
        sy += y;
        sxx += x * x;
        sxy += x * y;
    }
    let den = n as f64 * sxx - sx * sx;
    if den == 0.0 {
        0.0
    } else {
        (n as f64 * sxy - sx * sy) / den
    }
}

/// The last `k` items of a history (fewer if not yet available).
pub fn last_k<T>(h: &VecDeque<T>, k: usize) -> Vec<&T> {
    let n = h.len();
    let start = n.saturating_sub(k);
    (start..n).filter_map(|i| h.get(i)).collect()
}
