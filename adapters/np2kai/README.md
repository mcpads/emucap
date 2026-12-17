# NP2kai PC-98 compatibility backend

This adapter builds a pinned NP2kai libretro core for the optional PC-98
compatibility backend. The public system remains `pc98`; select this backend
with `pc98_backend: "np2kai"`. Omitting the field continues to select MAME.

Build the core and the direct emucap frontend:

```sh
./adapters/np2kai/build.sh
cargo build --locked --release --bin emucap-np2kai
```

The supported build profile deliberately excludes FMGEN, GPL MAME sound,
DOSBox FPU, the older SoftFloat tree, and Trident TGUI sources. It retains the
BSD MAME sound path and SoftFloat 3. The build stops if the effective source or
define manifest violates that boundary, then writes
`work/np2kai/emucap-np2kai-build.json` beside the core.

The repository does not distribute the generated core or PC-98 firmware. Put
your legally obtained NP2kai firmware inventory in a directory and set
`EMUCAP_NP2KAI_FIRMWARE` to it. The launcher copies only recognized firmware
files into the launch-generation emucap runtime; it never reads or changes a user's
RetroArch or NP2kai profile.

The patch stack adds a small native debug ABI at CPU execution, memory access,
machine reset, and hard-disk transition boundaries. The direct host therefore
advertises the same common Control/Debug method names as the MAME PC-98 backend:

- bounded physical, RAM, text-VRAM, and planar graphics-VRAM reads, writes,
  searches, and dumps;
- register state, exec/read/write/access breakpoints, register watches,
  breakpoint events, exact instruction stepping, current-mode disassembly,
  bounded trace, and best-effort call stacks;
- exact frame execution, keyboard and relative-pointer input, frozen
  screenshots, identity-bound native states, reset observation, and verified
  `hdd0` replacement through an emucap-owned media copy.

State files are bounded by the host's size limit and verified against their exact saved-byte
hash and media/core identity before native restore. Their length can vary with device state;
loading does not serialize the current guest to infer the saved file's length.

Method parity does not erase device differences. `hdd0` must remain loaded,
only `.hdi` media and one hard disk are exposed, and a media change is verified
against the native core's reported path or rolled back with the observed state
reported. Read breakpoints expose address, size, and access-time registers but
not a value or value filter; the native hook cannot observe mapped-read results
without performing a second, potentially state-changing read. Write values are
authoritative and may be filtered. Breakpoint memory snapshots require
`pause_on_hit: true`; they describe the resulting frozen boundary. Disassembly
uses the active x86 CPU mode and code-segment mapping. Call stacks come from
bounded trace calls when tracing is active and otherwise use a best-effort
frame-pointer walk.

Keyboard input includes guest F12 because the pinned core disables NP2kai's F12
frontend-menu shortcut. Relative pointer input has the two PC-98 guest buttons,
`mouse_left` and `mouse_right`; NP2kai's middle-button frontend-menu shortcut is
not advertised as a guest control.

This frontend remains headless and deliberately provides no host-audio launch
path. Those are presentation capabilities rather than missing Control/Debug
methods. Use the default MAME backend when a visible window, host audio,
multiple PC-98 media devices, or MAME-specific machine configuration is
required.

State serialization checks temporary-file handles, complete reads/writes, close results, and
native deserialization success. Failure returns an error and leaves the machine frozen; a
native load may already have mutated devices, so failure does not promise rollback. Previous
presentation is invalidated before entering the native loader.
The high-resolution timer event, callback, and divider phases are part of native
state. An unmapped active event or callback rejects serialization instead of
creating a state that silently loses the scheduled device event on restore.

## IA-32 instruction work clock

`status.processor_clock_capability` advertises `np2kai.ia32_work`, the cumulative
cost charged by the core’s `CPU_WORKCLOCK` primitive. Frozen `get_state`, bounded
trace rows, breakpoint events and frozen memory batches sample it with the native
registers. An exec event or trace row uses the pre-instruction hook, which can
revisit a PC after a debugger stop or a REP slice. Reset and native state load
start a new clock epoch. Compare deltas within one launch and epoch.

This coordinate includes the explicit IA-32 model charges in both scheduled and
debugger-stepped execution. Device wait states, scheduler idle time, and elapsed
wall time have different accounting. Trace overflow remains visible through the
existing dropped count.

## Bounded IA-32 recording

Managed HDI launches advertise `pc98_np2kai_ia32_instruction` and its fence
at completed `retro_run` boundaries. The native decoder counts attempts that
consumed at least one opcode byte. A guest fault retains the bytes consumed
before the fault. A waiting HLT contributes no new decode. REP rows carry the
iteration count and indicate when the work budget caused a re-decode.

Each row includes CS base, EIP, the resulting linear PC, architectural state,
effective operand and address widths, and the work-cycle tick. The bit at index
`i` in `fetched_mask` states whether the decoder fetched byte `i` in
`instruction_bytes`. A skipped displacement has a zero placeholder. The recorder
reports loss for a span beyond its 24-byte capacity or a window beyond its
advertised limits. A successful media change ends recording eligibility for the
launch.

Receipts bind the verified initial HDI copy and staged firmware. The default
guest calendar starts from host time, so independently launched programs can
observe different register values after reading the RTC. Reloading a state
restores the guest calendar and the pending uPD4990 timer deadline.
[Managed recording tests](../../_tests/live/np2kai/dispatch_recording.py)

### Recording across the firmware CPU reset

On patch 0020 the managed fixed-calendar HDI profile can record the internal
firmware's reset-port write. Select `frame_boundary`, `pc98_np2kai_reset_frame`,
`pc98_np2kai_reset_dispatch_page` and `frame_completed` together. Open the
first window at `launch_first_instruction` and each subsequent window at
`next_frame_boundary`. The first dispatch starts at F000:FFF0 with CS base
0xF0000. When the guest issues `OUT 0xF0, AL`, the ordinal continues and
the native work clock starts a new epoch. The reset vector then uses the
hidden CS base 0xFFFF0000. Each native page carries up to 32 IA-32 states,
including the decoded bytes and fetch masks.

Pass one JSON object containing `bundle_path` and `manifest_sha256` per line
to `emucap verify-np2kai-reset-campaign --frames N` on standard input.
The verifier acknowledges each checked window, so its raw files can then be
released. Close the input after the final window to receive the campaign
digest and reset coordinates. Independent runs can have different window
sizes. Compare their `stream_sha256` under the same content, firmware, core
and execution profile. The recorded transition covers this firmware's
immediate-port instruction and the native scheduler's ensuing CPU reset.
[Managed campaign example](../../_tests/live/np2kai/reset_campaign.py)

### Hard-disk IPL lookup

`emucap lookup-np2kai-hdi-fetch BUNDLE --manifest-sha256 DIGEST --hdi GAME.hdi --address PC`
compares the IA-32 decoder bytes at a recorded PC with the initial hard-disk IPL.
The supported 0018, 0019 and 0020 builds read 1,024 bytes starting at logical disk
offset zero into physical RAM at `0x1fc00`. The HDI geometry supplies the raw
file header offset. The reader verifies the entire source image, limits the
lookup to this 1 KiB RAM window, and returns byte masks, first/last native
ordinals, ticks, original bytes and disk file offsets.

A partial match covers exactly the fetched bytes. A skipped displacement can
change in RAM while the fetched opcode still matches. Unobserved paging or
address-mask translation, 16-bit instruction pointer wrapping and instructions
crossing the IPL boundary have separate outcomes. The mounted disk can change
after launch, and matching RAM bytes can result from later writes. The scope
covers this HDI load range and excludes floppies, partition loaders and DOS
program files elsewhere in RAM.

## Fixed guest calendar

Select `system=pc98`, `pc98_backend=np2kai` and `repeatable=true` for a managed HDI
launch. The `np2kai_pc98_repeatable` profile freezes before the first instruction
and seeds the guest calendar at midnight on Saturday, 2000-01-01. Guest RTC writes
update this virtual clock. The core uses guest time for the NP21 synchronization
command and keeps asynchronous host-clock CPU scheduling disabled in this profile.
The status response exposes the calendar fields and fractional phase. Saves bind
the profile's conditions digest and restore the date and phase.

The advertised repeatable recording origin is `next_frame_boundary` with neutral
input. Use `record_window(require_repeatable=true)` after advancing the independent
launches to the same frame. Two cold launches of the tested game produced identical
65,044-row instruction streams over frames [600, 602), including the full decoder
registers and work ticks. The generated HDI also exercises leap day, guest RTC
writes, reset, restoration, and rejection of cross-profile saves.
[Execution conditions](repeatable-profile.json) · [Guest calendar test](../../_tests/live/np2kai/fixed_calendar.py)

## Batched memory and execution speed

`read_memory_batch` reads up to 64 ranges (64 KiB) at one frozen frame boundary through a native
peek: directly backed memory below `0xA4000`, text VRAM, and the graphics planes of the current
access page (the I plane only in analog mode). The peek charges no wait states and bypasses
GRCG/EGC processing; in-view `read_memory` uses it too. `debug.execution_speed` sets the
frontend's pacing (0.01–10000 percent or unlimited, launch default 100). Running frames and
frame steps, input pulses and pointer moves all follow it; a synchronous advance that would
outlive its host budget stops with `reason: "host_deadline"`.


Managed launches support frame-request cancellation through authenticated parent
operations. The frontend checks cancellation during host pacing waits, completes
any entered native call on its owning thread, then verifies cleared callback
input before releasing the parent. Partial replies report actual progress in
`count` and retain the target in `requested`. Controller loss uses the same cleanup
and leaves unfinished parent recovery to the replacement controller. Unverified
or late owner replies retire control. The advertised control-service bound is
50 ms and the stop/cleanup bound is 5000 ms.

### PC-9801-86 joystick reads

On a repeatable fixed-calendar launch with the PC-9801-86 sound board active,
request `np2kai_opna_joy_read` and `np2kai_opna_joy_fence` alongside both
frame classes and the IA-32 dispatch and fence classes. Either a native frame
boundary or a calibrated external HDI save can open the interval. Each read
identifies its owning IA-32 dispatch, PC, work-clock tick, I/O port and register
15 value. The hook runs when the guest reads OPNA0 register 14 with the first
joystick selected. Each field has independent opening and closing read counts.

The optional `np2kai_opna_joy1_replay_v1` plan uses selector 0 and a six-bit
active-low controller word per actual read. `0x3f` releases all six inputs.
The board supplies the upper two bits. A plan spans the whole requested window
and must have exactly as many entries as eligible reads. The published event
includes the native and applied byte. The generated HDI reads port `0x18a`
twice consecutively, stores each result in guest RAM, and also reads with the
second joystick selected to check the selection rule.
[Generated HDI witness](../../_tests/live/np2kai/marked_opna.py)
