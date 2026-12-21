# emucap — DeSmuME (Nintendo DS) adapter

The adapter that gives emucap Nintendo DS support. It **patches pinned upstream DeSmuME and builds its headless frontend**, and the
emucap **NDS bridge** attaches to the **ARM9/ARM7 GDB stubs** DeSmuME exposes to drive memory,
registers, stepping, and breakpoints over GDB-RSP. Same GDB-bridge shape as the PC-98 adapter.

## Architecture

```
emucap Core ──emucap protocol (TCP)──▶ emucap-desmume-nds-bridge ──GDB-RSP──▶ desmume-cli (headless)
                                                              ├─ 127.0.0.1:<arm9 port> = ARM9 stub
                                                              └─ 127.0.0.1:<arm7 port> = ARM7 stub
```

- DeSmuME is dual-CPU (ARM9 ~67 MHz / ARM7 ~33 MHz), so there is **one GDB stub and port per CPU**.
  The bridge attaches to both; tools route to ARM9 by default, and the `arm7` memory_type (or a `cpu`
  parameter) selects ARM7. The two GDB ports are OS-assigned free ports (override with
  `NDS_ARM9_GDB_PORT` / `NDS_ARM7_GDB_PORT`).
- Upstream `desmume-cli` unconditionally creates an X11 (`XInitThreads`) and OpenGL SDL window, so it
  won't start without a display. `patches/0001-headless-cli.patch` removes the X11/window/renderer
  setup and leaves only the emulate loop and the GDB stubs (gated on `#define HEADLESS_SPIKE`, the
  original preserved under `#else`). The adapter maintains these changes as an ordered source patch stack.

## Build

```sh
adapters/desmume-nds/build.sh
```

Clones TASEmulators/desmume into an emucap-owned work tree (`adapters/desmume-nds/work`) pinned to a
commit from `upstream.lock`, applies the ordered files in `patches/`, and builds
`desmume-cli` with meson
(`-Dfrontend-cli -Dgdb-stub`; the gdb-stub build disables the JIT and runs the interpreter). Because
later patches extend the same `gdbstub.cpp` regions, build.sh resets the tree and re-applies the whole
stack every build. A reused work tree switches to the locked revision while preserving build
outputs; the caller-supplied source stays unchanged. Point it at a read-only upstream checkout with `EMUCAP_DESMUME_SRC=/path/to/desmume`.

- Dependencies: `meson`, `ninja`, `sdl2`, `glib` (+ the system `libpcap` on macOS), and `git`.
- On macOS it builds with Apple clang (`/usr/bin/clang`) — build.sh normalizes a homebrew-LLVM environment.

## Launch

The agent brings it up with `launch(content_path=<rom.nds>, system="nds")` (the MCP tool). Internally:

```sh
adapters/desmume-nds/launch.sh <rom.nds> <EMUCAP_PORT> [EMUCAP_NAME]
```

The launcher starts desmume-cli headless (`--arm9gdb <p9> --arm7gdb <p7>`), waits for both GDB ports
to open, then attaches the bridge. **No NDS BIOS or firmware is needed** — DeSmuME's HLE BIOS and
direct-boot boot commercial ROMs.

Each accepted GDB connection has bounded send/receive waits. Packet transmission and ACK handling
share a two-second total deadline and at most three attempts; a timeout closes only that GDB
connection and resets the packet reader so a replacement bridge can attach without restarting
DeSmuME. Socket sends suppress `SIGPIPE`, so a peer reset also closes only the failed GDB connection.

Each ARM listener authenticates up to eight nonblocking candidates while continuing to service its
control channel. An unauthenticated arrival may replace the oldest unauthenticated candidate. A
candidate that has proved the launch token keeps its remaining two-second ACK flight; when all
slots are in that state, the listener rejects the new arrival. Only the final ACK installs one
debugger owner, and installation closes every other candidate.

## System and content

- System name: `nds` (aliases `ds`, `nintendo-ds`, `desmume`). Content extension: `.nds`.

## memory_types

`status.memory_types` is authoritative. The current profile exposes:

| memory_type | routed CPU | meaning |
|---|---|---|
| `main` | ARM9 | Main RAM `0x02000000`+ (4 MB, shared by ARM9/ARM7). Game state lives here. |
| `arm9` | ARM9 | The full ARM9 bus (offset = absolute address). |
| `arm7` | ARM7 | The full ARM7 bus (offset = absolute address). |

## Buttons

`a` `b` `x` `y` `l` `r` `start` `select` `up` `down` `left` `right`. Aliases `enter`/`return`→`start`,
`l1`→`l`, `r1`→`r`. The microphone is not injected by name. **The touchscreen is a separate `touch`
tool (screen coordinates)** — see Tier 2.

## Tool availability — Tier 1 / Tier 2 / Tier 3

**Tier 1 (through the GDB stub)**: `read_memory` / `write_memory` (RSP `m` / `M`), `get_state` (ARM
registers r0-r15, pc, sp, lr, cpsr via `g`), `step(unit="instructions")` (`s`, backed by the
adapter's `step_instructions` wire method), `set_breakpoint`
(exec = `Z0`), `clear_breakpoint`, `pause` / `resume` (break / `c`), `poll_events`.

**Tier 2 (outside GDB — custom RSP hooks owned by the fork, `patches/0002-emucap-hooks.patch`)**:
- `screenshot` — the fork's `qEmucap,ss` encodes `GPU->GetDisplayInfo().masterNativeBuffer16` (both
  256×384 screens) to PNG (zlib) and returns it base64. The bridge returns `{png_base64, width:256,
  height:384}`. Headless skips the draw, but the GPU render result is still in the buffer — only the
  backlight scale is omitted.
- `set_input` / `press_buttons` — button name → 12-bit mask → the fork's `QEmucap,input:<mask>[,<frames>]`.
  The fork folds the override in `NDS_beginProcessingInput` every frame (beating the front end's
  per-frame reset). Injected on ARM9. press_buttons' frame countdown only advances while the emulator
  runs, so resume/continue to let the frames elapse.
- Adapter wire `touch` — touch the bottom screen (256×192) at `(x, y)`. The fork's `QEmucap,touch:<hexX>,<hexY>[,<hexframes>]`
  (or `:release`) → `NDS_setEmucapTouchOverride` folds it every frame in `NDS_beginProcessingInput`
  (applied by `NDS_applyFinalInput`), symmetric with the button override. `frames>0` presses for that
  many frames then lifts (a tap), `release:true` lifts, and with neither it holds until the next touch.
  Control MCP presents those distinct effects as input-drawer `hold_touch`, `release_touch`, and
  `pulse_touch_while_running`; the ambiguous wire name is not agent-facing. This is screen-coordinate
  touch, distinct from button `tap`. Required to get past touch-only titles (e.g. Love Plus).
  `patches/0005-emucap-touch.patch`.

**Tier 3 (custom RSP hooks, `patches/0003-emucap-state-disasm.patch`; call_stack is bridge-only)**:
- `save_state` / `load_state` — the fork's `QEmucap,{save,load}state:<hexpath>` calls DeSmuME's native
  `savestate_save` / `savestate_load` (saves.cpp). The path is hex-encoded to be RSP-safe. Returns
  `{path, status}`. A savestate is global state (both cores + PPU/SPU), so it rides the ARM9
  connection — call it while stopped. Native geometry chunk 5 preserves distinct pending/applied
  lists and latched render state, rebuilding derived clipping without guest advancement. Legacy
  chunks 0–4 remain readable with their original rendering-state limitations.
- public `probe` — Control freezes the shared scheduler, loads the global state, advances the exact
  ARM9 VBlank clock, and reads memory while holding one generation link. It is a real atomic
  operation even though the RSP fork has no separate `probe` packet.
- `disassemble` — the fork's `qEmucap,disasm:<addr>,<count>[,<mode>]` decodes instructions with
  DeSmuME's disassembler tables (`des_{arm,thumb}_instructions_set`) and returns `<addr>|<opcode>|<text>`
  lines base64-encoded. With no mode, ARM/Thumb is chosen from the CPU's CPSR T-bit (force with `arm` /
  `thumb`). The bridge parses `[{addr, bytes, text}]` (`bytes` is little-endian memory order). Route the
  CPU with the `cpu` parameter (ARM9 default).
- `call_stack` — **bridge-only, best-effort, no fork change**. Reads pc/lr/sp/r11 via `g`, then
  frame0=pc, frame1=lr, and walks the ARM APCS r11 frame-pointer chain (`[fp-4]`=saved lr,
  `[fp-12]`=saved fp) via `m`. It ends shallow when the game doesn't keep r11 as a frame pointer — the
  reply carries `method:"lr+fp-walk (best-effort)"`, a `note`, and an `in_code_region` flag per frame.
- `reset` — the fork's `QEmucap,reset` calls DeSmuME `NDS_Reset` (a power cycle). ARM9 returns to
  `0x02000800`, ARM7 returns to `0x02380000`, and both stay halted (stub breakpoints survive the
  reset).
- `step(unit="frames")` — `patches/0011-emucap-vblank-frame-step.patch` advances the shared NDS
  scheduler by exactly the requested number of emulated VBlank-start boundaries. Both ARM9 and
  ARM7 return frozen; a pausing breakpoint on either CPU interrupts the request before the target
  and reports the partial count. This device clock is independent of host rendering and therefore
  works in headless and display modes.

The MCP `tap` and `hold_until` composites use that exact frame step and return frozen after releasing
their transient input. Raw wire `run_frames` remains unsupported because it has running-terminal
semantics and would duplicate the clearer exact-step path. Also unsupported: `watch_register`,
`set_trace` / `get_trace`, and `break_on_reset`. `status.capability_notes` is authoritative — the
interface doesn't accumulate caveats: names are shared, availability is in `status`.

## Dual-CPU execution model (important)

DeSmuME exposes separate ARM9 and ARM7 GDB endpoints, but both CPUs share one execution scheduler.
They therefore transition together: a session is either running on both CPUs or frozen on both.
The fork keeps both stub states synchronized without sending duplicate stop packets.

- `resume` and `pause` use the ARM9 endpoint by default and change both CPUs' execution state.
- `cpu:"arm7"` selects the ARM7 debugger endpoint for the operation; it does not create an
  independently running ARM7.
- `resume(cpu:"both")` remains a compatibility alias. It sends one ARM9 continue packet, not one
  packet per endpoint.
- Frame-unit `step` is initiated through ARM9 (`cpu:"arm9"`, the `both` alias, or omitted), but it
  always advances the shared scheduler and observes breakpoint preemption from both endpoints.
- A breakpoint or instruction step on either CPU stops the shared scheduler and leaves both
  endpoints available for inspection.

Reads, writes, registers, disassembly, breakpoints, and stepping are still routed to a selected CPU.
A temporary routed stop guards shared Main RAM without a second interrupt, then restores the
session's prior running or frozen state. `status.cpus` reports both endpoint states explicitly.

The native `qEmucap,haltstate` query returns `HALT|1|parked|<hex VBlank clock>`
when both CPUs are stalled and the shared scheduler has entered its debugger idle
gate. Otherwise it returns `HALT|1|running|<hex VBlank clock>`. Publication and
readback share the scheduler mutex. Resume invalidates the proof before releasing
the CPUs. Managed launches negotiate this proof before advertising frame-request
cancellation (50 ms control service, 5000 ms stop/cleanup bound). Cancellation
watches both CPU endpoints, verifies exact partial VBlank progress, and releases
parent-owned input with native readback. Controller loss runs the same cleanup;
a replacement controller must recover the unfinished parent before mutating it.

## Batched memory and execution speed

Batch payloads are acquired by one native command into a private response buffer. The bridge
validates its full length before exposing any ranges. Native stop epochs remain stable across
repeated reads and pacing queries at the same halt. A pacing failure after an attempted mutation
terminates the control channel with the last verified policy. Follow the recovery action in
`status` before issuing further commands. It does not claim that the emulator process exited or
that guest progress was undone.


`read_memory_batch` reads up to 64 ranges (8 KiB total in one RSP response) of `main` at the frozen shared scheduler; the
`arm9`/`arm7` bus views are not batch windows because they reach MMIO. `debug.execution_speed`
sets an integer 1–10000 percent of the DS refresh (59.8261 Hz) or unlimited; the disabled limiter
or a held boost key reads back as unlimited. Patch 0012 paces the CLI frame loop in 10 ms slices
that end on a pause or a policy change. Pacing and override-counter queries are answered while the
guest runs, so status polling does not pause a slow guest. `status.frame` is the VBlank clock, and
a frame step that spends the host budget returns `reason: "host_deadline"`.

## Operational notes

- **Halt-on-start**: the stubs start stopped. Drive with `resume` / `step` after the bridge attaches.
- **Ignores SIGTERM**: desmume-cli doesn't die on `kill` (SIGTERM) — the launcher escalates to SIGKILL.
- **Interpreter**: the gdb-stub build disables the JIT (same as Flycast).
- **`M` (write) reply**: DeSmuME performs the write but answers `M` with an empty packet, not "OK" —
  the bridge treats an empty reply as success and only an `E` code as failure.

### ARM9 and ARM7 scheduler coordinates

When both endpoints advertise clock version 1, a shared debugger park allows each core's
registers, ARM/Thumb state, scheduler tick and processor scheduling cursor to be read under
the scheduler mutex. Read `processor_observation` from `get_state(cpu=arm9|arm7)`.
Both cursors use the scheduler tick domain. ARM9 instruction costs advance its cursor directly,
and ARM7 instruction costs advance its cursor by twice their value. Idle or bus wait can also
advance a cursor. The cursor measures scheduling progress across stops. Comparing clocks requires
the same launch and epoch. Reset and restore begin new epochs. A single-core or unparked read
can return ordinary CPU registers without this observation.

### ARM9 and ARM7 instruction stops

With patch 0026 the two interpreter endpoints advertise `DEC1`. The bridge reports
`instruction_stop_capability` when both endpoints also supply scheduler coordinates.
Every acknowledged instruction in a managed `step` is checked. The result's
`instruction_observation` describes the final decoder input, including the core,
PC, ARM or Thumb mode, width, opcode, scheduler cursor at dispatch, epoch and launch.
An ARM conditional instruction reaches the decoder even when its condition fails.

An execution breakpoint freezes the opcode just read by the core and the registers
at that prefetched PC. Its `trigger_dispatch_start` tick identifies the preceding
instruction that caused the fetch. The native hook checks breakpoint metadata after
the original MMU read. Debugger restart, state restore and JIT paths do not emit this
fetch observation. The observation carries a CPU address. Recovering a cartridge
file offset for code copied into RAM requires independent provenance evidence.

Run `python3 _tests/live/nds/instruction_stops.py --output <new-directory>`
with the release MCP and managed host installed. The generated dual-core program
checks both decoder modes, changes RAM after prefetch, and repeats each step after restore.

### VBlank-fenced interpreter recording

Patch 0027 counts each prefetched guest opcode at interpreter dispatch. ARM9 and ARM7
have independent ordinals and scheduler ticks. A third ordinal follows the actual
order in which the scheduler invoked the two decoders, including ties in tick time.
A conditional ARM opcode contributes a dispatch even when its condition fails.
WFI sleep, bus waits and exception entry advance the scheduler outside opcode
dispatch. The first decoded guest instruction in an IRQ vector receives its own row.

At VBlank start, after the hardware updates and before interrupt service or the next
guest slice, the native frame-step parks both CPUs. The fence carries the frame,
scheduler epoch, shared next ordinal, and each CPU's next ordinal and scheduler
cursor. Arming selects one or both CPUs for the next VBlank interval. The buffer
accepts up to 1,200,000 selected rows in total. Overflow and epoch changes invalidate
the interval. A parked save/load replay must reach a new VBlank before arming.

Each 220-byte little-endian row contains both ordinals, the selected CPU's scheduler
tick, decoder PC, prefetched opcode, width, r0–r15, CPSR, active SPSR and its
validity, user and FIQ r8–r14, and the SVC, IRQ, ABT and UND stack/link pairs.
The final five words are the FIQ, SVC, IRQ, ABT and UND SPSRs. Each bank projects
its active registers when selected by CPSR. In user/system mode the active SPSR
field carries zero with validity cleared. Decoder r15 contains PC+8 in ARM or
PC+4 in Thumb.

Run the native mixed-mode fixture with
`python3 _tests/live/nds/dual-dispatch.py --binary <desmume-cli> --output <new-directory>`.
Pass `--interrupts` for the shorter VBlank IRQ, both CPU sleep paths, FIQ banking,
condition-failed ARM, single-CPU filtering, restore and overflow fixture.

### Keypad reads during ARM instructions

Patch 0028 adds an optional pair of event classes to the joint interpreter
recording. Select `nds_key_read_with_cpu` and `nds_key_read_fence` with
`nds_scheduler_instruction`, its fence and both frame events. Each read follows
its owning dispatch in the stream. It carries the CPU, local and scheduler
ordinals, PC, decoded opcode, dispatch-start tick, aligned address and width,
original bus word, replay mask and the word returned to the guest. The
`desmume.dispatch_order` clock orders the two CPUs. The CPU tick locates the
owning instruction in `desmume.scheduler`.

Both CPUs read KEYINPUT at `0x04000130`. ARM7 also reads EXTKEYIN at
`0x04000136`. Byte, aligned halfword and aligned word transactions are
retained, including the companion register bits of wider transactions.
Replay may change the ten active-low KEYINPUT buttons or ARM7 EXTKEYIN X/Y.
Pen contact, lid, debug, reserved and companion bits must match the native
value. Touch coordinates come through the SPI ADC on a separate path.

At a verified VBlank, `read_input_polls` returns the generation cursor and
the most recent joint capture's retained reads. Use the reported selector
and full controller word with `queue_input_poll_replay` before the next joint
frame. Queues accept at most 1,024 entries and require the exact scheduler
position, epoch and read count when recording starts. A native frame buffer
holds 16,384 reads. Overflow or a replay mismatch makes the capture
incomplete. Per-read replay changes the value delivered by the CPU data-read
path. Frame input state and KEYCNT interrupt evaluation use their existing
input paths.

The native witness `_tests/live/nds/key-reads.py` checks independent interpreter rows
and the values stored in each CPU's RAM. The managed witness
`_tests/live/nds/key_reads.py` checks the published archive and rejects
rehashed mutations to the CPU, clock, mask, sequence and closing count.

### Accepted hardware IRQs and exception returns

Patch 0029 exposes `debug(operation="read_irq_transitions")` on a managed
interpreter parked with both CPUs. Each page holds up to 32 entries from the
current launch and scheduler epoch. Omitting the cursor starts at
`first_retained`. Pass the entire `next_cursor` to continue. The native ring
retains the latest 1,024 transitions. A positive `first_retained` counts evicted
entries in this epoch. A stale, evicted or foreign cursor fails.

An acceptance records the interrupted PC, prefetched vector PC and opcode,
both CPSRs, IRQ SPSR/LR and the IF, IE and IME values used by the scheduler.
The acceptance predicate is `(IF & IE) != 0 && IME != 0 && CPSR.I == 0`.
The CPU timer and the next global and CPU dispatch counters are sampled at
acceptance. Both CPUs can accept at the same tick and next global ordinal.
Read the transition sequence to determine their native order.

A return records the ARM instruction that actually restored SPSR to CPSR
while executing in IRQ mode, its global and local dispatch ordinals and its
destination PC before prefetch. Its tick belongs to the start of that
instruction. The decoder hook covers data processing with S and PC as
destination, and LDM with PC and status restoration. Device request assertion,
DMA and the retirement tick are outside this history.

The native witness `_tests/live/nds/dual-dispatch.py --interrupts --irq-transitions`
compares both vector entries and returns to independently read instruction
rows. The managed witness `_tests/live/nds/irq_transitions.py` checks pagination,
masked pending requests on each CPU, eviction and save restoration.

### Comparing games that read the real-time clock

Ordinary launches read the host clock. A cartridge can branch on a single bit of an ARM7 clock read, even when both runs have the same instruction counts. For a comparison across fresh processes use `launch(system="nds", content_path=..., display=false, start_frozen=true, execution_profile="nds_fixed_rtc")`. Rebuild the CLI and the bridge for this profile. The previous 0037 CLI can still run with the ordinary host clock.

The 0038 interpreter starts the RTC at 2000-01-01 00:00:00. It advances by one second every 67,027,964 scheduler ticks, wraps after the two-digit year range, and follows the saved scheduler on restore. The bridge confirms the clock at direct entry. Check `status.launch_start.execution_profile` and `conditions_sha256` before advancing. The firmware manifest includes `rtc="NRTC1"`, so verified saves and campaigns distinguish the two clock sources. The profile controls the RTC only. Validate the actual dispatch stream for each comparison.

Patch 0039 makes the Windows headless CLI recognize both slash styles. The guest receives the cartridge filename under fat:/ on all hosts. Keep the filename the same when comparing runs across hosts. A cartridge can read the argument length before the first frame even if it never opens a file.

Run `python3 _tests/live/nds/rtc_clock.py --binary DESMUME_CLI --output NEW_DIRECTORY` to check serial reads made by a generated ARM7 guest before and after restoring a save. Use `_tests/live/nds/dispatch_recording.py --fixed-rtc --content GAME.nds --binary DESMUME_CLI --output NEW_DIRECTORY` to compare two one-frame windows with an independent two-frame run.

### Direct cartridge entry on both CPUs

With the 0030 POSIX interpreter, managed `launch(system="nds", start_frozen=true)` parks the scheduler after HLE cartridge loading and both native prefetches. Before either CPU dispatches, `status.launch_start` identifies each CPU's PC, opcode and width. The header entry bit selects ARM or Thumb. This origin covers direct boot with the internal firmware profile.

To record from that park, select `frame_boundary`, `nds_scheduler_instruction`, `nds_scheduler_launch_fence` and `frame_completed` with `origin="launch_first_instruction"`. The first frame ends at the first VBlank. The native hook arms once per launch. A guest advance, a state restore or a debugger write consumes the original boundary, including a write that leaves memory bytes equal. Saving at the park preserves the boundary. Subsequent windows use `next_frame_boundary` and `nds_scheduler_instruction_fence`.

`verify-instruction-campaign` checks the first dispatched opcode, width and PC separately for each CPU, both local ordinals starting at zero and the global dispatch order through later windows. The opening and closing fences retain both boot entries. `emucap compare-nds-cartridge-entry BUNDLE --manifest-sha256 DIGEST --rom CARTRIDGE` verifies this trace and the full cartridge SHA-256. For each CPU it reports the header segment, the raw file word and whether it matches the observed word. The offset is null when the entry is outside that CPU’s declared load range. This comparison covers the initial words only. [Generated ARM, Thumb and optional user-supplied cartridge witness](../../_tests/live/nds/direct_entry.py)

### Bounded IRQ transition archives

On a managed NIRQ1/NDT1 interpreter, select `frame_boundary`, `nds_scheduler_instruction`, `nds_scheduler_instruction_fence`, `nds_irq_transition`, `nds_irq_transition_fence` and `frame_completed` in one `record_window` with `next_frame_boundary` origin. The bridge samples the native IRQ cursor at both parked VBlank endpoints. Each frame records every transition in the half-open sequence interval, including a pair of equal fences when no interrupt occurs. Native patches 0029 and 0030 read the 1,024-entry ring, and report loss when the opening sequence has been evicted. Patch 0031 adds a separately negotiated NIRQ2 frame archive. Its joint start atomically arms the CPU and IRQ buffers at the selected VBlank. At the next VBlank the bridge checks the independently advancing IRQ cursor against the retained native sequence range before publishing. The IRQ buffer takes up to the requested event limit, capped at 1,200,000 transitions per frame. A full buffer with additional transitions makes the window incomplete. The interactive history retains its original 1,024 entries. Keypad and IRQ recording are separate joint profiles. A mixed request is rejected before stepping.

Accepted IRQ rows precede the next global dispatch and retain the affected CPU’s next local ordinal, its native acceptance timer, pending/enabled flags, IME, previous CPSR, IRQ banked LR/SPSR and the prefetched vector instruction. The other CPU may run before the selected CPU enters the vector. IRQ returns follow the instruction that actually restored the SPSR from IRQ mode. They retain that instruction’s global/local ordinals and starting CPU tick. The envelope tick counts global dispatches at the insertion point. The payload CPU tick uses the affected processor's scheduler clock.

`emucap verify-instruction-trace BUNDLE --manifest-sha256 DIGEST --require-nds-irq` verifies both dispatch streams, native IRQ counts, transition ownership, frame fences and the next observed CPU dispatch. Its `nds_irq` receipt lists counts in ARM9, ARM7 order. `verify-instruction-campaign` joins adjacent cursor intervals and checks pending targets at window seams. A transition at the end of a capture can leave its destination dispatch outside the captured interval. IRQ history observes CPU acceptance and architectural exception returns. It does not identify every peripheral request, masking change or DMA operation.

The generated witness records enabled VBlank interrupts, executes the same return opcode in FIQ mode, checks IME-disabled zero-event frames, restores a save, and rejects rewritten manifests with false transition coordinates. The timer storm witness checks dense delivery and recovery after a small native capacity. Use `--legacy-ring` for the earlier overwrite behavior. [Joint archive witness](../../_tests/live/nds/irq_recording.py) · [Ring overflow witness](../../_tests/live/nds/irq_ring_overflow.py)

### Native recording immediately after state load

Patch 0032 exposes NDSR1 on the interpreter. After a successful load with both CPUs parked, `qEmucap,savedPosition` returns the current public frame, epoch, global dispatch ordinal, each CPU’s ordinal and scheduler tick, master tick, guest key-read count and each lane’s prefetched PC, opcode and width. The public counters belong to the current launch. The processor ticks and prefetch values come from the restored state. An IRQ can select a handler before a prefetched instruction executes.

`qEmucap,savedStart` arms the joint instruction stream through the next VBlank. `savedStartKeys` additionally observes key reads. Append a colon and the regular NDK1 plan to replay those reads. Arming consumes the restored opening. A guest resume, debugger memory write or failed restore also invalidates it. The ordinary VBlank API continues to report `OFF_FENCE` until a VBlank occurs.

The native test compares the saved file's CPU and sequencer chunks with the parked cores. It compares each first restored interval with the original execution, including the global order and both local register streams. For the VBlank save it also varies the replayed keypad bits and checks the bytes each CPU stores in RAM. Run with `--saved-interval` to exercise 0032. [Restored scheduler test](../../_tests/live/nds/restored-scheduler.py)

Patch 0033 embeds the cartridge and firmware digests in new state files. A managed frozen `save_state` returns the file digest, length and `saved_scheduler`. Hash-verified restore checks both CPU chunks, including banked registers, against a fresh serialization of the restored machine. Ordinary loading remains available for older saves. [Managed save and restore test](../../_tests/live/nds/saved_scheduler.py)

With patch 0034 the joint external-save recording accepts the two saved pipelines plus the separately observed first dispatch. The optional `nds_key_read_replay_v1` plan spans VBlanks and supplies keypad bits for reads issued by either core. The offline reader compares the declaration, event ownership, actual response and native opening and closing counts. [Independent launch and replay test](../../_tests/live/nds/saved_campaign.py)

### Joint CPU and main RAM DMA recording

Patch 0035 adds an optional joint interpreter recording profile. Use `next_frame_boundary` with `frame_boundary`, `nds_scheduler_instruction`, `nds_scheduler_instruction_fence`, `nds_main_ram_dma_beat`, `nds_main_ram_dma_fence` and `frame_completed`. Each beat represents an actual DMA read and returned write, both naturally aligned within canonical main RAM (`02000000–023fffff`), with matching destination readback. ARM9 DTCM overlays, main RAM mirrors, peripheral endpoints and other memory regions are outside this profile.

Each event identifies the initiating controller, channel, mode, transfer width, source, destination, value and position in the native copy batch. Its envelope tick is the next joint dispatch ordinal. The payload carries both CPUs’ next local ordinals and the scheduler service tick. Multiple beats serviced in one callback can share that tick. The recording establishes service order relative to the two CPU instruction streams. Bus latency between individual beats, DMA completion interrupts and later writers require separate observations.

Native fences count qualifying writes independently of archive delivery. A frame with no such writes has equal opening and closing counts. Overflow beyond 65,536 retained beats per VBlank makes the window incomplete. The strict CLI flag `verify-instruction-trace --require-nds-dma` requires this coverage, and `compare-instruction-campaigns` compares the ordered dispatch and DMA streams across window partitions. The generated guest programs DMA on both CPUs, reads back main RAM, exercises a DMA-disabled control and checks that rewritten event coordinates fail verification. [Managed witness](../../_tests/live/nds/dma_recording.py) · [Native loss and readback witness](../../_tests/live/nds/dma-beats.py)

`emucap lookup-nds-dma-dispatch BUNDLE --manifest-sha256 DIGEST --address PC --ordinal N` compares a dispatched instruction at a canonical main RAM PC with earlier DMA writes in the same sealed window. Use the global scheduler ordinal for either CPU. For each ARM or Thumb opcode byte, the receipt identifies the most recent qualifying DMA beat covering that address and compares its little-endian byte with the dispatched byte. Overlapping writes can give different source beats for different bytes of the same instruction. A byte with no recorded prior DMA has null beat and comparison fields. A matching byte establishes equality. A subsequent CPU store or an instruction already present in the pipeline requires a separate observation to establish which write supplied the instruction.

Use `emucap lookup-nds-dma-dispatch-campaign INDEX --address PC --ordinal N` when a DMA write may be in a preceding window. It verifies the same native CPU and DMA seams as `verify-instruction-campaign` and returns the manifest chain digest. Each source beat and dispatch includes its frame. In the two-field guest, ARM9 and ARM7 execute a byte changed by the CPU after the previous field's DMA. The joined windows and an independent continuous recording return the same byte comparisons. Looking up only the second window returns unknown for each source lane. [Guest and split-window controls](../../_tests/live/nds/dma_executable.py)

### Main RAM word writers

On a frozen interpreter guest, debug operation `nds_main_ram_writer` accepts
`{"action":"start","address":33685504,"capacity":64}` for one aligned 4-byte
word in `0x02000000`–`0x023FFFFF`. Advance the guest and call
`{"action":"finish"}`. The observer follows the physical word through every
main RAM mirror on both CPUs. The capacity covers 1–4,096 combined commits,
code services and dispatches.

Each ARM9 or ARM7 dispatch in the word refers to the code read that supplied
its opcode. That service names the last observed writer of each byte: a CPU
instruction with its PC and ordinals, a DMA beat with its channel and source
address, or `cpu_other` for a bus write outside an instruction. A later store
does not change the writers of an instruction the CPU already holds. A byte
untouched since the interval opened has no writer. A dispatch whose code read
preceded the interval reports `fetched_before_interval`. Ticks are DeSmuME
scheduler ticks.

A state load, a debugger memory or register write and a capacity overrun
invalidate the open interval; `finish` then fails and closes it. `cancel`
discards it. The reply lists at most 128 dispatches and counts the rest in
`omitted`. This is a live one-word observation that starts with an empty
write history. Words overlapping the current DTCM region are refused.

### DMA completion requests and CPU IRQ acceptance

The 0036 interpreter offers a separate joint VBlank profile with `frame_boundary`, `nds_scheduler_instruction`, `nds_scheduler_instruction_fence`, `nds_dma_irq_transition`, `nds_dma_irq_fence` and `frame_completed`. Each lifecycle row records one of three native operations: a DMA channel stopping after its scheduled latency, a write-one-to-clear operation that cleared at least one pending DMA bit, or successful CPU IRQ entry. The stream captures stops even with channel IRQ generation disabled, and CPU acceptances even when the source is unrelated to DMA. The main-RAM beat counter samples the existing 0035 counter across both CPUs. Individual data-copy rows remain available in the 0035 profile.

A stop records its CPU and channel, whether it requested an IRQ, and the IF register before and after the request. A CPU acceptance records the IRQ controller's pending and enabled bits, IME, the interrupted PC and CPSR, the prefetched vector opcode, and both the scheduler and accepting CPU clocks. The event's position relative to instructions uses the actual next joint and component dispatch counts. Each frame seals an independent lifecycle counter, capped at 65,536 retained transitions. Strict verification checks the accepting CPU's next vector dispatch including IRQ LR and SPSR. If the interval ends before that dispatch, the strict verifier rejects the interval.

`source_sequence_plus_one` identifies a unique DMA request when exactly one IRQ is eligible and that channel raised its previously clear IF bit. A second request while the bit remains pending makes the individual source ambiguous. Acknowledging the bit or starting a new scheduler epoch clears its ownership. A zero value makes no unique attribution. A link to a request preceding the opening fence is retained as an opening condition, which the campaign verifier checks against an adjoining window when available. The `nds_dma_irq` receipt exposes these conditions and reports completions, requests, acknowledgments, accepted IRQs and uniquely linked acceptances per CPU. [Native masked and disabled controls](../../_tests/live/nds/dma-irq.py) · [Managed cold split, coalescence and rehash controls](../../_tests/live/nds/dma_irq_recording.py)

### Compare an executed DS instruction with the cartridge image

`emucap lookup-nds-executable-fetch BUNDLE --manifest-sha256 DIGEST --rom FILE --address PC` accepts complete joint ARM9/ARM7 interpreter intervals from the managed direct-cartridge profile. It compares actual ARM words or Thumb halfwords at the specified even PC with the supplied raw image. The lookup hashes the entire cartridge while retaining at most four bytes from each candidate header segment. The receipt groups hits by executing CPU and instruction width, and retains first and last global/local dispatch ordinals, CPU ticks and opcodes for each match category.

For each byte in a declared segment, the nominal offset is `segment.rom_offset + (pc + byte_index - segment.load_address)`. For canonical shared main RAM (`02000000–023fffff`), both header segments can supply candidates. Elsewhere the lookup considers the executing CPU’s own header segment at the literal guest address. Null byte offsets mark partial coverage, and `no_full_raw_match` includes differing words and addresses without a complete candidate. `hits=0` means the joint interval contains no dispatch at the requested PC.

DeSmuME direct boot copies the ARM9 header segment, then the ARM7 segment, and can substitute a decrypted secure-area word for an ARM9 ROM read in the file range `4000–7fff`. The receipt compares original file bytes and flags that range. It leaves mirrors, overlays, guest relocations and the identity of the last writer unresolved. For example, both segments can contain the same opcode, or CPU/DMA stores can replace or reproduce a word before execution. [Generated overwrite, shared-segment and optional retail witness](../../_tests/live/nds/executable_fetch.py)

For a specific executed instruction, add `--typed-ordinal N` to `lookup-nds-executable-fetch`. Supply the virtual PC and the global ordinal in the joint recording. The lookup selects ARM946E-S or ARM7TDMI by the executing CPU, and ARM or Thumb by the recorded CPSR.T. The receipt contains the actual fetched bytes, their typed decode, static control targets and any nominal header segment matches. Thumb long calls require both halfwords in this window, consecutive on the same CPU, with the expected intermediate LR. A target in the receipt describes the instruction's static control semantics. [Native mixed-mode witness](../../_tests/live/nds/typed_dispatch.py)
