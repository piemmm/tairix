/*
* TAIRiX abi-v1 C development header.
*
* GENERATED FILE - DO NOT EDIT BY HAND.
*
* Syscall numbers and C entry-point prototypes (AGENTS.md sec.9).
*
* This is part of the C-language view of the TAIRiX kernel/user ABI.
* It is generated from the single source of truth in `lib/abi` by
* `cargo xtask c-header --write` and verified on every CI run by
* `cargo xtask c-header`. Edit `lib/abi` and regenerate; never edit
* this file directly (AGENTS.md sec.2.2, sec.9).
*/

#ifndef TAIRIX_SYSCALL_H
#define TAIRIX_SYSCALL_H

#include <stdint.h>
#include "tairix_rlimit.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Syscall numbers (AGENTS.md sec.9). */
#define TAIRIX_SYSCALL_MAX_ARGS 6u
#define TAIRIX_SYS_YIELD 0u
#define TAIRIX_SYS_EXIT 1u
#define TAIRIX_SYS_IPC_SEND 2u
#define TAIRIX_SYS_IPC_RECV 3u
#define TAIRIX_SYS_CAP_QUERY 4u
#define TAIRIX_SYS_CAP_DELEGATE 5u
#define TAIRIX_SYS_CAP_REVOKE 6u
#define TAIRIX_SYS_CLOCK_GET 7u
#define TAIRIX_SYS_IRQ_BIND 8u
#define TAIRIX_SYS_IRQ_WAIT 9u
#define TAIRIX_SYS_RANDOM_GET 10u
#define TAIRIX_SYS_STREAM_WRITE 11u
#define TAIRIX_SYS_SPAWN 12u
#define TAIRIX_SYS_STREAM_READ 13u
#define TAIRIX_SYS_MEM_MAP 14u
#define TAIRIX_SYS_MEM_UNMAP 15u
#define TAIRIX_SYS_WAIT 16u
#define TAIRIX_SYS_RLIMIT_GET 17u
#define TAIRIX_SYS_RLIMIT_SET 18u
#define TAIRIX_SYS_USERS_DB_READ 19u
#define TAIRIX_SYS_CONSOLE_COUNT 20u
#define TAIRIX_SYS_STREAM_INPUT_MODE 21u
#define TAIRIX_SYS_KEY_INJECT 22u
#define TAIRIX_SYS_DISPLAY_ACQUIRE 23u
#define TAIRIX_SYS_DISPLAY_RELEASE 24u
#define TAIRIX_SYS_KEYBOARD_READ 25u
#define TAIRIX_SYS_MMIO_MAP 26u
#define TAIRIX_SYS_DMA_ALLOC 27u
#define TAIRIX_SYS_RESOURCE_GRANTS 28u
#define TAIRIX_SYS_HW_TREE_READ 29u
#define TAIRIX_SYS_HW_TREE_WAIT 30u
#define TAIRIX_SYS_IPC_CALL 31u
#define TAIRIX_SYS_CALL_CREATE 32u
#define TAIRIX_SYS_CALL_RECV 33u
#define TAIRIX_SYS_CALL_REPLY 34u
#define TAIRIX_SYS_USERS_DB_WAIT 35u
#define TAIRIX_SYS_LOG_EMIT 36u
#define TAIRIX_SYS_HW_EMIT_NODE 37u
#define TAIRIX_SYS_HW_REMOVE_NODE 38u
#define TAIRIX_SYS_MSI_ALLOC 39u
#define TAIRIX_SYS_SHM_CREATE 40u
#define TAIRIX_SYS_SHM_MAP 41u
#define TAIRIX_SYS_SHM_UNMAP 42u
#define TAIRIX_SYS_WAITSET_CREATE 43u
#define TAIRIX_SYS_WAITSET_CTL 44u
#define TAIRIX_SYS_WAITSET_WAIT 45u
#define TAIRIX_SYS_FS_OPEN 46u
#define TAIRIX_SYS_FS_CLOSE 47u
#define TAIRIX_SYS_FS_READ 48u
#define TAIRIX_SYS_FS_WRITE 49u
#define TAIRIX_SYS_FS_READDIR 50u
#define TAIRIX_SYS_FS_STAT 51u
#define TAIRIX_SYS_FS_TRUNCATE 52u
#define TAIRIX_SYS_FS_SYNC 53u
#define TAIRIX_SYS_FS_MKDIR 54u
#define TAIRIX_SYS_FS_UNLINK 55u
#define TAIRIX_SYS_DMA_FREE 56u
#define TAIRIX_SYS_FS_RENAME 57u
#define TAIRIX_SYS_CALL_PEER_ORIGIN 58u
#define TAIRIX_SYS_WALL_TIME_GET 59u
#define TAIRIX_SYS_WALL_TIME_SET 60u
#define TAIRIX_SYS_BOOT_ID_GET 61u
#define TAIRIX_SYS_SYSINFO_INTROSPECT 62u
#define TAIRIX_SYS_TERMINAL_SIZE 63u
#define TAIRIX_SYS_SIGNAL 64u
#define TAIRIX_SYS_FS_CHDIR 65u
#define TAIRIX_SYS_FS_GETCWD 66u
#define TAIRIX_SYS_RESOURCE_OPEN 67u
#define TAIRIX_SYS_SELF_ORIGIN 68u
#define TAIRIX_SYS_USERS_ADMIN 69u
#define TAIRIX_SYS_SEAT_SWITCH 70u
#define TAIRIX_SYS_SEAT_REVOKE 71u
#define TAIRIX_SYS_CONSOLE_FOREGROUND 72u
#define TAIRIX_SYS_PIPE_CREATE 73u
#define TAIRIX_SYS_FS_SET_MODE 74u
#define TAIRIX_SYS_PORT_RESOLVE 75u
#define TAIRIX_SYS_FILE_MAP 76u
#define TAIRIX_SYS_FILE_UNMAP 77u
#define TAIRIX_SYS_POINTER_INJECT 78u
#define TAIRIX_SYS_POINTER_READ 79u
#define TAIRIX_SYS_VOLUME_ATTACH 80u
#define TAIRIX_SYS_VOLUME_DETACH 81u
#define TAIRIX_SYS_SHM_GRANT 82u
#define TAIRIX_SYS_CALL_PEER_SEAT 83u
#define TAIRIX_SYS_FS_ATTR_GET 84u
#define TAIRIX_SYS_FS_ATTR_SET 85u
#define TAIRIX_SYS_FS_ATTR_LIST 86u
#define TAIRIX_SYS_FS_ATTR_REMOVE 87u
#define TAIRIX_SYS_PORT_BIND 88u
#define TAIRIX_SYS_BOOT_FACTS_GET 89u
#define TAIRIX_SYS_FD_GRANT 90u
#define TAIRIX_SYS_FD_REDEEM 91u
#define TAIRIX_SYS_MEM_PIN 92u
#define TAIRIX_SYS_MEM_UNPIN 93u
#define TAIRIX_SYS_SIGNAL_INTAKE 94u
#define TAIRIX_SYS_SCHED_SET_REALTIME 95u
#define TAIRIX_SYS_FS_SET_OWNER 96u
#define TAIRIX_SYS_PTY_CREATE 97u
#define TAIRIX_SYS_PTY_SET_SIZE 98u
#define TAIRIX_SYS_CALL_POST 99u
#define TAIRIX_SYS_CALL_REAP 100u
#define TAIRIX_SYS_CALL_CANCEL 101u
#define TAIRIX_SYS_HW_NODE_HEALTH 102u
#define TAIRIX_SYS_HW_SELF_NODE 103u
#define TAIRIX_SYS_SCHED_SET_PRIORITY 104u
#define TAIRIX_SYS_SYSTEM_POWER 105u
#define TAIRIX_SYS_CALL_GRANT 106u
#define TAIRIX_SYS_BOOT_SESSION_GET 107u
#define TAIRIX_SYS_TERMINAL_PURGE 108u
#define TAIRIX_SYS_THREAD_CREATE 109u
#define TAIRIX_SYS_THREAD_EXIT 110u
#define TAIRIX_SYS_FUTEX_WAIT 111u
#define TAIRIX_SYS_FUTEX_WAKE 112u
#define TAIRIX_SYS_FS_SYMLINK 113u
#define TAIRIX_SYS_FS_READLINK 114u
#define TAIRIX_SYS_FS_LINK 115u
#define TAIRIX_SYS_FS_REALPATH 116u
#define TAIRIX_SYS_PORT_READ 117u
#define TAIRIX_SYS_PORT_WRITE 118u
#define TAIRIX_SYS_LATENCY_WATCH 119u
#define TAIRIX_SYS_FS_LOCK 120u
#define TAIRIX_SYS_FS_LOCK_QUERY 121u
#define TAIRIX_SYS_CPUFREQ_BIND 122u
#define TAIRIX_SYS_CPUFREQ_WAIT 123u
#define TAIRIX_SYS_NOTICE_READ 124u
#define TAIRIX_SYS_NOTICE_PUBLISH 125u
#define TAIRIX_SYS_DMA_QUIESCED 126u
#define TAIRIX_SYS_SHM_CREATE_DMA 127u
#define TAIRIX_SYS_SHM_GRANT_PEER 128u
#define TAIRIX_SYS_CALL_PEER_HOLDS 129u
#define TAIRIX_SYS_PEER_WATCH 130u
#define TAIRIX_SYS_CALL_PEER_NODE 131u
#define TAIRIX_SYS_FD_REDEEM_FROM 132u
#define TAIRIX_SYS_SHM_MAP_FROM 133u
#define TAIRIX_SYS_TOUCH_INJECT 134u
#define TAIRIX_SYS_TOUCH_READ 135u
#define TAIRIX_SYS_FS_WATCH 136u
#define TAIRIX_SYS_FS_WATCH_READ 137u
#define TAIRIX_SYS_PORT_ADMIT 138u
#define TAIRIX_SYS_FOREGROUND_HELD 139u
#define TAIRIX_SYS_HW_NODE_SETTLE 140u
#define TAIRIX_SYS_CONSOLE_ADOPT 141u
#define TAIRIX_SYS_WAITSET_CLOSE 142u
#define TAIRIX_SYS_PORT_UNBIND 143u
#define TAIRIX_SYS_CALL_PEER_PORT 144u
#define TAIRIX_SYS_HW_NODE_KEY_SOURCE 145u
#define TAIRIX_SYS_FD_GRANT_LOCATION 146u
#define TAIRIX_SYS_FD_REDEEM_LOCATION 147u
#define TAIRIX_SYS_CONSOLE_DAMAGE 148u
#define TAIRIX_SYS_CONSOLE_RELINQUISH 149u
#define TAIRIX_SYS_SHARE_MAP 150u
#define TAIRIX_SYS_FS_SEEK_REGION 151u
#define TAIRIX_SYS_FS_PUNCH 152u
#define TAIRIX_SYS_FS_UMASK 153u
#define TAIRIX_SYS_FS_ACCESS 154u
#define TAIRIX_SYS_VOLUME_READ 155u
#define TAIRIX_SYS_VOLUME_WRITE 156u
#define TAIRIX_SYS_VOLUME_CTL 157u
#define TAIRIX_SYS_VOLUME_SERVE 158u
#define TAIRIX_SYS_FSSERVE_OFFER 159u
#define TAIRIX_SYS_FSSERVE_ATTACH 160u
#define TAIRIX_SYS_FSSERVE_CTL 161u
#define TAIRIX_SYS_VIEW_BIND 162u
#define TAIRIX_SYS_VIEW_UNBIND 163u
#define TAIRIX_SYS_IMAGE_ATTACH 164u
#define TAIRIX_SYS_ARCHIVE_READ 165u
#define TAIRIX_SYS_ARCHIVE_WRITE 166u
#define TAIRIX_SYS_CALL_AWAIT 167u
#define TAIRIX_SYS_VOLUME_RETITLE 168u
#define TAIRIX_SYS_VOLUME_REPLAY 169u
#define TAIRIX_SYS_CHILD_ORIGIN 170u
#define TAIRIX_SYS_SHM_GRANT_TO 171u
#define TAIRIX_SYS_CODE_INSTALL 172u
#define TAIRIX_SYS_FS_SET_TIMES 173u
#define TAIRIX_SYS_FS_VOLUME_STATS 174u
#define TAIRIX_SYS_MMIO_UNMAP 175u
#define TAIRIX_SYS_CALL_DESTROY 176u
#define TAIRIX_SYS_FD_DUP 177u
#define TAIRIX_SYS_DMA_CONTEXT_CREATE 178u
#define TAIRIX_SYS_DMA_CONTEXT_SELECT 179u
#define TAIRIX_SYS_DMA_CONTEXT_END 180u
#define TAIRIX_SYS_DEVICE_RESET 181u
#define TAIRIX_SYS_SYSTEM_CONFIG_READ 182u
#define TAIRIX_SYS_NTLM_CAPTURE 183u
#define TAIRIX_SYS_NTLM_VERIFY 184u
#define TAIRIX_SYS_FS_LEASE 185u
#define TAIRIX_SYS_FS_LEASE_QUERY 186u
#define TAIRIX_SYS_FS_LEASE_BREAKS 187u
#define TAIRIX_SYS_IRQ_REARM 188u
#define TAIRIX_SYS_DMA_REGION_MAP 189u
#define TAIRIX_SYS_DMA_REGION_UNMAP 190u
#define TAIRIX_SYS_SHM_SYNC 191u
#define TAIRIX_SYS_SHM_LIVES 192u
#define TAIRIX_SYS_SEAT_GIVE 193u
#define TAIRIX_SYS_SPAWN_PREPARE 194u

/* The timeout_ns, or call_post() deadline_ns, that never elapses: the wait
* lasts until it is answered. */
#define TAIRIX_NO_TIMEOUT_NS ((uint64_t)0xffffffffffffffffull)

/* wait() flag bits (uint32_t). Every undefined bit is reserved and must be zero;
* with the NONBLOCK bit set, wait() polls and returns TAIRIX_E_WOULD_BLOCK when a
* matching child has nothing to report; with the STOPPED bit set, wait() also
* reports a child freshly stopped by TAIRIX_SIGNAL_STOP, without reaping it. */
#define TAIRIX_WAIT_FLAG_NONBLOCK 0x1u
#define TAIRIX_WAIT_FLAG_STOPPED 0x2u

/* The typed record wait() writes through its status pointer: kind names the
* event (exited => value is the exit code; stopped => value is the stopping
* TAIRIX_SIGNAL_* discriminant); 0 and every other kind are reserved. */
#define TAIRIX_WAIT_STATUS_KIND_EXITED 1u
#define TAIRIX_WAIT_STATUS_KIND_STOPPED 2u
typedef struct tairix_wait_status {
    uint32_t kind;
    int32_t value;
} tairix_wait_status_t;

/* Reserved load-failure exit statuses (a tairix_wait_status_t.value when kind is
* EXITED). A spawn() returns once the child is ADMITTED, not once it is LOADED, so
* a load failure the child discovers on its own task surfaces as one of these
* exit statuses rather than as a spawn() error. They sit in a high reserved band
* well above the small codes a program passes to exit(), so a parent can tell a
* loader refusal apart from an ordinary exit: NOT_FOUND (missing or unreadable
* bundle), UNVERIFIED (bad signature / content or interface hash), MALFORMED
* (un-parseable or unfit image), OOM (out of memory building the image). */
#define TAIRIX_LOAD_NOT_FOUND ((int32_t)2136604673)
#define TAIRIX_LOAD_UNVERIFIED ((int32_t)2136604674)
#define TAIRIX_LOAD_MALFORMED ((int32_t)2136604675)
#define TAIRIX_LOAD_OOM ((int32_t)2136604676)
/* The exit status of a child the kernel killed for a fault it could not
* resolve: 128 + SIGSEGV, so a reaped crash never reads as a clean exit. */
#define TAIRIX_FAULT_EXIT_STATUS ((int32_t)139)
/* The exit status of a program that ended because an allocation it could
* not do without failed: 128 + SIGABRT, so a parent can tell memory running
* out from a fault or a bug, and may ask again once memory is freed. */
#define TAIRIX_OOM_EXIT_STATUS ((int32_t)134)
/* The exit status of a program that ended because an allocation it could
* not do without would have passed its own memory bound: asking again
* under the same bound fails the same way. */
#define TAIRIX_MEMORY_BOUND_EXIT_STATUS ((int32_t)135)

/* A path call takes 1..=TAIRIX_FS_PATH_MAX bytes of path, and fs_symlink() a
* target of 1..=TAIRIX_FS_SYMLINK_MAX. A relative path resolves from the
* directory or catalog its dirfd holds, or from the caller's working directory
* when dirfd is TAIRIX_FD_CWD; an absolute path ignores dirfd. A new descriptor
* is numbered from TAIRIX_STD_STREAM_COUNT up, and never TAIRIX_FD_CWD. */
#define TAIRIX_FS_PATH_MAX 4096u
#define TAIRIX_FS_SYMLINK_MAX 4096u
#define TAIRIX_STD_STREAM_COUNT 4u
#define TAIRIX_FD_CWD 0xffffffffu

/* fs_chdir() / fs_set_mode() / fs_set_owner() / fs_access() flag bits
* (uint32_t). Every undefined bit is reserved and rejected with
* TAIRIX_E_OUT_OF_RANGE. NO_FOLLOW acts on a final symbolic link itself, and
* fs_chdir() rejects it with TAIRIX_E_OUT_OF_RANGE. EMPTY_PATH acts on the node
* dirfd holds (the fchdir(), fchmod() and fchown() spelling) and names no
* path: a non-NULL path is rejected with TAIRIX_E_OUT_OF_RANGE and a non-zero
* path_len with TAIRIX_E_LENGTH_OUT_OF_RANGE. Without it a NULL path is
* rejected with TAIRIX_E_BAD_ALIGNMENT and an empty one with
* TAIRIX_E_LENGTH_OUT_OF_RANGE. */
#define TAIRIX_AT_FLAG_NO_FOLLOW 0x1u
#define TAIRIX_AT_FLAG_EMPTY_PATH 0x2u

/* fs_access() request bits (uint32_t), POSIX access()'s values; 0 asks only
* whether the node can be reached. Any other bit is rejected with
* TAIRIX_E_OUT_OF_RANGE. What the node grants is still refused for WRITE through
* a read-only mount (TAIRIX_E_READ_ONLY) and for EXEC of a regular file through
* a noexec one (TAIRIX_E_PERMISSION_DENIED). */
#define TAIRIX_ACCESS_READ 0x4u
#define TAIRIX_ACCESS_WRITE 0x2u
#define TAIRIX_ACCESS_EXEC 0x1u

/* fs_open() flag bits (uint32_t). Every undefined bit is reserved and rejected
* with TAIRIX_E_OUT_OF_RANGE, as is a combination the contract forbids (TRUNCATE/
* APPEND without WRITE, EXCLUSIVE without CREATE, DIRECTORY with WRITE, and
* CREATE|DIRECTORY without EXCLUSIVE or with READ). CREATE|DIRECTORY|EXCLUSIVE
* makes a directory and returns it open with neither READ nor WRITE, and an
* EXCLUSIVE create never follows a final symbolic link. An open with neither
* READ nor WRITE is a resolve-only handle. NONBLOCK starts a break of a
* lease in the open's way and fails TAIRIX_E_WOULD_BLOCK rather than wait. */
#define TAIRIX_OPEN_FLAG_READ 0x1u
#define TAIRIX_OPEN_FLAG_WRITE 0x2u
#define TAIRIX_OPEN_FLAG_CREATE 0x4u
#define TAIRIX_OPEN_FLAG_TRUNCATE 0x8u
#define TAIRIX_OPEN_FLAG_APPEND 0x10u
#define TAIRIX_OPEN_FLAG_DIRECTORY 0x20u
#define TAIRIX_OPEN_FLAG_EXCLUSIVE 0x40u
#define TAIRIX_OPEN_FLAG_NO_FOLLOW 0x80u
#define TAIRIX_OPEN_FLAG_NONBLOCK 0x100u

/* fs_unlink() flag bits (uint32_t). Every undefined bit is reserved and rejected
* with TAIRIX_E_OUT_OF_RANGE. 0 removes the named file or (empty) directory; with
* the DIRECTORY bit the removal succeeds only when the name is an (empty)
* directory (the atomic rmdir posture) and a non-directory is refused with
* TAIRIX_E_NOT_A_DIRECTORY. EXPECT_NODE removes the name only while it names the
* node the tairix_node_expect_t at `expect` names, and EXPECT_UNCHANGED only
* while that node is also unchanged; otherwise the call fails with
* TAIRIX_E_STALE and removes nothing. At most one of the two is set, and
* `expect` is NULL exactly when neither is. NONBLOCK starts the break of a
* lease in the way and fails TAIRIX_E_WOULD_BLOCK rather than wait. */
#define TAIRIX_UNLINK_FLAG_DIRECTORY 0x1u
#define TAIRIX_UNLINK_FLAG_EXPECT_NODE 0x2u
#define TAIRIX_UNLINK_FLAG_EXPECT_UNCHANGED 0x4u
#define TAIRIX_UNLINK_FLAG_NONBLOCK 0x8u

/* fs_link() flag bits (uint32_t). Every undefined bit is reserved and rejected
* with TAIRIX_E_OUT_OF_RANGE. 0 is POSIX link(): neither operand's final
* component is followed, so the node that gains a name is the one spelled. With
* the FOLLOW bit the existing name's final symbolic link is resolved and the new
* name is given to what it names (the linkat(AT_SYMLINK_FOLLOW) posture). The new
* name is never followed under either. */
#define TAIRIX_LINK_FLAG_FOLLOW 0x1u

/* fs_rename() flag bits (uint32_t). Every undefined bit is reserved and rejected
* with TAIRIX_E_OUT_OF_RANGE. 0 is POSIX rename(): an existing destination is
* replaced. With the NO_REPLACE bit the move is refused with
* TAIRIX_E_ALREADY_EXISTS when the destination names any entry but the source's
* own, decided under the volume's lock (the renameat2(RENAME_NOREPLACE) posture).
* With EXPECT_NODE the source moves only while it names the node the
* tairix_node_expect_t at `expect` names, else the call fails with
* TAIRIX_E_STALE; `expect` is NULL exactly when EXPECT_NODE is clear. NONBLOCK
* starts the break of a lease in the way and fails TAIRIX_E_WOULD_BLOCK
* rather than wait. */
#define TAIRIX_RENAME_FLAG_NO_REPLACE 0x1u
#define TAIRIX_RENAME_FLAG_EXPECT_NODE 0x2u
#define TAIRIX_RENAME_FLAG_NONBLOCK 0x4u

/* One name of fs_rename() or fs_link(): `len` bytes of path at the address
* `path`, resolved from `dirfd` as fs_open() resolves a path. A length outside
* 1..=TAIRIX_FS_PATH_MAX is rejected with TAIRIX_E_LENGTH_OUT_OF_RANGE and a
* zero address with TAIRIX_E_BAD_ALIGNMENT. Encoded little-endian. */
#define TAIRIX_PATH_AT_LEN 16u
typedef struct tairix_path_at {
    uint32_t dirfd;
    uint32_t len;
    uint64_t path;
} tairix_path_at_t;

/* What fs_unlink() and fs_rename() expect of the node they act on, every field
* as fs_stat() reports it, the node's volume and its number there first. An
* expectation of the node alone sets `volume` and `node` and leaves every
* other field 0, else the call is rejected with TAIRIX_E_OUT_OF_RANGE; a
* stamp's nanoseconds at or above one second are rejected with
* TAIRIX_E_TIMESTAMP_OUT_OF_RANGE. Encoded little-endian. */
#define TAIRIX_NODE_EXPECT_LEN 64u
typedef struct tairix_node_expect {
    uint8_t volume[16];
    uint64_t node;
    uint64_t content_gen;
    uint64_t size;
    int64_t modified_secs;
    int64_t changed_secs;
    uint32_t modified_nanos;
    uint32_t changed_nanos;
} tairix_node_expect_t;

/* fs_set_times() record: how each of a node's access and modification times
* changes. TAIRIX_STAMP_KEEP leaves it, TAIRIX_STAMP_NOW stamps the wall
* clock and TAIRIX_STAMP_AT sets the instant beside it, which is zero for the
* other two. TAIRIX_TIMES_NEAREST in `flags` holds an instant the volume cannot keep
* as the nearest it can, rather than failing with
* TAIRIX_E_TIMESTAMP_OUT_OF_RANGE. `reserved` is zero. Encoded
* little-endian. */
#define TAIRIX_TIMES_CHANGE_LEN 40u
#define TAIRIX_STAMP_KEEP 0u
#define TAIRIX_STAMP_NOW 1u
#define TAIRIX_STAMP_AT 2u
#define TAIRIX_TIMES_NEAREST 0x1u
typedef struct tairix_times_change {
    int64_t accessed_secs;
    int64_t modified_secs;
    uint32_t accessed_nanos;
    uint32_t modified_nanos;
    uint32_t accessed_how;
    uint32_t modified_how;
    uint32_t flags;
    uint32_t reserved;
} tairix_times_change_t;
/* fs_set_times() answers: every instant kept as given, or at least one as
* the nearest the volume holds. */
#define TAIRIX_TIMES_KEPT_EXACTLY 0u
#define TAIRIX_TIMES_KEPT_NEAREST 1u

/* fs_realpath() mode (uint32_t). The three readings are alternatives, so this is
* one value rather than bits, and any other value is rejected with
* TAIRIX_E_OUT_OF_RANGE. EXISTING requires every component to exist, FINAL lets
* the last one be absent, and MISSING lets any of them be. All three resolve
* identically otherwise. */
#define TAIRIX_REALPATH_MODE_EXISTING 0u
#define TAIRIX_REALPATH_MODE_FINAL 1u
#define TAIRIX_REALPATH_MODE_MISSING 2u

/* fs_seek_region() region kind (uint32_t): DATA finds the next byte the volume
* stores, HOLE the next byte of a hole; a file's end always begins one. Any
* other value is rejected with TAIRIX_E_OUT_OF_RANGE. */
#define TAIRIX_SEEK_REGION_DATA 0u
#define TAIRIX_SEEK_REGION_HOLE 1u

/* Permission-bit mask of the `mode` argument (uint32_t) fs_set_mode(),
* fs_open() and fs_mkdir() take: the owner/group/other rwx triads plus the
* setuid/setgid/sticky bits. A mode carrying any higher bit (a file-type bit,
* say) is rejected with TAIRIX_E_OUT_OF_RANGE, never silently masked. A create
* is born with its mode less the caller's file mode creation mask, and
* fs_open() rejects a non-zero mode without TAIRIX_OPEN_FLAG_CREATE. */
#define TAIRIX_FS_MODE_MASK 0xfffu

/* fs_set_owner() owner or group (uint32_t) that leaves that field as it is. */
#define TAIRIX_FS_OWNER_UNCHANGED 0xffffffffu

/* fs_umask() mask (uint32_t): the permission bits the caller's creates
* withhold, at most TAIRIX_FS_UMASK_BITS, or TAIRIX_FS_UMASK_QUERY to read the
* mask without changing it; any other value is rejected with
* TAIRIX_E_OUT_OF_RANGE. The call returns the mask held before. */
#define TAIRIX_FS_UMASK_BITS 0x1ffu
#define TAIRIX_FS_UMASK_QUERY 0xffffffffu

/* fs_attr_*() bounds: an extended-attribute key (a `namespace.rest`
* lib/fsmeta-grammar key) carries 1..=TAIRIX_FS_ATTR_KEY_MAX bytes, and a value
* at most TAIRIX_FS_ATTR_VALUE_MAX opaque bytes; a call outside either bound is
* rejected with TAIRIX_E_LENGTH_OUT_OF_RANGE before any copy. An absent
* attribute reads as TAIRIX_E_NO_DATA (a value may be empty, so absence is
* never an empty read), and a mount whose on-disk format stores no
* attributes answers every fs_attr_*() call with TAIRIX_E_NOT_SUPPORTED. */
#define TAIRIX_FS_ATTR_KEY_MAX 255u
#define TAIRIX_FS_ATTR_VALUE_MAX 3072u

/* spawn() attach block: the child's credential, base console, and one wire per
* standard descriptor (fd 0..3). Pass NULL/0 for full inherit. Every wire kind
* other than the values below (including 0) is reserved and refused; a HANDLE
* wire names a descriptor of the CALLER'S OWN open table (a file, resource, or
* pipe end), owner-checked kernel-side before any child state exists. */
#define TAIRIX_SPAWN_ATTACH_VERSION 7u
#define TAIRIX_SPAWN_ATTACH_LEN 296u
/* Attach-block flags. SANDBOX starts the child as a minimum-capability
* parser sandbox: empty capability set, closed syscall allow-list, and
* every wire must be CLOSED or HANDLE (nothing ambient flows in). A
* sandbox child is private to its spawner: only a wait naming its pid
* reaps it, never a wait for any child. FOREGROUND hands the child the
* terminal behind the spawner's stdin before it can run, as
* tairix_sys_console_foreground would after the spawn; it needs the
* same authority, and is refused beside SANDBOX. DRAWING marks a
* SANDBOX handed a share as the drawing sandbox, which runs a
* screensaver and nothing else. SEAT gives the login session the child
* founds the seat named in seat, so every process of it and nobody else
* may take it with tairix_sys_display_acquire; it needs
* TAIRIX_CAP_SEAT_ADMIN, a named target_uid and a NEW session. Any
* reserved flag bit is refused. */
#define TAIRIX_SPAWN_FLAG_SANDBOX 1u
#define TAIRIX_SPAWN_FLAG_FOREGROUND 2u
#define TAIRIX_SPAWN_FLAG_DRAWING 4u
#define TAIRIX_SPAWN_FLAG_SEAT 8u
#define TAIRIX_FD_WIRE_INHERIT 1u
#define TAIRIX_FD_WIRE_INHERIT_SLOT 2u
#define TAIRIX_FD_WIRE_CLOSED 3u
#define TAIRIX_FD_WIRE_HANDLE 4u
/* Session selector: which session the child belongs to. A session ends,
* with every session nested in it, when the process it is anchored at
* dies. INHERIT: the caller's own session. NEW: a new session anchored at
* the child, nested in the one anchored at the caller. ANCHORED: the
* session anchored at the caller. JOIN: the session of the live process
* instance in session_instance, which must lie within the caller's own.
* Every other kind (including 0), a non-zero session_reserved, an
* instance on any kind but JOIN, and a JOIN naming the all-zero instance
* are refused. A parser-sandbox spawn must be ANCHORED. */
#define TAIRIX_SPAWN_SESSION_INHERIT 1u
#define TAIRIX_SPAWN_SESSION_NEW 2u
#define TAIRIX_SPAWN_SESSION_ANCHORED 3u
#define TAIRIX_SPAWN_SESSION_JOIN 4u
/* Lowered limits: bit k of limits_mask lowers the child's limit of
* TAIRIX_LIMIT_KIND k to limits[k], intersected with what it inherits, so a
* spawn can narrow its child but never widen it. A bit at or past
* TAIRIX_LIMIT_KIND_COUNT, a non-zero limits_reserved, a byte under a clear
* bit, and a limit whose soft bound exceeds its hard one are refused. A
* SANDBOX spawn must lower ADDRESS_SPACE_BYTES and THREADS to finite hard
* bounds. */
/* Spawn share: a SANDBOX spawn naming a non-zero share is handed the
* shared region of that id the caller holds a live grant for, which the
* child maps once with tairix_sys_share_map: the region it writes its
* output into, or a DRAWING one's frame. A share on any other spawn is
* refused. */
/* Given seat: the seat the SEAT flag gives; zero, the boot seat's own id,
* without the flag. */
/* Working directory: a tairix_path_at_t naming the directory the child
* starts in, resolved as the child from where the path starts for the
* caller and refused with the resolution's error when the child may not
* search it; all zero shares the caller's. A SANDBOX spawn names none. */
typedef struct tairix_fd_wire {
    uint32_t kind;
    uint32_t value;
} tairix_fd_wire_t;
typedef struct tairix_spawn_attach {
    uint32_t version;
    uint32_t target_uid;
    uint64_t console;
    uint64_t flags;
    tairix_fd_wire_t wires[4];
    uint32_t session;
    uint32_t session_reserved;
    uint8_t session_instance[16];
    uint32_t limits_mask;
    uint32_t limits_reserved;
    tairix_resource_limit_t limits[11];
    uint64_t share;
    uint64_t seat;
    tairix_path_at_t working_directory;
} tairix_spawn_attach_t;

/* The frame image_attach() and fsserve_attach() take: a tairix_attach_head_t,
* name_len bytes of the catalog name, then target_len bytes of the directory
* the volume is also bound at, and nothing after. An image attach's version
* is TAIRIX_IMAGE_ATTACH_VERSION and a network attach's TAIRIX_FSSERVE_VERSION;
* an attach with no name is named by the kernel. `presentation` is a
* TAIRIX_PRESENTATION_*, and uid, gid, dir_mode and file_mode are zero but
* for EXPLICIT. A network attach may set TAIRIX_ATTACH_FLAG_READ_ONLY and
* has `own` zero. An image attach may set READ_ONLY or
* TAIRIX_IMAGE_ATTACH_FLAG_WRITABLE, not both, and
* TAIRIX_IMAGE_ATTACH_FLAG_EXPECTS, which makes `own` a set of
* 1u << TAIRIX_VOLUME_FS_* bits naming the filesystems the file must hold one
* of; without it `own` is zero. `pad` is zero. TAIRIX_IMAGE_ATTACH_FLAG_ADOPT
* takes up a volume of the file attached already, one as writable as the
* attach asks, for the caller's login session too. Anything else is
* refused. image_attach()'s last argument is a descriptor of the directory
* holding the image, or TAIRIX_IMAGE_NO_DIRECTORY. */
#define TAIRIX_IMAGE_ATTACH_VERSION 1u
#define TAIRIX_IMAGE_NO_DIRECTORY 0xffffffffu
#define TAIRIX_FSSERVE_VERSION 1u
#define TAIRIX_ATTACH_HEAD_LEN 24u
#define TAIRIX_IMAGE_ATTACH_MAX 375u
#define TAIRIX_NETWORK_ATTACH_MAX 120u
#define TAIRIX_VOLUME_NAME_MAX 32u
#define TAIRIX_PRESENTATION_PRIVATE ((uint8_t)1u)
#define TAIRIX_PRESENTATION_SHARED ((uint8_t)2u)
#define TAIRIX_PRESENTATION_EXPLICIT ((uint8_t)3u)
#define TAIRIX_ATTACH_FLAG_READ_ONLY ((uint8_t)0x1u)
#define TAIRIX_IMAGE_ATTACH_FLAG_EXPECTS ((uint8_t)0x2u)
#define TAIRIX_IMAGE_ATTACH_FLAG_WRITABLE ((uint8_t)0x4u)
#define TAIRIX_IMAGE_ATTACH_FLAG_ADOPT ((uint8_t)0x8u)
#define TAIRIX_VOLUME_FS_ARXFS ((uint8_t)0u)
#define TAIRIX_VOLUME_FS_EXT4 ((uint8_t)1u)
#define TAIRIX_VOLUME_FS_FAT32 ((uint8_t)2u)
#define TAIRIX_VOLUME_FS_ISO9660 ((uint8_t)3u)
#define TAIRIX_VOLUME_FS_UDF ((uint8_t)4u)
#define TAIRIX_VOLUME_FS_ADFS ((uint8_t)5u)
#define TAIRIX_VOLUME_FS_AFFS ((uint8_t)6u)
#define TAIRIX_VOLUME_FS_ZIP ((uint8_t)7u)
#define TAIRIX_VOLUME_FS_TAR ((uint8_t)8u)
#define TAIRIX_VOLUME_FS_GZIP ((uint8_t)9u)
#define TAIRIX_VOLUME_FS_BZIP2 ((uint8_t)10u)
#define TAIRIX_VOLUME_FS_SPARK ((uint8_t)11u)
#define TAIRIX_VOLUME_FS_ARCFS ((uint8_t)12u)
#define TAIRIX_VOLUME_FS_RAR ((uint8_t)13u)
#define TAIRIX_VOLUME_FS_DFS ((uint8_t)14u)
#define TAIRIX_VOLUME_FS_SQUASH ((uint8_t)15u)
typedef struct tairix_attach_head {
    uint16_t version;
    uint8_t presentation;
    uint8_t flags;
    uint32_t uid;
    uint32_t gid;
    uint16_t dir_mode;
    uint16_t file_mode;
    uint8_t name_len;
    uint8_t pad;
    uint16_t target_len;
    uint32_t own;
} tairix_attach_head_t;

/* What an attach answers: the volume's identity, which a detach names, and
* the name it took in /Storage, valid for name_len bytes; `flags` holds
* TAIRIX_ATTACH_REPLY_FLAG_READ_ONLY for a volume that takes no writes.
* fsserve_attach() and image_attach() each write one within a
* tairix_attach_outcome_t whose `outcome` is a TAIRIX_ATTACH_OUTCOME_*, or
* from image_attach() alone a TAIRIX_IMAGE_ATTACH_OUTCOME_*: a REFUSED one
* names a TAIRIX_IMAGE_REFUSAL_*, a TARGET_REFUSED one in `refused_errno` the
* TAIRIX_E_* the directory the volume was also to be shown at refused it
* with, and a NAME_REFUSED one there the TAIRIX_E_* the name asked for it
* was refused with, each leaving `volume` zero and nothing attached, though
* a volume a TARGET_REFUSED image attach mounted first stays until the
* system takes it out where the caller was being killed or the volume was
* in use, a retry being refused TAIRIX_E_BUSY until then, and a refused
* network attach leaves its offer to be attached again; every field an
* outcome does not name is zero. */
#define TAIRIX_ATTACH_REPLY_LEN 56u
#define TAIRIX_ATTACH_REPLY_FLAG_READ_ONLY ((uint8_t)0x1u)
#define TAIRIX_ATTACH_OUTCOME_LEN 64u
#define TAIRIX_ATTACH_OUTCOME_ATTACHED ((uint8_t)1u)
#define TAIRIX_IMAGE_ATTACH_OUTCOME_ALREADY_ATTACHED ((uint8_t)2u)
#define TAIRIX_IMAGE_ATTACH_OUTCOME_REFUSED ((uint8_t)3u)
#define TAIRIX_ATTACH_OUTCOME_TARGET_REFUSED ((uint8_t)4u)
#define TAIRIX_ATTACH_OUTCOME_NAME_REFUSED ((uint8_t)5u)
#define TAIRIX_IMAGE_REFUSAL_UNRECOGNISED ((uint8_t)1u)
#define TAIRIX_IMAGE_REFUSAL_NOT_EXPECTED ((uint8_t)2u)
#define TAIRIX_IMAGE_REFUSAL_RAID_MEMBER ((uint8_t)3u)
#define TAIRIX_IMAGE_REFUSAL_PARTITIONED ((uint8_t)4u)
#define TAIRIX_IMAGE_REFUSAL_RECORDS_OWNERS ((uint8_t)5u)
#define TAIRIX_IMAGE_REFUSAL_DAMAGED ((uint8_t)6u)
#define TAIRIX_IMAGE_REFUSAL_UNSUPPORTED_VARIANT ((uint8_t)7u)
#define TAIRIX_IMAGE_REFUSAL_UNREADABLE ((uint8_t)8u)
typedef struct tairix_attach_reply {
    uint8_t volume_id[16];
    uint8_t name_len;
    uint8_t flags;
    uint8_t reserved0[6];
    uint8_t name[32];
} tairix_attach_reply_t;
typedef struct tairix_attach_outcome {
    uint8_t outcome;
    uint8_t refusal;
    uint8_t reserved0[2];
    int32_t refused_errno;
    tairix_attach_reply_t volume;
} tairix_attach_outcome_t;

/* The frame volume_detach() takes: the 16-byte identity an attach
 * reply names, then one TAIRIX_VOLUME_DETACH_* mode byte. LOST forces a
 * volume recorded lost and is PLAIN for any other; IDLE is PLAIN, but a
 * volume still in use is left as it is, answered TAIRIX_VOLUME_LEFT_IN_USE
 * where PLAIN refuses it. */
#define TAIRIX_VOLUME_DETACH_LEN 17u
#define TAIRIX_VOLUME_LEFT_IN_USE 1u
#define TAIRIX_VOLUME_DETACH_PLAIN ((uint8_t)0u)
#define TAIRIX_VOLUME_DETACH_FORCE ((uint8_t)1u)
#define TAIRIX_VOLUME_DETACH_LOST ((uint8_t)2u)
#define TAIRIX_VOLUME_DETACH_IDLE ((uint8_t)3u)

/* The frame volume_retitle() takes: the 16-byte key a mount record
 * names, one length byte, then that many bytes of UTF-8 with no control
 * character, at most TAIRIX_VOLUME_TITLE_MAX; none clears it. */
#define TAIRIX_VOLUME_RETITLE_MAX_LEN 269u

/* The frame volume_replay() takes: the 16-byte key a mount record
 * awaiting an answer names, then one TAIRIX_VOLUME_REPLAY_* byte. The mount
 * authority answers for any such volume, the process holding the seat for
 * a removable one. */
#define TAIRIX_VOLUME_REPLAY_LEN 17u
#define TAIRIX_VOLUME_REPLAY_WRITE ((uint8_t)1u)
#define TAIRIX_VOLUME_REPLAY_DISCARD ((uint8_t)2u)

/* fs_readdir() reads a directory a batch at a time from the open description's
* position: whole records of at most TAIRIX_READDIR_BATCH_MAX bytes per call,
* 0 at the end. `from` is NEXT, or START to restart the listing. */
#define TAIRIX_READDIR_BATCH_MAX 65536u
#define TAIRIX_READDIR_FROM_NEXT 0u
#define TAIRIX_READDIR_FROM_START 1u

/* fs_watch() / fs_watch_read(). A watch is armed with a latency of at most
* TAIRIX_DIR_WATCH_LATENCY_MAX_NS and drained into a buffer of at least
* TAIRIX_DIR_CHANGE_BATCH_MIN_BUFFER bytes. A batch is a header of
* TAIRIX_DIR_CHANGE_BATCH_HEADER_LEN bytes - status, flags, two zero bytes, a
* little-endian uint32_t record count - then that many records: a PRESENT tag
* and one fs_readdir() record (TAIRIX_DIR_ENTRY_HEADER_LEN bytes and the name),
* an ARRIVED tag and one such record for a name made, linked or renamed into
* the directory since the last drain, or an ABSENT tag, a little-endian
* uint16_t name length and the name. RESCAN asks for an fs_readdir() of the
* whole directory; GONE ends the watch. */
#define TAIRIX_DIR_WATCH_LATENCY_MAX_NS 60000000000ull
#define TAIRIX_DIR_CHANGE_BATCH_HEADER_LEN 8u
#define TAIRIX_DIR_CHANGE_BATCH_MIN_BUFFER 332u
#define TAIRIX_DIR_CHANGE_BATCH_FLAG_MORE 0x1u
#define TAIRIX_DIR_WATCH_STATUS_CHANGES 0u
#define TAIRIX_DIR_WATCH_STATUS_RESCAN 1u
#define TAIRIX_DIR_WATCH_STATUS_GONE 2u
#define TAIRIX_DIR_CHANGE_PRESENT 0u
#define TAIRIX_DIR_CHANGE_ABSENT 1u
#define TAIRIX_DIR_CHANGE_ARRIVED 2u
#define TAIRIX_DIR_ENTRY_HEADER_LEN 68u

/* fd_grant() write_ceiling that passes on the grantor's own reach: unbounded
* for a file it opened itself, what it was handed for one it was delegated.
* A writable file refuses a zero ceiling, so its reach is always asked for:
* a stated bound, or this. A pipe end has no extent and takes zero. */
#define TAIRIX_GRANT_EXTENT_INHERIT ((uint64_t)0xffffffffffffffffull)
/* fd_grant() flag that delegates only a regular file: a pipe end, a link
* or anything else no document is fails with TAIRIX_E_OUT_OF_RANGE. */
#define TAIRIX_GRANT_FILE_ONLY ((uint64_t)0x1ull)
/* fd_grant() flag that delegates a directory as a capability to what lies
* beneath it: every path named through it stays beneath and acts as the
* grantor. A zero ceiling changes nothing there; any other bounds each file
* written. Anything but a directory fails with TAIRIX_E_OUT_OF_RANGE. */
#define TAIRIX_GRANT_SUBTREE ((uint64_t)0x2ull)

/* shm_create_dma() access: what the device may do to the region. A region
* the device may only read needs a unit translating it, and is refused
* TAIRIX_E_NOT_SUPPORTED otherwise; any other value TAIRIX_E_OUT_OF_RANGE. */
#define TAIRIX_DMA_ACCESS_READ 1u
#define TAIRIX_DMA_ACCESS_READ_WRITE 3u
/* shm_create_dma() caching: how every process that maps the region reaches it,
* where the device snoops no cache. Coherent, past the caches; settled, through
* them, each side seeing what the other wrote once shm_sync() settled it. Any
* other value is refused TAIRIX_E_OUT_OF_RANGE. */
#define TAIRIX_DMA_CACHING_COHERENT 0u
#define TAIRIX_DMA_CACHING_SETTLED 1u

/* shm_grant() and shm_grant_to() terms (uint32_t): what the recipient may do
* with the region. OPEN maps it, and passes it on on any terms; LENT maps it
* nowhere, and passes it on as DEVICE alone; DEVICE maps it into a device whose
* traffic is translated, and passes it to nobody. A caller passes on no more
* than it holds; any other value is refused TAIRIX_E_OUT_OF_RANGE. */
#define TAIRIX_SHARE_TERMS_OPEN 0u
#define TAIRIX_SHARE_TERMS_LENT 1u
#define TAIRIX_SHARE_TERMS_DEVICE 2u

/* call_reap() ticket that names no call: reaping it takes nothing and
* answers whether the endpoint can still answer (-BrokenPipe once gone). */
#define TAIRIX_CALL_TICKET_NONE ((uint64_t)0xffffffffffffffffull)

/* fs_lock() / fs_lock_query() — advisory byte-range locks (AGENTS.md sec.9).
* A lock is owned by the OPEN FILE DESCRIPTION behind the descriptor, not by
* the process: a duplicated or spawn-inherited descriptor shares it, a second
* open of the same file is a separate owner that conflicts, and the lock
* releases when the last descriptor on the description closes — which a
* process exit does for all of them, so no stale lock survives a crash.
* Locks are ADVISORY: they coordinate participants who opt in and confer no
* access. Access control remains the file's owner/mode/ACL. Acquisition needs
* TAIRIX_CAP_FS_ACCESS, read access for a shared lock and write access for an
* exclusive one. */
#define TAIRIX_LOCK_MODE_SHARED 0u
#define TAIRIX_LOCK_MODE_EXCLUSIVE 1u
#define TAIRIX_LOCK_MODE_UNLOCK 2u
/* Behaviour flags (uint32_t). Every undefined bit is reserved and rejected
* with TAIRIX_E_OUT_OF_RANGE. NONBLOCK reports TAIRIX_E_WOULD_BLOCK instead of
* waiting. */
#define TAIRIX_LOCK_FLAG_NONBLOCK 0x1u
/* A `len` of TAIRIX_LOCK_LEN_TO_END runs from `start` to the end of the
* address space, so a lock over a growing file needs no relocking. A
* `timeout_ns` of TAIRIX_NO_TIMEOUT_NS waits indefinitely. */
#define TAIRIX_LOCK_LEN_TO_END 0ull
/* The record fs_lock_query() writes: the first lock that would block the
* request. Writing 0 bytes is the answer "the request would be granted", not
* an error. `pid` is the process whose request established the record. The
* report names holders only and reserves nothing. */
#define TAIRIX_LOCK_CONFLICT_LEN 32u
typedef struct tairix_lock_conflict {
	uint32_t mode;      /* TAIRIX_LOCK_MODE_SHARED or _EXCLUSIVE */
	uint32_t reserved;  /* zero */
	uint64_t start;
	uint64_t len;       /* TAIRIX_LOCK_LEN_TO_END when unbounded */
	uint64_t pid;
} tairix_lock_conflict_t;

/* fs_lease() / fs_lease_query() — leases on open files (plans/LEASES.md).
* A lease is held by the OPEN FILE DESCRIPTION behind the descriptor, on a
* regular file the identity it acts as owns. READ caches reads, WRITE (with
* READ) writes too, HANDLE (with READ) the open itself. Another process's
* open, a truncation, or an unlink or rename the lease leaves no room for
* waits until the holder lowers it, at most TAIRIX_LEASE_BREAK_NS, after
* which the kernel lowers it; the holder learns of the break through a wait
* set's LeaseBreak member, and acknowledges it with fs_lease() even once
* the kernel has lowered it (breaking_to then equals held). */
#define TAIRIX_LEASE_READ 1u
#define TAIRIX_LEASE_WRITE 2u
#define TAIRIX_LEASE_HANDLE 4u
#define TAIRIX_LEASE_BREAK_NS 35000000000ull
#define TAIRIX_LEASE_STATUS_BREAKING 1u
#define TAIRIX_LEASE_STATUS_LEN 12u
typedef struct tairix_lease_status {
	uint32_t held;         /* TAIRIX_LEASE_* bits held */
	uint32_t flags;        /* TAIRIX_LEASE_STATUS_BREAKING while a break waits */
	uint32_t breaking_to;  /* the level the pending break asks for */
} tairix_lease_status_t;
/* One record of fs_lease_breaks(): a descriptor whose lease has a break pending. */
#define TAIRIX_LEASE_BREAK_RECORD_LEN 16u
typedef struct tairix_lease_break_record {
	uint32_t fd;
	tairix_lease_status_t status;
} tairix_lease_break_record_t;
/* The id of a LeaseRoom wait-set member: room on the regular file `fd` names,
* every other process's lease on it within the TAIRIX_LEASE_* level `within`.
* A caller refused TAIRIX_E_WOULD_BLOCK for a lease waits on it, then asks
* again; at most TAIRIX_LEASE_BREAK_NS after the refusal the operation asked
* again lowers whatever is still in its way. */
#define TAIRIX_LEASE_ROOM_ID(fd, within) \
	((uint64_t)(uint32_t)(fd) | ((uint64_t)(uint32_t)(within) << 32))

/* signal() control signals (the `signal` argument, uint32_t). 0 is reserved and
* never valid; a value outside this set is rejected with TAIRIX_E_OUT_OF_RANGE. */
#define TAIRIX_SIGNAL_CONTINUE 1u
#define TAIRIX_SIGNAL_TERMINATE 2u
#define TAIRIX_SIGNAL_KILL 3u
#define TAIRIX_SIGNAL_INTERRUPT 4u
#define TAIRIX_SIGNAL_STOP 5u

/* signal_intake() operations (the `op` argument, uint32_t). A value outside
* this set is rejected with TAIRIX_E_OUT_OF_RANGE. With the intake enabled, a
* pending observed signal is waited on through a wait-set member of kind
* TAIRIX_WAIT_SOURCE_SIGNAL (id 0) and drained with the take operation, which
* returns the drained TAIRIX_SIGNAL_* discriminant. TAIRIX_SIGNAL_KILL is never
* observable; a second termination request while one is pending undrained
* escalates to the default terminate path. */
#define TAIRIX_SIGNAL_INTAKE_OP_ENABLE 0u
#define TAIRIX_SIGNAL_INTAKE_OP_DISABLE 1u
#define TAIRIX_SIGNAL_INTAKE_OP_TAKE 2u

/* peer_watch() operations (the `op` argument, uint32_t). A watched process
* instance's exit is waited on through a wait-set member of kind
* TAIRIX_WAIT_SOURCE_PEER_EXIT (id 0) and taken, oldest first, with the take
* operation. Watching an instance that has already exited is refused with
* TAIRIX_E_NOT_FOUND, so no exit is ever missed. */
#define TAIRIX_PEER_WATCH_OP_WATCH 0u
#define TAIRIX_PEER_WATCH_OP_UNWATCH 1u
#define TAIRIX_PEER_WATCH_OP_TAKE 2u

/* sched_set_priority() service levels (the `priority` argument, uint32_t),
* also carried in tairix_process_record.priority. 0 is reserved and never
* valid; a value outside this set is rejected with TAIRIX_E_OUT_OF_RANGE.
* The target rule mirrors signal(): an own child, else a process of the
* caller's own principal, else TAIRIX_CAP_PROC_CONTROL. Raising the level
* (toward HIGH) always requires TAIRIX_CAP_PROC_CONTROL. */
#define TAIRIX_SCHED_PRIORITY_HIGH 1u
#define TAIRIX_SCHED_PRIORITY_NORMAL 2u
#define TAIRIX_SCHED_PRIORITY_LOW 3u

/* system_power() transitions (the `action` argument, uint32_t). 0 is reserved
* and never valid; a value outside this set is rejected with
* TAIRIX_E_OUT_OF_RANGE. The call requires TAIRIX_CAP_SYSTEM_POWER, flushes
* every mounted volume first (a volume that will not flush abandons the
* transition and returns its error), and returns only when the transition
* was refused: TAIRIX_E_NOT_SUPPORTED on a port with no such primitive. */
#define TAIRIX_POWER_ACTION_POWER_OFF 1u
#define TAIRIX_POWER_ACTION_RESTART 2u

/* waitset_ctl() operations (the `op` argument, uint32_t) and member source
* kinds (the `kind` argument, uint32_t). A value outside either set is
* rejected with TAIRIX_E_OUT_OF_RANGE; every member is owner-checked against the
* calling task when it is added. */
#define TAIRIX_WAITSET_OP_ADD 0u
#define TAIRIX_WAITSET_OP_DEL 1u
#define TAIRIX_WAIT_SOURCE_ENDPOINT 0u
#define TAIRIX_WAIT_SOURCE_IRQ 1u
#define TAIRIX_WAIT_SOURCE_CHILD 2u
#define TAIRIX_WAIT_SOURCE_SEAT_INPUT 3u
#define TAIRIX_WAIT_SOURCE_PORT 4u
#define TAIRIX_WAIT_SOURCE_STREAM 5u
#define TAIRIX_WAIT_SOURCE_SIGNAL 6u
#define TAIRIX_WAIT_SOURCE_FILE 7u
#define TAIRIX_WAIT_SOURCE_CALL_REPLY 8u
#define TAIRIX_WAIT_SOURCE_SYSTEM_NOTICE 9u
#define TAIRIX_WAIT_SOURCE_PORT_ROOM 10u
#define TAIRIX_WAIT_SOURCE_STREAM_ROOM 11u
#define TAIRIX_WAIT_SOURCE_PEER_EXIT 12u
#define TAIRIX_WAIT_SOURCE_DIR_WATCH 13u
#define TAIRIX_WAIT_SOURCE_FOREGROUND 14u
#define TAIRIX_WAIT_SOURCE_HARDWARE_TREE 15u
#define TAIRIX_WAIT_SOURCE_CONSOLE_DAMAGE 16u
#define TAIRIX_WAIT_SOURCE_LEASE_BREAK 17u
#define TAIRIX_WAIT_SOURCE_LEASE_ROOM 18u
/* waitset_wait() child-member id that observes any child. */
#define TAIRIX_WAITSET_CHILD_ANY ((uint64_t)0xffffffffffffffffull)

/* System notice topics (the `topic` argument of notice_read() and
* notice_publish(), uint32_t) and each topic's exact payload length. A topic
* outside the set, or a length that is not the topic's own, is rejected with
* TAIRIX_E_OUT_OF_RANGE / TAIRIX_E_LENGTH_OUT_OF_RANGE. Publishing is
* authorised per topic: the desktop topic admits only the holder of a seat's
* live display lease, the audio topics only the process bound to the audio
* service's endpoint, the network topic only the one bound to the network
* stack's, and every kernel-owned topic admits nobody. */
#define TAIRIX_NOTICE_PAYLOAD_MAX 200u
#define TAIRIX_NOTICE_TOPIC_DESKTOP 0u
#define TAIRIX_NOTICE_PAYLOAD_LEN_DESKTOP 200u
#define TAIRIX_NOTICE_TOPIC_MOUNTS 1u
#define TAIRIX_NOTICE_PAYLOAD_LEN_MOUNTS 0u
#define TAIRIX_NOTICE_TOPIC_MEMORY_PRESSURE 2u
#define TAIRIX_NOTICE_PAYLOAD_LEN_MEMORY_PRESSURE 1u
#define TAIRIX_NOTICE_TOPIC_DISPLAY_LEASE 3u
#define TAIRIX_NOTICE_PAYLOAD_LEN_DISPLAY_LEASE 24u
#define TAIRIX_NOTICE_TOPIC_AUDIO_CAPTURE 4u
#define TAIRIX_NOTICE_PAYLOAD_LEN_AUDIO_CAPTURE 4u
#define TAIRIX_NOTICE_TOPIC_AUDIO_DEVICES 5u
#define TAIRIX_NOTICE_PAYLOAD_LEN_AUDIO_DEVICES 8u
#define TAIRIX_NOTICE_TOPIC_NETWORK 6u
#define TAIRIX_NOTICE_PAYLOAD_LEN_NETWORK 8u
#define TAIRIX_NOTICE_TOPIC_DISPLAY_OUTPUT 7u
#define TAIRIX_NOTICE_PAYLOAD_LEN_DISPLAY_OUTPUT 8u
#define TAIRIX_NOTICE_TOPIC_CUE_AUTHORITY 8u
#define TAIRIX_NOTICE_PAYLOAD_LEN_CUE_AUTHORITY 16u
#define TAIRIX_NOTICE_TOPIC_CONFIGURATION 9u
#define TAIRIX_NOTICE_PAYLOAD_LEN_CONFIGURATION 8u
#define TAIRIX_NOTICE_TOPIC_SERVICES 10u
#define TAIRIX_NOTICE_PAYLOAD_LEN_SERVICES 8u
#define TAIRIX_NOTICE_TOPIC_WIRELESS 11u
#define TAIRIX_NOTICE_PAYLOAD_LEN_WIRELESS 24u

/* latency_watch() — declare the calling thread's interactive frame budget in
* nanoseconds. Returns the budget actually armed: the value clamped up to
* TAIRIX_LATENCY_MIN_BUDGET_NS, or 0 on an image that compiles the diagnostics
* out. Zero is an answer, not a failure. TAIRIX_LATENCY_BUDGET_DISARM disarms
* the watch. Requires no capability. */
#define TAIRIX_LATENCY_DEFAULT_BUDGET_NS 250000000ull
#define TAIRIX_LATENCY_MIN_BUDGET_NS 1000000ull
#define TAIRIX_LATENCY_BUDGET_DISARM 0ull

/* cpufreq_bind() — take the machine's CPU frequency mechanism role, declaring
* the operating range this driver can deliver. Requires TAIRIX_CAP_CPUFREQ, and
* is refused with TAIRIX_E_ALREADY_EXISTS when a mechanism is already bound: the
* machine has one clock policy. The kernel re-validates the range and refuses one
* no governor could pick from. The binding is released when the holding process
* ends, so a replacement needs no explicit unbind. */
#define TAIRIX_CPU_FREQ_LIMITS_LEN 24u
typedef struct tairix_cpu_freq_limits {
	uint64_t min_hz;
	uint64_t max_hz;
	uint64_t step_hz;  /* granularity the governor quantises a target to */
} tairix_cpu_freq_limits_t;
/* cpufreq_wait() — block until the governor's target differs from `last_seq`,
* then read it back. Pass 0 on the first call to be answered at once. There is no
* timeout: the kernel wakes the waiter both on a demand change and at the point
* its own decay would next move the rate. Wait on `seq` rather than on the rate:
* a mechanism does not get to apply exactly what it was asked for (firmware
* clamps and rounds), so "block until the target equals what I applied" would
* spin forever. */
#define TAIRIX_CPU_FREQ_TARGET_LEN 16u
typedef struct tairix_cpu_freq_target {
	uint64_t seq;        /* advances on every real change of target_hz */
	uint64_t target_hz;
} tairix_cpu_freq_target_t;

/* Syscall entry points, implemented by the user-space stub library. */
void tairix_sys_yield(void);
void tairix_sys_exit(int32_t a0);
int32_t tairix_sys_ipc_send(uint64_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_ipc_recv(uint64_t a0, void * a1, uintptr_t a2, void * a3);
uint32_t tairix_sys_cap_query(uint16_t a0);
int32_t tairix_sys_cap_delegate(uint64_t a0, void * a1);
int32_t tairix_sys_cap_revoke(uint64_t a0, uint16_t a1);
uint64_t tairix_sys_clock_get(void);
uint64_t tairix_sys_irq_bind(uint32_t a0);
int32_t tairix_sys_irq_wait(uint64_t a0, uint64_t a1);
uint64_t tairix_sys_random_get(void * a0, uintptr_t a1, uint32_t a2);
uint64_t tairix_sys_stream_write(uint32_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_spawn(void * a0, uintptr_t a1, void * a2, uintptr_t a3, void * a4, uintptr_t a5);
uint64_t tairix_sys_stream_read(uint32_t a0, void * a1, uintptr_t a2, uint64_t a3);
uint64_t tairix_sys_mem_map(uintptr_t a0, uint32_t a1, uint64_t a2);
int32_t tairix_sys_mem_unmap(uint64_t a0, uintptr_t a1);
uint64_t tairix_sys_wait(int64_t a0, void * a1, uint32_t a2);
int32_t tairix_sys_rlimit_get(uint32_t a0, void * a1);
int32_t tairix_sys_rlimit_set(uint32_t a0, void * a1);
uint64_t tairix_sys_users_db_read(void * a0, uintptr_t a1);
uint64_t tairix_sys_console_count(void);
int32_t tairix_sys_stream_input_mode(uint32_t a0, uint32_t a1);
uint64_t tairix_sys_key_inject(uint64_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_display_acquire(uint64_t a0);
int32_t tairix_sys_display_release(uint64_t a0, uint64_t a1);
uint64_t tairix_sys_keyboard_read(uint64_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_mmio_map(uint64_t a0, uintptr_t a1, uintptr_t a2, uint32_t a3);
uint64_t tairix_sys_dma_alloc(uint64_t a0, uintptr_t a1, uint32_t a2, void * a3);
uint64_t tairix_sys_resource_grants(void * a0, uintptr_t a1);
uint64_t tairix_sys_hw_tree_read(void * a0, uintptr_t a1);
int32_t tairix_sys_hw_tree_wait(uint64_t a0, uint64_t a1);
uint64_t tairix_sys_ipc_call(uint64_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);
int32_t tairix_sys_call_create(uint64_t a0, void * a1, void * a2, uintptr_t a3, uintptr_t a4, uintptr_t a5);
uint64_t tairix_sys_call_recv(uint64_t a0, void * a1, uintptr_t a2, void * a3, uint32_t a4);
int32_t tairix_sys_call_reply(uint64_t a0, uint64_t a1, void * a2, uintptr_t a3);
int32_t tairix_sys_users_db_wait(uint64_t a0);
int32_t tairix_sys_log_emit(void * a0, uintptr_t a1);
int32_t tairix_sys_hw_emit_node(void * a0, uintptr_t a1);
int32_t tairix_sys_hw_remove_node(uint64_t a0, uint32_t a1);
uint64_t tairix_sys_msi_alloc(void * a0, uintptr_t a1);
uint64_t tairix_sys_shm_create(uintptr_t a0, void * a1);
uint64_t tairix_sys_shm_map(uint64_t a0, void * a1);
int32_t tairix_sys_shm_unmap(uint64_t a0);
uint64_t tairix_sys_waitset_create(void);
int32_t tairix_sys_waitset_ctl(uint64_t a0, uint32_t a1, uint32_t a2, uint64_t a3, uint64_t a4);
int32_t tairix_sys_waitset_wait(uint64_t a0, uint64_t a1, void * a2);
uint64_t tairix_sys_fs_open(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, uint32_t a4);
int32_t tairix_sys_fs_close(uint32_t a0);
uint64_t tairix_sys_fs_read(uint32_t a0, uint64_t a1, void * a2, uintptr_t a3);
uint64_t tairix_sys_fs_write(uint32_t a0, uint64_t a1, void * a2, uintptr_t a3);
uint64_t tairix_sys_fs_readdir(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3);
uint64_t tairix_sys_fs_stat(uint32_t a0, void * a1, uintptr_t a2);
int32_t tairix_sys_fs_truncate(uint32_t a0, uint64_t a1);
int32_t tairix_sys_fs_sync(uint32_t a0);
int32_t tairix_sys_fs_mkdir(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3);
int32_t tairix_sys_fs_unlink(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, void * a4);
int32_t tairix_sys_dma_free(uint64_t a0, uint64_t a1);
int32_t tairix_sys_fs_rename(void * a0, void * a1, uint32_t a2, void * a3);
uint64_t tairix_sys_call_peer_origin(uint64_t a0, uint64_t a1, void * a2, uintptr_t a3);
uint64_t tairix_sys_wall_time_get(void * a0, uintptr_t a1);
int32_t tairix_sys_wall_time_set(void * a0, uintptr_t a1, uint32_t a2);
uint64_t tairix_sys_boot_id_get(void * a0, uintptr_t a1);
uint64_t tairix_sys_sysinfo_introspect(uint32_t a0, uint64_t a1, void * a2, uintptr_t a3);
uint64_t tairix_sys_terminal_size(uint32_t a0, void * a1, uintptr_t a2);
int32_t tairix_sys_signal(int64_t a0, uint32_t a1);
int32_t tairix_sys_fs_chdir(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3);
uint64_t tairix_sys_fs_getcwd(void * a0, uintptr_t a1);
uint64_t tairix_sys_resource_open(void * a0, uintptr_t a1, uint32_t a2);
uint64_t tairix_sys_self_origin(void * a0, uintptr_t a1);
uint64_t tairix_sys_users_admin(void * a0, uintptr_t a1, void * a2, uintptr_t a3);
int32_t tairix_sys_seat_switch(uint64_t a0, uint32_t a1);
int32_t tairix_sys_seat_revoke(uint64_t a0);
int32_t tairix_sys_console_foreground(uint32_t a0, int64_t a1);
int32_t tairix_sys_pipe_create(void * a0);
int32_t tairix_sys_fs_set_mode(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, uint32_t a4);
uint64_t tairix_sys_port_resolve(void * a0, uintptr_t a1);
uint64_t tairix_sys_file_map(uint32_t a0, uint64_t a1, uint64_t a2);
int32_t tairix_sys_file_unmap(uint64_t a0, uint64_t a1);
uint64_t tairix_sys_pointer_inject(uint64_t a0, void * a1, uintptr_t a2, uint64_t a3);
uint64_t tairix_sys_pointer_read(uint64_t a0, void * a1, uintptr_t a2);
int32_t tairix_sys_volume_attach(void * a0, uintptr_t a1);
int32_t tairix_sys_volume_detach(void * a0, uintptr_t a1);
uint64_t tairix_sys_shm_grant(uint64_t a0, uint64_t a1, uint32_t a2);
uint64_t tairix_sys_call_peer_seat(uint64_t a0, uint64_t a1, uint64_t a2);
uint64_t tairix_sys_fs_attr_get(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);
int32_t tairix_sys_fs_attr_set(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);
uint64_t tairix_sys_fs_attr_list(uint32_t a0, uint64_t a1, void * a2, uintptr_t a3);
int32_t tairix_sys_fs_attr_remove(uint32_t a0, void * a1, uintptr_t a2);
int32_t tairix_sys_port_bind(uint64_t a0, uintptr_t a1, uintptr_t a2);
uint64_t tairix_sys_boot_facts_get(void * a0, uintptr_t a1);
uint64_t tairix_sys_fd_grant(uint32_t a0, uint64_t a1, void * a2, uintptr_t a3, uint64_t a4);
uint64_t tairix_sys_fd_redeem(uint64_t a0);
int32_t tairix_sys_mem_pin(void);
int32_t tairix_sys_mem_unpin(void);
uint64_t tairix_sys_signal_intake(uint32_t a0);
int32_t tairix_sys_sched_set_realtime(uint32_t a0);
int32_t tairix_sys_fs_set_owner(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, uint32_t a4, uint32_t a5);
int32_t tairix_sys_pty_create(void * a0, uint32_t a1, uint32_t a2);
int32_t tairix_sys_pty_set_size(uint32_t a0, uint32_t a1, uint32_t a2);
int32_t tairix_sys_call_post(uint64_t a0, void * a1, uintptr_t a2, void * a3, uint64_t a4);
uint64_t tairix_sys_call_reap(uint64_t a0, uint64_t a1, void * a2, uintptr_t a3);
int32_t tairix_sys_call_cancel(uint64_t a0, uint64_t a1);
int32_t tairix_sys_hw_node_health(uint64_t a0);
uint64_t tairix_sys_hw_self_node(void * a0, uintptr_t a1);
int32_t tairix_sys_sched_set_priority(int64_t a0, uint32_t a1);
int32_t tairix_sys_system_power(uint32_t a0);
uint64_t tairix_sys_call_grant(uint64_t a0, uint64_t a1);
uint64_t tairix_sys_boot_session_get(void);
int32_t tairix_sys_terminal_purge(uint32_t a0);
uint64_t tairix_sys_thread_create(void * a0, uint64_t a1, uintptr_t a2, uint64_t a3, uint64_t a4);
void tairix_sys_thread_exit(void);
int32_t tairix_sys_futex_wait(void * a0, uint32_t a1, uint64_t a2);
uint64_t tairix_sys_futex_wake(void * a0, uint32_t a1);
int32_t tairix_sys_fs_symlink(void * a0, uintptr_t a1, uint32_t a2, void * a3, uintptr_t a4);
uint64_t tairix_sys_fs_readlink(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);
int32_t tairix_sys_fs_link(void * a0, void * a1, uint32_t a2);
uint64_t tairix_sys_fs_realpath(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4, uint32_t a5);
uint64_t tairix_sys_port_read(uint64_t a0, uintptr_t a1, uint32_t a2);
uint64_t tairix_sys_port_write(uint64_t a0, uintptr_t a1, uint32_t a2, uintptr_t a3);
uint64_t tairix_sys_latency_watch(uint64_t a0);
int32_t tairix_sys_fs_lock(uint32_t a0, uint32_t a1, uint32_t a2, uint64_t a3, uint64_t a4, uint64_t a5);
uint64_t tairix_sys_fs_lock_query(uint32_t a0, uint32_t a1, uint64_t a2, uint64_t a3, void * a4, uintptr_t a5);
uint64_t tairix_sys_cpufreq_bind(void * a0);
int32_t tairix_sys_cpufreq_wait(uint64_t a0, uint64_t a1, void * a2);
uint64_t tairix_sys_notice_read(uint32_t a0, void * a1, uintptr_t a2);
int32_t tairix_sys_notice_publish(uint32_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_dma_quiesced(void);
uint64_t tairix_sys_shm_create_dma(uint64_t a0, uintptr_t a1, uint32_t a2, uint32_t a3, uint32_t a4, void * a5);
uint64_t tairix_sys_shm_grant_peer(uint64_t a0, uint64_t a1, uint64_t a2);
int32_t tairix_sys_call_peer_holds(uint64_t a0, uint64_t a1, void * a2);
int32_t tairix_sys_peer_watch(uint32_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_call_peer_node(uint64_t a0, uint64_t a1, void * a2, uintptr_t a3);
uint64_t tairix_sys_fd_redeem_from(uint64_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_shm_map_from(uint64_t a0, void * a1, uintptr_t a2, uintptr_t a3, void * a4);
uint64_t tairix_sys_touch_inject(uint64_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_touch_read(uint64_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_fs_watch(uint32_t a0, uint64_t a1);
uint64_t tairix_sys_fs_watch_read(uint32_t a0, void * a1, uintptr_t a2);
int32_t tairix_sys_port_admit(uint64_t a0, uint64_t a1);
uint64_t tairix_sys_foreground_held(uint32_t a0);
int32_t tairix_sys_hw_node_settle(void);
uint64_t tairix_sys_console_adopt(uint64_t a0, uint32_t a1, uint32_t a2, uint32_t a3, void * a4, uintptr_t a5);
int32_t tairix_sys_waitset_close(uint64_t a0);
int32_t tairix_sys_port_unbind(uint64_t a0);
int32_t tairix_sys_call_peer_port(uint64_t a0, uint64_t a1, uint64_t a2);
int32_t tairix_sys_hw_node_key_source(void);
uint64_t tairix_sys_fd_grant_location(uint32_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_fd_redeem_location(uint64_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);
uint64_t tairix_sys_console_damage(void * a0, uintptr_t a1);
int32_t tairix_sys_console_relinquish(void);
uint64_t tairix_sys_share_map(void * a0);
uint64_t tairix_sys_fs_seek_region(uint32_t a0, uint64_t a1, uint32_t a2);
int32_t tairix_sys_fs_punch(uint32_t a0, uint64_t a1, uint64_t a2);
uint64_t tairix_sys_fs_umask(uint32_t a0);
int32_t tairix_sys_fs_access(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, uint32_t a4);
int32_t tairix_sys_volume_read(uint64_t a0, uint64_t a1, void * a2, uintptr_t a3);
int32_t tairix_sys_volume_write(uint64_t a0, uint64_t a1, void * a2, uintptr_t a3);
uint64_t tairix_sys_volume_ctl(uint64_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);
uint64_t tairix_sys_volume_serve(uint64_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);
uint64_t tairix_sys_fsserve_offer(void * a0, uintptr_t a1, void * a2, uintptr_t a3);
uint64_t tairix_sys_fsserve_attach(uint64_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);
int32_t tairix_sys_fsserve_ctl(uint64_t a0, uint32_t a1);
int32_t tairix_sys_view_bind(void * a0, uintptr_t a1);
int32_t tairix_sys_view_unbind(void * a0, uintptr_t a1);
uint64_t tairix_sys_image_attach(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4, uint32_t a5);
uint64_t tairix_sys_archive_read(uint64_t a0, uint32_t a1, uint64_t a2, void * a3, uintptr_t a4);
int32_t tairix_sys_archive_write(uint64_t a0, uint32_t a1, uint64_t a2, void * a3, uintptr_t a4);
uint64_t tairix_sys_call_await(uint64_t a0, uint64_t a1, void * a2, uintptr_t a3);
int32_t tairix_sys_volume_retitle(void * a0, uintptr_t a1);
int32_t tairix_sys_volume_replay(void * a0, uintptr_t a1);
uint64_t tairix_sys_child_origin(int64_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_shm_grant_to(uint64_t a0, void * a1, uintptr_t a2, uint32_t a3);
uint64_t tairix_sys_code_install(int64_t a0, int64_t a1, uint64_t a2, uintptr_t a3);
uint64_t tairix_sys_fs_set_times(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4, uint32_t a5);
uint64_t tairix_sys_fs_volume_stats(uint32_t a0, void * a1, uintptr_t a2);
int32_t tairix_sys_mmio_unmap(uint64_t a0);
int32_t tairix_sys_call_destroy(uint64_t a0);
uint64_t tairix_sys_fd_dup(uint32_t a0);
uint64_t tairix_sys_dma_context_create(uint64_t a0, uint64_t a1, void * a2);
int32_t tairix_sys_dma_context_select(uint64_t a0);
int32_t tairix_sys_dma_context_end(uint64_t a0);
int32_t tairix_sys_device_reset(void);
uint64_t tairix_sys_system_config_read(uint32_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_ntlm_capture(uint32_t a0, void * a1, void * a2);
uint64_t tairix_sys_ntlm_verify(void * a0, uintptr_t a1, void * a2, uintptr_t a3);
int32_t tairix_sys_fs_lease(uint32_t a0, uint32_t a1);
uint64_t tairix_sys_fs_lease_query(uint32_t a0, void * a1, uintptr_t a2);
uint64_t tairix_sys_fs_lease_breaks(void * a0, uintptr_t a1);
int32_t tairix_sys_irq_rearm(uint64_t a0);
uint64_t tairix_sys_dma_region_map(uint64_t a0, uint64_t a1, void * a2, uintptr_t a3, uint32_t a4, uint32_t a5);
int32_t tairix_sys_dma_region_unmap(uint64_t a0, uint64_t a1);
uint64_t tairix_sys_shm_sync(uint64_t a0, uint64_t a1, uintptr_t a2);
int32_t tairix_sys_shm_lives(uint64_t a0);
int32_t tairix_sys_seat_give(uint64_t a0, int64_t a1);
int32_t tairix_sys_spawn_prepare(void * a0, uintptr_t a1);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* TAIRIX_SYSCALL_H */
