# tairix-wlanclient

Stability: experimental.

The one client of `wlan-v1`, the wireless service's protocol
(`plans/WIRELESS.md` §5). The `wifi` command, the desktop session's Wi-Fi
panel and the Settings *Wi-Fi* pane build every request through it, walk every
paged listing through it, read a join's outcome through it, and word every
refusal and join failure through it, so the three surfaces never disagree.

It holds no authority: `wland` admits each request by who is calling. A
request carrying a passphrase is built in a buffer erased once its call
returns. The production transport (`RtTransport`, the `program` feature)
calls `WLAN_ENDPOINT`; tests inject their own.

`trip` is the round-trip desk the session and Settings share, since neither
may wait on the service on its loop: commands owed in order with the latest of
each kind winning, one trip out at a time on a worker, a join followed until
it settles, and the one rule (`Wanted::check`) what is typed for a join is
held to.
