//! Tests of where the servers in use are found.

use tairix_abi::Errno;
use tairix_net::addr::{IpAddr, Ipv4Addr};
use tairix_resolver::TargetFailure;
use tairix_timesync::TimeServer;

use super::{ServerAddresses, Unsent};

fn v4(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))
}

fn pool() -> ServerAddresses {
    ServerAddresses::new(&[TimeServer::named("pool.example")])
}

/// A pool retires members, so each request asks for one that serves now.
#[test]
fn a_name_is_looked_up_for_every_request() {
    let mut addresses = pool();
    for member in [v4(1), v4(2)] {
        assert_eq!(addresses.address(0, &mut |_| Ok(member)), Ok(member));
    }
}

#[test]
fn the_last_answer_serves_while_no_resolver_answers() {
    let mut addresses = pool();
    let mut silent = |_: &str| Err(TargetFailure::Unanswered);
    assert_eq!(
        addresses.address(0, &mut silent),
        Err(Unsent::Unresolved(TargetFailure::Unanswered)),
        "nothing is known of a server never found"
    );
    assert_eq!(addresses.address(0, &mut |_| Ok(v4(1))), Ok(v4(1)));
    assert_eq!(addresses.address(0, &mut silent), Ok(v4(1)));
}

#[test]
fn a_name_that_no_longer_exists_is_not_served_from_memory() {
    let mut addresses = pool();
    assert_eq!(addresses.address(0, &mut |_| Ok(v4(1))), Ok(v4(1)));
    assert_eq!(
        addresses.address(0, &mut |_| Err(TargetFailure::Unknown)),
        Err(Unsent::Unresolved(TargetFailure::Unknown))
    );
}

#[test]
fn an_address_the_network_supplied_is_never_looked_up() {
    let mut addresses = ServerAddresses::new(&[
        TimeServer::learned(v4(7)),
        TimeServer::named("pool.example"),
    ]);
    let mut never = |name: &str| panic!("an address was looked up: {name}");
    assert_eq!(addresses.address(0, &mut never), Ok(v4(7)));
    assert_eq!(
        addresses.address(2, &mut never),
        Err(Unsent::Refused(Errno::OutOfRange))
    );
}
