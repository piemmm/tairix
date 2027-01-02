# Kernel syscall subsystem

This page documents the architecture-neutral half of the TAIRiX syscall
ABI delivered by Stage 2.7 of `PLAN.md`: the frozen `abi-v1` table in
`tairix_abi::syscalls` and the generated kernel dispatcher in
`tairix_kernel_syscall::table`. The full rustdoc for those modules is
published alongside this book; refer to the `cargo doc --no-deps` output
in `target/doc/` for the per-item documentation.

Per-architecture entry stubs that marshal real syscall registers into a
`RawArgs` tuple are delivered separately by Stage 3 and are *out of
scope* for this page.

## Cross-checked source of truth

The user/kernel syscall contract is split across two files that
`cargo xtask abi-check` keeps in lock-step:

| Half       | File                                | Owner                        |
| ---------- | ----------------------------------- | ---------------------------- |
| Source     | `lib/abi/src/syscalls.rs`           | Frozen `abi-v1` declaration. |
| Generated  | `kernel/syscall/src/table.rs`       | Dispatcher + table hash.     |

Both halves must ship together. Either half existing without the other
is a hard error; `cargo xtask abi-check` fails the build at that point.

The source half exposes a `&'static [SyscallSpec]` table and a
deterministic byte encoding `ENCODED_TABLE`. The kernel half exposes the
SHA-256 fingerprint of that encoding as `SYSCALL_TABLE_HASH` — but there
is **no hand-maintained literal**: `kernel/syscall/build.rs` derives the
value from `ENCODED_TABLE` at build time and `table.rs` `include!`s it
(`AGENTS.md` §2.2 — one definition, nothing to edit or to let drift). A
change to the table re-derives the fingerprint on the next build.

The kernel re-checks the value at boot (`verify_table_hash`), and
`cargo xtask abi-check` recomputes the SHA-256 of `ENCODED_TABLE` and
demands that the linked `tairix_kernel_syscall::SYSCALL_TABLE_HASH`
matches it (catching stale `target/` caches or a mismatched
`tairix-abi`). A test in `tools/xtask/src/commands/abi_check.rs`
asserts the linked, build-derived constant equals a freshly computed
digest.

## `abi-v1` syscall table

A number is never reused: an entry keeps its number, and a new syscall takes
the next free one. While `abi-v1` is unfrozen (TAIRiX has not shipped a
release, `AGENTS.md` §9 / §2.13) an entry's arguments change in place with
every caller, and any change to the table requires regenerating the C header
(`cargo xtask c-header --write`); `SYSCALL_TABLE_HASH` needs no manual
step — it is re-derived from `ENCODED_TABLE` by the build script. The
`abi-check` and `c-header` drift guards enforce both. From the first
release onward the table is frozen and new behaviour ships as `abi-v2`.

| No. | Name           | Args                                    | Returns | Required capability     | Audited |
| ---:| -------------- | --------------------------------------- | ------- | ----------------------- | ------- |
|   0 | `yield`        | —                                       | `unit`  | —                       | no      |
|   1 | `exit`         | `i32 code`                              | `unit`  | —                       | yes     |
|   2 | `ipc_send`     | `endpoint`, `user_ptr`, `len`           | `errno` | —                       | yes     |
|   3 | `ipc_recv`     | `endpoint`, `user_ptr`, `len`           | `errno` | —                       | no      |
|   4 | `cap_query`    | `cap`                                   | `u32`   | —                       | no      |
|   5 | `cap_delegate` | `target_handle`, `user_ptr`             | `errno` | —                       | yes     |
|   6 | `cap_revoke`   | `target_handle`, `cap`                  | `errno` | `CAP_USER_ADMIN`        | yes     |
|   7 | `clock_get`    | —                                       | `u64`   | —                       | no      |
|   8 | `irq_bind`     | `u32 line`                              | `IrqHandle` | `CAP_IRQ_BIND`      | yes     |
|   9 | `irq_wait`     | `IrqHandle handle`, `u64 timeout_ns`    | `errno` | `CAP_IRQ_BIND`          | no      |
|  10 | `random_get`   | `user_ptr`, `len`, `u32 flags`          | `u64`   | —                       | no      |
|  11 | `stream_write` | `u32 fd`, `user_ptr`, `len`             | `u64`   | — (console arm: `CAP_CONSOLE_WRITE`) | no |
|  12 | `spawn`        | `user_ptr` (path), `len`, `user_ptr?` (attach), `len`, `user_ptr?` (strings), `len` | `u64` (pid) | — (sandbox arm: `CAP_SANDBOX_SPAWN` or `CAP_PROC_SPAWN`; otherwise `CAP_PROC_SPAWN`) | yes |
|  13 | `stream_read`  | `u32 fd`, `user_ptr`, `len`, `u64 timeout_ns` | `u64` | — (console arm: `CAP_CONSOLE_READ`) | no |
|  14 | `mem_map`      | `len`, `u32 flags`, `u64 addr_hint`     | `u64` (base) | —                  | no      |
|  15 | `mem_unmap`    | `u64 base`, `len`                       | `errno` | —                       | no      |
|  16 | `wait`         | `i64 pid`, `user_ptr` (status), `u32 flags` | `u64` (pid) | —               | yes     |
|  17 | `rlimit_get`   | `u32 kind`, `user_ptr` (out)            | `errno` | —                       | no      |
|  18 | `rlimit_set`   | `u32 kind`, `user_ptr` (value)          | `errno` | —                       | yes     |
|  19 | `users_db_read`| `user_ptr` (buf), `len`                 | `u64` (bytes) | `CAP_USERS_READ`  | yes     |
|  20 | `console_count`| —                                       | `u64` (count) | `CAP_CONSOLE_WRITE` | no    |
|  21 | `stream_input_mode` | `u32 fd`, `u32 mode`               | `errno` | `CAP_CONSOLE_READ`      | no      |
|  22 | `key_inject`   | `u64 seat`, `user_ptr` (key edge), `len` | `u64` (bytes) | `CAP_INPUT_INJECT` | no    |
|  23 | `display_acquire` | `u64 seat`                           | `u64` (lease generation) | `CAP_DISPLAY` | yes |
|  24 | `display_release` | `u64 seat`, `u64 next` (`ReleaseSurface`) | `errno` | `CAP_DISPLAY`      | yes     |
|  25 | `keyboard_read`| `u64 seat`, `user_ptr` (buf), `len`     | `u64` (bytes) | `CAP_INPUT_READ`  | no      |
|  26 | `mmio_map`     | `Handle handle`, `len offset`, `len`, `u32 caching` | `u64` (base vaddr) | `CAP_MMIO_MAP` | yes  |
|  27 | `dma_alloc`    | `Handle handle`, `len`, `u32` (reach), `user_ptr` (device_out) | `u64` (base vaddr) | `CAP_MEM_DMA` | yes |
|  28 | `resource_grants` | `user_ptr` (buf), `len`              | `u64` (bytes) | —                 | no      |
|  29 | `hw_tree_read` | `user_ptr` (buf), `len`                 | `u64` (bytes) | `CAP_SYSINFO_HW`  | no      |
|  30 | `hw_tree_wait` | `u64 last_generation`, `u64 timeout_ns` | `errno` | `CAP_SYSINFO_HW`        | no      |
|  31 | `ipc_call`     | `IpcEndpoint`, `user_ptr` (req), `len`, `user_ptr` (reply), `len` | `u64` (bytes) | — | yes |
|  32 | `call_create`  | `IpcEndpoint`, `user_ptr` (send caps), `user_ptr` (recv caps), `len`, `len`, `len` | `errno` | — | yes |
|  33 | `call_recv`    | `IpcEndpoint`, `user_ptr` (buf), `len`, `user_ptr` (ticket out), `u32` (`CallRecvFlags`) | `u64` (bytes) | — | no |
|  34 | `call_reply`   | `IpcEndpoint`, `Handle` (ticket), `user_ptr` (reply), `len`      | `errno` | — | no |
|  35 | `users_db_wait`| `u64 timeout_ns`                        | `errno` | `CAP_USERS_READ`  | no      |
|  36 | `log_emit`     | `user_ptr` (record), `len`              | `errno` | `CAP_LOG_EMIT`    | no      |
|  37 | `hw_emit_node` | `user_ptr` (node), `len`                | `errno` | `CAP_HW_EMIT`     | yes     |
|  38 | `hw_remove_node` | `u64 node_id`, `u32 flags`            | `errno` | `CAP_HW_EMIT`     | yes     |
|  39 | `msi_alloc`    | `user_ptr` (vector out), `len`          | `u64` (handle) | `CAP_IRQ_BIND`  | yes     |
|  40 | `shm_create`   | `len`, `user_ptr` (base out)            | `u64` (handle) | `CAP_SHM`       | yes     |
|  41 | `shm_map`      | `Handle` (region), `user_ptr` (len out) | `u64` (base)   | `CAP_SHM`       | yes     |
|  42 | `shm_unmap`    | `u64 base`                              | `errno`        | —               | no      |
|  43 | `waitset_create` | —                                     | `Handle` (set) | —               | no      |
|  44 | `waitset_ctl`  | `Handle` (set), `u32 op`, `u32 kind`, `u64 id`, `u64 token` | `errno` | —     | no      |
|  45 | `waitset_wait` | `Handle` (set), `u64 timeout_ns`, `user_ptr` (token out) | `errno` | —        | no      |
|  46 | `fs_open`      | `u32 dirfd`, `user_ptr` (path), `len`, `u32 flags`, `u32 mode` | `u64` (fd) | — (in-handler: `CAP_FS_ACCESS`, unless named through a directory capability) | yes |
|  47 | `fs_close`     | `u32 fd`                                | `errno`       | — (backing)     | no    |
|  48 | `fs_read`      | `u32 fd`, `u64 offset`, `user_ptr`, `len` | `u64` (bytes) | — (backing)     | no  |
|  49 | `fs_write`     | `u32 fd`, `u64 offset`, `user_ptr`, `len` | `u64` (bytes) | — (backing)     | yes |
|  50 | `fs_readdir`   | `u32 fd`, `user_ptr` (buf), `len`, `u32 from` | `u64` (bytes) | — (in-handler: `CAP_FS_ACCESS` of the caller, or of the directory capability listed) | no |
|  51 | `fs_stat`      | `u32 fd`, `user_ptr` (out), `len`       | `u64` (bytes) | —             | no    |
|  52 | `fs_truncate`  | `u32 fd`, `u64 size`                    | `errno`       | —             | yes   |
|  53 | `fs_sync`      | `u32 fd`                                | `errno`       | —             | no    |
|  54 | `fs_mkdir`     | `u32 dirfd`, `user_ptr` (path), `len`, `u32 mode` | `errno` | — (in-handler: `CAP_FS_ACCESS`, unless named through a directory capability) | yes |
|  55 | `fs_unlink`    | `u32 dirfd`, `user_ptr` (path), `len`, `u32 flags`, `user_ptr?` (`NodeExpect`) | `errno` | — (in-handler: `CAP_FS_ACCESS`, unless named through a directory capability) | yes |
|  56 | `dma_free`     | `Handle handle`, `u64 cpu_va`           | `errno`       | `CAP_MEM_DMA`   | yes   |
|  57 | `fs_rename`    | `user_ptr` (`PathAt` from), `user_ptr` (`PathAt` to), `u32 flags`, `user_ptr?` (`NodeExpect`) | `errno` | — (in-handler: `CAP_FS_ACCESS`, unless named through a directory capability) | yes |
|  58 | `call_peer_origin` | `IpcEndpoint`, `Handle` (ticket), `user_ptr` (origin out), `len` | `u64` (bytes) | — | no |
|  59 | `wall_time_get` | `user_ptr` (out), `len`                | `u64` (bytes) | — | no |
|  60 | `wall_time_set` | `user_ptr` (time), `len`, `u32 state`  | `errno` | `CAP_TIME_SET` | yes |
|  61 | `boot_id_get`  | `user_ptr` (out), `len`                | `u64` (bytes) | — | no |
|  62 | `sysinfo_introspect` | `u32 domain`, `u64 arg`, `user_ptr` (out), `len` | `u64` (bytes) | `CAP_SYSINFO_INTROSPECT` | no |
|  63 | `terminal_size` | `u32 fd`, `user_ptr` (out), `len`      | `u64` (bytes) | — | no |
|  64 | `signal`       | `i64 pid`, `u32 signal`                 | `errno`       | —               | yes   |
|  65 | `fs_chdir`     | `u32 dirfd`, `user_ptr?` (path), `len`, `u32 flags` | `errno` | `CAP_FS_ACCESS` | yes |
|  66 | `fs_getcwd`    | `user_ptr` (buf), `len`                 | `u64` (bytes) | `CAP_FS_ACCESS` | no    |
|  67 | `resource_open` | `user_ptr` (ref), `len`, `u32 flags`   | `u64` (fd)    | —               | yes   |
|  68 | `self_origin`  | `user_ptr` (out), `len`                | `u64` (bytes) | —               | no    |
|  69 | `users_admin`  | `user_ptr` (req), `len`, `user_ptr` (out), `len` | `u64` (bytes) | `CAP_USER_ADMIN` | yes |
|  70 | `seat_switch`  | `u64 seat`, `u32 console`               | `errno`       | `CAP_SEAT_ADMIN` | yes |
|  71 | `seat_revoke`  | `u64 seat`                              | `errno`       | `CAP_SEAT_ADMIN` | yes |
|  72 | `console_foreground` | `u32 fd`, `i64 pid`               | `errno`       | `CAP_CONSOLE_READ` | yes |
|  73 | `pipe_create`  | `user_ptr` (out: two `u32` fds)         | `errno`       | —               | no    |
|  74 | `fs_set_mode`  | `u32 dirfd`, `user_ptr?` (path), `len`, `u32 mode`, `u32 flags` | `errno` | `CAP_FS_ACCESS` | yes |
|  75 | `port_resolve` | `user_ptr` (name), `len`                | `endpoint`    | —               | no    |
|  76 | `file_map`     | `u32 fd`, `u64 offset`, `u64 len`       | `u64` (base)  | —               | no    |
|  77 | `file_unmap`   | `u64 base`, `u64 len`                   | `errno`       | —               | no    |
|  78 | `pointer_inject` | `u64 seat`, `user_ptr` (record), `len`, `u64 at_ns` | `u64` (bytes) | `CAP_INPUT_INJECT` | no |
|  79 | `pointer_read` | `u64 seat`, `user_ptr` (buf), `len`     | `u64` (bytes) | `CAP_INPUT_READ` | no    |
|  80 | `volume_attach` | `user_ptr` (request), `len`            | `errno`       | `CAP_FS_MOUNT`  | yes   |
|  81 | `volume_detach` | `user_ptr` (request), `len`            | `i32` (`0`, `VOLUME_LEFT_IN_USE`, or `-errno`) | — (in-service: `CAP_FS_MOUNT`, a network or disk-image volume's owner, or the user at the seat for a removable volume's plain detach) | yes |
|  82 | `shm_grant`    | `Handle` (region), `IpcEndpoint`, `u32` (`ShareTerms`) | `u64` (handle) | `CAP_SHM`      | yes   |
|  83 | `call_peer_seat` | `IpcEndpoint`, `Handle` (ticket), `u64 seat` | `u64` (generation; `0` = given, not held) | —     | no    |
|  84 | `fs_attr_get`  | `u32 fd`, `user_ptr` (key), `len`, `user_ptr` (out), `len` | `u64` (bytes) | — (in-handler: `CAP_FS_ACCESS` of the identity a byte read through a readable descriptor acts as, else the caller's) | no |
|  85 | `fs_attr_set`  | `u32 fd`, `user_ptr` (key), `len`, `user_ptr` (value), `len` | `errno` | — (in-handler: `CAP_FS_ACCESS` of a writing grant's identity, else the caller's) | yes |
|  86 | `fs_attr_list` | `u32 fd`, `u64 index`, `user_ptr` (out), `len` | `u64` (bytes) | — (in-handler, as `fs_attr_get`) | no |
|  87 | `fs_attr_remove` | `u32 fd`, `user_ptr` (key), `len` | `errno` | — (in-handler, as `fs_attr_set`) | yes |
|  89 | `boot_facts_get` | `user_ptr` (out), `len`                | `u64` (bytes) | —             | no    |
|  90 | `fd_grant`     | `u32 fd`, `u64 write_ceiling`, `*const ProcId recipient`, `usize len`, `u64 flags` | `u64` (handle) | `CAP_FS_ACCESS` | yes  |
|  91 | `fd_redeem`    | `Handle` (grant)                        | `u64` (fd)    | —             | yes   |
|  92 | `mem_pin`      | —                                       | `errno`       | `CAP_MEM_PIN` | yes   |
|  93 | `mem_unpin`    | —                                       | `errno`       | —             | yes   |
|  94 | `signal_intake` | `u32 op`                               | `u64` (value) | —             | yes   |
|  95 | `sched_set_realtime` | `u32 realtime`                    | `errno`       | `CAP_SCHED_REALTIME` | yes |
|  96 | `fs_set_owner` | `u32 dirfd`, `user_ptr?` (path), `len`, `u32 uid`, `u32 gid`, `u32 flags` | `errno` | `CAP_FS_ACCESS` (+ `CAP_FS_CHOWN` per-inode) | yes |
|  97 | `pty_create`   | `user_ptr` (out: two `u32` fds), `u32 rows`, `u32 cols` | `errno` | —           | no    |
|  98 | `pty_set_size` | `u32 fd` (pty master), `u32 rows`, `u32 cols` | `errno` | —           | no    |
|  99 | `call_post`    | `IpcEndpoint`, `user_ptr` (req), `len`, `user_ptr` (ticket out), `u64 deadline_ns` | `errno` | — | yes |
| 100 | `call_reap`    | `IpcEndpoint`, `Handle` (ticket), `user_ptr` (reply), `len` | `u64` (bytes) | — | no |
| 101 | `call_cancel`  | `IpcEndpoint`, `Handle` (ticket)        | `errno` | — | no |
| 102 | `hw_node_health` | `u64 state` (`FaultDomainState`)      | `errno`       | `CAP_HW_EMIT` | yes   |
| 103 | `hw_self_node` | `user_ptr` (out: `HwSelfNode`), `len`   | `u64` (bytes) | —             | no    |
| 104 | `sched_set_priority` | `i64 pid`, `u32 priority`         | `errno`       | — (target rule + raise gate in-handler) | yes |
| 105 | `system_power` | `u32 action` | `errno` | `CAP_SYSTEM_POWER` | yes |
| 106 | `call_grant`   | `IpcEndpoint` (delegated), `IpcEndpoint` (recipient) | `u64` (handle) | `CAP_IPC_ENDPOINT` | yes |
| 107 | `boot_session_get` | —                                   | `u64` (session) | —           | no    |
| 108 | `terminal_purge` | `u32 fd`                              | `errno` | `CAP_CONSOLE_WRITE` (+ `CAP_CONSOLE_READ` in-handler) | yes |
| 109 | `thread_create` | `entry`, `u64 arg`, `len stack_len`, `u64 tls_base`, `user_ptr clear_on_exit` | `u64` (tid) | — | yes |
| 110 | `thread_exit`  | —                                       | `unit`  | —                       | yes |
| 111 | `futex_wait`   | `user_ptr uaddr`, `u32 expected`, `u64 timeout_ns` | `errno` | —             | no  |
| 112 | `futex_wake`   | `user_ptr uaddr`, `u32 count`           | `u64` (woken) | —                 | no  |
| 113 | `fs_symlink`   | `user_ptr` (target), `len`, `u32 dirfd`, `user_ptr` (link), `len` | `errno` | `CAP_FS_ACCESS` | yes |
| 114 | `fs_readlink`  | `u32 dirfd`, `user_ptr` (path), `len`, `user_ptr` (out), `len` | `u64` (bytes) | — (in-handler: `CAP_FS_ACCESS`, unless named through a directory capability) | no |
| 115 | `fs_link`      | `user_ptr` (`PathAt` existing), `user_ptr` (`PathAt` new), `u32 flags` | `errno` | — (in-handler: `CAP_FS_ACCESS`, unless named through a directory capability) | yes |
| 116 | `fs_realpath`  | `u32 dirfd`, `user_ptr` (path), `len`, `user_ptr` (out), `len`, `u32 mode` | `u64` (bytes) | `CAP_FS_ACCESS` | no |
| 117 | `port_read`    | `Handle handle`, `len port`, `u32 width` | `u64` (value) | `CAP_MMIO_MAP`       | no      |
| 118 | `port_write`   | `Handle handle`, `len port`, `u32 width`, `len value` | `errno` | `CAP_MMIO_MAP` | yes |
| 119 | `latency_watch` | `u64 budget_ns`                        | `u64` (armed budget) | —          | no      |
| 120 | `fs_lock`      | `u32 fd`, `u32 mode`, `u32 flags`, `u64 start`, `u64 len`, `u64 deadline` | `errno` | — (backing) | no |
| 121 | `fs_lock_query` | `u32 fd`, `u32 mode`, `u64 start`, `u64 len`, `user_ptr` (conflict), `len` | `u64` (bytes) | — (backing) | no |
| 122 | `cpufreq_bind` | `user_ptr` (limits)                     | `Handle`      | `CAP_CPUFREQ`           | yes     |
| 123 | `cpufreq_wait` | `Handle handle`, `u64 last_seq`, `user_ptr` (target) | `errno` | `CAP_CPUFREQ`      | no      |
| 124 | `notice_read`  | `u32 topic`, `user_ptr`, `len`          | `u64` (bytes) | —                       | no      |
| 125 | `notice_publish` | `u32 topic`, `user_ptr`, `len`        | `errno`       | — (per-topic authority) | yes     |
| 126 | `dma_quiesced` | —                                       | `u64` (bytes freed) | `CAP_MEM_DMA`     | yes     |
| 127 | `shm_create_dma` | `Handle` (`Dma` grant), `len`, `u32` (reach), `u32` (access), `u32` (caching), `user_ptr` (id, then device address out) | `u64` (base VA) | `CAP_MEM_DMA` | yes |
| 128 | `shm_grant_peer` | `Handle` (region), `IpcEndpoint`, `Handle` (ticket) | `u64` (handle) | `CAP_SHM`    | yes     |
| 129 | `call_peer_holds` | `IpcEndpoint`, `Handle` (ticket), `user_ptr` (resource) | `errno` | —              | no      |
| 130 | `peer_watch`   | `u32 op`, `user_ptr` (instance), `len`  | `errno`       | —                       | no      |
| 131 | `call_peer_node` | `IpcEndpoint`, `Handle` (ticket), `user_ptr` (node out), `len` | `u64` (bytes) | —            | no      |
| 132 | `fd_redeem_from` | `Handle` (grant), `*const ProcId grantor`, `usize len` | `u64` (fd) | —                 | yes     |
| 133 | `shm_map_from` | `Handle` (grant), `*const ProcId grantor`, `usize len`, `usize most`, `user_ptr` (len out) | `u64` (base) | `CAP_SHM` | yes |
| 134 | `touch_inject` | `u64 seat`, `user_ptr` (frame), `len`   | `u64` (bytes) | `CAP_INPUT_INJECT` | no |
| 135 | `touch_read`   | `u64 seat`, `user_ptr` (buf), `len`     | `u64` (bytes) | `CAP_INPUT_READ` | no    |
| 136 | `fs_watch`     | `u32 fd`, `u64 latency_ns`              | `errno`       | — (as `fs_readdir`) | no |
| 137 | `fs_watch_read` | `u32 fd`, `user_ptr` (buf), `len`      | `u64` (bytes) | — (as `fs_readdir`) | no |
| 138 | `port_admit`   | `IpcEndpoint` (own port), `IpcEndpoint` (server) | `errno` | —                       | yes     |
| 139 | `foreground_held` | `u32 fd`                             | `u64` (`1` held, `0` not) | `CAP_CONSOLE_READ` | no |
| 140 | `hw_node_settle` | —                                     | `errno`       | `CAP_HW_EMIT`    | no    |
| 141 | `console_adopt` | `Handle` (`Dma` grant), `u32 width`, `u32 height`, `u32 reach`, `user_ptr` (out: `HostedConsole`), `len` | `u64` (bytes) | `CAP_MEM_DMA` | yes |
| 142 | `waitset_close` | `Handle` (set)                         | `errno`       | —                       | no      |
| 143 | `port_unbind`  | `IpcEndpoint` (own port)                | `errno`       | —                       | yes     |
| 144 | `call_peer_port` | `IpcEndpoint`, `Handle` (ticket), `IpcEndpoint` (port) | `errno` | —             | no      |
| 145 | `hw_node_key_source` | —                                 | `errno`       | `CAP_INPUT_INJECT` | no    |
| 146 | `fd_grant_location` | `u32 fd`, `*const ProcId recipient`, `usize len` | `u64` (handle) | —           | no      |
| 147 | `fd_redeem_location` | `Handle` (location), `*const ProcId grantor`, `usize len`, `user_ptr` (path out), `len` | `u64` (bytes) | `CAP_FS_ACCESS` | yes |
| 148 | `console_damage` | `user_ptr` (out: `DamageRect`), `len` | `u64` (bytes, `0` when none owed) | — | no |
| 149 | `console_relinquish` | — | `errno` | `CAP_MEM_DMA` | yes |
| 150 | `share_map`    | `user_ptr` (len out)                    | `u64` (base)  | — (the spawn grant)     | yes     |
| 151 | `fs_seek_region` | `u32 fd`, `u64 offset`, `u32 region` | `u64` (offset) | — | no |
| 152 | `fs_punch`     | `u32 fd`, `u64 offset`, `u64 len`       | `errno`       | —                       | yes     |
| 153 | `fs_umask`     | `u32 mask`                              | `u64` (previous mask) | —               | no      |
| 154 | `fs_access`    | `u32 dirfd`, `user_ptr?` (path), `len`, `u32 want`, `u32 flags` | `errno` | — (in-handler: `CAP_FS_ACCESS`, unless named through a directory capability) | no |
| 155 | `volume_read`  | `u64 volume`, `u64 lba`, `user_ptr` (out), `len` | `errno` | `CAP_FS_SERVE`          | no      |
| 156 | `volume_write` | `u64 volume`, `u64 lba`, `user_ptr`, `len` | `errno`      | `CAP_FS_SERVE`          | no      |
| 157 | `volume_ctl`   | `u64 volume`, `user_ptr` (`VolumeCtl`), `len`, `user_ptr` (reply), `len` | `u64` (bytes) | `CAP_FS_SERVE` | no |
| 158 | `volume_serve` | `u64 volume`, `user_ptr` (`ServeFrame`), `len`, `user_ptr` (`ServeGrant` out), `len` | `u64` (bytes) | `CAP_FS_SERVE` | yes |
| 159 | `fsserve_offer` | `user_ptr` (`NetworkOffer`), `len`, `user_ptr` (`OfferGrant` out), `len` | `u64` (bytes) | `CAP_FS_SERVE` | yes |
| 160 | `fsserve_attach` | `u64 offer`, `user_ptr` (`NetworkAttach`), `len`, `user_ptr` (`NetworkAttachReply` out), `len` | `u64` (bytes) | — (in-service: the process and principal the offer names) | yes |
| 161 | `fsserve_ctl`  | `u64 offer`, `u32 op`                   | `errno`       | `CAP_FS_SERVE`          | no      |
| 162 | `view_bind`    | `user_ptr` (`ViewBindRequest`), `len`   | `errno`       | — (in-service)          | yes     |
| 163 | `view_unbind`  | `user_ptr` (target), `len`              | `errno`       | — (in-service)          | yes     |
| 164 | `image_attach` | `u32 fd`, `user_ptr` (`ImageAttach`), `len`, `user_ptr` (`ImageAttachReply` out), `len` | `u64` (bytes) | — (in-service: the descriptor's authority) | yes |
| 165 | `archive_read` | `u64 volume`, `u32 region`, `u64 offset`, `user_ptr` (dest), `len` | `u64` (bytes) | `CAP_FS_SERVE` | no |
| 166 | `archive_write` | `u64 volume`, `u32 region`, `u64 offset`, `user_ptr` (src), `len` | `errno` | `CAP_FS_SERVE` | no |
| 167 | `call_await`   | `IpcEndpoint`, `Handle` (ticket), `user_ptr` (reply), `len` | `u64` (bytes) | — | no |
| 168 | `volume_retitle` | `user_ptr` (`VolumeRetitleRequest`), `len` | `errno` | — (in-service: a disk image's owner, `CAP_FS_MOUNT` for a device's volume, or the user at the seat for a removable one whose root they may write) | yes |
| 169 | `volume_replay` | `user_ptr` (`VolumeReplayRequest`), `len` | `errno` (`ReadOnly`: the writes were not written, the medium no longer proving unmutated) | — (in-service, for a volume awaiting the answer: `CAP_FS_MOUNT` for any, or the process holding the seat, with `CAP_DISPLAY`, for a removable one) | yes |
| 170 | `child_origin` | `i64 pid`, `user_ptr` (origin out), `len` | `u64` (bytes) | — | no |
| 171 | `shm_grant_to` | `Handle` (region), `*const ProcId recipient`, `usize len`, `u32` (`ShareTerms`) | `u64` (handle) | `CAP_SHM` | yes |
| 172 | `code_install` | `i64 compiler`, `i64 target`, `u64 base` (in the compiler's space), `len` | `u64` (address in the target) | `CAP_JIT_MAP_EXEC` | yes |
| 173 | `fs_set_times` | `u32 dirfd`, `user_ptr?` (path), `len`, `user_ptr` (`TimesChange`), `len`, `u32 flags` | `u64` (`TimesKept`) | — (in-handler: `CAP_FS_ACCESS` of the acting identity) | yes |
| 174 | `fs_volume_stats` | `u32 fd`, `user_ptr` (out), `len` | `u64` (bytes) | — (in-handler, as `fs_stat`) | no |
| 175 | `mmio_unmap` | `u64 base` | `errno` | — (the caller's own window) | no |
| 176 | `call_destroy` | `IpcEndpoint` (own endpoint) | `errno` | — (the caller's own endpoint) | yes |
| 177 | `fd_dup` | `u32 fd` (own descriptor) | `u64` (fd) | — (the caller's own table) | no |
| 178 | `dma_context_create` | `Handle` (`Dma` grant), `u64 reach`, `*mut u64 charged` | `u64` (context handle) | `CAP_MEM_DMA` | yes |
| 179 | `dma_context_select` | `Handle` (context) | `errno` | `CAP_MEM_DMA` | no |
| 180 | `dma_context_end` | `Handle` (context) | `errno` | `CAP_MEM_DMA` | yes |
| 181 | `device_reset` | — | `errno` | `CAP_MEM_DMA` | yes |
| 182 | `system_config_read` | `u32` (document), `user_ptr` (out), `len` | `u64` (bytes) | — | no |
| 183 | `ntlm_capture` | `u32` (uid), `user_ptr` (digest), `user_ptr` (hash) | `u64` (kept: 0/1) | `CAP_USERS_READ` | yes |
| 184 | `ntlm_verify` | `user_ptr` (request), `len`, `user_ptr` (out), `len` | `u64` (bytes) | `CAP_SMB_SERVE` | yes |
| 185 | `fs_lease` | `u32 fd`, `u32 level` | `errno` | — (owner rule) | yes |
| 186 | `fs_lease_query` | `u32 fd`, `user_ptr` (status), `len` | `u64` (bytes) | — | no |
| 187 | `fs_lease_breaks` | `user_ptr` (records), `len` | `u64` (records) | — | no |
| 188 | `irq_rearm` | `IrqHandle handle` | `errno` | `CAP_IRQ_BIND` | no |
| 189 | `dma_region_map` | `Handle` (`Dma` grant or context), `Handle` (region), `user_ptr` (grantor), `len`, `u32` (reach), `u32` (access) | `u64` (device address) | `CAP_MEM_DMA` | yes |
| 190 | `dma_region_unmap` | `Handle` (`Dma` grant or context), `u64` (device address) | `errno` | `CAP_MEM_DMA` | no |
| 191 | `shm_sync` | `u64 base`, `u64 offset`, `len` | `u64` (bytes settled) | — (the caller's own mapping) | no |
| 192 | `shm_lives` | `Handle` (region) | `errno` | — (the caller's own carve) | no |
| 193 | `seat_give` | `u64 seat`, `i64 pid` (`0` = nobody) | `errno` | `CAP_SEAT_ADMIN` | yes |
| 194 | `spawn_prepare` | `user_ptr` (path), `len` | `errno` | `CAP_PROC_SPAWN` | no |

The table in `lib/abi/src/syscalls.rs` is the source of truth, and
`cargo xtask abi-check` is what enforces it.

`notice_read` (no. 124) and `notice_publish` (no. 125) are the system-notice
pair: the unprivileged, non-blocking read of a machine-wide topic's current
value, and the per-topic-authorised publish. Neither takes a capability — the
desktop topic is gated on the publisher holding a seat's live display lease and
every kernel-owned topic refuses a userland publish outright. See
[System notices](../abi/notice.md).

`fs_seek_region` (no. 151) and `fs_punch` (no. 152) are the `SEEK_DATA` /
`SEEK_HOLE` and punch-hole pair over an open file. `fs_seek_region` answers
where the next data or hole (`SeekRegion`) begins at or after an offset —
`NoData` when none does, a file's end always beginning a hole — on a handle
opened for reading; `fs_punch` makes a range read as zeros and releases its
storage, keeping the file's length, on a handle opened for writing, and is
refused `NotSupported` where the format keeps no holes. Both are gated in the
handler exactly as `fs_read` is, and they are what the copy engine
(`lib/fscopy`) keeps a sparse file's holes through.

`volume_read`, `volume_write`, `volume_ctl` and `volume_serve` (nos. 155–158)
are a user-space filesystem driver's whole reach: whole blocks of the one
volume its node's `HwResourceKind::Volume` grant names, and the offer of that
volume to the kernel. The dispatcher checks `CAP_FS_SERVE`, the class
capability of every such driver; the handler checks the grant. See
[Serving a filesystem](../abi/fsserve.md).

`fsserve_offer`, `fsserve_attach` and `fsserve_ctl` (nos. 159–161) are a
network filesystem server's offer of a volume to one program of one
principal's, that program's attach of it, and the server's word on it; `view_bind` and
`view_unbind` (nos. 162–163) show an attached volume's subtree at a further
view path and withdraw it. Each attach and bind is judged on its caller's own
authority — the presentation or target it may ask for, the volume it may bind —
so no dispatch capability gates them. See
[Network volumes](../abi/fsserve.md#network-volumes) and
[Storage namespaces](../filesystem/drives.md) §9.

`image_attach` (no. 164) attaches the volume a disk-image file holds, for the
caller that opened it: the descriptor must be the caller's own and readable,
under `CAP_FS_ACCESS`, and the volume is writable only when the descriptor
writes in place. The kernel recognises the file itself and answers the volume
it attached, the one the caller has from that file already, or the reason the
file holds nothing it attaches; the call waits for the volume's driver. See
[Disk images](../filesystem/images.md).

**Every path-taking call resolves its path one way.** A relative path starts
at the directory its `dirfd` holds: a descriptor the caller holds on a
directory or on the catalog, or `FD_CWD` for its working directory. Any other
descriptor is `NotADirectory` and an unopened number `NotFound`; an absolute
path ignores `dirfd`. The walk begins at the held node and is never spelled
out as text: `..` names the directory the walk came through, and search
permission is checked, as the caller, on every directory looked in, the start
included. A descriptor confers no authority on a walk unless it is a
**directory capability** — a directory handed on by `fd_grant` under
`GRANT_SUBTREE`, or one opened beneath such a capability. A path named
through one acts as the identity frozen into it, which holds no capability but
`CAP_FS_ACCESS`, needs none of the caller's, and stays beneath the
capability's directory: an absolute path, a `..` at that directory and a link
whose target is absolute are `PermissionDenied`. A zero ceiling makes it
read-only beneath — a write, create or truncate open, `fs_mkdir`,
`fs_unlink`, `fs_rename` and `fs_link` are `PermissionDenied` — and any other
bounds each file written there as a writable file grant is. What it opens is
held under the same capability. A call that names two paths acts as one
authority, so naming one through a capability and the other not, or through
two different ones, is `PermissionDenied`. `fs_symlink`, `fs_realpath`,
`fs_chdir`, and the path forms of `fs_set_mode` and `fs_set_owner` never act
through a capability and refuse one with `PermissionDenied`. An alias spelling (`Alias:/…` or the expanded
`alias::Name/…`) or an `id::` root names a first-class storage root and starts
there: a *machine alias* (`System:`, `Users:`, `Storage:`) is the canonical
root the `/` view projects as `/<Name>`, so `System:/Logs/a` resolves to the
same object as `/System/Logs/a` and is then subject to the identical
inode/mount-flag authorisation. The path beneath an alias root is held to
`lib/path`'s grammar, which refuses a spelling whose `..` climbs above that
root, and is then walked as typed, each `..` applied to the directory the walk
reached, as a view path's is; a name that is not a published root fails
closed with `NotFound` before the VFS is touched; session and volume aliases are
published by their owning services when those land. `fs_rename` and `fs_link`
take two names, so each is a `PathAt` record (`dirfd`, length, address) the
call reads from the caller's memory.

`fs_chdir` (no. 65) and `fs_getcwd` (no. 66) give each process a working
directory, held as a descriptor holds its node. `fs_chdir` resolves its target
as a searchable directory under the caller's real credentials and pins it, so
a rename moves the working directory with it; a refused change leaves the
directory untouched (fail closed). `AtFlags::EMPTY_PATH`, naming no path (a
null address and a zero length, as every `EMPTY_PATH` call does), makes the
directory `dirfd` holds the working directory (`fchdir`), and
`AtFlags::NO_FOLLOW` is refused, since a working directory is reached through
its links. A child inherits its spawner's working directory, as it does its
umask, unless the spawn names one or the child is a parser sandbox, which
starts at the root holding none of its spawner's directories. `fs_getcwd`
writes the path that names the directory now, however it has moved — the
whole path or `BufferTooSmall` — and a removed directory is `NotFound`; it
asks `CAP_FS_ACCESS`, since spelling the path reads every directory above
it. The per-process directory lives beside the task's streams and
limits in `kernel/core::aspace::AddressSpaceRegistry` and is released when the
task exits.

`fs_set_times` (no. 173) is `utimensat(2)`: the 40-byte `TimesChange` record
names, for the access and the modification time each, a keep, a now or an
instant, and whether an instant the volume cannot keep is held to the nearest
it can rather than refused with `TimestampOutOfRange`; the answer is
`TimesKept` — whether every instant was kept exactly. The change time moves
with any change, and a change that sets nothing is answered unchecked.
Stamping both times now needs ownership or write access; any other change
needs ownership — or, of a node whose format records no owner, write access —
and no capability overrides it. A path named through a directory capability,
or a granted descriptor, acts as the grant's frozen identity where the grant
writes and is refused where it does not; everything else acts as the caller.
`AtFlags::NO_FOLLOW` changes a final link itself and `AtFlags::EMPTY_PATH`
the node `dirfd` holds. Audited, with what each time became.

`fs_volume_stats` (no. 174) is `fstatvfs(2)`: the 48-byte `VolumeStats` of the
volume a descriptor's node lies on — block size, the reserve flag, total, free
and available blocks, inodes and free inodes — as its driver reports it at the
call. Holding the descriptor is the authority, checked as `fs_stat` checks it,
so a directory capability's holder learns how much room its folder has; a
pipe, a resource and the storage catalog lie on no volume and are
`NotSupported`.

`system_config_read` (no. 182) answers a machine settings document as it
stands: the administrator's layer, else the image's default, whole, at most
the document's `SystemConfigFile::max_len`, and nothing where neither layer
exists. Its first argument names the document: the machine configuration
(`system.conf`) or the shares (`shares.conf`); the network configuration names
the machine's hardware and addresses, so it is `PermissionDenied` here and read
only through the settings service, and an unknown document is `OutOfRange`.
The kernel reads it itself, under no authority, so it passes the document's
own world-readable inode policy on its merits; a service acting on a setting —
the fan policy, the SMB floor, the time servers, the shares — therefore trusts
no relay for it and needs no filesystem access. It is **ungated** and
unaudited: neither document holds a credential. `NotImplemented` while the
administrator's layer is not served (before the root is unlocked);
`LengthOutOfRange` for a longer document; `BufferTooSmall` for a buffer that
cannot hold the whole of it.

`ntlm_capture` (no. 183) and `ntlm_verify` (no. 184) are the kernel's part in
SMB sign-in (`plans/SHARING.md` §2). `login` offers each password it verifies
as its NT hash with the SHA-256 digest of the password record it verified
against; the kernel keeps it only for an active account whose sign-in is
waiting and whose record still has that digest, answering `1` where it was kept
and `0` otherwise. `ntlm_verify` takes an `NtlmVerifyRequest` — the account
name and domain the client sent, the challenge the server issued, the client's
`NTProofStr` and NTLMv2 blob — and answers an `NtlmVerified`: the account's
uid, gid and groups, the session base key, and the target name inside the
proof, if any. Every refusal short of a cooldown is `PermissionDenied` and
costs a proof's work; an account cooling down after wrong proofs is `Busy`,
answered without checking. Both are audited; no NT hash ever leaves the
kernel.

`fs_lease` (no. 185) and `fs_lease_query` (no. 186) hold and observe a lease
on the open file description behind a descriptor
([leases](../filesystem/leases.md), `plans/LEASES.md`). `fs_lease` takes,
raises, lowers or releases it and acknowledges a break; a raise needs a
regular file the identity the descriptor acts as owns, judged under the
volume's driver lock, and is refused `Busy` while another process's open
stands in its way or a break of it is pending. Releasing and lowering ask
nothing. `fs_lease_query` writes the `LeaseStatus`; a short buffer is
`BufferTooSmall`. A pipe, a directory, a one-file grant and a network
volume's file hold no lease (`NotSupported`). Every call of `fs_lease` is
audited, and every take carries a `LEASE_TAKEN` record naming the node.
`fs_lease_breaks` (no. 187) writes a `LeaseBreakRecord` — descriptor and
status — for each of the caller's descriptors whose lease has a break
pending, in descriptor order and as many as the buffer holds; a buffer it
fills may have more to come, so a caller asks again with more room, since the
`LeaseBreak` member tells of each move only once. `UnlinkFlags::NONBLOCK` and
`RenameFlags::NONBLOCK` make a name change start the break of a lease in its
way and fail `WouldBlock` rather than wait, as `OpenFlags::NONBLOCK` does for
an open; any of them asked once the break has run out lowers the lease itself
and goes ahead.

`fs_access` (no. 154) is `faccessat(2)` under the caller's real identity:
whether the node a path reaches grants every `Access` bit asked (`READ`,
`WRITE`, `EXEC`), or, with none, whether it can be reached at all. It answers
what the operation itself would meet, so `WRITE` through a read-only
projection is `ReadOnly` and `EXEC` of a regular file through a `noexec` one
is `PermissionDenied` even where the node allows them. `AtFlags::NO_FOLLOW`
asks about a final link itself; `AtFlags::EMPTY_PATH` asks about the node
`dirfd` holds, as the identity that descriptor's own operations act as, judged
on the mode as the path form judges it, so the owner of a read-only file is
told it is read-only whichever form asks. It changes nothing and is not
audited.

`fs_unlink` (no. 55) and `fs_rename` (no. 57) can state what they expect to
act on, so a tool removing or moving what it has inspected never acts on a
node put at that name since. `UnlinkFlags::EXPECT_NODE` and
`RenameFlags::EXPECT_NODE` carry the address of a `NodeExpect` naming only the
node, by the volume it lives on and its number there, every other field zero;
`UnlinkFlags::EXPECT_UNCHANGED` one naming it as `fs_stat` described it, its
length, content generation and modification and change stamps included. A
node of another volume never meets an expectation, so a medium swapped in
under the same name is never acted on in place of the one looked at. The expectation is checked under the volume's lock
with the change itself: a name that no longer meets it is `Stale`, and
nothing is removed or moved. The `expect` slot is null exactly when no
expectation bit is set, and anything else is `OutOfRange`.

`fs_set_mode` (no. 74) is the `fchmodat(2)` shape: it rewrites the permission
bits (the `rwx` triads plus setuid/setgid/sticky, at most `FS_MODE_MASK` =
`0o7777`) of the file or directory at a path, leaving ownership, ACL, and
any capability gate untouched. `AtFlags::NO_FOLLOW` names a final link
itself, and `AtFlags::EMPTY_PATH` with no path the node `dirfd` holds
(`fchmod`), decided as the caller whoever opened the descriptor. A mode word carrying any higher bit is
refused at dispatch with `OutOfRange` — never silently masked. The
per-inode rule is the secured VFS's: only the inode's **owner** may change
its mode (write access does not imply chmod, and holding a capability grants
no override), the covering mount must be writable, and a node carrying a
`required_cap` gate demands that capability for this change as for any other
access. The `chmod` command app and `fstree`'s mode editor are its callers.

`fs_open` (no. 46) and `fs_mkdir` (no. 54) take the mode a create asks for. It
must fit `FS_MODE_MASK`, and an open without `OpenFlags::CREATE` passes `0`;
dispatch refuses anything else with `OutOfRange`. `CREATE | DIRECTORY |
EXCLUSIVE` with neither access bit makes a directory as `fs_mkdir` does and
answers it open, bound to the directory it made rather than to whatever the
name holds later; `CREATE | DIRECTORY` without `EXCLUSIVE`, or with `READ`,
is `OutOfRange`. The node is born with that
mode less its process's file mode creation mask, and a link with `0o777`.
Made in a setgid directory it takes the directory's group, a directory its
setgid bit too, and a file keeps setgid only in a group its creator belongs
to; anywhere else it takes the creator's own group
([permissions](../filesystem/permissions.md)). `fs_umask` (no. 153) sets the
mask and returns the one it replaces, or with `FS_UMASK_QUERY` returns it
unchanged; a mask carrying a bit past `FS_UMASK_BITS` is `OutOfRange`. The
mask is per process, `0o022` in PID 1, inherited at spawn beside the working
directory and dropped at exit. It needs no capability and is not audited: it
decides only what the process's own creates are born with.

`fs_symlink` (no. 113) and `fs_readlink` (no. 114) are the `symlink(2)` /
`readlink(2)` pair. `fs_symlink` takes the **target first**, then the link's
own `dirfd` and path: the target is the link's stored body, so it is bounded by
`FS_SYMLINK_MAX`, UTF-8-checked, and grammar-checked, but never resolved —
it may be relative and may carry `.`/`..`, and the resulting link may
legitimately dangle. Creating one therefore authorises only the right to add
a name in the link's own parent and grants **no** authority over what it
names; authority is decided at each later *use*, per component, under the
caller's attested identity. It mutates the namespace, so it is audited.
`fs_readlink` never follows the final component and returns the target's byte
length, refusing an undersized buffer with `Errno::BufferTooSmall` rather
than handing back a truncated path that would name somewhere else; it is a
pure read and is not audited per call. A path that is not a link is
`Errno::OutOfRange`, and a mount whose format has no link object type is
`Errno::NotSupported` — never an approximation. There is no `lstat` operand:
`fs_stat` is fd-based, so the follow posture is fixed once, at open, by
`OpenFlags::NO_FOLLOW`, and every operation served for that descriptor is on
the node that open reached — so a stat can never contradict its own open. A
`NO_FOLLOW` open asking for byte access to something that really is a link is
`Errno::LinkLoop`; the resolve-only handle is the `lstat` posture. The design
is `plans/SYMLINKS.md`; the resolution rules are
`docs/src/filesystem/overview.md`.

`fs_rename` (no. 57) moves a name within one volume, each end a `PathAt`. An
empty `RenameFlags` word is POSIX `rename(2)`: an occupied destination is
replaced, kind for kind.
`RenameFlags::NO_REPLACE` is `renameat2(RENAME_NOREPLACE)`: the move is
refused with `Errno::AlreadyExists` when the destination names any entry but
the source's own, decided by the VFS under the volume's lock with the volume's
own matching rule — so a name created after the caller looked is never
destroyed, a sibling differing only in case is a clash on a volume that
ignores case, and a re-spelling of the source itself (`Foo` to `foo`) renames
it. Every rename the user types or a file manager plans uses it; a publish
that means to replace (a settings store, an overrides file) passes the empty
word.

`fs_link` (no. 115) adds a **second name** for a node that already has one —
POSIX `linkat(2)`. Each operand is a `PathAt`, and with an empty
`LinkFlags` word *neither* final component is followed, so the inode that
gains a name is the one the caller spelled and a symbolic link planted on the
way cannot redirect the new name onto an object the caller never asked for;
`LinkFlags::FOLLOW` is the `linkat(AT_SYMLINK_FOLLOW)` posture `ln -L` asks
for, and the **new** name is never followed under either. The new name is
authorised as an ordinary create in its own parent and confers no authority
the caller did not already hold. Its own refusals are `Errno::IsADirectory`
(the tree must stay a tree, so a directory never gains a second name — the
VFS's refusal, not each format's), `Errno::CrossVolume` (a directory entry
addresses an inode in its own backing), `Errno::TooManyLinks` (the format's
fixed per-inode count would overflow, never wrapped), and
`Errno::NotSupported` on a format holding one name per node. It mutates the
namespace, so it is audited.

`fs_realpath` (no. 116) canonicalises a path: every symbolic link followed,
every `..` applied to the nodes the walk really traversed, and the one path
that names the result returned in the caller's own namespace. It is the
kernel's **one** canonicalisation, and the reason a tool must not write its
own — the physical `..`, the shared hop budget that answers a cycle with
`Errno::LinkLoop`, the search-permission check on every directory the
resolution passes through, and the rule that a link cannot resolve outside
what its mount projects are all properties of that walk, and a userland copy
disagreeing by one of them would print a path the kernel resolves elsewhere.
The `mode` operand is a `RealpathMode` value — `Existing` requires every
component to exist, `Final` lets the last be absent, `Missing` lets any be —
and an undefined value fails closed with `Errno::OutOfRange` at dispatch. The
answer holds no `.`, no `..`, and no link, is written without a terminator,
and is always a path the same kernel would accept back; an `out` too small
for the whole path is `Errno::BufferTooSmall` rather than a prefix naming a
different node. It is a pure read and is not audited per call. `readlink
-f`/`-e`/`-m` and `ln -r` are its userland consumers.

`fs_set_owner` (no. 96) is the `fchownat(2)` shape: it reassigns the
owning user and/or group of the node at a path, or, under the same `AtFlags` as
`fs_set_mode`, of a final link itself or of the node `dirfd` holds, decided as
the caller. Either `uid` or `gid` may be
`FS_OWNER_UNCHANGED` (`0xFFFF_FFFF`, the `(uid_t)-1` convention) to leave that
field alone; a call changing neither is a well-formed no-op. Unlike
`fs_set_mode`, it is a **privileged** operation, and the rule is the secured
VFS's, applied under the caller's kernel-attested credential: reassigning the
**uid**, or setting a **gid** the caller is not a member of, requires
`CAP_FS_CHOWN` (the Unix `CAP_CHOWN` analogue, held by the administrator
ceiling); without it, only the node's **owner** may change the group, and only
to a group they already belong to (the unprivileged `chgrp`). Any successful
change **clears the set-user-ID bit** (and the set-group-ID bit of a
group-executable node — a set-group-ID directory keeps it), so a reassigned
file can never carry a stale set-*id* escalation, and the covering mount must
be writable. The dispatch gate is the coarse `CAP_FS_ACCESS` like the other
path calls; the privileged per-inode check is deeper, in the VFS. It fails
closed — a refused change leaves the node's ownership exactly as it was — and
is audited. The `chown` command app and the file manager's Info window
are its callers.

The `fs_attr_*` family (nos. 84–87) is the extended-attribute surface — the
`fgetxattr`/`fsetxattr`/`flistxattr`/`fremovexattr` shapes over the per-inode
`namespace.rest` store `lib/fsmeta` defines and `docs/src/filesystem/arxfs-spec.md`
§21 specifies. Each acts on the node an open descriptor holds, so a caller
opens the node (a resolve-only open suffices, `NO_FOLLOW` reaching a link
itself). A read or listing is decided as a byte read through the descriptor
is where it is open for reading or lies beneath a directory capability, whose
holder could open the node for reading there, so a holder with no filesystem
capability can read what type a delegated document, or a served folder's
file, is; through any other descriptor it is decided as the caller. A change
through a grant that writes is decided as the grant's identity, is refused
through one that does not, and through any other descriptor is decided as the
caller. A
descriptor on something other than a node is `OutOfRange`; on the catalog,
which stores no attributes, a read or listing is `NotSupported` and a change
`ReadOnly`. A key carries `1..=FS_ATTR_KEY_MAX` (255) bytes and a value at
most `FS_ATTR_VALUE_MAX` (3072) opaque bytes; both bounds are refused at
dispatch with `LengthOutOfRange` before any user memory beyond them is read.
The secured VFS makes every decision: the ordinary namespaces (`user`, the
foreign presets, `tairix`) follow the node's own read/write permissions
(`required_cap` included), while the privileged namespaces (`system`,
`trusted`) are reserved — refused on every call, and omitted from the listing
without leaving an index gap — until the service that holds their dedicated
capability introduces it. An absent attribute reads as `NoData` (a value may
legitimately be empty, so absence is never an empty read); a too-small output
buffer is `BufferTooSmall`, never a truncation; `fs_attr_list` yields one key
per call by index, returning `0` past the last visible attribute; and a mount
whose on-disk format stores no attributes (FAT32, ext4) answers every call
with `NotSupported`, decided per driver through the `FilesystemAttrs` facet.
Mutations are one copy-on-write driver transaction and are audited;
`fstree`'s attributes editor is the first caller.

`port_resolve` (no. 75) resolves a published port name to its live IPC
endpoint id — how a process reaches a *well-known* service port (a system
service rendezvous) without a compiled-in endpoint number. The
kernel bounds the length against `PORT_NAME_MAX_LEN` before touching user
memory, copies the name in through the validated `copy_from_user` boundary,
validates it with `PortName::from_ascii`, and resolves it against the live
named-port registry ([the IPC page](./ipc.md#well-known-names)); an
unpublished name fails closed with `NotFound`. Like the other pure
observers it is unprivileged and unaudited — resolution grants nothing, and
every send to the returned endpoint is still capability-checked at the
port.

`pointer_inject` (no. 78) and `pointer_read` (no. 79) are the pointer
analogues of `key_inject` (no. 22) and `keyboard_read` (no. 25): the same
seat-addressed, capability-gated pair, carrying one fixed-width
`PointerInput` record (`lib/abi/src/input.rs`) per call. The record is
device-resolved but screen-independent — a relative displacement
(`MovedBy`) or a resolved button edge, never an absolute position: only
the seat owner (the desktop session, which owns the compositor) knows the
screen extent, so it accumulates and clamps displacements into the
on-screen pointer position; a driver needs no display-geometry authority.
A pointer-input driver holding `CAP_INPUT_INJECT` injects each decoded
motion, button edge, or scroll tick for the seat its device belongs to
(the desktop scrollbar consumes the scroll record), with `at_ns`, when its
device reported it, or `POINTER_EDGE_UNTIMED` where the driver cannot say
— the time the seat's chatter filter measures a button edge by, held to no
later than the call; the kernel copies the
record in
through the validated boundary, decodes it fail-closed, and the seat
registry routes it by who holds the seat — a held seat's record is queued
on its bounded per-seat pointer channel, an unowned seat's record is
consumed and discarded (the text console has no pointer consumer; the
driver never learns, and never chooses, the destination). The seat owner
drains the channel with `pointer_read`, one `TimedPointer` (the record and
when it happened: the stated device time, else its arrival) per call, gated on
`CAP_INPUT_READ` **and** owner-gated against the live seat lease exactly like
`keyboard_read` — a non-owner (even one holding the capability) is refused
with `SeatNotOwner`/`SeatRevoked`, so no other session can observe the pointer
stream. Every seat read copies its record straight from the channel to the
reader and takes it only once it has landed, so a record the reader's buffer
refuses stays first in the channel. Both are unaudited per event like the other high-volume stream
calls; the first delivered event of each input kind emits that kind's
one-shot `INPUT_DELIVERED` liveness witness (`kind=key` / `kind=pointer`,
at most one each). Wrappers: `tairix_rt::pointer_inject` /
`tairix_rt::pointer_read`; C stubs `tairix_sys_pointer_inject` /
`tairix_sys_pointer_read`.

`touch_inject` (no. 134) and `touch_read` (no. 135) are the touch pair, gated
and routed as the pointer pair is, carrying one fixed-width `TouchFrame`
(`lib/abi/src/touch.rs`) per call: every contact on one touch surface in one
scan ([Input events](../abi/input.md)). The kernel validates the frame and
stamps it with the injecting process and its monotonic arrival over whatever
the driver wrote, so the seat's recogniser can follow each surface by its true
injector and time a tap by when its frames arrived. A held seat queues the
frame on its bounded touch channel (the oldest dropped when full); an unowned
seat discards it. Both staging copies are wiped on every exit, as a key's is: a
touchscreen's contacts can spell what was typed on an on-screen keyboard. The
first delivered frame emits `INPUT_DELIVERED` with `kind=touch`. Wrappers:
`tairix_rt::touch_inject` / `tairix_rt::touch_read`; C stubs
`tairix_sys_touch_inject` / `tairix_sys_touch_read`.

`resource_open` (no. 67) is the resource-reference analogue of `fs_open`
(`plans/ALIAS.md`, `plans/SHELL.md` P5). A resource reference
(`sys:random`, `sys:null`, …) names a typed *non-filesystem* resource — there
is no `/dev`, `/proc`, or `/sys` — so the call copies the reference in, parses
it with the single shared reference parser (`lib/resref`, never a second
parser), and resolves it through the capability-checked namespace resolver in
`kernel/core::resource`. Authorisation is per namespace and selector, so the
call carries **no** blanket dispatcher capability: an unprivileged resource
(`sys:random`, `sys:null`) needs none, while a privileged namespace is checked
against the kernel-attested caller inside the resolver and fails closed. Only
the `sys:` namespace's unprivileged members are served today; every other
namespace has no resolver wired yet and fails closed (`NotImplemented`) rather
than fabricating a resource — resolvers are added in place as their consumers
land. On success the call records a **resource-backed** descriptor in the
caller's per-process table, drawn from the *same* number space as `fs_open` so
a resource fd can never collide with a file fd. That descriptor is read and
written with `fs_read` / `fs_write` (positional) or `stream_read` /
`stream_write` (sequential) and released with `fs_close`, exactly as a
file handle is; the one shared read/write handler dispatches on the descriptor's backing
(a node routes through the secured VFS and still requires `CAP_FS_ACCESS`; a
resource routes to its subsystem — `sys:random` streams the CSPRNG reserve
`random_get` draws from, `sys:null` reads as end of stream and discards
writes). `fs_readdir` / `fs_stat` / `fs_truncate` / `fs_sync` on a
resource-backed descriptor fail closed (`OutOfRange`) — those are filesystem
operations with no meaning for a resource.

**A file descriptor is bound to a node.** `fs_open` resolves, authorises and
pins the node its path reaches, and the open file description holds it for
its whole life (`plans/OPENFILE.md`): a rename takes the node with it, a new
file or a planted link at the old name is another node the descriptor never
reaches, and an unlinked file stays readable through it until its last
descriptor closes, its storage freed then. No operation on it resolves its
path again. The catalog of attached volumes (`/Storage`), which no volume stores,
opens as a descriptor of its own that lists and describes the catalog and
holds nothing to flush. A descriptor whose volume was detached by force,
recovered or re-inserted, or whose view mount left the table, answers `Stale`
to its reads, writes, metadata and lock requests until it is closed, and never
reaches what is attached under its old name later. `fs_close` releases the
node's pin at once when its volume is free and otherwise leaves it to the
write-back flusher; every other release — an exit, an unmap, a spawn unwind —
leaves it to the flusher, or, on a volume a user-space server serves, to the
next operation on that volume.

**The descriptor decides the identity**, so every call operating a
descriptor's contents is ungated at the dispatcher and applies the backing's
own check in the handler: `fs_read`, `fs_write`, `fs_close`, `fs_stat`,
`fs_volume_stats`, `fs_truncate`, `fs_sync`, `file_map`, and the attribute
reads `fs_attr_get`
and `fs_attr_list` through a descriptor open for reading. The mode and owner
changes that name a descriptor — `fs_set_mode` and `fs_set_owner` with
`EMPTY_PATH` — act as the caller instead, as `fchmod(2)` does, so a
descriptor conferred at spawn never lends its opener's ownership. An
attribute change, `fs_attr_set` or `fs_attr_remove`, acts as a time change
through a descriptor does: as a grant's identity where the grant writes,
refused where it does not, and as the caller through any other descriptor,
so a holder trusted to rewrite a node keeps what it is. A descriptor the caller opened itself acts as the caller's own live
identity, so a capability narrowed by `cap_delegate` stops working at its next
call. One conferred at spawn or granted by `fd_grant` acts as the identity
frozen into it then, and a grant carries its extent ceiling. Either way
`CAP_FS_ACCESS` is required of that identity, so nothing widens; what it buys
is that reading `sys:random` never demands filesystem access, and that the
holder of a one-shot delegation — which may legitimately hold no filesystem
capability at all — can use the whole descriptor rather than only read it.
Every byte operation re-checks the node's capability gate, mode and ACL as
that identity, except that the mode and ACL re-check is skipped where the
identity owns the node and the descriptor is not a grant: an owner may restore
any bit, so exempting it protects nothing, and it is what POSIX needs of a
file created and then made read-only. A grant never has the exemption, so the
owner's chmod revokes it. Search permission above a held node is never
re-checked: a descriptor is not a name. `fs_readdir` lists a directory
capability as its frozen identity and anything else as the caller, who needs
`CAP_FS_ACCESS`. `fd_grant`'s `flags` holds `GRANT_FILE_ONLY` to delegate only
a regular file, refusing a pipe end or anything else with `OutOfRange`, judged
from the node the descriptor pinned, so the check reads no volume: what a relay
that promises its recipient a document mints with. `GRANT_SUBTREE` delegates a
directory, and only a directory, as a capability floored at itself: a relayed
capability is floored at the directory relayed and keeps the lesser ceiling,
so it only narrows. It is redeemed as a directory descriptor with the access
it was opened with — none, as `tairix_rt::Dir` opens one, included — since
listing and opening beneath it are checked as its frozen identity. A
directory without the flag, both flags, and any other bit are refused.

**Every descriptor counts against `open-files`.** The `LimitKind::OpenFiles`
soft bound — one descriptor per 64 KiB of installed RAM, at least 1024, by
default — caps the whole table: `fs_open`, `resource_open`, `fd_redeem`,
`fd_redeem_from`, `fd_dup`, `pipe_create` and `pty_create` past it answer
`LimitExceeded` and record nothing (a refused redemption stays pending). A
pair is two places or none. The standard streams a spawner wires into a child
are counted but never refused, since the spawner decides what a child starts
with. `fd_grant` holds the pipe ends a process has in flight to the same bound.

`fs_readdir` reads a directory **a batch at a time**, as `getdents` does. It
writes as many whole `DirEntry` records as fit into `buf` — at most
`READDIR_BATCH_MAX` bytes a call — from the open description's listing
position, advances the position, and returns `0` at the end. `from` is
`ReaddirFrom::Next` or `ReaddirFrom::Start`, which restarts the listing in the
same call; any other value is `OutOfRange`. A listing is the directory's own
entries, then the covered mount points beneath it that the volume holds no
entry for, in name order.

- The position lives in the open file description, so there is no cookie to
  forge, and descriptors sharing a description share it. Calls on one
  description serialise on it.
- A call costs the kernel what its buffer holds, never the whole directory:
  the batch is staged, the mount's lock is held for that batch alone, and the
  records are copied out after it is released. The position moves only once
  they reach the caller, so a failed copy loses no entry.
- `BufferTooSmall` means the next record alone does not fit, and leaves the
  position where it was.
- The listing is of the directory the descriptor is bound to, however it has
  been renamed since; a removed one lists nothing. `Stale` means the
  descriptor no longer reaches it.
- The stream keeps the POSIX contract: an entry present for the whole listing
  is returned exactly once, and one added or removed meanwhile may or may not
  be. Each filesystem driver's cursor upholds it (`docs/src/abi/driver_traits.md`).

`fs_sync` (no. 53) is the **durability barrier** a program calls before it
treats its data as safe against power loss. It is a real guarantee, not a
cosmetic no-op: the mounted volume pushes any buffered metadata and data to
its block device and then forces the device's own **volatile write cache** to
stable media (virtio-blk `VIRTIO_BLK_T_FLUSH`, SCSI `SYNCHRONIZE CACHE`),
returning only once the device confirms the commit. A completed `fs_write`
alone does *not* imply durability — the device may hold the bytes in a
volatile cache until a flush lands — which is why `fs_sync` exists as a
distinct call. It fails closed (`Io`/`DeviceFault`) on a device that cannot
confirm the commit rather than reporting durability it cannot vouch for. The
device-flush primitive is one definition on the `Block` driver trait
(`Block::flush`), forwarded through every block wrapper (partition window,
block cache, shared handle, the removable-volume journal) so a filesystem
confined to a partition still reaches the real device. The fd only proves the
caller holds a live handle on the mounted volume; the flush itself is
volume-wide, so a resource-backed descriptor fails closed (`OutOfRange`), and
the catalog's, which stores nothing, has nothing to flush.

A program that never calls it is not left unbounded. A filesystem that batches
commits keeps one transaction open for the next operation to join, and the
kernel's **write-back flusher** (`kernel/core::fs::writeback`) publishes a
volume that falls quiet within its device class's window — 30 s removable, 15 s
rotational, 5 s solid-state and paravirtual — by making the same call the driver
sees for an `fs_sync`. It is event-driven rather than a sweep: each driver names
its transaction's deadline as the transaction opens and names its absence as it
closes, so one task parks until the soonest deadline any mounted volume
published and a machine with no dirty volume takes no wakeup at all. Every
orderly teardown flushes ahead of it — `system_power` (no. 105) syncs every
mounted volume before the platform stops, and a volume detach flushes the
filesystem before the device — so the timer bounds only the *unattended* case.

### Capability matrix

The dispatcher consults `kernel/sec`'s `TaskCapabilities::has` against
the syscall's `required_capability` before any handler runs. Where *which*
capability is required depends on the request's own content the entry is
marked "checked in-handler", and the handler checks it before touching
state. The matrix is exhaustive — anything not listed below is ungated:

| Capability         | Syscalls gated by it       |
| ------------------ | -------------------------- |
| `CAP_USER_ADMIN`   | `cap_revoke`, `users_admin` |
| `CAP_IRQ_BIND`     | `irq_bind`, `irq_wait`, `irq_rearm` |
| `CAP_CONSOLE_WRITE`| `stream_write` (console-backed descriptors only, checked in-handler), `console_count`, `terminal_purge` |
| `CAP_PROC_SPAWN`   | `spawn` (checked in-handler: required by every non-sandbox spawn, and admits a sandbox spawn too), `spawn_prepare` |
| `CAP_SANDBOX_SPAWN`| `spawn` (checked in-handler: canonical parser-sandbox blocks only) |
| `CAP_CONSOLE_READ` | `stream_read` (console-backed descriptors only, checked in-handler), `stream_input_mode`, `console_foreground`, `foreground_held`, `terminal_purge` (checked in-handler, in addition to the dispatcher's `CAP_CONSOLE_WRITE`) |
| `CAP_USERS_READ`   | `users_db_read`, `users_db_wait`, `ntlm_capture` |
| `CAP_INPUT_INJECT` | `key_inject`, `pointer_inject`, `touch_inject` |
| `CAP_DISPLAY`      | `display_acquire`, `display_release` |
| `CAP_SEAT_ADMIN`   | `seat_switch`, `seat_revoke`, `seat_give`, and `spawn` with `SPAWN_FLAG_SEAT` (checked in-handler) |
| `CAP_INPUT_READ`   | `keyboard_read`, `pointer_read`, `touch_read` |
| `CAP_SHM`          | `shm_create`, `shm_map`, `shm_map_from`, `shm_grant`, `shm_grant_peer`, `shm_grant_to`, and `shm_create_dma` and `dma_region_map` (checked in-handler, in addition to the dispatcher's `CAP_MEM_DMA`) |
| `CAP_IPC_ENDPOINT` | `call_grant` (the dispatch gate); also the per-endpoint gate a grant-restricted endpoint's *senders* must hold, enforced in `ipc_call`/`call_post` alongside the per-endpoint grant |
| `CAP_MMIO_MAP`     | `mmio_map`                 |
| `CAP_MEM_DMA`      | `dma_alloc`, `dma_free`, `dma_quiesced`, `shm_create_dma`, `console_adopt`, `console_relinquish`, `dma_context_create`, `dma_context_select`, `dma_context_end`, `device_reset`, `dma_region_map`, `dma_region_unmap` |
| `CAP_SYSINFO_HW`   | `hw_tree_read`, `hw_tree_wait` |
| `CAP_SYSINFO_INTROSPECT` | `sysinfo_introspect` |
| `CAP_LOG_EMIT`     | `log_emit`                 |
| `CAP_HW_EMIT`      | `hw_emit_node`, `hw_remove_node` |
| `CAP_FS_ACCESS`    | `fs_symlink`, `fs_realpath`, `fs_set_mode`, `fs_set_owner`, `fs_chdir` (the path-taking calls that never act through a directory capability), `fs_getcwd`, `fd_grant`, `fd_redeem_location`, and — enforced *in the handler* against the identity a node-backed descriptor acts as: the caller's own, or the one frozen into a conferred or granted descriptor — `fs_read`, `fs_write`, `fs_close`, `fs_stat`, `fs_volume_stats`, `fs_truncate`, `fs_sync`, `fs_seek_region`, `fs_punch`, `fs_lock`, `fs_lock_query`, `file_map`, `fs_attr_get` and `fs_attr_list` — as that identity through a descriptor open for reading, as the caller's own otherwise — and `fs_attr_set` and `fs_attr_remove`, as a writing grant's identity, as the caller's own through any other descriptor; every attribute call is admitted before its key or value is copied in; and in the handler against the caller, or the identity frozen into the directory capability a path is named through or a listing reads: `fs_open`, `fs_readdir`, `fs_watch`, `fs_watch_read`, `fs_mkdir`, `fs_unlink`, `fs_rename`, `fs_readlink`, `fs_link`, `fs_access`, and `fs_set_times`, whose descriptor form acts as a writing grant's identity |
| `CAP_FS_CHOWN`     | `fs_set_owner` (the privileged per-inode rule inside the VFS: reassigning the uid or setting a non-member gid; the coarse dispatch gate stays `CAP_FS_ACCESS`) |
| `CAP_FS_SERVE`     | `volume_read`, `volume_write`, `volume_ctl`, `volume_serve` (each also needs the caller's grant on the volume it names), `fsserve_offer` (from an attested application alone), `fsserve_ctl` |
| `CAP_TIME_SET`     | `wall_time_set`            |
| `CAP_SCHED_REALTIME` | `sched_set_realtime`     |
| `CAP_SYSTEM_POWER` | `system_power`             |
| `CAP_PROC_CONTROL` | `signal`, `sched_set_priority` (both enforced *in the handler*: the capability is one tier of the per-target rule — own child, else same principal, else this capability — so the dispatcher cannot gate the call flat; `sched_set_priority` additionally requires it for any *raise*) |
| `CAP_JIT_MAP_EXEC` | `code_install`              |
| `CAP_SMB_SERVE`    | `ntlm_verify`               |

The `CAP_IRQ_BIND` rationale, the wake-up contract, and the failure
modes are documented in
[`security/irq.md`](../security/irq.md).

A future syscall that needs e.g. `CAP_DRV_LOAD` lands as a new entry in
the table and a new row here; existing rows never move.

`mmio_map` (no. 26) maps a **granted** device MMIO register window into the
calling driver's own address space (`plans/PI.md` P10 chunk 5d-0 — the
`DriverHost` MMIO/DMA surface reachable over IPC). A user-space driver does
not pass a raw physical address: its `handle` argument is an unforgeable,
kernel-issued device-resource grant it received for the hardware-tree node
it binds (one grant per `tairix_abi::hwtree::HwResource` the node requested,
`AGENTS.md` §18.3), and its `offset` / `len` arguments name the sub-region
*within* that grant to map. The handler resolves the handle **against the
calling task** through the per-task device-resource grant table that lives in
`kernel/core::aspace::AddressSpaceRegistry` (minted at driver admission via
`AddressSpaceRegistry::mint_grant`, resolved by `AddressSpaceRegistry::grant`,
and reclaimed when the task is withdrawn on exit — the same per-process
lifecycle as the task's streams and limits) — a handle minted for another
task, or an unknown handle, resolves to nothing and is refused with
`NotFound`, exactly the forgery defence `irq_wait` applies to its binding
(`AGENTS.md` §5.4) — confirms the grant names a window
(`HwResourceKind::is_window`: a register, scan-out or bus window, or a
device's memory region; else `OutOfRange`), confirms
`[offset, offset + len)` lies wholly inside that window
(`kernel/core::devres::mappable_subwindow`, else `OutOfRange`), and maps
**only** that sub-region through the architecture
`kernel/core::devres::MmioMapFacility` producer, returning its base user
virtual address. The memory type follows the grant
(`devres::MmioMemoryKind::of_mapping`): registers caching disabled and a
scan-out surface write-back or write-combining as its backing says, for a
`caching` of `0` (`RegionCaching::arg(None)`); a part of a device's memory
region takes the `RegionCaching` the driver passes — the caching the device
states for that part, write-back, write-combining, or uncached (mapped as
device memory) — since a cached alias of memory the device keeps uncached
loses writes. A region mapped with no caching, or any other grant mapped with
one, is `NotSupported`, and an unknown caching is refused at dispatch with
`OutOfRange`. Mapping a bounded sub-region rather than the whole grant is
what lets a driver granted a large outbound bus aperture (the BCM2711 PCIe
1 GiB outbound window) map just the single BAR it enumerated, instead of the
whole window — which would exhaust the per-task MMIO virtual window and fail
closed with `OutOfMemory` (`AGENTS.md` §24.1). A driver therefore never
reaches physical memory the kernel did not grant it (`AGENTS.md` §4 — no
ambient authority). It is
gated on `CAP_MMIO_MAP` and **audited** (a low-volume, security-relevant
grant of direct hardware access). A task with no minted grant resolves to
nothing (`NotFound`), and the mapping mechanism defaults to a fail-closed
NULL producer (`NULL_MMIO_MAP_FACILITY` → `NotImplemented`), so a kernel
that installs neither the grant-minting driver-spawn path nor the
`kernel/mem` live-mapping producer denies every `mmio_map` rather than
mapping (`AGENTS.md` §2.9). Both are now landed: the live-mapping producer
(`LiveMmioMap`) and the driver-spawn grant minter (the privileged
`KernelSpawnCtx` mints one grant per the matched node's requested
`HwResource` at admission — `plans/PI.md` P10 chunk 5d-2-ii).

No window grant names memory. The registry holds the machine's memory as the
boot found it (`kernel/core::sysmem::SystemMemory`: every range firmware
describes as memory of any kind, and the kernel image) and refuses a window
any page of which holds some, unless all of them lie in memory the kernel
itself gave a device — the QEMU `virt` ramfb surface the boot display
publishes, which is whole pages. A driver whose node names such a window is
refused admission with `PermissionDenied` and the refusal is audited
(`DEVICE_WINDOW_OVER_MEMORY`, 4315), so neither a firmware description nor a
bus driver's child placing a device over RAM can hand a driver the kernel's
frames or another process's. A boot that cannot describe its memory grants
no window at all.

A device whose own translation unit makes its owner's domains current in
turn — the Raspberry Pi 4's GPU (`plans/GPU.md` GP9.4) — is driven through
four more calls, each on the caller's own node. `dma_context_create` (no.
178) makes a context from the driver's `Dma` grant: a domain of device
addresses below all the table a stated reach needs holds — at least that
reach, short of it only past what the unit reaches — its table charged
against the driver's address-space limit until its grant leaves the table —
ended, or revoked with the node — and the bytes it costs written to
`charged` before anything is charged or made, so a driver can charge them to
the client it makes the context for, answered as a `DmaContext` grant that
`dma_alloc`, `shm_create_dma`, `dma_free`, `dma_region_map` and
`dma_region_unmap` take in the `Dma` grant's place, what they map lying in that
domain under the grant it was made from.
The first domain is charged likewise, once, at the driver's first carve,
context, select or reset, until the driver ends or its node leaves the tree;
a call that cannot be charged is refused with `OutOfRange` and makes
nothing. `dma_context_select` (no. 179) makes one current, the `Dma` grant
naming the first, the device's traffic drained once and the faults the last
one raised recorded; a switch that fails, or one whose stream the kernel
silenced for a fault storm before it is answered, found by its own drain or
another's, leaves its memory traffic reaching nothing, every select
answering `DeviceFault`, until a reset; one the heap cannot record answers
`OutOfMemory`, the device untouched; and one another call switched past, or
reset, before it was confirmed answers `Busy`. `dma_context_end` (no. 180)
ends one neither current, still mapping anything, nor perhaps walked after a
switch that failed (`Busy`), crediting its charge back; one whose unit cannot
confirm it gone answers `DeviceFault` and stays, for a later call to end, and
every context ends with its driver. `device_reset` (no.
181) cycles the reset the kernel holds for the device — the first powers it
— and brings it back with no context current. The kernel holds such a device
in reset from its driver's load, so the driver maps no device window until a
reset answers (`mmio_map` answers `DeviceOffline`), none while one runs
(`Busy`), and none again after one that did not; the reset is refused while
the caller maps any. No access of the driver's meets a stopped bridge, and
no thread of it drives the device before its unit is back. A node whose unit
does not make its domains current in turn is refused each with
`NotSupported`.

`mmio_unmap` (no. 175) takes back a window `mmio_map` mapped, so a
device's memory region larger than the driver's device window is used a
part at a time. It names the window by the base `mmio_map` returned and
unmaps exactly the run the caller's own window map recorded there, its
pages shot down on every CPU and retired from the snapshot the copy path
walks; the device's memory is the device's, so nothing is freed. Like
`shm_unmap` it needs no capability and is not audited, since it only gives
back a mapping of the caller's own: a base that is not where a live window
of the caller begins is `NotFound` and unmaps nothing.

`dma_alloc` (no. 27) carves a **coherent DMA buffer** into the calling
driver's own address space, bounded by a granted device DMA constraint
(`plans/PI.md` P10 chunk 5d-0). Like `mmio_map` it takes an unforgeable,
kernel-issued device-resource grant `handle` (here a
`HwResourceKind::Dma` constraint) and resolves it **owner-checked against
the calling task** through the same per-task grant table (a forged or
foreign handle → `NotFound`, `AGENTS.md` §5.4). It then validates the
constraint (`kernel/core::devres::dma_constraint`), refuses a zero-length
or over-the-grant-maximum request (`LengthOutOfRange` / `OutOfRange`), and
carves a physically-contiguous, coherent block reading as zeros — mapped `RW`,
non-executable, guard-bracketed, as ordinary memory for a device the grant
says snoops the CPU's caches and `DMA_COHERENT` for one it says does not
(`HwResource::dma_coherence`; a port that cannot map memory uncached refuses
that carve `NotSupported`) — into the caller's own live address space
through the architecture `kernel/core::devres::DmaAllocFacility` producer,
bounded so the block lies wholly below the grant's CPU-side addressing
limit (`AGENTS.md` §4 / §18.3), narrowed to the `reach` — the address bits
the driver states its device drives, `64` for all of them — and never
widened by it (`devres::carve_limit`; a reach of no bits or more than 64 is
`OutOfRange`). Across a translating viewport the reach bounds the bus side,
brought back to the CPU window it maps. It returns the buffer's base user virtual
address and writes the **device-visible** base to the `device_out` user
pointer through the validated copy-out boundary, exactly as `wait` writes
its status. The device-visible base is resolved by
`kernel/core::devres::translate_device_addr`: for a coherent (untranslated)
constraint it is the CPU-physical base itself (the QEMU `virt` /
coherent-bus case); for a **translating inbound viewport**
(`HwResource::dma_translated`, e.g. the Pi 4 PCIe root complex's
`IB MEM 0x0..0x1ffffffff -> 0x4_0000_0000` `dma-ranges`) the CPU-physical
base is re-based onto the far side of the viewport — checked, never wrapped
(`OutOfRange` if it escapes the aperture, `AGENTS.md` §18.1 / §2.9) — so the
device issues the bus address the bridge translates back to the carved RAM.
On a node a DMA translation unit confines
([DMA translation](../security/iommu.md)) the buffer is instead its pages,
drawn wherever frames are free and mapped end to end into the driver
instance's domain, and `device_out` receives its IOVA, below the limit
wherever the frames lie, so a carve is bounded by RAM and the DMA window
rather than by the largest buddy block; such a driver's carves are freed at
its end rather than quarantined, a translating viewport grant is refused
(`NotSupported`), and a node the kernel's own floor driver holds takes no carve
(`Busy`).
When the task's live space is dropped on exit (`LiveSpace::drop`) each carve
it still holds is zeroed, unmapped, and **surrendered to its node's DMA
quarantine** rather than freed, because the device may still be mastering it;
see `dma_quiesced` below. Each carve reserves room in that quarantine first, so
the surrender never allocates. Only a driver loaded for a node may carve
(`PermissionDenied` otherwise), and not once that node has left the hardware
tree, by either kind of removal (`DeviceOffline`); a quarantine that cannot
make room refuses the carve (`OutOfMemory`). A carve the grant's translating
window cannot name is released before anything is written, and refused
(`OutOfRange`). It is gated on **`CAP_MEM_DMA`** and **audited** (a low-volume, security-relevant
grant of hardware-reachable memory); the carve mechanism and the quarantine
default to fail-closed NULL producers (`NULL_DMA_ALLOC_FACILITY`,
`NULL_DMA_QUARANTINE` → `NotImplemented`), so a kernel without the
`kernel/mem` live producer or a direct physical map denies rather than
carving (`AGENTS.md` §2.9). The first-party Rust wrapper is
`tairix_rt::dma_alloc`.

`dma_free` (no. 56) is the **symmetric free** for `dma_alloc`: a driver that
issues many transfers must reclaim each request's bounce buffers, or it leaks
DMA frames until it exits — an OS expected to run for years cannot leak per
I/O (`AGENTS.md` §26). It takes the same unforgeable DMA-constraint grant
`handle` and the buffer's `cpu_va` (the base virtual address `dma_alloc`
returned), resolves the handle owner-checked against the calling task (a
forged or foreign handle → `NotFound`), validates the constraint, then
releases the buffer through the same `DmaAllocFacility` (`free`), which
zeroes every backing byte (zero-on-free, §4) before its frames return to the
allocator, and drops the buffer's own pages from the caller's address-space
snapshot so the released window leaves the copy path's view. Only `cpu_va` crosses the trap;
the buffer's extent is the allocator's authoritative per-task record, so a
`cpu_va` that is not the base of a live carve in *this task's* DMA window
fails closed (covering a stale, double, or cross-task free) without releasing
anything (§5.4 — fail closed). Past that check the buffer's record is gone, so
its quarantine reservation is returned even if the release fails part-way; a
block the allocator does not take back stays allocated. Like `dma_alloc` it is gated on
**`CAP_MEM_DMA`** and audited, and the mechanism defaults to the fail-closed
NULL producer (`NotImplemented`). The first-party Rust wrapper is
`tairix_rt::dma_free`; the user-space driver host (`tairix_drvrt`) mints each
carve's `DmaSlab` so its `Drop` issues `dma_free` automatically — a driver's
per-request slabs reclaim themselves at scope end, never leaking. A driver
frees a buffer only once its device can no longer reach it: a device type
resets its device when it is dropped, and a slab it cannot prove released is
withheld (`DmaSlab::withhold`) and never freed, so it is quarantined when the
driver exits, as below. `dma_free` is what keeps a *running* driver's footprint
bounded.

`dma_quiesced` (no. 126) releases a node's **DMA quarantine**
(`kernel/core::dmaquarantine`, `plans/OPEN-DEFECTS.md` D167). A driver that
ends without freeing its carves — a crash, a kill, an exit with the device
still running — leaves memory its device may still be mastering, so
`LiveSpace::drop` zeroes and unmaps each carve and surrenders the frames to
the quarantine kept for the driver's hardware-tree node, tagged with that
driver's *admission generation* (a counter the kernel stamps on every driver
it admits), and records `DMA_QUARANTINED` (4091). A later driver for the same
node calls `dma_quiesced` once its bring-up has **confirmed** the device can no
longer reach that memory — a virtio status read back as 0, a completed xHCI
`HCRST`, both GENET DMA engines reporting themselves stopped, a VideoCore
answer to a probe posted after the dead instance's requests. The kernel then
frees, scrubbed, every held block of an earlier generation (never the
caller's own) and records `DMA_QUARANTINE_RELEASED` (4092, `cause=reset`).
Generations, not the order of exit and respawn, make this safe: a dead
driver's space may be dropped after its successor has already released, and a
block surrendered that late is freed on arrival because its generation is
already below the node's quiet bound. The kernel admits at most one driver per
node whose threads may still run — a second load for a node whose driver still
has a thread running is refused (`Busy`), and the node is freed once that
driver's last thread is down, before its exit is recorded — so no earlier
instance can still be programming the device the caller reset. A **surprise**
hot-removal (`hw_remove_node` without the orderly flag) retires every removed
node for good: everything held for it is freed now and on arrival. That is
sound because a node id is never reissued within a boot, so no later device
can be named by it. An **orderly** removal proves nothing about a device that
may still run, so what its drivers left stays held until a reset by a driver
of that node — in practice for the boot, since the driver store loads a driver
only for a node the live tree still holds. Either way no carve is taken for a
removed node again. The
caller is kernel-identified (its own loaded node and generation, never an
argument), the syscall takes no arguments, is gated on **`CAP_MEM_DMA`**, and
returns the bytes freed (`0` when nothing was held). A translated node's
carves are never quarantined, so its driver's call frees nothing, records
nothing, and returns `0`. A caller with no load
record gets `NotFound`; with no quarantine wired (a kernel without a direct
physical map) it gets `NotImplemented` and nothing is ever freed early. The
first-party wrapper is `tairix_rt::dma_quiesced`; drivers reach it through
`DmaHost::device_quiesced`, which the user-space host forwards only for a
DMA-capable driver.

`resource_grants` (no. 28) enumerates the device-resource grants the kernel
minted for the calling driver task, delivering the unforgeable handles it
passes to `mmio_map` / `dma_alloc` (`plans/PI.md` P10 chunk 5d-2 — handing a
spawned driver process the handles for its matched node). The handler
serialises the **calling task's** grant set (`caller.task_id` is
kernel-trusted, §5.4) from the same per-task `AddressSpaceRegistry` grant
table as consecutive `tairix_abi::hwtree::GrantedResource` records (handle +
`HwResource`, `GrantedResource::WIRE_LEN` = 40 bytes each, in ascending
handle order), copies them out through the validated boundary, and returns
the total byte count — `0` for a task with no grants (an unbound driver is
normal, §18.4). A buffer too small for the whole set is refused whole with
`BufferTooSmall` rather than delivering a partial list (`AGENTS.md` §2.9); a
driver sizes its buffer for the matched node's resource count. It is
deliberately **ungated** (no row's capability): a task reads only its *own*
grants, which confers no authority — the handles are useless without the
`CAP_MMIO_MAP` / `CAP_MEM_DMA` the driver also holds, and the kernel
re-checks ownership when they are presented (the §16.6 / §24.3 own-process
baseline). It is unaudited per call — the device manager's one-time driver
load is the audited security decision (§5.4.4 / §18.3). The first-party Rust
wrapper is `tairix_rt::resource_grants` (the user-space driver host
`tairix_drvrt::RtDriverHost::from_grants_query` builds its grant table from
it); the C stub is `tairix_sys_resource_grants`.

`hw_self_node` (no. 103) writes the calling driver's own `HwSelfNode`: the
hardware-tree node it was autoloaded for, the keys that node is matched by, and
the status its fault-domain ancestors' published health imposes on it — folded
in the kernel, which holds the tree — resolved from the caller and never from a
caller-supplied id. It needs no capability and reveals nothing beyond the
caller's own node and the health of the chain above it. A leaf asks on its
recovery path, to blame a resetting hub or controller rather than its own
device, and a driver serving several bindings of one family passes the keys to
`tairix_devmatch::matched_bind_key` with its own bind table to learn which it
drives — the rule the device manager matched it by. A caller with no matched
node fails `NotFound`, one whose node has left the tree `DeviceOffline`, and a
buffer shorter than the record `BufferTooSmall`. The Rust wrapper is
`tairix_rt::hw_self_node`; the C stub is `tairix_sys_hw_self_node`.

`console_adopt` (no. 141) hosts the kernel's framebuffer console on the
caller's display. Only the driver of a node discovery marked `ConsoleHost` is
answered — no driver can publish that mark — and it holds `CAP_MEM_DMA`, since
its device reads the console. The kernel carves a zeroed, physically
contiguous block for `width` × `height` under the caller's `Dma` grant, below
the device's `reach`: below the grant's window, which must start at the
bottom of memory, for an untranslated device, and for a translated one with
the console's pages, and none of the block past them, mapped into its domain
read-only.
It moves the console onto the block, re-cut to that size,
and writes one `HostedConsole` — the block's device address and stride — into
`(buf, len)`. A console still on a screen the firmware lit moves only once
the boot has handed it to `login`, and the call waits until then: the
Supervisor window and a passphrase prompt are drawn there, and an engine's
takeover blanks the sink while it re-locks. A termination unwinds the wait.
The block outlives the driver: another call at the same size — a restarted
driver's — answers the same block, mapped for its own instance, and another
size is `Busy` until the block is relinquished, since the device may still
read it. `NotFound` with no console to host, `LengthOutOfRange` for a size no
glyph fits, `OutOfRange` for a console the device cannot reach, and
`OutOfMemory` with none to be had leave the console where it was.

From then on the rows the console paints are owed to the driver instance it
is hosted for. `console_damage` (no. 148) writes them as one full-width
`DamageRect` and answers `0` when none are owed; a `ConsoleDamage` wait-set member
(id `0`, admitted for the host node's driver before it hosts as well as after)
is ready while any are owed to it. A driver
whose device scans the block directly never asks. Neither is audited: they
read what the caller's own screen shows.

`console_relinquish` (no. 149) gives the block back, the caller vouching that
its device no longer reads it. Only the live driver of the hosting node is
answered (`NotFound` with nothing hosted there). The console keeps its text
and paints nothing until it is adopted again; the block returns to the
allocator once the device is known to have lost it — its translation confirms
the unmap, or, untranslated, on the driver's word. A hosting node that leaves
the tree takes the console off its device the same way, its block passing to
the node's custody, since no driver vouched for it. The Rust wrappers are
`tairix_rt::console_adopt`, `console_damage` and `console_relinquish`; the C
stubs are `tairix_sys_console_adopt`, `tairix_sys_console_damage` and
`tairix_sys_console_relinquish`.

`hw_tree_read` (no. 29) and `hw_tree_wait` (no. 30) expose the discovered
hardware tree the kernel built at boot (`AGENTS.md` §16.6 / §18.1 / §18.4) —
the read side of the user-space device manager. `hw_tree_read` copies the
current snapshot into the caller's `(buf, len)` buffer: a
`tairix_abi::HwTreeHeader` (the store's current **generation** and node count)
followed by that many `tairix_abi::HwNode` records, returning the byte count.
The whole inventory is copied or none — an undersized buffer is refused with
`BufferTooSmall`, never truncated, so the caller grows its buffer and retries
(the node count is a discovered capacity, not a fixed ceiling, §24.1).
`hw_tree_wait` blocks until the store's generation advances past
`last_generation` (the value from the last header), returning `0` once the
tree has changed or `TimedOut` when `timeout_ns` elapses first — the reactive
re-match / hotplug signal (§18.4). Both are gated on **`CAP_SYSINFO_HW`**, the
privileged *global* hardware view (never the ambient own-process baseline),
and both are **unaudited per call** — they are the high-volume reactive
device-manager path, and the audited security decision is the subsequent
driver load (§5.4.4 / §18.3). Both serve the `kernel/core` `HwTreeSource` seam
the boot path installs through `BootInfo::with_hw_tree` (the
`hwtree_store::HW_TREE` store); until one is installed they fail closed with
`NotImplemented` through `NULL_HW_TREE` (`AGENTS.md` §2.9). The first-party
Rust wrappers are `tairix_rt::hw_tree_read` / `hw_tree_wait`; the C stubs are
`tairix_sys_hw_tree_read` / `tairix_sys_hw_tree_wait`. The device manager
(`userland/system/devmgr`) reads the tree, then waits and re-reads on every
change — the reactive observe loop behind the `tairix_devmgr::HwTreeService`
seam.

`hw_emit_node` (no. 37) is the **write** side of the same hardware tree:
recursive, user-space hardware discovery (`AGENTS.md` §18.1 / §18.3). A
user-space **bus** driver (a PCIe root complex, a USB host) enumerates the
devices behind it and calls this once per device to publish a discovered
child `tairix_abi::HwNode`, so the device manager autoloads the matching
driver in turn — discovery is data-driven, never a compiled-in list (§18).
The handler copies the encoded node in (rejecting any `len` that is not
exactly `HwNode::WIRE_LEN` before copying, so a hostile length drives no
large copy), decodes it fail-closed, and then enforces the keystone security
rule: it admits the node **only** when every `tairix_abi::hwtree::HwResource`
the node requests is wholly covered by one of the **calling task's** own
minted device-resource grants (`HwResource::covers`, checked against the same
per-task `AddressSpaceRegistry` grant table `resource_grants` reads). A bus
driver therefore can never mint a child more authority than it holds itself —
a resource outside its grants fails the whole publish closed with
`PermissionDenied`, never partially applied (`AGENTS.md` §4 — no ambient
authority; §2.9). A published DMA translation unit or firmware reserved window
is refused the same way: only the kernel's discovery states those facts, and a
driver passes on only its own `IommuStream` range
([DMA translation](../security/iommu.md)). The kernel also **owns the published node's identity**: it
resolves the caller's *own* matched node (the kernel-side task→node record
made when the driver was loaded) as the child's parent — a caller with no
matched node may publish nothing and fails closed with `PermissionDenied` —
and the store assigns the node an id no node has held before in this boot
(the store is seeded once with the boot discovery ids and issues every later
id above all of them), so an emitter-chosen id can never collide with a node,
and an id names one device for the whole boot. This is load-bearing, not
cosmetic: the driver-store load path resolves a matched node by its id, so a
collision would mint the wrong driver's grants, and the DMA quarantine's reset
and removal proofs speak for the device an id named, so a reissued id would
let one device's proof free another's memory (`AGENTS.md` §4 / §5.4 —
identity is kernel-provided, never caller-supplied). Once every id has been
issued a publish fails with `NoSpace` rather than reusing one, and a
display-class node whose seat the heap refuses fails with `OutOfMemory` before
anything is published ([seats](../desktop/seat.md)). A caller whose
own node has left the tree — a driver whose device was removed, running until
the device manager unloads it — publishes nothing (`NotFound`): the store
checks the parent atomically with the append, since a child under an absent
node could never be removed and its driver would outlive its device's
quarantine. On success
the node is appended to the live tree under that parent, bumping the
generation that wakes every parked `hw_tree_wait` caller (the reactive
autoload above). It is gated on **`CAP_HW_EMIT`** — held only by an
autoloaded bus driver, never an ordinary task — and **audited** per call
(admitting a node that drives an autoload and carries resource grants is a
low-volume, security-relevant event, §5.4.4 / §18.6). It serves the same
`kernel/core` `HwTreeSource` seam (`HwTreeSource::publish`); until a store is
installed it fails closed with `NotImplemented` through `NULL_HW_TREE`. The
first-party Rust wrapper is `tairix_rt::hw_emit_node` (the user-space driver
host `tairix_drvrt::RtDriverHost` forwards `DriverHost::emit_node` to it); the
C stub is `tairix_sys_hw_emit_node`.

`hw_remove_node` (no. 38) is the exact **mirror** of `hw_emit_node`: hotplug
removal (`AGENTS.md` §18.4). When a device a bus driver published goes away
(a USB port-down, a PCIe hot-remove) the driver calls this with the
`HwNode::id` it wants retired and an empty `HwRemoveFlags` word, so the device
manager unloads the driver bound to the vanished node. It is gated on the
**same** `CAP_HW_EMIT`, and the
kernel bounds it exactly like publication (`AGENTS.md` §4 — no ambient
authority): it resolves the caller's *own* matched node (the same kernel-side
task→node record `hw_emit_node` uses) and removes the target **only** when
its parent is that node — a direct child of the caller's node, whether the
caller published it or the boot seed placed it there — together
with its whole subtree, so a driver can never retire a node it does not own
and no stale descendant outlives its parent. An unknown id, or a node the
caller does not own, fails closed (`NotFound` / `PermissionDenied`,
indistinguishable so the failure leaks nothing about the rest of the tree,
§5.4). On success the node set shrinks and the generation bumps, waking every
parked `hw_tree_wait` caller; like `hw_emit_node` it adds/removes the node
and leaves the driver *load*/*unload* to the device manager (the microkernel
policy/mechanism split, §4). It is **audited** per call (a low-volume,
security-relevant event that drives an unload). It serves the
`HwTreeSource::remove` seam; until a store is installed it fails closed with
`NotImplemented` through `NULL_HW_TREE`. The first-party Rust wrapper is
`tairix_rt::hw_remove_node`; the C stub is `tairix_sys_hw_remove_node`.

Its `HwRemoveFlags` word selects between the two removals a driver can mean.
An **empty** word is the surprise removal above: a device that has physically
vanished must always be retirable, so it is never refused for being in use.
The `ORDERLY` bit is the deliberate teardown a service performs on a node it
is retiring by choice — the RAID composer stopping an array
(`plans/FIX-IO.md` IO6f) — and the kernel refuses it with `Busy`, removing
nothing, while any volume is still attached on a block-service endpoint the
node declares. The check is not a separate query the caller makes first,
because an attach landing between the question and the removal would turn a
live mount into a surprise removal: the busy scan and the removal happen under
one acquisition of the same registry lock an attach registers under, so the
decision is atomic. A refusal is audited alongside the removal itself, and a
reserved flag bit fails closed (`OutOfRange`) before the caller's authority is
even resolved.

Either removal revokes the removed nodes' authority before it returns. Every
device-resource grant records the node whose device it reaches: the resources
a driver was admitted with for its node, a vector `msi_alloc` allocated for
its device, and whatever was delegated from either (`shm_grant`,
`shm_grant_peer` and `call_grant` pass on the origin of the grant that
covers the delegation). All of them stop authorising at once, and then each
holder's standing reach into the devices is torn down: its bindings of the
nodes' lines are released, so a parked `irq_wait` returns `NotFound` and a wait
set holding one fails `NotFound`; and its windows onto the nodes' registers are
unmapped, so its next access faults. Every CPU stops translating an unmapped
page before the removal returns.

Shared RAM is not the device, so a region granted through a removed node stays
mapped wherever it is mapped: no holder is killed, or handed fabricated
contents in place of a reply that already landed, because a device went away.
The region is **retired** instead: it takes no new `shm_map`, no `shm_grant` or
`shm_grant_peer`, and `hw_emit_node` refuses (`PermissionDenied`) a child
carrying it, so it can never carry another device's data. A server that
publishes a transport on a new node therefore gives it a fresh region. The one
region that outlives the removed session is one a node still in the tree also
confers (a transport its parent republished on the removed child): a holder's
mappings of it are withdrawn, shot down on every CPU before its frames can be
freed, and taken from its device where it mapped the region into one, and the
holder is killed, since its pointers into the region could otherwise alias
whatever is mapped there next. What another grant it still holds lets it do with
the region is left it: a mapping of its own by one on `Open` terms, its device's
by one for a `Device` too. A holder whose access cannot be
torn down is killed too.

A driver admitted while its node is being removed checks the tree after its
grants are minted and is refused (`DeviceOffline`) if the node is gone;
otherwise the removal, which revokes only after it removes, finds its grants.
`msi_alloc` checks the same way around its mint. Its vectors are the caller's
node's, so a later driver of the node is given back what an earlier one held
before a vector is minted, and restarting a driver never drains the
controller; a removed node's vectors are never handed out again, as nothing
proves its devices stopped raising them. A caller loaded for no node is
refused (`PermissionDenied`). A holder that maps or binds as
the revocation lands re-checks its grant afterwards and undoes what it made,
and a port access runs under the grant it was checked against. Calls posted
before the revocation stay queued for their server, which drains a transport
before it publishes a new node on it. The revocation is audited
(`HW_NODE_GRANTS_REVOKED`, 4093).

`ipc_call` (no. 31), `call_create` (no. 32), `call_recv` (no. 33), and
`call_reply` (no. 34) are the two halves of the **synchronous** request/reply
IPC primitive (`AGENTS.md` §5.2 / §5.4) — a first-class call/reply endpoint,
not a convention layered over two async `ipc_send`/`ipc_recv` ports. A caller
posts a request and blocks for exactly one matching reply with `ipc_call`; a
server task owns the answering endpoint. `call_create` builds and registers a
`kernel/ipc::CallEndpoint` under a well-known id, with the calling task as its
owner and two `CapabilitySet` wire images naming the capability a caller must
hold to post (`send_caps`) and the capability the server must hold to serve
(`recv_caps`); binding a restricted-sender endpoint (non-empty `send_caps`)
requires `CAP_IPC_BIND_PRIVILEGED`, an id already bound fails closed with
`AlreadyExists` (the kernel never re-points a live endpoint), and a heap with
no room for the endpoint or its binding fails it with `OutOfMemory`, binding
nothing. Its last argument
is the per-caller depth: how many calls one caller process may have waiting
on the server, each paid for by that caller, never a total callers share
([per-sender lanes](./ipc.md#per-sender-lanes)). A blocking `ipc_call` whose
caller already has that many waiting parks until one of them is answered or
retires, rather than failing; one whose caller holds `IPC_SENDER_DEPTH_MAX`
answers it has not collected fails `LimitExceeded` at once, as does one whose
wait ends with the answers it waited for taking it there, until the caller
has collected enough to hold fewer. An id in a link
supplier's block is bindable only by the holder of the node's duty naming it,
whatever the role (`plans/SUPPLIERS.md` SL1), and the endpoint registry
reports each such bind and unbind to the hardware tree, whose node then states
whether it serves that role (`HwNode::serves`). An id in a device channel's
block is bindable only by the driver loaded for the node it names; one in the
GPU channel's block, besides, only where a DMA translation unit translates
that node or the firmware declares no unit, a refusal audited
(`DEVICE_CHANNEL_UNCONFINED`, `plans/GPU.md` GP11.3). `call_recv`
blocks until a request is posted, copies it into the server's buffer and
writes the per-call ticket, and only then takes the call into service, its
room kept for the answer in the same step — a request larger than the buffer
is left queued and refused `BufferTooSmall`, and one the buffers refuse, or
the machine has no memory to back, is left queued for the next receive, never
lost and its caller never answered for it; its `CallRecvFlags` word
selects the mode — `NON_BLOCKING` answers an empty queue with `WouldBlock`
instead of parking, the mode a wait-set-driven event loop uses because a
queued call the readiness peek reported may have been cancelled by its
poster's exit; reserved flag bits are refused `OutOfRange`, and the
first-party wrappers are `tairix_rt::call_recv` /
`tairix_rt::call_recv_nonblock`, with `tairix_rt::call_recv_ready` the take
a woken wait-set loop makes. `call_reply` completes a received
ticket and wakes the blocked caller, copying the answer into the room the call
was posted with, so it is never refused for memory. Both server calls resolve the endpoint
and gate the caller against its `recv_caps` **and** owner identity before
touching state (`AGENTS.md` §5.4); a server that exits has its endpoints torn
down so blocked callers abandon fail-closed rather than hang, as does one
that takes an endpoint down itself with `call_destroy` (no. 176) — the
grants naming it revoked before it is unbound, each call it holds failed and
its server's next receive answered `NotFound` — and a *caller*
that exits has the calls it posted cancelled on every endpoint so a server
never receives a dead task's request (`AGENTS.md` §2.9;
`docs/src/architecture/ipc.md`). The four are dispatcher-**ungated** (the per-call authority is the
endpoint's own send/recv capability check, like `ipc_send` over a port);
`ipc_call`/`call_create` are audited (a synchronous system call / a service
bind), `call_recv`/`call_reply` are not (a server's high-volume serve loop).
The kernel-resident driver-store file service is one `ipc_call` callee
(`lib/abi::driver_store`), and its firmware endpoint
(`lib/abi::driver::firmware`), callable only by a driver it loaded from a
bundle carrying firmware, another; the server trio lets an ordinary user-space service
be the callee — the autoloaded `vcmailbox` mailbox service (Design D D3) is
its production consumer. The first-party Rust wrappers are
`tairix_rt::{ipc_call, call_create, call_recv, call_reply}`; the C stubs are
`tairix_sys_ipc_call` / `tairix_sys_call_create` / `tairix_sys_call_recv` /
`tairix_sys_call_reply`.

`call_post` (no. 99), `call_reap` (no. 100), and `call_cancel` (no. 101) are
the **asynchronous** caller half — the client-side split of `ipc_call` that
lets one task drive many endpoints at once and never park forever on a wedged
callee (`plans/FIX-IO.md` IO1). `call_post` posts a request without blocking,
arms a per-request one-shot deadline, and writes the correlating ticket out;
`call_post` answers `WouldBlock` when the caller already has the endpoint's
per-caller depth of calls waiting on the server, and `LimitExceeded` when the
call would carry it past its own `ipc-queue-bytes` limit or it holds
`IPC_SENDER_DEPTH_MAX` answers it has not reaped; `call_reap` is the
non-blocking claim
(`WouldBlock` while pending, `TimedOut`
once the deadline elapses — the ticket is then retired, `BrokenPipe` once the
endpoint has gone, `NotFound` for a cancelled or foreign ticket, the reply
bytes otherwise). An answer is retired only once it has landed in the
caller's buffer: one longer than the buffer (`BufferTooSmall`), or one the
buffer refuses or the machine has no memory to back, stays with its ticket
for the next reap. No endpoint issues `CALL_TICKET_NONE`, so a reap of it
takes nothing and answers only whether the endpoint can still answer —
`NotFound` while it lives, `BrokenPipe` once it has gone — which is how a
client woken by a `CallReply` member with no call outstanding learns its
server went; `call_cancel`
withdraws one outstanding ticket, waking the thread awaiting it. Between reaps the caller parks on a wait-set
member of kind `WaitSourceKind::CallReply` (added under the caller's *send*
authority to the endpoint, ready when a reply the caller posted lands **or**
its deadline elapses), so a caller multiplexes every device's completions and
timeouts on one wait-set with no blocking thread per device. Such a member is
ready for *any* of the process's replies on that endpoint that no thread
awaits, so a caller that wants one call's answer awaits it with `call_await`
(no. 167) instead: the reap's outcomes, less `WouldBlock`, with the thread
parked until that call alone is answered, its deadline passes, or the endpoint
ends — `Interrupted` once the process is being killed. A blocking `ipc_call`,
which holds no ticket its caller could reap by, backs the room its answer
lands in before it posts, so the machine running short refuses the call
before any work is asked for; an answer that still cannot be delivered
withdraws the call and answers why. The reply wakes
whichever of the process's threads awaits it, and its poster; a call is
awaited by one thread at a time, so a second thread awaiting it is refused
`Busy`. An awaited answer, and a blocking `ipc_call`'s, wakes no other thread
and makes no `CallReply` member ready; an await that ends without its answer
hands the call back to the reapers. They carry
the same endpoint
send-capability and per-endpoint grant checks as `ipc_call` (no new
authority); `call_post` is audited like `ipc_call`, `call_reap` /
`call_await` / `call_cancel` are not (the client's high-volume drain loop).
The first-party Rust wrappers are
`tairix_rt::{call_post, call_reap, call_await, call_cancel}`; the C stubs are
`tairix_sys_call_post` / `tairix_sys_call_reap` / `tairix_sys_call_await` /
`tairix_sys_call_cancel`. The volume manager's block transport and the kernel
filesystem block client are the first consumers.

`call_peer_origin` (no. 58) lets a server read the **kernel-attested
identity** of the caller whose in-service call it is handling (P-C). After a
`call_recv` hands the server a ticket, `call_peer_origin` returns the
`tairix_abi::Origin` the kernel captured from the *posting* task's own state
at `ipc_call` time — its trust domain, uid, reusable pid, the unforgeable
`ProcId` that distinguishes process instances across PID reuse, a non-secret
capability *summary* (a membership bitmap, never any capability token), and
the `AppIdentity` of the application it is running (the signed bundle
identifier and the verified publisher) when the kernel admitted it from a
signed bundle. The origin is filled entirely kernel-side, so a caller can neither
forge another principal's identity nor inflate its own, and it is read from
the call's own snapshot rather than re-resolving the task — immune to later
capability changes or PID reuse. Like `call_recv`/`call_reply` it is
dispatcher-ungated but resolves the endpoint and checks the reader's
`recv_caps` **and** owner identity before exposing anything; a foreign
endpoint, an unknown or not-in-service ticket, or a buffer shorter than
`tairix_abi::ORIGIN_WIRE_LEN` fails closed, and it is unaudited (a server's
high-volume serve path; refusals are audited by the dispatcher regardless).
It is the foundation a capability-gated user-space service builds on to learn
who called it — its first consumer is `sysinfod`'s self-scoped
`PROCESS_IDENTITY` query (`AGENTS.md` §16.6).

The **app identity** is what makes per-app state expressible at all. The
filesystem permission model keys on uid, and every app a user launches runs as
that user, so no mode bit can separate two apps of one user; a service that
serves per-app data has to know *which app* is calling, and it has to learn it
from the kernel rather than from the request. `AppIdentity` is that answer: a
signed bundle identifier inside the `validate_bundle_id` grammar (so it can
name a directory in a user's store and can never traverse out of one), paired
with the `PublisherId` the load gate verified the bundle belongs to (so state
survives a release re-signed with a fresh build key). It is present only for a
principal the kernel admitted from a signed bundle: a kernel thread, a
boot-floor program with no manifest, and a parser-sandbox child carry none,
and a store refuses them. It is whole or absent, never half — a decoded
`Origin` with an identifier but no publisher, or the reverse, is a refusal.
See `plans/APPDATA.md`. The first-party Rust wrapper is
`tairix_rt::call_peer_origin`; the C stub is `tairix_sys_call_peer_origin`.

`wall_time_get` (no. 59) and `wall_time_set` (no. 60) are the wall-clock
pair. The kernel keeps an absolute wall-clock time
beside the per-CPU monotonic clock: `wall_time_get` returns a
`tairix_abi::WallClockReading` — a `Time64` instant plus a
`tairix_abi::WallTimeState` byte (`Unset` / `Firmware` / `Trusted` /
`Adjusted`) saying how trustworthy that time is. It is **ungated** and
unaudited, the same unprivileged observer baseline as `clock_get`; before a
trusted source sets the clock the reading is the Unix epoch tagged `Unset`.
Event **ordering** never rests on this value — the monotonic `clock_get` and
sequence numbers remain the ordering authority; the wall time is provenance
metadata for stamping records. `wall_time_set` records a new wall instant
and its provenance `state`, capturing the monotonic reading at that moment so
a later `wall_time_get` projects the instant forward by the elapsed monotonic
time (the monotonic clock itself is never touched). It is gated on
**`CAP_TIME_SET`** — driving the system clock is privileged and security-
relevant — and **audited**; a malformed instant, a short buffer, or a
non-settable `state` (`Unset`, or any undefined discriminant) fails closed,
and the kernel attests the state itself so a caller cannot mislabel it. The
clock boots `Unset`; until a trusted time source drives it, `wall_time_get`
reports the epoch. Mounted volumes stamp file times from this same clock
through their host, and stamp none while it is unset or its reading is
implausible ([driver traits](../abi/driver_traits.md)). The first-party Rust
wrappers are `tairix_rt::wall_time` /
`tairix_rt::wall_time_set`; the C stubs are `tairix_sys_wall_time_get` /
`tairix_sys_wall_time_set`.

`boot_id_get` (no. 61) copies the kernel's per-boot identifier — a 128-bit
`tairix_abi::BootId` — out to the caller's `(out, len)` buffer and returns
its byte count. The boot id is a public per-boot
nonce: it is stable for the lifetime of a boot, fresh across boots, and user
space can neither supply nor influence it. It is **ungated** and unaudited,
the same unprivileged observer baseline as `clock_get` / `wall_time_get`,
because it is not a secret — boot-scoped state (the system log's
stream-genesis, `plans/SYSLOG.md` §7.1) binds itself to it so a record cannot
be silently replayed from a different boot. The kernel mints it once at boot
from the single CSPRNG output reserve (§22), immediately after that reserve is
seeded; a buffer shorter than `BOOT_ID_LEN` (16) fails closed with
`BufferTooSmall`, and a boot whose random subsystem could not be seeded in
time has no id — the call fails closed with `EntropyNotReady` rather than
return the all-zero `BootId::UNSET` sentinel as if it were real. The
first-party Rust wrapper is `tairix_rt::boot_id`; the C stub is
`tairix_sys_boot_id_get`.

`boot_facts_get` (no. 89) copies the kernel's boot-static machine summary —
the 64-byte `tairix_abi::BootFacts` wire record: the CPU architecture
(`tairix_abi::Arch`, a closed Tier-1 set), the boot CPU's discovered model
name (`tairix_abi::CpuName`, a bounded NUL-padded string; the all-zero
`UNKNOWN` when the port derived none), the number of processor cores
brought under the scheduler, and the installed physical memory the boot
path discovered — out to the caller's `(out, len)` buffer and returns its
byte count. The facts are minted once at boot from kernel-attested state
(the arch port's stated identity, its CPU-model discovery — the x86_64
CPUID brand string, the aarch64 `MIDR_EL1` decode, the riscv64 device-tree
cpu `compatible` — the validated `BootInfo::cpu_count`, and
the boot path's pre-carve installed-RAM total) and never change; like
`boot_id_get` the call is **ungated** and unaudited because the record is
the machine's public shape, never live state or a secret — usage figures
and per-process detail stay behind the capability-gated System Information
API. A buffer shorter than `BOOT_FACTS_WIRE_LEN` (64) fails closed with
`BufferTooSmall`, and a kernel whose boot path installed no facts (the host
test arch states no Tier-1 identity, and a boot path may not learn its
installed total) fails closed with `NotImplemented` rather than fabricate a
machine shape. PID 1 renders its startup banner from this record. The
first-party Rust wrapper is `tairix_rt::boot_facts`; the C stub is
`tairix_sys_boot_facts_get`.

`boot_session_get` (no. 107) returns the login the operator chose for this
one boot in the pre-boot Supervisor — the `tairix_abi::BootSession`
discriminant: `Unset` (0) when no choice was made, `Text` (1) from
`continue text`, `Graphical` (2) from `continue gui`. The Supervisor's
`continue` command carries the choice out of the REPL and `root_mount`
installs it **once** into the kernel's set-once cell; a second entry cannot
rewrite a choice already recorded, and a boot that never entered the
Supervisor leaves the cell `Unset`, so the stored `os.loginType` default
decides. Like `boot_id_get` and `boot_facts_get` the call is **ungated** and
unaudited: the answer is boot-static public state that names no principal,
carries no authority, and cannot be written through the ABI at all — the
only writer is the boot path, before any user program runs. A value the
caller does not recognise is read as `Unset` rather than guessing an intent
nobody expressed. `login` reads it to pick the session for this boot without
touching the persisted default. The first-party Rust wrapper is
`tairix_rt::boot_session`; the C stub is `tairix_sys_boot_session_get`.

`call_peer_seat` (no. 83) is the seat-holding twin of `call_peer_origin`
(`plans/DISPLAY.md` D7a): while a call is in service (between `call_recv`
and `call_reply`) the endpoint's owning server may ask what a named seat is to
that caller's process: it receives the generation (≥ 1) of the **live** lease the
caller holds, `0` where it holds none and the seat is given to it (`seat_give`),
or the typed `SeatNotOwner` / `SeatRevoked` / `NotFound`
refusal. It is the display service's per-present gate: the check is fresh
at call time (a revocation between two frames refuses the very next
present), and it discloses seat facts only about a task the server is
actively servicing — seat ownership is never enumerable (`SEAT_LIST`
stays behind `CAP_SYSINFO_HW`). The caller is resolved by its process
instance, never its reusable pid, so a poster that has ended — or left its
pid to a successor holding the seat — is `NotFound`. Wrapper
`tairix_rt::call_peer_seat`; C stub `tairix_sys_call_peer_seat`. Not audited
per call — it is the per-frame hot path, exactly like the kernel-side present
gate.

`call_peer_port` (no. 144) is the port twin: in the same window, the server
asks whether the caller in service owns a port the caller named, before it
agrees to post into it — a doorbell aimed at another process's mailbox would
otherwise carry the server's identity there. An unbound port and another
process's are the one `PermissionDenied`, so the answer reveals neither who
owns a port nor whether it exists; an unknown ticket or an ended poster is
`NotFound`. Wrapper `tairix_rt::call_peer_port`; C stub
`tairix_sys_call_peer_port`. Not audited — the decision it feeds is the
server's to record.

`shm_grant` (no. 82) is the endpoint-directed delegation of a shared
memory region (`plans/DISPLAY.md` D7a): the region's owner (holding
`CAP_SHM` and its own per-region grant) mints the **live serving task**
of a call endpoint an unforgeable handle for the region, which the owner
forwards in-band and the recipient presents to `shm_map_from`. The recipient
is the process instance that bound the endpoint — never a caller-supplied
or recyclable PID — resolved at grant time, so a server that has ended
receives nothing, nor does a successor admitted under its number; the
handle resolves only for the recipient task, so the number is useless to a
bystander. Every mint is audited, exactly
as `shm_create`. This is how the desktop session hands its composed frame
buffer to the display service with zero frame bytes crossing the IPC. The
donor must be allowed to post to the endpoint (its send capabilities, and the
per-endpoint grant a restricted one demands), so no bystander can grow the
server's grant table; a donor that may not is refused (`PermissionDenied`),
as is a region retired by a node's removal, here and at the map.

**A region is granted on terms** (`ShareTerms`), which say what its recipient may
do with it. On `Open` ones it maps the region and passes it on, on any. One
`Lent` maps it nowhere, neither into its own memory nor its device's, and passes
it on for a `Device` alone: what the desktop grants a full-screen application of
the display's own memory, whose GPU draws in it (`plans/GPU.md` GP9.18). One for
a `Device` maps it into a device whose traffic the kernel translates
(`dma_region_map`) and passes it to nobody. A caller passes on no more than it
holds — terms its own grant does not pass on answer `NotFound`, as a region it
holds nothing of does — so a region lent stays with the devices of whoever its
borrower asks to draw in it, and ends with their mappings of it. Terms there are
not are refused (`OutOfRange`) at dispatch. The region's maker, a node's driver,
and the recipient of `shm_grant_peer` hold it on `Open` ones.

**A delegated region maps only as its grantor's.** Every grant records the
process instance that delegated it, and every client's delegations land in the
recipient's one table under small handle numbers, so a handle alone cannot say
whose region it is: a server mapping a handle a client named could otherwise be
handed another client's frame. `shm_map` (no. 41) therefore maps only a grant
the kernel minted the caller itself — its node's region, or one it made — and
`shm_map_from` (no. 133) maps a delegated one only when the caller names the
instance that delegated it: the attested client the request came from. A handle
that instance did not delegate answers `NotFound`, exactly like one that does
not exist. The caller also names `most`, the bytes its request needs: a region
spanning more pages than that answers `LengthOutOfRange` before anything is
mapped or held, so no client can have a server map, and keep resident, more
than the request it made. Two grantors of one region hold two handles. Both
take a `len_out`
user pointer and, alongside the mapped base they return, write the region's
byte length — the kernel's own record of the region, never the granting task's
claim — so a server sizes its view of the shared bytes from the kernel's answer
(`plans/DISPLAY.md` D7b). Wrappers `tairix_rt::shm_map`,
`tairix_rt::shm_map_from` (and `tairix_rt::shm::MappedGrant`, which takes the
grantor); C stubs `tairix_sys_shm_map`, `tairix_sys_shm_map_from`.

`call_grant` (no. 106) is the **endpoint** half of the same delegation
primitive (`plans/FIX-IO.md` IO6b): a task holding `CAP_IPC_ENDPOINT` and
its own per-endpoint grant mints the **live serving task** of a second
endpoint an unforgeable handle for the first, so a process can be assembled
with client authority over several endpoints belonging to several matched
hardware nodes — what a RAID service needs to drive the member disks an
array is composed of. Without it, a per-endpoint grant could be acquired
only by creating the endpoint or inheriting it from *one* matched node at
spawn, so no such composing service could exist. It widens nothing: the
caller's own grant is checked **before** any endpoint state is read, so a
grant the caller does not hold and an unknown recipient endpoint are the
same `NotFound` with nothing minted, and the reply is no existence oracle.
As with `shm_grant`, the recipient is the instance that bound the endpoint,
resolved at grant time — never a caller-supplied or recyclable PID — the
donor must be allowed
to post to it (`PermissionDenied` otherwise), the handle resolves only for
the recipient task, and every mint is audited. Wrapper
`tairix_rt::call_grant`; C stub `tairix_sys_call_grant`.

A per-endpoint grant is authority over an endpoint **id**, and endpoint ids
are numeric and re-creatable: the registry refuses only a *live* clash, so
once a service dies a different task may bind the same number. Destroying an
endpoint therefore revokes every grant naming its id in the same step
(`AuditEvent::CallEndpointGrantsRevoked`, id 3052), so delegated authority
can never outlive the endpoint *instance* it was issued against and a stale
holder's next call fails closed rather than retargeting onto whatever bound
the id next. Minting is also idempotent — granting a task a resource it
already holds returns the handle it already has — so authority is a set and
repeating a delegation cannot grow a recipient's kernel-side grant table.
Every delegated mint is also live-checked: a recipient that ended between the
endpoint lookup and the mint receives nothing and the call answers
`NotFound`, because a grant table minted for a gone task would outlive the
withdrawal that cleared it.

**A released region's grants go with it.** Once a region's last mapping or hold
is released its id is never issued again, so a grant naming it can never be
mapped. Every table a region grant is minted into — the recipient's at each
delegation, the maker's at each `shm_create` and `shm_create_dma` — is first
swept of such grants once it holds twice what it kept at its last sweep, so a
server a client hands a region per window holds about what its clients still
keep, at a constant cost per grant (`plans/OPEN-DEFECTS.md` D1780). However many
grants a process holds, one is found by what it names
(`kernel/core::aspace::grants`) and a mapping by where it lies: every process
waits for the locks both are looked up under.

`shm_create_dma` (no. 127), `shm_grant_peer` (no. 128) and `call_peer_holds`
(no. 129) are the kernel half of the DMA-engine seam (`plans/SOUND.md` SND5b,
`docs/src/drivers/dma.md`): they let a DMA controller's driver hand a client a
buffer the controller reaches, and check the client's claim to a device FIFO,
without the client ever naming an address.

`shm_create_dma(handle, len, reach, access, caching, out)` is
`shm_create` for memory a DMA master reaches, which the device may only read
(`DmaAccess::Read`) or read and write (`ReadWrite`). A translated node maps a
read-only region so that every device write to it faults, keeping code and
constants a device runs from what its driver wrote; an untranslated node
cannot enforce that, so it refuses `Read` before anything is drawn. The caller presents one of its own `Dma` grants;
the kernel carves one physically contiguous, power-of-two block below the
grant's addressing limit narrowed to `reach`, as `dma_alloc` does, whose
region is the request's pages from its base, the rest of the block mapped
nowhere and cleared with it when the block is freed — or, on a
translated node, the request's pages wherever frames are free, mapped end to
end at one IOVA — has it read as zeros, in memory too for a device that does
not snoop, maps it, marked `DMA`, as it maps it in every process that later maps
it, and writes out the region id and then the region's **device** address,
translated through the grant's bus window. A block the
window cannot name is released before anything is written. `caching`
(`DmaCaching`) says how those processes reach it where the device snoops no cache
(`SharedMemory::dma`): `Coherent` past every cache (`DMA_COHERENT`), so no mapping
can hold a line the device never sees and nothing is owed; or `Settled` through
their caches, as they reach memory of their own, each side seeing what the other
wrote once it is settled (`shm_sync`, below) — what a CPU draws a great deal in
wants. A device that snoops sees what a process does whichever is asked for. The
dispatcher
demands `CAP_MEM_DMA` and the handler `CAP_SHM`, and only a driver loaded for a
hardware node may carve, and not once that node's device is gone
(`DeviceOffline`), because the region reserves room in that node's DMA
quarantine (D167). The creator's own unmap is its word that its device is done with the
region, as `dma_free` is for a carve. Should the creator end still mapping
it — killed, faulted, exiting, or unloaded — the region is orphaned: when its
last mapping goes its frames join the quarantine rather than the allocator,
because the device may still be mastering them, and an exit's
`DMA_QUARANTINED` record counts them with the process's own carves. Audited as
`dma_alloc`. Wrapper `tairix_rt::shm_create_dma`; C stub
`tairix_sys_shm_create_dma`.

`dma_region_map(context, region, grantor, len, reach, access)` (no. 189) gives
the caller's device a region **another** process made, so the device reads and
writes a client's memory where it lies and nobody copies it (`plans/GPU.md`
GP9.17). It takes the region as `shm_map_from` does, by the handle and the
attested identity of the process that delegated it, and a `Dma` grant or context
as `dma_alloc` does, and answers the device address of the region's first byte,
the rest following end to end. The driver maps none of it, though the same grant
would let it (`shm_map_from`): a driver is trusted with what its clients give
its device, which it could have the device copy anywhere. `len` is to span
exactly the region's pages, so a driver charges a client for what it maps, and
`access` is what the device may do with them, enforced as `shm_create_dma`'s is.
`dma_region_unmap(context, device_addr)` (no. 190) takes it away.

Only a device a translation unit translates is given one (`NotSupported`),
since nothing would take the region back from any other. The mapping holds a
reference on the region, as a process's does, so the frames outlive the client
that made them and are freed only once the unit confirms the device has lost
them. An unmap it cannot confirm (`DeviceFault`) leaves the region mapped: a
later call may take it, and the kernel tries again itself once the device is
reset (`device_reset`), its context is to end or its driver does. So it does with
a region the driver carved for its own device, whose last mapping went before the
unit could confirm. Frames past what the unit names are `OutOfRange`, telling a
driver to do without. The dispatcher demands `CAP_MEM_DMA` and the handler
`CAP_SHM`; the map is audited, as every other that widens a device's reach is,
and the unmap, which gives one up, is not.

The region stays cached in every process that maps it, as one carved `Settled` is,
which a device that
snoops no cache goes past. One is therefore cleaned to memory before such a
device is given it, so the device never reads what its frames held before; a
port with nothing to clean its caches with gives such a device none
(`NotSupported`). A region is as long as its client made it, so the kernel gives
the CPU up between turns of that to a task it is owed to, as it does while it
scrubs a region it makes. From then on each side sees what the other wrote once
it is **settled**: `shm_sync(base, offset, len)` (no. 191) writes those bytes of
the region the caller maps at `base` back to memory and drops them from every
CPU's caches. A client settles what it wrote before it asks the device to read
it, and what the device wrote once that work is done, even where the device has
lost the region meanwhile. Whole cache lines are settled, each left as a CPU that
wrote in it has it, so a client writes in none the device writes: what the device
wrote beside it there would be lost. The call answers how many bytes from
`offset` it settled: at most 1 MiB, which bounds how long it holds the CPU, so
a caller asks again from there (`SharedRegion::sync` does); all of them at once
where no such device was ever given the region, or no CPU caches it, so a client
need not know which it has. It reaches the caller's own mapping alone, so it
needs no capability and is not audited. The kernel's own holds on a region read
through the cacheable direct map, so it holds none such a device was given, and
gives such a device none that it holds (`Busy`).

`shm_lives(region)` (no. 192) tells a driver whether a region it carved
(`shm_create_dma`) still holds its memory: `0` while anything maps it or any
device reaches it, the driver itself or not, and `NotFound` once nothing does.
A driver that lends a client memory cannot take it back from that client's
device, so it counts what it lent against its own bound until this says the
memory has returned. It answers for the caller's own carves alone, and any other
region as one there is not, so it needs no capability and is not audited.

Wrappers `tairix_rt::dma_region_map`, `dma_region_unmap`, `shm_sync` and
`shm_lives`, the first three owned by `tairix_rt::shm`'s `DeviceGrant` and
`SharedRegion`; C stubs `tairix_sys_dma_region_map`,
`tairix_sys_dma_region_unmap`, `tairix_sys_shm_sync` and
`tairix_sys_shm_lives`.

`shm_grant_peer(region, endpoint, ticket)` is `shm_grant` pointed the other
way: it mints the region to the task whose call the server is serving, named by
the ticket as `call_peer_origin` names it, rather than to an endpoint's server.
The caller must hold a `Shared` grant for the region — checked before any
endpoint state is read, so an unheld and an unknown region are the same
`NotFound` — and must own the endpoint and hold its receive capability. The
recipient is the process instance the kernel recorded as posting the call, and
one that has ended receives nothing, nor does a successor admitted under its
pid. A DMA-engine driver uses it to return the buffer it
carved for a client inside its `Prepare` reply. Audited as `shm_grant`.
Wrapper `tairix_rt::shm_grant_peer`; C stub `tairix_sys_shm_grant_peer`.

`shm_grant_to(region, recipient, len, terms)` (no. 171) names the recipient itself, as
`fd_grant` does: the attested `ProcId` the grantor read from an `Origin`
(`child_origin`, or a broker's reply carrying one), for a process that binds no
endpoint and has no call in service — the desktop session handing its capture
slots to the screen recorder it reaches over pipes (`plans/CAPTURE.md`). The
caller's own `Shared` grant is checked before the recipient is read, and the
instance is resolved under the capability table's read lock as the grant is
minted, so one no live process holds — the kernel sentinel, or an ended process
whose number a successor now holds — receives nothing (`NotFound`). The grant is
the record `shm_grant` mints, naming the caller as its grantor, so the
recipient maps it through `shm_map_from` naming the caller, and the handle is
useless to anyone else. A recipient named outright never asked for what it
holds, so one grantor may keep at most `SHM_GRANT_TO_MAX` regions with it: a
region every holder has released does not count, a fresh grant past the bound
is `LimitExceeded`, and repeating a grant still held answers its handle.
Audited as `shm_grant`. Wrapper `tairix_rt::shm_grant_to`; C stub
`tairix_sys_shm_grant_to`.

`call_peer_holds(endpoint, ticket, resource)` is the grant twin of
`call_peer_seat`, for a link supplier (`plans/SUPPLIERS.md` SL1): it answers
`0` when one of the served caller's grants covers the quoted wire-encoded
`HwResource`, and `PermissionDenied` when none does. Only the supplier serving
its own endpoint asks — the caller owns the endpoint, holds its receive
capability, and holds the `LinkDuty` naming it — and only about what it
serves: a `LinkRequest` naming that endpoint, or, for a DMA controller, the
`Mmio` register window it is asked to program a channel from. Any other record
is `OutOfRange`, so no server can probe the authority of whoever calls it; a
record that does not decode is refused with its own decode error. The caller is resolved by its process
instance, so a poster that has ended is `NotFound`. A server learns grants
only of a task it is actively serving, and never which grant covered. The
controller confirms a client's request line, and the register window it asks
a channel to feed, so a client can aim a channel only at a FIFO it could map
itself. Not audited: the decision it feeds is the server's to record. Wrapper `tairix_rt::call_peer_holds`; C stub
`tairix_sys_call_peer_holds`.

`call_peer_node(endpoint, ticket, node, node_cap)` (no. 131) is the node twin
of `call_peer_origin`: it copies out the wire-encoded `HwNode` the served
caller was admitted for, under the same gate, so a server can require that a
request comes from the driver of a particular kind of device and names that
device's own declared resources. The caller is resolved by its process
instance, never its reusable pid, and the instance is read again once the node
is known, so a poster that has exited — or left its pid to another driver —
names nothing. A caller that is no driver loaded for a node, and a node that
has left the tree, are both `NotFound`. The RAID composer admits a member offer
only from the driver of a `tairix,raid-member` or `tairix,raid-candidate` node
naming that node's endpoint and window (`docs/src/lib/raid.md`). Not audited:
the decision it feeds is the server's to record. Wrapper
`tairix_rt::call_peer_node`; C stub `tairix_sys_call_peer_node`.

`fd_grant` (no. 90) and `fd_redeem` (no. 91) are the one-shot,
user-mediated **descriptor** delegation (`plans/CAPABILITY_USE.md` CU6,
`plans/APPWIN.md` AW5 — the desktop's trusted-picker hand-off).
`fd_grant(fd, write_ceiling, recipient, len, flags)` requires
`CAP_FS_ACCESS` and delegates one of the caller's **own** descriptors: a plain
non-directory file, or a pipe end, or under `GRANT_FILE_ONLY` a regular file
alone, or under `GRANT_SUBTREE` a directory. A pty end, resource or catalog,
and a directory without `GRANT_SUBTREE`, are refused with `OutOfRange`, each
answering to an authority a hand-off cannot carry, and so is a file opened to
neither read nor write, which conveys nothing; a directory is handed on
whatever it was opened to do, its reach being the identity and ceiling
frozen into it. A delegation the caller was itself given is handed on as it
was captured, so a relay widens nothing.

**The recipient is named by its process instance, never by its task id.**
`recipient` points at the attested `ProcId` the grantor read from an
`Origin` (`call_peer_origin`, `self_origin`, `child_origin`), and `len` must
be at least `PROC_ID_LEN` — a shorter buffer answers `BufferTooSmall` rather
than decoding a partial identity. A task id is redrawn once its task is gone,
and
a grantor learns one an arbitrary time before it grants (a pick concludes
when the *user* chooses, not when the app asked), so a number could name a
later holder by the time the mint runs; an instance is minted once and never
reissued. The kernel resolves the instance to the number its per-process
tables are keyed by, records it with the delegation, and `fd_redeem` admits
only that instance — so even a mint that raced a recipient's exit is inert
in a newcomer's hands. An instance no live process holds, and the
`ProcId::KERNEL` sentinel that names no one process, both fail closed
`NotFound`, indistinguishable from an unopened descriptor.

**A delegation attenuates by mode and by extent, and never widens.** It
carries the grantor descriptor's *own* read/write access and nothing more;
the open-time flags (`CREATE`, `TRUNCATE`, `EXCLUSIVE`, `APPEND`,
`DIRECTORY`, `NO_FOLLOW`) are dropped, because the file is already open and
an `APPEND` delegation would silently move every write to a position the
recipient never named. `write_ceiling` is the highest file length the holder
may write or truncate to, and it is **mandatory**: zero for a read-only
descriptor, which has no extent to bound, and for a writable one either a
stated bound or `GRANT_EXTENT_INHERIT`, the grantor's own reach (unbounded for
a file it opened itself, what it was handed for one it was delegated, which a
stated ceiling can only narrow). Zero is refused for a writable descriptor, so
its reach is always asked for by name and never implied. A write
whose `offset + len`, or a truncation whose new size, would pass the ceiling
fails closed with `LimitExceeded`; bounding the *extent* rather than the
bytes moved is what stops a sparse write stepping over it. That is what lets
a service hand a caller direct, full-speed access to a file it owns without
also handing it the volume (`plans/APPDATA.md` §3.8 — the app-data blob
store).

The kernel freezes the *grantor's* uid and effective
capability set into a new handle on the descriptor's node and mints a
recipient-owner-bound handle the grantor forwards in-band (a window-channel
`FilePicked` event, or an app-data reply); the number is useless to a
bystander, and every mint is audited.
`fd_redeem(handle)` is **ungated** — receiving user-mediated,
already-checked authority is the point — and consumes the grant exactly
once, atomically (a refusal at the redeemer's `open-files` bound leaves it
intact), installing a delegated descriptor on that node whose every operation
is re-authorised as the **grantor's** frozen identity, so a permission change
against the grantor — the owner's chmod included — revokes the delegation's
reach too. `File::from_delegation` is the owned redemption, so the descriptor is
closed on every path out. An unredeemed delegation is reclaimed when
either end exits: with the recipient's records, and with its grantor's.
Minting is idempotent for the same reason the resource grants are: re-granting a
delegation that is **still pending** — the same node, identity, ceiling and
access, however the descriptor was spelled — returns the pending handle rather
than appending a duplicate, so a grantor cannot grow a recipient's kernel-side
table by repeating one call — a pending delegation conveys exactly one
right, and these descriptors carry no position (every read names its own
offset), so a second identical entry conveys nothing the first does not.
Once redeemed the entry is consumed, so a later grant of the same file
legitimately mints afresh. A location (`fd_grant_location`) is not merged so:
each answers one request, and two answers naming the same folder must not share
the handle the first redemption consumes. Distinct delegations are bounded too: a grantor may
have at most `FD_GRANT_PENDING_MAX` pending to one recipient, and
a fresh one past that is refused with `LimitExceeded` while the earlier ones
stay redeemable. The bound is charged to the grantor, so one that leaves its
delegations unredeemed cannot exhaust a recipient's table for any other, and an
honest hand-over, redeemed as it arrives, never nears it.

**A pipe end is conveyed as itself.** The pending delegation holds another
reference to the end, counted as a descriptor's is, so a write end in flight
holds its pipe open for writing — the reader sees no end-of-stream — and a
read end holds it open for reading. One let go unredeemed, by either
process's exit, is released as a close is, once the registry's lock is: the
reader wakes to end-of-stream, the writer to `BrokenPipe`. The redeemed
descriptor is that very end, with the access the grantor's carried and never
more. A pipe has no extent, so `write_ceiling` is zero whichever end it is,
and no identity to capture, since its reads and writes check only the
descriptor's direction. The gate is still `CAP_FS_ACCESS`: the dispatcher
checks it before the descriptor is read, so it cannot vary with what the
descriptor is, and a process without it can still wire a pipe into a child it
spawns. The pipe ends a grantor has in flight, wherever they wait, are bounded
by its own `open-files` soft bound, so a pipe kept alive by a delegation alone
is still charged to the process that sent it; a fresh one past that is
`LimitExceeded`. Re-granting an end still pending answers its pending handle,
as for a file.

`fd_redeem_from(handle, grantor)` (no. 132) is `fd_redeem` bound to the
process *instance* that must have minted the delegation, and is what a
**deputy** redeems with. A service that redeems a handle another process named
to it — the desktop session handing a document on to a running instance — must
not be made to consume a delegation somebody else minted to it: handles are
dealt to each recipient in sequence, so a caller could otherwise name the next
one and have the session hand another application's document to it. A handle
the named instance did not mint answers `NotFound`, exactly like one that does
not exist, and stays pending for its own grantor. Wrappers
`tairix_rt::fd_grant` / `tairix_rt::fd_redeem` / `tairix_rt::fd_redeem_from`;
C stubs `tairix_sys_fd_grant` / `tairix_sys_fd_redeem` /
`tairix_sys_fd_redeem_from`.

`fd_grant_location(fd, recipient)` (no. 146) tells one live instance where
one of the caller's own descriptors points, and hands it nothing to reach the
file with: the recipient redeems the handle with
`fd_redeem_location(handle, grantor, out)` (no. 147), which writes the absolute
path the descriptor was opened as — which a later rename can leave stale — and
opens nothing. A path is told only to a principal that could have
named it: the redemption needs `CAP_FS_ACCESS`, and refuses with
`PermissionDenied` — consuming the location, which can never be told — when the
descriptor reaches its file as another user than the reader. For a descriptor
the holder opened that is the holder; for a delegation, the identity frozen
into it. So an application holding no filesystem capability, handed one
document, can have the desktop show the user where it lives
([`RevealDocument`](../desktop/session.md#showing-where-a-document-lives))
without itself learning the path or passing the file on. Minting is ungated and
unaudited, since it discloses nothing until a reader the kernel admits redeems
it, and the redemption is audited. A location shares a delegation's handle
space, duplicate suppression and per-recipient bound, and each is redeemed only
as what it is: `fd_redeem` refuses a location and `fd_redeem_location` a
delegated file or pipe end, both with `OutOfRange`, leaving it pending. A
location is taken only once its path has landed in the reader's buffer, so a
buffer that refuses the copy leaves it pending too. Wrappers
`tairix_rt::fd_grant_location` / `tairix_rt::fd_redeem_location`; C stubs
`tairix_sys_fd_grant_location` / `tairix_sys_fd_redeem_location`.

`fd_dup(fd)` (no. 177) gives the caller a second descriptor on the open file
description one of its own is a handle on — a file, directory, pipe or pty
end, resource or catalog — with the same access, cursor and lock owner,
numbered as an open's would be; a standard stream the console backs holds no
description, so copying one answers `NotFound`. It is ungated and unaudited, since the copy lives in the caller's
own table and confers nothing the original does not; a copied pipe or pty end
is a live end of its own, so the peer sees end-of-stream only once both are
closed. What it serves is a holder that must keep a file it hands on, such as
TAIRiX Bridge keeping each program it runs so it can offer to run it again in
machine mode. Wrapper `tairix_rt::fd_dup` and `tairix_rt::File::duplicate`;
C stub `tairix_sys_fd_dup`.

`waitset_wait` (no. 45) reports **one** member per call, and hands the
ready ones out **in turn**. Most member kinds are level-triggered peeks
that only the owner's own drain clears (an endpoint stays ready while a
request is queued, a seat while input is buffered), so several are
routinely ready at once and a server that handles one source per wake
leaves the rest pending. Awarding every wait to the first-registered
ready member would therefore be a fixed priority, and a source that is
busy would starve everything behind it indefinitely — a desktop draining a
moving pointer would never serve the window endpoint its applications are
blocked in, never reap an exited child, and never drain the queues those
peers post to, so their sends would begin failing `WouldBlock` and the
peers would conclude the desktop was gone. The set instead keeps a resume
cursor: each wait scans from just after the member the previous wait
reported, wrapping once, so every ready member reaches the head within one
lap and no source can hold it. Registration order still decides within a
lap, the cursor moves only when a token actually reached the caller (a
wait that failed to report costs the member nothing), and a member removed
in the meantime simply falls back to registration order.

A wait never needs memory, so a machine short of it never refuses one. Each
member pledges, as it is added, the room for every wait-queue row a wait on
it files (`WaitQueue::pledge`, as `epoll` takes its entries at
`EPOLL_CTL_ADD`); the set's own wait buffers hold those pledges, and a wait
spends them. The records an endpoint or a port keeps of the threads watching
for an answer or for room degrade instead of failing: one the heap cannot hold
leaves its thread to a broadcast on that queue, which the next answer or the
next slot freed carries. A second thread waiting on the same set at once is
lent buffers of its own, and files its rows as any wait would.

A wait-set is its creator's **process's**, as are the endpoints, ports, and
seat leases it may watch: any thread of the process may add to it or wait on
it, and `waitset_close` (no. 142) or the process teardown releases it. Each
set counts against the process's `wait-sets` limit and each member against its
`wait-set-members` limit. A wait another thread has under way on a set that is
closed ends at its next event or deadline, as an `epoll_wait` on a descriptor
closed under it does. A park still names the waiting thread.

A wait takes no memory of its own: the room its snapshot of the members and
what they watch needs is taken when each member is added, and a wait borrows
it, so a set refuses an add rather than a wait for want of memory. A second
thread waiting on the same set at once makes its own. Each set has a lock of
its own, so one process's waits never queue behind another's; the registry's
lock is held only to find the set, and a process's exit finds its sets by
owner rather than by walking everyone's. The rows a wait files on
the wake queues are held in room those queues keep, so only a queue holding
more waiters than ever before can still refuse one. Each wake reaches only
the waiters of what changed: a line firing wakes the waits holding that line,
a notice topic moving the waits watching that topic, and an endpoint or port
post the waits holding an endpoint or port, never every wait on the machine.

The wait-set (`waitset_ctl`, no. 44) additionally accepts a `SeatInput`
member (`plans/DISPLAY.md` D7a): `id` names a seat whose **live lease the
caller holds** (owner-checked at add, oracle-free `NotFound` otherwise),
and the member is ready when the seat's keyboard, pointer or touch channel
holds a record — so an owner drains all three on every wake — *and* when the
caller loses the lease (release, revoke, seat
hot-removal), so a desktop session parked on its input observes the loss
instead of parking forever. The wake rides the seat registry's inject and
revoke paths; only sets that contain a `SeatInput` member join the seat
wake queue, so pointer-rate wakes never touch unrelated waiters.

It accepts a `Signal` member (`plans/STRESSTEST.md` ST3): `id` is always
`0` — a process has exactly one signal intake and can only ever observe
its **own** — and the add is admitted only for a caller that has opted
into signal observation through `signal_intake` (a nonzero `id` or a
missing opt-in refuses with the same oracle-free `NotFound` at add). The
member is ready while an observed termination-request signal is pending
undrained; readiness is a non-consuming peek — the woken owner drains
through `signal_intake(Take)`, so a still-pending intake re-reports on
the next wait. The wake rides the intake-record path and is **targeted**
at the opted-in task (only its own intake can concern it); only sets
that contain a `Signal` member join the signal wake queue, so signal
traffic never touches unrelated waiters.

It accepts a `PeerExit` member: `id` is always `0`, the calling thread's own
feed of exits of the process instances it watches through `peer_watch`, and
it may be added before the first watch so a reactor arms it at start. It is
ready while an exit waits untaken; readiness is a peek and the owner takes
with `peer_watch(Take)`. The wake is targeted at the watching thread, and only
sets holding a `PeerExit` member join its queue.

It also accepts a `Stream` member (`plans/APPWIN.md` AW4): `id` names a
descriptor of the **caller's own open table** holding a pipe end, a pty
master or a pty slave opened for reading, or — when the open table holds
nothing at that number — one of its inherited standard streams reading a
console it holds `CAP_CONSOLE_READ` for (a write end, a path- or
resource-backed descriptor, an unopened number, or another task's
descriptor all refuse with the same oracle-free `NotFound` at add). The
member is ready when a read would not park — buffered bytes are waiting, or
every write end is closed, so the woken owner's read observes end-of-stream
rather than waiting forever on a dead writer. Readiness is a non-consuming
peek re-resolved against the caller's table on every scan, and the wake
rides the pipe layer's existing write/close wakes. Closing the descriptor
takes its `Stream` and `StreamRoom` members out of every set the caller
holds, so the stream opened next at that number reports nothing under the
closed one's token and may be added under its own. Only sets that contain
a `Stream` member join the pipe wake queue, so unrelated pipeline traffic
never touches other waiters. This is the windowed terminal's "the shell wrote
output" wake: it parks on one set holding its window-event port, its
shell-output pipe, and its shell child, and dispatches on the woken
member's token.

A console member asks each console backing whether a read would return at
once (`ConsoleRead::input_ready`, a peek that takes nothing: an interrupt-fed
queue's occupancy, a receive FIFO's status register, or — for the riscv64 SBI
console, which can only hand a byte over — a zeroed one-byte hold). It shows
input only to a caller `stream_read` would admit, the console's foreground
owner or anyone while it has none, so typing cadence reaches no other
process. Its set joins the console wake queue, which every push of input
flags, and the foreground queue, since an ownership change can make pending
input readable; a backing no interrupt feeds is re-polled at its own
interval. This is login's text prompt: it parks on its console together with
the notices its choice of login rests on.

It accepts a `PortRoom` member (`plans/APPWIN.md` AW4), the **send**-side
twin of the `Port` member: `id` names a message port the caller may post
to, and the add applies the *send*-authority check `ipc_send` itself
applies — the caller here is the sender, not the binder, so the `Port`
kind's owner check does not fit. An unknown port and one the caller may
not send to refuse with the same oracle-free `NotFound`. The member is
ready when a send of the port's largest message would be admitted: the
caller's lane there is below the port's per-sender depth, and all the caller
holds against its `ipc-queue-bytes` limit, wherever it is held, leaves room for
that message and any lane the send opens or grows; the port is gone; or the
caller no longer holds the send authority — the last two because a sender parked on
either would wait forever, and an unconditionally-ready member tells an
unauthorised caller
nothing about the mailbox. Readiness is a non-consuming, **level-triggered**
peek; the woken sender's own `ipc_send` takes the slot. Level rather than
an edge on the occupancy falling, because the member is armed *after* a
send was refused: an edge seeded at that moment would already have passed
if the receiver drained in between. The wake is **targeted** — a port
records each task parked for its room with the process it waits as, and a
committed `ipc_recv` names exactly the tasks waiting as the sender whose
message it took, however many there are, so a busy port never disturbs an
unrelated waiter — and every task waiting at a port is woken when the port
is torn down, once the registry's lock is released, or when its owner admits
one sender, since either changes every lane at once. Only
sets that contain a `PortRoom` member join the room wake queue. A member short
of budget is woken through the budget queue instead: the first scan that finds
it so registers the thread there under its process and scans again before
parking; a receive of one of the process's messages at any port, the
collection, withdrawal or timeout of one of its calls, or a change to its limit
wakes that key, and a teardown discarding queued messages or calls wakes every
budget waiter, each at the cost of a fence and one load while nobody waits.
This is
what lets the desktop hold an app-ward event a full mailbox refused (a
window resize, a file-picker conclusion) and deliver it when the app
drains, instead of dropping it or polling for capacity.

It accepts a `StreamRoom` member (`plans/SSH.md` §1.1), the **write**-side
twin of the `Stream` member: `id` names a descriptor of the caller's own
open table holding a stream end opened for *writing* — a pipe write end, a
pty master, or a pty slave — and a read end, a path- or resource-backed
descriptor, an unopened number, or another task's descriptor all refuse
with the same oracle-free `NotFound` at add. The member is ready when a
write would **not** be refused for want of room: the ring is below
capacity, or the stream is broken, the latter so a writer parked on a
departed reader wakes and its own write fails `BrokenPipe` rather than
waiting forever on a stream nothing will drain. Readiness is a
non-consuming, level-triggered peek — the woken owner's own write takes the
room — so the owner disarms the member whenever it has nothing queued,
exactly as for `PortRoom`. Both stream kinds register on the same pipe wake
queue, under the ring side each waits on: a peer's drain releases the space
a room member waits on exactly as an append releases the bytes a read
member waits on, so neither disturbs an unrelated waiter.

Without it a parent multiplexing a long-lived worker over a pipe pair has
no wake to retry a refused write on — only reply readability ever reaches
it, so a worker that consumes a burst and emits nothing leaves the parent's
queued bytes stranded and polling for room is forbidden. This is what makes
the duplex sandbox session (`lib/sandbox`'s `session` seam, the monitor↔
worker flow control of `plans/SSH.md`) deadlock-free by construction: the
worker may block on its pipe precisely because the parent never does.

It accepts a `SystemNotice` member (`plans/NOTICE.md`): `id` is a
`NoticeTopic` — the desktop's own state, the mount table's composition, the
memory-pressure band — and the member is ready when that topic's generation
differs from the one it last observed, with reporting it advancing the
observation. Nothing is owner-checked, because each topic is a machine-wide
fact no principal owns and each was already readable through an existing
query; *publishing* is what carries authority. An `id` outside the topic set
refuses with the same oracle-free `NotFound`, and a wide `id` is refused
rather than truncated into a topic it is not. One queue holds every
subscriber, because each topic is a single value and a woken waiter re-checks
its own topic's generation; its wake is a lock-free flag drained in
dispatcher context, which the memory-pressure publisher requires (it fires
from inside whatever was spending memory) and the mount publisher too (it
holds the filesystem's locks). This is what lets an application re-theme the
moment the session switches appearance, a file manager re-read its places
when a volume is attached, and a process holding rasterised glyphs give them
back as memory tightens — each woken by the edge, none polling.

It accepts a `File` member: `id` is a descriptor of the caller's own table
naming a node on a mounted volume, ready when the node has changed since the
member last reported — a write, truncate or metadata change to a file, or an
entry created, removed or renamed under a directory. It is the wake `tail -f`
follows a log and its rotation by. A descriptor on a volume that records no
changes refuses with `NotFound`.

It accepts a `DirWatch` member: `id` is a descriptor of the caller's own table
carrying a watch armed by `fs_watch` (no. 136), ready when the watched
directory has changes to drain, was removed, or the mount table moved. The
watch is on the directory the descriptor is bound to, so renaming it or a
directory above it changes nothing it reports. It is edge-triggered and paced
in the kernel —
an isolated change reports at once, a storm at most once per the latency the
watch was armed with, the trailing report taken as the wait's one-shot
deadline. A watch already spent (its directory gone) refuses with `NotFound`.
Draining is `fs_watch_read` (no. 137). See
[Directory watches](../filesystem/watch.md).

It accepts a `Foreground` member: `id` is a descriptor naming a terminal the
caller reads — a pty slave of its own table, or a console behind one of its
readable inherited standard streams (anything else refuses with `NotFound`).
It is ready when that terminal has changed hands since the member was added
or last reported — granted, claimed, released, or cleared with a dead owner —
an edge on the terminal's ownership generation, consumed when reported. The
woken program asks `foreground_held` (no. 139) where it now stands.

It accepts a `ConsoleDamage` member: `id` is `0`, admitted only for the driver
of the node discovery marked to host the kernel console (anyone else refuses
with `PermissionDenied`), so a display that hosts the console only once it
finds a sink can join before it does. It is level-triggered, ready while the
console is hosted for that driver instance (`console_adopt`, no. 141) and owes
it painted rows; taking them with `console_damage` (no. 148) idles it.

It accepts a `LeaseBreak` member: `id` is `0`, standing for every lease the
caller's process holds (anything else refuses with `NotFound`). It is
edge-triggered on the process's break generation, ready once a break of any
of them has started, asked for less, or been forced since the member last
reported — so a holder that answers only once its own client has is not
woken on every wait meanwhile; `fs_lease_breaks` (no. 187) names the
descriptors, and `fs_lease` (no. 185) acknowledges each.

It accepts a `LeaseRoom` member: `id` is a `LeaseRoom` — a descriptor of the
caller's own table naming a regular file, of any access and authority, in the
low word, and a lease level above it (anything else refuses with `NotFound`).
It is level-triggered, ready while every lease another process holds on the
file is within that level or past the end of its break, and is woken whenever
a breaking lease is lowered or released: how a caller refused `WouldBlock`
learns when to ask again. See [Leases on open files](../filesystem/leases.md).

`self_origin` (no. 68) is the self-directed twin of `call_peer_origin` (no.
58): where that lets a server read the kernel-attested identity of the *peer*
it is servicing, `self_origin` lets a task read its *own*. The kernel builds
the caller's `Origin` — trust domain, owning uid/gid, task id,
process-instance `ProcId`, the non-secret effective-capability summary (the
membership bitmap, no capability tokens), and the app identity, if any —
entirely from the caller's own kernel-held task record
(`TaskCapabilities::attest_origin`), never a caller-supplied value, so a task
can neither forge another principal's identity nor inflate its own. It is unprivileged (a task may always learn its
own identity, like `boot_id_get`) and not audited, and fails closed
(`BufferTooSmall`) on a buffer shorter than `ORIGIN_WIRE_LEN`. The journal
service (`journald`) uses it to stamp the trusted records it authors itself
(the segment self-events and the `security` spoof-notes) with its own attested
origin rather than a fabricated one. The Rust wrapper is
`tairix_rt::self_origin`; the C stub is `tairix_sys_self_origin`.

`child_origin` (no. 170) is the parent's twin of `self_origin`: it reads the
`Origin` of a live child the caller spawned, named by the pid `spawn`
returned. A parent that talks to its child over pipes, which attest no peer,
learns from it the `ProcId` to name the child by in an `fd_grant` or a
`shm_map_from`, rather than trusting the child's own claim. The kernel
authorises the pid as `signal` does, as a live child of the caller's process,
and builds the origin from the child's own record, so until the child's
program is verified it carries no app identity and no capabilities. A parent
holds its child's pid until it reaps it, so the answer is never a later
holder's. Every other pid — another process's child, the caller itself, a
child that has exited, reaped or not, a number never drawn — is the same
`NotFound`, and a buffer shorter than `ORIGIN_WIRE_LEN` is `BufferTooSmall`.
It is unprivileged and not audited, like `self_origin`: learning who its own
child is grants a parent no authority. The Rust wrapper is
`tairix_rt::child_origin`; the C stub is `tairix_sys_child_origin`.

`terminal_size` (no. 63) reports the character-cell grid of the text console
backing a caller's standard stream — `fd` (typically `STDOUT`), then the
`(out, len)` buffer the encoded `tairix_abi::TerminalSize` (rows, then columns,
two little-endian `u16`s) is written to — so a full-screen terminal program
(`top`) draws to the real display extents. It is
**ungated** and unaudited, the same unprivileged observer baseline as
`clock_get` / `wall_time_get`: asking how big one's own terminal is grants no
authority. The handler resolves `fd` against the caller's descriptor table
(a non-open descriptor → `NotFound`), resolves its backing console, and
reports a size **only** for a console whose geometry the kernel actually
knows — a framebuffer text console, whose grid is a function of the panel
resolution and the font (`VideoConsole::geometry` → the live
`video::text_grid`). For a byte-stream console (a UART) the true size of the
remote terminal is a property of the far-end emulator, unknowable to the
kernel: the call fails closed with `NotImplemented` and the client terminal
library applies the conventional 80×24 fallback — the size policy lives in the
client, and the kernel never fabricates a size (`AGENTS.md` §5.4). A buffer
shorter than the wire length fails closed with `BufferTooSmall`. The
first-party Rust wrapper is `tairix_rt::terminal_size`; the C stub is
`tairix_sys_terminal_size`.

`pty_set_size` (no. 98) is the tty `TIOCSWINSZ` analogue: the **master**-end
holder of a pseudo-terminal (`pty_create`, no. 97) sets its character-cell
geometry after create, so the shared `tairix_abi::TerminalSize` both ends
observe (and `terminal_size` reports) tracks the window. The graphical terminal
calls it whenever its screen takes a new size, so the hosted shell's prompt
sizing and any full-screen program re-lay-out for the size the screen really
has. It is **ungated** and unaudited, the same
unprivileged baseline as `pty_create`: it reaches only the caller's own pty. The
handler validates `rows`/`cols` (non-zero, `u16`-bounded) into a `TerminalSize`
(a zero or oversized dimension → `OutOfRange`, before any state is touched) and
resolves `fd` against the caller's descriptor table as a pty **master**
(`AddressSpaceRegistry::pty_master`); a descriptor that is not the caller's pty
master fails closed with `NotFound`, never leaking which case occurred. The
first-party Rust wrapper is `tairix_rt::pty_set_size`; the C stub is
`tairix_sys_pty_set_size`.

`mem_map` / `mem_unmap` are deliberately **ungated** (no row above). They
grow and shrink the caller's *own* hardware-isolated address space with
anonymous `RW` memory, which grants no authority over anything else — the
same unprivileged baseline as "list my own processes" (`AGENTS.md` §16.6).
There is no global user heap and no cross-process mapping; shared memory
stays the capability-checked IPC object (`AGENTS.md` §4).

`code_install(compiler, target, base, len)` (no. 172) is how a just-in-time
compiler's output comes to run without any process ever holding a mapping that
is writable and executable (`plans/BROWSER.md` BR26). `compiler` and `target`
must be distinct, live, sandboxed children of the caller, each authorised as
`child_origin` authorises a pid; anything else is `NotFound` or
`PermissionDenied` before any memory is looked at. A compiler's first install
pairs it with that target for the compiler's life — the pair names the
target's address space, which no successor to its pid shares — so a
compromised compiler reaches only the sandbox it already serves. Every page of
`[base, base + len)`, rounded up to whole pages, must be anonymous memory the
compiler mapped and wrote; a page the compressed tier parked is restored first,
in the same hold of the compiler's space that moves it, one never written
refuses the whole range (`NotFound`), and one the tier lost refuses it
(`MediumError`). The target's address-space bound is
charged and a placement taken in its code window before a page moves, so a full
window (`OutOfMemory`) or a passed bound (`OutOfRange`) leaves the compiler's
range as it was. The pages then leave the compiler with what they hold — out of
its holding as `mem_unmap` takes them, off every CPU and out of its snapshot —
and every page's data-cache lines are cleaned and every CPU's instruction fetch
fenced past them before any is mapped read-execute, never writable, in the
target, where they are published to the target's snapshot so the copy path
reads what it executes. Only a page-table exhaustion (`OutOfMemory`) or a
platform that refused the fence (`DeviceFault`) can refuse the install after
that, the compiler's pages then scrubbed and freed. The target gives code back
with `mem_unmap`, which recognises a range in its code window and credits each
installed page. The two spaces are never locked at once. Audited. Wrapper
`tairix_rt::code_install`; C stub `tairix_sys_code_install`. A compiler
stages its code with `tairix_rt::stage_code`, which maps fresh pages, writes
the code into them and leaves them owned by no Rust value, so their leaving
the process is never seen.

`mem_pin` (no. 92) / `mem_unpin` (no. 93) mark and clear the caller's
entire anonymous memory — current and future — as **pinned**: ineligible
for the compressed `ramzip` tier and any future lower swap tier
(`plans/STRESSTEST.md` ST2, the API behind `plans/SWAPSWAPSWAP.md`
section 5's pinned class). The pin is gated on `CAP_MEM_PIN` — exempting
memory from pressure management is a system-wide denial-of-service lever —
and bounded by the caller's effective `pinned-memory-bytes` limit (see
[resource limits](resource-limits.md)): a footprint already past the soft
bound is refused `OutOfRange`, and while pinned the same budget caps
further anonymous growth (`mem_map`, `file_map`, the demand-grown stack).
The unpin is **ungated** — releasing the caller's own exemption narrows
its footprint and grants nothing (the `mem_unmap` posture). Both edges
are audited so the trail carries every pin window. The mark is
process-scoped state in the per-task registry: never inherited across
`spawn` (a child starts unpinned even when its parent is pinned) and
cleared on exit. Pinning grants no residency promise beyond "never enters
a swap tier": pages still fault in lazily, zero-on-free and encryption
guarantees are unchanged, and the process stays killable. The `tairix_rt`
wrappers tell the process's heap too, which then gives back no page it has
mapped until the unpin. First-party
Rust wrappers are `tairix_rt::mem_pin` / `tairix_rt::mem_unpin`; C stubs
`tairix_sys_mem_pin` / `tairix_sys_mem_unpin`.

`sched_set_realtime` (no. 95) sets the calling task's **scheduling class**:
`realtime` non-zero enters the strict-priority real-time band
(`SchedClass::Realtime`), zero returns to the fair time-shared class. A
real-time task is dispatched ahead of every time-shared task on its CPU and
is never preempted by one, so a CPU-bound workload cannot delay its wake —
the microkernel threaded-IRQ / `SCHED_FIFO` analogue an interrupt-serving
driver needs to service its device before a hardware ring drains (the xHCI
USB host controller is the first holder; see
[the scheduler](scheduler.md#real-time-scheduling-class) and `plans/USB.md`).
It is **self-only** — a task can reclass only itself, keyed by the
kernel-trusted caller id, never a caller-supplied target (no ambient
authority) — and gated by `CAP_SCHED_REALTIME` in both directions: because
scheduling class is per-task state and the capability is static, only a
holder is ever real-time and only a holder ever leaves the class, so gating
both denies a legitimate caller nothing while keeping entry firmly closed.
The handler records the class on the caller's own scheduler task (a plain
atomic store, no run-queue mutation, so it is safe from inside the caller's
in-flight dispatch) and the task adopts it at its next enqueue; the usual
caller elevates itself once at start-up, then blocks on its device IRQ, so
every subsequent wake is strict-priority. Every call is audited. First-party
Rust wrapper `tairix_rt::sched_set_realtime`; C stub
`tairix_sys_sched_set_realtime`.

`wait` (no. 16) is likewise **ungated**: a process may only wait on its
*own* children, so reaping one grants no authority over any other
principal (the same §16.6 baseline). It is, however, *audited* — reaping a
child is a process-lifecycle state change (a principal disappears), exactly
as `spawn` and `exit` are audited (`AGENTS.md` §5.4.4). `pid` is either
a specific child's PID or `tairix_abi::WAIT_PID_ANY` (`-1`, wait for any child);
`status` is a non-null user pointer the kernel writes the typed
`tairix_abi::WaitStatusRecord` to (`kind` exited or stopped plus the exit
code or stopping signal — decoded fail-closed by
`tairix_abi::WaitStatusRecord::decode`, never a bit-packed POSIX status
word); `flags` is a `tairix_abi::WaitFlags` set. The handler reaches
the scheduler-side reaper through the
`kernel/core::procwait::ProcessWait` seam, which is installed at boot like
the `spawn` / `mem_map` producers. The boot path installs the real
`KernelProcessWait` producer (`plans/SPAWN.md` SP6b): it owns the
parent/child + exit-status bookkeeping (`ProcessTable`) — a child is
recorded against its parent at `spawn` admit, its exit code is captured by
the `exit` handler, and the parent's `wait` cooperatively parks (via the
scheduler reschedule path) until a matching child is reapable, then reaps
it. The table indexes each parent's own children, so a `wait` never walks
another parent's; `WAIT_PID_ANY` takes the child that exited first; and an
exit or a stop wakes only its own parent's waiters, in `wait` or on a
wait-set's `Child` member. A child spawned as a parser sandbox
(`SPAWN_FLAG_SANDBOX`) is **private** to the code that spawned it: only a
`wait` naming its pid reaps it or reports its stop, and `WAIT_PID_ANY` and
the wait-set's any-child member neither take it nor become ready for it. A
process reaping "any child" for its own job control could otherwise reap a
library's worker first and leave that library unable to learn why the
worker ended. The room an exit or a stop needs is taken when
the child is recorded, so neither allocates, and a table that cannot grow
refuses the `spawn` rather than start a child no parent could reap. A `wait` issued before that install (or by a non-parkable task) fails
closed with `NotImplemented` through the default `NULL_PROCESS_WAIT`
(`AGENTS.md` §2.9). The first-party Rust wrapper is `tairix_rt::wait`.

With `WaitFlags::NONBLOCK` set the call **polls** instead of blocking — the
reap the shell's job control performs to report finished background jobs
before the next prompt, and PID 1 `init` uses to reap the session without
parking. It reaps an already-exited child (returning its PID and copying
the exit code out, exactly as the blocking form does), or — when a matching
child is still running — returns `WouldBlock` (the `abi-v1` "nothing yet,
retry" signal) without parking the caller, leaving `status` untouched. The
producer serves the poll through the same report-then-take primitive the
blocking loop uses (`ProcessTable::peek_report`, `ProcessTable::take_report`),
so the two can never diverge, and a
poll that finds nothing reapable is audited as the benign
`SYSCALL_HANDLER_WOULD_BLOCK` (Debug), not an ERROR — so a polling
job-control loop never floods the log (`AGENTS.md` §2.1 / §19.4). The
first-party Rust wrapper is `tairix_rt::try_wait`; the C stub `tairix_sys_wait`
takes the flags argument and the header defines `TAIRIX_WAIT_FLAG_NONBLOCK`,
`TAIRIX_WAIT_FLAG_STOPPED`, and the `tairix_wait_status_t` record.

With `WaitFlags::STOPPED` set the call also reports a child freshly
**stopped** by `Signal::Stop` (`plans/SPAWN.md` SP9 — the `WUNTRACED`
analogue the shell's job control uses): it returns the child's PID and
writes a *stopped* record — **without reaping the child**, which stays
tracked and resumable through `Signal::Continue`. Each stop is reported
exactly once (edge-triggered; a `Continue` clears an unobserved stop so a
stale report never follows a resume, and an exit supersedes one). Both
reports carry the job-control generation they were decided at, and one no
newer than the last is dropped, so a stop's report arriving after the
continue that overtook it never reads a running child stopped. With the
bit clear a stopped child is invisible to `wait`, exactly as before. The
simple wrapper for a parent with no job control is `tairix_rt::wait_exit`.

`signal` (no. 64) delivers a control signal to another process
(`plans/SPAWN.md` SP7, `plans/NEW-TASKBAR.md` T11) — the job-control
primitive the shell's `fg`/`bg`/kill drive and the process control a task
manager needs. Its target rule is a precedence the handler decides in one
place, before any delivery:

1. **The caller's own live child** — the parent/child relationship is the
   authority and **no capability is required** (the §16.6 own-process
   baseline). This is the shell's path and is unchanged.
2. Otherwise, a process whose **kernel-attested owner uid equals the
   caller's** — a principal already controls its own processes, so this
   needs no capability either.
3. Otherwise, only a caller holding **`CAP_PROC_CONTROL`** may signal a
   process belonging to a *different* principal. Without it the call is
   refused with `PermissionDenied`.

Every call is audited — delivering a signal is a process-lifecycle
decision, exactly as `spawn`/`wait`/`exit` are audited (`AGENTS.md`
§5.4.4) — and a cross-principal decision (steps 2 and 3, allowed or
denied alike) additionally emits the `PROCESS_SIGNAL_CROSS_PRINCIPAL`
record (audit id 4036, [kernel audit events](kernel.md)) naming the
caller task id, the target's pid and task id, the requested signal, and
the rule that decided it. `signal` is a closed `tairix_abi::Signal`
discriminant
(`Continue` = 1, `Terminate` = 2, `Kill` = 3, `Interrupt` = 4, `Stop` = 5),
and the reserved `0` or any
other value fails closed with `OutOfRange` before dispatch (validate every
input). The handler reaches the scheduler-side deliverer through the
`kernel/core::procsignal::ProcessSignal` seam, installed at boot like the
`wait` producer, whose two halves keep authority and mechanism apart:
`resolve_child` answers "is this pid a live child of that sender?" and
`signal_task` delivers to an **already-authorised** target. A `pid` that
is not a child takes the cross-principal path above, where a non-positive
`pid` or one with no live capability record fails closed with `NotFound`
— never a guess — and a `signal` issued before the producer is installed
fails closed with `NotImplemented` through the default
`NULL_PROCESS_SIGNAL`, never pretending a signal was delivered
(`AGENTS.md` §2.9). The concrete
deliverer is `kernel/core::procsignal::KernelProcessSignal` (`plans/SPAWN.md`
SP7b): it composes over the `KernelProcessWait` producer — the one owner of
the parent/child + exit-status bookkeeping, so authorisation and the reaped
status share a single definition — and the live scheduler, and delivers by
driving it: `Continue` resumes a stopped child (`SchedulerPolicy::resume`, a
no-op for a running one, also clearing any unobserved stop), `Terminate` /
`Kill` / `Interrupt` terminate the child
(`SchedulerPolicy::exit`) — unless the target has opted its
termination-request signals into observable delivery through
`signal_intake` (below), in which case a `Terminate`/`Interrupt` with a
free pending slot is *recorded* as the target's observable event instead
of terminating it (`Kill` is never observable) — and record the signal's
POSIX-familiar
termination status (`Signal::termination_status`: `Interrupt` → 130,
`Kill` → 137, `Terminate` → 143 — the `128 + n` codes a shell user already
scripts against, deliberately not our wire discriminants) so the parent's
`wait` reaps it — distinguishable from a self-`exit` — and `Stop` stops every
thread of the child and records the stop for a `WaitFlags::STOPPED` wait.

A stop or continue advances the process's job-control generation (odd while
stopped) under the thread-group table's read lock, then collects its threads a
batch at a time under that lock, giving each batch that generation on its kill
gates and driving their scheduler state to match with no lock held, so a
fan-out over a large group allocates nothing and holds up no other CPU's
syscall. A thread keeps only the newest generation it
is given, so a slow stop cannot undo a continue that overtook it, and every
party re-reads the gate after acting until the scheduler agrees with the newest
decision — taking back a stop of its own that a newer read says to leave
alone, since the thread's entry into a body, or a kill, can overtake the read
it was decided on. A thread outside any kernel body is stopped by the scheduler
(`SchedulerPolicy::stop`, a state no wake leaves, so only `Continue` or a kill
ends it); one inside a body is never — it may hold kernel state another thread
waits on, such as a lock handed to it while it slept — and instead stops itself
at the edge of the body, where it holds none. A thread created while its
process is stopped takes the generation at registration as its own, under the
table's write lock, and joins stopped; it stays parked until its creator starts
it, which a continue arriving first does not change. The
first-party Rust wrapper is
`tairix_rt::signal`; the C stub is `tairix_sys_signal` and the header defines
`TAIRIX_SIGNAL_CONTINUE` / `TAIRIX_SIGNAL_TERMINATE` / `TAIRIX_SIGNAL_KILL` /
`TAIRIX_SIGNAL_INTERRUPT` / `TAIRIX_SIGNAL_STOP`.

A termination never lands **inside the kernel**. A child executing a kernel
body on its own stack may hold state only its own unwind can release — a
mount's per-volume `SleepLock`, an in-flight block-I/O descriptor the device
is still writing, heap owned by its stack frames — so destroying it
mid-flight would leak that state (the motivating defect: a killed writer left
its volume's lock held forever, deadlocking every later filesystem call on
that mount). A syscall handler is such a body, and so is the deferred-load
body a launching child materialises its own image in: a *parked* one looks
quiescent to the scheduler, whose per-task body lock is free the moment it
suspends, so nothing but the gate stops the terminate path reclaiming a
half-unwound stack.

The signal producer therefore records each thread's death in the **kill
gate** (`kernel/core::procsignal`) *before* acting on it, and the gate decides
where the death is owed. A victim inside a kernel body is woken out of any park
(every in-kernel park loop re-tests after a wake and unwinds with
`Errno::Interrupted` when a death is owed, so an indefinite wait — a console
read, `waitset_wait`, a blocking `wait`, a pipe park, `irq_wait` — never leaves
a task unkillable) and dies at that body's **own boundary** once it has unwound:
the boundary records the `128 + n` status, runs the one shared resource
reclaim, and suspends the task with an `Exit` action. The completed syscall's
result (including that `Errno::Interrupted`) never reaches user space, and a
killed loading child never enters user mode. A victim outside the kernel holds
no kernel state: one that is quiescent is retired and reclaimed on the spot,
and one still executing is told to die and dies where the scheduler retires it,
the dispatch loop landing its death then. The deferral is invisible to the
signalling parent — `signal` answers `0` and `wait` reaps the child when the
exit is recorded, typically a few block-I/O milliseconds later at worst.

Four rules make each death land exactly once:

* **Recorded first.** The death is in the gate before the scheduler is told
  anything, so a victim retired by its own CPU before the killer returns still
  finds it; recorded afterwards, it could arrive after the only point that
  looks for it.
* **Owed where the victim is.** Each thread has its own gate, one word an
  admission installs before the thread can run. Whether a death is owed at a
  boundary or at a retire is decided on that word: the victim's entry into the
  kernel sets its in-kernel bit with one read-modify-write and a claim records
  the death with another, so the two linearise. The thread reaches its gate
  through the copy its dispatcher publishes on its CPU while it runs, so a
  syscall or a fault touches no structure another CPU contends on; killers find
  it by id in the gate registry. A thread that enters a kernel body — a
  syscall, the deferred-load body, the user-fault resolver — with a death
  already owed never runs that body: it goes straight to its boundary. The
  scheduler retires a thread told to die at its next stopping point, and inside
  a body that would free a stack whose frames still own kernel state. A thread
  stopped at a kernel edge owing its death is resumed before it is woken, and a
  thread owing a death is never held by a stop. The count of owed deaths the
  dispatch loop consults is raised before a death is on a gate and lowered
  only after it is taken, so it reads high at worst, never below the deaths
  owed.
* **Landed only once retired.** A dispatch returns on a yield and a park as
  well as on a retire, so the dispatch loop lands a death only for a thread the
  scheduler reports `Exited`.
* **Claimed only against members.** A group death is claimed against the
  threads the group table holds, under its read lock, and every thread's
  teardown withdraws its membership before it clears the gate — so no death is
  recorded that its teardown would not clear, however stale the killer's view
  of the group. A thread registered while its group is dying finds its
  creator's death owed and is refused.

`peer_watch` (no. 130) is how a service learns that a process it holds state
for has gone — a client's sockets, sessions, or counted connections, where the
service is not the client's parent and nothing the client left behind rings.
`op` is a closed `tairix_abi::PeerWatchOp` (`Watch` = 0, `Unwatch` = 1,
`Take` = 2) and the argument one 16-byte process-instance id (`ProcId`), read
for a watch or unwatch and written by a take. A watch says only that a process
has gone and grants nothing, so it needs no capability, and every operation
acts on the calling thread's own watches. An id is learnt from a
kernel-attested `Origin`: its CSPRNG half makes it unguessable for any process
admitted once the kernel's random reserve is seeded, while a bootstrap
principal's (PID 1, the storage floor) carries only the counter, so anyone can
watch those — whose exit the machine shows anyway.

A watch is registered only on an instance whose capability record the kernel
still holds, checked under the capability table's lock; the record's removal
at teardown is the one path an instance ends by, and it fires every watch on
it. So a watch either precedes the exit and fires, or finds the instance gone
and is refused `NotFound`, which the caller treats as the exit — none is ever
missed. Each watch reserves the slot its exit will occupy, so firing never
allocates; a fired watch is dropped, and a thread's watches and untaken exits
die with it. The registry is owned by the kernel state and reached by
reference from the syscall handlers and every teardown path. The first-party
wrappers are `tairix_rt::peer_watch`, `peer_unwatch`, and `peer_exit_take`;
the C stub is `tairix_sys_peer_watch` with the `TAIRIX_PEER_WATCH_OP_*`
constants.

`signal_intake` (no. 94) operates on the calling process's own **signal
intake** — the fail-closed signal-observation opt-in (`plans/STRESSTEST.md`
ST3). TAIRiX deliberately ships **no** user-installed signal handlers: a
handler trampoline (asynchronous user-mode re-entry) has no other consumer
and a large attack surface, so observation is event-shaped instead. `op`
is a closed `tairix_abi::SignalIntakeOp` discriminant (`Enable` = 0,
`Disable` = 1, `Take` = 2); any other value fails closed with `OutOfRange`
before dispatch. `Enable` opts the caller's termination-request signals —
`Interrupt` (the console `^C`) and `Terminate`, **only** — out of
default-terminate and into delivery as one pending observable event, held
in a single per-task slot in `kernel/core::procsignal`. The pending event
is waited on through a wait-set member of kind `WaitSourceKind::Signal`
(id `0`, above) and drained with `Take`, which returns the drained
signal's wire discriminant — the event-driven shape every other waiter has
(`AGENTS.md` §2.23), never a poll loop. The signals stay honest: `Kill`
is never observable or maskable, `Stop`/`Continue` stay scheduler-side,
and a **second** termination-request signal arriving while one is pending
undrained **escalates to the default terminate path** — an opted-in
process that stops draining stays killable with a plain `^C ^C`, no
capability, no privileged override. `Disable` restores the default
disposition but refuses `WouldBlock` while an observation is pending
undrained — a recorded termination request is never silently discarded;
drain it and act on it. `Take` with nothing pending is `WouldBlock` (park
on the wait-set, then retry); `Take` without the opt-in is `NotFound`.
`Enable` on a heap that cannot hold the opt-in is `OutOfMemory`, the caller
left on the default path.
The opt-in is process-scoped: never inherited across `spawn` (a child
starts with the default disposition) and cleared by the shared task
reclaim on every death path. Own-process disposition needs no capability
(the `stream_input_mode` tier); every call **is** audited like `signal`
itself, so the trail carries the opt-in, the opt-out, and each observed
delivery's drain — and both delivery routes into the intake are already
audited at their source (the sender's audited `signal` call; the console
line discipline acting on the terminal owner's standing foreground
instruction). The first-party Rust wrapper is `tairix_rt::signal_intake`;
the C stub is `tairix_sys_signal_intake` and the header defines
`TAIRIX_SIGNAL_INTAKE_OP_ENABLE` / `TAIRIX_SIGNAL_INTAKE_OP_DISABLE` /
`TAIRIX_SIGNAL_INTAKE_OP_TAKE` beside the `TAIRIX_WAITSET_OP_*` and
`TAIRIX_WAIT_SOURCE_*` member vocabulary.

`system_power` (no. 105) requests a **platform power transition** — the
`reboot(2)` analogue. The action is the closed `tairix_abi::PowerAction` wire
discriminant: `1` = `PowerOff` (shut down the machine), `2` = `Restart` (reboot
the machine); the reserved `0` or any unknown value fails closed with
`OutOfRange` before the transition is attempted, so a zeroed or garbage
register can never resolve to a power-off. The handler **flushes every mounted
volume** first, then asks the platform to stop — in that order. If a flush
fails, the transition is abandoned, the flush's own error is returned to the
caller, and the machine keeps running; a shutdown never abandons buffered
writes. It **does not return on success**, because the platform stops. Every
value a caller can observe is a refusal with the machine still running:
`OutOfRange` (unknown action), `PermissionDenied` (missing capability), the
flush's own error, or `NotSupported` when the port has no primitive for the
requested transition (e.g. `Restart` on a target that can only `PowerOff`). It
is gated on **`CAP_SYSTEM_POWER`** (the administrative ceiling) and
**audited**: the dispatcher emits one `SYSTEM_POWER` record (audit id 4262,
[kernel audit events](kernel.md)) before the platform stops, naming the caller
task id and the requested action, so the trail survives the shutdown; refusals
are audited by the dispatcher's existing path. The first-party Rust wrapper is
`tairix_rt::system_power` (returning the raw `0`/`-errno` convention); the C
stub is `tairix_sys_system_power` and the header defines
`TAIRIX_POWER_ACTION_POWER_OFF` and `TAIRIX_POWER_ACTION_RESTART` beside the
`TAIRIX_SYS_SYSTEM_POWER` and `TAIRIX_CAP_SYSTEM_POWER` constants.

`sched_set_priority` (no. 104) moves a process to a **time-shared
scheduling service level** (`plans/NEW-TASKBAR.md` T12) — the `nice`
analogue the Switchboard's "lower priority" pressure action drives. The
level is the closed `tairix_abi::SchedPriority` vocabulary (`High` = 1,
`Normal` = 2, `Low` = 3; every process is admitted at `Normal`), carried
as a `u32`; the reserved `0` or any unknown value fails closed with
`OutOfRange` before dispatch, exactly like a bad `Signal`. Its target
rule is `signal`'s, resolved by the same shared handler helper so the
two can never drift: the caller's **own live child** needs no capability
(resolved through the same `ProcessSignal::resolve_child` bookkeeping),
else a process of the caller's **own principal** (kernel-attested owner
uid) needs none, else only a holder of **`CAP_PROC_CONTROL`** may act on
another principal's process. On top of that target rule sits one more
gate: **raising** service — asking for a level that outranks the one the
target's principal set (`SchedPriority::outranks`) — always
requires `CAP_PROC_CONTROL`, whatever the target, so no user can weight
their own work above other principals' fair share; lowering and
re-stating the current level (an idempotent success) follow the plain
target rule, mirroring how `rlimit_set` lets anyone lower a bound but
gates a raise on `CAP_RLIMIT_RAISE`. Every call is dispatcher-audited
like `signal`, and each decision that reaches beyond the own-child
standing grant — a cross-principal target (allowed or denied) or any
raise attempt — additionally emits one `PROCESS_PRIORITY_CHANGE` record
(audit id 4037, [kernel audit events](kernel.md)) naming the caller task
id, the target's pid and task id, the requested level, the deciding
rule, and whether it was a raise; an own-child lowering stays unrecorded,
exactly as own-child signal delivery does. The level is the
**process's** (`tairix_kernel_sec::ProcessLevel`, held with its threads):
every thread of the target is brought to it, and a thread created later
joins at it. It takes effect at each thread's **next enqueue** through the
one `SchedulerPolicy::set_priority` / `priority` contract every policy
implements (CFQ and EEVDF re-derive their 4:2:1 fair-share weight from
it on every enqueue; MLFQ places the task in that band *now*, its
demotion and anti-starvation boost rules still apply afterwards — the
starvation guarantee is never suspended to pin a task low, see
[the scheduler page](./scheduler.md)). A process holding a seat's display
(`display_acquire`) runs in the `High` band for exactly as long as it
holds one — released, revoked or unplugged, it drops back to the level
its principal set, one set meanwhile included — so the session that owns
the screen keeps its frames however busy the applications under it are;
that band is the kernel's, not a level anyone set, and raising the set
level still needs the capability. A non-positive or unknown `pid`, or a
target none of whose threads the scheduler still knows, fails closed with
`NotFound` — never a guess — and a call before the process-signal
producer is installed fails closed with `NotImplemented`. The reported
level is observable: the sysinfo process record carries each process's
current `priority`, read from the scheduler's own record, which is how
the Switchboard renders an already-lowered culprit's action as spent
instead of re-offering it. The first-party Rust wrapper is
`tairix_rt::sched_set_priority`; the C stub is
`tairix_sys_sched_set_priority` and the header defines
`TAIRIX_SCHED_PRIORITY_HIGH` / `TAIRIX_SCHED_PRIORITY_NORMAL` /
`TAIRIX_SCHED_PRIORITY_LOW` beside the `TAIRIX_SIGNAL_*` vocabulary.

`console_foreground` (no. 72) grants (or releases, `pid = 0`) the
**controlling ownership** of the console behind readable descriptor `fd`
— the `tcsetpgrp` analogue (`plans/SPAWN.md` SP9, `plans/DISPLAY.md` D5).
`pid` is a live child of the caller to hand the terminal to, or the caller's
own pid to hold the terminal itself. The foreground owner is a kernel-tracked
process instance with two enforced consequences. First, **only the owner drains the
console's input queue or changes its line discipline**: while an owner is
recorded, any other task's `stream_read` / `stream_input_mode` on that console
is refused with the typed `NotForeground` (errno 27) *before any input is
consumed* — a background reader fails closed instead of being stopped by a
racy `SIGTTIN`-style asynchronous signal. The gate is asked again before every
byte a parked read takes, and each change of hands wakes the parked readers to
ask it, so a reader parked before the console changed hands takes nothing
after; an unowned console reads openly. Second, the console's **cooked-mode**
line discipline consumes `^C`/`^Z` at arrival time (every input producer — the
UART RX interrupt handler, the seat registry's keyboard sink — pushes through
the console device's input filter) and queues `Signal::Interrupt`/`Signal::Stop`
for the owner when the owner is a **job** — a process the terminal was handed
to. A process holding its own terminal is no job, and reads those bytes. The
queueing is a
single atomic store (interrupt-safe) and the scheduler-driving delivery
runs at the next dispatcher-context drain, through the same
`KernelProcessSignal` engine the `signal` syscall uses (installed as the
`ForegroundSignal` hook at boot). Raw/secret modes and an unowned console
pass every byte through unchanged, so a full-screen program still
receives literal control bytes. It is gated on `CAP_CONSOLE_READ` (the
`stream_input_mode` terminal-control gate) and audited; the authority is
layered and capability-minimal: a non-zero `pid` must be a **live child
of the caller** (the same `ProcessWait::authorise_child` bookkeeping
`wait`/`signal` use — the drain right only ever moves down the spawn
chain, inherited and intersected, never widened), and the slot transition
itself is checked on the device — a grant is honoured only from an
unowned console, the recorded **granter** (re-targeting between its own
children), or the current owner (delegating onward to its own child), and
a release only from the granter or the owner. Anything else is refused
with `NotForeground`, so a bystander can neither take the drain right nor
open the console by clearing the slot; a bad `pid` shape, or a child whose
record its teardown has already removed, fails closed with `NotFound`. Every
party — owner, granter, caller — is named by its process *and* the instance
holding that pid, so a process that draws a dead party's number (task ids are
drawn at random and may be drawn again) is a stranger to the terminal. A
vanished owner never wedges its console: the `exit` path releases the
ownership immediately, and the read gate clears a recorded owner whose number
no longer names its instance. The shell (`elsh`) holds its terminal from
start-up, hands it to its foreground job as part of the job's `spawn`
(`SPAWN_FLAG_FOREGROUND`) and to a job `fg` resumes before resuming it, and
takes it back after every `wait`, so at its prompt a background job reads
nothing. The first-party Rust wrapper is
`tairix_rt::console_foreground`; the C stub is
`tairix_sys_console_foreground`.

`foreground_held` (no. 139) answers whether the caller owns the terminal
behind readable descriptor `fd` — `1` or `0` — resolving `fd` exactly as
`console_foreground` does (a pty slave of the caller, or the console behind an
inherited standard stream) and changing nothing. A program that draws on its
terminal only while it is in the foreground asks it once and watches a
`Foreground` wait-set member for every change after. Gated on
`CAP_CONSOLE_READ`, not audited. The Rust wrapper is
`tairix_rt::foreground_held`; the C stub is `tairix_sys_foreground_held`.

`rlimit_get` (no. 17) and `rlimit_set` (no. 18) are the settable
`ulimit`/`rlimit`-equivalent (`AGENTS.md` §24.3). Both name a closed
`tairix_abi::LimitKind` resource via a `u32 kind` and carry a
`tairix_abi::ResourceLimit` (`{ soft, hard }`, `RLIMIT_INFINITY` =
"no limit") through a 16-byte user buffer. Both are **ungated at the
dispatcher**: reading one's own limit and *lowering* a bound need no
capability (the §16.6 own-process baseline). `rlimit_set` performs the
finer check **handler-side** — a request that *raises* a hard bound above
the inherited ceiling is refused with `PermissionDenied` unless the caller
holds `CAP_RLIMIT_RAISE`, mirroring the §5.2 "never widen on delegation"
rule. `rlimit_get` is unaudited (a pure observer); `rlimit_set` **is**
audited — it changes enforced policy (`AGENTS.md` §5.4.4). The first-party
Rust wrappers are `tairix_rt::rlimit_get` / `rlimit_set`; the §24 policy,
the discovered-hardware defaults, and the kernel enforcement are detailed
in [`resource-limits.md`](./resource-limits.md).

`users_db_read` (no. 19) copies the system user database
(`/System/Security/Users`, `AGENTS.md` §5.1) the kernel loaded off the
mounted root volume at boot out to the caller's `(buf, len)` buffer and
returns the byte count — the exact `users-v1` text, which the caller
re-parses with the same fail-closed `tairix-users` parser the kernel used
(`plans/PI.md` P11). It is gated on **`CAP_USERS_READ`**: the text carries
every account's salted password record, so only the authentication
principal (login) holds the capability, and every call is **audited**
(low-volume, security-relevant). The handler serves the
`kernel/core::users::UsersDbSource` seam, installed by a boot path that
mounted the root volume and ran the audited `load_users_db` read
(`KernelSyscallHandlers::with_users_db` / the dispatch hook's mirror);
until one is installed it fails closed with `NotImplemented`, and a wired
holder with no database fails closed with `NotFound` — a system without
accounts refuses every login rather than inventing one (`AGENTS.md`
§5.4.5). The `LateUsersDb` holder (the in-kernel-unlock boot path,
`plans/PI.md` P11) adds one more state: while the root is still being
mounted the read returns **`WouldBlock`** — the live-but-not-ready
signal — so `login` *waits without prompting* and leaves the console to an
encrypted root's concurrent `ARXFS passphrase:` prompt; once the mount resolves the
read returns the installed database, or `NotImplemented` if the unlock
produced none (the deny-all prompt then runs). An undersized buffer is refused whole with `BufferTooSmall` (a
credential database is never truncated, `AGENTS.md` §2.9); a buffer sized
at the format's 64 KiB maximum (`tairix-users` `MAX_DB_LEN`) always
suffices. The first-party Rust wrapper is `tairix_rt::users_db_read`; the
C stub is `tairix_sys_users_db_read`.

`users_db_wait` (no. 35) is the **blocking** companion to `users_db_read`:
it parks the caller while the database is in that `WouldBlock` *pending*
state and returns `0` the instant the unlock reaches a terminal outcome —
a database is installed, or the unlock gives up — or `TimedOut` if
`timeout_ns` elapses first. It replaces `login` busy-re-reading
`users_db_read` in a yield loop while pending; `login` now parks on this
wait between reads (one advisory re-read per wake). Either way a
`users_db_read` that returns the expected `WouldBlock` (pending) is
audited as the benign `SYSCALL_HANDLER_WOULD_BLOCK` (Debug, id 5005), not
the ERROR-level `SYSCALL_HANDLER_REJECTED` (id 5004) a genuine refusal
gets — so a poll-while-pending never floods the boot log with errors
(`AGENTS.md` §2.1 / §19.4).
The handler parks on the `kernel/core` `USERS_DB_WAITQ` and is woken by
`LateUsersDb::install` / `resolve` (the terminal unlock transitions), the
same park/wake shape as `hw_tree_wait` (`AGENTS.md` §2.1 / §2.2). It is
gated on the same **`CAP_USERS_READ`** as the read but is **unaudited** —
it is a blocking wait, not a state change, and the capability denial is
audited by the dispatcher regardless. A build with no users-database
service wired is never pending, so the wait returns `0` immediately and the
following read fails closed (`AGENTS.md` §2.9). The first-party Rust wrapper
is `tairix_rt::users_db_wait`; the C stub is `tairix_sys_users_db_wait`.

`console_count` (no. 20) reports how many system text consoles the boot
path installed (`AGENTS.md` §20, `plans/PI.md` P11) — the index space
`spawn`'s `console` argument selects from. Each entry is an independent
console with its own session context: with the framebuffer boot console
active the aarch64 list is `[video, uart]`, otherwise `[uart]`. Gated on
`CAP_CONSOLE_WRITE` (console topology belongs to the principals that
drive consoles) and unaudited (a pure observer). PID 1 `init` uses it to
start one login session per discovered console. The first-party Rust
wrapper is `tairix_rt::console_count`; the C stub is
`tairix_sys_console_count`.

`stream_input_mode` (no. 21) sets the read line discipline of one of the
caller's inherited input streams (`AGENTS.md` §20, `plans/PI.md` P11).
`fd` is the input descriptor (normally fd 0) and `mode` is an
`InputMode` discriminant: `1` — **cooked**, the interactive default,
echoing what the user types; `2` — **secret**, a password read (echo
suppressed, the activity indicator shown instead); `3` — **raw**, a
full-screen program's read (echo suppressed, nothing drawn — the program
paints its own display, so even the indicator would corrupt it). The
reserved `0` and every unknown value fail closed with `OutOfRange`.
Login selects secret around the password read so the credential is never
rendered, then restores cooked (`AGENTS.md` §5.4 — never echo a
credential); `top` and `man` select raw for their keystroke commands.
The echo is the kernel's read line-discipline behaviour: `stream_read`
writes the consumed bytes back to the resolved console's write half (a bare
CR/LF is rendered as CR-LF so the cursor advances a line), so it needs no
separate `CAP_CONSOLE_WRITE` — `stream_input_mode` shares `stream_read`'s
`CAP_CONSOLE_READ` gate and, as low-volume terminal configuration, is
unaudited. The line discipline also handles **erase** (rub-out): a
Backspace or Delete — the single-byte controls (the one `lib/vt`
`control::is_line_erase` definition, §2.2) or the Delete key's `CSI 3 ~`
escape sequence (the shared `tairix_vt::line::EraseSeq` recogniser, held
across split reads) — is not echoed as stray control glyphs but rubs out
the previous character with a `BS SP BS` sequence, bounded by a
per-console column so an erase at the start of the input line never walks
back over the prompt. The reader's line buffer applies the matching erase
to the bytes it keeps (`tairix_vt::line::LineEditor`), so screen and
buffer stay in step.

The **secret** mode also arms the console's secret-entry feedback
(`tairix_vt::secret`, hosted as the kernel `SecretFeedback`): after the
first typed character of a password read the console
shows the `[input active...]` marker, its dots cycling `.` → `..` → `...`
on a one-second cadence. The animation is **bounded**: it runs for at
least three seconds after the most recent keystroke and then freezes (the
marker stays on screen but the dots stop moving), and a later keystroke
restarts it. On Enter the marker is replaced in place with `[input
complete]`; when the input is erased back to empty the marker is removed
entirely. The console's blocking reader drives the animation with a
one-shot wait deadline armed only while the dots are moving (tickless — a
prompt with nothing typed takes no timer wake-ups, and the animation's
wake-ups span only the bounded window from a keystroke to three seconds
after the last one), and only the *count* of typed characters is tracked:
no secret byte is stored or rendered. Selecting any other mode disarms
the feedback and removes an in-progress marker an aborted read left,
while a completed `[input complete]` marker is deliberate final feedback
and is left in place. The **raw** mode never arms the feedback: a
full-screen program's keystrokes draw neither an echo nor a marker.
The in-kernel root-unlock passphrase prompt arms the same feedback
directly, so every text/terminal password prompt shows one marker. The
line discipline is terminal control, so it belongs to the console's
controlling (foreground) owner exactly as the input drain does
(`plans/DISPLAY.md` D5): while a foreground owner is recorded on the
console (`console_foreground`, no. 72), any other task's
`stream_input_mode` — like its `stream_read` — is refused with the typed
`NotForeground`, so a background task cannot flip the foreground
program's echo or raw mode under it. An
`fd` that is not a readable inherited stream fails closed with `NotFound`;
a console-less build fails closed with `NotImplemented`. The first-party
Rust wrapper is `tairix_rt::set_input_mode`; the C stub is
`tairix_sys_stream_input_mode`.

`terminal_purge` (no. 108) discards everything a finished session left on
the terminal behind readable descriptor `fd`, so none of it reaches
whoever uses that terminal next. It is the session boundary of a shared
terminal: the text login runs one user's session on the console and then
prompts the next, and neither the output the session left on the screen
nor the keystrokes it typed ahead but never read are the next user's to
see.

What is discarded depends on what the backing actually owns, and each
backing does the strongest thing it can:

- A retained framebuffer console (`lib/fbcon`) blanks **both** cell grids
  — including the alternate screen, which no erase sequence written to the
  console could reach — rewrites every pixel of the surface (the margins
  outside the cell grid and the stride slack included), and drops a partly
  received escape sequence so the next session's first bytes cannot
  complete a prefix the last one held. A console hidden behind a graphical
  seat lease purges its retained screen and paints nothing, so the purge
  is what the next `display_release` reveals.
- A byte-stream console (a UART) has no display of its own: its screen and
  scrollback live in a remote emulator the kernel cannot reach, so it asks
  for them — leave the alternate screen, erase the display, erase the
  saved scrollback, home the cursor, plain pen (`tairix_vt::control`'s one
  definition of that sequence).
- A pseudo-terminal drops both of its rings, zeroing the bytes rather than
  merely forgetting them, and wakes any writer parked on a full ring.

Every backing also discards input queued but not yet read (the type-ahead
ring is re-initialised, so no copy of a mistyped credential is left in
kernel memory) and returns the read line discipline to `Cooked`, which
also clears the secret-entry marker. A console's input a read took but could
not deliver ends with the session too: it is wiped at once where no reader
holds it, and otherwise before the next reader is given it, so it is never
delivered after the purge.

It needs **both** halves' authority: the dispatcher checks
`CAP_CONSOLE_WRITE` (retained output is destroyed) and the handler checks
`CAP_CONSOLE_READ` (queued input is discarded) before it touches any
state. Like every other terminal control it admits only the terminal's
controlling owner, so a background task cannot blank the foreground
session's screen or eat the input it is waiting for; the controlling
ownership itself is deliberately left alone, since releasing it here would
let a task that never held the terminal take its control. An `fd` that is
not a readable inherited stream fails closed with `NotFound`, a
console-less build with `NotImplemented`. Audited, unlike the other
terminal controls: it destroys one principal's data at a session boundary,
and at once per session end the record cannot drown the log. The
first-party Rust wrapper is `tairix_rt::purge_terminal`; the C stub is
`tairix_sys_terminal_purge`.

`console_input` (no. 22) injects decoded keystroke bytes into an
installed console's kernel-side input queue — the producer counterpart of
`stream_read`, the path that gives the video console keyboard input
(`AGENTS.md` §20, `plans/PI.md` P11). `console` names an installed-console
index directly (not an inherited descriptor: the producer is a driver, not
a stream owner), and `(buf, len)` is the decoded byte run. A
keyboard-input driver that has decoded a directly attached keyboard
(USB-HID / PS-2) pushes the bytes here; the kernel copies them in and
enqueues them on that console's `ConsoleInputQueue`, which a `stream_read`
from the console's login then drains — so the video console reads its own
keyboard, never the serial line (with a display active the UART carries
only the debug log and is not installed as a console). It is gated on
**`CAP_INPUT_INJECT`**: feeding the system console's input is privileged,
never ambient (`AGENTS.md` §4), so only the keyboard-input driver the
device manager loaded holds it; like the other per-byte stream operations
it is unaudited (the device manager's one-time driver load is the audited
decision). A short push (the bounded type-ahead queue is near full)
reports fewer bytes and the driver retries (`AGENTS.md` §2.1, never
blocks); a `console` index with no installed console, or one whose backing
accepts no injected input (a UART reading its own hardware FIFO), fails
closed with `NotImplemented` (`AGENTS.md` §2.9). The queue zeroes each
byte as the consumer drains it — a typed password transits it, so the
buffer retains no cleartext (`AGENTS.md` §4 / §23.1). The first-party Rust
wrapper is `tairix_rt::console_input`; the C stub is
`tairix_sys_console_input`.

## Threads and the futex (109–112)

`thread_create` / `thread_exit` / `futex_wait` / `futex_wake` are the thread
surface. All four are **unprivileged**: a thread runs in the caller's own
hardware-isolated address space under the caller's own capability record, so it
grants no authority — the reasoning that makes `mem_map` unprivileged — and the
capacity is bounded by the `threads` and `stack-bytes` resource limits rather
than by a capability. The lifecycle pair is audited (a new schedulable principal,
exactly as `spawn` is); the futex pair is not, being a hot, self-scoped blocking
primitive that decides no security question.

The kernel owns a thread's stack and its guard page, the futex key is
`(process, user VA)` and therefore unforgeable, and a process's teardown lands
only once the group's last thread is down. The full design — the thread-group
model, the per-arch thread pointer, the futex structure, and the userland
`Mutex`/`Condvar`/`join` built over it — is the [threads
page](./threads.md).

## Standard streams (fd 0/1/2/3)

A program performs **all** of its text I/O over the four inherited
standard descriptors, never over a kernel-discovered device (`AGENTS.md`
§20): fd 0 `stdin`, fd 1 `stdout`, fd 2 `stderr`, fd 3 `stdinfo`. The
`stream_write` / `stream_read` syscalls take that descriptor as their
`fd` argument; the program names only the fd number, so the same binary
works whatever the spawner backed the stream with.

The per-process **descriptor table** is part of the process model
(`tairix_abi::DescriptorTable`, `lib/abi/src/process.rs`): a fixed table
of four entries, one per standard descriptor, each recording its
`StreamMode` (`Closed` / `Read` / `Write`) **and the installed-console
index backing it**. The spawner establishes it when it admits a process
(`AddressSpaceRegistry::set_streams`, keyed by the same `TaskId` as the
address space): `spawn`'s `console` argument selects either the caller's
own table (`CONSOLE_INHERIT` — login's shell stays on login's console) or
the standard shape (`DescriptorTable::standard_on`: fd 0 readable, fd
1/2 writable, fd 3 unattached) on an explicitly named, validated console
index — PID 1 launching one login per console (`plans/PI.md` P11). The
dispatcher's handler resolves `fd` against this table **before** any
state is touched: an `fd` that is not the right direction (or a process
whose table was never established) fails closed with `NotFound`, so the
inherited descriptor — not an ambient device — is the authority
(`AGENTS.md` §4 / §5.4). `stdinfo` (fd 3) is the one advisory exception:
it carries structured records for tools that opt in, never terminal
text, so a console session leaves it **unattached** and a `stream_write`
to an unattached fd 3 is accepted and discarded — best-effort and
non-blocking (`AGENTS.md` §20.1) — rather than denied or smeared over
the terminal, where it would corrupt the primary output and every
pipeline built on it.

Every descriptor's kernel *stream backing* is one entry of the discovered
console list the boot path installed (`BootInfo::with_consoles` — index 0
the primary console, each further entry an independent console such as
the UART beside an active video console) — unless a spawn attach block
wired the descriptor onto an open entry (a file, resource, or pipe end,
`plans/SPAWN.md` SP10), in which case the entry's own open flags are the
whole gate. A console-backed stream additionally requires
`CAP_CONSOLE_WRITE` / `CAP_CONSOLE_READ` — the coarse "may use a
console-backed stream" gate, checked in the handler's console arm exactly
where the console is reached (a pipe- or file-wired stream needs no
console authority), on
top of the fd-level descriptor gate. A descriptor naming an index with no
installed console fails closed with `NotImplemented`. The first-party
Rust surface is the `tairix_rt::io` trait layer (`Stdin`, `Stdout`, `Stderr`,
`StdInfo`, a borrowed `Stream` over any descriptor, and the owning `File`); a
program never names `console_*` or a device (`AGENTS.md` §20, §2.2).

### The terminal read bound: a read takes at most one line

A `stream_read` on a **terminal**-backed input descriptor — the console's
type-ahead queue, or a pty slave end — returns **at most one line**: bytes up
to and including the first delimiter (`CR` or `LF`), leaving everything typed
behind it queued. The bound is one shared definition, `tairix_tty::read_bounded`
(`lib/tty`), applied by both terminals inside their queue lock, so a burst
arriving mid-drain cannot widen the read (`AGENTS.md` §2.2, §23.2).

This is what makes **type-ahead survive a change of reader**. A terminal's
queued input belongs to the terminal, not to whichever process happens to read
first, and the reader changes constantly: `login` authenticates and launches
the session shell on the *same* console (`CONSOLE_INHERIT`), a shell runs a
foreground child, an app exits back to its prompt. Every terminal reader buffers
what one read hands it — a curses screen decodes a whole chunk into events, a
shell's line editor into its own queue — so bytes taken past the current line
become that process's private property and vanish with it. Unbounded, `login`
reading the password line also drained the command the user had already typed
for the shell, and those keystrokes were silently gone: accepted, echoed, and
never executed. Bounding the *queue* makes the loss unrepresentable for every
reader, including programs whose code we do not control, instead of trusting
each one to ask only for what it will consume (`AGENTS.md` §5.4 fails closed by
construction).

The bound only ever *shortens* a read a caller already loops on: input arrives
one keystroke at a time, so every terminal reader handles a short read, and a
bounded read still returns at least one byte whenever any byte is queued — it
never parks a reader that has input waiting, and never returns the `Ok(0)`
that means "nothing yet". No key's escape sequence carries a delimiter, so a
bound never splits an arrow or Delete sequence. Program **output** travelling
the other way (a pty master reading its shell's output) is a byte stream, not
terminal input: it has no line boundary worth stopping at and is drained in
full.

## Argument validation

Every register slot of `RawArgs` is validated against the `AbiType`
declared in the source table:

| `AbiType`      | Acceptance rule                                                          | Reject `Errno`         |
| -------------- | ------------------------------------------------------------------------ | ---------------------- |
| `Unit`         | Slot must be exactly zero.                                               | `LengthOutOfRange`     |
| `I32`          | Upper 32 bits equal the sign extension of the low 32.                    | `OutOfRange`           |
| `I64`          | Any value — the whole register is the value, so there is no reserved half to police. | — |
| `U32`          | Upper 32 bits are zero.                                                  | `OutOfRange`           |
| `U64`          | Any value.                                                               | —                      |
| `Cap`          | `>> 16 == 0` and within `CAPABILITY_ID_MAX` (`= 255`).                   | `OutOfRange`           |
| `UserPtr`      | Non-null. Page-table walks are the owning subsystem's job.               | `BadAlignment`         |
| `UserPtrOrNull` (`user_ptr?`) | Any value: null is an omitted operand, judged by the handler with everything else. | — |
| `Len`          | Fits in `usize` on the target.                                           | `LengthOutOfRange`     |
| `IpcEndpoint`  | Any value (opaque handle).                                               | —                      |
| `Handle`       | Any value (opaque handle).                                               | —                      |
| `Errno`        | Never an input; never appears in `args`.                                 | `OutOfRange`           |

In addition the dispatcher refuses non-zero data in slots **past**
`arg_count` with `LengthOutOfRange`. This prevents a buggy
trampoline from smuggling extra register state past a syscall's
declared arity.

The `I32` rule has one definition, in `lib/abi`:
`i32_register_is_canonical` is the acceptance above, and
`i32_from_register` recovers the value the accepted register carries.
Every arm that reads an `I32` slot — `exit` chief among them — recovers
through it, as do the QEMU test kernels that stand in for the dispatcher, so
the reserved upper bits cannot mean one thing to production and another to a
fixture.

**A pid is `I64`, not `I32`.** Task ids are drawn at random across the ABI's
pid range (`tairix_abi::PID_MAX`, the low 40 bits) rather than counted up
from one, so the four pid-bearing slots — `wait`, `signal`,
`console_foreground`, `sched_set_priority` — carry the whole register and
recover through `i64_from_register`. The range is bounded rather than the
full signed space because a pid is also packed under a namespace tag to
derive an IPC endpoint id (the session wake mailbox, the Switchboard command
mailbox, a window client's event mailbox, a device channel's notify port);
bounding it is what keeps those derivations lossless and their namespaces
disjoint. `WAIT_PID_ANY` is `-1`, which is why a pid is signed and why the
draw never yields a value a signed slot could not state.

## Error map

| `Errno`                 | When the dispatcher returns it                                                       |
| ----------------------- | ------------------------------------------------------------------------------------ |
| `OutOfRange`            | Syscall number above `SyscallNumber::MAX`, or an argument fails its type check.      |
| `NotFound`              | Number in range but no entry assigned at that index.                                 |
| `PermissionDenied`      | Caller lacks the syscall's `required_capability`.                                    |
| `LengthOutOfRange`      | Trailing slot non-zero, or `Len` exceeds host `usize`.                               |
| `BadAlignment`          | `UserPtr` argument is null.                                                          |
| `OutOfMemory`           | the machine cannot back what was asked for, even with all its caches could give back ([memory](./memory.md) §7c), or the kernel has no memory of its own to hold the request in; decided when the memory is asked for, never a panic. |
| `AbiVersionUnsupported` | `verify_table_hash` ran at kernel-init time and the recomputed digest disagreed.     |
| *(propagated)*          | Anything else a handler returns is delivered to user space verbatim.                 |

A handler that would block answers `NotImplemented` when its caller is no task
the scheduler can park, withdrawing any call it posted, rather than polling
its condition. A wait the kernel heap has no room to register is refused
`OutOfMemory`, with nothing left registered and any call or lock request it
queued withdrawn — never an abort.

## Audit events

`kernel/syscall` reserves the `5_000..6_000` `EventId` range. Successful
dispatches of *security-relevant* syscalls (`SyscallSpec::audit == true`)
emit `SYSCALL_INVOKED`; the pre-dispatch refusals (`PERMISSION_DENIED`,
`UNKNOWN`, `BAD_ARGUMENTS`) always emit, regardless of the audit flag.

| ID    | Level | Name                          | When |
| ----: | ----- | ----------------------------- | ---- |
| 5000  | Debug | `SYSCALL_INVOKED`             | A security-relevant syscall passed every check and was dispatched. Recorded at `Debug`, below the default `Info` filter: a routine workload invokes audited syscalls continuously, and at `Info` this steady allow stream drowns every other console line; available for forensics when the level is lowered. Refusals (5001–5004) stay at `Error` and always surface. |
| 5001  | Error | `SYSCALL_PERMISSION_DENIED`   | Caller lacked the required capability. |
| 5002  | Error | `SYSCALL_UNKNOWN`             | Number was outside the `abi-v1` table. |
| 5003  | Error | `SYSCALL_BAD_ARGUMENTS`       | Argument validation failed. |
| 5004  | Error | `SYSCALL_HANDLER_REJECTED`    | Owning subsystem rejected the call. |
| 5005  | Debug | `SYSCALL_HANDLER_WOULD_BLOCK` | An audited handler returned `WouldBlock` — the `abi-v1` "nothing yet, retry" signal (not a rejection: every check passed, no security decision was taken). Recorded at `Debug`, below the default `Info` filter, so a caller that legitimately polls while pending cannot flood the log; available for flood/DoS forensics when the level is lowered (`AGENTS.md` §2.1 / §19.4). |
| 5006  | Debug | `SYSCALL_HANDLER_NOT_FOUND`   | An audited handler returned `NotFound` — the "no such object" answer (not a rejection: every check passed, and a genuine authorisation refusal is `PermissionDenied`, which the secured VFS never masks as `NotFound`). Recorded at `Debug`, below the default `Info` filter, so a routine existence probe — e.g. `login` opening the optional `system.conf` store and the desktop bundle each round — cannot flood the boot log; available for probing/enumeration forensics when the level is lowered (`AGENTS.md` §2.1 / §19.4). |
| 5007  | Debug | `SYSCALL_HANDLER_UNAVAILABLE` | An audited handler returned `NotImplemented` — the subsystem is absent from this build or not up yet. No security decision was taken: every dispatcher check passed and the handler simply had nothing behind it. Recorded at `Debug`, below the default `Info` filter, so a layered lookup that tries an optional source before its fallback — the device manager reading a settings override off the not-yet-mounted root, then taking the shipped default — cannot flood the boot log. A genuine authorisation refusal is `PermissionDenied` and stays at `Error`. |
| 5008  | Debug | `SYSCALL_HANDLER_PEER_CLOSED` | An audited handler returned `BrokenPipe` — the other end of the caller's channel is gone, as when a supervisor writes to a pipe whose only reader, a worker, has just died. No security decision was taken, and the supervisor meets it routinely, so it is recorded at `Debug` rather than reported as a rejection. |
| 5009  | Debug | `SYSCALL_HANDLER_ALREADY_EXISTS` | An audited handler returned `AlreadyExists` — the name asked for is taken. No security decision was taken: an exclusive create meets it, and so does the volume manager, which tries its next candidate catalog name for a volume on that answer, so it is recorded at `Debug` rather than as a rejection. |
| 5010  | Debug | `SYSCALL_HANDLER_INTERRUPTED` | An audited handler returned `Interrupted` — its caller was being ended and the call cut short: a process that quits with a thread still waiting for an answer, or one asking its ending session for another process, which event 4031 (`ProcessSpawnDenied`) records as well. No security decision was taken, so it is recorded at `Debug` rather than as a rejection. A driver in user space cannot answer a call so: `fsserve-v1` refuses the code. |

Adding an event takes the next free identifier and a new row in this
table.

## Handler wiring (Stage 2.7 follow-up (f3))

The dispatcher trait `SyscallHandlers` is implemented in `kernel/core`
by `KernelSyscallHandlers<'a, A>` (see
`tairix_kernel_core::syscalls`). The struct borrows kernel state and
forwards every call to the owning subsystem; nothing in this layer
re-validates arguments — the dispatcher does that first.

| Handler         | Forwards to                                                                                                   | Error map                                                                 |
| --------------- | ------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `yield_now`     | nothing — the handler is inert. The dispatch hook recognises the `yield` number and returns `DispatchOutcome::Reschedule { action: Yield, .. }`; the caller is suspended back to the scheduler, which re-enqueues it from the `TaskAction::Yield` its kthread reports. Re-enqueuing here as well would double-handle it, re-entrantly, from inside the in-flight `step` | Always `Ok(0)`.                                                           |
| `exit`          | `CapTable::remove(caller.task_id)` then `Scheduler::exit(caller.task_id)`                                     | `NoSuchTask → NotFound`, otherwise `OutOfRange`.                          |
| `ipc_send`      | `PortRegistry::lookup(endpoint)` in `KernelState.ipc`; payload copied in through `copy_from_user`, then `Port::send(caller.caps, payload)` | Unbound endpoint → `NotFound` (no extra audit). `len > port.max_payload`, or a message the sender's whole `ipc-queue-bytes` limit could not hold → `MessageTooLarge`. Faulting buffer / no registered address space → `BadAddress`. Otherwise `Port::send`'s errno (`PermissionDenied`, `MessageTooLarge`, …). |
| `port_admit`    | `PortRegistry::lookup(port)`; the caller must be the port's owner; then `callreg::lookup(server)` and its `owner_instance` handed to `Port::admit`, which discards every queued message another instance sent and which `Port::send` checks under the mailbox lock; senders parked for the room that frees are woken | Unbound port or endpoint → `NotFound`. Another process's port → `PermissionDenied`. |
| `port_unbind`   | `PortRegistry::lookup(endpoint)` under the registry write lock; the caller must be the port's owner; then `PortRegistry::unregister`, which withdraws its names and destroys it, dropping its queue charge; the senders it recorded as parked for room are woken to find it gone | Unbound port → `NotFound`. Another process's port → `PermissionDenied`. |
| `call_destroy`  | `callreg::destroy`: under the address-space registry's write lock and then the call registry's, the caller must be the endpoint's owner; the grants naming it are revoked and it is unbound; then it is destroyed (audited `CALL_ENDPOINT_DESTROYED`, the revocation `CALL_ENDPOINT_GRANTS_REVOKED`), the callers its calls held and those waiting for their budget woken, its server woken to find it gone, and the vanish observer told | Unbound endpoint → `NotFound`. Another process's endpoint → `PermissionDenied`. |
| `waitset_close` | `waitset::close(caller.process(), set)`: removes the owned set, closes it under its own lock — refusing a call that found it just before — releases its file members once that lock drops, and drops the set's charges | Not a set of the caller → `NotFound`. |
| `fd_dup`        | `AddressSpaceRegistry::duplicate_fd(caller.process(), fd)`: under the registry's write lock the caller's entry for `fd` is cloned — sharing its description and counting a pipe or pty end once more — and recorded at the lowest free number past the standard streams | Not a descriptor of the caller → `NotFound`. Past `open-files` → `LimitExceeded`. No number left → `OutOfRange`. No room → `OutOfMemory`. |
| `ipc_recv`      | `PortRegistry::lookup(endpoint)`; the caller is gated against the port's `required_recv_caps` **before** any message is observed (the same handler-side receive gate `call_recv` applies); then `Port::recv_with` peek/commit copies the head message out through `copy_to_user`, committing the dequeue only on success | Unbound endpoint → `NotFound` (no extra audit). Caller lacking a required receive capability → `PermissionDenied` (nothing about the mailbox is revealed, message retained). Bound + empty → `WouldBlock`. Buffer smaller than the message → `BufferTooSmall` (message retained). Faulting buffer / no registered address space → `BadAddress` (message retained). Otherwise `Ok(payload_len)`. |
| `cap_query`     | `caller.caps.has(cap)` mapped to `0` / `1`                                                                    | —                                                                         |
| `cap_delegate`  | `CapabilitySet` copied in through `copy_from_user`, then `CapTable::narrow(caller, target, set, audit)`: the caller itself or a live child of it, any other process only with `CAP_USER_ADMIN` | Faulting `set_ptr` / no registered address space → `BadAddress`. A target the caller has no authority over, known or not → `PermissionDenied`. Unknown `target` named by an administrator → `NotFound`. A widening request → `DelegationWiden`. |
| `cap_revoke`    | `CapTable::caps_for_mut(target).revoke(cap, audit)`                                                           | Unknown `target` → `NotFound`.                                            |
| `clock_get`     | `KernelArch::monotonic_ns(arch.current_cpu())`, coarsened unless the caller holds `CAP_TIME_HIRES`            | —                                                                         |
| `irq_bind`      | `IrqTable::bind_wired(line, trigger, caller, instance, node)` for a line the caller's grant from `node` names, else `IrqTable::bind(line, caller)`, once a live `Irq` grant of the caller names `line`, the controller has activated it and set its trigger; only a node a kernel service named may join that service's line | No grant naming `line` → `PermissionDenied`; activation `OutOfRange` / `Exhausted` → `OutOfRange`, `Unroutable` → `NotSupported`; a trigger the controller cannot set → `NotSupported`; `LineOutOfRange` / `LineAlreadyBound` (a kernel service's line the node may not share included) → `OutOfRange`; `ArchUnsupported` → `NotImplemented`. |
| `irq_wait`      | `IrqTable::try_wait_step` polled against `KernelArch::monotonic_ns`, **parking** the caller off the run queue between iterations (`reschedule_current`, never a yield that leaves it runnable) | `Ready` → `Ok(0)`; `TimedOut` → `TimedOut`; a quarantined line → `DeviceFault`, audited `IRQ_LINE_QUARANTINED`; a device the kernel silenced on a kernel service's line → `Silenced`, audited `IRQ_SHARER_SILENCED`, the binding standing; `NotFound` → `NotFound`; a caller that cannot be parked → `NotImplemented`. |
| `irq_rearm`     | `IrqTable::serviced(handle, caller, controller)`: lets the line go and unmasks it once every sharer has. On a line signalling by level it answers every fire so far, taken or not, since a device still asserting raises the line again as soon as it is unmasked; on any other a fire not yet taken stays for the next wait and holds the line. It never waits | `Ok(0)`; a handle unknown or another process's → `NotFound`. |
| `random_get`    | draws CSPRNG output from `KernelState.rng` (the `tairix_rng::OutputReserve`, see [the RNG page](../lib/rng.md)) into a fixed kernel staging buffer, each chunk copied out through `copy_to_user` | `len > RANDOM_REQUEST_MAX_BYTES` → `LengthOutOfRange`. `len == 0` → `Ok(0)`. Unseeded reserve / entropy shortage → `EntropyNotReady`. Faulting buffer / no registered address space → `BadAddress`. Otherwise `Ok(len)`. |
| `stream_write` | routes **any** descriptor the caller holds — a file, resource, pipe end, or pty end, at a standard number (a spawn attach block wired it, `plans/SPAWN.md` SP10) or an ordinary one an open/create call minted — to its open entry first, through the *same* `descriptor_write` path `fs_write` uses (the two traps differ only in `StreamPos`: an explicit offset vs the shared cursor), so their direction gate, capability checks, and copy boundary cannot drift. The entry's own `OpenFlags` gate the direction, a path-backed stream writes at the shared open-file-description cursor (honouring `APPEND`), a pipe end parks while full with a live reader and fails closed with `BrokenPipe` once none remains, and **no console capability applies**. Otherwise — only a standard number with no open entry can reach here — it resolves `fd` against the caller's per-process descriptor table (`AddressSpaceRegistry::streams`, established at spawn, `AGENTS.md` §20) — direction first, then the in-handler `CAP_CONSOLE_WRITE` check, then the descriptor's console index against the installed console list (`with_consoles`) — then copies the caller's bytes in through `copy_from_user` (bounded by `CONSOLE_WRITE_MAX`) and hands them to that console's output line discipline (`ConsoleDevice::write_output`), which cooks a bare line feed to CR-LF (the ONLCR output translation, the counterpart to the input echo half) so a program that writes `\n` has the cursor return to column zero as it drops a line, then writes to the `ConsoleWrite` device | An **unattached** `stdinfo` (fd 3 `Closed`) → `Ok(len)` with the bytes discarded (advisory best-effort, `AGENTS.md` §20.1 — never a device fallback). Any other `fd` not a writable inherited stream → `NotFound`. Console-backed without `CAP_CONSOLE_WRITE` → `PermissionDenied`. No console installed at the descriptor's index → `NotImplemented`. `len == 0` → `Ok(0)`. A heap with no room to stage the bytes → `OutOfMemory`, nothing written — except on a pipe or pty end, which stages on the stack instead and accepts fewer bytes, so a stream never refuses for want of memory. Faulting buffer / no registered address space → `BadAddress`. Otherwise `Ok(input_bytes_consumed)` — the input count, not the larger device count a cooked newline expands to. |
| `stream_read` | routes **any** descriptor the caller holds to its open entry first, through the same `descriptor_read` path `fs_read` uses (as `stream_write`: the entry's flags gate the direction; a pipe end parks on `STREAM_WAITQ` under its own ring's wake key while empty with a live writer, honours the `timeout_ns` bound, and reports end-of-stream once no writer remains; **no console capability applies**), otherwise resolves `fd` against the caller's per-process descriptor table — direction first, then the in-handler `CAP_CONSOLE_READ` check, then the descriptor's console index against the installed console list — then reads from that console's `ConsoleRead` device, wrapped by the init pipeline in kernel-core's `BlockingConsoleRead`, which parks the caller on the scheduler (`reschedule_current`, the `wait`-syscall poll-and-park loop) until the device yields input (`AGENTS.md` §20 — the backing owns blocking; each console's input is its own — the UART never feeds the video console's session, `plans/PI.md` P11) — into the console's own held-input buffer (bounded by `CONSOLE_READ_MAX`), then copies the bytes read out through `copy_to_user`, letting go of them only once delivered: input taken from the device that a copy fails to deliver stays with the console, first for the next read, echoed once. A pipe or pty end copies straight from its ring to the caller and takes only what landed, so a copy the buffer refuses, or a page the machine cannot back, takes nothing. A non-zero `timeout_ns` (arg 3) bounds the park: the reader registers a one-shot deadline on the console wait queue (tickless — an unbounded read still arms no timer at all) and an elapsed bound surfaces as `TimedOut`, so a full-screen program refreshes a clock or status figure without a busy poll. A reader that finds the console's input held by another waits for its turn on the console wait queue — woken by input, by a reader letting go with input left, and by the console changing hands; killable, and asking the foreground gate again after every wake and once it has the input — rather than queueing behind a hold that may last until the next keystroke, and a bound covers that wait too | `fd` not a readable inherited stream → `NotFound`. Console-backed without `CAP_CONSOLE_READ` → `PermissionDenied`. No console installed at the descriptor's index → `NotImplemented`. `len == 0` → `Ok(0)`. A read stages nothing on the heap, so none is refused for want of memory to stage. No input pending → blocks until input arrives (an unparkable caller → `NotImplemented`); a non-zero `timeout_ns` elapsing with no input, or with another reader still holding the console's input → `TimedOut`. Faulting buffer / no registered address space → `BadAddress`. Otherwise `Ok(bytes_read ≥ 1)`. |
| `spawn`         | stages and parses the optional `SpawnAttach` block fail-closed (`stage_spawn_attach`; a zero pointer = full inherit, `plans/SPAWN.md` SP10), lowers the child's inherited limits by the block's `limits` at admission (each intersected with the inherited one, never raised; `docs/src/architecture/resource-limits.md`), resolves its session selector against the caller's own session before any child state exists (`docs/src/architecture/sessions.md`), then its console selector (`CONSOLE_INHERIT` → the caller's own descriptor table; else a validated installed-console index → `DescriptorTable::standard_on`), applies the per-descriptor wires onto that base (`apply_attach_wires`) — `Closed` and a slot-only `InheritSlot` reshape the console table; an inheriting wire over the caller's *own* base also clones the open entry wired behind that standard slot (a pty or pipe end), because the console table records console-backed slots only and a wired slot's is closed, so a command a pty-hosted shell spawns writes to the same terminal instead of a denied stream; every `Handle` wire resolves owner-checked against the caller's own open table into a cloned entry (direction-checked for its slot, and a **directory** handle refused — a standard slot is a byte stream, and `is_read()` alone would admit a directory, which is legitimately opened readable; the same reason `fd_grant` declines one); every resolved entry bound to a node is conferred rather than copied (`OpenFile::conferred_to_child` gives the child's entry the same node acting under the spawning parent's uid and effective set captured at the spawn, sharing the one open file description, because an own descriptor acts as whoever holds it and a child handed a document is meant to need no filesystem capability — an entry already acting under a frozen authority passes through with it, so a spawn never launders authority); and each resolved entry is installed at the child's fd 0–3 with its console slot closed, so exactly one authority backs each descriptor and a pipe/pty-end clone registers one more live end — copies the absolute program path in through `copy_from_user` (bounded by `SPAWN_PATH_MAX`), resolves it in the `ProgramRegistry` (the x86_64/riscv64 §18.6 boot floor) or — for an absolute `…/<Name>.app/Run` store-bundle path with an installed `AppStore` — loads and verifies the on-disk bundle through the shared `tairix_appload` gate (signature against the embedded app trust anchor, content hash, ABI/syscall hash), the bundle read running through the secured VFS under the caller's kernel-attested identity and a spawn racing the boot mount parking on the store's readiness latch (`plans/APPS.md` deliverable 8), then resolves the child's kernel-attested **credential** from the block's `target_uid` (`SPAWN_UID_INHERIT` → snapshot the caller's own credential; else, gated by `CAP_SPAWN_AS_USER`, resolve the target user's uid/gid/groups from the authoritative identity table — spawn-as-user), resolves a working directory the block names as that credential from where its path starts for the caller, pinned for the child (so a spawner may start a child where only the child may go), and hands the validated `rxe` to the installed `ProcessSpawn` producer (`with_spawn`; default `NULL_PROCESS_SPAWN`) which builds a fresh isolated address space and admits a **Ready** user kthread (established with the resolved descriptor table, wired entries, and credential) through `SpawnCtx::admit_process`, placed in its session at admission's last step, returning the child PID — the caller keeps running (`plans/SPAWN.md` SP3) | Malformed / wrong-length attach block → `LengthOutOfRange` / `BadMagic` / `OutOfRange`. A join that cannot be honoured — naming no live instance within the caller's session, or one whose session is ending — → `NotFound`, whatever the cause; any other placement whose session is ending → `Interrupted`; the nesting bound → `LimitExceeded`. Console index with no installed console → `NotFound`. A `Handle` wire naming no descriptor of the caller → `NotFound`; one whose direction cannot serve its slot → `PermissionDenied`; a directory handle → `OutOfRange`. Frame allocator not threaded (`with_frames`) → `NotImplemented`. Empty / over-long path → `NotFound`. Faulting path / no registered address space → `BadAddress`. Unknown path → `NotFound`. A working directory the child may not search, or that names no directory → the resolution's refusal (`NotFound`, `PermissionDenied`, `NotADirectory`, `LinkLoop`), the child never existing; one on a sandbox block → `OutOfRange`. A `target_uid` switch without `CAP_SPAWN_AS_USER` → `PermissionDenied`; an unresolvable target (no identity table, or unknown uid) → `NotImplemented` / `PermissionDenied`. A `SPAWN_FLAG_FOREGROUND` hand-over without `CAP_CONSOLE_READ` → `PermissionDenied`; with no terminal behind the caller's standard input, or one another party holds — checked before the child exists and again as it is admitted — → `NotForeground`, the child never having run. A `SPAWN_FLAG_SEAT` gift without `CAP_SEAT_ADMIN` → `PermissionDenied`; of a seat there is not → `NotFound`. A heap with no room to stage the path or startup strings, or for a copy the child keeps of them, its groups or its wires → `OutOfMemory`, before any child state exists. A heap with no room for the child's capability record or its table entries → `OutOfMemory`, the child never having run. No kernel memory for the child's records at admission → `OutOfMemory`, the child never having run. No producer wired → `NotImplemented`. Otherwise `Ok(pid)`. |
| `mem_map`       | rejects a zero `len`, decodes `flags` through `MapFlags::from_bits`, then hands `(len, flags, addr_hint)` to the installed `MemMap` producer (`with_mem_map`; default `NULL_MEM_MAP`) which maps a fresh zeroed `RW` region into the caller's **own** live address space and returns its base (`plans/SPAWN.md` SP5) | `len == 0` → `LengthOutOfRange`. Reserved flag bit → `OutOfRange`. No producer wired → `NotImplemented`. Frame exhaustion, or a reservation record the heap cannot hold (the reservation given back) → `OutOfMemory`. Otherwise `Ok(base)`. |
| `mem_unmap`     | rejects a zero `len`, takes **every page** of the range out of what the caller holds anonymously before any is released (`AddressSpaceRegistry::begin_anon_release`: containment, not a match against one `mem_map` — a growable arena releases whatever came free at its top — and while the release runs no fault backs one of those pages and no second release takes one), then hands `(base, len)` to the same `MemMap` producer, which zeroes the frames it reclaims (`AGENTS.md` §4); on success their bytes are credited back and they are dropped from the registry snapshot, and on failure the caller holds them again | `len == 0` → `LengthOutOfRange`. Any page not held by the caller → `NotFound`, touching nothing. No room to record the cut through a held range → `OutOfMemory`, touching nothing. No producer wired → `NotImplemented`. Otherwise `Ok(0)`. |
| `mem_pin`       | checks the caller's pinned footprint (mapped address space + committed stack, the one shared accounting) against its effective `pinned-memory-bytes` soft bound under one registry write guard, then stores the pin mark against the kernel-trusted caller id — idempotent: an already-pinned caller is in the requested state | Footprint past the soft bound → `OutOfRange`. No room to record the mark → `OutOfMemory`. Otherwise `Ok(0)`. |
| `mem_unpin`     | clears the caller's pin mark — idempotent: an already-unpinned caller is in the requested state | Always `Ok(0)`. |
| `signal_intake` | acts only on the caller's own intake in `kernel/core::procsignal` (keyed by the kernel-trusted caller id): `Enable` inserts the opt-in (idempotent, pending slot preserved), `Disable` removes it unless an observation is pending undrained, `Take` drains the one pending observed signal and returns its wire discriminant | Unknown `op` → `OutOfRange` (before dispatch). `Disable` with a pending observation → `WouldBlock`. `Take` with nothing pending → `WouldBlock`; without the opt-in → `NotFound`. Otherwise `Ok(value)`. |
| `wait`          | decodes `flags` through `WaitFlags::from_bits`, then hands `(caller.task_id, pid)` to the installed `ProcessWait` producer (`with_process_wait`; default `NULL_PROCESS_WAIT`) which validates the parent/child relationship and reports a reapable child; blocking (`flags` clear) parks until one is reapable, `NONBLOCK` polls the same report (`ProcessTable::peek_report`) and returns `WouldBlock` for a still-running child without parking; the report's status is copied out to `status` through `copy_to_user` *before* the child is taken (`ProcessTable::take_report`), so a copy-out the buffer or the machine's memory refuses leaves the child to report again rather than losing its exit, and the child's PID is returned (`plans/SPAWN.md` SP6) | Reserved flag bit → `OutOfRange`. No producer wired → `NotImplemented`. `pid` not a child of the caller → `NotFound`. `NONBLOCK` with a still-running child → `WouldBlock` (`status` untouched, unless a sibling thread took the child being reported first). Faulting `status` / no registered address space → `BadAddress`, the child not taken. Otherwise `Ok(pid)`. |
| `rlimit_get`    | validates `kind` against `LimitKind`, then reads the caller's effective limit from the installed resource-limit service and copies the encoded `ResourceLimit` out to the user buffer through `copy_to_user` (`AGENTS.md` §24.3). The default trait method fails closed until the L2 enforcement is installed | Unassigned `kind` → `OutOfRange`. No service wired → `NotImplemented`. Faulting buffer / no registered address space → `BadAddress`. Otherwise `Ok(0)`. |
| `rlimit_set`    | copies the encoded `ResourceLimit` in through `copy_from_user`, validates `kind` + the `soft <= hard` pair, and — when the request raises a hard bound above the inherited ceiling — refuses unless the caller holds `CAP_RLIMIT_RAISE` (`AGENTS.md` §24.3). The default trait method fails closed until L2 | Unassigned `kind` / malformed pair → `OutOfRange`. Raising a hard bound without the capability → `PermissionDenied`. No service wired → `NotImplemented`. Faulting buffer → `BadAddress`. No room to record the set → `OutOfMemory`. Otherwise `Ok(0)`. |
| `console_count` | returns the installed console list's length (`with_consoles`) — the index space the spawn attach block's console selector draws from (`AGENTS.md` §20, `plans/PI.md` P11) | No console list wired → `NotImplemented`. Otherwise `Ok(count)`. |
| `pipe_create`   | mints one kernel pipe (`kernel/core::pipe` — a 64 KiB flow-control ring with Drop-counted ends) as a read/write descriptor pair in the caller's own open table (`AddressSpaceRegistry::open_pipe`, the same allocator `fs_open` draws from) and writes the two `u32` fds out through `copy_to_user`; the ends are served by `stream_read`/`stream_write` and `fs_read`/`fs_write` alike over the one descriptor path (a pipe has no position, so the offset is ignored; empty-with-writer and full-with-reader park on `STREAM_WAITQ` — registered *before* the first poll and until the transfer leaves the loop, on both directions, since a wake reaches only the tasks registered at that instant; the registration is keyed on *this* pipe's ring side, so a transfer here wakes this pipe's blocked reader or writer and no other stream's (`plans/OPEN-DEFECTS.md` D62); a writer-less drain is end-of-stream, a readerless write is `BrokenPipe`). Either direction stages at most one ring (`PIPE_CAPACITY`) per call whatever length the caller declares, so a program handing over a whole multi-megabyte payload is answered short and loops rather than making the kernel allocate, zero and copy a megabyte to move 64 KiB of it and released by `fs_close`/exit through the end handle's own drop (`plans/SPAWN.md` SP10) | Two more descriptors past the caller's `open-files` soft bound → `LimitExceeded`, nothing made. No room to record them → `OutOfMemory`, nothing made. Faulting out-pointer / no registered address space → `BadAddress`, with the half-built pair unwound whole. Otherwise `Ok(0)`. |
| `pty_create`    | validates `rows`/`cols` (non-zero, `u16`-bounded) into a `TerminalSize`, then mints one kernel pseudo-terminal (`kernel/core::pty` — two `PIPE_CAPACITY` rings carrying the shared `lib/tty` line discipline + a `ForegroundOwnership`) as a master/slave read-write descriptor pair in the caller's own open table (`AddressSpaceRegistry::open_pty`) and writes the two `u32` fds out (master first) through `copy_to_user`; the ends are served by `stream_read`/`stream_write` and `fs_read`/`fs_write` alike, through the one shared parked read/write loop (a master write feeds the input discipline and delivers cooked `^C`/`^Z` to the slave's foreground job via `procsignal`; a master read drains cooked output; a slave read drains input, echoing in cooked mode; a slave write cooks `ONLCR`). The slave is a tty for `stream_input_mode`/`terminal_size`/`console_foreground` (`plans/PTY.md`) | Zero/oversized dimension → `OutOfRange`. Two more descriptors past the caller's `open-files` soft bound → `LimitExceeded`, nothing made. No room to record them → `OutOfMemory`, nothing made. Faulting out-pointer / no registered address space → `BadAddress`, with the half-built pair unwound whole. Otherwise `Ok(0)`. |
| `stream_input_mode` | decodes the mode fail-closed, resolves `fd` against the caller's per-process descriptor table (direction first), then the descriptor's console index against the installed console list, and selects that console's read discipline (`ConsoleDevice::set_input_mode`, which also resets the line-discipline column): cooked echoes the consumed bytes back to the console write half (`AGENTS.md` §20 — terminal local echo, with CR/LF cooked to CR-LF and the column-bounded `BS SP BS` rub-out), secret suppresses echo and arms the activity indicator, raw suppresses both | Reserved/unknown `mode` → `OutOfRange`. `fd` not a readable inherited stream → `NotFound`. No console installed at the descriptor's index → `NotImplemented`. Otherwise `Ok(0)`. |
| `mmio_map`      | resolves `handle` against the caller (`AddressSpaceRegistry::grant(caller.task_id, handle)`, owner-checked per-task grant table; a task with no minted grant resolves to nothing), validates the granted resource is a window and the `[offset, offset + len)` sub-region lies wholly inside it (`devres::mappable_subwindow` — `HwResourceKind::is_window`, non-zero `len`, in-bounds, non-overflowing), then maps **only** that sub-region, with the memory type its grant names or, for a memory region, the `caching` passed (`devres::MmioMemoryKind::of_mapping`), `(grant_base + offset, len)` into the caller's own address space through the installed `MmioMapFacility` (`with_mmio_map_facility`; default `NULL_MMIO_MAP_FACILITY`), returning its base virtual address — so a large outbound bus-window grant maps just one enumerated BAR, not the whole window (`AGENTS.md` §24.1; `plans/PI.md` P10 chunk 5d-0) | Unknown `caching` → `OutOfRange` (before dispatch). Unknown / non-owned handle → `NotFound`. Non-window grant or a sub-region escaping it → `OutOfRange` / `LengthOutOfRange`. A memory region with no `caching`, or another grant with one → `NotSupported`. A device the kernel holds in reset → `DeviceOffline`, and one it is resetting → `Busy` (`device_reset`). No map facility wired → `NotImplemented`. Frame/virtual-window exhaustion, or a window record the heap cannot hold → `OutOfMemory`. Otherwise `Ok(base)`. |
| `mmio_unmap`    | hands `base` to the installed `MmioMapFacility`, which unmaps exactly the window the caller's own device-window map recorded there and answers its pages, which then leave the caller's snapshot; nothing is freed, the pages being the device's | A base that is not where a live window of the caller begins → `NotFound`, nothing unmapped. No map facility wired → `NotImplemented`. Otherwise `Ok(0)`. |
| `dma_alloc`     | resolves `handle` against the caller (same owner-checked per-task grant table) — a `DmaContext` grant to the grant it was made from, the carve mapping into that context — validates the grant is a DMA constraint (`devres::dma_constraint`), rejects a zero / over-the-grant-maximum `len`, narrows the grant's CPU-side `addr_limit` to the stated `reach` (`devres::carve_limit`), then carves a physically-contiguous, zeroed, coherent `RW` buffer below it (`FrameAllocator::alloc_order_under_user`) — on a translated node the pages wherever frames are free (`FrameAllocator::alloc_chunks_user`), mapped end to end below it in the domain — into the caller's own address space through the installed `DmaAllocFacility` (`with_dma_alloc_facility`; default `NULL_DMA_ALLOC_FACILITY`), resolves the device-visible base via `devres::translate_device_addr` (CPU-physical for a coherent constraint, re-based onto the far side for a translating inbound viewport, `HwResource::dma_translated`), and copies it out to `device_out`, returning the buffer's base virtual address (`plans/PI.md` P10 chunk 5d-0) | Unknown / non-owned handle, or a context whose grant is gone → `NotFound`. Non-DMA grant, or an address-space limit that cannot hold the first domain of a unit inside the device → `OutOfRange`. A context on an untranslated node → `NotSupported`. `len == 0` → `LengthOutOfRange`. Over-max, a reach of no bits or more than 64, a reach short of a translating viewport's bus side, a limit no RAM lies below, or a carve escaping a translating viewport → `OutOfRange`. No DMA facility wired → `NotImplemented`. No free block below the limit, or frames the machine cannot spare past the kernel reserve and every commitment → `OutOfMemory`. Faulting `device_out` → `BadAddress`. Otherwise `Ok(base)`. |
| `dma_free`      | the symmetric free for `dma_alloc`: resolves `handle` against the caller (same owner-checked per-task grant table), validates the grant — for a `DmaContext` grant the one it was made from — is a DMA constraint (`devres::dma_constraint`), then releases the buffer based at `cpu_va` from the caller's own address space through the same `DmaAllocFacility` (`free`), zeroing every backing byte (zero-on-free, `AGENTS.md` §4) before its frames return to the allocator, and drops the buffer's own pages from the caller's address-space snapshot (the allocator reports the extent it released, so the drop costs the buffer, not the whole space). Only `cpu_va` is taken from the caller; the buffer's extent is the allocator's authoritative record. A long-running driver reclaims each transfer's bounce buffers through this rather than leaking DMA frames until it exits (`plans/PI.md` P10) | Unknown / non-owned handle, or a context whose grant is gone → `NotFound`. Non-DMA grant → `OutOfRange`. `cpu_va` not the base of a live carve in the caller's DMA window (covers a stale, double, or cross-task free) → `OutOfRange`. No DMA facility wired → `NotImplemented`. Otherwise `Ok(0)`. |
| `dma_quiesced`  | reads the caller's own load record (hardware-tree node and admission generation, kernel-attested; no argument crosses the trap) and has the installed `DmaQuarantineFacility` (`with_dma_quarantine`; default `NULL_DMA_QUARANTINE`) free, scrubbed, every block the node's quarantine holds from an earlier generation, auditing `DMA_QUARANTINE_RELEASED` with `cause=reset` when it freed anything (D167); a translated node has no quarantine, so its driver's call touches none and records nothing | No load record → `NotFound`. A translated node → `Ok(0)`. No quarantine wired → `NotImplemented`. Otherwise `Ok(bytes freed)`. |
| `shm_create_dma` | demands `CAP_SHM` in the handler, resolves `handle` against the caller (owner-checked per-task grant table) — a `DmaContext` grant to the grant it was made from, the region mapping into that context — validates the grant is a DMA constraint (`devres::dma_constraint`) and `len` against it, requires the caller's load record, narrows the grant's `addr_limit` to the stated `reach` (`devres::carve_limit`), then has `sharedreg::create_dma` bind the node's quarantine and the installed `SharedMemFacility` carve one block below it (`alloc_dma_region`, `DmaBacking::Contiguous`, `FrameAllocator::alloc_order_under_user`) — on a translated node the pages wherever frames are free (`DmaBacking::Scattered`, `FrameAllocator::alloc_chunks_user`), mapped end to end below it in the domain with the `access` the caller asked for — and map it as its device snoops and the caller asked for it to be cached (`SharedMemory::dma`); translates the region's device address through `devres::translate_device_addr`, publishes the mapping, copies the id and device address out, and mints the caller the region's `Shared` grant | An `access` other than `Read` or `ReadWrite`, or a `caching` other than `Coherent` or `Settled` → `OutOfRange` (at dispatch). No `CAP_SHM`, or no load record → `PermissionDenied`. Unknown / non-owned handle, or a context whose grant is gone → `NotFound`. A context on an untranslated node, `Read` on one, or a device that snoops no cache on a port that cannot clean its own → `NotSupported`, before anything is drawn. Non-DMA grant, over-the-grant-maximum `len`, a reach of no bits or more than 64 or short of the window's bus side, a limit no RAM lies below, a block the window cannot name, or an address-space limit that cannot hold the first domain of a unit inside the device → `OutOfRange`. `len == 0`, or past the largest contiguous block on an untranslated node → `LengthOutOfRange`. No quarantine or no DMA-capable facility wired → `NotImplemented`. A window with no room for the region, no free block below the limit, or frames the machine cannot spare past the kernel reserve and every commitment → `OutOfMemory`, the window's refused before any frame is drawn. Faulting out pointer → `BadAddress` (the region released). A grant the heap cannot record → `OutOfMemory`, the region released. Otherwise `Ok(base)`. |
| `dma_region_map` | demands `CAP_SHM` in the handler, copies the grantor's identity in and resolves `region` against the caller as that process's delegation (`AddressSpaceRegistry::grant_from`), then `context`, the caller's load and the limit `reach` leaves as `shm_create_dma` does; `sharedreg::map_device` takes a place in the node's custody and a reference on the region, cleans it for a device that snoops no cache (`SharedMemFacility::clean_region`), giving the CPU up between turns, maps its pages end to end into the domain with `access`, and files the mapping under the caller; a region grant revoked meanwhile takes it back | An `access` other than `Read` or `ReadWrite`, or a reach of no bits or more than 64 → `OutOfRange` (at dispatch). No `CAP_SHM`, or no load record → `PermissionDenied`. A faulting `grantor` → `BadAddress`. A region handle the named process did not delegate, one revoked as it was mapped, a region gone, or an unknown context → `NotFound`. A handle for anything but a region → `OutOfRange`. An untranslated node, or a non-snooping device on a port that cannot clean its caches → `NotSupported`. A retired region → `PermissionDenied`. A region held `Lent` → `PermissionDenied`. A `len` of none, or spanning other than the region's pages → `LengthOutOfRange`. A non-snooping device while the kernel holds the region, or a node whose isolation group another owner holds → `Busy`. A node gone from the tree → `DeviceOffline`. Frames the unit cannot name, or an address-space limit that cannot hold the first domain of a unit inside the device → `OutOfRange`. No room in the domain, the custody or the heap → `OutOfMemory`. Pages the kernel cannot reach to clean → `BadAddress`. A unit that refuses the map → `DeviceFault`. Otherwise `Ok(device address)`. |
| `dma_region_unmap` | resolves `context` against the caller, then has `sharedreg::unmap_device` take the mapping filed there for the caller out of the domain and give back its reference and its place in the custody once the unit confirms the device lost it | An unknown context, or none of the caller's mappings at that address in it → `NotFound`. An untranslated node → `NotSupported`. Another call taking it away → `Busy`. A unit that cannot confirm it → `DeviceFault`, the region mapped still and tried again by the kernel at the device's reset, its context's end and the driver's (`sharedreg::retry_unconfirmed`). Otherwise `Ok(0)`. |
| `shm_sync` | finds the region the caller maps at `base` and, where a device that snoops no cache was ever given it, or it was carved for one, and CPUs cache it, holds it by a reference while it cleans and invalidates the bytes through the direct map (`SharedMemFacility::clean_region`), at most 1 MiB and 16 separate blocks of it a call | No mapping of the caller's at `base` → `NotFound`. A range past the region's end → `LengthOutOfRange`. Bytes the kernel cannot reach → `BadAddress`. Otherwise `Ok(bytes settled)`. |
| `shm_lives` | looks `region` up in the registry (`sharedreg::lives`) and answers for one the caller carved for its device | A region it did not carve, or one every mapping and hold of has gone → `NotFound`. Otherwise `Ok(0)`. |
| `shm_grant_peer` | checks the caller's own `Shared` grant for the region, resolves the endpoint and gates the caller against its `recv_caps` and owner, resolves the ticket to the kernel-recorded poster (`CallEndpoint::peer_origin`), then, under the capability table's read lock, the poster's instance to its live process (`CapTable::process_of_instance`), and mints that process the region grant (`AddressSpaceRegistry::delegate_grant`, which carries the covering grant's origin) | Unheld region, unknown endpoint or ticket, or an ended recipient → `NotFound`. Not the endpoint's server, or a retired region → `PermissionDenied`. A grant the heap cannot record → `OutOfMemory`. Otherwise `Ok(handle)`. |
| `shm_grant_to` | checks the caller's own `Shared` grant for the region, on terms that pass those named on, and that it is not retired, copies the recipient's attested instance in, then, under the capability table's read lock, resolves it to its live process (`CapTable::process_of_instance`), sweeps that process's table of released regions once it has doubled (`AddressSpaceRegistry::sweep_released`), and mints it the region grant within the grantor's bound (`AddressSpaceRegistry::delegate_bounded_region`, which carries the covering grant's origin) | Terms there are not → `OutOfRange` (at dispatch). A released region, one unheld or held on terms that do not pass those on, or an instance no live process holds (the sentinel and an ended recipient included) → `NotFound`. A retired region → `PermissionDenied`. A length short of an identity → `BufferTooSmall`; a faulting one → `BadAddress`. A grantor already holding `SHM_GRANT_TO_MAX` live regions with the recipient → `LimitExceeded`. A grant the heap cannot record → `OutOfMemory`. Otherwise `Ok(handle)`. |
| `call_peer_holds` | resolves the endpoint and gates the caller against its `recv_caps` and owner, then its `LinkDuty` for the endpoint (`AddressSpaceRegistry::holds_link_duty`), resolves the ticket to the kernel-recorded poster, copies the `HwResource` record in and decodes it canonically, admits only a `LinkRequest` naming the endpoint or, for a DMA controller's endpoint, an `Mmio` window, then tests the grants of the poster's live process under the capability table's read lock, so the answer is about that instance and never a successor under its number | Unknown endpoint or ticket, or a poster no longer live → `NotFound`. Not the endpoint's server, no duty for it, or no covering grant → `PermissionDenied`. Any other record → `OutOfRange`. Faulting pointer → `BadAddress`. Undecodable record → its decode error. Otherwise `Ok(0)`. |
| `call_peer_node` | resolves the endpoint and gates the caller against its `recv_caps` and owner, checks the buffer holds a whole node, resolves the ticket to the kernel-recorded poster, then, under the capability table's read lock, the poster's instance to its live process (`CapTable::process_of_instance`) and that process's loaded node (`AddressSpaceRegistry::loaded_node`), and finds the node in the live tree | Not the endpoint's server → `PermissionDenied`. Buffer short of one record → `BufferTooSmall`. Unknown endpoint or ticket, a poster no longer live or loaded for no node, or a node gone from the tree → `NotFound`. Faulting pointer → `BadAddress`. Otherwise the record's length. |

`spawn` also carries the **parser-sandbox mode**
(`docs/src/security/sandbox.md`): an attach block whose `flags` word
sets `SPAWN_FLAG_SANDBOX` — parsed canonical only with fully explicit
`Closed`/`Handle` wires, an inherited credential, no console index, and
the session anchored at its spawner — admits the child with its capability record branded `as_sandboxed()`
(every capability set forced empty regardless of the manifest) and its
syscalls confined by the dispatcher to the closed `sandbox_allows`
list. The flag only ever narrows the child, so requesting it needs no
capability.

`spawn` also carries the **foreground hand-over**: an attach block setting
`SPAWN_FLAG_FOREGROUND` hands the child the terminal behind the caller's
standard input before the child can run, under the same capability-table lock
that admits its record, so a `^C` the terminal takes the moment `spawn`
returns reaches the child — the shape of FreeBSD's
`posix_spawn_file_actions_addtcsetpgrp_np`. It needs exactly the authority
`console_foreground` does — `CAP_CONSOLE_READ` and a terminal the caller holds
or granted, or an open one — and is refused beside `SPAWN_FLAG_SANDBOX`. A
refused hand-over refuses the spawn whole, never with `NotFound`, which a
command search reads as a missing candidate. A child born into a session that
began ending gives the terminal back exactly as it stood.

`spawn` also carries the **seat gift**: an attach block setting `SPAWN_FLAG_SEAT`
gives the login session the child founds the seat its `seat` field names, so every
process of that session may take it with `display_acquire` and nobody else may
([Seat ownership](../desktop/seat.md#who-may-take-the-screen-stage-d14)). It needs
`CAP_SEAT_ADMIN` — `PermissionDenied` without it, `NotFound` for a seat there is
not, both before any child state exists — and is refused at parse unless the block
names a user and `SpawnSession::New`, which is what founds a login session. Like the
terminal, the seat is given under the lock that admits the child's record, before
the child can run; a child never admitted moves none.

`spawn`'s store-bundle verification runs **once per boot** per
read-only system-store bundle (`/System/Commands`, `/System/Applications`,
`/System/Services` — immutable for the life of the boot): the accepted
`LoadedApp` is cached in the kernel's `AppStore` (keyed by bundle root,
LRU-evicted under a byte budget of a fixed fraction of discovered RAM,
`memstats::cache_budget`), and a later launch of the same
bundle serves the cached, already-verified image after re-authorising
the **caller's** read of the bundle's `Run` through the secured VFS —
verification is hoisted off the launch hot path (`AGENTS.md` §2.16),
authorisation never is. Launches that want a bundle at the same moment share one
reading of it, and `spawn_prepare` has one read ahead of its launch
([the launch cache](memory.md#7j-the-semantic-application-launch-cache-smart4)).
Bundles on writable volumes (a user's own stores)
are never cached and re-verify through the full gate on every launch.

`KernelArch::monotonic_ns` is a new trait method with **no default
impl**: every architecture port must opt in so an arch that cannot
ship a monotonic clock cannot silently leak that flaw into the
`clock_get` syscall (`AGENTS.md` §5.4.5 — fail closed). The x86_64
port wires it through `apic_timer::Calibration`'s `tsc_per_second`
field, sampled across the same PIT calibration window the LAPIC is
measured over; the conversion is the shared exact
`tairix_arch_api::CounterRate` (rounded down and saturating, by a reciprocal
worked out once rather than a division per read).

### Clock resolution and side channels

`clock_get` is unprivileged (no `required_capability`, not audited), so
every task — including the §19.5 parser sandboxes and untrusted
`userland/apps` — can read it. A full-resolution timer is a building
block for cache- and execution-timing side channels (`AGENTS.md`
§19.1), so the value is **gated, not the syscall**: a caller holding
`CAP_TIME_HIRES` receives the raw nanosecond reading, while every other
caller receives the reading floored to `COARSE_CLOCK_GRANULARITY_NS`
(one microsecond, `lib/abi::time`). The flooring is value-only — the
`abi-v1` `clock_get` signature (no args, `u64` return) is unchanged —
and `coarsen_clock_ns` preserves the per-CPU monotonic-non-decreasing
contract the `irq_wait` timeout loop relies on. Tightening or relaxing
the granularity changes only that one constant (`AGENTS.md` §5.7 —
security by default).

The first-party Rust wrapper is `tairix_rt::clock_get` (the raw
nanosecond reading, no coarsening of its own). Userland code that needs
a *timed wait* rather than a bare reading uses `tairix_rt::ClockDelay`,
the one userland [`Delay`](../abi/driver_traits.md) implementation
(`delay_us` parks cooperatively via `clock_get` + `yield`, never a hard
spin, `AGENTS.md` §2.1; `now_us` floors the reading to whole
microseconds). It lives in the single userland runtime so every driver
process shares one clock-backed `Delay` rather than each rolling its own
(`AGENTS.md` §2.2) — a spawned user-space driver hands it to the bring-up
code that honours hardware settle windows (`plans/PI.md` P10 chunk
5d-2-ii).

`ipc_send` / `ipc_recv` resolve the destination endpoint against the
live named-port registry composed into `KernelState`
(`ipc: RwLock<PortRegistry>`, mirroring `caps: RwLock<CapTable>`). An
endpoint that is not currently bound fails closed with `NotFound` — a
real lookup miss, not a blanket stub; only the dispatcher's standard
pipeline audits it.

`ipc_send` is **fully wired** (increment D.1 of the staged user-memory
copy path, `PLAN.md` Stage 7). For a bound endpoint it bounds `len`
against the port's `max_payload`, stages the payload through the
validated `copy_from_user` boundary
([`tairix_kernel_mem::copy_in`](./memory.md#3a-user-memory-copy-uaccess),
reached via `with_caller_aspace`), and hands it to `Port::send`, which
applies the per-send capability check (`AGENTS.md` §5.2). A faulting
user pointer — or a caller with no registered address space (a kernel
task, or one withdrawn on `exit`) — fails closed with `BadAddress`, the
TAIRiX `EFAULT`; the kernel returns that one code for every
faulting-pointer reason so it cannot be used as a memory-layout oracle
(`AGENTS.md` §19.1). A failed send enqueues nothing. The first-party
Rust wrapper is `tairix_rt::ipc_send`; a spawned driver process uses it
to report its `register()` outcome — a
[`DriverRegisterReply`](../abi/driver_traits.md#driverregisterreply) —
to the reply endpoint its host handed it through its startup arguments
(`tairix_rt::arg`, `PLAN.md` Stage 4.HW).

`ipc_recv` is now **fully wired** (increment D.2 of the staged
user-memory copy path, `PLAN.md` Stage 7). For a bound endpoint it
delivers the head `Port` message through a **peek/commit**:
`Port::recv_with` holds the mailbox lock while the handler copies the
payload into the caller's buffer over the validated `copy_to_user`
boundary
([`tairix_kernel_mem::copy_out`](./memory.md#3a-user-memory-copy-uaccess),
reached via `with_caller_aspace`) and dequeues the message **only** when
that copy succeeds, so a faulting pointer or an undersized buffer leaves
the message queued for a retry rather than dropping it (`AGENTS.md`
§5.4, fail closed). A bound but momentarily empty endpoint returns
`WouldBlock` (the TAIRiX `EAGAIN`) — retryable and distinct from the
`NotFound` an unbound endpoint returns; a buffer smaller than the
message returns `BufferTooSmall`; a faulting buffer, or a caller with no
registered address space, fails closed with the same `BadAddress`
`ipc_send` uses, never an oracle (`AGENTS.md` §19.1). On success it
returns the number of payload bytes copied.

**A buffer the caller holds is backed, not refused.** Every copy through the
user boundary backs a page of the caller's that is not resident — untouched
anonymous memory, an unread file mapping, an ungrown stack, a page the
compressed tier parked — as a hardware fault would
([memory](./memory.md#3a-user-memory-copy-uaccess)), and answers for one it
cannot back by what kept it unbacked, so a caller can tell its own mistake
from the machine's state. Wherever a row of the table above answers
`BadAddress` for a faulting buffer, that is a pointer no mapping of the
caller's covers for the direction the copy needs (a write into a read-only
file mapping included); a page of the caller's the machine had no memory to
back, or that was reclaimed again before the copy could use it, answers
`OutOfMemory`; a file page the storage could not supply answers
`DeviceFault`; and a compressed page whose contents were lost answers
`MediumError` and ends the process, as its own touch of the page would — the
fault recorded, the death landing as the call returns.

A rejected call to a syscall whose `SyscallSpec::audit == true` gets the
dispatcher's standard `SYSCALL_HANDLER_REJECTED` record
(`ipc_send`, `cap_delegate`); `cap_delegate` additionally records the
delegate decision itself through `CapTable` (`TASK_CAPABILITIES_DELEGATED`
on success, `TASK_CAPABILITIES_DELEGATE_WIDEN` on a rejected widening,
`TASK_CAPABILITIES_DELEGATE_DENIED` on a target the caller has no authority
over).
`ipc_recv` is unaudited, so on a failed receive only the dispatcher's
pipeline records it, and on an unbound or empty endpoint it emits
nothing of its own.

`exit` additionally calls `IrqTable::release_for(caller.task_id)`
**before** the capability-record / scheduler eviction so no audited
capability bit survives past the IRQ subsystem's binding release
(`docs/src/security/irq.md`: a line the task held alone stays masked; a
shared one is re-armed only once every remaining sharer has come back to
wait; a freshly created task that wants the same line must re-issue
`irq_bind`).

The Stage 2.7 follow-up tracker in `PLAN.md` records the remaining
pieces required to lift these deferrals. The named-port registry that
`ipc_send` / `ipc_recv` resolve an `EndpointId` through
(`kernel/ipc::PortRegistry`, see [the IPC page](./ipc.md#named-port-registry))
is composed into `KernelState` and borrowed by the handlers, so
endpoint resolution is live, and both `ipc_send`'s copy-in and
`ipc_recv`'s peek/commit copy-out are wired. Desktop input does **not**
flow over named IPC ports: it is delivered through the seat registry's
owner-gated per-seat channels (`keyboard_read` / `pointer_read`), because
a named port's receive gate is capability-only and cannot express "only
the live seat-lease holder may drain" — named ports serve service
rendezvous (resolved via `port_resolve`), not the input stream.

The first half of that copy path is now wired (increment C of the
staged "User-memory copy path & per-task address spaces" effort,
`PLAN.md` Stage 7). The per-task `AddressSpaceRegistry`
(`aspaces: RwLock<AddressSpaceRegistry>`, mirroring `caps` / `ipc`) is
threaded into `KernelDispatchHook` / `KernelSyscallHandlers`, and the
new `KernelSyscallHandlers::with_caller_aspace(caller, f)` accessor
resolves `caller.task_id` to the borrowed
`(&dyn UserAddressSpace, &dyn PhysMap)` pair the
[`tairix_kernel_mem::uaccess`](./memory.md#3a-user-memory-copy-uaccess)
copy path walks, running `f` under the registry's read guard and
failing closed to `None` for a caller with no registered space. The
bridge lives in `kernel/core`, so the decoupled dispatcher
(`kernel/syscall`) never gains a `kernel/mem` dependency (`AGENTS.md`
§17.4). Increment D wires `ipc_send` / `ipc_recv` / `cap_delegate` /
`random_get` through this accessor and retires their
`user_memory_copyin` deferral audits; D.1 landed `ipc_send`, D.2 landed
`ipc_recv` (both map a faulting copy to `BadAddress`, the TAIRiX
`EFAULT`; an empty mailbox is `WouldBlock`), and D.3 landed
`cap_delegate` — it copies the 32-byte `CapabilitySet` in (a faulting
pointer or absent address space maps to `BadAddress`) and runs
`CapTable::narrow` (`AGENTS.md` §5.2: a widening request is
`DelegationWiden`; a target outside the caller's authority is
`PermissionDenied`, whether or not it exists). **D.4 landed
`random_get`**: it draws CSPRNG output from the `tairix_rng::OutputReserve`
composed into `KernelState` (`rng: RwLock<Box<dyn RandomReserve + Send +
Sync>>`) and copies it into the caller's buffer through the same
`copy_to_user` boundary, fixed-staging-buffer chunk at a time. Before the
platform-RNG entropy seam (`AGENTS.md` §17.2) seeds the reserve it is
unseeded, so a draw fails closed with `EntropyNotReady` (`AGENTS.md` §22 —
never weak bytes) rather than stubbing; a faulting buffer or absent
address space maps to `BadAddress`. With D.4 in, the whole staged
user-memory copy path is wired; only increment E (the per-arch live
page-fault fix-up + publishing the input ports) remains.

## Dispatcher contract

`Dispatcher::dispatch` is the *only* entry point. Calling it runs the
following sequence — the order matches `AGENTS.md` §5.4 step for step:

0. Number decoding — `raw_number` arrives as the architecture's whole
   syscall-number register, unnarrowed, and is decoded through
   `SyscallNumber::from_register`. The identifier space stops at
   `SyscallNumber::MAX` (1023) while the register is 64 bits wide, so
   every bit above that space is *validated*, not discarded: a register
   with a reserved bit set names no syscall and is refused with
   `OutOfRange` plus a `SyscallUnknown` audit record carrying the value
   whole. Narrowing the register instead would alias such a probe onto a
   real syscall (`0x1_0000` onto `yield`) and emit no record at all.
1. Caller identification — the `CallerContext` comes from the per-CPU
   current-task slot owned by `kernel/sched`; the dispatcher does not
   accept caller-supplied identity.
2. Sandbox confinement — a task branded a parser sandbox
   (`TaskCapabilities::is_sandboxed`) is refused every syscall outside
   the closed `sandbox_allows` list before anything else is considered
   (`docs/src/security/sandbox.md`) — then the capability check via
   `TaskCapabilities::has`.
3. Argument validation against the declared `AbiType`s and trailing-zero
   rule.
4. Dispatch through the `SyscallHandlers` trait. `kernel/core` provides
   the production implementation; tests substitute a mock.
5. Audit emission via the structured sink — exactly one record per
   security-relevant decision.

## Per-architecture entry stubs

The architecture-neutral dispatcher above is reached through a thin
per-target stub that marshals the platform's syscall-instruction
registers into a `RawArgs` tuple. Stage 3a (c6) landed the x86_64
stub; Stage 3b/3c/3d will add the remaining Tier-1 ports.

| Arch | Module | Instruction | Argument registers |
| --- | --- | --- | --- |
| x86_64 | `tairix_arch_x86_64::syscall_entry` | `syscall` / `sysretq` (`IA32_LSTAR`) | `%rdi`, `%rsi`, `%rdx`, `%r10`, `%r8`, `%r9` (number in `%rax`) |
| aarch64 | — (Stage 3b) | `svc #0` | `x0`..=`x5` (number in `x8`) |
| riscv64 | — (Stage 3c) | `ecall` | `a0`..=`a5` (number in `a7`) |
| wasm32 | — (Stage 3d) | host-imported function | first six i64 arguments |

The stub never duplicates the validation surface in
`kernel/syscall::table`: it builds a `[u64; SYSCALL_MAX_ARGS]` in
the canonical order (matching `RawArgs`'s `#[repr(transparent)]`
layout) and hands it to a binary-installed callback that forwards
to `Dispatcher::dispatch`. The full description of the x86_64 stub
— MSR programming, the per-CPU block it reads, and the naked entry
sequence — lives in
[the x86_64 platform page](../platform/x86_64.md#stage-3a-c6--syscallsysret-entry).

## Interrupts during a syscall

**Syscalls run with device interrupts enabled.** Every bare-metal port's
trap glue unmasks device IRQs (and the one-shot preemption timer) for the
*body* of every syscall — around the dispatch call only — and re-masks
them before restoring the user frame:

| Arch | Enable / re-mask |
| --- | --- |
| aarch64 | `DAIFClr`/`DAIFSet` of the `I` bit around `dispatch_svc` |
| riscv64 | `sstatus.SIE` set/cleared around `dispatch_ecall` |
| x86_64  | `sti` before / `cli` after the `call` in `syscall_entry_stub` |
| wasm32  | no-op — no hardware interrupts; preemption is the host yield facility |

The interrupts are enabled *once, uniformly, in the arch trap glue* after
the trampoline has saved the full user register frame and established a
well-defined kernel context (kernel stack, the CPU's own GS block, and on the
out-of-order ports the saved registers scrubbed). There is **no** per-syscall
"runs uninterruptible" flag: the axis that must be uninterruptible is the
*critical section*, not the syscall, and a genuine critical section masks
locally for a documented reason (a held `lib/sync` lock, the console
UART receive ring's `UART_RX_GATE`).

This closes the "cooperative dispatch in preemptive clothing" defect: with
interrupts masked for the whole syscall, a long non-blocking body (e.g. a
bootstrap-floor `fs_*` MMIO wait) monopolised the CPU, stalling the
preemption tick and every interrupt-driven driver until the syscall
happened to yield.

**The kernel stays non-preemptible.** An IRQ taken *while a syscall runs*
(i.e. taken in EL1/S-mode/ring-0) is a nested trap that services its
source and returns to the **same** syscall; it never context-switches. The
ports enforce this by gating the preempt point on the interrupted
privilege (`from_el0` / saved `SPP` / a ring-3 saved `CS`): a tick taken
in kernel mode only *latches* a reschedule (`kernel/core::preempt`), it
does not switch a half-completed critical section away. "Interrupts on" ≠
"preemptible kernel"; only the former changed.

**Reschedule and deferred wakes are honoured at return-to-user.** An ISR
taken mid-syscall is lock-free — it only *flags* a deferred wake
(`WaitQueue::request_wake` / `timed_wake_sweep`), never taking the
wait-queue or scheduler locks the interrupted syscall may hold. The single
arch-neutral return decision (`completion_outcome` in `kernel/core`) then,
at the first safe boundary before the trap returns to user mode:

1. drains those deferred wakes (`waitq::drain_pending_wakes`), and
2. suspends the caller with a `Yield` when a preemption tick was latched
   or a drain unparked a task — otherwise returns straight to user space.

This reuses the in-kernel dispatch loop's machinery rather than inventing
a second discipline, so a task that sits in syscalls is still preempted
and a task woken by an interrupt during another task's syscall runs
promptly, with no busy-poll.

The shared port-side return path then takes one last look before the user
frame is restored (`kernel/core::settle_before_user`, called by the shared
syscall and resolved-fault returns): it masks interrupts and honours any
reschedule latch still set — a tick, or a reschedule IPI's un-gated yield
(a wake placed on this CPU, a stop or kill of this task) — suspending the
task if one is owed, masking again after each switch back in, and returning
with interrupts masked for the port to restore. A latch set during the call
or after the completion decision is therefore honoured now rather than at
the next interrupt, which a lone task on a tickless core may not take for a
long time. The user-mode preempt point applies the same masked re-check after
it switches a task back in, and both first perform any wake an interrupt
flagged, yielding when it left the CPU a competitor.

## Out of scope (Stage 2.7)

* New syscalls beyond what Stages 2.1–2.6 require. Adding a syscall
  takes a new `SyscallSpec` row, a new `SyscallHandlers` method, and
  an entry in this document — all in the same commit.
