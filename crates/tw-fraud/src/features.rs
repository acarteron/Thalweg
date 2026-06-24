//! The rolling-window record the fraud domain keeps per card. There is no per-day
//! accumulator here: the domain holds a bounded deque of recent transactions and computes
//! indicators against it on every new transaction.

#[derive(Clone, Debug)]
pub struct TxRecord {
    pub ts: i64,
    pub amount: f64,
    pub merchant: u16,
    pub country: u16,
    pub device: u32,
}
