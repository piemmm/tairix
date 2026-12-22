# `tairix-wlanclient`

`lib/wlanclient` is the one client of `wlan-v1`, the wireless service's
protocol (`plans/WIRELESS.md` §5). The `wifi` command, the desktop session's
Wi-Fi panel and join window, and the Settings *Wi-Fi* pane build every request
through it, read every listing through it, read a join's outcome through it,
and word every refusal and failure through it, so the three surfaces never
disagree.

It holds no authority: `wland` admits each request by the kernel-attested
caller, and a refusal arrives as the error the service chose.

## The client

| Item | What it is |
|---|---|
| `Transport` | The seam one encoded request is carried over: an IPC call to `WLAN_ENDPOINT` on a running system (`RtTransport`, the `program` feature, bounded by the service's answer time), a service in memory in tests. |
| `Client` | One method per request: `access`, `interfaces`, `status`, `scan`, `networks`, `join`, `progress`, `disconnect`, `known`, `forget`, `set_autojoin`, `set_private`, `set_radio`. |
| `WlanError` | Why a request came to nothing — `Unreachable` (the kernel refused the call), `Refused` (the service's or the protocol's refusal), `Malformed` (an answer the protocol does not allow) — and the one wording of each. |
| `JoinProgress`, `progress_of` | How a join a caller asked for stands from its radio's status (`WlanStatus::asked`, which a join the radio makes on its own never overwrites): joining, connected, failed with the network's code, or superseded. |

A request carrying a passphrase is built in a buffer erased once its call
returns, whatever the call answered. A listing is read whole in one call, into
a reply sized for the most its `Listing` allows, so it is one reading of the
service; one claiming more, or carrying bytes past its records, is refused
`Malformed`, so a confused or hostile answer cannot grow the caller.

## One wording

- `ssid_shown` and `ssid_parse` — a network's name as a terminal or a field
  shows it, and back: its text as it is, with a backslash doubled and every
  byte that is not text, a character the shared rule for showing text from
  elsewhere escapes, a blank other than the space itself (a no-break space,
  an ideographic space, the braille blank), or a space leading or trailing the
  name, spelled `\xHH`, so a name can neither act on a terminal nor hide what
  tells it from another. A name written wholly in another script's lookalike
  letters is shown as written.
- `ssid_mixes_scripts` — whether a name mixes scripts as an imitation would
  (`lib/visible`'s `mixes_scripts`), which every surface marks with
  `MIXED_SCRIPTS`: the panel's row, the Settings pane's description, the join
  window's message and the command's listing.
- `security_text`, `bands_text`, `signal_text`, `signal_reading`,
  `channel_text`, `rate_text`, `failure_text` — what a surface prints.
- `Standing` — what a radio is doing (off, not connected, joining, connected,
  disconnecting), worded once for the panel, the readout and Settings,
  whether it may be asked to leave, and what the control asking it to says
  (`leave_label`: *Disconnect*, *Stop Joining*); `NOT_SUPPORTED`,
  `trip::asks_passphrase` and the join form's labels (`trip::label`) likewise.
- `Sighting` — a network in range as a listing tells it from another: its
  name and how it is secured.
- `drawn_status`, `drawn_network`, `networks_draw_alike` — a reading as a
  surface draws it, with what none shows (the scans and attempts counted, a
  signal in dBm or within its bar, the access points counted, when a link was
  joined) set aside, so a reading moving only those redraws nothing.
- `listing_order` — the order every surface lists networks in: the one
  joined, then those remembered, then the rest this system can join, then
  those it cannot, each by strength and then by name; a network that hides
  its name is joined by name instead.

## The trip desk (`trip`)

A surface that must never wait on the service — the session and Settings —
drives it through `trip`: one round trip at a time, run on a worker.

- `Desk` holds what is owed. A command asking the same of the same radio or
  network as one still owed replaces it — the latest join, toggle or scan is
  the one meant — and a replaced join's passphrase is erased with it.
  `next_job` hands the worker a `Job` only when something is owed and no trip
  is out. `moved` takes the counts the `Wireless` notice carries
  (`published_moves`): a trip is owed when any moved, and it reads afresh
  only the listings whose counts moved (`Fresh`) — the radios and their
  standing, one listing, every time; the networks and what is remembered when
  their own counts moved, their last reading failed, or the surface shows
  another radio. A trip carrying commands reads everything; counts that cannot
  be read read everything.
- `run` performs a `Job` over the `Client`: the commands in the order asked,
  then the readings the surface shows (`Reads`), answering an `Answer`.
- `landed` adopts an answer on the surface's loop, filling the listings the
  trip did not read from what was last read, follows the join the surface
  asked until it settles, and answers the `Alert` the user is to read: a
  refused command, or the join that failed. `owed` names the commands no trip
  has carried yet, which a surface showing a change at once lays over each
  reading until one does.
- `Wanted::check` is the one rule what is typed for a join is held to on both
  surfaces (the name, its security, the passphrase the network can use), and
  `JoinAsk` builds the join from it; `primary` picks the radio a surface
  speaks for.

Tests run every request against an in-memory service: the wire each sends,
each listing read in one call and its bound, refusals told apart from a service out of
reach or out of shape, every error's and failure's words, the names' spelling
round-tripping, the listing order, and the desk's replacing, following and
alerting, and the join rules on what is typed.
