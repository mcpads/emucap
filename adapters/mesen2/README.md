# emucap — Mesen2 adapter

The [native patch series](patches/0000-baseline.patch) starts at `patches/0000-baseline.patch`.
It contains the former patches 0001 through 0082. Numbered references below
identify when a capability first appeared in that series. For a current host,
build the complete series pinned by `upstream.lock`.

## Native callbacks and saves

Rebuild the host with the full patch series. Physical Lua memory callbacks
receive `(offset, value, bus_address)`. For fetch callbacks the width precedes
the bus address. The first argument uses the same memory view as the range
passed to `emu.addMemoryCallback`. The last argument identifies the actual
CPU address when multiple addresses map to one byte. Bus callbacks keep
their existing arguments. The bridge already reported physical offsets and
continues to use the original bus address for the execution PC.

New SNES saves preserve whether the SPC700 was running, stopped or asleep.
Older binary saves lack this field and load with the SPC700 running. An
older save made during STOP or SLEEP cannot recover that halt reliably.
GBA KEYCNT reads now return the low byte at `0x04000132` and the high byte
at `0x04000133`, including through the non-polling debugger path.

Run `python3 _tests/live/mesen2/stable-fixes.py` with the built host,
`wla-65816` and `wlalink`. The test generates its own cartridges and GBA
boot stub.

## Controller poll history and replay

When `status.input_poll_capability` advertises port 0, `debug.read_input_polls` returns committed native samples after an exclusive sequence cursor. NES and SNES sample the serial controller latch. GB/GBC sample guest P1 reads, GBA samples individual KEYINPUT bytes, and GG/SMS sample the controller I/O port. Check the advertised encoding and selector before interpreting the word. A latch can feed several serial bit reads.

At a safe main-CPU halt, hosts advertising `cursor_observation=safe_main_cpu_halt` return the halted PC, instruction ordinal, CPU and master clocks, generation and epoch alongside `last_sequence`. This coordinate belongs to the current head of the native history, including when a limited page ends at an earlier `next_sequence`. To locate a sample within one instruction, read the head before and after a single step, require consecutive CPU ordinals in the same generation and epoch, then check the sample sequence and master clock against those bounds.

Patch 0041 advertises `input_poll_capability.native_poll_context`. Each row carries the pre-replay `native_word`, the native hook's `replay_mask`, and the applied `controller_word`. Replay requires a matching selector and `((requested_word ^ native_word) & ~replay_mask) == 0`. While the debugger is attached, the row also carries `debugger_generation` and `main_cpu_boundary_count` sampled at the native poll. Multiple reads may share one CPU count. The GBA reads both KEYINPUT bytes during one LDRH. Compare CPU counts only within the same launch, clock epoch and debugger generation. The count places the poll relative to main-CPU execution, including polls initiated by peripherals. [Native words, protected bits and guest RAM test](../../_tests/live/mesen2/poll-context.py)

For an offline receipt, select `mesen_controller_poll_context` alongside the CPU and controller event classes on an advertising host. The recorder writes the native word, writable mask, debugger generation and CPU count immediately before each paired input event. The verifier checks the pair and protected bits. A window with zero polls retains the selected coverage and reports a null observed generation. On SNES this covers reset release, aligned external saves and continuation windows. GB/GBC, GBA and GG/SMS support the frame-boundary selection. NES carries the fields on its own direct-port event. [Native archive tests](../../_tests/live/mesen2/)

To replay from a frozen boundary, pass the current `generation`, `clock_epoch`, `after_sequence=last_sequence`, and an ordered array of `{selector, controller_word}` to `debug.queue_input_poll_replay`. Up to 1,024 entries can be queued. An empty array cancels the queue. A selector or non-controller-bit mismatch preserves native input for that sample, clears the remaining replay and sets `failed_sequence`. Check each row's `replayed` flag and `replay_remaining`. A positive `dropped_before_cursor` means the requested history exceeded the retained ring. Poll history and replay are separate from the frame movie in a recording bundle. [Managed port 0 execution test](../../_tests/live/mesen2/controller-polls.py)

### NES physical port zero

On Mesen build 0042, `input_poll_capability.replay_topology=nes_physical_port_zero_v1`
identifies a direct NES or Famicom pad in physical port zero on an iNES or UNIF
cartridge. The second port can be empty or hold a separate standard NES/Famicom
pad, including Famicom P2. The expansion port must be empty. The captured byte
is the first pad's serial shift-register load. Input from the second pad,
including the Famicom P2 microphone, is outside that byte.

`read_input_polls` reports the installed device types and
`nes_topology_generation`. Pass that value as `topology_generation` when
queuing or canceling NES replay. Rebuilding the native devices clears retained
history and cancels existing replay, including transitions between two supported
configurations at the same CPU epoch and latch sequence. FourScore and expansion
adapters disable this capture. Their child pads have their own logical indices.

For a parked `next_frame_boundary` interval select `frame_boundary`,
`frame_completed`, `nes_rp2a03_dispatch`, `mesen_instruction_counter_fence`,
`nes_controller_latch_with_cpu` and `nes_controller_latch_fence`. Each latch
binds its original native byte, replay mask, applied byte, debugger generation,
topology generation and native main-CPU boundary count. The NES console's
master-clock API and RP2A03 debugger cycle count read the same CPU counter.
The receipt records the port types from both fences and checks equality across
the interval and campaign seams. Port type codes are 0 for empty, 1 for NES,
2 for Famicom and 3 for Famicom P2. [Live device reconfiguration test](../../_tests/live/mesen2/nes-poll-topology.py)

### SNES port 0 poll recording

When the live recording capability advertises `poll_replay=snes_port0_poll_replay_v1`, a
joint main-CPU and latch recording can begin at `reset_release`. Include
`poll_replay={"format":"snes_port0_poll_replay_v1","entries":[{"selector":16406,"controller_word":1},{"selector":16406,"controller_word":0}]}`
in the request. Select the two frame events, `snes_cpu_dispatch`,
`snes_instruction_counter_fence`, `snes_controller_poll_with_cpu`, and
`snes_controller_poll_fence`. The adapter queues these words inside the native
reset callback before the first guest dispatch. Up to 1,024 latch words may be
declared, including an empty list for a window with zero latches. Each observed
latch must consume exactly one declaration. The manifest retains the complete
plan, and the receipt checks it against both native fences and every supplied
and applied word. A parked `next_frame_boundary` continuation uses the ordinary
`queue_input_poll_replay` operation. [Reset and continuation test](../../_tests/live/mesen2/snes-reset-poll-replay.py)


The qualified SNES configuration has one standard joypad on physical port 0 and an empty second port. Native patch 0040 identifies the installed devices and tracks each configuration rebuild. A second pad, a multitap on either port, or a missing native topology observation disables the SNES poll capability. A topology change during recording invalidates the window.

When `poll_replay_origins` includes `external_save_alignment`, supply the same
six joint classes and the versioned plan together with `save_start`. The loader
checks the declared SHA-256 and byte length, applies neutral input for one
native PPU frame, and compares the first subsequent pre-execution callback
with the declared PC, registers, CPU cycle and master clock. The native CPU
counter must advance by exactly one from the alignment halt. The recorder
arms the replay at this instruction and includes it as the first CPU row.
The archive includes the loaded state bytes. [External save, input and continuation test](../../_tests/live/mesen2/snes-save-poll-replay.py)

From a parked native frame callback, select `frame_boundary`, `snes_controller_poll`,
`snes_controller_poll_fence` and `frame_completed` with `origin=next_frame_boundary`.
A frame recording ending with `snes_instruction_counter_fence` can establish the
initial park. Each poll window ends at the next requested native frame park.

For replay, queue the complete ordered list of `{selector, controller_word}` at
the opening boundary. SNES uses selector `0x4016` and the 12-bit serial joypad
word. The recorder checks every supplied word against the native committed
result. Without a queue it records the native input at each latch. Each row
includes the absolute native sequence, clock epoch, master clock and native
frame. Run the independent receipt reader with the expected replay file when
checking a prescribed input sequence.

```sh
emucap verify-snes-controller-polls "$BUNDLE" --manifest-sha256 "$HASH" --expected-replay "$PLAN"
```

The native history retains 1,024 latches. Each frame is drained before its
completion event. A missing row, selector mismatch, leftover input, exhausted
queue or changed epoch invalidates the interval. Poll windows currently use
their own event stream. [Two-latch replay and overflow witness](../../_tests/live/mesen2/snes-poll-recording.py)

To correlate a standard port-zero controller with the SNES main CPU, select
`frame_boundary`, `snes_instruction_counter_fence`, `snes_cpu_dispatch`,
`snes_controller_poll_with_cpu`, `snes_controller_poll_fence` and
`frame_completed` over the same `next_frame_boundary` interval. The
producer drains latches before the next CPU dispatch and at each frame end.
Each latch carries its native master clock and the absolute ordinal of the
next dispatch. Latches after the final dispatch carry the closing CPU
ordinal. This also covers latches while the CPU is waiting. The preceding
instruction is a position in the execution stream. A hardware auto-read
may occur without a software strobe at that PC.

`verify-snes-controller-polls` checks both pairs of native fences and the
order of the combined stream. Its receipt includes the instruction trace,
absolute CPU ordinal range and latch-stream digest. Pass `--expected-replay`
to compare the committed controller words with a supplied plan.

For multi-window joint recordings, `verify-instruction-campaign` also checks
that each closing latch count equals the next opening count. The receipt
retains the absolute latch range, replay count and a digest over each latch's
frame, native frame, clock, CPU position, applied word and replay status.
`compare-instruction-campaigns` compares that stream across independent
launches even when their window sizes differ. Every window in a joint campaign
must cover both the CPU and controller. [Campaign test](../../_tests/live/mesen2/snes-poll-campaign.py)

### Game Boy and Game Boy Color P1 recording

From a parked native frame boundary, request `next_frame_boundary` with
`frame_boundary`, `gb_sm83_dispatch`, `mesen_instruction_counter_fence`,
`gb_p1_read_with_cpu`, `gb_p1_read_fence`, and `frame_completed`. Each
guest read of P1 at `$FF00` records its selector, active-low bus value, native
master clock, and the absolute SM83 ordinal immediately following the read.
A read after the final dispatch carries the closing ordinal. In these Mesen
GB/GBC cores the CPU cycle and master-clock APIs return the same native counter.
The two clock labels are retained and their numeric equality is checked at both
fences. The P1 contract covers the standalone Game Boy console.

Queue up to 1,024 ordered P1 words at the opening boundary, or leave the
queue empty to record guest reads of native input. Run
`emucap verify-controller-polls` with the bundle and its manifest hash.
Add `--expected-replay` to check each supplied word. The generated DMG and
CGB guests read both selector groups each frame and store the returned bytes
in WRAM. The witness checks those bytes against the instruction following each
read and checks continuity across three windows. [Managed GB/GBC P1 witness](../../_tests/live/mesen2/gb-p1-recording.py)

### GBA, Game Gear and Master System input recording

Select `frame_boundary`, `frame_completed`, `mesen_instruction_counter_fence`,
and the CPU, input and input-fence classes for the loaded cartridge. Start from
a parked `next_frame_boundary`. The reader checks both native count ranges,
the CPU ordinal following each read and the master clock against the native
CPU clock. A read that follows the final dispatch uses the closing ordinal.

| Cartridge | CPU dispatch | Input read / fence | Native selector |
| --- | --- | --- | --- |
| GBA | `gba_arm7tdmi_dispatch` | `gba_keyinput_read_with_cpu` / `gba_keyinput_read_fence` | `0x130` and `0x131` select the low and high bytes of KEYINPUT. |
| Game Gear | `sms_z80_dispatch` | `gg_controller_read_with_cpu` / `gg_controller_read_fence` | Port `00` includes Start in bit 7. Ports `C0` and `DC` expose six controller bits. |
| Master System | `sms_z80_dispatch` | `sms_controller_read_with_cpu` / `sms_controller_read_fence` | When controller I/O is enabled, each port matching `(port & 0xC1) == 0xC0` records the original port number. |

The GBA master clock and debugger cycle counter both read the memory manager
clock. The Game Gear and Master System cores use the Z80 cycle counter for both.
Multiple reads may share an instruction ordinal. A GBA halfword load spanning
KEYINPUT produces two ordered byte reads with one following ARM7 ordinal.
The Sega contracts follow the native console model selected from the loaded
cartridge extension. `verify-controller-polls` accepts a pinned manifest and
an optional `--expected-replay` plan. The input digest includes the selector
and full returned byte. [Managed input archive witness](../../_tests/live/mesen2/gb-p1-recording.py)

The managed campaign witness compares two one-frame archives with a separate
two-frame launch, including CPU registers, native coordinates and replayed
inputs. Run it with `--system` and a fresh `--output` directory. GB, GBC and
GBA also require a bootable cartridge header via `--header`. Use `--repeatable`
for independent GB, GBC, GG or SMS boots. The input comparison starts at
`next_frame_boundary`. On GB and GBC the test also compares the initial
saves, first frame of SM83 dispatches and boot IRQ intervals. The separate
`--shared-entry-save` mode restores the same first-instruction save on both
ordinary launches.
[Split and continuous input campaigns](../../_tests/live/mesen2/portable-input-campaign.py)

## For the agent — you are the user's interface

The user is likely not a developer and will not read this file — you read it and walk them through each
step. Do the terminal/technical work yourself. For any GUI step, tell the user exactly which menu to
click and where it is (e.g. "the menu bar along the very top of the window"), the exact button/checkbox
label in quotes, and confirm they did it before moving on. The steps below assume Windows; only mention
the macOS/Linux difference if that is the user's system.

## 1. Build the compatible MesenCE host

Live control requires the compatible MesenCE 2.2.1 host built by this repository. Unmodified Mesen
does not expose the native halt service events and is rejected with `mesen-patch-required`.

```bash
adapters/mesen2/build.sh
```

The adapter targets [.NET 10 LTS](https://dotnet.microsoft.com/en-us/platform/support/policy/dotnet-core)
on the MesenCE 2.2.1 sources. Install a stable .NET 10 SDK. The POSIX build also
needs a C++ toolchain and SDL2. On macOS the script tries the SDK on `PATH`
first, then Homebrew's `dotnet@10`. On Windows, run `adapters/mesen2/build.ps1`
from PowerShell with Visual Studio 2026 or its Build Tools, the MSVC v143
C++ toolset and a Windows SDK.

The Linux and Windows outputs require the .NET 10 runtime for the target
architecture. The macOS app includes the runtime. Rebuild the host when
moving from the .NET 8 patch set. The launcher checks the patch digest even
when the MesenCE version and host API stay the same. Trimming, Native AOT
and single-file publishing are incompatible with this build.
Keep the publish directory together, including `Mesen.dll` and the build sidecar.
The launcher verifies the assembly and the embedded core before it accepts the running host.
The Linux core links `libSDL2-2.0.so.0` and `libX11.so.6` even in headless mode.
The headless host runs without an X server, Wayland compositor or virtual framebuffer.

To test how a local build distinguishes IPS, UPS and BPS headers from short
files, run the [patch header checks](../../_tests/native/mesen-patch-headers.cs)
against its trusted assembly with the .NET 10 SDK.

```sh
dotnet run --file _tests/native/mesen-patch-headers.cs -- path/to/Mesen.dll
```

The build scripts check the patch digest, fetch the pinned commit and apply patches in filename order
after `git apply --check`, remove old native objects, and build only inside ignored
`adapters/mesen2/work/`. The clean rebuild is required because the upstream POSIX makefile does not
track header dependencies. `EMUCAP_MESEN_SRC` may name a local git checkout, but it is used only as a
read-only clone origin. The output sidecar records the upstream commit, host API, patch-set digest,
and exact produced-binary SHA-256. The component inventory also records the SHA-256 of `Mesen.dll`
and its embedded `Mesen.Dependencies.zip` native core member. At managed launch the adapter waits
for verification of the assembly and extracted native library in its private generation before
sending hello. The receipt identifies that inventory through `runtime_components_sha256`, computed
over compact UTF-8 JSON in the order `managed_assembly_sha256`, `native_core`, `native_core_sha256`.
Legacy sidecars and manual wrappers omit this attestation. Existing receipts remain readable.

## 2. Launch live control

Start the Control MCP and call `bootstrap`, `launch_plan`, then `launch`. The launcher resolves an
explicit compatible `MESEN_BIN` first, otherwise the local build output. A sidecar mismatch fails as
`mesen-patch-required`; after connection, hello must independently advertise
`code_break_idle`, `native_halt_service`, and `native_halt_savestate`.

The per-system entries are `emucap-snes.lua`, `emucap-sms.lua`, `emucap-gb.lua`, `emucap-gba.lua`,
and `emucap-nes.lua`. They share `emucap-core.lua`; the launcher selects the right entry. Required
script I/O/network permissions and the 60-second per-callback timeout are transient CLI overrides and
are not written to the user's normal settings.

### Windowless automation and visible control

Every Mesen entry supports a managed headless host. Rebuild the pinned app and
the Control MCP together. Reconnect the client after replacing the binaries.

| Control MCP request | Host behavior |
| --- | --- |
| `launch(..., display=false)` | Runs without the Avalonia desktop, viewer or physical input devices. This is the explicit setting in `launch_plan.preferred_launcher.args`. |
| `launch(..., display=true)` or omitted `display` | Opens the isolated GUI with native input, including the local freeze hotkey. |

For example, use `launch(content_path="/absolute/path/probe.sfc", system="snes", display=false, start_frozen=true)`.
Check a fresh `status` for `launch_start.headless=true`, `state="frozen"` and the runtime launch ID.
The host reports its native window and input configuration. The launcher rejects missing or
contradictory mode reports before publishing the generation. Use the `set_input` operation on `debug`, `pause`, `step`,
`screenshot` and the recording methods listed by `status`. Finish with
`stop(status.runtime_instance.launch_id)`.

Headless sessions use the same emulator core, video decoding and component checks as the GUI.
The launcher sets `Preferences.EnableRewind=false` in the private headless copy of
`settings.json` to avoid storing automatic rewind history. Visible launches keep the
desktop default. Explicit save states, checkpoint restore and recordings remain available.
The host keeps normal pacing and the managed session lifetime.
It skips display wake and the macOS display sleep assertion. `sound` controls host audio
independently and defaults to false. A power cycle recreates the command-line adapter in the
replacement debugger. The upstream `--testRunner` still has its own timeout and speed settings.

Run the [managed launch check](../../_tests/live/mesen2/managed-headless.py) with
`--output <fresh-private-directory>`. It generates SNES, NES, Game Gear and Master System
cartridges by default. Add `--compare-gui` for paired visible runs, or `--hold-seconds 105`
to check the SNES clock beyond the test runner's default lifetime. For handheld coverage use
`--systems gb gbc gba` with separate `--gb-header`, `--gbc-header` and `--gba-header`
sources. Set `EMUCAP_GBA_BIOS` to the local BIOS for the isolated GBA run.

On a Linux worker with a built host and Control MCP, run this from the repository root.
The test creates a fresh output directory below your private scratch directory.

```sh
umask 077
env -u DISPLAY -u WAYLAND_DISPLAY -u SDL_VIDEODRIVER \
  python3 _tests/live/mesen2/managed-headless.py \
  --output "${out:?Set out to a private directory}/mesen-headless"
```

#### Long SNES recordings and recovery

These opt-in checks generate their own cartridges. Use Python 3.10 or newer with assertions
enabled, WLA-DX (`wla-65816` and `wlalink`), a built Mesen host and the release binaries.
Run from the repository root. Choose a short, private scratch path with a few GiB free.

```sh
umask 077
out=$(mktemp -d /tmp/mesen.XXXXXXXX)
scripts=_tests/live/mesen2
SDL_AUDIODRIVER=dummy python3 "$scripts/snes-audio.py" --output "$out/audio"
python3 "$scripts/headless-recovery.py" --output "$out/recovery" \
  --interrupt-recording --interrupt-step --simulate-host-exit
TMPDIR="$out" python3 "$scripts/snes-joint-campaign.py" \
  --frames 3600 --windows 24 40 --sample-every 120 --output "$out/joint.json"
```

Each script accepts `--bin <directory>` and `--expected-build <short-commit>`. Use fresh output
paths. The audio check cancels during admission and during guest progress. Each time it
checks for leftover files, steps the same host, restores a checkpoint and compares PCM.
The dummy audio driver permits the playback-on check on a worker without an audio device.

The recovery check closes one Control MCP normally and kills a second test controller.
It reconnects with the same `EMUCAP_SESSION_ID`, home and port, checks the frozen CPU,
RAM and screenshot, and exercises resume and pause. With `--interrupt-recording` it also
kills the controller after a recording reports progress. The next controller checks that
the exact staging directory was quarantined and the same guest can step. A relative step
does not guarantee a safe recording origin. The check explicitly resets the test cartridge
in the same launch, records three frames at `reset_release` and verifies a second three-frame
window at `next_frame_boundary`. The abandoned window stays separate.

With `--interrupt-recording warmup`, the test waits for an `armed` record
with completed warmup frames, then interrupts the controller. It checks
that the emulator stopped before the observation window began and runs
the same quarantine and retry checks. Use a fresh output directory.

With `--interrupt-step`, the check stops the test controller after a step has a durable
owner. The replacement must see the unfinished operation and refuse another step without
moving the CPU. The check stops that launch explicitly and advances a fresh generation.
With `--simulate-host-exit` it kills the isolated test emulator, checks the loss of live
execution evidence and replays a saved checkpoint on a new launch. A stale `stop` must
leave the new launch alive.
The audio and recovery directories retain private state and request logs.

The long run compares two independent headless launches. On a desktop, add `--compare-gui`
for a third, visible run using the second window size. The verified headless pair is saved
in `joint.headless.json` before opening the GUI. Use `--max-host-ms 120000` for a 120-second
recording budget on a slower worker. The control connection still needs timely progress
responses. A rejected or incomplete recording stops its run and leaves a separate
diagnostic beside the requested report. Raw campaign bundles are temporary.
Sampling requires macOS `ps` and `lsof` or Linux procfs. It counts open descriptors, resident
memory and logical file sizes at completed window boundaries. The portable home is included
in the run directory total. The sample interval must divide the frame count and be a multiple
of both window sizes.

### Startup and recording

The default launch preserves the ordinary running behavior. Set `start_frozen: true` when the first
follow-up request must address the launch entry without making MCP or agent latency part of guest
time. The compatible host pauses before the ROM can free-run, loads the adapter while that debugger
boundary is held, and the MCP launch succeeds only after live status reports `frozen`. The contract
is a guest-time boundary, not a promise about an equal sampled frame number or equal initial memory.

For SNES evidence that also needs producer-owned initial conditions, select
`execution_profile: "repeatable"`. It implies the frozen entry, uses a fixed emulator entropy and
device-time configuration, and starts from a fresh emucap-owned persistence set. Verify the live
recording capability before asking for `record_window(require_repeatable: true)`; this profile also
requires an explicit dense input movie, including an all-empty movie for no input. The request is
accepted only for an origin named by that capability. Ordinary launches, other Mesen systems, and
recording calls that omit the requirement retain their existing behavior.

## 3. Retrospective-only manual use

`emucap.lua` captures retrospective bundles and does not use the native halt service. It may be loaded
manually in an unmodified Mesen Script Window after enabling I/O/network access there. That mode does
not provide live MCP control.

The ROM path is auto-inferred via `getRomInfo`; if inference is off, fix the `ROM_PATH` fallback at the
top of `emucap.lua`, or override it when finalizing with `emucap finalize --rom`.
`OUTPUT_ROOT` must remain a relative slash-separated path whose components use only ASCII letters,
digits, `_`, `-`, and `.`. Empty, `.`/`..`, absolute, backslash, whitespace, and shell-metacharacter
components are rejected before the compatibility directory helper runs. This keeps retrospective
capture usable in unmodified Mesen without interpreting user-controlled shell syntax.

## Launch internals & macOS caveats

### GUI launch and crash recovery

If a crashed or stuck Mesen is left around, the next Mesen can crash-cascade
(Avalonia RenderTimer -6661). Also, if the macOS "quit unexpectedly" dialog is up
after a crash, new launches are blocked until it is dismissed.

- ⚠ **Do not broadly kill** leftover instances (`pkill -i mesen` / `killall Mesen`
  kill the Mesen of other sessions). Leave cleanup to `launch.sh` — it cleans up
  only the orphan instance on that port, and refuses if a connected instance exists.

Recommended path: call the MCP `launch` tool. It verifies the pinned compatible host, copies its
complete app bundle (macOS) or publish directory into an emucap-owned portable directory, applies
required options without modifying the user's default settings, and keeps native input available in GUI mode.
On macOS, managed GUI launches pass AppKit's process-local `-ApplePersistenceIgnoreState YES`
and identify their adapter entry script. Patch 0037 skips the file-change watcher on that
script so Lua can initialize while mounted volumes are busy. Additional script windows
retain their usual live reload.
Runtime refresh carries the Mesen-owned data directories, including `Saves`, into the staged
replacement before the atomic swap. A repeatable SNES launch uses a separate disposable portable
root; clearing that root cannot delete the ordinary emucap profile or the user's standard Mesen
data.
On Game Gear and Master System, select `execution_profile="repeatable"` for the
`mesen_sms_repeatable` cold cartridge profile. Native patch 0043 verifies the
loaded model, absence of a boot ROM, NTSC settings, compatibility revision and
zero-initialized work, cartridge, video and palette RAM. It sets the initial VDP
scanline to zero. Managed launch verifies the extracted native core and binds
the profile condition digest to receipts. Repeatable recording uses
`next_frame_boundary`. The `portable-input-campaign.py --repeatable` witness
compares independent cold launches with the same input sequence, including the
native Z80 state, frame fences and applied controller reads.

On NES, the same `execution_profile="repeatable"` selects `mesen_nes_repeatable`
for a standard NTSC NROM or UxROM (submapper 0 or 2) cartridge with no battery,
trainer or extended console. Native patch 0064 attests the header, the fixed
power-on settings in [nes-repeatable-profile.json](nes-repeatable-profile.json)
and the RP2A03 state before the first instruction. Repeatable recording accepts
`launch_first_instruction` and `next_frame_boundary` with one standard pad on
port 1. Any other cartridge or setting fails the launch with
`controlled launch host lacks repeatable_recording`; an ordinary launch of the
same image carries no repeatability. NROM also keeps its saved-cartridge
classes, so the two boards report different capability revisions. The
`nes-repeatable-campaign.py` witness compares independent power-on launches.

### Repeatable standalone GB and GBC

For `system="gb"` or `"gbc"`, request `execution_profile="repeatable"`
with either `display=false` or `display=true`. The managed launch stops
before the first boot ROM instruction. Check
`status.recording_capability.repeatability` for `mesen_gb_repeatable` and
the SHA-256 of [gb-repeatable-profile.json](gb-repeatable-profile.json).
Omitting the profile keeps Mesen's usual random initialization, including
when `start_frozen=true`.

Native patch 0081 checks the standalone model, built-in firmware, standard
controller, disabled link and cheats, and the SM83 at PC `$0000`, SP `$FFFF`,
cycle 10. Header bit 7 at `$0143` selects Color. SGB enhancements stay
off. WRAM, VRAM, OAM, HRAM and writable cartridge RAM bits start at zero.
MBC2 reads `$F0` and wave RAM uses Mesen's fixed preset. Both Color palette
arrays start at zero. ROM-only, MBC1 (including MBC1M), MBC2, MBC3 and
MBC5 are eligible. MBC3 starts with a fresh clock driven by emulated
cycles. The launcher refuses the profile for external boot firmware,
GBX footers, saved RTC data and unsupported mappers such as MBC7.
Ordinary launches remain available.

After a power cycle, check the live recording capability again. Loading
nonzero writable cartridge RAM or a saved MBC3 clock removes
repeatability even though the launch ID stays the same.

Use `require_repeatable=true` with `launch_first_instruction` at the untouched
halt or `next_frame_boundary` for subsequent windows. The first SM83 window
can use `frame_boundary`, `gb_sm83_dispatch`,
`mesen_instruction_counter_fence` and `frame_completed`. On slower hosts
allow enough `limits.max_host_ms` for the Color boot ROM. Start P1 capture
at a native frame boundary. Keep the ROM, build and inputs identical for
comparisons. External save alignment has its own recording contract.

Run the [power-on checks](../../_tests/live/mesen2/gb-power-on.py) with a local
bootable GB or GBC header and fresh output directories. The generated
cartridges borrow only the 48-byte boot logo. `--controls` also tests
ordinary launches, refusal of the profile for MBC7 and loading saved
MBC3 clock or MBC5 battery data. The test keeps the first saves and JSON
summaries. After a verified stop it removes that run's disposable Mesen
home unless you pass `--keep-homes`.

```sh
python3 _tests/live/mesen2/gb-power-on.py --header "$HEADER" --controls --output "$OUT/power"
for system in gb gbc; do
  python3 _tests/live/mesen2/portable-input-campaign.py --system "$system" \
    --header "$HEADER" --repeatable --native-context --output "$OUT/$system"
done
```

### Portable settings

Every system gets a minimal portable `settings.json` that asks Mesen to initialize its built-in
Xbox and keyboard mappings in memory; it does not copy or modify the user's custom mappings. GBA
also stages its BIOS into that same portable home.
The legacy `adapters/mesen2/launch.sh <ROM> <EMUCAP_PORT> [EMUCAP_NAME] [SYSTEM]` helper follows the
same portable copy rule and remains a fallback when the MCP tool is unavailable. `launch_plan`
includes the normalized system in this fallback command. Direct use may omit `SYSTEM` for known ROM
extensions; ambiguous media fail instead of silently loading the SNES entry. `EMUCAP_MESEN_LUA`
remains an explicit entry override.

## Retrospective capture (emucap.lua)
- During play, pressing **Ctrl+Shift+C** drops a slice of roughly the last
  `DEPTH × INTERVAL` frames (save-states · screenshots) and the input movie into
  `bundles/<time>-retrospective/`. "EMUCAP CAPTURED" flashes briefly on screen.

## Finalize · analyze
```
emucap finalize bundles/<timestamp>-retrospective
emucap inspect  bundles/<timestamp>-retrospective
```
Give the finalized bundle directory and a short problem description to the analysis
agent or tool of your choice.

## Tuning
Adjust `INTERVAL` (sample interval), `DEPTH` (ring depth), and `TRIGGER_KEYS` (key
combo) at the top of the script.

## Live MCP mode — agent operation

A separate entry script `emucap-snes.lua` (SNES; `emucap-sms.lua` for Game Gear, `emucap-gb.lua` for Game Boy / GBC, `emucap-gba.lua` for GBA) lets the agent read and control the running game.
The MCP server `emucap-mcp` comes up over stdio, and the Lua connects to that server's
TCP port (default 47800).

After a disconnect, the adapter accepts a replacement same-session connection without restarting
Mesen. Unfinished request IDs and transient presses belong to the dead connection and are canceled;
native halt state, breakpoints, and explicit `set_input` holds remain. A timeout alone is not proof
that Mesen exited, so reconnect and query `status` before launching another process.

An identity-complete maintained Mesen build advertises `recording_capability`. `record_window` writes
the selected bounded event stream to Core's authenticated host-owned sink, never through the
256-entry live `poll_events` queue, and returns at the exact terminal frame boundary with Mesen
frozen. Event classes and limits come from live status; the initial profile records only the generic
frame-boundary contract by default, while the same capability can select deterministic port-0 input
movies and an exact completion-event stop. The SNES profile also advertises `reset_release`: it
validates and decodes the movie and binds the sink before queueing reset, then establishes the first
boundary in Mesen's native post-reset callback before the emulation loop releases a guest tick. This
is a timed soft-reset origin, not a cold-power or equal-memory claim. The queued reset is applied after the
frame in progress, so the guest runs from the frozen point to that frame's end first, and work RAM and
battery RAM keep what that execution wrote. To observe memory from power-on, read it from a frozen
launch without a `reset_release` window.

For the master clock at each frame start, add `snes_cpu_dispatch` and `snes_instruction_counter_fence` to
a one-frame window and continue with `next_frame_boundary` windows. With that fence the window parks
where the PPU enters scanline 0, cycle 0, and the closing fence's `snes_master` tick is that clock; the
next window's opening fence repeats it. The instruction in progress at the boundary belongs to the
earlier window. A generated NTSC cartridge gave frame lengths of 357,368 and 357,364 clocks.
[Frame start clock test](../../_tests/live/mesen2/snes-frame-clock.py) The maintained NES profile also supports this native post-reset origin.

NES, GB/GBC, GBA and SMS/GG expose `launch_first_instruction` on a fresh managed
`start_frozen` launch. Select `frame_boundary`, `mesen_instruction_fence`,
`mesen_cpu_dispatch` and `frame_completed` together. Each main-CPU dispatch supplies
the bus PC, debugger opcode prefix, native processor-cycle tick, clock epoch and
ordinal. Independent endpoint counts bind the first parked instruction through the
last dispatch of the requested frame window. Progress or mutation invalidates the
cold origin. On GB/GBC, GBA and SMS/GG a soft reset replaces the native debugger,
so these profiles expose the cold launch origin only alongside the frame origin.
`verify-instruction-trace` checks complete bundles and rejects lossy or incomplete ones.
CPU register snapshots and native fetch bytes have separate observation surfaces.

Host patch 0035 also advertises `snes_instruction_counter_fence` or `mesen_instruction_counter_fence`. Select it in place of the local fence to join multiple windows. The closing and opening samples contain the absolute native counter and the processor tick. The host parks after the Lua start-frame callbacks return, inside the same scheduler event. A new recording can install its hooks before execution resumes. This park can suspend a CPU in mid-instruction and services the ordinary idle callback. Instruction-halt savestate operations still require the dedicated safe halt. Subsequent windows select `next_frame_boundary` and the same counter fence. Verify the ordered windows with `emucap verify-instruction-campaign INDEX.jsonl`.

On an 8-bit Mesen core, select the advertised `nes_rp2a03_dispatch`,
`gb_sm83_dispatch`, or `sms_z80_dispatch` class in place of `mesen_cpu_dispatch`
to record registers before each instruction. The SM83 records interrupt enable,
delayed EI, and HALT state. The Z80 records both register banks, index registers,
interrupt mode and flip-flops. The opcode prefix is the byte supplied by the
debugger callback. Use `mesen_instruction_counter_fence` for adjacent windows.

On GBA, patch 0039 advertises `gba_arm7tdmi_dispatch`. Its `pc`, `opcode`
and `width` come from the ARM7 execute stage. Each row includes r0–r15,
CPSR, each bank of r8–r14, the five saved status registers and the current
SPSR with its validity flag. In user and system modes `spsr_valid` is false.
The debugger prefix and the execute-stage opcode have separate fields.

Host patches 0036 and 0038 provide a separate SPC700 campaign. Select `frame_boundary`,
`snes_spc_dispatch`, `snes_spc_instruction_counter_fence` and `frame_completed`.
Use `reset_release` on an SNES cartridge for the first window, then
`next_frame_boundary` at the parked scheduler callback for each continuation.
The callback reports the pre-execution PC, debugger opcode peek, A, X, Y, SP and
PSW in the SPC clock domain `snes.spc700_cycle`. Each window samples absolute
SPC dispatch counts at both endpoints. At reset the producer also checks the
opening count against the count sampled before resetting the console. The SPC frame
park preserves the captured cycle through the debugger halt. Ordinary SPC scheduler
catch-up then runs under the next window's hooks after resume. A stopped SPC can
produce a complete empty interval while its clock advances and its dispatch count stays fixed. Main-CPU and SPC campaigns
select their own dispatch classes and fences.
Host patch 0046 records 65816 and SPC700 opcode fetches and both ends of the four audio ports in one native sequence. Select `frame_boundary`, `snes_joint_bus_block`, `snes_joint_bus_fence` and `frame_completed`. Start at `reset_release` or continue at a parked `next_frame_boundary`. The CPU rows sample the byte returned to the decoder and registers before advancing PC. Each row carries the SNES master clock and either the 65816 CPU cycle or the SPC cycle. Port rows record the actual access value at the CPU-visible B-bus registers $2140–43 or the SPC registers $F4–F7. The host canonicalizes mirrors through $217F to the four port indices. CPU-visible port accesses can originate in DMA. A write and a later matching read establish observed order; the SPC input latch can delay visibility.

Run `emucap verify-snes-joint-bus DIR --manifest-sha256 SHA` to verify the native CPU and port counts, both clock domains, absolute sequence and frame seals. Each block contains up to 256 fixed 52-byte little-endian rows. The registered contract lists the field layout. Each frame holds at most 100,000 combined fetches and port operations. The closing SHA-256 covers the complete native buffer and binds its order to the independent endpoint counts. The report retains each frame's counts and hashes; its partition-independent state hash includes every clock, opcode, port value and register after the two lifetime ordinals.

For local opcode timing choose `--cpu 65816` or `--cpu spc700` with `measure-instruction-interval` or `measure-instruction-campaign`. Form the campaign chain with `verify-instruction-campaign`. The zero-based indices count only the selected CPU's opcodes. The 65816 reports master ticks and a separate CPU-cycle delta. The SPC700 reports its native cycle and retains the SNES master clock as context. Several SPC instructions can execute during one master-clock sample. Both endpoints include the enclosing block event sequence, the absolute CPU ordinal and the absolute bus ordinal. Only the bus ordinal counts mailbox accesses.

The maintained SNES profile does not advertise the `state_load` recording origin. Exact PPU-frame
halts can suspend unfinished CPU instructions, which the native savestate format cannot preserve.
Ordinary saves and loads require a proven main-CPU instruction-boundary halt. After a frame step,
explicitly call `step(count=1, unit="instructions")`, verify `status.halt_savestate_safe`,
then save or load. State I/O never silently advances guest time. Terminal memory and PPU observations,
next-frame recording, and repeatable reset-release recording remain available independently.
For warmup requests, `frame_boundary` and `frame_completed` also advertise selectable transaction
or observation emission scopes. The default remains transaction scope. An observation override
suppresses warmup records and their event, byte, and drop accounting while the dense input movie
and guest frame progression continue; it does not claim that Mesen removed the underlying frame
callback.
The maintained profile also advertises bounded terminal snapshots when the active core exposes
exact finite `memory_regions`. Core performs those reads only after the recording terminal has
frozen the exact final frame; they do not use the live event queue or install another Mesen hook.
With the maintained deep-observation host, `snes_cpu_instruction` is also an optional `startable`
pre-execution anchor. A request may capture one bounded `snesWorkRam` range in that same callback;
the binary member travels over a separate authenticated Core-owned sink, and the manifest binds it
to the exact instruction event. Runtimes without that callback omit both advertisements.
`snes_interrupt_delivery` reports the CPU after the interrupt has been delivered: `ps` already has
I set and D clear, and `sp` is the stack pointer after the pushes. It does not carry the interrupted
status or the stacked bytes. The first `snes_cpu_instruction` row after the handler's `RTI` carries
the restored status; the row before the delivery carries the status before that instruction ran.

For dense OBJ consumption windows, select `frame_boundary`, `frame_completed` and
`snes_ppu_obj_consumption_read` together. Check the live recording capability
for the 1,000,000-event and 320 MiB ceilings. Dropping any of these classes
keeps the ordinary SNES bounds of 100,000 events and 64 MiB. The adapter can
group up to 256 consecutive reads with identical coordinates on the event
socket. Core writes one original NDJSON record per read and reports the
measured wire and expanded sizes in `obj_transport` when it received runs.
Both limits and `stop_on.occurrence` count the expanded, filtered stream.
Small wire size does not guarantee a window will fit its host deadline.

The same opt-in profile can record `snes_ppu_cgram_lookup` when Mesen's renderer reads a CGRAM word
for BG1-4, OBJ, or the backdrop. Its payload identifies the CGRAM word, exact 15-bit value, producer
layer, renderer target, output column, and callback-time PPU coordinates. Target `1` and `2` mean
main and sub screen; target `0` is a shared lookup before screen routing and makes no later-use
claim. It is filterable by address, layer, target, `pixel_x`, and scanline and can terminate on an
exact filtered occurrence. This is a renderer lookup before final compositing, not proof that the
color won priority or appeared in the displayed frame; direct-color paths do not emit it. The
ordinary tool surface does not expose this adapter-specific class unless the caller opens the
recording capability.
The opt-in `snes_ppu_bg_chr_fetch` class records each 16-bit VRAM character-data word read by the
tiled BG1-4 fetch scheduler in modes 0-6. Its address is a VRAM word index and it is filterable by
address, layer, and scanline, including exact filtered occurrence stop. Tilemap and offset-map
reads, Mode 7, compositing, screen routing, and displayed-pixel contribution are outside this
class. While this or the renderer CGRAM class is armed, the fork prevents its own frame-skipping
optimization from suppressing the selected callbacks; ordinary execution and recordings that do
not select renderer-derived classes keep the existing frame-skip behavior.
At a frozen position, `status.reason` reports the most recent halt cause independently of whether
that position is a proven frame boundary. An exact frame `step` changes the reason to `step` and
leaves the new boundary eligible for another recording. Breakpoints, instruction halts, transport
cleanup, and mid-frame recording failures do not inherit that eligibility.

- Read: `read_memory`/`find_pattern` (byte-pattern search — direct region scan,
  matching offsets only)/`screenshot`/`get_state`/`get_rom_info`/`status`.
- Breakpoint addresses: a breakpoint on the CPU bus view takes a bus address. A breakpoint
  on any other advertised region takes that region's offset, as `read_memory` does, matches
  every bus address the mapper routes to that byte, and reports the offset as `address`.
  An `exec` breakpoint on `gbPrgRom` offset `$8000` therefore stops in bank 2 at PC `$4000`
  and not in another bank. A region the CPU reaches only through ports never matches.
  [Offset test](../../_tests/live/mesen2/region-offset-breakpoints.py)
- SNES memory: `spcRam` exposes 64 KiB ARAM, `spcMemory` the SPC bus view, and
  `spcDspRegisters` the 128-byte DSP register view. Discover available views and sizes
  through `status.memory_regions`. Reads preserve the frozen machine state. DSP
  register-index breakpoints return `unsupported`; use `spcMemory` `$F2/$F3` for port
  accesses. Select `cpu="spc700"` (alias `spc`) for instruction stepping and native
  disassembly. `spcRam` breakpoints match physical ARAM, including bus aliases.
  SPC breakpoint events identify the instruction PC and SPC register snapshot.
  A stopping callback parks at the next native instruction boundary; the hit snapshot
  and the subsequently frozen register state describe their respective positions.
  `snesWorkRam` and `snesSaveRam` breakpoints use physical offsets across CPU bus aliases
  and report offsets in that same view. For committed DMA/HDMA writes, select
  `kind="snes_wram_transfer_write"`, `memory_type="snesWorkRam"` and an offset range.
  Events include the byte value, channel, transfer direction and `snes_master` clock
  at `phase="after_write"`; snapshots include the committed byte.
- SNES audio: `debug(operation="record_audio", arguments={"output_root":"/absolute/existing/directory","frames":120})`
  captures native stereo PCM from the current frozen boundary and returns frozen.
  Use `debug(operation="describe")` for the schema and capability revision. The fresh
  output directory contains `audio.wav` and `manifest.json` with sample rate,
  `snes.dsp_sample` cursor interval, producer identity, progress and SHA-256 hashes.
  `status="completed"` means the whole requested interval was captured; an interrupted
  result preserves its actual samples and reason. `max_sample_frames` optionally lowers
  the 64 MiB PCM budget. Capture follows guest DSP output independently of host sound
  enablement and execution speed. Cancellation discards unpublished files and returns
  control to the frozen runtime.
- Active: `write_memory`/`set_input`/`press_buttons`/`tap`/`hold_until`/`save_state`/`load_state`/
  `run_frames`/`pause`/`step`/`resume`/`reset`/`probe`. A compatible host also advertises
  `power_cycle` through the MCP debug drawer. It invokes Mesen's native full-reload path and returns
  after the same launch generation and content selection reconnect; callers must verify battery-file
  persistence separately when that fact matters.
- SNES cartridge battery: `launch(..., battery_path=FILE)` places the caller's bytes as the
  cartridge's `.srm` before the process starts. The launch result,
  `status.runtime_instance.battery_input` and a recording manifest's `runtime.battery_sha256`
  carry its size and SHA-256. A repeatable launch without `battery_path` starts with no battery
  file. While frozen, `debug(operation="save_battery")` has Mesen write the battery file as a
  power-off does and returns its path, byte length and SHA-256. `stop` does not write it.
  `launch_plan.battery_contract` reports support; other systems reject `battery_path` before spawn.
  Public `step(count=N, unit="instructions")` uses Mesen's native debugger step for exactly N
  instructions of the selected CPU and returns frozen (default: main). It does not claim an exact amount of
  unselected CPU or PPU progress. SPC selection supports instruction units. The raw `step_instructions` method is a wire-compatibility alias,
  not a second public control.
  (`save_state`/`load_state` also work while frozen at a main-CPU instruction boundary created by
  explicit `pause` or an instruction step. They preserve the native halt, and a load refreshes the
  frozen CPU projection before replying. Frame/PPU-step, CPU-cycle, idle, and breakpoint halts return `unsafe_halt`
  because they may be between instructions. Use breakpoint `snapshot` for exact hit-time memory. A
  `set_input` hold persists until explicitly released with an empty set_input; resume/step do not
  release it.)
- Breakpoints · tracing: `set_breakpoint` (the current system's exact kinds and argument semantics are
  advertised by `status.breakpoint_kinds`; the SNES set includes
  **exec/read/write/nmi/irq/dma/snes_obj_eval_start/snes_obj_handoff**;
  pc_min/pc_max conditions, **value/value_mask/value_len value-conditions**; a write BP
  includes the $2118/$2119→**vram_addr** · $2122→cgram_addr · $2104→oam_addr destination
  in the event) · `clear_breakpoint`/`list_breakpoints`/`clear_all_breakpoints`/`poll_events` ·
  `watch_register` · `set_trace`/`get_trace`/`call_stack` · `break_on_reset`.
- SNES PPU OBJ boundaries: `snes_obj_eval_start` fires at H=0 before OAM evaluation for the active
  scanline. `snes_obj_handoff` fires at the end of that scanline after lazy OBJ evaluation and sprite
  fetch have caught up, immediately before their calculated buffers are copied into render state.
  `start`/`end` select an inclusive scanline range. A `device_event` contains
  `ppu.{frame,scanline,dot,hclock,master_clock}`, `forced_blank`, and any requested
  `snapshot=["snesSpriteRam:0:0x220", "snesWorkRam:address:length"]` captured in the same callback.
  These events observe PPU consumption boundaries, not CPU `$2104` writes. A forced-blank event is a
  timing boundary but not positive evidence that OBJ data was consumed.
- Disassembly: `disassemble(address, count)` → `[{addr,text,bytes}]`. Mesen2 Lua has no
  main-CPU disassembly API, so a 65816 decoder is implemented directly in the adapter (M/X flags
  start from `cpu.ps` and track REP/SEP).
- Analysis: `dump_memory`/`probe`/`regression_run`.
- `dump_memory` writes only into the staging directory already created by the MCP host. The requested
  path is passed to file I/O literally; the adapter does not create or interpolate it through a shell.
- `verify_determinism` — measures reproducibility by replaying a reproduction recipe N
  times and matching hashes (determinism_replay gate).
- **Note**: of the above, `tap`/`hold_until`/`regression_run`/
  `verify_determinism` are not adapter-native — the MCP server (`emucap-mcp`) synthesizes
  them from primitive tools (set_input · step · read_memory, etc.). The native methods the
  adapter advertises directly are listed in `hello.methods`. Agents use direct `tap` for exact
  frozen input; native `press_buttons` is surfaced only as input-drawer `pulse_while_running`
  because it leaves execution running.

Persistent breakpoints and register/VRAM watches share a limit of 128 registrations. Each owns
up to two native callbacks; successful clear or automatic expiry releases its capacity. Failed
callback cleanup keeps the registration visible for a later clear. A partial installation that
cannot be rolled back is listed with `registration_failed: true`.
Register watches default to 1,000,000 instructions and accept at most 50,000,000; reconstructed
VRAM watches default to and accept at most 100,000,000. Zero selects one instruction. Expiry
continues when the event queue is full. Internal stepping, reset and state-I/O hooks retain their
separate ownership.
The maintained native dispatcher supports callback removal during execution, including multiple
expiring watches and nested callbacks. New callbacks begin with the next dispatch; removed callbacks
are skipped immediately. Rebuild the pinned host before using this Lua adapter.

### The agent launches Mesen

Get the port from `status`'s `listening_port` — never hardcode 47800. Prefer the MCP `launch` tool:

```json
{"content_path": "/path/to/game.sfc", "system": "snes", "name": "snes_session"}
```

For Game Gear (or Master System), launch a `.gg` / `.sms` file with `system: "gamegear"`:

```json
{"content_path": "/path/to/game.gg", "system": "gamegear", "name": "gg_session"}
```

For Game Boy / Game Boy Color, launch a `.gb` / `.gbc` file with `system: "gb"` (or `"gbc"`); for GBA,
launch a `.gba` file with `system: "gba"`; for NES, launch a `.nes` file with `system: "nes"`:

```json
{"content_path": "/path/to/game.gb", "system": "gb", "name": "gb_session"}
{"content_path": "/path/to/game.gba", "system": "gba", "name": "gba_session"}
{"content_path": "/path/to/game.nes", "system": "nes", "name": "nes_session"}
```

The managed launcher uses an emucap-owned, launch-generation portable Mesen copy under
`EMUCAP_EMU_HOME` or the OS default emucap
data root. Every system gets a local `settings.json` portable-home marker so Mesen cannot fall back to
the user's ordinary configuration or native library. The shared portable template triggers Mesen's
built-in input defaults on every launch, while `--donotSaveSettings` keeps that initialization
ephemeral. The Rust MCP launcher applies required options on the command line. On macOS each managed
portable app also gets a generation-specific bundle identifier, keeping its LaunchServices and
saved-state namespace separate from the user's Mesen and other emucap generations. The launcher
uses private copy-on-write clones for regular bundle files when available on macOS. Other volumes
use file copies. This only affects staging a fresh app. Managed pidfiles
and logs stay in that generation. The legacy fallback launchers below retain port-scoped compatibility
directories and their own pidfiles.

**macOS / Linux fallback** — use `launch.sh` only when the MCP `launch` tool is unavailable:

```bash
REPO=/path/to/emucap
"$REPO/adapters/mesen2/launch.sh" "/path/to/game.sfc" <listening_port> [name] [system]
# launch.sh returns only after it confirms the TCP connection
# connection (ESTABLISHED + post-connect grace) — no separate sleep is needed.
```

The fallback confirms transport stability, not the authenticated adapter contract. Call MCP
`status` after it returns and verify `connected`, content identity, and `runtime_binding` before
issuing control operations. The built-in MCP launcher performs that authenticated readiness check
before returning.

`launch.sh` checks `MESEN_BIN`, then the local build, then ordinary install/PATH candidates. Any
candidate without matching build metadata is rejected as `mesen-patch-required`.
Fallback launchers never terminate a PID recovered only from an old pidfile. A live process whose
executable belongs to the same per-port portable directory makes replacement fail closed; a
reused or foreign PID is left untouched. End an existing managed generation with MCP `stop`.

**Windows fallback** — use **`launch.ps1`** only when the MCP `launch` tool is unavailable. It copies
the complete compatible publish directory into `%LOCALAPPDATA%\emucap\mesen2\<port>\portable` and
launches that copy. It refuses to start unless the MCP listener is already on `<listening_port>`, refuses a port
that already has an emulator connection, writes `mesen.pid`/`mesen.log` under the per-port directory,
and returns only after Mesen connects. It checks `MESEN_BIN`, the local `build.ps1` output, common
install paths, then PATH, and applies the same sidecar gate. Set `MESEN_BIN` to a compatible `Mesen.exe`
when needed.
The script reads the MCP session token from the OS temp directory when `EMUCAP_SESSION_TOKEN` is not
already set.

```powershell
$env:MESEN_BIN = "C:\path\to\Mesen.exe"
powershell -ExecutionPolicy Bypass -File "<repo>\adapters\mesen2\launch.ps1" "C:\path\to\game.sfc" <listening_port> [name] [system]
```

- The agent knows the ROM path (the user tells it, or it is a build-output path).
- If `launch.sh` reports "no MCP listener", do not relaunch the emulator — call `status`
  again first. A log that looks like a shutdown right after renderer/video init may just
  be the launcher timeout cleaning up with SIGTERM.
- If no new Mesen window appears on macOS, or launch.sh fails immediately after confirming the connection,
  first suspect a blocked macOS dialog or display-sleep renderer failure. The fallback launcher defaults
  to direct execution of the portable copy and uses `caffeinate` when available. If it still recurs,
  check the Mesen window/dialog directly and relaunch.
- To let a human freeze a transient moment (a sprite popup, etc.) on the spot, press the
  **freeze hotkey `Home`** in the Mesen window (change with `EMUCAP_FREEZE_KEY`; the same
  key toggles resume) — it is a codeBreak freeze, so emucap freezes indefinitely while
  keeping responses alive (`status.reason="hotkey"`). The compatible host also supports Mesen's
  regular GUI Pause. The adapter adopts it as `frozen` (`status.reason="host_halt"`), continues
  serving supported requests, and reports `running` after a GUI Resume. A Pause already active
  when the command-line script attaches is handled through the same native idle service.
- Environment variables: `MESEN_BIN` (compatible executable or macOS app bundle; the adjacent
  build sidecar is required), `EMUCAP_MESEN_SRC` (build-only read-only clone origin),
  `EMUCAP_MESEN_WORK` (build-only owned work root), `EMUCAP_EMU_HOME` (portable copy root),
  `EMUCAP_LAUNCH_WAIT` (seconds to wait for connection, default 30),
  `EMUCAP_POST_CONNECT_GRACE` (grace seconds after connection, default 2), `EMUCAP_LOG`
  (log path), `EMUCAP_DEADMAN_MS` (operator opt-in idle auto-resume; default 0 = disabled),
  `EMUCAP_RECONNECT_GIVEUP_MS` (operator opt-in auto-resume after MCP disconnect; default 0 =
  wait indefinitely). `status.freeze_policy` reports `mode=native_halt_service`, service interval,
  zero instruction drift after halt adoption, host-pause adoption, whether the current halt is
  savestate-safe, and the effective release timers. Each Lua callback remains subject to Mesen's
  script timeout; the native wait loop invokes subsequent bounded callbacks without advancing
  guest time.
- `EMUCAP_PREARM` pre-arms a DMA write BP right after cold boot (form `dma` | `dma:<dest>` |
  `dma:<dest>:<vmin>-<vmax>`). When an agent round-trip cannot catch a DMA write that
  vanishes in an instant during boot (e.g. initialization before the attract), arm it ahead
  at launch time so it freezes on the first hit.

### Game Gear (and Master System) — Z80

Game Gear runs on the same adapter through the `emucap-sms.lua` entry (a Z80 core; the SMS core also
handles `.sms`). Launch with `system: "gamegear"` and a `.gg` / `.sms` content path. The tool set is
identical to SNES — only the ISA, memory types, and button names differ:

SMS/GG snapshots include raster buffers, buffer selection and completed-frame history.
Snapshots from hosts before patch 0017 lack this history and are rejected before device state changes.
Create new checkpoints with the current compatible host.

- **ISA**: Z80. `disassemble`, `call_stack`, and `get_state` are Z80 (SNES uses 65816).
- **Buttons** (`status.input_buttons`): `up` / `down` / `left` / `right` / `one` / `two` / `pause`.
  `one` = Button 1 (B), `two` = Button 2 (A), `pause` = Start. Aliases: `start→pause`, `a→two`,
  `b→one`, `1→one`, `2→two`.
- **memory_types**: `smsWorkRam` (8KB WRAM, CPU bus 0xC000+), `smsMemory` (full Z80 bus), `smsCartRam`,
  `smsPrgRom`, `smsVideoRam`, `smsPaletteRam`, `smsPort`, `smsBootRom`, `smsDebug`.
  `status.memory_types` is authoritative.
- **BP address conversion**: a read/write BP given `smsWorkRam` (an offset) fires on the CPU bus
  address (0xC000 + offset) after adapter translation; an exec BP takes `smsMemory` (a Z80 bus
  address). The Mesen-only `nmi` / `irq` / `dma` BP kinds apply here too.
- **VRAM write BP (`smsVideoRam`)**: VDP VRAM is not on the Z80 bus (it is written through the data
  port `OUT $BE`), so a plain memory-write callback never sees it. The adapter reconstructs it — a
  `write` BP on `smsVideoRam` runs a per-instruction exec callback that detects the VDP data-port write
  (`OUT $BE` and the `OTIR`/`OUTI`/`OUTD`/`OTDR` block forms, port in `C`) and reads the VDP
  `addressReg`/`codeReg` to recover the destination VRAM word address (the response carries
  `mechanism: "vdp_write_reconstruction"`). It is a hunting tool: per-instruction, with an instruction
  budget + auto-disarm, so pair it with `pause_on_hit` and clear it when done. Write BPs on other
  non-bus memtypes (`smsPaletteRam` / CRAM) return an `unsupported` error rather than silently
  never firing (CRAM reconstruction is not supported).
- **ROM bank tagging.** Breakpoints, trace entries and shadow call sites translate the Z80 PC at execution. A mapping into `smsPrgRom` yields the 16 KiB bank number. The Sega and Codemasters fixtures switch the first slot, execute identical bus addresses from different ROM banks and execute code written to slot-2 cartridge RAM. The RAM fetch reports `smsCartRam` and omits the ROM bank. Older hosts without native translation use the Sega register fallback. [Managed mapper test](../../_tests/live/mesen2/sega-mapper-fetch.py)

### NES serviced program reads

For NROM or UxROM, request `frame_boundary`, `nes_program_read_block`,
`nes_program_read_fence` and `frame_completed` at reset release or the next
native field. Patch 0058 records each serviced RP2A03 opcode and operand read with
its CPU and master clock, opcode owner, address, returned byte and PRG source offset.
The two fence counters cover all reads and all opcodes independently.

```sh
emucap verify-nes-cartridge-decode CAPTURE --manifest-sha256 DIGEST --rom GAME.nes --ordinal OPCODE_ORDINAL
```

Use the absolute native **opcode** ordinal from the opening fence's `opcodes`
counter. The verifier decodes a selected instruction only when all its bytes were
serviced from the bound raw PRG. RAM execution prevents a complete cartridge decode. If the selected final opcode straddles
a field edge, supply the separately sealed next field with `--finish-with NEXT_CAPTURE
--finish-manifest-sha256 NEXT_DIGEST`. The reader requires the same launch, clock epoch,
ROM identity, adjacent native field and matching opening/closing clocks and both counters.
Only leading operand reads belonging to the selected opcode can complete the encoding;
the first subsequent opcode supplies the observed successor. The next observed opcode can follow an
interrupt; its PC is reported separately from possible typed branch targets and
fallthrough. The earlier four-class `nes_cartridge_fetch_block` recording supports
one-byte typed instructions and preserves its distinct opcode-only counts.

### Game Boy / Game Boy Color — SM83

Game Boy and Game Boy Color both run through the `emucap-gb.lua` entry (an SM83 core; Mesen handles GB
and GBC as one `gameboy` core, the way `emucap-sms.lua` covers both Master System and Game Gear).
Launch with `system: "gb"` (or `"gbc"`) and a `.gb` / `.gbc` content path. No BIOS is required. The
tool set is identical to SNES — only the ISA, memory types, and button names differ:

- **ISA**: SM83. `disassemble`, `call_stack`, and `get_state` are SM83 (SNES uses 65816).
- **Buttons** (`status.input_buttons`): `a` / `b` / `start` / `select` / `up` / `down` / `left` / `right`.
- **memory_types**: `gameboyMemory` (full SM83 bus), `gbWorkRam`, `gbVideoRam`, `gbCartRam`,
  `gbHighRam`, `gbPrgRom`, `gbSpriteRam`, `gbBootRom`. `status.memory_types` is authoritative.
- **Cartridge fetch provenance.** `opcode_fetch` and `operand_fetch` report the observed bus byte
  and the debugger's address translation immediately after the read. For a raw cartridge image such as the generated witness,
  `fetch.mapping.memory_type == "gbPrgRom"` makes `fetch.mapping.offset` its byte offset in the file.
  The legacy `bank` field identifies the instruction PC's cartridge bank. With native translation
  available, breakpoints, the trace ring and shadow call sites resolve that PC directly. Boot ROM and
  RAM have their own memory views and carry no cartridge bank.
- **Mapper witnesses.** Run `_tests/live/mesen2/processor-clock.py --gb-mapper MAPPER --output OUT DONOR.gb DONOR.gbc` with `mbc1`, `mbc1m`, `mbc2`, `mbc3`, `mbc5` or `mbc7`. The generated cartridges exercise standard and multicart low-window banking (32 versus 16), MBC3 bank-zero aliasing to bank 1, MBC5 banks 0, 256 and 258, MBC2 address-line gating and MBC7 banks 0 and 127 in the switchable window. Each GB and CGB run checks 32 instructions and 67 fetched bytes against the image, plus the caller bank, mapper writes and ROM identity. The cases cover ROM selection. RTC and external RAM banking need separate witnesses. [Fixture and expected banks](../../_tests/live/mesen2/gb_mapper_fixture.py)

#### Archive cartridge fetches

At a parked native frame boundary, request `record_window` with origin `next_frame_boundary`
and the five classes `frame_boundary`, `gb_sm83_dispatch`, `mesen_instruction_counter_fence`,
`gb_cartridge_fetch` and `frame_completed`. The class admits raw ROM-only, MBC1/MBC1M,
MBC2, MBC3, MBC5 and MBC7 cartridges with a direct PRG read window. Before execution, the adapter
checks the complete raw file against the managed content SHA-256 and compares every byte with
Mesen's loaded `gbPrgRom`. Compressed containers, loader padding, GBX/GBS transformations,
and unqualified mapper types fail admission.

Each serviced main-CPU opcode or operand read mapped into `gbPrgRom` supplies a bus address,
physical byte offset, value, native CPU boundary count and clock epoch. A bus conflict can
change the serviced address. Boot-ROM and RAM accesses have separate backing views. A serviced
byte that differs from the bound image, including a cheat-modified byte, fails the capture.

```sh
emucap lookup-gb-prg-fetch CAPTURE --manifest-sha256 DIGEST --rom RAW.gb --address 0x4000
```

The receipt checks every archived fetch row against the raw file and surrounding SM83
dispatches, then lists matching locations by opcode/operand kind and 16 KiB physical bank.
Native instruction fences independently bound the dispatch count. In five-class recordings,
fetch totals count the delivered rows.

GB/GBC hosts with patch 0045 also advertise `gb_cartridge_fetch_fence`. Request it as the
sixth class and pass `--require-native-fences` to verify the serviced read stream. The native
Game Boy memory manager counts CPU opcode and operand reads separately. For each direct
cartridge read it records the CPU tick, serviced bus address, physical offset of the exact
pointer dereferenced, returned byte and read kind. The closing fence carries both counts
and the SHA-256 of that ordered stream. The reader reconstructs the same hash from archived
fetch events. With the native fence retained, deleting an event or substituting another bank
containing the same byte fails validation even after the archive transport hashes are rebuilt.

For a typed decode of every dispatched instruction in a six-class field, run:

```sh
emucap verify-gb-cartridge-decode CAPTURE --manifest-sha256 DIGEST --rom RAW.gbc --ordinal 13
```

The verifier joins each pre-execution PC and HALT-bug flag to its serviced opcode and
operand reads. The pinned Retro Typed ISA SM83 decoder must consume and re-encode those
exact bytes. The optional ordinal selects an instruction and its physical file offsets.
A CB selector is a serviced operand. During the HALT bug the first operand can reuse
the opcode address. The selected `static_control` gives the post-fetch sequential cursor,
possible fallthrough, static direct target, link return site and HALT wait-resume address.
The HALT-bug cursor advances by the number of serviced bytes minus one; the pinned ISA
derives relative targets and links from that cursor. The reported PC remains the actual
dispatch PC. The verifier requires cartridge coverage for every byte, including
the last instruction in the field. A missing read, RAM or boot-ROM instruction, or a
DMA redirect away from the requested instruction address prevents a complete decode.

OAM DMA can redirect a CPU request to a cartridge address. Such a CPU fetch counts at its
serviced address. DMA's own copy reads, ordinary data reads, boot-ROM and RAM fetches, and
HALT idle cycles contribute zero. Fetching a HALT opcode from cartridge contributes one
opcode read. Both native counters cover the selected frame interval; its transcript is bounded
at 100,000 reads. Use `--native-fences` on the witness to exercise this profile.
The generated `_tests/live/mesen2/gb-cartridge-fetch.py` witness calls two known banks at
the same address, checks both physical operand locations, and exercises digest and coordinate
mismatches. Select a fixture with `--mapper mbc1|mbc1m|mbc2|mbc3|mbc5|mbc7` and a hardware
mode with `--system gb|gbc`. The separate `--boot-overlay` run advances the untouched launch
through the first native frame and checks SM83 boot instructions in the second frame against a
zero-length cartridge fetch stream.

### Game Boy Advance — ARM7

GBA runs through the `emucap-gba.lua` entry (an ARM7TDMI core). Launch with `system: "gba"` and a
`.gba` content path. The tool set matches SNES for memory / state / input / breakpoints / save-states,
with these differences:

GBA snapshots include raster buffers and completed-frame history. Hosts before patch
0019 omit that history; their snapshots are rejected before device state changes.
Create new checkpoints with the current compatible host.

- **BIOS required**: Mesen needs a real GBA BIOS (`gba_bios.bin`, not committed to the repo). Without
  it Mesen shows a firmware prompt. The launcher provisions it headlessly from `EMUCAP_GBA_BIOS` (env)
  or the emucap firmware directory (`<emucap-data>/firmware/gba_bios.bin`) — the same pattern as the
  PSX BIOS. GB / GBC need no BIOS.
- **Buttons** (`status.input_buttons`): `a` / `b` / `l` / `r` / `start` / `select` / `up` / `down` /
  `left` / `right`.
- **memory_types**: `gbaMemory` (full ARM7 bus), `gbaIntWorkRam`, `gbaExtWorkRam`, `gbaVideoRam`,
  `gbaPaletteRam`, `gbaSpriteRam`, `gbaSaveRam`, `gbaPrgRom`, `gbaBootRom`. `status.memory_types` is
  authoritative.
- **Native disassembly and call stack**: the ARM7 decoder handles ARM and Thumb instructions
  including `SUBS PC,LR,#4`, PUSH/POP, scaled-register `LDR`, and `MRS SPSR`. `call_stack` uses
  Mesen's native ARM7 call-stack capture at a frozen boundary and is advertised as best-effort:
  LR/exception state and optimized control flow can make the result partial, and no sound CPU is
  mixed into it. Everything else (read/write_memory, get_state,
  frame step, breakpoints, screenshot, input, save/load_state) works as on SNES.
  `status.methods` is authoritative.

### NES (Nintendo Entertainment System / Famicom) — 6502

NES runs through the `emucap-nes.lua` entry (a 6502 / 2A03 core). Launch with `system: "nes"` (aliases
`nintendo` / `famicom` / `fc`) and a `.nes` content path. No BIOS is required. The tool set is identical
to SNES — only the ISA, memory types, and button names differ:

- **ISA**: 6502 (2A03). `disassemble`, `call_stack`, and `get_state` are 6502 (SNES uses 65816). The
  6502's `JSR` / `RTS` fit the core's SP-based call-stack model, so `call_stack` is supported.
- **Buttons** (`status.input_buttons`): `a` / `b` / `start` / `select` / `up` / `down` / `left` /
  `right` (standard NES controller; no X/Y/L/R). Aliases: `enter` / `return` → `start`.
- **memory_types**: `nesMemory` (full 6502 bus / default), `nesInternalRam` (2KB @ $0000), `nesWorkRam`,
  `nesSaveRam` (PRG-RAM @ $6000), `nesPrgRom`, `nesChrRom`, `nesChrRam`, `nesNametableRam`,
  `nesPaletteRam`, `nesSpriteRam` (OAM), `nesSecondarySpriteRam`, `nesMapperRam`.
  `status.memory_types` is authoritative.

### Verify the connection
Call the `status` tool → `{"connected":true,"frame":…,"state":"running"}` means it is
ready. The first call right after boot may return `emulator not connected`, so retry a few
seconds later. The MCP server binds lazily, so even before Mesen exists, tool calls respond
gracefully with "not connected".

### (Alternative) Load via the GUI
If the compatible Mesen host is already up, you can also load `emucap-snes.lua` (or the matching
system entry) from Debug → Script Window. An incompatible host fails immediately with a
`mesen-patch-required` message.

Server and client match ports via `EMUCAP_PORT`.

## Batched memory and execution speed

Host API 5 (patch 0014) is required. `read_memory_batch` reads up to 64 ranges (64 KiB) of any
advertised region at one native halt through Mesen's debug view; `read_memory` uses the same view,
so CPU-bus reads no longer trigger I/O side effects. `debug.execution_speed` drives Mesen's
`EmulationSpeed` (integer 1–10000 percent, or unlimited); the maximum-speed toggle reads back as
unlimited and a held turbo or rewind key as `custom` (a change is refused while rewinding). Frame
waits are serviced in 10 ms slices: read-only requests are answered during a wait, so polling
never advances a slow guest, and other requests end the wait. Steps and deferred frame operations
stop with `reason: "host_deadline"` at the synchronous budget, using one-frame chunks below 100
percent. Launches are silent by default; `launch(..., sound:true)` enables host audio, reported as
the `audio_output` host constraint because Mesen then also paces against the audio device.

## Cross-ROM diff (original vs patched)

Find what the patch broke — drive both ROMs to the same logical moment and compare state.

1. Bring up two emucap-mcp sessions and launch two instances via launch.sh, each with its
   session's `status` `listening_port`:
   - `launch.sh "<JP.sfc>" <portA> emucap-a`
   - `launch.sh "<KR.sfc>" <portB> emucap-b`
   - Use the port each session's status reports (never hardcode). For a single-session
     sequential run, use broker mode.
2. **Align**: `set_breakpoint(..., pause_on_hit=true)` at the *same game-logic address* in
   both instances. Advancing both makes each freeze at that event (aligned by logic, not
   frame count — robust even if the patch changes timing). A text patch does not change
   logic addresses, so both hit the same BP.
3. **Dump**: while frozen, `dump_memory(dirA)` · `dump_memory(dirB)` (memory + state.json).
4. **Compare**: `emucap diff dirA dirB`.
   - Differences the patch changed intentionally (translated text · fonts) show up all over.
     To separate those out:
     - **Baseline subtraction**: at a good point,
       `emucap diff A_good B_good --json > baseline.json`; at the bug point,
       `emucap diff A_bug B_bug --baseline baseline.json` → only new differences.
     - **State diff**: registers/DMA/PPU should not be touched by a text patch → a difference
       there is a bug signal. Add noise keys to exclude with `--ignore-key`.

## Caveat
The call context of `createSavestate` and the return keys of `getInput` may differ by Mesen2
version. On first use, confirm the behavior empirically before relying on it.

State files are limited to 64 MiB on save and load. Input movies are read within their
declared size (at most 1 MiB). Pattern inputs are limited to the 128 KiB scan window.
Breakpoint snapshots accept up to 64 ranges totaling 128 KiB per hit; oversized
requests fail before callback registration.

## Instruction snapshot receipts

The managed direct SNES profile advertises `instruction_snapshot_capture`; `status.snapshot_capability`
describes the Core receipt interface. Saving still requires the native proven main-CPU instruction
halt (`codeBreakIdleSavestate`). A frame halt, arbitrary breakpoint or other unsafe halt is rejected
before serialization. The caller may explicitly `step(count=1, unit="instructions")` to reach an
admitted boundary; saving never advances the guest to manufacture one.

```
save_state(path="/absolute/private/checkpoint.mss", snapshot_key="checkpoint-a")
snapshot_receipt(snapshot_key="checkpoint-a", path="/absolute/private/checkpoint.mss",
                 expected_launch_id="<the saved launch_id>")
```

The first call returns a receipt envelope `{sha256, body}` and the producer-owned `receipt_path` and
`snapshot_path`. The body kind is `instruction_snapshot`; `source` binds exact artifact hashes,
byte count, Core/adapter/host build identities and `launch_id` (the runtime generation identity).
`snapshot_id` identifies the save event. `snapshot` contains opaque format `mesen-savestate`, byte
length and SHA-256. `halt` contains `cpu="main"`, `kind="main_cpu_instruction"`,
`boundary="instruction_boundary"`, unsigned `pc` and `program_bank`, and `frame`/`cycle` objects.
Each clock is `{value: "<exact unsigned decimal>", domain: "<domain>"}`: `snes_ppu_frame` uses
`ppu.frameCount`; `snes_master_clock` uses `emu.getMasterClock()`. Reset/restore can rewind these
clocks. The producer classification does not invent a finer debugger stop reason.

The address hashes UTF-8 `emucap-instruction-snapshot\n` (a final newline), followed by the body as
compact JSON with recursively sorted keys, UTF-8 strings and no whitespace. The envelope address
is excluded. Check both this address and `snapshot.sha256`/`snapshot.bytes`. Address integrity is
not an issuer signature: authenticate the actual receipt through the trusted producer API/store.
The verifier accepts a producer request key, never caller-written receipt metadata. An optional
expected launch checks applicability; historical verification alone does not make an old receipt
applicable to a new launch or consumer attempt. Consumers own decoded-state PC/bank comparison,
format admission, artifact/context admission, and any application claim.

Native capture returns facts and the actual serialized bytes together in a bounded response.
Snapshot bytes are limited to 1 MiB (2 MiB as wire hex), receipt metadata to 128 KiB and source
acquisition to 64 MiB; the Core host deadline is 30 seconds under the normal I/O-return assumption.
MCP cancellation or uncertain boundary checks cannot produce a completed save. A private retained
pair is published together before exporting the requested destination. Export or response failure
never deletes a published pair. Query the same key after interruption; an indeterminate key must
not serialize again. A new key means a distinct user-requested save, not an automatic retry.

The pair lives under the runtime store's `state-snapshots` directory, outside launch-generation
cleanup. It survives `stop`, replacement launches and server restart with the same `EMUCAP_EMU_HOME`.
There is no automatic pruning. Reverification is offline with respect to the emulator and never
loads a state. `preserve_for_recording` remains a separate receipt class requiring advertised
`state_load`; this feature does not enable that origin or change recording boundaries.

Development validation: `_tests/live/mesen2/instruction-snapshot-test.py CONTENT --output PRIVATE_DIR`
issues and revalidates real evidence using the current release binaries, including after shutdown.
Runtime evidence and snapshots are private and are not included in this repository.

GB/GBC snapshots include both raster buffers, their selection and the submitted
LCD frame history. Patch 0020 requires this payload, including linked-console
participants; older GB/GBC and SGB snapshots without it are rejected before
console state changes. Create new checkpoints on the patched host.

NES cartridge snapshots require the raster buffers and buffer selection added by
patch 0021. Older snapshots without that payload reject before CPU/device changes;
VS DualSystem validates both participants before loading either. NSF's separate
PPU implementation retains its existing state format.

## Instruction clock and address coordinates

On SNES, NES, GB/GBC, GBA and GG/SMS, inspect `status.processor_clock_capability`.
At a native main-CPU instruction halt, `status` and `get_state` return
`processor_observation`. An exec breakpoint records its own observation in
each hit, alongside the register snapshot. On GBA, `pc` identifies the
executing pipeline stage and `regs.r15` retains the raw architectural readout.

`clock.value` is the integer returned by the CPU debugger. `master_clock`
comes from the console's native master-clock API. On NES, GB/GBC, GBA and GG/SMS
both native APIs use the same underlying cycle counter. The reported units
belong to the named model and CPU. An independently clocked peripheral or
physical oscillator requires its own observation. On SNES, the 65816 and SPC700
report their own cycle domains and sample the console master clock in the same
callback. An SPC exec hit carries the SPC coordinate. Main-CPU safe-halt state
continues to describe the 65816. A negative or unrepresentable
signed-Lua counter produces a null clock value.

For adjacent exec hits A and B, compute `B.clock.value - A.clock.value` when
both clocks are valid and their domain, CPU, runtime generation, clock epoch
and debugger generation match. Require `B.instruction_ordinal ==
A.instruction_ordinal + 1` for a single instruction interval. Interrupt and
wait activity can contribute to elapsed model cycles. The host advances the
clock epoch on reset, console replacement and entry into guest deserialization.
A restored save can repeat an earlier clock and PC in the new epoch.

Where `execution_mapping_capability` is present, exec hits include
`execution_mapping`. It contains the callback's bus address and CPU, and the
physical Mesen memory type and byte offset when the active mapper can resolve
the address. A ROM offset starts at the beginning of that ROM memory view.
For example, the header and optional trainer precede the PRG view in an iNES
file. A RAM offset identifies live memory. The mapping is resolved in the
pre-execution callback. Its legacy `value` field carries one debugger-supplied
byte, including for ARM and Thumb. Actual fetch width, fetched bytes, and
the origin of copied or modified RAM require separate bus evidence.

### Collecting up to 64 hits with one resume

When `debug(operation="describe")` advertises `observe_breakpoint`, start
frozen and install a CPU exec, read or write breakpoint with
`pause_on_hit=false`. Use its returned ID, the current
`status.runtime_instance.launch_id` and the revision from `describe`.

```python
result = debug(
    operation="observe_breakpoint",
    known_capability_revision=revision,
    arguments=dict(launch_id=launch_id, breakpoint_id=bp_id, hits=18, max_frames=2),
)
```

Choose 1 through 64 hits and 1 through 5000 frames. A breakpoint's snapshot
specifications may total up to 256 slices and 65536 bytes across all requested
hits. Register watches, fetch breakpoints and device events cannot be selected.
All matching CPU callbacks count, including repeated reads in one instruction.
Only the selected hits appear in `result.events`. Other events stay in
`poll_events`. Check `other_events_dropped` for overflow during collection and
the ordinary queue's own dropped count when draining it.

`status=completed` and `reason=hit_count` identify an exact count.
An interruption can return a shorter prefix, including zero events at
`frame_limit`. A competing pausing breakpoint keeps its ID in
`stop_breakpoint_id`. Each event describes the callback. A subsequent
`get_state` describes the safe halt, which may follow the last callback by
several cycles. The breakpoint remains installed. Cancellation or controller
loss can discard an unreturned prefix.

### Continuous event streams

Use a bounded instruction advance with a nonpausing exec breakpoint and drain
`poll_events` before the advertised event budget fills. The reader must check
the dropped count and instruction ordinals. Full recording and seam receipts
have separate admission criteria.

On hosts advertising `opcode_fetch`, set a breakpoint on the CPU bus to collect
the native memory read that the core classifies as an opcode. Byte-oriented
targets also advertise `operand_fetch` for reads classified as instruction
operands. The range matches the first byte address. Each hit carries the full
unsigned transfer value, `fetch.width_bytes`, the read-time processor clocks,
and the mapper translation observed immediately after the read. No debug read
or disassembly supplies the fetched value. A read-triggered mapper can change
state during a read, so this translation carries the explicit
`debug_translation_after_read` boundary.

GBA labels these reads `pipeline_prefetch`. Branches may discard a fetched
word. Join execution evidence using the execute-stage PC, width, and processor
timeline instead of counting these reads as executed instructions. Z80 prefix
bytes can produce multiple native opcode reads within one dispatch. The
`processor_observation.pc` on a fetch hit is the latest debugger instruction PC,
while `fetch.address` identifies the actual memory read. For an archived,
headered, or transformed ROM, resolving the physical offset to a specific
input-file member and offset still requires its loader layout and identity.


For a linear SNES cartridge dump, record `snes_content_read` to retain the
serviced PRG address, native PRG offset, operation and byte. Query one 65816 bus
address with the manifest hash returned by `record_window`:

```sh
emucap lookup-snes-prg-fetch BUNDLE --manifest-sha256 HASH --rom game.sfc --address 0x008000
```

Add `--copier-header` for a declared 512-byte prefix. The reader verifies the
entire input SHA-256 and compares every recorded PRG read against the declared
linear layout. It returns the PRG and file offsets for observed opcode reads
at the requested address, with occurrence counts and event sequences.
An empty result is possible for code in WRAM. The specified layout assumes
a linear, uncompressed dump. Archive members, interleaved images
and the source of bytes copied into RAM require separate loader evidence.

To verify the complete encodings executed in PRG, select `frame_boundary`,
`snes_instruction_counter_fence`, `snes_cpu_dispatch`, `snes_content_read`
and `frame_completed` in a guest-ordered window. The reader checks native
dispatch coverage, compares each serviced cartridge byte to the verified ROM,
selects the Retro Typed ISA W65C816 profile from the recorded E/M/X state and
round-trips each instruction. Ordinary data reads count toward the ROM check.
Only opcode and operand bus reads supply instruction bytes.

```sh
emucap verify-snes-prg-decode BUNDLE --manifest-sha256 HASH --rom game.sfc --ordinal 8
```

The optional ordinal selects one dispatch for detailed reporting, including its
banked PC, bytes, per-byte file offsets and statically derived control flow.
For a 512-byte copier header, include `--copier-header`. A window that ends
before the final operand read fails by default. To finish its last dispatch,
add `--finish-with NEXT_BUNDLE --finish-manifest-sha256 NEXT_HASH`. The reader
checks the runtime, launch, native epoch, field, dispatch count and master tick at the
seam and uses only instruction reads before the next dispatch. The reported
instruction count and ordinal refer to the primary window. A fetch from WRAM
or a missing operand within the interval prevents a complete PRG decode.

### Game Boy and Game Boy Color interrupt observations

Mesen patch 0047 adds a bounded SM83 interrupt interval on the standalone GB and GBC cores.
Request the four classes `frame_boundary`, `gb_sm83_irq_block`, `gb_sm83_irq_fence`,
and `frame_completed`. The origin may be the untouched `launch_first_instruction` halt or
`next_frame_boundary`. Inspect a complete published bundle with
`emucap verify-gb-irq DIR --manifest-sha256 HASH`.

At each guest event the native CPU supplies its own cycle count, cumulative successfully
fetched opcode count, phase ordinal, instruction or interrupted PC, current PC/SP, IF,
IE, latched priority source, IME, EI delay, halt and CGB speed flags. During interrupt
service the CPU issues the high stack write, samples the pending source again, issues the
low write and enters the selected vector. A high stack write to IE can cancel the initial
request and route execution to address zero. RETI records the two bytes actually returned
by stack reads and the resulting PC. HALT entry, waking with IME clear, waking into
service, and the HALT bug's fetched opcode with suppressed PC increment have distinct
phases. Equal-cycle phases retain their observed order.

Each frame has native opening and closing counts and a SHA-256 over all packed rows. A
frame can have zero phases while executing ordinary instructions. Overflow of the native
32,768-phase buffer fails the window. Ticks use the Mesen SM83 CPU cycle domain. Assigning
a wall-clock duration needs the active speed state. This stream covers CPU handling of an
already sampled interrupt. Individual device IRQ line assertion edges, STOP wake causes,
and separate confirmation that a blocked stack bus write reached RAM remain outside
its scope.

Patch 0048 also offers `gb_sm83_irq_source_block` and `gb_sm83_irq_source_fence`
in place of the 0047 CPU phase pair. The two frame classes, origins, bounds and
`verify-gb-irq` command are the same. This projection joins the CPU phases with
calls that mutate the standalone core's interrupt flag register in their actual
order. Each mutation includes the previous IF, the argument and the resulting IF,
even if writing or requesting a bit left IF unchanged. Frame fences record IF
and an independent count of the combined events.

| Source phase | IF operation | Producer |
|---|---|---|
| 13 | `after = before OR source` | VBlank entry, rising combined LCD STAT condition, timer reload, completed serial transfer or changed P1 value |
| 14 | `after = write_value AND 31` | A write that reached the $FF0F register handler |
| 15 | `after = before AND NOT selected_source` | CPU clears the selected bit after installing the interrupt vector |
| 16 | `after = 0` | GBS player's explicit flag clear when it initializes a track |

The receipt counts requests by source, repeated requests for an already-pending
bit, and requests while other sources are pending. In this Mesen implementation
a change of P1 select bits alone can trigger a joypad request. PC on a device
row is the CPU's current PC at the call. It need not identify an instruction
that caused the peripheral event. This interface records calls to the IF latch.
It does not sample a physical electrical line or each intermediate LCD STAT
condition. Linked-console serial completion and GBS playback require their own
runtime witnesses.

### NES RP2A03 interrupt entry and RTI

Mesen patch 0049 provides a bounded interval with `nes_rp2a03_irq_block`,
`nes_rp2a03_irq_fence`, `frame_boundary` and `frame_completed`. Use
`launch_first_instruction` at the untouched initial halt or `next_frame_boundary`
for complete subsequent frame windows. `emucap verify-nes-irq DIR --manifest-sha256 SHA`
checks the native row seal, independent phase and successful opcode counts, CPU
and master clocks, vector address and returned bus bytes, stack pointer wrap,
pushed PC and status, and the three RTI stack reads and restored register values.

Cycle-end samples report changes in IRQ sources, CPU IRQ mask, I status, raw NMI
and the current and previous IRQ/NMI latches. The previous sample selects hardware
service. The core examines its current NMI latch after pushing the PC to choose
between the two vectors. BRK goes through its own decoder path and pushes status
with the B bit set. A masked IRQ sample is a sampled transition with an active
source and I set; counting these samples does not yield the number of elapsed
masked cycles. An NMI already latched when IRQ service begins can take precedence
even if only IRQ was eligible at the previous instruction sample.

Measurements in the receipt span only complete phase pairs. The hardware interval
starts on entering the seven-cycle service routine. BRK and RTI start inside their
decoder routines after opcode/operand processing. DMA can change the lengths of
individual intervals. The selected vector is recorded from its actual two bus
reads. This interval covers CPU acceptance and sampled source flags; it does not
report each device's electrical transitions or independent device-side generation
of an APU or mapper request.

Mesen 0050 adds the optional `nes_apu_frame_irq_block` and
`nes_apu_frame_irq_fence` pair to the same two NES window origins. Select the
pair with `frame_boundary` and `frame_completed` and run `verify-nes-irq`.
This interval contains the RP2A03 service phases and all three frame-counter
source operations: late four-step assertion (including reassertions), the
status byte returned by a $4015 read, and a $4017 write with IRQ inhibit set.
Rows preserve the IRQ flags before and after the device call and its ordering
relative to the CPU's end-cycle sample. The timestamp identifies application
to the emulated CPU line. A sole-frame-IRQ admission requires a prior CPU
sample with that source alone effective. The assertion-to-admission duration
also requires an observed low-to-high assertion with uninterrupted high state.
Debugger peeks do not acknowledge the interrupt. DMC and mapper-specific
request origins remain outside the source contract.

Mesen 0051 adds the optional `nes_dmc_irq_block` and `nes_dmc_irq_fence`
pair to those NES window origins. With `frame_boundary` and `frame_completed`,
`verify-nes-irq` checks the DMC DMA result returned by the CPU bus path,
subsequent buffer handoff, address increment/wrap, terminal IRQ or loop reload,
and IRQ clearing by $4010/$4015 writes. It reports admissions with DMC alone
effective in the preceding CPU sample. A returning byte can differ from the
cartridge image when the DMC and the CPU's internal registers share the bus.
The transfer does not identify the time at which its final output bit plays.

The GBA 0052 host exposes `debug.read_irq_transitions` while frozen. Its 64-entry history covers native hardware IRQ acceptance and ARM exception-return operations executed in IRQ mode. On acceptance, `pc` and `opcode` identify the preceding executed instruction, `interrupted_pc` is the displaced pipeline address, and `next_cpu_ordinal` belongs to the upcoming vector dispatch. On return, `pc`, `opcode`, and `cpu_ordinal` belong to the returning instruction. Both include the banked IRQ link, saved CPSR, pre/post CPSR and resulting pipeline destination. `clock.tick` is the service start for admission and dispatch start for return. `completion_tick` samples the reloaded pipeline after the transition, before another IRQ can preempt the next dispatch. Ordinals count actual GBA CPU dispatches starting at zero for each clock epoch, including condition-failed ARM instructions. A return operation restores the IRQ SPSR and requests a PC reload. The history does not track causal nesting or attribute a device source.

`first_retained` and `evicted_count` count displaced entries since the current epoch started. Page at most 32 rows using `next_cursor`. An expired cursor is refused, including after restore. A caller requiring complete coverage must check that the entire requested interval remains retained. This is a live diagnostic and its rows are outside the CPU archive.

#### Recording a GBA IRQ interval

On host 0053 or later, request these six event classes together in a neutral
`debug.record_window` call. Use `launch_first_instruction` on a fresh frozen
launch or `next_frame_boundary` for a subsequent window.

```json
{
  "origin": "launch_first_instruction",
  "frames": 2,
  "event_classes": [
    "frame_boundary", "mesen_instruction_counter_fence", "gba_arm7tdmi_dispatch",
    "gba_arm7tdmi_irq_block", "gba_arm7tdmi_irq_fence", "frame_completed"
  ]
}
```

Run `emucap verify-instruction-trace <bundle> --manifest-sha256 <digest>` and
read `gba_irq.opening`, `closing`, `accepted`, `returned` and
`immediate_reentries`. Each frame has two native IRQ fences that identify the
epoch, GBA master tick, next executed dispatch and next transition. Their
differences distinguish a quiet frame from omitted records. Each closing
digest covers its frame's raw transition rows. A complete interval can exceed
the separate 64-entry diagnostic history. The native buffer limit is 32,768
transitions per frame, subject to the requested byte and event budgets.
`gba.irq_master` and the CPU's `mesen_main_cycle` use the same GBA master
ticks. Each 65-byte row carries the native ordinal, PCs, opcode, CPSR before and after service, SPSR_irq and LR_irq. IRQ blocks are emitted at frame close. Use their embedded start and
completion ticks and native ordinal to place each row beside its CPU dispatch.

The reader checks an acceptance against the preceding executed opcode and the
following vector dispatch at `0x18`. It checks a return against its ARM
instruction, condition flags, banked IRQ LR/SPSR and next executed destination.
For `SUBS PC,LR,#imm` it also computes the destination from the banked LR and
rotated immediate. For `LDM^` it checks the observed pipeline destination and
successor when the list includes PC or is empty. On the GBA ARM7 the empty
list transfers PC and advances a writeback base as if all sixteen registers
were transferred. In generated ARM and Thumb return cases, the word read back
from EWRAM at `0x02000018` matched the next executed PC, IRQ SPSR matched the
restored CPSR, and `LDMIA r12!,{}^` advanced r12 by 64 bytes. For an arbitrary
archive, verifying the memory word requires separate memory evidence. If an IRQ immediately preempts a return, both
transitions must share the owner and agree on the restored PC, CPSR and tick.
DMA or HALT can delay the next executed dispatch beyond pipeline completion.
This archive identifies CPU exception transitions. Device request sources and
which earlier IRQ a given return belongs to require additional evidence.

Both dispatch endpoints of each observed transition must fall inside the
requested recording for strict verification. A pending boundary case can be
captured with a longer window. Adjacent verified windows must agree on the
complete native fence in `verify-instruction-campaign`. Use
`compare-instruction-campaigns` to compare their complete CPU and IRQ streams
across independent launches.

### Game Gear and Master System cartridge saves

Patch 0054 records the source cartridge and BIOS SHA-256, console model and native PRG offset in new Z80 state files. Binary snapshots mark whether the CPU was parked before the opcode read. The live control sample exposes `smsBeforeOpcode` and `smsPrimaryOpcodeReads`. The read counter advances when the first M1 returns to the CPU, before opcode execution.

Run `emucap inspect-sms-save SAVE --rom CARTRIDGE` to read the serialized registers, VDP frame, CPU clock and first cartridge byte. The reader checks the whole cartridge hash, resolves the saved mapper registers and compares the native offset and opcode with the source file, including any copier header. Generated Sega and Codemasters cartridges cover both console modes. [Serialized state and mapping checks](../../_tests/live/mesen2/sms-saved-coordinate.py) · [First M1 and keypad read after restore](../../_tests/live/mesen2/sms-managed-save.py)

### Resolve a 65816 WRAM opcode to its last observed write

Host patch 0055 exposes this profile for an ordinary SNES cartridge with no coprocessor and no active SNES cheats. Select `frame_boundary`, `snes_wram_bus_block`, `snes_wram_bus_fence` and `frame_completed` in an unfiltered `reset_release` or parked `next_frame_boundary` window. Then query the exact bus PC of interest.

```sh
emucap lookup-snes-wram-writer BUNDLE --manifest-sha256 DIGEST --address 0x7e1000
```

The reader checks each actual main CPU opcode and committed WRAM write in native order, including independent fetch/write counters, per-field native hashes and master/CPU clocks. A low-bank WRAM mirror and its full-bank address refer to the same physical byte. The output lists fetches at the requested bus PC. For a write through WMDATA, the recorded bus address identifies the port and the native WRAM offset identifies the byte it changed.

An instruction-owned write includes the fetched PC, opcode and dispatch ordinal. `dispatch_in_window` says whether the reader also encountered that dispatch in this archive. Hardware writes outside an executing instruction carry the `cpu_other` tag. DMA and HDMA carry their hardware channel. The generated fixture exercises CPU stores, WMDATA and DMA channel zero. Its `--hdma` case then rewrites the same opcode through WMDATA with HDMA channel one and executes the replacement. The direct table supplies one transfer line. The CPU fetched the replacement 186 master ticks after the HDMA write.

A fetch whose byte was already present at the opening fence has `last_write: null` until a write to that offset occurs in the window. A multi-frame recording carries the writer across its internal fences. Opening counters are absolute within the host lifetime and may be nonzero at reset. The result counts every match and includes up to 512 examples in execution order.

To follow a WRAM byte across separate captures, select `snes_wram_writer_fence` in place of `snes_wram_bus_fence` in all windows. The fence includes a generation counter that the managed adapter advances before a debug memory write. A same-value edit therefore breaks continuity. The original fence remains supported for single-archive queries.

```sh
emucap lookup-snes-wram-writer-campaign campaign.jsonl --address 0x7e1000
```

The JSONL index starts with the requested `origin`, `f_start` and exclusive `f_end`, followed by one `bundle_path` and `manifest_sha256` pair per window. Relative paths start in the index directory. Use each manifest's actual frame coordinates. At every seam the reader requires the same launch, runtime, content, native epoch, fetch and write counters, master clock and host-write generation. It carries the physical byte's last observed writer and the preceding CPU dispatch through that seam. Here `dispatch_in_window` covers the full indexed interval. The receipt includes the ordered manifest hash chain. The 512-example limit applies once across the entire query.

### Follow SNES cartridge bytes into renderer reads

Use a frozen SNES session with a linear cartridge, no coprocessor and no
active cheats. Request `frame_boundary`, one block class below, its fence
and `frame_completed`. The pixel profile also needs `snes_ppu_output_block`.
The display writer profile uses `snes_ppu_display_output_block` in its place.
For fields use `snes_ppu_field_output_block`. Keep the block, fence and output
from the same profile throughout a campaign.

| Block | Fence |
|---|---|
| Fields | `snes_ppu_lineage_field_fence` |
| Display writers | `snes_ppu_lineage_display_fence` |
| Pixels | `snes_ppu_lineage_pixel_fence` |
| Power-on | `snes_ppu_lineage_power_fence` |
| Arithmetic and indexed arithmetic | `snes_ppu_lineage_alu_fence` |
| SRAM | `snes_ppu_lineage_sram_fence` |
| Earlier profiles | `snes_ppu_lineage_fence` |

Start at `reset_release` or a parked `next_frame_boundary`. Use an unfiltered window
with no warmup, save restore, triggers or poll replay. A dense port-zero
frame movie is optional. To cross-check the final bytes, request terminal
snapshots of `snesWorkRam`, `snesVideoRam` and `snesCgRam`. For SRAM and all later profiles,
also include the available `snesSaveRam` region in slices of at most 128 KiB.
For display writers and fields include all 544 bytes of `snesSpriteRam`.
Begin either profile at reset release and keep an uninterrupted chain
to the last frame.

| Block class | Evidence |
|---|---|
| `snes_ppu_lineage_block` v2 | Patches 0067–0068. Memory LDA immediately followed by STA, MVN/MVP, DMA/HDMA, WRAM commits, CGDATA latches, committed VRAM bytes and CGRAM words, and renderer reads. |
| `snes_ppu_lineage_cpu_block` v1 | Patch 0069. Also records pre-dispatch A across consecutive PLX, PLY, PLB, PLD, REP, SEP and NOP instructions following a memory LDA. |
| `snes_ppu_lineage_stack_block` v1 | Patch 0070. Adds PHA write lanes, actual PLA reads, and PHB and RTI as accumulator-preserving dispatches. |
| `snes_ppu_lineage_index_block` v1 | Patch 0071. Extends the stack profile across INX, INY, DEX and DEY after an observed load. |
| `snes_ppu_lineage_immediate_block` v1 | Patch 0072. Adds the bytes actually read for an immediate LDA (`$a9`) to the index profile. |
| `snes_ppu_lineage_sram_block` v1 | Patch 0073. Extends the immediate profile with mapped save RAM sources and committed writes, including aliases. |
| `snes_ppu_lineage_alu_block` v1 | Patch 0074. Adds A and status at selected dispatches, serviced operands and arithmetic results to the SRAM profile. |
| `snes_ppu_lineage_indexed_alu_block` v1 | Patch 0075. Also records absolute,X ORA, ROL, DEC and INC and preserves A across BRA. |
| `snes_ppu_lineage_power_block` v1 | Patch 0076. Keeps the indexed arithmetic rows and adds seeded VRAM and CGRAM initialization evidence at both ends of each frame. |
| `snes_ppu_lineage_pixel_block` v1 | Patch 0077. Preserves the power-on rows and records main and sub screen selections, color controls and the submitted progressive frame digest. |
| `snes_ppu_lineage_display_block` v1 | Patch 0078. Adds CPU display stores, DMA and HDMA services, OAM versions and the sprite columns selected by the pixel renderer. |
| `snes_ppu_lineage_field_block` v1 | Patch 0079. Tracks buffer copies, even and odd field ownership, screen switches during a scanline and OBJ interlace at attribute fetch. |

Use the manifest digest returned by the recorder and the exact cartridge
file used for launch. Declare a 512-byte copier header with `--copier-header`.

```sh
emucap lookup-snes-ppu-lineage BUNDLE --manifest-sha256 DIGEST --rom "$cart"
emucap lookup-snes-ppu-lineage BUNDLE --manifest-sha256 DIGEST --rom "$cart" \
  --frame 52 --reader palette --address 0 --require-wram
emucap lookup-snes-ppu-lineage-campaign campaign.jsonl --rom "$cart" \
  --movie-sha256 "$movie_digest" --reader mode7_chr --examples 4
emucap lookup-snes-ppu-lineage-campaign campaign.jsonl --rom "$cart" \
  --reader mode7_chr --example-gap no_adjacent_load --examples 16
emucap lookup-snes-ppu-lineage-campaign campaign.jsonl --rom "$cart" \
  --reader bg_map --example-gap store_zero
emucap lookup-snes-ppu-lineage-campaign campaign.jsonl --rom "$cart" \
  --reader palette --gap-sites --examples 0
emucap lookup-snes-ppu-lineage-campaign campaign.jsonl --rom "$cart" \
  --movie-sha256 "$movie_digest" --reader palette --require-sram --require-wram
emucap lookup-snes-ppu-lineage-campaign campaign.jsonl --rom "$cart" \
  --movie-sha256 "$movie_digest" --reader palette --address 2 --require-computed
emucap lookup-snes-ppu-lineage-campaign campaign.jsonl --rom "$cart" \
  --movie-sha256 "$movie_digest" --reader bg_map --frame 22 --address 0 --require-power-on
```

The optional `--frame` is an absolute frame in the half-open recording
interval. `--address` requires a reader and a physical byte offset.

| Reader | Address and width |
|---|---|
| `bg_chr`, `obj_chr`, `bg_map`, `bg_h_offset`, `bg_v_offset` | Even VRAM offset from 0 through 65534, two bytes. Offset reads use the BG3 table. |
| `palette` | Even CGRAM offset from 0 through 510, two bytes. Multiply a palette index by two. |
| `mode7_map`, `mode7_chr` | One VRAM byte below 32768. The map uses even offsets and pixel data uses odd offsets. Each lane has its own last writer. |

The reader verifies the entire interval before applying a success condition.
It checks native hashes and counters, cartridge bytes at the recorded PRG
offsets, the last physical byte at each observed read, DMA source ordinals
and channels, accepted writes and every known byte in supplied snapshots.
A later write replaces the earlier history even if the value stays the same.
An 8-bit load followed by REP can establish the low byte of a 16-bit store.
The high byte needs its own observed producer, which the arithmetic
profiles can retain. A gap in executed instructions breaks the link. CGDATA retains its low latch until a word is committed and masks the
upper bit of the high byte.

In the stack and later profiles a wide PHA pushes the high byte first.
PLA pulls the low byte first. Each read follows the latest physical writer
of its own stack slot, including writes through aliases. RTI may restore
a different accumulator width. A path through the interrupt handler can
therefore include `stack_access` steps named `push_a` and `pull_a`. To
identify the interrupt itself, record `snes_interrupt_delivery` and
`snes_cpu_instruction` separately with matching inputs and master clocks.

For a loop such as `LDA src,Y`, `INY`, `INY`, `PLB`, `STA dst,X`, choose
the index profile. Each `preserve_a` step records the opcode and the value
of A before dispatch. The reader checks consecutive dispatches and the
loaded byte lanes through the store. An unobserved instruction breaks
the path even when A still holds the same value. To inspect X and Y
themselves, record CPU instruction callbacks separately.

The immediate profile follows operand reads for `LDA #value`. Each
source step has `addressing: "immediate"` and the recorded bus address.
The low byte must be at PC + 1 and the high byte, when present, at
PC + 2, wrapping within the program bank. A fetch from WRAM follows
the latest physical writer. A ROM operand can encode a constant, so
a ROM path alone cannot identify a graphics or palette table.

The immediate and later profiles add the following counters. They are subsets
of the existing totals.

| Field | What it counts |
|---|---|
| `result.interval.verified_prg_operand_reads` | Serviced immediate LDA bytes checked against the cartridge over the whole interval. |
| `result.readers.<reader>.prg_operand_byte_reads` | Selected byte uses whose first read was a cartridge operand, including a single lane of a mixed or partially known word. |
| `result.readers.<reader>.reads_from_prg_operands` | Selected reads in which every consumed byte started at a cartridge operand. |

For a word reader, subtract twice the last count from the byte-use
count to find reads with just one operand lane. A value overwritten by
`LDA #value` has a new source even when both values are identical.
An intervening AND breaks the copy path. The arithmetic profiles can
establish a calculation for an immediate AND.

The SRAM reader checks the selected cartridge header, chip size and
the host's physical map. The fence hashes 4,096 little-endian 32-bit
offsets in bus order, one for each 4 KiB page start, using `0xffffffff`
outside save RAM. The reader reconstructs the supported LoROM, HiROM and
extended mappings from the pinned image. A 2 KiB chip mirrors inside a
page. A map mismatch, a changed mapping between windows or an incorrect
physical offset fails replay. Initial contents have no writer until a
commit is observed. Reading them yields `sram_before_window` even when
the value also occurs in ROM.

`result.interval.sram_source_reads` counts source bytes serviced for
the selected instructions and transfers. `sram_byte_writes` counts
physical commits, including reverse DMA. The fence tracks writes even
between windows. Each example reports `sram_writes` on affected paths.
The per-reader fields separate repeated uses from the route they took.

| Field | What it counts |
|---|---|
| `reads_with_sram` | At least one lane used save RAM, including incomplete histories. |
| `rom_reads_via_sram` | Every lane reached ROM through save RAM. |
| `rom_reads_via_sram_and_wram` | Every lane reached ROM through both memories. These reads also contribute to the WRAM total. |
| `via_sram_only` | Every lane reached ROM through save RAM and none went through WRAM. |

For complete ROM copies of words, add `both_direct`, `both_via_wram`,
`via_sram_only` and `mixed_paths`. For a Mode 7 byte, add `direct`,
`via_wram` and `via_sram_only`. Use `--require-sram` to require one complete
read through save RAM. With `--require-wram` the **same read** must meet
both conditions. The examples follow the SRAM requirement. The totals
cover the entire selection.

#### Arithmetic and preserved registers

Choose an arithmetic profile when a CPU transform separates the serviced
bytes from the store. Every block retains the same 32-byte row layout.
The arithmetic fence includes the SRAM fields and cumulative
`alu_begins`, `alu_ends` and `alu_reads`. Kind 19 records A, status and
the emulation flag at a supported dispatch. Kind 20 records retirement
and, for absolute operations, the effective address. Kinds 21 through 24
identify serviced ROM, WRAM, other and SRAM operand bytes respectively.
The reader checks the owning PC and dispatch, width, lane order, read
address, earlier physical values, result and flags. A memory rotation,
increment or decrement must account for the observed writes to WRAM or
SRAM. A wide writeback commits high byte first.

Both profiles cover ORA immediate and absolute, AND immediate, binary ADC
immediate, CLC, ASL A, ROL A or absolute, INC and DEC of A or absolute
memory, and XBA. The indexed profile adds the four absolute,X modes
listed above. These observations can preserve the hidden high byte on
narrow operations, exchange lanes with XBA, and keep A through selected
comparisons, branches and stack operations. Only a measured preceding
carry producer or CLC establishes carry input. Decimal ADC drops the
affected lanes. A verified zero mask byte can establish zero even when
the corresponding input byte of A has no known source.

| Reader field | Meaning |
|---|---|
| `computed` | Every lane has a verified calculation or ROM copy, and at least one lane has a calculation. |
| `computed_byte_reads` | Individual computed lanes, including a known lane of an incomplete word. |
| `computed_with_stz` | Complete computed reads that depend on a verified STZ seed. |
| `computed_without_prg` | Complete computed reads with no ROM data input. |

`--require-computed` requires at least one complete computed read and
limits examples to those reads. It cannot be combined with a copy
requirement or `--example-gap`. `result.selected_computed_reads` sums
`computed` across the selection. Complete computed reads are separate
from the ROM copy totals. A calculated lane's `calculation` lists the
operations, depth, last operation, representative input services and
an example STZ when applicable. A proof carries up to eight distinct
PRG offsets. If an input is missing or the bound would be exceeded,
that lane loses the calculation. The proof describes data dependencies.
It does not reconstruct branch decisions or the entire expression tree.

#### Untouched VRAM and CGRAM

Use the power-on block with `mesen_snes_repeatable`. Begin with
`reset_release` at frame 1. Continue at successive frozen boundaries in
the same launch. A standalone later window can check the fence metadata
but cannot inherit the initial bytes. Earlier profiles keep their original
results, including `ppu_before_window`.

The host observes the first seeded RAM fills in order. It checks the
MT19937 state before VRAM and after each PPU fill, hashes VRAM and hashes
CGRAM before and after clearing bit 15 of each color. The reader derives
the starting draw from the cartridge's verified save size and the SPC,
DSP and work RAM fills. It regenerates both images and accepts only one
ordering of the two 32-bit draws per 64-bit store. A recording with
different initialization conditions cannot establish this origin.

Mesen may execute guest instructions before the reset takes effect.
A VRAM or CGRAM commit in that interval invalidates this profile even
if it writes the same value. The host also checks for a changed image
at first arm, unrecorded commits, extra resets and debugger edits. Use
indexed arithmetic if earlier writes prevent a power-on recording.
A later recorded commit always replaces the affected byte's origin.

| Reader field | Meaning |
|---|---|
| `power_on` | Every consumed byte still comes from the seeded fill. |
| `power_on_byte_reads` | Individual untouched byte uses, including those in partial words. |
| `mixed_power_on` | One lane comes from the fill and the other has a verified ROM or computed path. |

`--require-power-on` needs at least one complete power-on read and limits
examples to those reads. It conflicts with copy and calculation requirements
and `--example-gap`. Counts still cover the selection. The sum of complete
reads is `result.selected_power_on_reads`. Each example lane gives its
physical byte offset, zero-based draw and byte indices, raw byte and mask.
The seed, draw intervals, draw order and three digests are in
`result.interval.power_on`. To check which reads supplied colors to the
output, record the pixel profile.

#### Trace a progressive output pixel

Enable `mesen_snes_repeatable` and select all five pixel classes at
`reset_release`. Preserve the campaign index across subsequent windows.
The recorder follows the tile fetches retained by the renderer, including
sprite data prepared on the preceding scanline. It records the winning
main and sub sources after priority and window selection and before
color math. Each nonzero reference identifies a one-based row in that
frame for a particular reader and memory version.

```sh
emucap lookup-snes-ppu-lineage BUNDLE --manifest-sha256 DIGEST --rom "$cart" \
  --pixel 2,102,223 --pixel 2,35,97
emucap lookup-snes-ppu-lineage-campaign campaign.jsonl --rom "$cart" \
  --movie-sha256 "$movie_digest" --pixel 1420,80,80 --pixel-prg-offset 761218
```

Repeat `--pixel FRAME,X,Y` to select up to 16 distinct points by absolute
recorded frame and zero-based coordinates in the submitted buffer. Frame 1 is
the first frame after reset release. The buffer is 256 × 239 or 512 × 478.
For 224 active lines the top border is 7 rows and the bottom border is
8 rows, doubled at the larger size. Add the top border to a cropped
screenshot's y coordinate. Overscan uses all 239 lines. The default Mesen
screenshot still crops those rows. For an overscan frame compare its
visible portion with `result.pixels.last_selected_frame.crop_224_sha256`
after converting RGB8 to little-endian BGR555. The full-frame check
always includes the active rows outside this crop.

`result.pixels.examples` reports the final BGR555 value and RGB channels
in the range 0–31. A border point has `padding: true` and no tile path.
For an active point, inspect `main`, `sub` and `composition.color_inputs`.
Follow `map`, `chr` and `palette` through their byte paths. Each
`first_use` describes that version's first lookup in the frame. It can
have a different position or layer from the selected pixel. Direct color
uses no palette lookup. Wide even columns can use `previous_main` or
black at the left edge. The registers and composition explain clipping,
fixed color, subtraction, halving and brightness.

A single `--pixel-prg-offset` follows one zero-based cartridge byte through
verified copies and arithmetic inputs. Exclude any copier header. In
`result.pixels.prg_lookup`, `selected_main_pairs` and `selected_sub_pairs`
count logical selections before color math. `output_pixels` counts each
output location once even if both color inputs use the byte. It excludes
clipped primary colors, unused sub colors and zero brightness. The first
matching example marks each corresponding byte with `matched_prg_input`.
Zero matches produce a null `first_example`. The origin counts in
`selected.with_input_origin` can overlap. A single output may combine
ROM tiles with a power-on palette. These counts describe inputs to the
operation. Saturation or rounding can hide the effect of a changed bit.

Repeat `--pixel-prg-offset` for 2 to 32 distinct bytes on either a
single recording or a campaign. The reader tracks the bytes together
and returns `result.pixels.prg_lookups` in request order. Each entry has
the same fields and first example as a single-byte query. In explicit
`--pixel` examples, each matching byte path lists its `matched_prg_inputs`
in request order. Both bytes of one palette word can supply the same
pixels, so summing their counts can double count output locations.

Rust callers can set `Query::pixel_prg_offsets` with
`PrgOffsets::try_from(&[0x2300_u32, 0x2302][..])?`. Use
`Query::pixel_prg_offset` for one byte. These options are mutually
exclusive. Code that names every field of `Query` must initialize the
new field even when empty. Use `..Query::default()` for unused fields.

Every lookup verifies all recorded frames. It decodes the selected tile
bits, checks the palette version or direct color, reapplies color math
and brightness, and compares every reconstructed buffer's SHA-256 with
the one taken at submission before video filters. `--frame` restricts
reported totals and points. `--reader` and `--address` filter renderer
reads only. The two stream digests bind each frame number (u64), width
(u16) and overscan flag (u8) in little-endian order to the 32 digest
bytes for the raw BGR555 buffer or the compressed selection data.

The pixel profile rejects interlace, skipped output and missing fetch
evidence. For example, ending forced blank midway through a tile can
leave a selected map latch without an observed fetch. An earlier
recording without pixel events cannot answer either pixel query. The
profile records the renderer's selections. Both progressive profiles leave
hidden candidates, physical display behavior and interlaced output unverified.

#### Find the instructions behind a sprite or display setting

Use `mesen_snes_repeatable` with the display writer block, fence and output
classes above. Query a submitted pixel using the same CLI. To record and
inspect a campaign from an operator-supplied cartridge and input movie, run
the following from the repository root. Choose a fresh private directory.

```sh
python3 _tests/live/mesen2/snes-ppu-lineage.py --display-writers \
  --content "$cart" --movie "$movie" --frames "$frames" --window 9 --output "$run"
target/release/emucap lookup-snes-ppu-lineage-campaign "$run/campaign.jsonl" \
  --rom "$cart" --movie-sha256 "$movie_digest" --pixel "$frame,$x,$y"
```

On an active pixel inspect `result.pixels.examples[].display_writers`.
Use `composition.color_inputs` to see which selections supplied color.
Wide output can also refer to the preceding pair through
`previous_display_writers`. Padding has no display writer.

- `registers` uses uppercase hexadecimal port keys. Each entry gives the
  active value and the last writer. The reader checks screen enables,
  windows, brightness and color math against the drawn pairs. Inspect
  `fixed_color` for the separate red, green and blue writers of `$2132`.
  `scroll_at_draw` and `mode7_at_draw` include the parts contributed by
  earlier latches. A background tile may have been fetched before those
  registers took their values at composition time.
- `main_obj` and `sub_obj` identify the selected sprite, position, size,
  column and CHR byte address. Under `oam`, follow `x`, `y` and `high` at
  position fetch, then `tile` and `attributes` at attribute fetch.
  `writer` supplied the byte. A paired low-table write can also have
  `committed_by` for the later service that stored the latched byte.
  Unchanged initial OAM bytes retain their seeded draw coordinates.
- For a CPU store, `pc`, `opcode`, `dispatch_ordinal` and `fetch_master`
  identify the instruction. `service.master` is the actual write time.
  The reader supports STA, STX, STY and STZ. It checks the source register
  and resolves absolute, long and indexed destinations when all instruction
  bytes lie in one ROM page. Indirect destinations use the observed bus
  address. An ambiguous byte lane is null.
- For DMA or HDMA, `enable` identifies the instruction that enabled the
  channel through `$420B` or `$420C`. For the transferred byte, inspect
  `source.service` and `source.path`. The last WRAM write on that path can
  be a different instruction. A later equal-valued rewrite leaves the
  earlier transfer's path intact. Unmapped sources have no byte path.

The second compressed stream follows the original `pixel_bytes` in the same
sequence of packets. The closing fence binds its byte count and SHA-256.
Each frame holds up to 100,000 fixed 40-byte rows, followed by one u32
column reference per winning OBJ selection in pair order, main before sub.
Row and column references are one-based within the frame. Each service
records the number of native rows and drawn pairs already completed.
The first frame includes the pre-reset prefix identified by
`display_startup_rows`. Those writes have epoch 1 and no measured frame.
The profile requires unchanged seeded OAM at opening. Each later fence
checks the running write counts and OAM digest. A debugger write, including
a same-value OAM edit, breaks continuity.

`result.pixels.display_writers` counts the entire verified history even when
`--frame` restricts the selected output. `display_writes` includes DMA enable
stores. `oam_port_writes` counts bus services and `oam_commits` counts bytes
stored. `--pixel-prg-offset` still searches the color byte paths. A store's
opcode address alone cannot establish a match for that reverse lookup.

#### Trace a pixel across interlaced fields

Use a repeatable SNES launch with the five field classes. The same
`--pixel frame,x,y` coordinates address the buffer submitted before video
filters. An interlaced submission is 512 × 478. A single submission can
contain two different field times. Even rows start at y = 0. In the
224-line mode the PPU clears 14 rows above the picture and 16 below it.

The generated probe includes a sprite at x = 160. In submission 4 the
PPU keeps row 312 from submission 3 and writes row 313 at a different
brightness. The probe also records the two submissions on opposite
sides of a window boundary. Use a fresh private output directory.

```sh
python3 _tests/live/mesen2/snes-ppu-lineage.py --fields --output "$run"
target/release/emucap lookup-snes-ppu-lineage-campaign "$run/seam/campaign.jsonl" \
  --rom "$run/sprite.sfc" --movie-sha256 "$(shasum -a 256 "$run/sprite.movie" | cut -d' ' -f1)" \
  --frame 4 --pixel 4,160,312 --pixel 4,160,313 --pixel-prg-offset 0x2300
```

The outer `frame` and `output_sha256` identify the selected submission.
Inspect `field_source` in each pixel example for the producing frame.

| Kind | Meaning |
|---|---|
| `current` | The current field drew this pixel. A progressive pair on a double-height surface replaces both rows. |
| `previous_field` | The opposite parity survived a buffer copy. The tile, palette, composition and display writers belong to the preceding submission. |
| `zero_seed` | The initial surface was verified all zero. This location has no producing PPU read. |
| `border` | The PPU cleared the location for this submission. |
| `previous_border` | Overscan exposed a cleared border row copied from the preceding submission. |

The closing fence records parity, the copy decision, the screen mode at
the scanline-zero swap, the display row count at that instant and the base
buffer digest. A copy must match the preceding verified output. Without
an observed predecessor the reader accepts only a verified zero surface
when a field needs earlier pixels. A progressive submission without a copy
uses the empty digest. Bit 4 of pair byte 75 records screen interlace at
that pair. The low four bits carry brightness. The reader checks each
pair against the active SETINI value, including a change partway through
a line. OBJ interlace uses SETINI at attribute fetch. Look for
`setini_at_attributes` and `obj_interlace` on the selected sprite.

`result.pixels.fields.selected` partitions the selected buffers into
written pixels, retained picture pixels, zero seeds and the two kinds of
border. Only written and retained picture pixels enter `active_pixels`.
The reverse lookup counts displayed locations even when their producer
falls outside a `--frame` filter. In the example, byte `0x2300` supplies
16 retained pixels and zero new main or sub selections in frame 4.
The reader can make a second pass over the same pinned recording to
explain a retained first match. Keep the entire campaign available.

To exercise repeated changes, add `--field-cycle --frames 3600 --window 9`
to `--fields`. This generates its own cartridge and neutral movie. Repeat
with `--window 10 --compare "$first"` in a new directory. The probe
predicts every submitted buffer independently of the trace. The checks
cover Mesen's selected pixels. Hidden candidates, monitor deinterlacing
and physical console output remain outside this recording.

#### Compare and archive SNES PPU campaigns

The Emucap CLI reads completed recordings offline. Keep the original
cartridge and the trusted `manifest_chain_sha256` from each campaign
receipt separately. The chain covers ordered manifest digests. Local
directory names may change. Supply `--chain-sha256` on campaign lookups
to check that pin on every pass, including the optional second pass that
resolves all retained first hits together.

The shell examples use `jq` to read the saved receipts. Use the generated
field probe above to trace adjacent rows of frame 4. The first byte
supplied 16 pixels on row 312 in the preceding field. The second supplied
16 on row 313 in the current field.

```sh
cli=target/release/emucap
pin=$(jq -er .manifest_chain_sha256 "$run/seam/examples.json")
"$cli" lookup-snes-ppu-lineage-campaign "$run/seam/campaign.jsonl" \
  --rom "$run/sprite.sfc" --chain-sha256 "$pin" --frame 4 \
  --pixel-prg-offset 0x2300 --pixel-prg-offset 0x2302 --pixel 4,160,312
```

For a short comparison, use two new run directories under an existing
private directory `$out`. The two launches must share the same origin,
frame interval and complete port-zero input movie. These window sizes
give three common stops after frames 18, 36 and 40.
Both commands run headlessly. To compare against a GUI on a desktop host,
add `--display` to the second command. Add `--counter-callbacks` to either
run for a separate last-frame CPU and renderer check.

```sh
umask 077
cli=target/release/emucap
first="${out:?Set out to a private directory}/nine"
second="$out/six"
probe=_tests/live/mesen2/snes-ppu-lineage.py
python3 "$probe" --fields --field-cycle --frames 40 --window 9 --output "$first"
python3 "$probe" --fields --field-cycle --frames 40 --window 6 --output "$second" --compare "$first"
a=$(jq -er .manifest_chain_sha256 "$first/full.json")
b=$(jq -er .manifest_chain_sha256 "$second/full.json")
movie=$(jq -er .input_movie_sha256 "$first/full.json")
cart="$first/cycle.sfc"
"$cli" compare-snes-ppu-campaigns "$first/campaign.jsonl" "$second/campaign.jsonl" \
  --rom "$cart" --first-chain-sha256 "$a" --second-chain-sha256 "$b" \
  --movie-sha256 "$movie"
```

For a deliberate cartridge change, pass `--second-rom` with the exact
second image. Use `--copier-header` for the shared or first image and
`--second-copier-header` for a separate headered second image. Each
image must match its own recording. The reader checks every frame in both
streams, including frames after the first difference. Invalid evidence
fails the command without a partial report. A valid difference returns
success with `matches_on_shared_observations` set to false.

| Comparison field | What to inspect |
| --- | --- |
| `frames` | Count each different frame once. The first difference lists the observations that changed. |
| `native_rows`, `native_fences` | Separate the row stream from clocks, counters and memory mapping. |
| `pixel_records`, `submitted_output` | Check tile selection and submitted colors separately. For equal widths, `first_pixel` locates the first changed BGR555 sample in raster order if the first differing buffer has one. |
| `display_writers`, `fields` | Compare display writes and OAM, then the field handoff when both profiles include it. |
| `shared_halts` | Require the same state contract and memory ranges at shared stops. Check the first changed state key and memory byte there. An earlier change between stops may be invisible. |

These fields live under `comparison`. A zero `compared` count means the
observation was unavailable. Use the same observation profile on both
sides, or compare display and field profiles on their shared data.
Check `independent_launches`, `same_profile`, `same_media` and
`same_runtime_components` separately. Comparing a restored copy with
its source checks transport fidelity within one launch.

The reader verifies the packed lengths, hashes and exact decoded sizes
before comparing pixel and display writer records. Differences in zlib
encoding appear under `pixel_records.packed` and `display_writers.packed`.
When only the encoding differs, `matches_on_shared_observations` stays
true. For a change in decoded records or writer state, inspect
`first_difference` for the two decoded SHA-256 values and original
packed metadata.

Pack the first run and restore it to a new directory. Choose unused
names for the archive, receipt and restored campaign. The source stays
in place. On frame 37, `0x2302` still supplies row 299 from frame 36,
while `0x2300` supplies row 312 in frame 37.

```sh
"$cli" pack-snes-ppu-campaign "$first/campaign.jsonl" --rom "$cart" \
  --chain-sha256 "$a" --output "$out/first.tar.zst" > "$out/pack.json"
archive=$(jq -er .archive_sha256 "$out/pack.json")
"$cli" restore-snes-ppu-campaign "$out/first.tar.zst" --rom "$cart" \
  --chain-sha256 "$a" --archive-sha256 "$archive" --output "$out/restored"
"$cli" lookup-snes-ppu-lineage-campaign "$out/restored/campaign.jsonl" \
  --rom "$cart" --chain-sha256 "$a" --movie-sha256 "$movie" --frame 37 \
  --pixel-prg-offset 0x2300 --pixel-prg-offset 0x2302
```

The private tar.zst contains a canonical `campaign.jsonl` followed by
the original manifests and only their declared members in numbered
directories. It excludes the cartridge, launch homes, screenshots, logs
and separate analysis receipts. Recordings still contain private input
and memory data. Keep the archive private. The format permits up to
65,536 windows, an 8 MiB portable index and 64 GiB of expanded file data.
Allow space for the complete restored directory. Packing replays the
source and checks the compressed bytes before publishing the file.
Restoration checks the chain, every member and the optional archive
digest, then replays the staged campaign before publishing the directory.

##### Query a packed campaign directly

Use the same lookup or comparison command with a campaign archive in
place of `campaign.jsonl`. Keep the original cartridge and the trusted
manifest chain. Each compressed input requires its own chain. Add the
optional archive digest from the pack receipt to check the exact
compressed bytes. Supplying that digest for a plain index is an error.

```sh
"$cli" lookup-snes-ppu-lineage-campaign "$out/first.tar.zst" \
  --rom "$cart" --chain-sha256 "$a" --archive-sha256 "$archive" \
  --movie-sha256 "$movie" --frame 37 --pixel 37,160,299 \
  --pixel-prg-offset 0x2300 --pixel-prg-offset 0x2302
"$cli" compare-snes-ppu-campaigns "$out/first.tar.zst" "$second/campaign.jsonl" \
  --rom "$cart" --first-chain-sha256 "$a" --first-archive-sha256 "$archive" \
  --second-chain-sha256 "$b" --movie-sha256 "$movie"
```

Either or both inputs can be packed. Use `--second-archive-sha256` for
the second archive. The reader recognizes the zstd frame by its contents.
It returns the same JSON as the directory reader and writes no extracted
files. It decodes one recording window at a time per input. A frame
filter still requires a full sequential scan to verify the chain,
terminal observations and end of the archive. A retained pixel can
require a second scan of the same evidence.

#### Examples, gaps and campaigns

`reads` includes repeated uses. The native stream retains the first master
clock and location and the count per frame, reader and cell version.
The result separates direct ROM paths, WRAM paths, mixed words, partial
words and unknown bytes. `--require-wram` succeeds when at least one
selected read has a verified ROM path through WRAM for every consumed byte.
Inspect `unresolved_byte_reads` for unsupported writers, other sources and
bytes present at the opening fence. `--examples` accepts 0 through 16 per
reader. Pass a key from `unresolved_byte_reads` to `--example-gap` to show
the first reads missing at least one byte for that reason. Totals still
cover the full selection. Use this option with at least one example and
without a path requirement. Long paths keep the first step, the last 23
and a count of omitted steps. A renderer read alone cannot establish the final
composited pixel.

Use `--gap-sites` to find the instructions or transfers behind repeated
gaps. Each reader gets a `gap_sites` entry keyed by the same reasons as
`unresolved_byte_reads`. The first 16 distinct sites for each reason
appear in order of renderer use. The grouping key is the CPU's PC and
opcode, or the DMA channel and HDMA flag. Commits outside an instruction
use `non_instruction`. Missing history at the opening fence uses
`unobserved` with a null `first_step`.

Each site reports the first selected use, the first recorded step of
that byte's path when available, and the number of affected byte reads.
A word can contribute two byte reads, including two at the same site.
The sum of the site counts and `other_byte_reads` equals the reason's
total. Use the frame and byte offset in `first_use` to inspect a path.
`--examples` and `--example-gap` only affect the examples.

For a CPU STZ, the recorded writer establishes a constant zero without
a PRG data offset. `unresolved_byte_reads.store_zero` counts these bytes
individually. `reads_from_stz` counts reads whose **every** byte came
from STZ, including subsequent verified copies. These reads are a subset
of `neither_resolved` (or `unresolved` for Mode 7) in the ROM totals.
They never satisfy `--require-wram` or `--require-sram`. A later store from another source
replaces the STZ history even if it also writes zero.

For longer runs, use the same JSONL index structure as the WRAM campaign
above. Continue the same frozen launch with one block profile and no
intervening execution or host edits. Each member starts its movie at zero.
The campaign hashes the dense inputs after rebasing them to the first
member and checks `--movie-sha256` against that stream. It also checks
the native epoch, master clock, instruction, write, commit, sample and row
counters and host-write generation at each seam. Keep the ordered manifest
pins outside the mutable captures. The receipt includes their hash chain
and a native row digest for comparing different window sizes.

A terminal VRAM or CGRAM snapshot can establish the value of an untouched
byte before its first renderer use in a later window. Replay rejects a
change without a physical commit. Campaign-level `prior_snapshot_ppu`
counts reads with any such lane (`reads`), reads with every lane checked
(`whole_reads`) and the matched byte uses (`byte_reads`). These counts
cover the whole recording and can vary with the snapshot schedule.
A snapshot alone leaves the bytes under `ppu_before_window`. The power-on
profile counts earlier snapshot matches independently of the producer.
A snapshot taken after the first use cannot establish an earlier value.

The [live probe](../../_tests/live/mesen2/snes-ppu-lineage.py) exercises
these profiles with generated cartridges. Select `--accumulator`, `--stack`,
`--index-steps`, `--immediate`, `--sram`, `--alu`, `--indexed-alu`, `--power-on`,
`--pixels`, `--display-writers` or `--fields`. The pixel probe checks the frozen screenshot, same-color
priority swaps, sprite and background sources, color math, mosaic,
direct color, Mode 7, wide output and damaged recordings. It also
changes one bit of a tile's palette bank and regenerates the cartridge
checksum. The frozen images must differ at exactly the 64 predicted
coordinates when the tile wins and nowhere when it is hidden. The display
probe also compares a DMA upload with an equal-valued CPU rewrite and
follows the fixed color across consecutive HDMA lines. Add
`--callbacks` for a separate capture of individual renderer reads, including
the transition between two identical colors written by indirect HDMA.
Ordinary callbacks can stop at a later instruction boundary. With
`--window N` and a power-on, pixel, display writer or field profile, use
`--counter-callbacks` to stop at the same
frame boundary in an independent launch. This records the prefix in
indexed arithmetic windows and the last frame with CPU dispatches,
counter fences, cartridge reads and BG character, OBJ character and
palette callbacks.
It checks both master ticks and native dispatch counts, the read
multiplicities and first coordinates, every requested terminal snapshot
and the full PPU state. Keep the `callbacks/prefix.jsonl` index and its
referenced members together.

The dispatch counter advances before opcode service. The lineage `cpu`
field counts serviced opcode fetches. The comparison joins each recorded
arithmetic start to its dispatch by number, master tick, PC, opcode,
accumulator and flags. If an instruction started before the window,
its opcode must be visible in a native fetch row before the first new
dispatch to account for the opening difference. For an opcode without
an arithmetic start row, the cartridge callback must identify its bus
address, PC and opcode byte in the original image. The closing counts
must agree. A split without enough evidence fails the check.

The [projection test](../../_tests/live/mesen2/snes-ppu-projection.py)
compares two independent campaigns with matching partitions. Use
`--stack-base` with `--index-steps` to check that all earlier stack events
and terminal states agree. Use `--index-base` with `--immediate` to compare
the new operand evidence to the index stream. Use `--immediate-base` with
`--sram` to check the previous stream after removing save RAM commits,
restoring the earlier source classification and rebasing transfer references.
Use `--sram-base` with either arithmetic profile, or `--alu-base` with
`--indexed-alu`, to compare older rows, counters and snapshot members.
Pair `--power-base OLD` with `--pixels NEW` to compare every earlier row
and fence after excluding the added display data. This pair also supports
different window sizes and compares terminal members at every shared halt.
Pair `--pixel-base OLD` with `--display-writers NEW` to include the old
compressed pixel records. Use `--display-base OLD` to compare two display
campaigns including the OAM snapshots, writer records and OBJ links.
For progressive input, pair `--display-base OLD` with `--fields NEW`
to check the full display history across the profile change. Add
`--pixel FRAME,X,Y` for each point whose complete tile, register and
writer history must agree. The field owner is checked separately. Comparisons
from a display base also replay RAM writes in order up to each DMA
read. Its `transfer_sources` counts CPU stores by opcode and transfers by
source, destination and channel. `wram_cpu` identifies the last physical
writer. The stored value may still have an unresolved input.

The [sprite comparison](../../_tests/live/mesen2/snes-ppu-display-check.py)
checks a narrower case with two additional launches. Use an unheadered
cartridge and choose a neutral interval ending on the required screen.
The probe checks CPU dispatches, PRG fetches, device writes, transfers,
WRAM writes and OBJ reads. It requires a full 544-byte OAM transfer from
low WRAM, with the selected five bytes written by native STA dp,X or
STA (dp) within that interval. The selected OBJ must supply a color.

```sh
check_sprite() {
  python3 _tests/live/mesen2/snes-ppu-display-check.py \
    --rom "$cart" --campaign "$run" --first "$first" --frame "$frame" "$@"
}
check_sprite --record counter --output "$out/counter"
check_sprite --record wram --output "$out/wram"
check_sprite --counter "$out/counter" --wram "$out/wram" \
  --screen main --x "$x" --y "$y" --output "$out/verified.json"
```

For an indirect mode 1 HDMA transfer to `$212C` and `$212D`, the probe can
also check an earlier pair of LDA absolute,Y and STA direct page copies.
Read the frame of the last WRAM stores from each port's
`writer.source.path.steps`. Both stores must fall in one neutral frame.
Record two additional observations for that frame. The comparison checks
the PRG reads, the stored bytes, all intervening writes to either physical
offset and the channel that read them.

```sh
for observer in counter wram
do
  python3 _tests/live/mesen2/snes-ppu-display-check.py \
    --rom "$cart" --campaign "$run" --first "$copy_frame" --frame "$copy_frame" \
    --record "$observer" --output "$out/mask-$observer"
done
check_sprite --counter "$out/counter" --wram "$out/wram" \
  --mask-counter "$out/mask-counter" --mask-wram "$out/mask-wram" \
  --screen main --x "$x" --y "$y" --output "$out/verified-with-masks.json"
```

The [arithmetic comparison](../../_tests/live/mesen2/snes-ppu-alu-cpu.py)
checks selected PC ranges against separately recorded CPU instructions and
cartridge reads. With `--pixels CAMPAIGN --pixel FRAME,X,Y` it looks up
the exact CPU dispatches on the selected screen's map, character and
palette copy paths. Each byte service must match its native row and each
dispatch must agree with the executed instruction, effective addresses,
register state and cartridge reads. This check requires complete direct
copy histories using supported loads and stores. It rejects a computed
color, a truncated path or a screen that did not supply a color input.
The CLI's `dispatch_ordinal` is zero-based. A native row's CPU counter
already includes that dispatch. Add `--frame N` for adjacent context if
an instruction spans a frame boundary.

The [pre-write comparison](../../_tests/live/mesen2/snes-ppu-initial.py)
requires an idle first window and checks every pre-write renderer byte
against that window's snapshots. It independently generates the VRAM
and CGRAM fills for power-on and every pixel profile. For display
writers and fields it continues that sequence through the first OAM snapshot.
For pixels it also joins the frame
rows containing untouched bytes to the winning main and sub selections
and compares the counts before color math. Add `--indexed-base PATH` with
matching partitions to compare all old fence fields, native rows and
terminal members.
The `initial_lifetime` report lists half-open frame ranges with any
initial byte use and the next frame with renderer activity. For VRAM
and CGRAM it distinguishes sampled bytes still unwritten at the end of
the last such frame from bytes still unwritten when recording stops.
The generated power-on probe also rewrites only the high byte at `$ffff`
with its original value and checks the two origins independently.

The [VRAM DMA comparison](../../_tests/live/mesen2/snes-ppu-vram-dma.py)
replays a power-on, pixel or display campaign and records a separate manual transfer
from WRAM. Select one channel, a complete mode 1 transfer through
`$2118` and `$2119` and an inclusive last frame with a snapshot.
The source must increment and the destination bytes must be consecutive.
Other VRAM writes in the selected frames fail the comparison. The probe
joins each physical write to its source read, even across a frame or
window boundary. It checks the descriptor, bus accesses, port writes
and final VRAM against the second launch.

With `--pixel FRAME,X,Y` this probe checks every map and character byte of
the selected input against the same bus and port observations. The upload
interval may contain multiple mode 1 transfers from WRAM and ROM on the
selected channel, including transfers separated by writes to other ports.
Each transfer must increment through consecutive bytes. Their VRAM
ranges must be disjoint and the interval must end at a snapshot no later
than the selected pixel's frame. Both the CPU and VRAM comparisons use
the main screen by default. Use `--screen sub` or `--screen previous_main`
to follow a different color input.

```bash
python3 _tests/live/mesen2/snes-ppu-vram-dma.py --expected-build "$build" \
  --campaign "$campaign" --rom "$cart" --output "$out" \
  --first "$first" --last "$last" --channel "$channel"
```

The [SRAM comparison](../../_tests/live/mesen2/snes-ppu-sram-cpu.py)
checks selected CPU copies against fresh instruction and cartridge
callbacks. Select the adjacent frame when a transfer crosses a boundary.
Use `--require-all` when all SRAM rows in the campaign should be covered.
The [palette probe](../../_tests/live/mesen2/snes-ppu-sram-palette.py)
compares the four bus services of a manual DMA upload with every lookup
of the selected word in one frame. With `--alu CAMPAIGN --frame N --address OFFSET`
it requires a computed word staged in adjacent WRAM bytes and a single
consumed version at the selected CGRAM byte offset. For a pixel campaign
add `--pixel N,X,Y` to require that exact version among the pixel's color
inputs. For any single uploaded version, including a direct copy, use
`--pixels CAMPAIGN --pixel N,X,Y --address OFFSET`. The probe checks
the lookup location and first uses of any tiled BG character words
in an independent callback run, then compares the frozen screenshot
with the replayed output.
With `--sram CAMPAIGN`
it follows the first verified SRAM word through repeated uploads. This
mode requires a wide CPU copy between WRAM pairs. Add `--require-all` to
check that one word accounts for every renderer read that touched SRAM.
The [mapping probe](../../_tests/live/mesen2/snes-ppu-sram-maps.py)
builds its own cartridges, including a 2 KiB mirror and a 256 KiB chip.
Add `--power-on` to exercise the corresponding RAM fill intervals.

The [operand comparison](../../_tests/live/mesen2/snes-ppu-operands.py)
captures independent CPU and cartridge callbacks for each `--frame`.
Choose frames with complete cartridge LDA instructions and the following
dispatch in the same frame. The [NMI comparison](../../_tests/live/mesen2/snes-ppu-nmi.py)
observes interrupted stores with independent instruction and interrupt
callbacks. The [palette comparison](../../_tests/live/mesen2/snes-ppu-index.py)
checks wide copies against CPU callbacks, including X and Y after each
index step. Pass `--palette FRAME OFFSET` once per selected CGRAM word.
Keep movies, bundles, ROMs and query results in a private directory.

### GBA Game Pak opcode lookup

`emucap lookup-gba-gamepak-fetch CAPTURE --manifest-sha256 DIGEST --rom RAW.gba --address 0x08000300`
compares the ARM7 execute-stage opcode from a fenced `gba_arm7tdmi_dispatch` window with the
launch ROM's SHA-256-bound bytes. The receipt counts all dispatches and gives the first and
last observed ARM and Thumb matches, differences and unmapped executions at the selected PC.
The three wait-state regions share a 32 MiB window. For a 1 MiB image whose game code begins
with F, Mesen repeats the image four times. The reader withholds file offsets for possible
GPIO or EEPROM reads, out-of-range words and execution outside Game Pak ROM. A byte match
describes the original image at that coordinate. RAM writer history requires independent
bus observations. [Generated ARM/Thumb and retail witness](../../_tests/live/mesen2/gba-gamepak-fetch.py)

### Game Gear and Master System Z80 cartridge decode

The 0059 host supports the GG and SMS cartridge models advertised by `gamegear`. After obtaining a parked native frame boundary, request `next_frame_boundary` with `frame_boundary`, `sms_program_read_block`, `sms_program_read_fence` and `frame_completed`. The four-class interval excludes input plans, filters and external saves. Select a primary opcode ordinal from that interval.

```sh
emucap verify-sms-cartridge-decode "$bundle" --manifest-sha256 "$digest" --rom "$media" --ordinal "$ordinal"
```

Each native row binds the serviced address and byte to the CPU cycle, master clock, primary opcode ordinal, mapper backing and program-read ordinal. Mesen reports the first M1 as `ExecOpCode`. Its later prefix opcodes, displacement and immediate reads are tagged `ExecOperand`. The owner is the latest primary M1. The two frame counts satisfy `read_end − read_start = rows` and `opcode_end − opcode_start = primary M1 rows`. The closing fence seals the raw 40-byte rows with SHA-256. ROM offsets include any copier header in the supplied filename's bytes. Executable RAM, BIOS, padding and open-bus sources remain identifiable in the stream.

The reader requires a documented Z80 encoding wholly present in the selected window and served by the cartridge. It checks bytes against the original file and computes static control flow at the observed PC. The successor field identifies the next primary M1 when available. Earlier 0057 opcode-only captures support complete single-byte encodings. Individual internal or externally clocked hardware cycles beyond Mesen's reported clocks are outside this measurement.

### Game Boy execution from work RAM

On standalone GB/GBC hosts with patch 0060, use the public `debug` operation
`gb_wram_writer` at a frozen CPU boundary. Start with
`{"action":"start","capacity":16000}`, advance the guest to a breakpoint, then
pass `{"action":"lookup","address":49408}` to query execution at `$C100`.
A lookup closes the interval. Use `{"action":"cancel"}` to discard it.

The result contains the opening and closing native counts, the number of
matches with and without an observed write, and up to 512 examples. For each
matching opcode the reader tracks the physical byte supplied to the decoder,
including echo aliases and CGB bank changes. A CPU instruction's writer includes
the actual preceding dispatch observed in the same interval. Rewriting a byte
with its existing value creates a distinct commit. Interrupt stack writes can
appear without an instruction owner. A write already present in an external
save has unknown origin until a new commit is observed after load. Loading a
state during capture or exceeding capacity invalidates the interval. Debugger
writes cancel it. The result applies to the selected live interval.

On patch 0061, `debug.record_window` can preserve the same native rows. Request
`frame_boundary`, `gb_wram_bus_block`, `gb_wram_writer_fence` and
`frame_completed` at `launch_first_instruction` or `next_frame_boundary`.
Each field includes the native SHA-256 of that field's records and independently
sampled CPU-fetch and WRAM-write counters. The reader checks the clock epoch,
physical bank ranges and the value of every fetch with an observed writer.

```sh
emucap lookup-gb-wram-writer BUNDLE --manifest-sha256 SHA --address 0xc100
emucap lookup-gb-wram-writer-campaign INDEX.jsonl --address 0xc100
```

A campaign index starts with a scope line containing `origin`, `f_start` and
exclusive `f_end`, then one `bundle_path` and `manifest_sha256` object per
window. It carries the last write to each physical byte across contiguous native
frame fences in the same launch and epoch. A managed debugger memory write
between windows invalidates the join, including a same-value write. Starting a
new index after loading an external save leaves inherited writers unknown.
No save-start identity is asserted by this four-class profile. The native digest
detects changes relative to the trusted producer's fence. An archive and digest
both supplied by an untrusted third party do not authenticate their creator.

### NES internal RAM opcode writers

On a frozen NROM guest with standard 2 KiB internal RAM and cheats disabled,
debug operation `nes_wram_writer` accepts
`{"action":"start","address":512,"capacity":64}`.
Advance the guest and call `{"action":"finish"}`. The address can be any CPU
alias from `$0000` through `$1FFF`. The observer compares the physical byte
at `address & $07FF` and retains the virtual address of every matching access.
The capacity covers 1–4,096 combined commits and serviced opcode reads.

A matching fetch reports the most recent observed internal RAM write, including
the address, value, native master tick and the executing RP2A03 PC, opcode and
ordinal for instruction-owned writes. Same-value writes replace the previous
owner. The first fetch in a new interval can have an unknown writer, including
after restoring a state containing the opcode. An interrupt-service stack write
outside the instruction body has actor `cpu_other`. OAM/DMC source reads do
not count as opcode fetches. A debugger write, restore or overflow invalidates
the open observation. This is a live one-byte lookup. A new observation starts
with an empty write history.

### Replay GBA and NES RAM writer history offline

Rebuild the pinned Mesen host, restart the Control MCP
and launch with `start_frozen=true`. The live operations `gba_ewram_writer`
and `nes_wram_writer` still work on older hosts that support them. For a
recording, check `status.recording_capability.event_classes` and request all
four classes for one system with `debug.record_window`.

| Guest | Classes between `frame_boundary` and `frame_completed` | Query address |
|---|---|---|
| GBA cartridge | `gba_ewram_bus_block`, `gba_ewram_writer_fence` | An aligned four-byte word in `0x02000000` through `0x02fffffc` |
| NES iNES mapper 0, 2 KiB internal RAM | `nes_wram_bus_block`, `nes_wram_writer_fence` | A byte in `0x0000` through `0x1fff` |

Disable cheats. Use `launch_first_instruction` at the untouched launch halt,
then `next_frame_boundary` for each continuation. A new history may also
start at `next_frame_boundary`. Start with one frame. The GBA profile logs every
CPU dispatch and serviced EWRAM code read, including discarded reads. The native
limits per frame are 400,000 rows for GBA and 100,000 for NES. Recording
transport limits also apply. Keep warmup at zero and omit input movies, poll
replay, start and stop conditions, filters, and save-start options.

For example, pass this object as the GBA `record_window` arguments, using a
writable directory under the configured export root.

```json
{
  "origin": "launch_first_instruction",
  "frames": 1,
  "limits": {"max_host_ms": 120000},
  "event_classes": ["frame_boundary", "gba_ewram_bus_block", "gba_ewram_writer_fence", "frame_completed"],
  "output_root": "/path/to/exports/captures"
}
```

Keep the `manifest_sha256` from each trusted recording receipt. The lookup
accepts a published directory or the output of `pack-recording` with the
same manifest pin. It reads one window at a time without extracting archives.
The GB/GBC and SNES WRAM writer readers accept these two forms as well.

```sh
emucap pack-recording GBA_BUNDLE --manifest-sha256 SHA --output first.tar.zst
emucap lookup-gba-ewram-writer first.tar.zst --manifest-sha256 SHA --address 0x02000100
emucap lookup-nes-wram-writer NES_BUNDLE --manifest-sha256 SHA --address 0x0200
emucap lookup-gba-ewram-writer-campaign gba.jsonl --address 0x02040100 --from-ordinal 0
emucap lookup-nes-wram-writer-campaign nes.jsonl --address 0x1a00 --from-ordinal 0
```

Use one JSONL index per launch and system. Replace each placeholder with
the matching digest. Paths are relative to the index directory or absolute.
The final frame number is exclusive.

```jsonl
{"origin":"launch_first_instruction","f_start":0,"f_end":2}
{"bundle_path":"first.tar.zst","manifest_sha256":"FIRST_SHA"}
{"bundle_path":"second","manifest_sha256":"SECOND_SHA"}
```

The reader checks complete frozen windows, the member and native row hashes,
build and content identity, and the frame and native counter boundaries.
An intervening debugger write breaks continuity even when it stores the same
value. Start a new index after a restore. Bytes with no observed writer have
unknown origin. These profiles do not attest to a particular starting save.
A digest supplied with an untrusted recording cannot authenticate its source.

- **GBA** — `executions[].service.bytes[].writer` identifies the commit visible
  when the pipeline read the instruction. Later stores may change memory
  before execution. Queries fold 256 KiB mirrors and include both Thumb
  halfwords. CPU commits carry the observed instruction. DMA commits carry the
  channel, source tick and read address or retained latch. A slot fetched
  before the first window has a null service and `fetched_before_interval`
  set to true. Results count known and unknown bytes over all executions and
  retain up to 128 examples.
- **NES** — `matches[].last_write` follows all four aliases of a physical
  byte while preserving the original bus addresses. Only serviced opcode
  reads count as fetches. `known` and `unknown` count all hits, with up to
  512 examples. A CPU store whose owning instruction started before the
  interval can have a null `dispatch` on either system.

Add `--from-ordinal 0` to a single-window or campaign lookup to page through
the examples. Pass `page.next_ordinal` to `--from-ordinal` for the next page.
A null cursor means the last page. The ordinal is the inclusive native CPU
dispatch or opcode fetch number, independent of the block sequence and clock.
`page.skipped` counts matches before that ordinal. The reader still verifies
the whole interval, so totals and the campaign hash stay fixed. Earlier rows
can supply the writer for a later page. The omitted count covers every match
outside the returned page.

The [headless test](../../_tests/live/mesen2/ram-writer-archive.py) generates
its own guests. Run it once with `--system gba` and once with `--system nes`,
each with a fresh private `--output` directory. The GBA fixture requires
`clang` with ARM support and `ld.lld`.
