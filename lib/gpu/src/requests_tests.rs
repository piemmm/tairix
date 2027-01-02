//! Whose request a worker begins next, asked of requests filed and ended by hand.

use alloc::vec::Vec;

use super::{Begun, Requests, Shares};
use crate::testing::process;

const BRIEF: bool = false;
const LONG: bool = true;

/// Requests numbered as they come, shared among `workers`, and those begun.
struct Asked {
    requests: Requests<usize>,
    came: usize,
    begun: Vec<(u8, usize, Begun)>,
}

impl Asked {
    fn of(workers: usize) -> Self {
        let mut requests = Requests::default();
        requests.share(workers);
        Self {
            requests,
            came: 0,
            begun: Vec::new(),
        }
    }

    fn ask(&mut self, client: u8, long: bool, times: usize) {
        for _ in 0..times {
            let pushed = self.requests.push(process(client), long, self.came);
            assert_eq!(pushed, Ok(()));
            self.came += 1;
        }
    }

    /// What as many as `workers` free begin: whose each is, and its number.
    fn begin(&mut self, workers: usize) -> Vec<(u8, usize)> {
        let mut begun = Vec::new();
        for _ in 0..workers {
            let ready = self.requests.ready();
            let next = self.requests.begin();
            assert_eq!(ready, next.is_some());
            let Some((ticket, number)) = next else {
                break;
            };
            let client = (1..9).find(|&n| process(n) == ticket.client);
            let client = client.expect("one of these");
            self.begun.push((client, number, ticket));
            begun.push((client, number));
        }
        begun
    }

    /// The worker on request `number` is done with it.
    fn done(&mut self, number: usize) {
        let at = self.begun.iter().position(|&(_, of, _)| of == number);
        let (_, _, ticket) = self.begun.remove(at.expect("begun"));
        self.requests.done(ticket);
    }
}

#[test]
fn a_part_of_the_workers_is_no_one_client_s() {
    for (workers, most, long) in [(0, 1, 1), (1, 1, 1), (2, 1, 1), (4, 3, 2), (8, 6, 3)] {
        assert_eq!(Shares::of(workers), Shares { most, long }, "{workers}");
    }
}

/// However many requests one client has waiting, another's next is begun within a turn of
/// each, and one that asks seldom is the next whenever it does.
#[test]
fn clients_with_requests_waiting_have_their_turns_at_one_worker() {
    let mut asked = Asked::of(1);
    asked.ask(1, BRIEF, 8);
    assert_eq!(asked.begin(1), [(1, 0)]);
    asked.ask(2, BRIEF, 3);
    asked.ask(3, LONG, 1);
    let mut order = Vec::new();
    let mut on = 0;
    while !asked.begun.is_empty() {
        asked.done(on);
        for (client, number) in asked.begin(1) {
            order.push(client);
            on = number;
        }
    }
    assert_eq!(order, [1, 2, 3, 1, 2, 1, 2, 1, 1, 1, 1]);
    asked.ask(1, BRIEF, 8);
    for _ in 0..3 {
        let (_, number) = asked.begin(1)[0];
        asked.ask(3, BRIEF, 1);
        asked.done(number);
        let (client, number) = asked.begin(1)[0];
        assert_eq!(client, 3);
        asked.done(number);
    }
}

/// One client is never on every worker, whatever it asks for.
#[test]
fn one_client_is_never_on_every_worker() {
    let mut asked = Asked::of(8);
    asked.ask(1, BRIEF, 10);
    assert_eq!(asked.begin(8).len(), 6);
    asked.ask(2, BRIEF, 3);
    asked.ask(3, BRIEF, 1);
    assert_eq!(asked.begin(2), [(2, 10), (3, 13)]);
    asked.done(0);
    assert_eq!(asked.begin(1), [(1, 6)]);
    asked.done(13);
    assert_eq!(asked.begin(1), [(2, 11)]);
    asked.done(1);
    assert_eq!(asked.begin(8), [(1, 7), (2, 12)]);
    asked.done(10);
    assert_eq!(asked.begin(8), [], "six are on the first's");
}

/// A client whose slow requests workers are on has its turn for its others all the same,
/// whoever else has any waiting. Regression: with fewer begun than it, others went first
/// until those were done.
#[test]
fn a_client_with_requests_begun_still_has_its_turn() {
    let mut asked = Asked::of(8);
    asked.ask(1, LONG, 3);
    assert_eq!(asked.begin(8).len(), 3);
    asked.ask(2, BRIEF, 8);
    asked.ask(3, BRIEF, 8);
    let mut begun: Vec<usize> = asked.begin(5).into_iter().map(|(_, at)| at).collect();
    assert_eq!(begun.len(), 5);
    asked.ask(1, BRIEF, 1);
    for _ in 0..2 {
        asked.done(begun.remove(0));
        for (client, number) in asked.begin(1) {
            if client == 1 {
                return;
            }
            begun.push(number);
        }
    }
    panic!("each other client has had a turn since");
}

/// What may take long leaves workers for what does not, one client's half of those that
/// may be on it, and holds back none of that client's others.
#[test]
fn what_takes_long_leaves_workers_for_the_rest() {
    let mut asked = Asked::of(8);
    asked.ask(1, LONG, 8);
    assert_eq!(asked.begin(8), [(1, 0), (1, 1), (1, 2)]);
    asked.ask(2, LONG, 1);
    asked.ask(3, LONG, 3);
    assert_eq!(asked.begin(8), [(2, 8), (3, 9), (3, 10)]);
    asked.ask(3, BRIEF, 1);
    asked.ask(1, BRIEF, 1);
    assert_eq!(asked.begin(8), [(1, 13), (3, 12)]);
    asked.done(8);
    assert_eq!(asked.begin(8), [(3, 11)]);
    asked.done(0);
    assert_eq!(asked.begin(8), [(1, 3)]);
    asked.done(9);
    assert_eq!(asked.begin(8), [], "each has its share");
}

/// A client's requests are begun in the order they came, but for one waiting for its share
/// of the workers, which those behind it pass.
#[test]
fn a_client_s_own_are_begun_in_the_order_they_came() {
    let mut asked = Asked::of(4);
    asked.ask(1, BRIEF, 1);
    asked.ask(1, LONG, 3);
    asked.ask(1, BRIEF, 2);
    assert_eq!(asked.begin(4), [(1, 0), (1, 1), (1, 2)]);
    asked.done(0);
    assert_eq!(
        asked.begin(4),
        [(1, 4)],
        "past the third that may take long"
    );
    asked.done(1);
    assert_eq!(asked.begin(4), [(1, 3)]);
}

/// One request's end may let two be begun: one more of its client's, and one more of what
/// takes long.
#[test]
fn an_end_may_let_two_be_begun() {
    let mut asked = Asked::of(8);
    asked.ask(1, LONG, 3);
    asked.ask(1, BRIEF, 4);
    assert_eq!(asked.begin(8).len(), 6);
    asked.ask(2, LONG, 3);
    assert_eq!(asked.begin(2), [(2, 7), (2, 8)]);
    asked.ask(3, LONG, 1);
    asked.done(7);
    asked.done(8);
    assert_eq!(asked.begin(2), [(2, 9), (3, 10)]);
    asked.ask(4, LONG, 1);
    assert_eq!(asked.begin(1), [(4, 11)]);
    asked.ask(4, LONG, 1);
    assert_eq!(asked.begin(1), [], "six may take long");
    asked.done(0);
    assert_eq!(asked.begin(1), [(1, 6)]);
    assert!(asked.requests.ready());
    assert_eq!(asked.begin(1), [(4, 12)]);
}

/// A client gone has none of its own begun, its line goes with the last begun before, and
/// one that comes again meanwhile keeps it.
#[test]
fn a_client_gone_leaves_what_was_not_begun() {
    let mut asked = Asked::of(4);
    asked.ask(1, BRIEF, 2);
    asked.ask(1, LONG, 2);
    asked.ask(2, BRIEF, 1);
    assert_eq!(asked.begin(1), [(1, 0)]);
    let mut left: Vec<usize> = asked.requests.leave(process(1)).collect();
    left.sort_unstable();
    assert_eq!(left, [1, 2, 3]);
    assert_eq!(asked.begin(4), [(2, 4)]);
    assert_eq!(asked.requests.lines.len(), 2);
    asked.done(0);
    assert_eq!(asked.requests.lines.len(), 1);
    assert_eq!(
        asked.requests.leave(process(3)).count(),
        0,
        "one never here"
    );
    asked.done(4);
    assert_eq!(asked.requests.leave(process(2)).count(), 0);
    assert!(asked.requests.lines.is_empty());

    asked.ask(1, LONG, 1);
    assert_eq!(asked.begin(1), [(1, 5)]);
    assert_eq!(asked.requests.leave(process(1)).count(), 0);
    asked.ask(1, LONG, 1);
    asked.done(5);
    assert_eq!(asked.begin(1), [(1, 6)]);
    asked.done(6);
    assert_eq!(asked.requests.lines.len(), 1);
}
