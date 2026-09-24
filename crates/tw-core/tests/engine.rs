//! The engine's own contract, over a toy domain: account discovery, flush order, the state
//! constructor and the watermark hook.

use tw_core::{Domain, Engine, Event};

struct Ev {
    account: &'static str,
    ts: i64,
}

impl Event for Ev {
    fn account(&self) -> &str {
        self.account
    }
    fn timestamp(&self) -> i64 {
        self.ts
    }
}

/// Deliberately NOT `Default`: the only way to build one is through the domain, which is what
/// `new_state` exists for.
struct Tally {
    seed: u32,
    seen: u32,
    pending: bool,
}

/// Emits nothing on ingest; `flush` and `advance_to` report `(account seed, events seen)` once
/// per pending batch.
struct Counting {
    seed: u32,
}

impl Domain for Counting {
    type Event = Ev;
    type State = Tally;
    type Assessment = (u32, u32);

    fn new_state(&self) -> Tally {
        Tally {
            seed: self.seed,
            seen: 0,
            pending: false,
        }
    }
    fn ingest(&self, st: &mut Tally, _ev: &Ev) -> Option<(u32, u32)> {
        st.seen += 1;
        st.pending = true;
        None
    }
    fn flush(&self, st: &mut Tally) -> Option<(u32, u32)> {
        std::mem::take(&mut st.pending).then_some((st.seed, st.seen))
    }
    fn advance_to(&self, st: &mut Tally, ts: i64) -> Option<(u32, u32)> {
        (ts >= 100).then(|| self.flush(st)).flatten()
    }
}

fn ev(account: &'static str, ts: i64) -> Ev {
    Ev { account, ts }
}

#[test]
fn a_new_account_starts_from_the_domains_state() {
    let mut e = Engine::new(Counting { seed: 7 });
    e.ingest(ev("a", 0));
    e.ingest(ev("a", 1));
    let st = e.state("a").unwrap();
    assert_eq!((st.seed, st.seen), (7, 2));
}

#[test]
fn accounts_and_flush_all_are_sorted_whatever_the_arrival_order() {
    let mut e = Engine::new(Counting { seed: 0 });
    for (acc, n) in [("carol", 1), ("alice", 3), ("bob", 2)] {
        for t in 0..n {
            e.ingest(ev(acc, t));
        }
    }
    assert_eq!(e.accounts(), vec!["alice", "bob", "carol"]);
    assert_eq!(e.flush_all(), vec![(0, 3), (0, 2), (0, 1)]);
    // Nothing pending any more: a second pass emits nothing.
    assert!(e.flush_all().is_empty());
}

#[test]
fn advance_to_reaches_the_domain_for_known_accounts_only() {
    let mut e = Engine::new(Counting { seed: 1 });
    e.ingest(ev("a", 0));
    assert_eq!(e.advance_to("a", 50), None, "the watermark has not passed");
    assert_eq!(e.advance_to("a", 100), Some((1, 1)));
    assert_eq!(e.advance_to("nobody", 100), None);
}
