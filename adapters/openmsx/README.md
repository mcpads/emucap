# openMSX adapter

This directory pins openMSX 22.0 for the `msx`, `msx1`, `msx2`, and `msx2p`
system profiles.
`emucap-openmsx-bridge` remains a separate Rust process that owns the emulator's XML stdio
control channel. The pinned host patches provide readback-checked joystick ownership, a renderer-independent
VDP frame-boundary probe, completed-raster retention with native frame provenance, transactional disk-state relocation, integer CPU-time observations, and fenced Z80 opcode recording.

For a managed runtime that survives Control replacement through a broker,
start `emucap-broker` first. Set `EMUCAP_BROKER=1`, `EMUCAP_BROKER_MANAGED=1`,
the same stable `EMUCAP_SESSION_ID` and the same two distinct ports
(`EMUCAP_PORT`, `EMUCAP_BROKER_SESSION_PORT`) on both programs. Leave
`EMUCAP_NAME` unset. Use a dedicated broker and the same private runtime
directory. Confirm the exact launch ID on every reconnect. After an
interrupted operation, inspect recovery status before doing more work.
An ordinary shared broker cannot launch or stop a local runtime.

Build the pinned source and the bridge

```sh
./adapters/openmsx/build.sh
cargo build --locked --release --bin emucap-openmsx-bridge --bin emucap-mcp --bin emucap-broker
```

The [22.0 release](https://github.com/openMSX/openMSX/releases/tag/RELEASE_22_0) includes the SDL2 compatibility fix.
The script verifies the release archive, applies the emucap patches, builds inside the ignored
`work/` tree, verifies the
generated executable with `-testconfig`, and writes the binary hash, every patch hash and host API 8 next to
the binary. Linux builds install runtime resources inside the selected work directory.
macOS builds include them in the app bundle and use existing Homebrew development libraries. No generated source,
firmware, ROM, or binary is committed.

The Z80 bridge samples the active CPU’s native EmuTime as unsigned integer ticks at
3,436,363,200 ticks per emulated second. A frozen `get_state` samples registers, time
and frame sequence in one Tcl command. Exec breakpoint events capture their registers and
clock in the pre-instruction callback. Read/write watchpoints label the memory callback.
Compare clock values within the same launch and clock epoch. Reset and committed state
replacement change the epoch. Clock deltas include modeled machine wait time and scale
with the actual CPU speed. API 6 disk-state containers remain readable.

On Z80-only machines, `msx_z80_instruction` records the first byte the CPU actually fetched, its PC, the pre-fetch EmuTime tick and registers, including the alternate register pairs and interrupt flip-flops. The refresh register is sampled before its M1 increment. An entire prefix chain shares one dispatch. Block-repeat instructions that re-fetch their opcode receive a new ordinal for each iteration. HALT enters once, while subsequent idle time and interrupt entry advance the CPU clock independently.

Select `msx_z80_instruction_fence` alongside the instruction class for a window with origin `next_frame_boundary`. The native VDP frame callback samples the CPU's next dispatch ordinal before it signals the frame probe. Each frame accepts up to 65,536 records. A budget overflow rejects the frame. The native transport exposes sealed data in chunks of up to 1,024 fixed-width records. [Native budget, fence and chunk checks](test-z80-dispatch.tcl)

With patch 0014, `origin="reset_release"` requests a warm hardware reset on the frozen machine. Select `frame_boundary`, one available Z80 instruction class, `msx_z80_reset_fence` and `frame_completed`. The VDP restarts its frame number at zero and the native CPU opens a new epoch after resetting its registers. The pre-fetch ordinal is zero. Absolute EmuTime continues from the reset operation. The reset origin therefore describes the first BIOS instruction of a powered machine and retains the machine's existing RAM and mounted media. A state restore opens a new epoch without supplying this reset boundary.

The next window uses `next_frame_boundary` with `msx_z80_instruction_fence` and the same instruction class. The campaign reader checks the first PC, stack, accumulator/flags and interrupt state, and joins successive VDP windows by tick and ordinal. From a restored pre-reset save, `reset_recording.py` compares split and uninterrupted recordings on four machine profiles. With `--handoff-frames` it retains the entire BIOS run through the first cartridge instruction, checks that byte against the supplied image and verifies the campaign. [Warm reset and cartridge handoff](../../_tests/live/openmsx/reset_recording.py)

With native patch 0012, select `msx_z80_slot_instruction` and the same fence to record the primary and secondary slot at each first M1 fetch. The executing Z80 samples the selector for page `PC >> 14` before the read and retains the byte returned by the read. An unexpanded primary slot has `expanded=false` and secondary index zero. Slot numbers identify the selected bus page. Mapping that page into a ROM file or a memory-mapper segment needs additional device state. The existing instruction class remains available for older hosts and archives.

With patch 0013, a supported raw cartridge in slot A also advertises `msx_z80_cartridge_instruction`. Select it with the same fence. At admission the bridge hashes the selected native ROM buffer up to the original file length and compares its size and SHA-256 with the staged source. Each frame binds the same native cartridge instance. Plain, generic 8/16 KiB, ASCII8, ASCII16, Konami and Konami SCC mapper families are eligible. The bridge excludes mutable flash/SRAM configurations, patched or windowed ROMs and disk media from this view.

Each dispatch carries the mapper family, slot tuple, and the source of its first M1 byte. A pointer into the raw cartridge supplies the zero-based `rom_offset` (kind 1). Other cached backing including RAM/BIOS (kind 0), the selected ROM's appended padding (kind 2), and a device read without a cache pointer (kind 3) carry offset zero. The native read path samples the address it actually dereferenced, including a cache refill. The Z80 dispatch count covers the first byte of each outer instruction. Further prefix bytes and operands have no per-byte source observation in this contract.

Run `emucap lookup-msx-cart-fetch BUNDLE --manifest-sha256 DIGEST --rom RAW --address PC` to verify the media and all reported cartridge bytes, then group matching PC hits by physical slot, source bank and file offset. The reader checks the byte and within-bank displacement against the supplied file. The producer supplies the bank identity when two banks contain equal bytes. [Bank-switch and native restore test](../../_tests/live/openmsx/cartridge_fetch.py)

A device access can reach the VDP callback inside an instruction. The callback retains the frame, next dispatch ordinal and tick. At a later stop in that frame the reader can resume at that fence if the ordinal is unchanged, the original fetch has returned, and the CPU clock has reached or passed the saved tick. A new M1 invalidates that opening. The generated cartridge calls the same PC in cartridge and RAM and checks both slot identities, two adjacent native windows, a continuous restored run and the original register-only view. [Slot-switch recording test](../../_tests/live/openmsx/slot_recording.py)

A successful `save_state` returns `serialization_observation` with the byte count, SHA-256 and the frozen coordinates observed before and after serialization. The bridge compares the Z80 registers, active CPU EmuTime and epoch, monitor frame and native VDP frame before publishing the file. The cartridge witness saves at an execution breakpoint and checks the same registers and clock after restoring into a fresh epoch on each of the four machines. Disk saves cover both the serialized machine and the exported disk in one hashed archive. Pass the returned SHA-256 to `load_state(path, expected_sha256)` to restore a private copy of the verified file. The same check applies to a disk archive and returns the byte count and digest of the entire archive. [Execution breakpoint and restore](../../_tests/live/openmsx/main_bios_slots.py) · [Disk archive check](../../_tests/live/openmsx/z80_recording_media.py)

The main BIOS instruction view uses the same native first-M1 source pointer as the cartridge view. At admission it hashes the active 32 KiB main BIOS device against the image pinned for the machine. It retains the device instance through each frame. Select `msx_z80_main_bios_instruction` with the VDP or advertised warm-reset fence. Run `emucap lookup-msx-main-bios-fetch BUNDLE --manifest-sha256 DIGEST --bios ORIGINAL --address PC` to check every main BIOS opcode against that file and count fetches at the requested PC. In these four machine definitions the main BIOS occupies primary slot 0, subslot 0, at `$0000..$7FFF`; its file offset equals the PC while that slot supplies M1. Switching page 1 to cartridge changes the source even at the same PC with the same opcode. Sub-ROM, disk ROM and RAM do not receive a main BIOS file coordinate. [Reset and file validation](../../_tests/live/openmsx/reset_recording.py) · [Identical RET from two slots](../../_tests/live/openmsx/main_bios_slots.py)

The managed bridge uses the native VDP frame number for event coordinates, recording progress and terminal reports. The debugger's public step counter begins at monitor attachment. Campaign receipts bind the binary, patch set, media content and firmware manifest. On C-BIOS the bridge reads the four active ROM buffers. On the Philips and Panasonic profiles it uses the verified firmware inventory for the selected machine. Cartridge admission checks the live ROM digest and staged bytes. Disk admission exports the current drive sectors and compares them with the declared content before execution. A changed or ejected disk requires a new matching launch for this recording origin. [Four-machine campaign](../../_tests/live/openmsx/z80_recording.py) · [Drive media admission](../../_tests/live/openmsx/z80_recording_media.py)

Pacing waits share the event queue's mutex and predicate. A queued command returns from the
wait immediately; a command arriving during the wait wakes it. The wait reports a completed
delay only if its deadline expires with an empty queue. Dispatch remains on the native main
thread, and an early wake preserves the remaining guest-time lead for the next pacing sync.
Run `bash _tests/adapters/openmsx/event-wait-test.sh adapters/openmsx/work/openmsx-22.0`
to exercise the actual native event queue and wait with isolated dispatcher dependencies.

Launch through the MCP tool:

```text
launch(content_path="/absolute/path/game.rom", system="msx", display=false)
```

`sound:true` enables host audio independently of `display`; the default is muted. The bridge
checks native `mute` readback before launch readiness, and `status.diagnostics.audio_muted`
reports the current setting. Pacing changes host timing while preserving this audio choice.

`.mx1` and `.mx2` are inferred as MSX cartridges. Generic `.rom` files require an explicit MSX
system because that extension is shared by unrelated platforms. `msx` uses a `C-BIOS_MSX2+`
cartridge. `msx1`, `msx2`, and `msx2p` select pinned real-machine profiles and resolve
user-provided firmware by accepted SHA-1, never by filename alone. Set
`EMUCAP_OPENMSX_FIRMWARE` to an absolute firmware inventory root. The repository does not
distribute those system ROMs.

The official launcher validates `emucap-openmsx-build.json`, starts the bridge, captures both
process identities, and waits for authenticated adapter readiness before publishing the runtime
generation. openMSX receives an emucap-owned launch-generation `HOME`, so it does not read or change the
operator's normal openMSX profile.

The canonical pinned build and representative cartridge have passed:

- an emucap-owned `HOME` isolates user settings and state files;
- authenticated MCP launch with matching live and capsule `launch_id`;
- machine identity, exact bounded frame step, Z80 instruction step, and runtime-enumerated CPU
  memory, main RAM, and VRAM sizes;
- keyboard-matrix hold, bounded pulse, and `set_input([])` release, observed at the matrix byte;
- independent active-low joystick holds on ports 1 and 2, bounded-pulse restoration, explicit
  native release, and persistent-owner reapplication after savestate machine replacement;
- exact Z80 exec and logical-memory read/write breakpoints, bounded atomic register/memory
  snapshots, one-shot event delivery, and disassembly;
- public and native guest breakpoint identity preservation across savestate machine replacement,
  followed by a second live hit from the transferred breakpoint;
- exact headless frame progress from the VDP VSYNC probe even when `renderer=none`; the private
  frame-monitor breakpoint is rebound only after a restored machine reports an empty inventory;
- breakpoint interruption of a pending frame operation without losing the event or transient-input
  cleanup;
- out-of-range and cross-boundary memory requests fail loudly;
- frozen save/load restores a mutated RAM byte;
- public atomic `probe` composes frozen load, exact VDP frame step, and bounded memory read under
  one Control link lock;
- visible `SDLGL-PP` mode produces a 320x240 PNG from the latest completed native VDP field,
  with separate capture-time PC/frame/cycle and raster-boundary identities.

The Homebrew bottle returned `Failed to take screenshot: TODO`, but the canonical source build did
not. This is why the launcher validates the pinned sidecar instead of accepting an arbitrary host
install. The `none` renderer still rejects screenshots, so a headless session omits that method.

The same release bridge passed the maintained cartridge smoke on C-BIOS MSX2+, Philips VG-8020
MSX1, Philips NMS-8250 MSX2, and Panasonic FS-A1WSX MSX2+. Disk and cassette content are accepted
only on their explicit profile media matrix and are mounted from generation-owned copies. MSX2 disk
checks now include Madoushi Lulba's natural boot/menu/cursor and Madou Monogatari 2's text-consumer
breakpoint with two memory snapshots. Other disk profiles and cassette runtime remain unproven.

The current adapter exposes Z80 state and instruction step, exact frame step, bounded
`memory`/`ram`/`vram` reads and writes while frozen, save/load, reset, pause/resume, standard
MSX keyboard-matrix input, two independent joystick ports, pausing exec/read/write breakpoints,
hit-time evidence, event polling, and Z80 disassembly. Read-watch events intentionally omit an
access value because openMSX does not provide an authoritative one at that callback. It does not
expose headless screenshots or R800/turboR state. The bounded MSX2 disk witnesses do not qualify
other titles, whole-game behavior or cassette boot paths.

The contract exception registry covers the four supported system IDs individually; button
metadata reports the selected system. `msxtr` remains rejected because the bridge has no proven
Z80/R800 selection contract. A breakpoint can capture up to 16 ordered memory ranges. The Tcl
producer quotes its snapshot delimiter; the Rust parser verifies count, region, address, length
and bytes before publishing a hit. Debugger integrity failures still terminate that generation,
but managed launches retain the original reason in their failure artifact before shutdown. This
is an adapter failure, not evidence of a guest crash.

The producer/parser integration test requires Tcl 8.6+ (`TCLSH` can select the executable):

```sh
cargo test --locked --lib openmsx_bridge::tests::debugger_tcl -- --ignored
```

It executes the installed Tcl script with synthetic emulator primitives, then drains through the
real Rust parser for 0, 1, 2 and 16 ranges. Real-machine breakpoint and display checks remain separate.

Run the maintained runtime smoke:

```sh
cargo run --locked --release --example openmsx_adapter_smoke -- "<path-to-msx-cartridge>"
cargo run --locked --release --example openmsx_adapter_smoke -- "<path-to-msx-cartridge>" --display
EMUCAP_OPENMSX_FIRMWARE=/absolute/firmware/root \
  cargo run --locked --release --example openmsx_adapter_smoke -- "<path-to-msx-cartridge>" --system=msx2
```

The smoke owns and terminates only the exact bridge and emulator processes it launched. The older
`openmsx_control_smoke` remains a lower-level XML-control diagnostic.


## Completed-raster capture

Visible managed sessions render every VDP field even with throttling disabled. Window repaint
keeps the upstream wall-clock scheduling. A screenshot reads the retained completed raw raster;
it does not render current VRAM retroactively or advance the guest. `freshness` is
`latest_completed_frame`, with `capture_boundary` (Z80 PC and native VDP frame/cycle) and
`raster_boundary` (epoch, machine, launch, native frame, completion boundary and PNG digest).
The top-level `frame` uses the separately named bridge frame-boundary sequence domain.

The native producer publishes a frame identity only after frame-end rendering and the buffer
rotation into the screenshot source. Reset, restore and renderer reinitialization invalidate it.
A missing or stale completed raster returns `bad_state`; callers choose whether to advance.
Capture never inserts a hidden step. Managed capture disables deinterlace and deflicker so each
image represents one completed field; a changed capture policy is rejected. Headless capture
remains unsupported. Host API 8 and the pinned patch digests are required; rebuild the native host,
Control and bridge together.

The opt-in native witness uses a generated black/white border-toggle cartridge and checks pixels
against the independently stored VDP colour write, including long/short steps, exec halts,
frozen repetition and restore. It requires Pillow and writes evidence under the chosen directory:

```sh
python3 _tests/live/openmsx/raster_capture.py --output /absolute/private/evidence-directory
```

PNG bytes may differ because upstream embeds wall-clock creation metadata; repeated captures
must preserve raster identity, decoded pixels and guest state. A bounded MSX2 Madou Monogatari 2
consumer route is also qualified locally; other scene types and real non-macOS hosts are not
covered by that witness.

## Disk snapshot portability

Disk launches expose `diska` in `status.media_devices`. At a frozen boundary use
`change_media(device="diska", path=<absolute image>, expected_sha1=<optional SHA-1>)`
or `change_media(device="diska", eject=true)`. Each insertion copies the requested
bytes into the current generation; the source image is never mounted writable.
The operation returns frozen without advancing guest time. `status.mounted_media`
reports the current mount separately from the immutable launch source identity.

The response's `previous.path`, `previous.sha1` and `previous.size` describe a sector
export including guest writes. Reinsert that path to continue using the written data
disk. Inserting the original source path again starts from its original bytes. Copy
the exported file outside the generation before stopping if it must be retained.
`load_state` similarly returns `previous_media` for the outgoing disk. These exports
remain separate from later writable mounts and snapshot scratch files.

Only drive A is supported for managed disk changes. An empty drive can execute and
load an existing snapshot; `save_state` requires an inserted disk and rejects an empty
drive before native serialization. Cartridge and cassette launches do not advertise
this disk-change capability. Failed preconditions leave the mount untouched; native
command failures require unchanged mount/frozen readback, otherwise the generation
fails terminally rather than claiming recovery.

For disk launches, `save_state` atomically publishes a self-contained ZIP at the requested
path: native machine state, full drive-A sector image, and a manifest binding both hashes
to source media, machine, firmware and host ABI. `load_state` validates it, creates a fresh
working disk inside the current generation, and substitutes that disk during native device
deserialization. Saved controller state and disk-change flags are retained. A native disk
checksum mismatch is an error. Old generation paths and their continued existence are irrelevant.

The original frozen machine stays alive until the candidate passes runtime identity, debugger,
input and frame-monitor checks. Rejected candidates return an error with the original session
usable; an unverified rollback is a terminal integrity failure. Native watchpoints and probes
are copied into the candidate with their IDs. A successful restore starts a new capture epoch.

Legacy raw disk states can restore only when the unchanged admitted source bytes match the
saved native disk checksum. The adapter supplies a private verified copy; historical media
paths are never opened. Missing guest-written disk bytes cannot be reconstructed and cause
a recoverable rejection. New saves always embed snapshot-time disk bytes. Cartridge and
cassette formats retain their existing compatibility. Disk snapshots support a single unpatched
DSK in drive A, with native state and sector image each bounded to 64 MiB.

## Batched memory and execution speed

`read_memory_batch` reads ordered `ranges` at one globally frozen boundary. Each range has
`memory_type`, `address`, and `length`, using the same address domains as `read_memory`.
Limits and admitted windows come from `status.memory_batch_capability`: 1–64 ranges,
1–16 KiB per range, 64 KiB total, inside `memory`, `ram` or `vram`. Every range is validated
before one native command reads them all. Success contains `reads` indexed by request position,
exact hex bytes, `consistency: "frozen_boundary"`, and `boundary` with the runtime generation,
native `stop_epoch`/`memory_mapping_epoch` and the VDP frame clock. The epochs change after any
execution, load, reset, media change or debugger write, even at an unchanged frame. Invalid or
incomplete batches produce errors without partial data. Pause explicitly before reading.

Agents can adjust host pacing for automated collection or human interaction through `debug`.
Call `debug(operation="describe")`, then use its current capability revision:

- `operation="execution_speed", arguments={"mode":"limited","percent":50}`: half speed.
- `arguments={"mode":"limited","percent":100}`: normal speed; 200 is double, 400 quadruple.
- `arguments={"mode":"unlimited"}`: remove pacing, the existing launch default.
- `arguments={}`: query the effective policy. `status.execution_speed` reports the same object.

Limited mode admits 0.01–10000 percent in 0.01 steps (`status.execution_speed_capability`);
other values are rejected, never rounded. It sets a host pacing target, not a guaranteed
throughput. Policies report `mode`, `percent` (null unless `limited`), `policy_revision`, and
the raw native settings under `diagnostics`. Changes work while running or frozen without
pause/resume and keep a frozen stop identical. They do not change guest clocks, rendering, input
duration or breakpoint semantics. Native fast-forward and loading acceleration are disabled by
an explicit change; when a person enables them, or sets a speed off the 0.01 grid, the policy is
`custom`. A change is one native transaction: a rejected or clamped setting is restored and
reported as `failed_restored`; a newer external change is kept and reported as a conflict;
unverifiable restoration terminates the control capability with failure evidence. Reset and
state loads keep the current policy.

Control requests remain ordered: a speed change during another Control request returns `busy`
instead of waiting. A frame step that reaches its 10-second host budget at a slow speed stops at
the reached frame and returns `status: "interrupted", reason: "host_deadline"` with the actual
count, so split long advances at low percentages. Host patch 0005 lets a control command wake the
real-time pacing sleep, so commands stay responsive at any percentage without shortening pacing.

Rebuild Control and the openMSX bridge and reconnect to discover these operations. The native
host API remains unchanged. Other adapters advertise these capabilities only when implemented.

### Restored Z80 dispatch boundary

Patch 0015 adds two native operations under `machine_info emucap_z80_trace` for Z80-only machines. `saved_position` reports the restored VDP frame, next dispatch ordinal zero, restored CPU EmuTime and new execution epoch. `start_saved <frame> <bound>` consumes this position and captures through the next VDP fence. `finish` requires at least one actual outer M1 dispatch. Its first instruction must match the restored PC and tick. Ordinary `part` and `part_slots` expose the fetched opcode and pre-dispatch registers. A pending interrupt, HALT or debugger edit that changes that initial dispatch can make the interval unverifiable.

For a single raw cartridge, `restore_machine <save> -emucap-cart <active-staged-path>` loads a candidate machine. It checks the saved mapper and resolved SHA-1 against the running launch, resolves the cartridge against the new path, and checks the instantiated backing's filename and bytes before returning the candidate. Patched/windowed ROM configurations and additional extensions are outside this operation. The caller separately verifies the declared save and media SHA-256. The generated test in `_tests/live/openmsx/saved-first-m1.py` uses independent processes, deletes the original cartridge file, and checks a different mapper, different bytes and a diverted first M1.

The managed `record_window` operation advertises `external_save_alignment` for a single raw cartridge on the four supported Z80 machines. Set `save_start.alignment_frames` to zero and supply the saved file path, byte length, SHA-256 and [Z80 alignment fields](../../src/bundle/msx_save_boundary.rs). Select `frame_boundary`, `msx_z80_instruction_fence`, `msx_z80_instruction` and `frame_completed`. The bridge checks the serialized registers, VDP frame, EmuTime, cartridge and firmware identities, then reads back the restored firmware buffers and checks the pending opcode before committing the machine switch. The receipt binds ordinal zero to the first actual M1 at the declared PC and tick. Subsequent windows use `next_frame_boundary`.

The [managed replay test](../../_tests/live/openmsx/external_save.py) compares one two-frame capture against two adjacent one-frame captures on independent launches. Supply `--content <raw-cart> --pc <executed-address>` for an operator-supplied cartridge. Disk-backed external recording remains open.


The native [PSG read comparison](../../_tests/live/openmsx/saved-psg-reads.py) starts at a saved Z80 `IN A,($A2)` with PSG register 14 selected. It changes the held joystick value at a known CPU boundary, reads the second joystick via register 15 bit 6, then reads tone register 0 through the same I/O port. On C-BIOS MSX2+, VG-8020 and NMS 8250 the program stored `be ad 9b 53`. On FS-A1WSX it stored `fe ed db 53`. Each machine reproduced its original values and five PC/EmuTime/A samples after restoring the relocated cartridge in a fresh process. These samples use the native joystick override. Patch 0016 captures guest reads of PSG input register 14 through CPU port $A2. The address comes from the executing input operation, including the decremented B used by block input. Each sample carries the owning dispatch ordinal, EmuTime, selected connector, physical pins, applied six-bit active-low word, preserved machine signals and the byte returned to the CPU. Debugger reads and tone-register reads leave the replay cursor in place.

The [managed PSG campaign](../../_tests/live/openmsx/psg_campaign.py) exercises immediate, register and block input. It checks the returned bytes in guest RAM, compares independently launched split and continuous recordings and verifies the input stream offline. For raw-cartridge Z80 sessions, request the four Z80/frame classes plus `msx_psg_read` and `msx_psg_read_fence` at the advertised VDP or external-save origin. Omit the plan to observe physical input or submit `msx_psg_poll_replay_v1` with one ordered selector and six-bit word per read.

### Typed Z80 cartridge instructions

With the 0017 host, request one or more fields from `next_frame_boundary` with the four event classes `frame_boundary`, `msx_z80_program_instruction`, `msx_z80_instruction_fence`, and `frame_completed`. Select an absolute dispatch ordinal from the result.

```sh
emucap verify-msx-cartridge-decode "$bundle" --manifest-sha256 "$digest" --rom "$cartridge" --ordinal "$ordinal"
```

The first M1 supplies the dispatch PC, pre-fetch clock and slot selectors. Subsequent prefix, displacement and immediate reads carry the addresses, values and backing pointers used by the CPU's byte and word paths. The reader checks the supplied raw cartridge digest, each file offset's position in its mapper bank, and the byte at each offset. It requires contiguous 16-bit guest instruction addresses and an exact decode/encode round trip in the pinned documented Z80 profile. The returned control-flow projection uses the dispatch PC. `observed_next_pc` gives the following recorded dispatch when present. The producer timestamps the dispatch and assigns its serviced program reads to that dispatch. Individual suffix-read timestamps are unavailable.

Cartridge file coordinates apply to reads served from the selected cartridge's raw backing. RAM, ROM padding, and uncached device reads have distinct source tags. An incomplete encoding at a field boundary, an undocumented encoding outside the typed profile, or a selected instruction with mixed backing cannot yield a typed cartridge receipt. For older `msx_z80_cartridge_instruction` archives, the same command can verify a complete single-byte instruction. Its operand bytes are unavailable. VDP fences bind native dispatch counts; file, bank and value checks detect contradictory changes. Identical byte values in distinct banks require retaining the original producer's pointer provenance to distinguish them.
