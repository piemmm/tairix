/*
* TAIRiX abi-v1 C development header.
*
* GENERATED FILE - DO NOT EDIT BY HAND.
*
* System Information API surface (AGENTS.md sec.16.6).
*
* This is part of the C-language view of the TAIRiX kernel/user ABI.
* It is generated from the single source of truth in `lib/abi` by
* `cargo xtask c-header --write` and verified on every CI run by
* `cargo xtask c-header`. Edit `lib/abi` and regenerate; never edit
* this file directly (AGENTS.md sec.2.2, sec.9).
*/

#ifndef TAIRIX_SYSINFO_H
#define TAIRIX_SYSINFO_H

#include <stdint.h>
#include "tairix_time.h"
#include "tairix_rlimit.h"
#include "tairix_driver.h"

/* sysinfo protocol version tag for the frozen v1 surface. */
#define TAIRIX_SYSINFO_VERSION_V1 1u
/* sysinfo protocol version this header set describes. */
#define TAIRIX_SYSINFO_VERSION_CURRENT 1u
/* Magic word identifying a sysinfo-v1 request ("SYI1" little-endian). */
#define TAIRIX_SYSINFO_REQUEST_MAGIC 0x31495953u
/* Maximum request/response payload length, in bytes, a header may advertise. */
#define TAIRIX_SYSINFO_MAX_PAYLOAD_LEN 1048576u
/* A reply is a status word and at most REPLY_PAYLOAD_MAX bytes of records, so
* a list page holds REPLY_PAYLOAD_MAX / <record>_WIRE_LEN records. */
#define TAIRIX_SYSINFO_MAX_REPLY 8192u
#define TAIRIX_SYSINFO_REPLY_STATUS_LEN 4u
#define TAIRIX_SYSINFO_REPLY_PAYLOAD_MAX 8188u
/* Inclusive upper bound on the sysinfo-v1 query identifier space. */
#define TAIRIX_SYSINFO_QUERY_ID_MAX 1023u

/* Canonical query-registry encoding constants (the hashable registry image). */
#define TAIRIX_SYSINFO_QUERY_NAME_MAX 20u
#define TAIRIX_SYSINFO_QUERY_RECORD_LEN 26u
#define TAIRIX_SYSINFO_ENCODED_QUERY_TABLE_LEN 1534u
#define TAIRIX_SYSINFO_LOAD_FIXED_SHIFT 11u

/* Well-known sysinfo-v1 query identifiers (uint16_t). Do not renumber. */
#define TAIRIX_SYSINFO_QUERY_SELF_PROCESS_LIST ((uint16_t)0u)
#define TAIRIX_SYSINFO_QUERY_GLOBAL_PROCESS_LIST ((uint16_t)1u)
#define TAIRIX_SYSINFO_QUERY_KERNEL_MEMORY_STATS ((uint16_t)2u)
#define TAIRIX_SYSINFO_QUERY_HARDWARE_TREE ((uint16_t)3u)
#define TAIRIX_SYSINFO_QUERY_SYSTEM_IDENTITY ((uint16_t)4u)
#define TAIRIX_SYSINFO_QUERY_UPTIME ((uint16_t)5u)
#define TAIRIX_SYSINFO_QUERY_MOUNT_LIST ((uint16_t)6u)
#define TAIRIX_SYSINFO_QUERY_RESOURCE_LIMITS ((uint16_t)7u)
#define TAIRIX_SYSINFO_QUERY_PROCESS_IDENTITY ((uint16_t)8u)
#define TAIRIX_SYSINFO_QUERY_LOAD_AVERAGE ((uint16_t)9u)
#define TAIRIX_SYSINFO_QUERY_USER_DIRECTORY ((uint16_t)10u)
#define TAIRIX_SYSINFO_QUERY_CPU_TIME_STATS ((uint16_t)11u)
#define TAIRIX_SYSINFO_QUERY_SEAT_LIST ((uint16_t)12u)
#define TAIRIX_SYSINFO_QUERY_MEMORY_PRESSURE ((uint16_t)13u)
#define TAIRIX_SYSINFO_QUERY_RECLAIM_STATS ((uint16_t)14u)
#define TAIRIX_SYSINFO_QUERY_RAMZIP_STATS ((uint16_t)15u)
#define TAIRIX_SYSINFO_QUERY_CPU_LOAD ((uint16_t)16u)
#define TAIRIX_SYSINFO_QUERY_NET_INTERFACE_FACTS ((uint16_t)17u)
#define TAIRIX_SYSINFO_QUERY_NET_INTERFACE_STATE ((uint16_t)18u)
#define TAIRIX_SYSINFO_QUERY_IRQ_LIST ((uint16_t)19u)
#define TAIRIX_SYSINFO_QUERY_CRASH_RECORD ((uint16_t)20u)
#define TAIRIX_SYSINFO_QUERY_NET_INTERFACE_STATS ((uint16_t)21u)
#define TAIRIX_SYSINFO_QUERY_NET_INTERFACE_RATES ((uint16_t)22u)
#define TAIRIX_SYSINFO_QUERY_NET_SOCKETS ((uint16_t)23u)
#define TAIRIX_SYSINFO_QUERY_NET_BOND_MEMBERS ((uint16_t)24u)
#define TAIRIX_SYSINFO_QUERY_CPU_INFO ((uint16_t)25u)
#define TAIRIX_SYSINFO_QUERY_NET_RESOLVER_SERVERS ((uint16_t)26u)
#define TAIRIX_SYSINFO_QUERY_VOLUME_IO_HEALTH ((uint16_t)27u)
#define TAIRIX_SYSINFO_QUERY_MEMORY_PRESSURE_BAND ((uint16_t)28u)
#define TAIRIX_SYSINFO_QUERY_MEMORY_TOTAL ((uint16_t)29u)
#define TAIRIX_SYSINFO_QUERY_RAID_ARRAYS ((uint16_t)30u)
#define TAIRIX_SYSINFO_QUERY_RAID_MEMBERS ((uint16_t)31u)
#define TAIRIX_SYSINFO_QUERY_CACHE_LEDGERS ((uint16_t)32u)
#define TAIRIX_SYSINFO_QUERY_CACHE_REPORT ((uint16_t)33u)
#define TAIRIX_SYSINFO_QUERY_NET_STACK_DEFENCE ((uint16_t)34u)
#define TAIRIX_SYSINFO_QUERY_DESKTOP_FRAME_REPORT ((uint16_t)35u)
#define TAIRIX_SYSINFO_QUERY_DESKTOP_FRAME_STATS ((uint16_t)36u)
#define TAIRIX_SYSINFO_QUERY_NET_TIME_SERVERS ((uint16_t)37u)
#define TAIRIX_SYSINFO_QUERY_VOLUME_IO_STATS ((uint16_t)38u)
#define TAIRIX_SYSINFO_QUERY_VOLUME_IO_QUEUE ((uint16_t)39u)
#define TAIRIX_SYSINFO_QUERY_DISPLAY_DEVICE_STATS ((uint16_t)40u)
#define TAIRIX_SYSINFO_QUERY_GROUP_DIRECTORY ((uint16_t)41u)
#define TAIRIX_SYSINFO_QUERY_SELF_ACCOUNT ((uint16_t)42u)
#define TAIRIX_SYSINFO_QUERY_DMA_UNITS ((uint16_t)43u)
#define TAIRIX_SYSINFO_QUERY_DMA_GROUPS ((uint16_t)44u)
#define TAIRIX_SYSINFO_QUERY_DMA_NODES ((uint16_t)45u)
#define TAIRIX_SYSINFO_QUERY_AUDIO_DEVICES ((uint16_t)46u)
#define TAIRIX_SYSINFO_QUERY_SELF_AUDIO_STREAMS ((uint16_t)47u)
#define TAIRIX_SYSINFO_QUERY_GLOBAL_AUDIO_STREAMS ((uint16_t)48u)
#define TAIRIX_SYSINFO_QUERY_NET_NEIGHBORS ((uint16_t)49u)
#define TAIRIX_SYSINFO_QUERY_NET_ROUTES ((uint16_t)50u)
#define TAIRIX_SYSINFO_QUERY_VIEW_LIST ((uint16_t)51u)
#define TAIRIX_SYSINFO_QUERY_PLATFORM_COMPATIBLE ((uint16_t)52u)
#define TAIRIX_SYSINFO_QUERY_VOLUME_REMOVALS ((uint16_t)53u)
#define TAIRIX_SYSINFO_QUERY_GPU_DEVICES ((uint16_t)54u)
#define TAIRIX_SYSINFO_QUERY_SERVICE_STATE ((uint16_t)55u)
#define TAIRIX_SYSINFO_QUERY_SERVICE_CLASS ((uint16_t)56u)
#define TAIRIX_SYSINFO_QUERY_NET_WIRELESS_STATE ((uint16_t)57u)
#define TAIRIX_SYSINFO_QUERY_GPU_DEVICE_STATS ((uint16_t)58u)

/* Process lifecycle state carried in a process record (uint8_t). */
#define TAIRIX_PROCESS_STATE_RUNNABLE ((uint8_t)0u)
#define TAIRIX_PROCESS_STATE_RUNNING ((uint8_t)1u)
#define TAIRIX_PROCESS_STATE_BLOCKED ((uint8_t)2u)
#define TAIRIX_PROCESS_STATE_ZOMBIE ((uint8_t)3u)
#define TAIRIX_PROCESS_STATE_STOPPED ((uint8_t)4u)
/* tairix_process_record.cpu sentinel: the process is not currently scheduled. */
#define TAIRIX_PROCESS_CPU_NONE ((uint8_t)255u)
/* tairix_process_record.flags bits; every other bit is reserved and zero.
* SANDBOXED marks a capability-empty parser sandbox worker, owned by the
* process its parent_proc_id names. */
#define TAIRIX_PROCESS_FLAG_SANDBOXED ((uint8_t)1u)

/* Inline fixed-buffer capacities carried in the record types below. */
#define TAIRIX_PROCESS_NAME_MAX 32u
#define TAIRIX_MACHINE_ID_LEN 16u
#define TAIRIX_HOSTNAME_MAX 64u
#define TAIRIX_MOUNT_SOURCE_MAX 64u
#define TAIRIX_MOUNT_TARGET_MAX 64u
#define TAIRIX_MOUNT_FSTYPE_MAX 16u
#define TAIRIX_VOLUME_TITLE_MAX 252u
#define TAIRIX_VOLUME_ID_LEN 16u
#define TAIRIX_MEMORY_CLASS_COUNT 6u
/* Mount availability carried in a mount record (uint8_t). */
#define TAIRIX_MOUNT_AVAILABLE ((uint8_t)0u)
#define TAIRIX_MOUNT_UNAVAILABLE_DIRTY ((uint8_t)1u)
#define TAIRIX_MOUNT_UNAVAILABLE_LOST ((uint8_t)2u)
#define TAIRIX_MOUNT_RECOVERY_CONFLICT ((uint8_t)3u)
#define TAIRIX_MOUNT_DEGRADED ((uint8_t)4u)
#define TAIRIX_MOUNT_RECOVERING ((uint8_t)5u)
#define TAIRIX_MOUNT_REPLAY_UNCONFIRMED ((uint8_t)6u)
#define TAIRIX_MOUNT_UNREACHABLE ((uint8_t)7u)
/* A mount record's owner, or a view binding's binder, when there is none. */
#define TAIRIX_MOUNT_NO_OWNER 0xffffffffu
/* The kind of volume a mount record describes (uint8_t). */
#define TAIRIX_VOLUME_CLASS_LOCAL ((uint8_t)0u)
#define TAIRIX_VOLUME_CLASS_NETWORK ((uint8_t)1u)
#define TAIRIX_VOLUME_CLASS_IMAGE ((uint8_t)2u)
#define TAIRIX_VOLUME_CLASS_REMOVABLE ((uint8_t)3u)
/* What became of a removed volume's unwritten writes (uint8_t). */
#define TAIRIX_REMOVED_WRITES_NONE ((uint8_t)0u)
#define TAIRIX_REMOVED_WRITES_HELD ((uint8_t)1u)
#define TAIRIX_REMOVED_WRITES_LOST ((uint8_t)2u)
/* The most recent volume removals the kernel keeps. */
#define TAIRIX_VOLUME_REMOVALS_KEPT 32u
/* The bytes of a tairix_blk_medium_t. A fact nothing established is
   TAIRIX_BLK_FACT_UNKNOWN with TAIRIX_BLK_EVIDENCE_NONE; a device that
   declared nothing has TAIRIX_BLK_TRANSPORT_UNDECLARED. */
#define TAIRIX_BLK_TRANSPORT_ATA ((uint8_t)0u)
#define TAIRIX_BLK_TRANSPORT_NVME ((uint8_t)1u)
#define TAIRIX_BLK_TRANSPORT_USB ((uint8_t)2u)
#define TAIRIX_BLK_TRANSPORT_SD ((uint8_t)3u)
#define TAIRIX_BLK_TRANSPORT_VIRTUAL ((uint8_t)4u)
#define TAIRIX_BLK_TRANSPORT_UNDECLARED ((uint8_t)255u)
#define TAIRIX_BLK_FACT_UNKNOWN ((uint8_t)0u)
#define TAIRIX_BLK_ROTATION_NON_ROTATING ((uint8_t)1u)
#define TAIRIX_BLK_ROTATION_ROTATING ((uint8_t)2u)
#define TAIRIX_BLK_REMOVABILITY_FIXED ((uint8_t)1u)
#define TAIRIX_BLK_REMOVABILITY_REMOVABLE ((uint8_t)2u)
#define TAIRIX_BLK_EVIDENCE_NONE ((uint8_t)0u)
#define TAIRIX_BLK_ROTATION_EVIDENCE_TRANSPORT ((uint8_t)1u)
#define TAIRIX_BLK_ROTATION_EVIDENCE_ROTATION_RATE_VPD ((uint8_t)2u)
#define TAIRIX_BLK_ROTATION_EVIDENCE_ATA_IDENTIFY ((uint8_t)3u)
#define TAIRIX_BLK_REMOVABILITY_EVIDENCE_TRANSPORT ((uint8_t)1u)
#define TAIRIX_BLK_REMOVABILITY_EVIDENCE_INQUIRY ((uint8_t)2u)
#define TAIRIX_BLK_REMOVABILITY_EVIDENCE_MEDIUM_ABSENT ((uint8_t)3u)
#define TAIRIX_BLK_FORM_UNSPECIFIED ((uint8_t)0u)
#define TAIRIX_BLK_FORM_OPTICAL_DISC ((uint8_t)1u)
#define TAIRIX_BLK_FORM_FLOPPY_DISK ((uint8_t)2u)
#define TAIRIX_MAX_USERNAME_LEN 32u
#define TAIRIX_MAX_GROUPNAME_LEN 32u
#define TAIRIX_MAX_DISPLAY_NAME_LEN 64u
#define TAIRIX_MAX_PATH_LEN 128u
#define TAIRIX_MAX_SUPPLEMENTARY_GIDS 16u
#define TAIRIX_MAX_PASSWORD_LEN 256u
/* What a DMA translation record says of a unit and its owners (uint8_t). */
#define TAIRIX_DMA_UNIT_FAMILY_UNMATCHED ((uint8_t)0u)
#define TAIRIX_DMA_UNIT_FAMILY_VTD ((uint8_t)1u)
#define TAIRIX_DMA_UNIT_FAMILY_AMDVI ((uint8_t)2u)
#define TAIRIX_DMA_UNIT_FAMILY_SMMUV3 ((uint8_t)3u)
#define TAIRIX_DMA_UNIT_FAMILY_RISCV ((uint8_t)4u)
#define TAIRIX_DMA_UNIT_FAMILY_VIRTIO_PCI ((uint8_t)5u)
#define TAIRIX_DMA_UNIT_FAMILY_VIRTIO_MMIO ((uint8_t)6u)
#define TAIRIX_DMA_UNIT_FAMILY_V3D ((uint8_t)7u)
#define TAIRIX_DMA_UNIT_STATE_TRANSLATING ((uint8_t)1u)
#define TAIRIX_DMA_UNIT_STATE_UNMATCHED ((uint8_t)2u)
#define TAIRIX_DMA_UNIT_STATE_NO_REGISTERS ((uint8_t)3u)
#define TAIRIX_DMA_UNIT_STATE_FAILED ((uint8_t)4u)
#define TAIRIX_DMA_UNIT_STATE_WITHHELD ((uint8_t)5u)
#define TAIRIX_DMA_UNIT_STATE_UNCONFINED ((uint8_t)6u)
#define TAIRIX_DMA_UNIT_STATE_UNSNOOPED ((uint8_t)7u)
#define TAIRIX_DMA_UNIT_STATE_UNHELD ((uint8_t)8u)
#define TAIRIX_DMA_UNIT_STATE_NO_DMA_WINDOW ((uint8_t)9u)
#define TAIRIX_DMA_UNIT_STATE_NO_WIDTH ((uint8_t)10u)
#define TAIRIX_DMA_FAULT_SIGNAL_NONE ((uint8_t)0u)
#define TAIRIX_DMA_FAULT_SIGNAL_WIRED ((uint8_t)1u)
#define TAIRIX_DMA_FAULT_SIGNAL_MESSAGE ((uint8_t)2u)
#define TAIRIX_DMA_FAULT_SIGNAL_UNHEARD ((uint8_t)3u)
#define TAIRIX_DMA_FAULT_SIGNAL_REQUESTS ((uint8_t)4u)
#define TAIRIX_DMA_TABLES_NONE ((uint8_t)0u)
#define TAIRIX_DMA_TABLES_FIRST_STAGE ((uint8_t)1u)
#define TAIRIX_DMA_TABLES_SECOND_STAGE ((uint8_t)2u)
#define TAIRIX_DMA_TABLES_KEPT ((uint8_t)3u)
#define TAIRIX_DMA_OWNER_STATE_ADOPTING ((uint8_t)1u)
#define TAIRIX_DMA_OWNER_STATE_LIVE ((uint8_t)2u)
#define TAIRIX_DMA_OWNER_STATE_UNADOPTED ((uint8_t)3u)
#define TAIRIX_DMA_OWNER_STATE_ENDED ((uint8_t)4u)
#define TAIRIX_DMA_OWNER_STATE_UNCONFIRMED ((uint8_t)5u)

/* Packed little-endian wire size of each sysinfo record type, in bytes. */
#define TAIRIX_SYSINFO_REQUEST_HEADER_WIRE_LEN 16u
#define TAIRIX_PAGE_REQUEST_WIRE_LEN 12u
#define TAIRIX_PROCESS_RECORD_WIRE_LEN 125u
#define TAIRIX_KERNEL_MEMORY_STATS_WIRE_LEN 88u
#define TAIRIX_UPTIME_WIRE_LEN 24u
#define TAIRIX_LOAD_AVERAGE_WIRE_LEN 24u
#define TAIRIX_SYSTEM_IDENTITY_WIRE_LEN 88u
#define TAIRIX_MOUNT_RECORD_WIRE_LEN 504u
#define TAIRIX_VIEW_BINDING_RECORD_WIRE_LEN 160u
#define TAIRIX_VOLUME_REMOVAL_RECORD_WIRE_LEN 32u
#define TAIRIX_RESOURCE_LIMIT_RECORD_WIRE_LEN 32u
#define TAIRIX_USER_DIRECTORY_RECORD_WIRE_LEN 44u
#define TAIRIX_GROUP_DIRECTORY_RECORD_WIRE_LEN 40u
#define TAIRIX_SELF_ACCOUNT_RECORD_WIRE_LEN 432u
#define TAIRIX_DMA_UNIT_RECORD_WIRE_LEN 40u
#define TAIRIX_DMA_GROUP_RECORD_WIRE_LEN 24u
#define TAIRIX_DMA_NODE_RECORD_WIRE_LEN 40u

/* The `walk` of a page part of no walk. */
#define TAIRIX_PAGE_REQUEST_FRESH 0u

/* Byte length of a full RESOURCE_LIMITS response: one record per LimitKind. */
#define TAIRIX_SYSINFO_RESOURCE_LIMITS_REPORT_LEN 352u

/* Envelope prefixing every sysinfo request; encoded little-endian on the wire. */
typedef struct tairix_sysinfo_request_header {
    uint32_t magic;
    uint16_t version;
    uint16_t flags;
    uint16_t query;
    uint16_t reserved;
    uint32_t payload_len;
} tairix_sysinfo_request_header_t;

/* What every paged list query's payload begins with: skip `offset` records
* and answer at most `limit` whole ones, `limit` non-zero. `flags` is
* reserved zero. Every page of one walk names the same `walk`, distinct
* among the caller's own, and is answered from the list as the walk's
* first page read it; TAIRIX_PAGE_REQUEST_FRESH reads afresh per page.
* A walk the service let go is answered TAIRIX_E_INTERRUPTED. */
typedef struct tairix_page_request {
    uint32_t offset;
    uint16_t limit;
    uint16_t flags;
    uint32_t walk;
} tairix_page_request_t;

/* One process entry. The numeric pid/parent_pid are reused across process
* lifetimes; proc_id/parent_proc_id are the kernel-attested, never-reused
* process-instance identities (correlate on those, not the numeric ids).
* `cpu` is TAIRIX_PROCESS_CPU_NONE when the process is not currently
* scheduled; `flags` carries the TAIRIX_PROCESS_FLAG_* bits; `priority` is
* the TAIRIX_SCHED_PRIORITY_* time-shared service
* level (tairix_syscall.h); cpu_time_ns is the cumulative on-CPU time and
* mem_bytes the mapped address-space size. io_bytes_read/io_bytes_written
* are the bytes this process's own file reads/writes actually transferred
* over its whole lifetime (the quantity Linux reports as rchar/wchar),
* never block-device traffic and never the byte count a caller asked for;
* both saturate at UINT64_MAX. The inline name is valid for
* name_len bytes. */
typedef struct tairix_process_record {
    uint64_t pid;
    uint64_t parent_pid;
    uint8_t proc_id[16];
    uint8_t parent_proc_id[16];
    uint32_t uid;
    uint32_t gid;
    uint8_t state;
    uint8_t cpu;
    uint8_t flags;
    uint32_t priority;
    uint64_t cpu_time_ns;
    uint64_t mem_bytes;
    uint64_t io_bytes_read;
    uint64_t io_bytes_written;
    uint8_t name_len;
    uint8_t name[TAIRIX_PROCESS_NAME_MAX];
} tairix_process_record_t;

/* Kernel memory statistics response. */
typedef struct tairix_kernel_memory_stats {
    uint64_t total_bytes;
    uint64_t free_bytes;
    uint64_t kernel_heap_bytes;
    uint64_t user_resident_bytes;
    uint32_t page_size;
    uint32_t reserved;
    uint64_t class_bytes[TAIRIX_MEMORY_CLASS_COUNT];
} tairix_kernel_memory_stats_t;

/* Uptime response: monotonic span since boot + wall-clock boot instant. */
typedef struct tairix_uptime {
    tairix_duration64_t since_boot;
    tairix_time64_t boot_time;
} tairix_uptime_t;

/* Load-average response; load1/5/15 are fixed-point with
   TAIRIX_SYSINFO_LOAD_FIXED_SHIFT fractional bits. */
typedef struct tairix_load_average {
    uint32_t load1;
    uint32_t load5;
    uint32_t load15;
    uint32_t runnable;
    uint32_t total_tasks;
    uint32_t users;
} tairix_load_average_t;

/* Machine identity response; the inline hostname is valid for hostname_len bytes. */
typedef struct tairix_system_identity {
    uint8_t machine_id[TAIRIX_MACHINE_ID_LEN];
    uint16_t version_major;
    uint16_t version_minor;
    uint16_t version_patch;
    uint8_t hostname_len;
    uint8_t hostname[TAIRIX_HOSTNAME_MAX];
} tairix_system_identity_t;

/* What a block device is: its transport (TAIRIX_BLK_TRANSPORT_*), then
* whether its medium rotates and whether it can leave the unit
* (TAIRIX_BLK_ROTATION_*, TAIRIX_BLK_REMOVABILITY_*), each with the
* evidence that established it, then the form its medium takes
* (TAIRIX_BLK_FORM_*). `rpm` is the nominal rotation rate of a rotating
* medium and zero otherwise. */
typedef struct tairix_blk_medium {
    uint8_t transport;
    uint8_t rotation;
    uint8_t rotation_evidence;
    uint8_t removability;
    uint8_t removability_evidence;
    uint8_t form;
    uint16_t rpm;
} tairix_blk_medium_t;

/* One mount-table entry. `flags` is a MountFlags bitmap (AGENTS.md sec.5.3);
* its flag bits are defined by the filesystem driver ABI. `availability` is
* a TAIRIX_MOUNT_* state (a surprise-removed volume never reads as healthy).
* `medium` is the storage medium of the block device backing the mount;
* its transport is TAIRIX_BLK_TRANSPORT_UNDECLARED when no block device
* backs it or its medium was not recognised -- never a guess.
* `usage` is the backing volume's space accounting (all-zero when none is
* known). `volume_id` is the key the volume is published under (all-zero
* when the mount has none), the key a volume_detach request names, and
* `identity` the identity its content carries: volume_id but for a twin,
* which is published under a key of its own; all-zero exactly when
* volume_id is.
* `owner` is the uid that attached a network or disk-image volume,
* TAIRIX_MOUNT_NO_OWNER for one no one owns; `volume_class` is a
* TAIRIX_VOLUME_CLASS_*; `private_to_owner` is 1 for a volume presented
* to its owner alone, which another principal is listed without its
* source or usage, else 0; `withheld` is 1 on the record so listed, whose
* empty source and all-zero usage are then unknown rather than absent;
* `source_cut` is 1 when the source is only the first bytes of a longer
* name, cut between characters to fit. `title` is the volume's own
* label: empty where its filesystem records none, and on a withheld record.
* `titled` is 1 where the volume's format takes a title a retitle can set,
* else 0, and 0 on a withheld record; `title_writes` is 1 where a retitle
* may write it now (its medium takes writes, and its volume does or its
* format writes the title apart from its files), never without `titled`.
* The inline source/target/fstype/title buffers are valid for their
* respective *_len byte counts. */
typedef struct tairix_mount_record {
    uint32_t flags;
    uint8_t source_len;
    uint8_t target_len;
    uint8_t fstype_len;
    uint8_t availability;
    tairix_blk_medium_t medium;
    tairix_volume_stats_t usage;
    uint8_t volume_id[TAIRIX_VOLUME_ID_LEN];
    uint8_t identity[TAIRIX_VOLUME_ID_LEN];
    uint32_t owner;
    uint8_t volume_class;
    uint8_t private_to_owner;
    uint8_t withheld;
    uint8_t source_cut;
    uint8_t source[TAIRIX_MOUNT_SOURCE_MAX];
    uint8_t target[TAIRIX_MOUNT_TARGET_MAX];
    uint8_t fstype[TAIRIX_MOUNT_FSTYPE_MAX];
    uint8_t title_len;
    uint8_t title[TAIRIX_VOLUME_TITLE_MAX];
    uint8_t titled;
    uint8_t title_writes;
} tairix_mount_record_t;

/* One view binding: a view path (`target`), the path within an attached
* volume it shows (`subtree`, `/` for the volume's root), and the
* MountFlags it narrows that volume to. `volume_id` is the attached
* volume's, the key of its tairix_mount_record_t; a binding showing no
* volume (the /Storage catalog) has an empty subtree and an all-zero
* volume_id, and one withheld from its reader an empty subtree.
* `binder` is the uid that made a view_bind binding,
* TAIRIX_MOUNT_NO_OWNER for one the system made; `owner` is the uid that
* attached the volume it shows, TAIRIX_MOUNT_NO_OWNER for one no one owns,
* and `private_to_owner` 1 when that volume is presented to its owner
* alone. The inline target/subtree buffers are valid for their *_len byte
* counts. */
typedef struct tairix_view_binding_record {
    uint32_t flags;
    uint8_t target_len;
    uint8_t subtree_len;
    uint8_t private_to_owner;
    uint8_t reserved0;
    uint8_t volume_id[TAIRIX_VOLUME_ID_LEN];
    uint32_t binder;
    uint32_t owner;
    uint8_t target[TAIRIX_MOUNT_TARGET_MAX];
    uint8_t subtree[TAIRIX_MOUNT_TARGET_MAX];
} tairix_view_binding_record_t;

/* One device-backed volume whose device went away while it was attached,
* rather than being detached first: its place among the removals since
* boot, from 1; the volume's identity, the key of the
* tairix_mount_record_t it had; and what became of the writes it had not
* given its device (TAIRIX_REMOVED_WRITES_*). */
typedef struct tairix_volume_removal_record {
    uint64_t sequence;
    uint8_t volume_id[TAIRIX_VOLUME_ID_LEN];
    uint8_t writes;
    uint8_t reserved[7];
} tairix_volume_removal_record_t;

/* One row of the RESOURCE_LIMITS response: a resource's effective soft/hard
* bound (a tairix_resource_limit_t) and the caller's current live usage of it.
* The full response is TAIRIX_LIMIT_KIND_COUNT records in LimitKind order. */
typedef struct tairix_resource_limit_record {
    uint32_t kind;
    uint32_t reserved;
    tairix_resource_limit_t limit;
    uint64_t usage;
} tairix_resource_limit_record_t;

/* One account entry: the uid, login group and username, and nothing else
* (no credential material). The inline name is valid for name_len bytes. */
typedef struct tairix_user_directory_record {
    uint32_t uid;
    uint32_t primary_gid;
    uint8_t name_len;
    uint8_t reserved[3];
    uint8_t name[TAIRIX_MAX_USERNAME_LEN];
} tairix_user_directory_record_t;

/* One group entry: the gid + group-name pairing, and nothing else (no
* membership list, ACL, or grant). Valid for name_len bytes. */
typedef struct tairix_group_directory_record {
    uint32_t gid;
    uint8_t name_len;
    uint8_t reserved[3];
    uint8_t name[TAIRIX_MAX_GROUPNAME_LEN];
} tairix_group_directory_record_t;

/* The calling principal's own account record: the identity fields a
* person is shown about themselves. Deliberately carries no capability
* grant ceiling, no account state, and no password material. */
typedef struct tairix_self_account_record {
    uint32_t uid;
    uint32_t primary_gid;
    uint8_t gid_count;
    uint8_t name_len;
    uint8_t display_len;
    uint8_t home_len;
    uint8_t shell_len;
    uint32_t supplementary_gids[TAIRIX_MAX_SUPPLEMENTARY_GIDS];
    uint8_t name[TAIRIX_MAX_USERNAME_LEN];
    uint8_t display_name[TAIRIX_MAX_DISPLAY_NAME_LEN];
    uint8_t home[TAIRIX_MAX_PATH_LEN];
    uint8_t shell[TAIRIX_MAX_PATH_LEN];
} tairix_self_account_record_t;

/* One DMA translation unit: its hardware-tree node, its TAIRIX_DMA_UNIT_FAMILY_*,
* TAIRIX_DMA_UNIT_STATE_*, TAIRIX_DMA_FAULT_SIGNAL_* and TAIRIX_DMA_TABLES_*,
* the owners and firmware streams it holds, and its fault counters since
* boot. */
typedef struct tairix_dma_unit_record {
    uint32_t node;
    uint8_t family;
    uint8_t state;
    uint8_t faults;
    uint8_t tables;
    uint32_t owners;
    uint32_t firmware_streams;
    uint64_t faults_recorded;
    uint64_t faults_dropped;
    uint64_t streams_silenced;
} tairix_dma_unit_record_t;

/* One isolation group an owner holds: its unit, group and holding node, and
* the owner's TAIRIX_DMA_OWNER_STATE_* and generation. reserved0 is zero. */
typedef struct tairix_dma_group_record {
    uint32_t unit;
    uint32_t group;
    uint32_t holder;
    uint8_t state;
    uint8_t reserved0[3];
    uint64_t generation;
} tairix_dma_group_record_t;

/* One node a unit translates for an owner: its unit and group, the owner's
* TAIRIX_DMA_OWNER_STATE_* and generation, the streams it masters through,
* and its domain's mappings and the bytes they map. The reserved fields are
* zero. */
typedef struct tairix_dma_node_record {
    uint32_t node;
    uint32_t unit;
    uint32_t group;
    uint8_t state;
    uint8_t reserved0;
    uint16_t streams;
    uint64_t generation;
    uint32_t mappings;
    uint32_t reserved1;
    uint64_t mapped_bytes;
} tairix_dma_node_record_t;

#endif /* TAIRIX_SYSINFO_H */
