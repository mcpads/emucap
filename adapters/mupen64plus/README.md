# Mupen64Plus N64 adapter

This adapter pins the upstream 2.6.0 source bundle, builds the core
with debugger support, and keeps build products under `work/`. Standard N64 cartridge images do
not require a BIOS. N64DD is outside this adapter's current scope.

Build the pinned bundle and verify its structural PoC:

```sh
./adapters/mupen64plus/build.sh
./adapters/mupen64plus/poc/inspect.sh
```

The bundled `m64p_test_rom.v64` is the upstream project's GPL test ROM. Its digest is pinned in
`upstream.lock`; the ROM and all generated binaries remain in the ignored work tree. The local
core patch makes savestate and worker initialization fail closed. Its digest is also pinned, and
the build restores every patched source from the verified archive before applying it.

The MCP `launch` path validates the build metadata against `upstream.lock` and gives each launch
generation an emucap-owned configuration directory. Both modes load the pinned SDL input, RSP and Rice video plugins;
`display: true` makes the rendering window visible. The frontend writes its controller and
screenshot configuration only inside that runtime directory.

The common surface is status and ROM identity, pause/resume, synchronous reset, R4300 state and
exact instruction stepping, bounded RDRAM reads/writes while frozen, port-0 `set_input`,
R4300 exec/read/write breakpoints with hit-time evidence, event polling, and disassembly. An empty
input set returns native input ownership. Port 0 advertises raw signed `stick_x` and `stick_y`
axes (-128..127). Nonempty controller state overrides native input as one complete poll response;
explicit zero axes hold neutral. Persistent state survives load/reset. Both managed display modes
support `tap` with buttons and axes, restoring the preceding input state on completion or cancellation. Frozen sessions
also expose a bounded, best-effort R4300 call stack reconstructed from native control-transfer
history. It reports completeness and dropped history explicitly; it never mixes RSP frames into the
main-CPU result.

Both modes expose frozen `read_memory_batch` over RDRAM and `debug` operation `execution_speed`,
which sets and reads back the core's speed factor (1–1000 percent) and speed limiter. Core patch
0003 sleeps the limiter wait in 10 ms slices that end on a pause or speed change.
The maintained host uses ABI generation 9 and requires the native controller-input, poll, and state-boundary callback exports; the pinned patch set also includes debugger integer-type
and MinGW link fixes. Actual frame/debugger parks
reanchor pacing on resume. New native snapshots preserve interrupt-jitter state; native M64P
file loads validate and retain their bytes before releasing the guest. Rejected inputs preserve
the frozen state. Legacy snapshots cannot restore an absent jitter history; PJ64 and slot
imports retain their existing behavior. RDRAM observations use a bounded storage-only native
copy at the existing frozen boundary, preserving read watchpoints and debugger state.
Rebuild the host and bridge together.

Both visible and headless launch advertise rendered-frame stepping, bounded `run_frames`,
`press_buttons`, PNG screenshot, native save/load, and Control-composed atomic state/frame/memory
`probe`. Its callback barrier freezes inside the
exact Mupen64Plus frame callback and rearms before releasing the preceding frame, so multiple
display lists in one R4300 task cannot escape between requests. The adapter does not combine that
barrier with the core's separate frame-advance pause. Readiness remains false until the
first rendered callback, so a caller cannot pause renderer initialization and move its latency
into the first frame request. Frame and instruction counts use the shared 5,000-operation
admission limit and a 250-second total backend budget, below the outer deferred-request deadline.

Screenshot and state requests are asynchronous upstream commands. Screenshot completion is
reported by the video plugin after the core's display-list callback, so capture does not block the
first callback while waiting for work that can only finish later. It waits for the native
completion notification, freezes at the first following callback, and reports both the frame
before the request and that post-completion boundary. Those values may differ by more than one;
ordinary `step(frames, 1)` still requires exactly one callback. Save/load use the native state
boundary to request a debugger pause and wait for both the completion result and the observed
paused state within the operation deadline. A plain frame-operation failure is recovered to a
debugger instruction boundary before the error response. If a scheduled screenshot or state operation, or
transient input cleanup, cannot be closed, the dedicated launch generation is stopped rather than
carrying an unowned effect into a later request. A save is first written to a unique sibling and
then published through rollback-aware replacement. Loading invalidates the pre-load frame
sequence and resynchronizes it at the next rendered callback. State completion itself does not
advance to that callback. Responses keep input-poll, VI and rendered-frame counters separate.

Managed hosts with verified core and plugin provenance advertise `load_state_verified`.
Public status exposes this as `verified_state_load`. Use the `load_state` tool with `path` and the `expected_sha256` returned by
`save_state`. The adapter reads at most 32 MiB of native gzip state bytes from a regular
file. It verifies the SHA-256, stages that buffer in a private file and invokes the pinned
core's synchronous state preparation while the machine is frozen. The native loader checks
the state structure and cartridge identity before resuming to the existing state-completion
callback. A successful receipt includes the accepted byte count and SHA-256. Omitting the
digest retains ordinary state-load behavior, including legacy imports. A later recording
starts at its requested native frame boundary. [Joybus split/whole restore test](../../_tests/live/n64/joybus_recording.py)

### Recording from an external native save

Patch 0019 adds `external_save_alignment` to the pinned pure-interpreter recording
profile. Request `record_window` with the four classes `frame_boundary`,
`n64_r4300_instruction`, `n64_r4300_instruction_fence` and `frame_completed`.
The `save_start` object contains an absolute `path`, the state file's `bytes` and
`sha256`, `alignment_frames` and an `alignment` object. The recording owns the verified
native restore. The published bundle includes the bound input as `initial.state`.
To include port-zero controller responses, add both `n64_joybus_response` and
`n64_joybus_fence`. The optional `poll_replay` object takes format
`n64_port0_poll_replay_v1` and up to 1024 ordered `entries`. Each entry has
`selector: 1` and a 32-bit `controller_word` with bits 14 and 15 clear. Its
little-endian bytes are the four PIF response bytes. The producer queues these
words at the declared opening fence after alignment. Each successful port-zero
read consumes one word. Further reads use ordinary controller input. A complete
receipt requires all declared words to have been written by the closing fence.
The reader checks the first dispatch, saved bytes, response order, replay
indices, committed Count ticks and native poll/dispatch counter seams.
A pre-existing queue must be cleared before requesting a save-backed window.
Shortened or cancelled transactions discard their remaining scoped entries.
`_tests/live/n64/external_save_joybus.py` exercises both alignments and the
generated cartridge's SI DMA and RDRAM copies.

| `alignment_frames` | First instruction covered |
| --- | --- |
| 0 | The first successfully decoded R4300 opcode after native restore. The core opens at restored ordinal zero while the debugger is still parked. The first interval ends at the next native rendered RSP task callback. |
| 1 | The first successfully decoded opcode after advancing from the restore to one native rendered RSP task callback. The pre-alignment interval is outside the recording. |

To declare the zero-frame anchor, perform a verified load in a calibration run, step until
an opcode has run, then read `get_state().restored_first_dispatch`. This retained native
observation contains the original cartridge SHA-256, processor ordinal, modeled Count tick,
virtual PC, translated physical address, fetched opcode, delay-slot state, all GPR/COP0/FPR
registers, HI/LO, FCR0/FCR31 and LLBit. For one-frame alignment, step one frame after the
verified load and use the first opcode of an ordinary fenced window at that boundary.
A new recording restores the same bytes and compares its actual first dispatch to the
declaration. The reader repeats the check from the published bytes, cartridge identity
and native instruction stream. Each restore has its own debugger epoch.

`_tests/live/n64/external_save.py --rom CARTRIDGE --state NATIVE_STATE --output OUT`
exercises both origins, save-file corruption, wrong first-instruction declarations and an
independent two-window versus one-window comparison. A mismatched anchor can be detected
after the native core executes to its closing callback. Such a recording returns frozen with
unverifiable integrity.

The pinned core and plugin bundle completed a clean Clang `scan-build` run with no analyzer
reports. Compiler warnings in the excluded N64DD and Transfer Pak paths remain outside this
cartridge profile; this result is not a claim that those families are ready. The upstream test ROM
passed the maintained control smoke after this ownership correction. A representative commercial
cartridge passed three consecutive cold-launch runs. The smoke covers
consecutive exact frame steps, return to an R4300 instruction boundary, persistent-input
restoration after a bounded pulse, `set_input([])` ownership release, PNG identity, a non-empty
native state, RDRAM restoration after load, immediate post-load PNG completion, and exact frame
step after that capture. This proves the native controller response path and cleanup, but it does not
substitute for manual native-keyboard testing in every window environment.

Preparation is rollback-owned. If configuration, ROM loading, plugin startup/attachment, or
callback registration fails after `CoreStartup`, the frontend detaches every attached plugin,
closes the ROM, shuts down the core, and unloads each library in reverse order. Dropping a prepared
frontend before execution follows the same closure path.

Headless launch uses the same Rice renderer with a hidden window. Linux requires an OpenGL
context (for example Xvfb); display:false controls window visibility. Frame, poll and instruction
stepping remain available. Headless save/load waits for native completion and a debugger stop
acknowledgment; results expose any poll/VI advance. RSP state remains unadvertised.

For poll-based TAS, use `tap(buttons=[], axes={stick_x:37,stick_y:-90},
timing={unit:"input_polls",press:1,after:0})`, or `step(count=1,unit="input_polls")` for neutral
advance. `status.input_poll_capability` defines the port and boundary. A poll commits the PIF
response before SI DMA and guest copying; RAM input structures can still contain the preceding
sample at this boundary. `debug.read_input_polls` returns final controller words with an exclusive
sequence cursor, generation identity and explicit ring-buffer gaps. The 4096-entry history and
counter continue across load/reset and restart with the launch generation.

At a frozen boundary, queue up to 1024 port-0 samples with
`debug.queue_input_poll_replay(generation,clock_epoch,after_sequence,entries)`.
Use the current generation, epoch and last sequence from `debug.read_input_polls`. Each entry
uses selector 1 and the unsigned 32-bit response word, with two button bytes followed by the
signed X and Y stick bytes in little-endian order. Button bits 14 and 15 must be clear.
The callback commits a replay index only after reading the final four bytes from the PIF response.
While samples remain, competing input changes and button pulses are rejected. When the queue is
exhausted, the normal controller supplies the next response. A load or reset
that starts a new clock epoch discards pending entries. Each row records the latest scheduler-
committed R4300 Count tick at the PIF hook. Multiple responses can share that tick.

### Native compatibility and build identity

`M64P_HOST_API` identifies the published host ABI generation. Keep it unchanged for
additive exports and implementation fixes. An incompatible change to an existing
interface requires a new generation; unpublished iterations share that generation.

The loader checks required exports and each extension validates its own ABI argument.
Managed launch separately matches the bundle and patchset digests in `upstream.lock`.
A matching ABI generation therefore does not substitute for the required native build.
Commits and digests identify development builds.

On Windows, `build.sh` stages the transitive MinGW runtime DLLs beside the core and plugins. This
matches the host's safe DLL search policy and keeps the generated native bundle runnable without
adding a toolchain directory to the emulator process search path.

A frozen `get_state` also returns `execution_context` for the R4300. Its
`fr` flag is CP0 Status bit 26. EPC, ErrorEPC, Cause, EntryHi and BadVAddr
retain their architectural register values. Count and Compare are raw
guest-visible COP0 values. Count wraps, can be written by guest code, and the
interpreter updates it lazily. Consumers cannot use it as a monotonic dispatch
clock. KSEG0 and KSEG1 PCs include their direct physical address. Mapped PCs
leave that field null. This observation does not issue a TLB lookup that
could trigger a refill on the guest. Physical addresses describe the frozen
PC and require a separate fetch event to identify executed bytes.

Host API 9 also returns `last_dispatch` at a frozen stop. The pure interpreter
samples the word it actually fetched, PC, physical address, delay-slot state,
Status, dispatch ordinal and timing just before executing the word. An
unsuccessful instruction fetch produces no dispatch. The top-level debugger
may step a branch and its delay slot before the next park. The ordinal counts
both native dispatches. A consumer can therefore detect skipped observations
when reading one sample per park.

The `mupen64plus.interpreter_count` coordinate sums the core's committed
Count increments, its pending per-op Count calculation and time advanced by
the interpreter's idle-loop shortcut. A guest write to CP0 Count changes the
architectural register independently. These ticks measure the configured
interpreter timing model. An applied reset and state-load attempts invalidate the last
sample and start a new epoch. Compare samples only within one launch and epoch.

The reset command reports `scheduled`. A hard reset runs at the next eligible
interrupt. A soft reset schedules HW2 immediately and an NMI 50,000,000 modeled
Count ticks later. A frozen machine must advance for these jobs to run.
`pc_phase=request_boundary` identifies the PC returned by the scheduling call.

### Locating executed R4300 bytes in a cartridge

On a verified runtime, `status.processor_clock_capability.cartridge_fetch` describes the raw cartridge mapping. In a frozen `get_state`, `last_dispatch.cartridge_fetch` supplies the SHA-256 of the bytes given to `ROM_OPEN`, four file offsets in opcode byte order, the image word and `matches_image`. The host retains the input buffer for the launch. RDRAM, other address spaces and words beyond the end of the image yield null. A TLB-mapped PC uses the physical address observed at dispatch.

For an archived window, run `emucap lookup-n64-cart-fetch BUNDLE --manifest-sha256 DIGEST --rom CARTRIDGE --address VIRTUAL_PC`. The reader verifies the native instruction fences and every observed word in the cartridge image range, then groups hits at the requested PC by physical address. The ROM signature determines byte order. At aligned file position `n`, the opcode's bytes are at `n+[0,1,2,3]` for Z64, `n+[1,0,3,2]` for V64, and `n+[3,2,1,0]` for N64. Tracing the source of code copied to RAM requires observing the transfer. [Direct, TLB and RDRAM execution test](../../_tests/live/n64/cartridge_fetch.py)

### R4300 recording between rendered-frame callbacks

`DebugEmucapTraceVersion` reports version 1 when the native debugger is active on
the pure interpreter. The additive library functions retain host API 9. Each
graphics task invokes `new_frame()` after `rsp.doRspCycles()`. The native fence
opens around the same callback at which the frontend parks the emulation thread.
The frame number starts at one. The callback may run inside a CPU instruction or
nested branch delay slot. The next ordinal counts guest decoder dispatches after
the callback. VI interrupts have their own schedule.

Position and Start return the frame, epoch, next ordinal and interpreter Count
tick. Finish also returns the number of captured rows. Part reads up to 256 rows
at a time. A recording covers one subsequent rendered callback with a maximum of
500,000 dispatches. Overflow, epoch changes and a second closing callback invalidate
the interval. Clear cancels further insertion and releases native memory at a
parked callback or shutdown.

Each 700-byte little-endian row contains the dispatch ordinal and modeled Count
tick as 64-bit values, then virtual PC, physical address, fetched opcode and native
delay-slot flag as 32-bit values. All 32 GPRs and HI/LO follow as 64-bit values.
The next 32 words are the core's CP0 storage cells, including guest-writable
Count. The 32 FPR slots use native 64-bit representations when Status.FR is set.
When FR is clear, each slot contains its 32-bit architectural single-word view.
FCR0, FCR31 and the LL/SC reservation bit complete the record.

Use `python3 _tests/live/n64/rendered-dispatch.py --root <runtime-directory> --output <new-directory>`
with the pinned diagnostic cartridge. Add `--synthetic` to run generated guest
code through both FPU modes, 64-bit integer state, LL/SC and a not-taken branch
likely. Modes 1 and 2 exercise recording admission on the available execution engine.

Rendered R4300 instruction archives can include port-zero Joybus responses. Select
`n64_joybus_response` and `n64_joybus_fence` alongside the instruction, instruction
fence and both frame events. The response records the final four bytes and the next
native dispatch ordinal at PIF completion. Its clock is the committed Count at the
response hook. Each rendered-frame fence independently records the cumulative
successful-response count. `verify-controller-polls` accepts an optional expected
32-bit replay plan.

### R4300 recording between vertical interrupts

The managed headless profile `rsp_lle_vi_repeatable` uses the pinned 0024 core and repeatable cxd4 configuration. At launch the core selects VI callbacks as its instruction buffer boundaries. The public rendered-frame counter and `step(unit="frames")` still follow graphics tasks. To park at a particular VI, use `step(unit="vertical_interrupts")` and read `vi_count`.

Call `record_window` with origin `next_vertical_interrupt`. The `frames` argument counts VI intervals under this origin. Select `frame_boundary`, `frame_completed`, `n64_r4300_vi_fence`, and either `n64_r4300_instruction` or `n64_r4300_instruction_block`. The manifest's interval coordinates are VI numbers since execute. A request from an already parked VI opens at that VI. Each native closing fence checks the change in R4300 dispatch count against the captured row count. The model Count tick belongs to the R4300.

On the bundled stock ROM, four cold launches produced identical complete CPU state at each of 2,616 dispatches in VI [15,18). Raw rows, EIB1 blocks, single-window recording and two adjacent windows matched while the rendered-frame counter stayed at one. The overflow test also exercised rejection and recovery in the same session. [Managed VI recording test](../../_tests/live/n64/vi_archive.py)

### Cartridge PI DMA and RDRAM execution

Patch 0020 provides the optional `n64_pi_rom_dma` and `n64_pi_rom_dma_fence` classes.
Select both with the four ordinary R4300 instruction classes and `next_frame_boundary`.
The native counter advances once per completed `cart_rom_dma_write` call, including
copies with a zero-filled tail beyond the cartridge. The record carries the PI bus
address, masked cartridge offset, RDRAM destination, effective handler length and
number of cartridge-backed bytes. At the end of the native copy the engine samples
the first `min(backed_length, 64)` bytes of both stores. The counter still advances
when sampling is disabled. More than 128 calls in a rendered frame exceed the
retained history and make strict verification fail.

Run `emucap lookup-n64-pi-dma-fetch BUNDLE --manifest-sha256 DIGEST --rom CARTRIDGE --rdram-address PADDR`
with an aligned physical RDRAM address. The reader checks the entire input file's
size/SHA-256 and byte order, each source sample and destination readback, both sets
of native fences, and the order of actual R4300 dispatches. For each sampled copy
covering the requested word, it reports four original file offsets, the first later
fetch, and matching and differing fetch counts. The copy uses committed Count ticks.
The instruction row uses interpreter dispatch ticks. The native dispatch ordinal
orders the two observations. A subsequent PI ROM copy overlapping the word supersedes
the earlier comparison even when its sampled prefix omits the requested address.

Equal words establish byte equality at the copy and fetch observations. A CPU, RSP
plugin, SI DMA or other RDRAM writer can intervene, including writing the same value.
Data outside the 64-byte prefix, an earlier window's copies and uninterrupted memory
lineage remain unverified. The generated guest executes a copied routine, rewrites
its first instruction and executes it a second time. [PI DMA execution witness](../../_tests/live/n64/pi_dma_fetch.py)


### Cold cartridge entry

On the 0021 pure interpreter, use `launch(system="n64", display=false, start_frozen=true)`.
Mupen64Plus runs its PIF firmware model, copies 4,032 cartridge bytes beginning at logical
offset `0x40` into SP DMEM, and keeps the RSP halted. The debugger parks the R4300 before
its first guest instruction at `0xa4000040` (physical `0x04000040`). The first row retains
the SP DMEM fetch and the actual R4300 register state. The managed launch compares the
copied entry word with the exact image submitted to ROM_OPEN. The native hook checks
the entire IPL3 copy at cold initialization. This scope starts after the firmware model
has run. It provides no PIF firmware or RSP instruction stream.

A managed launch starts with an empty `saves` directory in its runtime home.
Save RAM, Controller Paks and native state files stay there. They do not
carry over to the next managed launch. The adapter leaves the global
Mupen64Plus save directory alone. Direct, unmanaged invocations can reuse
the same runtime home to keep their saves.

For comparisons of R4300 dispatches across cold launches, add
`execution_profile="instruction_recording"` to the hidden frozen launch. This keeps
the standard RSP HLE plugin and sets `RandomizeInterrupt` to false, removing PI/SI
interrupt jitter. The entry receipt identifies `mupen64plus_instruction_recording`
and the runtime component hash includes the setting. Patch 0026 also
initializes new Controller Paks with seed zero for this profile and for
the repeatable cxd4 profile. The [Controller Pak check](../../_tests/live/n64/mempak.py)
reads the ID through the emulated SI interface. Ordinary launches retain
the upstream timing and Controller Pak seeding. Other sources of variation in game state can still change a trace.
Run [the two-launch check](../../_tests/live/n64/dispatch_recording.py) with
`--repeatable` to compare the CPU traces for one cartridge.

Select `launch_first_instruction`, `n64_r4300_launch_fence`, `n64_r4300_instruction`,
`frame_boundary` and `frame_completed` for the initial CPU recording. Frame zero ends
at the first completed RSP graphics task callback. Continue from that callback with
`next_frame_boundary` and `n64_r4300_instruction_fence`. The entry expires on dispatch,
a scheduled reset or a state restore. The reset command reports scheduling and may
return before the reset executes. Joybus and PI DMA archives retain their existing origins.

The generated cartridge issues its first graphics task on instruction five. The stock
diagnostic cartridge executes 6,875,042 instructions before reaching that same boundary,
above the ordinary 500,000-row native capacity. Selecting the ordinary row class for
that first interval reports loss. To verify the media SHA-256, size, byte order and four
original file offsets of the first dispatched word, use
`emucap verify-instruction-trace BUNDLE --manifest-sha256 DIGEST --n64-launch-rom CARTRIDGE`.
Later writes to SP memory require their own observations.
[Cold split and whole-window witness](../../_tests/live/n64/launch_first_instruction.py)

### Compact R4300 instruction windows

On 0022, select `n64_r4300_instruction_block` in place of `n64_r4300_instruction` for a CPU-only cold launch or rendered-task continuation. Keep the two frame classes and the fence for that origin. Each EIB1 block carries the same register state, physical fetch, opcode and delay-slot flag as the ordinary row. The decoder reconstructs every register from its initial value and subsequent changes, checks ordinal and clock continuity, and requires the independently counted native closing fence. `--n64-launch-rom` also verifies the first cold opcode against the raw cartridge.

A block holds at most 4,096 dispatches and 24,576 encoded bytes. A rendered interval accepts up to 32 million dispatches and 256 MiB of block data, subject to the requested archive limits. On the upstream diagnostic cartridge, the first rendered interval sealed 6,875,042 actual dispatches in 4,637 blocks. Independent starts can have different register streams. The generated cartridge's two-task split and whole captures match all ordinary row register cells. External saves, Joybus responses and PI DMA copies use their original row classes. [Compact capture witness](../../_tests/live/n64/compact_launch.py)

### Optional RSP low-level instruction capture

On Windows, rebuild the bundle with patch 0025 before installing cxd4.
Rice skips a texture when clipping would divide by an empty row or zero
pitch. The launcher checks the patch identity for LLE. Existing 0024
VI recordings remain readable.

Build the pinned cxd4 plugin with `adapters/mupen64plus/rsp-cxd4/build.sh` and place its library and build sidecar under the managed native root's `rsp-cxd4/` directory. On Windows, use an MSYS2 MinGW64 shell with the same pinned core archive as the main build. Keep `mupen64plus-rsp-cxd4.dll` and `emucap-rsp-cxd4.json` together. The plugin links the MinGW C++ runtime statically so the isolated copy can load without an MSYS2 entry in `PATH`.

Launch N64 with `execution_profile="rsp_lle"` and `display=false`. The launch binds the selected plugin digest and disables cxd4 graphics and audio HLE forwarding. The ordinary HLE profile keeps its R4300 recording surface.

Select `frame_boundary`, `n64_rsp_instruction`, `n64_rsp_instruction_fence` and `frame_completed` together, with origin `next_frame_boundary`. The two fences sample the plugin while the R4300 is parked at rendered-task callbacks. Each cxd4 dispatch contributes its actual IMEM byte address, fetched opcode, branch delay-slot flag, scalar registers, vector lanes, accumulator limbs and VCO/VCC/VCE. The little-endian register banks have 32 × 32-bit scalar words, 32 × 8 × 16-bit vector lanes and 3 × 8 × 16-bit accumulator limbs in native array order. Fence counters carry RSP task entries and graphics/audio bypass counts. The interval holds up to 4096 instructions per rendered callback interval. Overflow leaves the capture incomplete.

Clock domain `mupen64plus.cxd4_dispatch_order` advances once per serviced RSP instruction. R4300 CP0 Count and RSP silicon cycles require separate measurements. IMEM may contain guest-written code. The interval describes the bytes cxd4 executed. The original `rsp_lle` profile seeds its power-on registers from host time.

Use `step(unit="vertical_interrupts", count=N)` to stop on a native VI callback even when the guest submits no graphics task. The result carries `vi_before`, `vi_count` and the independently observed rendered frame. The emulation thread parks in the VI callback before it returns to the core. A CPU execution breakpoint can interrupt the step. [Managed VI stepping test](../../_tests/live/n64/vi_step.py)

Use `execution_profile="rsp_lle_repeatable"`, `start_frozen=true` and `display=false` to compare full register banks across cold launches. This profile disables the R4300 core’s randomized PI and SI interrupt delay. The runtime component hash and launch conditions digest identify that setting. The pinned cxd4 plugin zeroes the scalar registers, vector lanes, accumulator and flags, and uses the core's configured RDRAM size. For the first window select `launch_first_instruction` and replace `n64_rsp_instruction_fence` with `n64_rsp_launch_fence`. The R4300 is parked at its first IPL3 opcode after PIF HLE, before any RSP task or forwarded callback. RSP ordinal zero is the first microcode instruction actually serviced. Subsequent windows use the ordinary rendered-task fence. Choose `n64_rsp_r4300_fence` instead of the ordinary or launch fence to bind both ends of a repeatable RSP window to the parked R4300. Each end carries the next R4300 ordinal, its modeled Count tick, the instruction PC, opcode and pre-dispatch tick, and the cumulative LLE task count. At cold entry the PC and word describe the first IPL3 instruction about to run. At a rendered callback they describe the most recent R4300 dispatch. Use `verify-instruction-trace --n64-launch-rom` with the original cartridge to check the cold word. In a campaign the R4300 coordinates and task count must agree on both sides of every seam.

Core patch 0023 and cxd4 task patch 0003 add two optional classes to a window with `n64_rsp_r4300_fence`. Select both `n64_rsp_task` and `n64_rsp_task_boundary`. Mupen64Plus exposes the current R4300 decoder sample only during the synchronous plugin invocation on its calling thread. At actual low-level task entry cxd4 captures that sample and the raw task word at DMEM offset 0xfc0. It brackets the serviced microcode with its own absolute dispatch ordinals. Every rendered interval seals task counters and the reader checks that consecutive task ranges cover every archived RSP instruction. The campaign includes these records in its guest stream digest. The R4300 point identifies the latest decoder dispatch visible to the invocation; a deferred scheduler callback may run after the instruction that originally requested work.

For a joint recording, add `n64_r4300_instruction_block` to the six-class RSP task selection. The two interpreters arm at the same park and their native ordinal counters seal both streams at the next park. The offline reader matches each task's sampled R4300 ordinal, decoded PC, physical address, opcode, delay slot, CP0 Status and dispatch tick against the complete R4300 lane. Use `--cpu r4300` or `--cpu rsp` with the interval and campaign measurement commands. Each lane retains its own epoch and clock unit. The serialized order of blocks across CPUs carries no global timing guarantee.

With cxd4 patch 0004, replace `n64_rsp_instruction` in this joint selection with `n64_rsp_instruction_block` for dense workloads. Each EIB1 row carries the same 178 scalar words as the unpacked native observation, including all vector lanes and accumulator limbs. The encoder seals a block at every task end, even when the next task starts at the same IMEM address. Each CPU has a limit of 32 million dispatches per rendered interval and up to 256 MiB of encoded native data. The combined output also obeys the requested sink limits. Each rendered interval admits up to 4,096 cxd4 tasks. A shorter archive can end on the same park regardless of the block split.

The RSP clock counts dispatches. RSP hardware cycle latency, divider latches and external save alignment remain open. The [joint recording test](../../_tests/live/n64/rsp_compact.py) compares every register byte in small raw and compressed captures. Its `--stock` mode records from IPL3 through the bundled test ROM's first rendered task.

### Portable RSP task timing probe

Build a 2 MiB big-endian cartridge with a locally supplied compatible IPL3. The generator reads the first 4 KiB, verifies the boot code, replaces the cartridge program and computes the CIC-6102 header checksums. A stock source for the boot code is the pinned bundle's `test/m64p_test_rom.v64`.

```sh
python3 _tests/live/n64/rsp_timing_probe.py build /path/to/m64p_test_rom.v64 /tmp/probe.z64
python3 _tests/live/n64/rsp_timing_control.py --template /path/to/m64p_test_rom.v64 --output control.json
```

For a console measurement, use an N64 with a compatible flash cartridge and a means of reading physical RDRAM while retaining its contents. Boot the ROM from power-on. The headless guest writes its completion marker `52 53 50 54` last at physical address `0x003e0000`, then stays in a loop. Dump exactly `0x470` bytes there in big-endian byte order. Read the completed buffer without resetting the console. Record the console revision, launch method, ROM SHA-256 and raw dump SHA-256 alongside the result. No display or controller is required.

```sh
python3 _tests/live/n64/rsp_timing_probe.py decode console-rdram.bin > console.json
```

Each of five cases runs eight times. The R4300 masks CPU interrupts, prepares IMEM outside the measurement, reads CP0 Count, optionally releases the SP and polls SP_STATUS until it sees HALT, then reads Count again. All active cases use the same CPU code addresses, poll loop and start command. The guest records both Count samples, poll count, final SP_STATUS and two DMEM result words. Keep the first trial as a separate observation when assessing CPU cache warm-up. The elapsed interval includes MMIO and the wait until the next poll. The parked-poll and BREAK-only cases expose this overhead.

| Case | RSP instructions per trial | Expected DMEM words | Installed cxd4 elapsed R4300 Count |
|---|---:|---|---:|
| Parked poll | 0 | 0, 0 | 20 |
| BREAK only | 1 | 0, 0 | 32 |
| Dependent scalar increments | 67 | 64, 0 | 32 |
| Alternating scalar and vector instructions | 147 | 64, 36 | 32 |
| Same scalar and vector instructions grouped | 147 | 64, 36 | 32 |

On installed macOS arm64 server `d8b47ab8`, the independent cxd4 observer counted 32 LLE tasks and 2,896 dispatches over the complete test. Both 147-instruction programs reported equal architectural results. All four active programs had identical modeled R4300 elapsed Count on all eight trials. The probe has been run on this emulator. Physical timing measurements, per-instruction issue/stall coordinates and DMA contention remain open. The control also runs the same ROM in a second cold launch. Before each guest measurement call it parks the R4300, reads the native RSP ordinal, epoch, LLE task total and HLE bypass totals, then checks the next park independently. Each trial must match the uninterrupted guest report, including the two absolute CP0 Count values. The result includes the native RSP ordinal interval per trial. The RSP plugin completes each task synchronously.

### R4300 and RSP task windows at native VI callbacks

Select `execution_profile="rsp_lle_vi_joint_repeatable"` with the 0024 core and the pinned cxd4 task/block exports. Request `next_vertical_interrupt` and the seven default classes. They cover both instruction block streams, `n64_rsp_task`, `n64_rsp_task_vi_boundary`, `n64_rsp_r4300_vi_fence` and the opening/completed interval markers. These markers count native VI callbacks. Rendered-frame counts remain available in live state. The existing `rsp_lle_vi_repeatable` profile keeps its four-class raw/packed R4300 contract.

At each VI park the two lanes have independently sealed counter ranges. Each sampled task owner identifies a real R4300 instruction and its parent Count coordinate. The RSP coordinate is a dispatch ordinal. Separate block draining supplies per-lane order and task ownership; it supplies no total order between unrelated rows. The offline reader checks owner registers exposed in the task record, both ordinals, PC/opcode, delay-slot bit, Count, endpoints and continuity.

Run `_tests/live/n64/vi_joint_archive.py --stock-rom PATH/TO/m64p_test_rom.v64 --output result.json` using the pinned bundled diagnostic ROM. The generated VI handler released two two-instruction RSP tasks in [2,4). Both 1+1 and 2-VI campaigns recorded 52 R4300 instructions and four RSP instructions: two ADDIU/BREAK pairs. A guest R4300 store was checked against each recorded task owner and r1 incremented at each ADDIU. On the stock diagnostic [15,17) the rendered-frame counter remained 1; 1,744 R4300 instructions and zero RSP tasks/dispatches were verified. Mutating the RSP block tick or its parent opcode and recomputing the receipt hashes caused the appropriate semantic checks to fail. This qualifies the generated and bundled diagnostic intervals. RSP hardware cycles remain open.
