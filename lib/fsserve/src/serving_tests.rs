//! The served volume's loop held to its turns: the commit timer and a change
//! of pressure band each taken between one of the kernel's calls and the
//! next however many queue, and a lost endpoint ending the loop.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::filesystem::VolumeHost;
use tairix_abi::driver::DriverHandle;
use tairix_abi::fsserve::{FSSERVE_REPLY_MAX, FSSERVE_REQUEST_MAX};
use tairix_abi::Errno;

use super::{serve, Ended, Kernel, ENDPOINT_TOKEN, PRESSURE_TOKEN};
use crate::host::ServedHost;
use crate::server::tests::{window, Fixed};
use crate::testfs::TestFs;
use crate::Server;

/// The sources in the order the loop joins them to its wait set.
const SOURCES: [u64; 2] = [ENDPOINT_TOKEN, PRESSURE_TOKEN];

/// What the loop asked of the kernel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Asked {
    Wait,
    /// A call taken, and whether the commit timer had yet to fire.
    Receive {
        timer_pending: bool,
    },
    Pressure,
}

/// A kernel scripted for one loop: the calls queued and the band moved,
/// handed out in turn as the kernel's wait set hands its ready sources, the
/// clock moving on with each call taken, and the wait set faulting once the
/// turns the test allows are spent.
struct Scripted<'h> {
    reports: &'h ServedHost<Fixed>,
    calls: VecDeque<Vec<u8>>,
    band_moved: bool,
    /// What receiving answers in place of a call.
    lost: Option<Errno>,
    last: Option<u64>,
    clock: u64,
    tickets: u64,
    turns: usize,
    asked: Vec<Asked>,
    answered: Vec<u64>,
}

impl<'h> Scripted<'h> {
    fn new(reports: &'h ServedHost<Fixed>, turns: usize) -> Self {
        Self {
            reports,
            calls: VecDeque::new(),
            band_moved: false,
            lost: None,
            last: None,
            clock: 0,
            tickets: 0,
            turns,
            asked: Vec::new(),
            answered: Vec::new(),
        }
    }

    fn ready(&self, token: u64) -> bool {
        match token {
            ENDPOINT_TOKEN => self.lost.is_some() || !self.calls.is_empty(),
            _ => self.band_moved,
        }
    }
}

impl Kernel for Scripted<'_> {
    fn now(&self) -> u64 {
        self.clock
    }

    fn wait(&mut self, _: u64) -> Result<Option<u64>, Errno> {
        self.asked.push(Asked::Wait);
        self.turns = self.turns.checked_sub(1).ok_or(Errno::NotFound)?;
        let after = self
            .last
            .and_then(|last| SOURCES.iter().position(|&token| token == last))
            .map_or(0, |at| at + 1);
        let next = (0..SOURCES.len())
            .map(|step| SOURCES[(after + step) % SOURCES.len()])
            .find(|&token| self.ready(token));
        self.last = next.or(self.last);
        Ok(next)
    }

    fn receive(&mut self, request: &mut [u8]) -> Result<Option<(u64, usize)>, Errno> {
        if let Some(errno) = self.lost {
            return Err(errno);
        }
        let Some(frame) = self.calls.pop_front() else {
            return Ok(None);
        };
        self.asked.push(Asked::Receive {
            timer_pending: self.reports.due().is_some(),
        });
        self.clock += 1;
        self.tickets += 1;
        request[..frame.len()].copy_from_slice(&frame);
        Ok(Some((self.tickets, frame.len())))
    }

    fn reply(&mut self, ticket: u64, _: &[u8]) {
        self.answered.push(ticket);
    }

    fn pressure_moved(&mut self) -> bool {
        self.asked.push(Asked::Pressure);
        core::mem::take(&mut self.band_moved)
    }
}

/// Run the loop of `server` on `kernel` to its end.
fn served(
    server: &mut Server<'_, TestFs, Fixed>,
    reports: &ServedHost<Fixed>,
    kernel: &mut Scripted<'_>,
) -> Ended {
    let mut request = vec![0u8; FSSERVE_REQUEST_MAX];
    let mut reply = vec![0u8; FSSERVE_REPLY_MAX];
    serve(
        server,
        reports,
        kernel,
        &mut window()[..],
        &mut request,
        &mut reply,
    )
}

#[test]
fn the_commit_timer_and_a_pressure_band_take_their_turns_between_calls() {
    const CALLS: usize = 8;
    let host = ServedHost::new(Fixed);
    // Due once the first call has moved the clock on.
    host.writeback_due(DriverHandle::from_raw(1).expect("a handle"), Some(1));
    let mut server = Server::new(TestFs::new(), &host).expect("a server");
    let mut kernel = Scripted::new(&host, 4 * CALLS);
    kernel.calls.extend((0..CALLS).map(|_| Vec::new()));
    kernel.band_moved = true;

    assert_eq!(served(&mut server, &host, &mut kernel), Ended::WaitFaulted);

    let asked = &kernel.asked;
    let received: Vec<usize> = (0..asked.len())
        .filter(|&at| matches!(asked[at], Asked::Receive { .. }))
        .collect();
    assert_eq!(received.len(), CALLS, "every call is taken");
    assert!(
        received
            .windows(2)
            .all(|pair| asked[pair[0]..pair[1]].contains(&Asked::Wait)),
        "the loop waits between one call and the next"
    );
    assert!(
        asked[..received[1]].contains(&Asked::Pressure),
        "the band is read before a second call is taken"
    );
    assert_eq!(
        asked[received[1]],
        Asked::Receive {
            timer_pending: false
        },
        "the timer due after the first call fires before the second"
    );
    assert_eq!(kernel.answered.len(), CALLS, "every call is answered");
    let fs = server.filesystem();
    assert_eq!((fs.flushes, fs.reliefs), (1, 1));
}

#[test]
fn a_lost_endpoint_ends_the_loop_with_its_reason() {
    for (lost, ended) in [
        (Errno::NotFound, Ended::Removed),
        (Errno::PermissionDenied, Ended::ReceiveFailed),
    ] {
        let host = ServedHost::new(Fixed);
        let mut server = Server::new(TestFs::new(), &host).expect("a server");
        let mut kernel = Scripted::new(&host, 1);
        kernel.lost = Some(lost);
        assert_eq!(served(&mut server, &host, &mut kernel), ended, "{lost:?}");
    }
}
