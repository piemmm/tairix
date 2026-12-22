# tairix-wlanchan

Stability: experimental.

The driver side of `wlanchan-v1`, the control channel every Wi-Fi radio's
driver serves the wireless service (`plans/WIRELESS.md` §3). A driver
implements `Radio` over its device and hands each request, with its caller's
attested origin, to `WlanChannelServer`; what the radio reports goes in
through `Reports`.

- Admission: only the wireless service's account may call; every request but
  `Info` and `Attach` is the attached instance's alone.
- The BSS table is bounded by `BSS_TABLE_MAX`; the BSS heard longest ago gives
  way, so a flood of forged beacons cannot grow the driver.
- Events are posted to the service's port in order and held while a refusal
  a wait lifts stands (room, or kernel memory on a timed retry); state events
  (signal, radio power, a scan's end) supersede their own kind, handshake
  events never fold, and past `EVENTS_HELD` the oldest is given up and
  counted. A port that is gone lets the radio go, and every `Attach` starts
  afresh.
- The server holds no radio: a radio is the device that serves its frames
  over `netchan-v1`, and `serve_radio` (bare-metal targets) runs both
  channels from one wait set, the frame channel holding the device and the
  control channel borrowing it.
