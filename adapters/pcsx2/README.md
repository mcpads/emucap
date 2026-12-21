# emucap — PCSX2 (PlayStation 2) adapter

The PlayStation 2 adapter patches a pinned PCSX2 revision and uses a separate Rust bridge.
The patches extend PCSX2's local PINE protocol with launch-bound mutual authentication and bounded,
terminally acknowledged control operations; the bridge translates those operations to the emucap
protocol.

`status.methods`, `status.memory_types`, and `status.contracts` are authoritative for a live
session. Stock PCSX2 is rejected because its PINE surface does not provide the host-control
operations this adapter requires.

## Build

```sh
adapters/pcsx2/build.sh
```

The script checks out the revisions pinned by `upstream.lock`, applies the patch stack, builds
PCSX2 and `emucap-pcsx2-bridge`, and writes an `emucap-pcsx2-build.json` sidecar. The separate
PCSX2 patches repository is pinned by commit and tree hash; its `patches` tree is packed with a
fixed timestamp and verified before it is included as `patches.zip`. Launch accepts only a binary
whose upstream commits, host API, resource archive, and patch digest match the lock.

On macOS, PCSX2 recommends an x86_64 build on Apple Silicon. The build therefore uses PCSX2's pinned
x86_64 dependency set and runs through Rosetta. Xcode's Metal Toolchain is required; if `xcrun
--find metal` fails, install it with:

```sh
xcodebuild -downloadComponent MetalToolchain
```

The Ninja build does not apply Xcode target-signing attributes by itself. The build script
ad-hoc-signs the local app with PCSX2's JIT entitlements and verifies the result. Without that step,
the process starts but fails while mapping EE and recompiler memory.

Windows builds use MSVC, preferring Visual Studio 2022, and target x64 on both Intel/AMD and
ARM Windows hosts. The dependency build uses the same target toolchain as PCSX2 and requires native
Python. Set `EMUCAP_PCSX2_PYTHON` to `python.exe` when it is not on `PATH`.

## BIOS and media

PCSX2 needs a BIOS dumped from a console owned by the operator. Set its absolute path before
starting the Control MCP:

```sh
export EMUCAP_PCSX2_BIOS=/absolute/path/to/your/ps2-bios.bin
```

The launcher accepts a 4–8 MiB regular file and references it in place. It does not search for,
copy, bundle, or commit BIOS files. Game images are also operator-supplied and remain outside this
repository.

## Launch and isolation

Use the MCP launcher:

```text
launch(content_path="/absolute/path/to/game.iso", system="ps2")
```

An ISO9660 `SYSTEM.CNF` containing a `BOOT2` entry can identify PS2 media automatically, but passing
`system="ps2"` is appropriate when the container is ambiguous.

Each port gets an emucap-owned PCSX2 data root, settings, memory cards, logs, cache, and private PINE
endpoint. The configured BIOS is referenced from its original location. The session UI language is
fixed to English so a fresh headless profile cannot open a missing-font download dialog, and audio
is muted. The operator's normal PCSX2 profile is neither read nor modified.

The launcher also creates a distinct native credential for the PCSX2 process and bridge. PINE
accepts no memory, execution, input, state or path-bearing command until both processes prove that
credential. Authentication candidates and their work are bounded, so a silent or malformed local
peer cannot indefinitely prevent the managed bridge from connecting. The credential is internal to
managed launch; users do not configure it.

There is no legacy shell launcher for this adapter. `bootstrap` and `launch_plan` report the Rust
MCP `launch` tool as the only supported launch path.

Follow the normal sequence:

1. Call `bootstrap`.
2. Call `launch_plan` with the image and `system="ps2"`.
3. Call `status` immediately before `launch`.
4. After `launch` returns, call `status` again and use only the reported surface.

## Tool surface

The adapter advertises:

- `get_rom_info`, `status`;
- frozen-only `change_media` for the two main memory-card slots;
- `read_memory`, `write_memory`, `find_pattern`, `dump_memory`, and atomic `probe`;
- `get_state`;
- `pause`, `resume`, and frame-unit `step`;
- `disassemble`;
- frozen-only `save_state` and `load_state`;
- `screenshot`;
- `set_input` and `press_buttons`;
- EE execution, read, and write breakpoints with event polling;
- frozen-state best-effort call stacks;
- synchronous reset.

The MCP server also exposes `tap` and `hold_until` when their dependencies are present. The adapter
does not advertise tracing, register watches, reset breakpoints, instruction stepping, or
`run_frames`. These methods must not be inferred from PCSX2's GUI or other debugger facilities.

### Memory and state

`memory_type="ee"` is the 32 MiB Emotion Engine RAM range, addressed from zero. Reads and writes
that cross `0x02000000` are rejected before reaching PINE. One request is bounded by the limits
reported in `status.contracts`.

`find_pattern` scans this same zero-based range and returns region-relative addresses.
`dump_memory` writes `ee.bin` and `regions.json`; the MCP server adds `state.json`. Both operations
freeze once for a coherent read when the guest was running and restore the original running state
before returning. Large dumps are streamed in bounded chunks and committed by rename.

`get_state` returns the EE PC, the low 64 bits of all 32 general-purpose registers, and HI/LO.
`disassemble(address, count)` takes a four-byte-aligned EE absolute address and uses PCSX2's EE
decoder.

`probe(state, frame, memory_type="ee", address, length)` keeps one bridge transaction across a
frozen state load, an exact bounded frame advance, and the final memory read. No caller-latency
window can enter between those operations; the result remains frozen.

### Breakpoints and call stacks

When the managed launch environment sets `EMUCAP_PCSX2_EE_ENGINE=interpreter`,
PCSX2 disables the EE recompiler in its generation-owned configuration. The
PINE reads the effective EE executor and cycle-rate setting on the CPU thread.
The bridge refreshes the capability for hello and status because PCSX2 can
change the executor when it applies per-ELF settings. At neutral cycle rate, exact interpreter execution hits carry a
`processor_observation` with the pre-instruction PC, clock epoch and native
`pcsx2.ee_interpreter_cycle_q3` coordinate. One unit is one eighth of a
modeled EE scheduler cycle. The value includes the interpreter's pending block
cost, which the whole-cycle scheduler counter publishes at branches. The next
instruction's cost has yet to be added. `get_state` publishes the same sample
when the VM owner confirms the CPU has parked at its recorded PC. Reset and
state decoding advance the clock epoch. Byte-access events, delay-slot proxy
stops, scaled cycle rates, IOP, VU and the EE recompiler have no instruction
clock in this contract. EE register projections retain the existing low 64
bits of each GPR, HI and LO.

The macOS x86_64/Rosetta synthetic ELF witness reached consecutive ADDIUs at
`0x00100000` and `0x00100004` at Q3 coordinates 1,926,758,436 and 1,926,758,445
in epoch 2. The low 64-bit register projections matched each parked read.
After loading the first stop's snapshot, the second PC and registers matched
again in epoch 3 at 1,926,758,454. The upstream archive stores the committed
EE counter but omits the interpreter's pending block cost. Compare clock
deltas within one epoch. The same fixture's delay-slot breakpoint at
`0x0010000c` parked on its preceding branch at `0x00100008` without a
clock attribution. Reproduce with `_tests/live/pcsx2-ee-clock.py --bios PATH
--output NEW_DIR`. Use `--default-engine` on a recompiler-capable host to
verify the default path's register stops and clock omission.

`set_breakpoint` supports exact EE execution addresses and read/write ranges in `memory_type="ee"`.
Read/write ranges are inclusive and limited to 64 KiB. PCSX2's native debugger always pauses on a
hit, so `pause_on_hit=false`, value or PC conditions, automatic savestates, and memory snapshots are
rejected before a breakpoint is armed. Read or write ranges of the same kind must be at least 16
addresses apart so one maximum-width EE access cannot match both; an ambiguous registration is
rejected before the native breakpoint set changes.

The bridge and native PINE owner each admit at most 128 retained registrations across exec/read/write.
Capacity returns after owned entries are cleared. Rejected additions preserve existing breakpoints;
GUI-owned breakpoints and internal stepping retain their separate ownership.

`poll_events` drains a bounded native queue. Each hit includes its kind, accessing PC, exact access
address and width, and the low 64-bit EE register snapshot captured at the hit. The queue retains up
to 256 hits and reports how many older entries were dropped. Breakpoints created through this
adapter are tracked separately from PCSX2 GUI breakpoints; clearing or disconnecting the bridge
removes only the adapter-owned entries.

`call_stack` requires frozen state and uses PCSX2's MIPS stack walker. Frames are returned from
outermost to innermost with `pc`, estimated function `entry`, `sp`, and `stack_size`. Optimized code,
damaged stacks, and incomplete symbols can produce partial results, so the response marks this
surface as best-effort.

### EE interpreter recording

The scalar contract introduced in host API 11 exposes `ps2_ee_instruction` and `ps2_ee_instruction_fence` through
`debug.record_window` on an owned EE interpreter launch with verified boot media,
BIOS and emulator identity. Use `next_frame_boundary`. Each opening and closing
fence pairs the CPU-thread VSync counter with the next absolute dispatch ordinal
in its native epoch and the EE Q3 scheduler clock. Wait-loop acceleration can
advance that clock without additional interpreter dispatches.

The probe copies the word returned by the interpreter's instruction fetch
before charging or invoking the decoded handler. Rows include both 64-bit halves
of all 32 GPRs and HI/LO, SA, the COP0 backing registers, lazy timer/performance
counter state, and the raw COP1 register file, control registers and accumulator.
The delay-slot flag follows decoded branch flow, including untaken ordinary
branches and annulled branch-likely slots. A cancelled virtual TLB fetch never
enters the decoder. A physical bus-fault fallback during opcode acquisition
invalidates the selected recording.

An optional native save-state member preserves EE interpreter block-cycle
phase, the previous wait-loop branch target and pending delay-slot context.
Loading starts a fresh ordinal epoch. Legacy states can still load and align
to the next observed VSync boundary. This contract covers the EE interpreter.
IOP, VU0/VU1 and the EE recompiler have separate execution engines.

Run `python3 _tests/live/pcsx2-ee-recording.py --bios BIOS --output FRESH_DIRECTORY`
for the generated ELF witness. Add `--content GAME.iso` to check real media.
The generated test independently launches both partitions of frames [240,242),
compares all 25,145 decoded rows, restores 12,550 rows at their original Q3
timestamps in a new epoch, and verifies one real TLB-handler entry for an
unmapped instruction fetch. It checks both halves of a known GPR, a COP1 raw
value, executed delay slots and an annulled slot. The real ISO witness recorded 339,425
dispatches and 45,870 delay slots across the same two VSync intervals. Both
partitions matched and its 169,700-row first interval replayed exactly from save.

For scalar rows the native capture limit is 1,120,384 dispatches per frame.
A direct game BIN dispatched 3,533,822 times in [240,241). The bounded producer
reported that count as lost and parked at frame 241. Pass
`--expect-native-overflow` to verify this negative case against the selected
input. The pinned CDVD reader accepts raw BIN sectors but cannot parse a CUE
track/index table. The launcher rejects CUE before starting PCSX2.
`--expect-unsupported-cue` checks planning and launch for that case.

### Full EE state in instruction blocks

Host API 12 adds `ps2_ee_instruction_block` with the same
`ps2_ee_instruction_fence` and Q3 clock. A capture selects one representation.
Each block starts with an absolute ordinal, tick and full state. It stores the
subsequent tick deltas and changed cells losslessly. The 292 little-endian
32-bit cells follow the scalar contract's register order, including both halves
of each 64-bit value. Each block carries at most 4,096 dispatches and 24 KiB of
encoded data. The native frame buffer stops on either 16 million dispatches or
512 MiB of encoded data. The producer and receipt reader reconstruct the row
counts against the independently sampled native fences.

Run `python3 _tests/live/pcsx2-ee-blocks.py --bios BIOS --output FRESH_DIRECTORY`
to compare every decoded register and tick against scalar output from the same
save. Pass `--content GAME.bin --start-frame 240 --minimum-rows 3500000` for a
dense real-media interval. In the checked frame the native ordinal advanced
from 571,098,346 to 574,632,170. All 3,533,824 dispatches fit in 1,585 blocks
and 78,339,610 event-stream bytes with zero drops. The generated ELF's
12,550-dispatch frame occupied eight blocks and matched every scalar cell and
Q3 timestamp after restoring its save.

### Restoring the first EE dispatch at a marked VSync

API 13 adds `external_save_alignment` for EE instruction blocks. At a settled
CPU-thread VSync, `save_state` with `mark_external_origin: true` saves the
original native ZIP in a pending envelope. Its internal origin member records
the source field, absolute Q3 tick, next dispatch ordinal and parked PC. The
reader checks the parked PC and tick against the serialized EE registers and
interpreter phase. Both direct SIO memory-card slots are bound by their
guest-visible sector bytes, size and native running checksum. Marking requires
settled file cards or empty slots and disabled multitaps.

Use `debug.calibrate_saved_dispatch` in a different managed interpreter with
matching media, firmware, build, runtime resources and cards. Supply the pending
`path` and a fresh `output_path`. Calibration restores the original ZIP and
observes the first decoded word, its Q3 timestamp and the full 292-cell state.
The source debugger stays parked during marking. A previously restored ordinary
state can be marked after the next actual VSync.

`emucap inspect-ps2-save FILE` reads the calibrated declaration. Pass its result
as `save_start` to `debug.record_window` with `external_save_alignment`,
zero alignment frames and the four classes `frame_boundary`,
`ps2_ee_instruction_block`, `ps2_ee_save_fence` and `frame_completed`.
The producer restores on the CPU thread and arms without a guest step. Both
CPU fences carry the original envelope SHA-256. An observed first state that
differs from calibration invalidates the recording.

`_tests/live/pcsx2-ee-marked.py --repo REPO --bin BIN_DIR --bios BIOS --output FRESH_DIR`
compares the original two VSync intervals with independently restored split and
continuous windows. Add `--native EXECUTABLE` to select a candidate or
`--content DISC.iso` to compare actual captured opcodes with the title's BOOT2
ELF in its ISO9660 image.

### Memory cards

`status.media_devices` advertises the two main slots as `mcd1` and `mcd2`. Runtime replacement
supports direct regular `.ps2` file cards in the session-owned `data/memcards` directory. Folder
cards and multitap slots remain observable where PCSX2 reports them but are not runtime-change
targets.

Call `change_media` only while frozen and provide exactly one of `path` or `eject=true`. The bridge
rejects cards outside the managed directory, symlinks, malformed files, and changes attempted while
PCSX2 reports memory-card I/O in progress. A busy response reports how many guest frames must pass
before a retry is safe. Release closes the writable card through PCSX2 before success; a failed
change attempts to restore the prior slot and reports whether rollback succeeded.

PCSX2 models insertion as an automatic eject window. A successful mount can therefore report the
backend file as mounted while `guest_present=false`, together with a `guest_transition` containing
the remaining emulated frames. `change_media` never advances those frames: choose an explicit
`step` or `resume` according to the intended terminal state. Another change is rejected while any
main slot still has such a transition, and changing one slot does not arm a transition on its
sibling. `sha1_at_attach` describes the mutable file at attachment time and is not a persistent
identity after the guest writes to it.

### Screenshot and input

`screenshot` captures the current GS output as PNG. A running guest is paused inside the native
request, captured synchronously, and resumed before the response; a frozen guest remains frozen.
The response binds the image to a stable emulator frame and the current launch generation.

Digital input uses DualShock 2 controller port 0. `set_input(buttons)` holds one replacement mask
until another `set_input` call, and `set_input([])` returns control to native input.
`press_buttons(buttons, frames)` applies the whole combination in one emulator-frame window,
accepts 1–240 frames, and releases the override before its terminal response. If the guest was
frozen, only the requested frames advance and the guest returns to frozen. If it was running, it
remains running. Native button changes observed during an override are restored when the override
ends.

### Execution and savestates

`pause` returns only after PCSX2 reaches a frozen state. That state persists until an explicit
resume, frame step, state load, or process exit; host wall-clock time does not advance the guest.

`step(count, unit="frames")` requires frozen state, accepts 1–5,000 frames, and returns frozen after
the requested frames complete. Native execution has a 250-second budget; the bridge emits `working`
responses while waiting. A debugger stop, external pause or exhausted budget returns `interrupted`
with the actual `advanced` count, and discards remaining native frame work before returning frozen.
`probe` accepts 0–5,000 frames and does not read memory after an interrupted advance.
Instruction-unit stepping is not supported. Split requests larger than 5,000 frames and wait for each
terminal response before issuing the next dependent request. Host API 5 introduced frame-counted terminal replies. The launcher accepts the pinned API 12 and API 13 builds.

`save_state` and `load_state` require frozen state and preserve it on return. Their paths must be
absolute. A running-state call fails before starting a save or load.

`reset` pauses first, performs PCSX2's reset synchronously, releases any controller override, clears
stale hit events, and returns frozen with `post_reset_pc`. Armed adapter breakpoints remain available
for the fresh boot; call `resume` when inspection or breakpoint setup is complete.

MCP requests may execute concurrently, so dependent operations are not ordered merely because their
JSON-RPC messages were sent in one batch. For sequences such as write → readback or load → inspect,
wait for the previous terminal response before sending the next request.

`get_rom_info` reads the running title's serial, version, CRC, and title through PINE. Hashing a
large disc image happens outside the request path; the response reports whether the SHA-1 is
pending, ready, unavailable, or failed.

### Batched memory and execution speed

Batch payloads are acquired by one native command into a private response buffer. The bridge
validates its full length before exposing any ranges. Native stop epochs remain stable across
repeated reads and pacing queries at the same halt. A verified native restoration reports `failed_restored` and keeps control available. An uncertain
pacing result terminates the control channel with a pre-command policy observation. Follow the recovery action in
`status` before issuing further commands. It does not claim that the emulator process exited or
that guest progress was undone.


`read_memory_batch` reads up to 64 ranges (64 KiB) of `ee` at the paused CPU thread.
`debug.execution_speed` sets the nominal speed to an integer 1–10000 percent or selects the
unlimited limiter (introduced in host API 8); turbo, slow motion and a fast-boot override read back as
`custom`. A set returns native previous/final policies captured in one CPU-thread operation.
The policy revision advances at native changes, including changes between queries.
The agent speed survives the settings reload a reset performs. The frame limiter sleeps
in 10 ms slices and serves CPU-thread requests between them, so status and input answer during a
slow frame without shortening it. `status.frame` is the frame counter, and a frame advance that
spends the host budget returns `reason: "host_deadline"`. The PINE socket lives under the runtime
home, so keep `EMUCAP_EMU_HOME` short enough for the Unix socket path limit.

## License boundary

The Rust bridge and launcher are separate processes licensed under the repository's
GPL-2.0-or-later terms. The PCSX2 patch stack modifies GPL-3.0-or-later source and is distributed
under GPL-3.0-or-later. This repository distributes source patches and a build recipe, not PCSX2
binaries, BIOS files, or game media.

Native GS snapshots include hardware target readback and the weave/MAD field
history used by deinterlacing. Loading validates the optional history trailer
before changing GS state and restores it without advancing guest frames. Legacy
states without the trailer start with empty presentation history. Reset clears
the field textures and their ring index. `_tests/native/ps2-deinterlace-history.py`
checks the trailer's exact round trip and malformed-input rejection; ordered
runtime images additionally verify the resumed renderer.

### DualShock2 response bytes at SIO2 FIFO publication

The API 14 EE interpreter profile can include the standard controller on port 0,
slot 0. Select `ps2_sio2_pad_response` and `ps2_sio2_pad_fence` alongside the
EE instruction block, its matching CPU fence and both frame events. The input
scope covers a completed SIO2 `01 42` transaction with an actual mode byte
`41`, `73` or `79`, the `5a` acknowledgement and both digital button bytes.
The recording counts the response when the emulator publishes those bytes to
the output FIFO. Direct writes and DMA carry separate flags. An IOP cycle and
the next EE dispatch ordinal locate the publication relative to native execution.
The EE scheduler Q3 tick accompanies each response. The IOP can drain the FIFO later.

The optional `pcsx2_sio2_pad0_replay_v1` plan supplies active-low 16-bit words
with selector zero. Bits 15–8 appear in response byte 3 and bits 7–0 in byte 4,
counting from the initial `ff`. Motors consume the guest's original input bytes.
The other response bytes retain the device's own analog and pressure values.
A full field can retain up to 8,192 responses. A request can supply up to 1,024
words across its fields. Missing or extra entries invalidate complete replay.
The capability requires a direct connected DualShock2, an inactive interactive
override and an inactive PCSX2 input movie. An ordinary frame or a calibrated
API 14 EE save can supply the opening fence.

Run `_tests/live/pcsx2-sio2.py` with a local BIOS to check the SIO2 output,
replay and guest RAM. The generated ELF submits `01 42` to the emulated IOP
register page and copies each five-byte response into a guest RAM ring. The
qualification interval from VSync 240 through 242 produced 20,774 EE
dispatches and 19 responses. The same two fields of Melty Blood Actress Again
produced 339,425 EE dispatches and two mode-79 responses. Both traces matched
across independent one-plus-one and two-field runs from the same marked save.

### Standalone EE ELF fetches

`emucap lookup-ps2-elf-fetch CAPTURE --manifest-sha256 DIGEST --elf BOOT.elf --address 0x81fc4`
compares each executed word at the selected virtual PC with the standalone ELF32 launch image.
Each byte reports its PT_LOAD file offset, zero-fill, overlapping segment or unmapped status. The
receipt includes delay-slot hits and differing live opcodes. Translation to physical memory and
disc sector history require separate observations. [Recorded EE delay slots and retail BOOT2](../../_tests/live/pcsx2-elf-fetch.py)

### Standalone ELF entry

API 15 can park the EE interpreter immediately before the first instruction of
a staged, fixed-address MIPS ELF32 executable. Select `pcsx2_elf_entry` and
`start_frozen=true` on a headless PS2 launch. The `launch_start` response gives
the loader entry PC, its word, the native VSync frame, the EE dispatch ordinal,
epoch and Q3 clock. The ordinal and clock include the preceding BIOS and EELOAD
execution. The supported entry range is aligned low EE RAM from $00080000
through $01FFFFFC, with all four bytes present in a unique PT_LOAD mapping.

Start the first window with `origin=launch_first_instruction` and the four
classes `frame_boundary`, `ps2_ee_instruction_block`, `ps2_ee_elf_entry_fence`
and `frame_completed`. This window includes the remainder of the current VSync
interval. Continue with `next_frame_boundary` and `ps2_ee_instruction_fence`.
Keep the native absolute frame in the campaign index. Entry admission checks
the staged ELF SHA-256 and first fetched word. Running the guest or writing EE
RAM before arming consumes that admission. On an untouched ordinary ISO boot,
use its advertised VSync and marked-save origins.

## IOP interpreter recording

Host API 17 adds the public `pcsx2_iop_interpreter` launch profile for hidden PS2 sessions.
It runs the EE and IOP interpreters and exposes a separate IOP-only `next_frame_boundary`
window. Request `frame_boundary`, `ps2_iop_instruction_block`, `ps2_iop_instruction_fence`
and `frame_completed`. Each native VSync on the CPU thread samples the IOP dispatch ordinal
and the 64-bit `psxRegs.cycle` already reached by the IOP scheduler. Reset, provider updates
and state loading start a fresh observation epoch. After loading, recording aligns to a newly
observed VSync.

Each EIB1 row contains 133 little-endian 32-bit values, in order: PC, the actual word returned
by `iopMemRead32`, the interpreter's recursive delay-slot flag, GPR0–31, HI, LO, COP0[32],
GTE data[32], and GTE control[32]. The hook runs before the PC and model cycle increment and
the opcode handler. Taken branches call the interpreter recursively for their slot. An
untaken conditional can reach its fall-through word through the ordinary loop. The slot bit
reports the core's actual dispatch path. HLE calls that consume no guest opcode have no row.

The native window permits 4,000,000 dispatches and 256 MiB of sealed blocks per field.
`verify-instruction-trace` checks the native counters against the decoded rows. The IOP
clock is in PCSX2 interpreter cycles. EE Q3 timing, EE–IOP bus ordering and physical
R3000A instruction latency require their own evidence.

## VU0 microprogram recording

Host API 18 accepts the hidden launch profile `pcsx2_vu0_micro`. For a
`next_frame_boundary` window select `frame_boundary`, `ps2_vu0_micro_block`,
`ps2_vu0_micro_fence`, and `frame_completed`. Each VSync samples the absolute
number of issued upper/lower pairs and the accumulated interpreter work.
The limits are 4,000,000 pairs and 256 MiB of blocks per field.

Each row binds the 4 KiB micro-memory byte PC to both words latched for that
pair. The lower role identifies actual execution, an immediate loaded into I,
or a lower operation suppressed by an upper/lower register write conflict.
The 191 cells include VF, VI, ACC, Q/P, flags, branch state, invocation ID,
raw start/end cycle and stall charges measured inside each pipeline check.
The verifier requires the clock at the next pair and at the closing VSync to
equal the previous pair's work clock plus its raw end minus raw start.
A new VCALL can rebase the raw cycle on EE time. The accumulated work clock
excludes that gap. EE COP2 macro instructions execute on a separate path.

The generated fixture in `_tests/live/pcsx2-vu0-recording.py` checks guest RAM
after a store in the E delay and confirms the sentinel beyond it survives.
In a two-field observation, 65 calls issued 585 pairs and charged 1,170 cycles.
Each dependent ADDx charged three upper stalls and each WAITQ six lower stalls.
An EE macro result persisted in VI3 across those pairs. The profile qualifies
the VU0 interpreter between VSync fences. Hardware latency, VU1 and a VU0
public breakpoint remain separate capabilities.

## VU1 interpreter and VIF1 micro-memory observations

Host API 19 accepts the hidden `pcsx2_vu1_micro` profile. It selects the EE
and VU1 interpreters with MTVU and instant VU1 disabled. Request a
`next_frame_boundary` window with `ps2_vu1_micro_block`,
`ps2_vu1_micro_fence`, `frame_boundary` and `frame_completed`.
The first 191 cells follow the VU0 row layout, with a 16 KiB micro-memory
address space and VU1's own raw and cumulative pair clocks.

The remaining 12 cells identify the actual program start (1 for a VIF1
queue release, 2 for an EE write to CMSAR1, 0 for a continuing unknown
invocation), its byte PC and publication sequence, the most recently
observed MPG sequence and value for each of the two word addresses, and
the latest publication sequence. Sequence values are 64-bit low/high
pairs. Zero indicates no observation in the current epoch. The sequence
advances once per word actually copied into micro RAM and once per
non-threaded microprogram start. Starting a new epoch clears this history.

The native pair carries the words the interpreter actually consumed. An EE
write directly to micro RAM can change them after the most recent VIF1
upload. A source value match alone cannot distinguish a same-value write.
Unexecuted uploads, commands waiting in the VIF queue and EE-to-VU1
cross-processor elapsed time require separate evidence. Archive limits are
4,000,000 pairs and 256 MiB of sealed blocks per field.
