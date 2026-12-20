# emucap — PPSSPP (PSP) adapter

The PSP adapter targets [PPSSPP v2.0.1](https://github.com/hrydgard/ppsspp/releases/tag/v2.0.1).
Headless PPSSPP already exposes an
external debugger over its own JSON WebSocket (`debugger.ppsspp.org`); the emucap **PSP bridge**
(`emucap-ppsspp-bridge`) is a pure WebSocket client that relays it to the emucap wire protocol. A
small repo-owned patch stack adds missing lifecycle and exact-time hooks: savestate, screenshots
while running or CPU-halted, exact VBlank frame stepping, and trustworthy stop provenance.

## Architecture

```
emucap Core ──emucap protocol (TCP)──▶ emucap-ppsspp-bridge ──WebSocket (JSON)──▶ PPSSPPHeadless
                                                          ws://127.0.0.1:<debugger port>/debugger
                                                          subprotocol: debugger.ppsspp.org
```

- The bridge uses one JSON WebSocket endpoint (`Core/Debugger/WebSocket.cpp`).
  Allegrex recording follows the main CPU. PPSSPP also runs Media Engine code
  through its interpreter. Those dispatches are excluded from the main CPU trace.
  A request is `{"event": "<name>", ...params}`; the reply reuses
  the event name; PPSSPP also emits spontaneous events (log lines, breakpoint/stepping hits)
  unprompted, so the bridge queues anything it wasn't waiting for.
- The adapter applies source patches to pinned upstream PPSSPP. Upstream supplies CPU-thread
  debugger dispatch, instruction-step sizing, stop reasons, debugger port configuration and the
  current texture-cache replacement path. The maintained patches add:
  - `savestate.save`/`savestate.load`, ticketed headless reset and CPU-halted output readback.
    Frozen state operations acknowledge both native completion and the RAM-writer park.
  - Connection-owned terminal receipts for instruction queues and running debugger plans.
    Stale broadcasts cannot complete a later request. Disconnect and host deadlines retire
    the owning plan; an unverified cleanup terminates the dedicated producer.
  - Exact PSP VBlank stepping, partial progress on interruption, deferred responses and
    same-connection `operation_id` cancellation. `emucap.frameStep.capability` reports protocol v1;
    the bridge negotiates a four-second cleanup budget. The original ticket carries the
    verified terminal and request-owned input is released on cancellation or disconnect.
  - Batched reads on the CPU owner behind the asynchronous RAM-writer fence, plus one native
    pacing owner shared by agent speed, debugger overrides, fast-forward and custom/analog limits.
  - Loopback binding, bearer authentication, required managed origin and exact-port admission.
    The GUI and headless frontend honor `EMUCAP_PPSSPP_MEMSTICK` before creating save directories;
    the GUI applies it before config loading, including macOS custom memory-stick preferences.
  - Headless breakpoint maintenance and optional SDL discovery so a headless-only build remains
    available when SDL3/SDL3_ttf are absent. Managed headless output loads the guest-dialog atlas
    while retaining the native headless execution mode.
- `cpu.stepInto`/`stepOver`/`stepOut`/`runUntil`/`nextHLE` ack via a *differently named* spontaneous
  `cpu.stepping` event rather than a reply of their own name (`SteppingSubscriber.cpp`) — the bridge
  handles this with a send-then-wait-for-a-different-event primitive, not a naive call/reply demux.

## Build

On Windows, run `adapters/ppsspp/build.ps1` with Visual Studio 2022 C++ tools,
CMake and Python 3. It builds `work/ppsspp/build-headless/Release/PPSSPPHeadless.exe`, stages
runtime assets beside it, and writes build metadata. `-Jobs` sets parallel build
jobs (default 2). `EMUCAP_PPSSPP_WORK` selects an empty or emucap-owned work root;
`EMUCAP_PPSSPP_SRC` supplies a read-only clone origin. The native Windows Headless
target links its Media Foundation GUID and common-control dependencies explicitly.

On macOS or Linux:

```sh
adapters/ppsspp/build.sh
```

Clones `hrydgard/ppsspp` into an emucap-owned work tree (`adapters/ppsspp/work`) pinned to a known
commit, applies the patch stack, and builds **two targets** with CMake (`-DHEADLESS=ON`, one
configure): `PPSSPPHeadless` (the default headless debugging build) and `PPSSPPSDL` (the GUI build
for HITL `display:true`). `HEADLESS=ON` adds the headless target *alongside* the default desktop SDL
target — they are not mutually exclusive, so both come out of the same patched tree and both carry
the identical source patch stack. Both recipes apply the [baseline and deltas](patches/0000-baseline.patch)
in filename order, including added files in the private checkout's Git index. Rebuilding resets
that index to the pin, preserving unrelated untracked files. Use `--print-patchset` (PowerShell
`-PrintPatchset`) for an offline digest check. `EMUCAP_PPSSPP_SRC=/path/to/ppsspp` supplies a read-only upstream checkout to
`git clone` locally (skips the network) instead of `hrydgard/ppsspp`; the pinned checkout, patch
stack, and build still happen only in the emucap-owned work tree, so the supplied checkout is never
patched or built in.

The build excludes Git metadata from the debugger assets. It recognizes
the previous submodule link in generated outputs. Unexpected metadata
stops configuration so a fresh work directory can be used. Managed POSIX
sessions respect the launch umask and preserve existing directory modes.

On Linux, managed PPSSPP uses a private memory file for guest RAM when
`memfd_create` is available. If the host lacks that API or blocks it,
the shared memory backing must have room for the entire guest allocation
before boot. On a small container, increase `/dev/shm` for that fallback.
The [RTC test](../../_tests/live/ppsspp/fixed_rtc.py) exercises full saves,
loads and reset under either configuration.

`build.sh` always requires `PPSSPPHeadless`. It tries to build `PPSSPPSDL` for
`display:true` by default. Set `EMUCAP_PPSSPP_REQUIRE_GUI=1` to require both
targets as in release CI, or `EMUCAP_PPSSPP_BUILD_GUI=0` to skip the GUI.
On macOS the build uses the upstream SDL3 framework (3.4.22) from the
`SDL/macOS` submodule and the Cocoa text renderer. The launcher starts
the executable inside `build-headless/PPSSPPSDL.app`. On Linux, install the
[pinned desktop dependencies](#pinned-linux-desktop-dependencies) to build the GUI.

- Dependencies: `cmake`, a C++ toolchain, and `git` (the clone pulls submodules, including bundled
  FFmpeg).
- On macOS it builds with Apple clang (`/usr/bin/clang`) — build.sh normalizes a homebrew-LLVM
  environment.

## Launch

The agent brings it up with `launch(content_path=<game.iso|game.cso|game.pbp>, system="psp")` (the
MCP tool). Internally:

```sh
adapters/ppsspp/launch.sh <game.iso|game.cso|game.pbp> <EMUCAP_PORT> [EMUCAP_NAME]
```

This is a two-process launch (headless PPSSPP + the bridge), the same shape as DeSmuME NDS:

- `PPSSPPHeadless --debugger=<port> --graphics=software <content>`. The content is a **positional**
  boot argument — `-m`/`--mount` alone only mounts a *second* image on `umd1:` for ELF+CSO test
  harnesses and leaves the boot list empty. `--timeout` (a headless test-harness flag that aborts
  the run after N wall-clock seconds regardless of debugger activity) is never passed, so the run
  has no deadline.
- `--debugger` forces `startBreak=true` — **PPSSPP halts before boot**; `resume` to run.
- No display, no window, no GPU backend needed (`--graphics=software`) — the default headless path is
  truly headless, so no `caffeinate`/display-awake handling is required.
- No PSP firmware/BIOS is needed to boot a commercial ISO/CSO/PBP.

### HITL display mode (`display:true`)

`launch(content_path=<...>, system="psp", display=true)` opens a **real PPSSPP window a human sees
and plays** while the agent drives the same debugger WebSocket — this is emucap's human-in-the-loop
(HITL) core purpose. It launches the `PPSSPPSDL` GUI build instead of `PPSSPPHeadless`, with the same
positional-content boot and the same reserved `--debugger=<port>` handed to the bridge; the GUI
honors that exact port through upstream debugger configuration. Differences from headless:

- **A human plays with PPSSPP's own input.** The human uses PPSSPP's built-in keyboard/gamepad
  mapping (Developer/Controls settings inside the window) — keys go straight into the emulated PSP.
  The agent uses `tap` for timed input, including long holds and simultaneous buttons;
  human input uses the same PSP pad. On macOS, host keyboard input requires the window to be focused and the macOS **input
  source set to a Latin/English layout** — a Hangul/CJK IME intercepts keystrokes before PPSSPP sees
  them (same gotcha as the NDS HITL notes); the mouse/gamepad are unaffected.
- **The game boots running, not halted.** The GUI does not set `startBreak`, so the game runs
  immediately for the human — no initial `resume` needed. The agent attaches to a running core and
  can `pause`/`resume`/read/inject at will.
- **A GPU window (Vulkan/GL), not software.** `--graphics=software` is omitted so the window renders
  on the real backend. On macOS a `caffeinate -d -w <pid>` keeps the display awake for the window's
  lifetime (the window dies if the display sleeps — same as the Flycast/Mesen GUI adapters).
- **Same debugger surface.** The bridge connects to the GUI debugger through the same
  protocol. Hardware-renderer restore has the separate boundary described below.
- **Isolated per-session profile — never the user's real PPSSPP.** The launcher points the GUI at an
  emucap-owned launch-generation run dir via `HOME`/`XDG_CONFIG_HOME` and the fork's `EMUCAP_PPSSPP_MEMSTICK`
  (part of the baseline). All config, saves, and control mappings the human sets in the window land in that
  disposable dir; the operator's real PPSSPP config/saves are never read or overwritten — verified
  live on macOS to beat a `NSUserDefaults`-configured custom memory stick. So the Developer/Controls
  settings above are per-session and do not persist into the user's own PPSSPP.

**ESC pause-menu gotcha (known follow-up).** When the human opens PPSSPP's own **ESC pause menu**, the
debugger WebSocket goes unresponsive — even a bare `version` request times out — until they close it.
The ESC menu calls `Core_Break(BreakReason::UIPause)` and pushes the pause screen, which backgrounds
the emulation screen so the core run loop stops being pumped; the WebSocket cannot service commands
in that state. So the agent **cannot observe a state the human froze with the ESC menu**. Workaround:
to inspect a paused state, the human should use the **game's own in-game pause** (or ask the agent to
`pause`, which uses `cpu.stepping` and keeps the WebSocket answering) rather than the emulator's ESC
menu; `resume` continues. This is PPSSPP-GUI-specific — the headless build has no pause menu, and NDS
`display:true` (a bare DeSmuME framebuffer window) has no host-level pause menu either, so neither
shares it. Keeping the debugger WebSocket answering read-only commands (`cpu.getAllRegs`/`memory.read`
/`memory.disasm`) while the ESC menu is open is a possible future fork change.

## System and content

- System name: `psp` (aliases `ppsspp`, `playstation-portable`). Content extensions: `.iso`,
  `.cso`, `.pbp`. `.iso` is shared with Saturn/PSX/PCE/MD/Dreamcast — a PSP GAME ISO9660 header
  disambiguates automatically; pass `system="psp"` explicitly if that fails.

## memory_types

`status.memory_types` is authoritative. The current profile exposes:

| memory_type | meaning |
|---|---|
| `main` | PSP user RAM, base `0x08800000` (`Core/MemMap.h: PSP_GetUserMemoryBase()`). `read_memory`/`write_memory`'s `address`/`start` offset is added to this base. |

`disassemble` and **exec** breakpoints take a raw absolute PSP address instead (no `memory_type` base
added) — e.g. straight from `get_state`'s `cpu.pc` (`memory_type` is ignored for an exec breakpoint).
**read/write** breakpoints resolve their `address`/`start` the same way `read_memory`/`write_memory`
do — a `memory_type` region offset added to the base — so a watchpoint lands where `read_memory`
reads.

## Buttons

`a`→cross(✕), `b`→circle(○), `x`→square(□), `y`→triangle(△), `l`→ltrigger, `r`→rtrigger, plus
`start`, `select`, and the d-pad `up`/`down`/`left`/`right` — mapped to PPSSPP's own PlayStation-style
button names. **Confirm/cancel is game-defined**: Japanese titles typically confirm with circle (`b`)
and cancel with cross (`a`), the opposite of the common Western layout — so a menu may look
unresponsive to `a` while `b` advances it. PPSSPP also has `home`/`screen`/`note`/`hold`/`wlan`/... and
an analog stick; this PSP profile does not advertise them. `tap` accepts axes on profiles
that advertise axis capabilities in full `status`.

## Tool availability

**Upstream debugger operations**: `read_memory`/`write_memory`
(`memory.read`/`memory.write`, base64 on the wire), `dump_memory` (streams each region — today
`main`, user RAM — via `memory.read` in 128 KiB chunks to `<name>.bin` + `regions.json`, plus a
`state.json` register snapshot, the same `.bin`/`regions.json`/`state.json` bundle the cross-ROM
diff loader consumes for every adapter), `find_pattern` (a bounded `main`-memory scan returning
region-relative offsets), `get_state` (`cpu.getAllRegs`'s GPR category
flattened to `cpu.<name>`), `disassemble` (`memory.disasm`), `set_breakpoint`/`clear_breakpoint`/
`list_breakpoints`/`clear_all_breakpoints` (`cpu.breakpoint.*` for exec, `memory.breakpoint.*` for
read/write, both with an optional `condition` expression), `step(unit="instructions")` (the MCP
maps this to the bridge's `step_instructions` wire method, which repeats `cpu.stepInto` because
PPSSPP has no step-count parameter), `pause`/`resume` (`cpu.stepping`/
`cpu.resume`), `poll_events` (draining PPSSPP's spontaneous `cpu.stepping` events), `set_input`/
`press_buttons` (`input.buttons.send`/`input.buttons.press`), `reset` (`game.reset`), and
`get_rom_info` (`game.status` for id/title + a locally computed sha1 of the `EMUCAP_CONTENT` image
— PPSSPP's WS API never exposes a content path or hash itself).

**Maintained native operations** (source patches extend upstream debugger commands):

The bridge retains at most 128 breakpoint IDs, counting duplicate logical registrations.
Clearing an ID releases its slot; a shared native breakpoint remains until its last bridge ID is
cleared. Native WebSocket CPU/memory additions also share a 128-entry limit checked on the CPU
thread. Replacing an existing native identity remains available at capacity. GUI-created entries
count toward this native admission limit; temporary stepping and the fixed GPR set are separate.

- `screenshot` — `emucap.screenshot`. The [baseline](patches/0000-baseline.patch) reads the existing
  PSP display framebuffer on the emulation thread while preserving a CPU halt.
  Like upstream game screenshots, it crops to 480×272 at native scale, excluding host UI and
  postprocessing. Reading the host swapchain here could instead return a newly cleared UI frame. It does not resume, step, or schedule
  a VSYNC for a halted CPU. Running captures retain the next-VSYNC GPU halt path. Each read owns
  its copied buffer through encoding, including memory-backed display buffers; busy requests, changed stops, unavailable output, and timed-out
  reads fail rather than returning a previous result. GPU teardown/recreation invalidates pending reads. Queued timeout work is discarded; an
  already-started host read may finish into its private buffer, which is not returned or reused.
  Readback waits at most 5s; running capture may first wait another 5s for GE halt. The bridge
  uses a 12s response budget. The image is existing display-buffer content, not a newly presented frame at the stopped
  CPU instruction. Unbuffered hardware rendering that exposes only a host backbuffer is rejected.
- `save_state`/`load_state` — `savestate.save`/`savestate.load`. The fork's handler breaks the CPU
  into stepping if it is running and waits for native completion. A completed save restores
  the prior run/halt state; a load returns `state: frozen` from the EmuThread and stays stopped.
  GPU-stepping entry is rejected before enqueueing. A timed-out operation is not cancelled and
  does not automatically resume; its eventual effect remains unresolved until native completion.
- `step(unit="frames")` — `emucap.frameStep` advances exactly the requested number of emulated PSP
  VBlank-start boundaries and returns frozen. A breakpoint or other native stop returns
  `interrupted` with the completed count. The MCP `tap`, `hold_until`, `regression_run`, and
  `verify_determinism` composites are admitted on top of this exact clock and native savestate.
- `probe` — the Rust bridge halts first, then composes one native state load, exact frame advance,
  and frozen memory read without another client request interleaving. Halting first prevents the
  load acknowledgement from restoring a previously running CPU between restore and step. It uses
  the same fork commands as the preceding two items and does not require another host hook.

**Debugger data with an emucap contract**:
- `call_stack` — frozen-only `hle.backtrace`, bounded to 256 frames. PPSSPP derives the stack from
  MIPS code analysis and thread entry/stack bounds; optimized or unusual prologues can end the walk
  early, so `status.contracts` advertises `debug.call-stack="best_effort"` rather than an
  authoritative unwind.

**Profile boundaries (`status.methods` is authoritative)**:
- raw wire `run_frames` — exact frozen-terminal frame `step` is the supported time primitive.
- `watch_register`, `set_trace`/`get_trace`, and `break_on_reset` have no native hook in this
  profile. They are not advertised as future methods; callers discover only working operations.
- Structured breakpoint value-conditions (`value`/`value_mask`/`value_len`) — unsupported; use a
  raw `condition` expression (PPSSPP's own expression language) instead, or
  `pc_min`/`pc_max`, which the bridge compiles into one automatically.
- BP kind `nmi`/`irq`/`dma`, range exec breakpoints (`start` must equal `end`), and
  `auto_savestate`/`snapshot` breakpoint options.

## Batched memory and execution speed

Batch payloads are acquired by one native command into a private response buffer. The bridge
validates its full length before exposing any ranges. Native stop epochs remain stable across
repeated reads and pacing queries at the same halt. A pacing failure after an attempted mutation
terminates the control channel with the last verified policy. Follow the recovery action in
`status` before issuing further commands. It does not claim that the emulator process exited or
that guest progress was undone.


`read_memory_batch` reads up to 64 ranges (64 KiB) of `main` while the CPU is halted.
`debug.execution_speed` sets an integer 1–10000 percent of the PSP refresh or unlimited through
the native `emucap.pacing`; fast-forward reads back as unlimited, and a debugger, custom or analog limit or
netplay's forced rate as `custom`. Headless debugger sessions are paced (launch default 100
percent); frame waits sleep in 10 ms slices that end on a debugger break or a pacing change, and
a resume does not owe the halted time. `status.frame` is the VBlank clock, and a frame step that
reaches the native 240 s budget returns `reason: "host_deadline"`.

## Operational notes

- **Headless renderer validation** uses the packaged interpreter and assets.
  Set `EMUCAP_PPSSPP_HEADLESS_GRAPHICS=gles` for an ordinary headless launch
  with a working OpenGL context. The [recovery check](../../_tests/live/ppsspp/renderer_recovery.py)
  selects this mode with `--headless`. It checks the saved renderer images,
  a rejected load, exact replay and recovery after a late failure.
  The launcher disables guest dispatch recording in this mode. Leave the
  variable unset for software rendering, controlled starts or repeatable runs.
- **Hardware-renderer restore** now requires a managed revision 9
  `SaveStart` state. Use the same backend, render and window dimensions,
  shader chain and settings. Supported snapshots use buffered, single-layer,
  single-sample RGBA8 targets and exact depth/stencil transfers. Unsupported
  configurations such as MSAA fail the save. Software and older hardware
  saves cannot supply the renderer record. Keep the original producer for
  legacy states. The [guest replay test](../../_tests/native/psp-render-restore.py)
  checks immediate and consecutive pixels, depth-dependent drawing,
  post-processing history and rejected loads.
- A preflight rejection preserves the previous halt. If a load fails after
  guest application begins, or completion is uncertain, stop the exact
  launch and start a fresh one. The bridge retires the affected producer.
- **Halt-on-start**: headless `--debugger` starts at the entry point; GUI launch normally runs
  and managed frozen launch pauses through the bridge. Native GUI debugging can select `-s`.
- **Stop provenance**: receipts retain PPSSPP's native reason, related address and breakpoint hit.
  `poll_events` uses those fields first; PC and hit-count matching remain compatibility fallbacks
  for older producers. Simultaneous fallback-only memory hits remain best-effort.
- **Ack-name mismatch**: `cpu.stepInto`/`stepOver`/`stepOut`/`runUntil`/`nextHLE` ack via a
  `cpu.stepping` event, not a reply of their own name — a naive client that blocks for a reply
  literally named `cpu.stepInto` hangs forever.
- **`press_buttons` needs a running emulator**: PPSSPP's timed press only auto-releases after
  enough emulated frames elapse, which never happens while the CPU is halted for the debugger —
  halted calls are rejected up front rather than hanging. `set_input` (a held state, not timed)
  works regardless of run/halt state.

### Pinned Linux desktop dependencies

Release builds prepare SDL3 3.4.22 and SDL3_ttf 3.2.2 from `sdl.lock` with `build-sdl.sh PREFIX WORK`.
The helper verifies source archive hashes and installs into the supplied prefix. Pass that prefix
through `CMAKE_PREFIX_PATH`, its `lib/pkgconfig` through `PKG_CONFIG_PATH`, and its `lib` through
`LD_LIBRARY_PATH` when building/running locally. The release packager collects the shared libraries
and their installed license notices. A headless-only local build can still use
`EMUCAP_PPSSPP_BUILD_GUI=0` with the GUI requirement unset.

Linux GUI guest dialogs use Fontconfig fallback fonts. Install fonts for the game's language;
Debian/Ubuntu's `fonts-noto-cjk` supplies Japanese, Korean and Chinese glyphs. These are runtime
system fonts, separate from the SDL libraries collected into the native package.

### Allegrex clock at a debugger stop

A host advertising `status.processor_clock_capability` samples the active Allegrex registers,
CoreTiming ticks, current clock frequency, delay-slot flag and S/T/D VFPU prefix registers
in the same CPU-thread callback. A parked `get_state` returns these fields in
`processor_observation`. Compare ticks only within the same process generation and native
clock epoch. Core initialization and timing-state restoration start a new epoch. Frequency
can change during execution. A pair of frequency samples alone does not determine elapsed
wall time. Running CPU reads and saved kernel-thread contexts carry no parked clock sample.

### Controller samples and guest reads

A managed headless interpreter advertises `capability_notes.controller_history`. Read `get_state.psp_controller` while frozen. A `vblank_sample` or `timer_sample` row records the time and buttons published to the native ring, all four analog bytes in little-endian order, the slot and a one-based sample sequence. Use `debug.read_input_polls` at a stop to page through publications by exclusive sample sequence. Selector 0 denotes VBlank and selector 1 denotes the timer. Check `generation`, `clock_epoch` and `dropped_before_cursor` when appending observations.

The interpreter accepts `debug.queue_input_poll_replay` while frozen. Pass the latest poll page's `generation`, `clock_epoch` and `last_sequence` (as `after_sequence`), with up to 1,024 ordered `{selector, controller_word}` entries. Each word supplies the twelve physical digital buttons in PSP bit order (mask `0xf3f9`). The analog sticks and other bits retain their native values. Each matching publication reports the original `native_word`, applied `controller_word` and `replayed`. An empty plan cancels the owner's pending entries. A selector mismatch ends the plan at that sample and leaves its native value in the ring. Read `replay_status`, `replay_consumed` and `replay_remaining` to see where replay stopped. Restoring a save discards pending entries and starts a fresh cursor. Finish or cancel the plan before recording a CPU window.

A guest copy records its destination address, the timestamp from the sampled slot and the word actually written after user masking and optional inversion. Its kind identifies a peek, an immediate read or a read completed when a waiting thread woke. A peek may copy the same slot repeatedly.

Use `events` and `first_retained` to locate the latest 64 events within their clock epoch. A restore starts a new diagnostic history. A copy from an inherited or initialized slot has a null sample sequence until a new publication fills that slot. The source timestamp and returned bytes remain available. `service_tick` and `next_cpu_ordinal` describe the CPU scheduler at the hook. For a synchronous copy immediately following a dispatched Allegrex syscall, `syscall` also contains its ordinal, opcode, PC and dispatch tick, including pending delay-slot cycles. A sample or deferred copy can occur while the guest thread waits. [Controller and syscall test](../../_tests/live/ppsspp/controller_samples.py)

### Allegrex instruction recording

Managed headless launches with a verified build sidecar run the pure Allegrex interpreter with host function replacements disabled. The launcher stages the boot file and asset tree. The bridge checks the native loaded path and hashes the staged content. The receipt binds the boot bytes, executable, PPSSPP revision, patch stack and runtime asset digest.

Select `psp_allegrex_instruction` and `psp_allegrex_instruction_fence` together with `frame_boundary` and `frame_completed`, using `next_frame_boundary`. A dispatch row contains the fetched 32-bit opcode, PC, delay-slot target and pre-handler GPR, HI/LO, LL, FPU and VFPU state. The four register-bank byte strings use little-endian words. VFPU scalar indices follow the guest architecture. Taken slots count as dispatches. A skipped branch-likely slot, an unsuccessful fetch and host HLE work contribute zero dispatches. Guest instructions in PPSSPP's generated kernel stubs remain visible at their runtime addresses.

At VBlank start, native code samples the absolute next-dispatch ordinal. At the subsequent frozen stop it requires the same ordinal, VBlank number and clock epoch and reads the parked CoreTiming tick. Finishing the current HLE handler can charge cycles between these two observations. Interval clocks use the parked tick, while opcode clocks include pending interpreter cycles for the current delay-slot group. Reset and native state restoration start a new epoch. Each frame holds up to 600,000 full-state dispatches, read in pages of at most 256. Overflow invalidates the interval.

For a reproducible RTC, request a managed headless launch with `execution_profile: "repeatable"`. The `ppsspp_psp_repeatable` profile parks at the boot PC before dispatch ordinal zero, seeds the guest clock to 2000-01-01 00:00:00 UTC and advances it by CoreTiming microseconds. Both local-time conversion and the guest timezone setting use UTC. The launch and recording capability carry the hash of `repeatable-conditions.json`. The runtime component digest binds that hash together with the assets. Ordinary launches use host time for the initial RTC seed.

With the repeatable profile, select `origin: "launch_first_instruction"` and `psp_allegrex_launch_fence` in place of the VBlank fence. The opening event records the parked HLE boot PC, frame zero, dispatch ordinal zero, CoreTiming tick zero and the native epoch. The first fetched instruction must match that PC and tick. The initial frame is a partial interval from HLE entry to the first native VBlank. The opening fence sets `initial_partial_frame` to true. Continue at `next_frame_boundary` for later windows. A guest dispatch, VBlank, debug write, reset or state load invalidates the original opening.

PPSSPP 2.0.1 stores boot metadata, MMIO and Media Engine state. Managed `SaveStart` revisions 7 (software), 8 (marked software) and 9 (hardware) include the RTC mode. A load preserves the guest clock origin and starts a new dispatch epoch. An ordinary software load keeps the session's VBlank counter. A hardware load restores the captured display counters. A real game reset returns to the boot PC in a new power-on epoch.

Keep the previous native build to load older saves. The offline `inspect-psp-save` command can still read marked revision 5 as well as revision 8. It does not convert saves between versions.

The fixed profile also seeds `sceKernelLibcTime` on boot, reset and load.
Older fixed saves can contain a separate host-time seed. Future calls now
use the fixed RTC, while values already copied into game RAM remain intact.
Start from power-on to reproduce a run that previously read host seconds.
The [RTC check](../../_tests/live/ppsspp/fixed_rtc.py) reads both clocks
from the guest.

The software renderer writes a version 8 `SaveStart` marker at a valid Allegrex instruction in a managed repeatable launch. It contains the SHA-256 of the staged boot media, the original VBlank number and the full dispatch coordinate, including opcode, tick, delay-slot state and all register banks. To start a recording there, run `emucap inspect-psp-save /absolute/path/to/state.ppst`. Supply its JSON output as `save_start` to `debug.record_window` with `external_save_alignment`, zero alignment frames, `frame_boundary`, `psp_allegrex_instruction`, `psp_allegrex_save_fence` and `frame_completed`. The native recorder restores a private copy of the verified bytes, compares the restored CPU with the marker, and opens the partial frame with the saved VBlank number. The producer and bundle reader check the actual ordinal-zero instruction against the declaration. Subsequent windows use the ordinary VBlank fence. A standalone `load_state` with `expected_sha256` also checks marked bytes and restored CPU state. [Saved dispatch test](../../_tests/live/ppsspp/saved_dispatch.py)

The baseline adds joint Allegrex and controller windows to the repeatable headless profile. Select `psp_controller_event` and `psp_controller_fence` along with all four CPU and frame classes. Start at a marked PPST or at the next VBlank boundary. Each frame carries the opening and closing counters for all controller events and for ring publications. Subtract publications from total events to count guest copies. The native recorder retains up to 65,536 controller rows per frame, independently of the 64-row interactive history.

To supply digital inputs, pass `poll_replay` with format `psp_controller_replay_v1` and an `entries` array of up to 1,024 selector/word pairs per recording request. VBlank and timer publications consume one matching entry each. An empty declared plan requires zero publications. Missing, unused or mismatched entries prevent a complete receipt. Without a plan the same window records native inputs. Service events carry their own CoreTiming domain and the ordinal of the next Allegrex dispatch. A synchronous guest copy can also identify the actual syscall. Use `emucap verify-controller-polls` to check the counters, ring slots and copies, and `emucap compare-instruction-campaigns` to compare split and continuous captures. [Joint recording test](../../_tests/live/ppsspp/controller_recording.py)

### Comparing executed words with the primary ELF

Run `emucap lookup-psp-elf-fetch BUNDLE --manifest-sha256 DIGEST --image PROGRAM --address PC` with the original standalone fixed-address MIPS ELF or a PBP containing that ELF in DATA.PSP. The command verifies the primary image SHA-256 and the complete Allegrex dispatch interval. It counts every dispatch whose opcode matches or differs from the initial loaded word, and every dispatch outside the load ranges. At the requested virtual PC it gives the first and last observation for each class. Physical RAM aliases resolve to the same image bytes, while counts at the requested PC retain the original virtual address.

The four byte coordinates identify the ELF segment and absolute offset in the supplied file, including the PBP member offset. A zero-filled part of a load segment has an initial value of zero and carries its own source tag. Later overlapping segments supply the affected bytes. A changed opcode can result from a loader fixup or a subsequent guest write. For a relocated primary ELF or PRX, select `psp_allegrex_module_launch_fence` in place of `psp_allegrex_launch_fence` in the repeatable first-instruction recording. At both ends, the loader identifies the entire file passed to LoadExec, the ELF member range, entry PC, load bias and the PT_LOAD ranges copied by the native loader. A restore, subsequent module load or primary unload invalidates the observation. The reader checks each reported range against the original ELF headers. The ELF member limit is 256 MiB. [Native ELF and PBP recording test](../../_tests/live/ppsspp/elf_fetch.py)
