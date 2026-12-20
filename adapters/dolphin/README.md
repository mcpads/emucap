# emucap — Dolphin (GameCube / Wii) adapter

The Dolphin adapter adds live PowerPC debugging for GameCube and Wii. The supported path is a
pinned upstream build with repository-owned patches. A small emucap service runs inside Dolphin
and connects directly to the Control MCP listener over NDJSON.

`status.methods` and `status.memory_types` are authoritative for every live session.

API 10 can mark a frozen VI field and record the next PowerPC dispatch after restoration.
`save_state_marked` serializes at the live VI callback coordinate and checks frame, ordinal,
epoch and tick again after serialization. It writes a pending file without advancing the guest.
In a separately launched recording session, `calibrate_saved_dispatch` restores that file and
executes one VI field. Calibration observes the actual interpreter fetch and all 237 state cells,
leaves the session at the following field, and publishes a finalized file to a new path.
A session that has issued a pending file cannot perform calibration. The files retain the
exact native save bytes and bind the managed content, firmware, binary and runtime component
identities. Recording accepts the finalized file at zero alignment frames and compares the
first fetch and both native counter fences. The VI callback observation belongs to the runtime
that issued the pending file. Its embedded digest checks file integrity, and provides no
authentication against a local writer who replaces both the data and its digest.

`launch(sound=true)` selects Dolphin's native default audio backend and verifies initialization
and successful start before accepting the managed launch. The default `sound=false` selects
`No Audio Output`. `status.audio_output` reports the actual backend, stream lifetime and native
start/stop results, including failures. A frozen guest normally has a stopped stream with a
verified earlier start. Host volume and device delivery remain native output behavior.

Bounded multi-frame advances retain output across their internal frame stops and finish with
native CPU/audio cleanup. A native refusal after partial progress returns `interrupted` with
`reason=native_rejected` and the completed frame count. Mixer playback settings are copied coherently for each mix operation;
sample-rate reads and writes are synchronized. `EMUCAP_SANITIZERS=thread bash
adapters/dolphin/test-mixer.sh` checks the actual Mixer/Config concurrency paths on a prepared
native source tree. Device playback and guest behavior use the runtime profile witnesses.
`_tests/live/dolphin-advance-test.py --sound` verifies output cleanup after completed advances,
breakpoints and connection loss using its own native child and caller-provided content.
Add `--shutdown` to require graceful native termination during an active advance.

A restore before the first XFB clears stale native presentation identity so frame continuation
starts from the saved origin. `_tests/live/dolphin_frame_restore.py` checks repeated and paced
continuation using caller-provided profiles and checkpoints. `status.cpu_core` reports the
configured CPU enum. `get_state.runtime_components` reports the actual CPU engine, SC/DC,
actual deterministic GPU-thread mode, DSP engine and worker presence, and selected video backend
under the CPU/DSP/FIFO guard.
It is separate from architectural registers and is null outside an active core. The witness
accepts `expected_runtime_components` to check profile selection and verifies that repeated
frozen reads preserve the boundary and running reads leave execution running.

New snapshots preserve the current presentation, live texture references and every EFB color/depth
sample, including stereo layers, independently of optional texture-cache saving. Loads return
`presentation_history: restored`. Legacy snapshots remain loadable and return
`presentation_history: legacy_unavailable`; their missing display history cannot be recovered.
New files use an explicit presentation-format descriptor and are rejected by the old reader.
The native CPU/context owner retains each state operation through its response attempt.
`_tests/live/dolphin/presentation_continuation.py` checks ordered continuation across pacing
policies with the independently authored Wii fixture; its usage is in the
[fixture guide](../../_tests/live/dolphin/wii-pacing-fixture/README.md).

Texture-cache save and restore share limits of 4,096 entries, 1 GiB of serialized pixels,
1 GiB of estimated native image storage, 65,536 layer/mip uploads, and 65,536 reference/address/hash
associations. Required presentation textures count toward these limits. Restore checks the complete
cache section before replacing the existing cache; an over-limit save fails before texture readback.

## Recording a PowerPC instruction interval

Use a managed headless launch with `execution_profile="instruction_recording"` and a
standalone DOL, ELF or supported single-file disc. The launcher selects the single-core
PowerPC interpreter, creates a fresh user directory, and verifies the executable, Sys
tree and media bytes copied into the generation. External configuration imports and
multipart media cannot establish this profile. The selected input and its private boot
copy must have matching hashes. The runtime identity also includes the bundled GC/Wii
firmware-resource manifest.

After pausing, read the current capability revision. Request `debug(record_window)` with
`origin="next_frame_boundary"`, a frame count and the four event classes
`frame_boundary`, `dolphin_ppc_instruction_block`, `dolphin_ppc_instruction_fence`
and `frame_completed`. Each recorded frame is one completed native VI field. If the
current stop has no exact VI fence, the producer advances to the next field boundary
before opening the window. A subsequent adjacent window can reuse an exact closing
fence. The clock is the Dolphin CoreTiming scheduler tick.

Each instruction carries the actual fetched word, effective and physical PC, translation
mode and 237 architectural state cells covering GPRs, paired FPRs, status and mapping
registers. An HLE instruction hook, failed fetch, zero-word exception, interrupted field,
loss, or unverified terminal stop prevents a complete trace receipt. The witness compares
the archive with the independent native ring and checks adjacent windows and save replay.
[Managed recording witness](../../_tests/live/dolphin/record_window.py) ·
[Instruction block decoder](../../src/bundle/instruction_block.rs)

## Native adapter

The native adapter keeps Dolphin's normal JIT for free-running execution. It temporarily switches
to the interpreter only while servicing instruction-step requests, so
`step(unit="instructions")` remains instruction-exact without making normal execution slow.

The patch stack adds:

- native service startup and shutdown hooks;
- GameCube controller and emulated Wii Remote core-button override support;
- owned PowerPC exec/read/write breakpoint events with hit-time access context;
- PowerPC disassembly and ABI stack walking;
- bounded current-frame screenshot capture;
- synchronous savestate capture and restore;
- synchronous hardware reset-button release completion;
- build-system entries for the native service.

The current build uses [Dolphin 2609b](https://github.com/dolphin-emu/dolphin/releases/tag/2609b).
The launcher checks the source revision and patchset digest in
`emucap-dolphin-build.json` as a pair against `upstream.lock`.
Host APIs 9 through 11 retain their own 2609a pairs.

## Build

On macOS or Linux:

```sh
adapters/dolphin/build.sh
```

Dolphin uses the [native patch series](patches/0000-baseline.patch). The 51 original patches
are now in `patches/0000-baseline.patch`. Both build recipes apply later changes
in filename order. The script checks out the pinned revision under
`adapters/dolphin/work`, applies the series and builds the following targets.

- `dolphin-emu-nogui` for the default headless path;
- `DolphinQt` for `display=true`, when the Qt dependencies are available.

The headless target is required. The GUI target is best-effort and may be skipped with
`EMUCAP_DOLPHIN_BUILD_GUI=0`.

On Windows, `build.ps1` discovers Visual Studio 2026 or Build Tools and uses CMake/Ninja to build
`DolphinNoGUI.exe` for headless launches and `Dolphin.exe` for visible launches under
`adapters/dolphin/work/dolphin-src`, and writes the same metadata sidecar expected by the native
launcher. `-Src` selects the build checkout and `-Jobs` sets parallel compilation (default 2).
The target is x64 on both Intel/AMD and ARM Windows build hosts.
The isolated Windows runtime retains adjacent DLLs, `Sys`, `QtPlugins`, and
`qt.conf`; each session receives a separate user directory.

Unix builds also run `test-settings.sh` against the patched native configuration sources. To
repeat it, use `bash adapters/dolphin/test-settings.sh`; set `EMUCAP_SANITIZERS=thread` or
`EMUCAP_SANITIZERS=address,undefined` for sanitizer checks. The test covers concurrent writes,
cache visibility, callback ordering, layer changes and writes during settings-file I/O. Pacing
tests cover verified replies, competing writes, native clamps and deadlines during notification.

`test-state-failure.sh` checks native serializer bounds, image extents and readback failures.
`python3 _tests/native/dolphin-texture-admission.py --source <prepared-dolphin-source>` exercises
the actual cache admission/save/load methods with controlled backend allocation and upload calls.

## Launch

Use the MCP launcher:

```text
launch(content_path="<game.iso|game.gcm|game.rvz|game.wbfs>", system="gamecube")
launch(content_path="<game.wbfs|game.iso|game.rvz>", system="wii")
```

GameCube and Wii share several container extensions. Pass `system` explicitly when media inference
cannot distinguish them.

Headless mode is the default. `display=true` selects the compatible DolphinQt build and opens its
render window. Both modes run from an emucap-owned portable copy with a launch-generation `--user`
directory. The fork also routes DolphinQt state through that directory, and the launcher rejects
redirecting symlinks inside the portable tree, leaving an installed Dolphin and its profile
untouched.

Follow the normal connection sequence:

1. Call `bootstrap`.
2. Call `launch_plan` with the content path and system.
3. Call `status` immediately before `launch`.
4. After launch returns, call `status` again and use only the reported methods and memory types.

## Tool surface

The native adapter currently advertises:

- `read_memory`, `write_memory`;
- `get_state`, `status`;
- `pause`, `resume`, frame- and instruction-unit `step`, bounded native `reset`;
- `set_breakpoint`, `clear_breakpoint`, `clear_all_breakpoints`, `list_breakpoints`, `poll_events`
  for owned PowerPC exec/read/write breakpoints;
- `disassemble`, `call_stack`;
- frozen core only: `save_state`, `load_state`;
- atomic `probe` through Control's link-locked pause/resume/load/exact-frame-step/read composition;
- running core only: `screenshot`;
- GameCube and Wii: `set_input`, with a system-specific port-0 button surface.

Interpreter64 exposes `set_trace` and `get_trace` at a parked CPU. Enabling trace starts a fresh 512-row ring. Each row contains the word returned by the guest instruction cache, effective PC, MMU-resolved physical address, translation mode, native dispatch ordinal and CoreTiming tick. The tick includes completed operations in the current interpreter block. Floating-point and paired-single register halves use exact 16-digit hexadecimal bit patterns. The response reports overwritten rows and separate epoch counters for failed fetches, zero words, HLE replacements and HLE start hooks. State loads and reset start a new epoch. Cached Interpreter and JIT keep their existing breakpoint and step surfaces.

Wii input supports the emulated Remote's core buttons. Real Remotes, IR, motion and extension injection are outside the maintained input surface.

Read/write watchpoints use PowerPC effective addresses and are pausing only. A hit preserves the
public breakpoint ID, access-phase instruction PC, effective address, byte length, and value. Each
range is inclusive and bounded to 64 KiB; at most 128 adapter-owned breakpoints may exist. Ranges
whose distance could let one native access overlap more than one owned watchpoint are rejected, so
one native stop cannot be ambiguously attributed. Adapter-owned breakpoints never clear or rewrite
unrelated breakpoints created in Dolphin's own debugger.

The adapter publishes its feature-contract declaration. The Control MCP validates the declared
exact exec/read/write breakpoint surface, system-specific port 0 input, frozen savestate, and
running screenshot limits before admitting composite tools.

### Memory and registers

`memory_type="main"` uses absolute PowerPC effective addresses, such as `0x80000000`. `get_state`
returns `pc`, all 32 general-purpose registers, `lr`, `ctr`, `xer`, `msr`, and `cr`.

### Execution

`pause` synchronously reaches a frozen CPU boundary. Instruction stepping starts from that frozen
state and returns frozen. Frame stepping waits for Dolphin to present a non-duplicate frame, drains
the GPU queue at the next emulated field boundary, and returns only after the CPU is frozen again.
An emucap breakpoint hit interrupts the operation and leaves the core frozen. Both units accept at
most 5,000 steps per request, with a 250-second operation budget. Long advances emit `working`
responses with the original request ID. A debugger stop, deadline or lost connection stops further
work and joins native cleanup before another session can take ownership. Interrupted replies carry
the actual completed `count` and a budget stop reports `reason: "host_deadline"`; failure to
confirm cleanup is an error, not a frozen success. Split longer advances into checked calls.

Select `execution_profile=instruction_recording` in a managed launch or set
`EMUCAP_DOLPHIN_RECORDING=1` to use the headless interpreter
archive profile for a direct DOL, ELF or single-file GC/Wii disc. It uses a new
generation user directory, single-core interpretation, HLE DSP, skipped IPL and
a disabled Wii SD card. The loader places the boot file and the shipped `Sys`
tree under the generation, verifies both against their source identities and
marks staged files read-only. External user profiles and split or extracted
media require a separate input contract.

The host identity binds the executable and the complete shipped `Sys` tree.
`runtime_components_sha256` hashes the UTF-8 SHA256 listing in sorted relative
path order. Each record is the lowercase file SHA256, two spaces, the
slash-separated path, and a newline. `firmware_manifest_sha256` uses the same
listing restricted to `GC/` and `Wii/`. The boot identity includes SHA1,
SHA256 and byte length.

Set `EMUCAP_DOLPHIN_CONFIG_DIR` in the managed launcher's environment to a
directory containing `Dolphin.ini` and optionally `GFX.ini`. The launcher copies
those files into the generation-owned native user directory before starting Dolphin.

GameCube and Wii with the selected Interpreter64 (CPUCore = 0) publish
processor_observation on an owned exec breakpoint. The event binds the PC and
register snapshot to the native dolphin.ppc_core_timing scheduler tick before
the instruction. The interpreter accounts for previously executed opcodes even
when the breakpoint interrupts a straight-line block. At the same parked CPU
boundary, get_state returns the matching observation. Execution invalidates
that stop. State deserialization and managed reset release advance its clock
epoch. Compare ticks within one launch and epoch under the same timing profile.
The scheduler models elapsed guest time and can reflect overclock settings.
JIT and Cached Interpreter retain their existing breakpoint and register surfaces.

The headless macOS arm64 witness uses
`_tests/live/dolphin/instruction_breakpoints.py --cpu 0 --adjacent-ticks 1`
with the generated GC pacing DOL at PCs `0x800031f4/0x800031f8` and the Wii
libogc pacing ELF at `0x8000419c/0x800041a0`. Each site was reached twice from
the same saved origin. GC returned ticks 1,954,067,824 and 1,954,067,825.
Wii returned 1,495,962,019 and 1,495,962,020. Absolute values depend on the
saved origin. Both parked reads matched every register and the event clock.
The GC Cached Interpreter and JITARM64 runs each checked two halts with the
instruction clock omitted.

### Batched memory and execution speed

`read_memory_batch` reads up to 64 ranges (64 KiB) of `main` inside MEM1 (`0x80000000`) and, on Wii,
MEM2 (`0x90000000`) under one CPU guard while the core is paused. `debug.execution_speed` sets
Dolphin's own emulation speed (integer 1–10000 percent, or unlimited) on the host thread, as the
Dolphin UI does; the fast-forward hotkey reads back as unlimited and a speed outside the integer
domain as `custom`. Frame steps follow the speed. Host patch `CoreTiming-sliced-throttle` makes the
CPU thread's throttle sleep in 10 ms slices and stop sleeping when a pause or CPU lock is requested,
so control stays responsive at slow speeds. `status.frame` is the VI frame counter.

After a speed change, a concurrent settings reader can briefly delay verification.
The host retries acquiring the settings lock for readback up to four times within
the existing deadline. The write and notifications run once. Verification still
compares the speed, temporary override and all three revisions. If these changed
or the host cannot verify the write, it retires control of that runtime.

`reset` owns an isolated native reset-button press and release, resumes only for that guest-time
window, and freezes in the exact release callback. This is the same hardware reset-button surface
used by Dolphin's UI; completion does not claim that guest software has finished rebooting. A
pausing emucap breakpoint may preempt it. Reset preserves host pacing and emits progress while
waiting within the bounded operation budget. Interruption, disconnect and timeout cancel owned
events, release the button and verify the native stop; unverified cleanup retires process control.
User and movie taps use a different event identity. `_tests/live/dolphin-advance-test.py --reset`
checks release, breakpoint and disconnect behavior; `--shutdown` adds the native exit gate and
`--frozen-shutdown` selects its frozen one-percent case. Managed headless shutdown reaches native
host teardown independently of guest pacing. `test-platform-shutdown.sh` checks native managed
and unmanaged shutdown routing on a prepared source tree.

### Breakpoints

Exec breakpoints stop before the matching instruction. Read/write watchpoints report the accessed
address, value and access phase. `poll_events` includes the adapter breakpoint ID, PC and PowerPC
register snapshot. Adding or removing an exec breakpoint clears the relevant JIT cache state.

Pending events are bounded to 256 entries and 1 MiB of compact JSON. Overflow removes the oldest
events; a single oversized event is discarded whole. `poll_events.dropped` reports losses since the
previous poll and then resets. Event loss does not suppress the native breakpoint stop.

### Disassembly and call stacks

`disassemble(address, count)` uses Dolphin's Gekko decoder and returns fixed-width PowerPC rows as
`{addr, bytes, text}`. Addresses are absolute effective addresses and must be four-byte aligned.

`call_stack()` uses Dolphin's ABI stack-chain walker and returns frames from outermost to innermost.
Optimized code, a damaged stack, or a title that does not maintain the expected chain can produce a
partial or invalid result, so the live contract reports `debug.call-stack="best_effort"`.

### GameCube input

GameCube controller port 0 accepts lowercase `a`, `b`, `x`, `y`, `z`, `l`, `r`, `start`, `up`,
`down`, `left`, and `right`. `set_input([])` releases the override and returns control to Dolphin's
native input path. `status.input_override` reports whether the adapter currently owns the pad.
Other ports, malformed axes, and unknown buttons fail before changing the active override.

### Wii input

Wii Remote 1 accepts lowercase `a`, `b`, `one`, `two`, `minus`, `plus`, `home`, `up`, `down`,
`left`, and `right`. The launcher selects an emulated Wii Remote for the current isolated run,
without changing the user's installed Dolphin profile. The adapter verifies Dolphin's effective
source after core initialization and advertises `set_input` only while that source is actually
`Emulated`.

The override owns only the core-button field. IR, acceleration, MotionPlus, extensions, and the
rest of Dolphin's desired state remain Dolphin-owned. `set_input([])` releases the field back to
the native emulated-controller path. `status.input_device` reports the effective source, surface,
and last consumed sample; `status.input_override` reports persistent ownership. GameCube button
names and analog axes are rejected for Wii before mutation.

Run `adapters/dolphin/test-input.sh` for the production parser and ownership test. Runtime
promotion also requires evidence that a bounded override is consumed, released, and followed by a
native sample without carrying ownership into another launch.

### Savestates

`save_state` and `load_state` require a frozen core and return frozen on success. Save captures
one CPU/device snapshot, completes compression to a same-directory staging file, validates the
result, and publishes it only after all work is complete. Load rejects missing files before
mutation and acknowledges success only after Dolphin has restored the complete snapshot.
A failed load with successful rollback keeps the session usable. `recovery_failed` means rollback
failed: the CPU is powered down and the managed session must be restarted.

### Screenshots

`screenshot` captures the next frame presented after the request and returns a PNG with dimensions,
launch generation, and `freshness="current"` provenance. It is bounded to two seconds. A frozen
core is rejected before a capture is armed; the adapter never resumes guest execution implicitly.

### Linux runtime resources

Standalone builds stage `Sys` beside each executable. Managed launch copies those immutable
assets into the per-session runtime; configuration and saves remain under the isolated user
directory. Linux containers running Wii need sufficient `/dev/shm`; use `--shm-size=1g` with
Docker for the guest memory mappings.

Linux GUI compilation needs Qt's private development headers (`qt6-base-private-dev` on
Debian/Ubuntu). Set `EMUCAP_DOLPHIN_REQUIRE_GUI=1` to require the GUI target as well as
headless; release CI uses this mode. Local headless-only builds can use
`EMUCAP_DOLPHIN_BUILD_GUI=0` with the GUI requirement unset.

### First PowerPC instruction of a standalone executable

With a standalone DOL or ELF, request `execution_profile="instruction_recording"`
and `start_frozen=true` in a managed headless launch. Inspect `status.launch_start`
for the executable entry PC and frozen boundary. Choose `origin="launch_first_instruction"`
with `frame_boundary`, `dolphin_ppc_launch_fence`, `dolphin_ppc_instruction_block`,
and `frame_completed`. The capture starts with ordinal zero before the first guest
PowerPC dispatch and ends at the requested completed VI field. The first field
includes the portion following host boot setup. A pending VI callback can close
this field before the first dispatch, with both independent fences at ordinal
zero. Request two fields to include the following field. When any instructions
are present the verifier checks the first EIB1 PC against the executable entry.
Subsequent windows use `next_frame_boundary` and `dolphin_ppc_instruction_fence`.
Starting the archive, a guest dispatch, reset, state load, or debugger memory edit
consumes the entry stop.

Dolphin loads the executable, initializes the guest registers and memory, and
uses emulated IOS58 for a direct Wii executable. This profile skips the IPL.
Optical boot executes guest apploader functions inside the boot routine before
the debugger service starts. Use the ordinary instruction-recording profile and
a completed VI field for optical media. Hardware reset and optical apploader
entry have separate evidence requirements.

### GameCube serial-interface publications

API 11 supports the standard GameCube pad on port zero with ports one through three
empty. In this topology the managed interpreter can record the periodic SI input
register latch and the eight-byte direct response to SI buffer command 0x40. The
periodic event contains the high word after the SI manager preserves ERRLATCH. The
direct event contains the reply bytes as copied to SI communication RAM. Ordinary
reads of those registers or RAM reuse the published value. They emit no additional event.

The managed GameCube recording profile writes a generation-local GCPadNew.ini.
It keeps port zero connected with no host device or button mappings and includes
the exact INI bytes in the execution profile hash. The adapter checks the active
configuration, port topology and interactive input ownership when it reports
recording capabilities. Refresh the public status after changing any of these.

Select both `dolphin_gc_si_publication` and `dolphin_gc_si_fence` alongside the CPU
block, CPU fence and both frame events. Every VI field includes absolute periodic and
direct counter endpoints, a native SI tick and the next PPC dispatch ordinal. Each
publication records both original and applied response words. SI ticks use the
device's own CoreTiming observation. The next PPC ordinal places the publication
between CPU dispatches, including when a store to SI starts a direct transfer.

An optional `gc_si_pad0_replay_v1` plan declares each publication's selector
(0 periodic, 1 direct) and its physical digital button bits (`0x1f7f`). Playback
changes just those bits in the high response word. The low word, analog data,
status bits and controller-internal processing keep their native values. The limit
is 1,024 replay entries per window and 8,192 observed publications per field. An
unexpected selector, missing or extra publication, topology change, or native
storage loss invalidates the window. The observer covers frame and calibrated-save
origins on the managed GameCube interpreter.

### Wii Remote 1 reports delivered to guest IOS

API 12 can record Bluetooth bulk-IN writes from a single emulated Wii Remote on a
managed Wii interpreter. The launcher creates a fresh WiimoteNew.ini with Remote 1
enabled, an empty host device, no input bindings or extension, and the other remotes
and balance board disabled. The execution profile hash includes those configuration
bytes. Interactive controller ownership suspends this recording capability.

Request `dolphin_wii_acl_publication` and `dolphin_wii_acl_fence` with the CPU
block, CPU fence and both frame events. A publication records the interrupt-channel
HID bytes copied to the actual IOS buffer, the guest buffer and request addresses,
the handle and channel, and the next PPC dispatch ordinal. Immediate writes and
deliveries from the native ACL queue share the delivery counter. A source ordinal
and tick identify the original emulated HID callback. Pending reports can cross
a VI field or survive a marked save. The per-field fences report both generated
and delivered counts, outstanding queue size and dropped reports. A field with a
native drop fails verification.

The eligible HID data report IDs are `0x30` through `0x37`, `0x3e` and `0x3f`.
An optional `wii_acl_remote1_replay_v1` plan selects the report ID at each delivery
and supplies its digital bits in the native low-byte-first button word. For
example, A is `0x0800` and all physical core buttons together use `0x9f1f`.
Replay preserves the motion bits and remaining report bytes. One window admits
at most 1,024 plan entries and each field admits up to 8,192 publications.

When a marked Wii save advertises this profile, its v2 envelope binds the
serialized ACL queue and ordered source tags to the original Dolphin state.
Queue version 2 also carries the exact HID bytes for each tagged report in
`reports_le`. The native loader and offline verifier compare those bytes with
the matching packet in the serialized queue. Independent calibration checks
the restored queue before capturing the first guest instruction. An ordinary raw
state has no source tags for packets already pending at restore. Until those
packets drain, the adapter advertises CPU recording alone.

### Standalone DOL fetches

`emucap lookup-dolphin-dol-fetch CAPTURE --manifest-sha256 DIGEST --dol BOOT.dol --address 0x80003300`
uses each recorded PPC translation at the selected virtual PC. It groups observations by physical
address and translation mode, compares big-endian instructions with the launch file, and identifies
32-byte loader alignment padding. The reader accepts disjoint direct DOL sections in standard
MEM1 and Wii MEM2. [Direct boot and guest code modification](../../_tests/live/dolphin/dol_fetch.py)
