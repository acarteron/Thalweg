//! Amount in minor units (cents). An EVENT never carries a float for money: amounts cross the
//! event boundary as integer cents. From the per-day accumulator onwards ([`crate::DailyFeatures`]
//! sums `as_units()`) and in the indicators, the arithmetic is `f64`: those are statistics over
//! amounts, not ledger entries, and the sums involved stay far inside the exactly representable
//! range.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Money(pub i64);

impl Money {
    pub fn from_units(units: f64) -> Money {
        Money((units * 100.0).round() as i64)
    }
    pub fn as_units(self) -> f64 {
        self.0 as f64 / 100.0
    }
}

impl std::ops::Add for Money {
    type Output = Money;
    fn add(self, o: Money) -> Money {
        Money(self.0 + o.0)
    }
}
impl std::ops::Sub for Money {
    type Output = Money;
    fn sub(self, o: Money) -> Money {
        Money(self.0 - o.0)
    }
}
impl std::ops::AddAssign for Money {
    fn add_assign(&mut self, o: Money) {
        self.0 += o.0;
    }
}
