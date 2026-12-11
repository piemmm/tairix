//! Stable audit event ids the file server records its decisions under
//! (`plans/SYSLOG.md`), each naming the client's address and, once signed in,
//! the account; never a credential, a challenge or a proof.

use tairix_log::EventId;

/// The server listens and is serving.
pub const SERVICE_STARTED: EventId = EventId(42_000);

/// [`SERVICE_STARTED`]'s message.
pub const LISTENING: &str = "file server listening";

/// The server could not serve: the reason is the message.
pub const SERVICE_UNAVAILABLE: EventId = EventId(42_001);

/// A connection was accepted: the client's address.
pub const CONNECTION_ACCEPTED: EventId = EventId(42_002);

/// A connection was refused before it was served: the client's address, and
/// why — too many connections, too many not yet signed in, no worker.
pub const CONNECTION_REFUSED: EventId = EventId(42_003);

/// A connection ended: the client's address, and why.
pub const CONNECTION_ENDED: EventId = EventId(42_004);

/// A client signed in: its address and the account.
pub const SIGNED_IN: EventId = EventId(42_005);

/// A sign-in was refused: the client's address, and the account it named.
pub const SIGN_IN_REFUSED: EventId = EventId(42_006);

/// A tree was connected: the account, the share and how far it reaches it.
pub const TREE_CONNECTED: EventId = EventId(42_007);

/// [`TREE_CONNECTED`]'s message.
pub const TREE_CONNECTED_MESSAGE: &str = "tree connected";

/// A tree connect was refused: the account, the share it named, and why.
pub const TREE_REFUSED: EventId = EventId(42_008);

/// A tree was withdrawn because the shares document no longer grants it as
/// it was granted: the account and the share.
pub const TREE_WITHDRAWN: EventId = EventId(42_009);

/// A session ended: the account, and whether it logged off, was replaced, or
/// went with its connection.
pub const SESSION_ENDED: EventId = EventId(42_010);

/// The shares document could not be read or understood: the shares stand as
/// last read until it can.
pub const SHARES_UNREADABLE: EventId = EventId(42_011);

/// A worker ended for a reason of its own: which one, and why.
pub const WORKER_ENDED: EventId = EventId(42_012);

/// File sharing is announced on a network: the interface and the label.
pub const ANNOUNCED: EventId = EventId(42_013);

/// Other computers claimed every name file sharing was offered under on a
/// network: the interface.
pub const ANNOUNCE_CONFLICTED: EventId = EventId(42_014);

/// The discovery service refused to announce file sharing, and it is not
/// asked again: why.
pub const ANNOUNCE_REFUSED: EventId = EventId(42_015);

/// Announcing file sharing failed for now: why. It is asked again on the
/// next news.
pub const ANNOUNCE_FAILED: EventId = EventId(42_016);
