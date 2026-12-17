# emucap — MAME PC-98 adapter

The supported path uses a repository-local MAME Lua plugin (`emucap_gdbstub`)
plus the Rust `emucap-mame-pc98-bridge`. The plugin exposes the GDB remote
protocol operations needed by the bridge to reuse the common emucap TCP
protocol. Launch flags, runtime directories, debugger protocol, and required
MAME fixes are adapter-owned rather than inherited from a user's global
MAME/RetroArch setup. `build.sh`
fetches a pinned MAME release into `work/mame-src`, applies `patches/*.patch`,
and writes `work/mame` as a safe headless wrapper.  The raw executable is linked
as `work/mame.raw` only for explicit diagnostics.  `launch.sh` prefers
`work/mame` only when it is an executable regular file; a stale source directory
at that path is ignored with a warning. Every selected binary, including an override or global
installation, must provide the maintained bounded-control bindings from patch 0016. The plugin
reports a rebuild error before opening its endpoint when these bindings are missing.

## Backend and compatibility

- The pinned MAME 0.289 source target exposes PC-98 drivers: `pc9801`,
  `pc9801vm`, `pc9821`, `pc9821ap2`.
- `pc9821` and `pc9821ap2` accept `.d88`, `.hdm`, and `.hdi` media.
- `pc9821` is the closest match for existing RetroArch-style BIOS names
  (`itf.rom`, `bios.rom`, `font.rom`, sound ROM), but MAME still requires a
  complete MAME romset with additional board ROMs.  The existing RetroArch BIOS
  files are not enough for a clean MAME boot.
- DOSBox-X can start `machine=pc98` in SDL dummy mode, but its CLI process did
  not honor `-time-limit` in the tested boot command, so it is not a good first
  emucap control surface.
- Stock MAME's built-in C++ `-debugger gdbstub` is not the PC-98 control
  surface. The unpatched binary exits with `gdbstub: cpuname i386sx not found
  in gdb stub descriptions`; the built-in stub's packet limit also prevents a
  complete register restore. The repository-local Lua plugin owns the supported
  control path.
- The supported MCP control surface runs through `pc9801rs`; the live method set
  is listed under Supported methods below.
- MAME's native `machine:load()`/debugger `stateload` path does not restore RAM
  in the headless debugger setup, so the bridge implements emucap-owned PC-98
  state bundles instead.

The maintained MAME 0.289 subset builds pass selected macOS and Linux ARM64 checks for
memory batching, pacing, input and repeated restored-PC/breakpoint behavior. Linux also
passes Arle opening restore after live data-disk replacement and a 20-frame Enter `tap`.
Broader game/media checks, Windows and Linux x86-64 remain open.

## Read-only media

The native image loader tries read/write access first and then read-only access for readable
media. Both a permission denial and a read-only filesystem trigger that fallback. Writable
media retain normal guest writes; a write-protected mount stays write-protected. Creation,
write-only devices and unrelated I/O failures retain their native failure results.

`_tests/native/mame-media-open.py --source <patched-mame-source>` checks this retry boundary.

## State-bundle lifecycle

The frozen bridge owns guest execution. Native MAME hooks own device serialization callbacks;
Lua owns save-item enumeration and bytes. `load_state` and `probe` share the same restoration
sequence: write available device items, write memory regions, then run postload **only if at least one
device item was restored**, before restoring CPU registers or executing a probe. A memory/register
bundle does not restore devices and reports `postload.status="skipped"`; running their callbacks
would apply unrelated, possibly stale serialization buffers to current devices.

Before enumerating save items, the maintained host dispatches presave to refresh device buffers
(such as palette pens). Empty arrays are valid entries: do not read them, retain subsequent native
item indices, and stop only at MAME's invalid-item sentinel. Read/length/write failures abort the
save; the bridge publishes its staged bundle only on success. Hosts without `prepare_state_save`
must be rebuilt; saving must not silently fall back to stale buffers.

These bundles remain `best_effort_lua_item_write`, not atomic native machine snapshots or guaranteed
deterministic replay. Existing unsupported item widths remain counted as skipped; media topology
and bytes remain caller-owned. An error after device/memory mutation does not imply rollback.
Old truncated saves cannot recover omitted bytes, and old saves cannot prove that presave buffers
were fresh. This correction does not promote those artifacts or expand cross-generation guarantees.

The behavior tests are `_tests/adapters/pc98/state_items_test.lua` and the PC-98 bridge Rust tests.
They cover enumeration, presave freshness, memory-only admission, shared load/probe lifecycle,
and failure termination. A passing mock test is not proof of a game's post-restore screen.

## What the user must provide

The agent runs the build and launch itself (`build.sh`, then `launch.sh`).  Two
inputs are user-supplied — the agent should name the exact path, walk the user
through providing each, and confirm before launching.

1. **MAME machine romset (required).**  The PC-98 board ROMs are copyrighted, are
   not shipped in this repo, and must not be committed.  MAME needs the *complete*
   romset for the machine — every board ROM, each under MAME's exact filename —
   not a RetroArch/NP2Kai-style `bios.rom` + `font.rom` + `itf.rom` set.  Those
   RetroArch-style names alone are NOT enough for a MAME boot.
   - Rompath: the launcher defaults to `~/mame/roms` (override with
     `MAME_ROMPATH=/path/to/mame-roms`).
   - The machine's romset goes in its own driver-named folder under the rompath.
     For the `pc9801rs` machine that is `<rompath>/pc9801rs/` (by default
     `~/mame/roms/pc9801rs/`).  MAME resolves romsets by driver name, not by
     nearby folder labels, so the folder must be named for the machine.
   - The exact required filenames and checksums come from MAME — see the BIOS
     note below (`-listroms`).  If the romset is missing or incomplete, MAME
     refuses to start the machine: instead of booting it prints the missing ROM
     filenames, which tells the user exactly what is still needed.

2. **PC-98 disk image (required).**  The game or OS disk to run.  The agent passes
   its path to `launch.sh`.  The file extension decides how it mounts: a `.hdi`
   image loads as a hard disk; other extensions (`.hdm`, `.d88`) load as a floppy.
   The user supplies this file; it is not in the repo.

### OS reality

Selected macOS and Linux ARM64 paths have runtime evidence. Building the repo-local MAME with
`build.sh` is slow and disk-heavy because it fetches and compiles a pinned MAME source tree.
The final maintained patch stack still needs consolidated runtime requalification; Windows and
Linux x86-64 qualification remains pending.

## Launch

For source-owned PC-98 work, build the repo-local MAME first:

```sh
adapters/mame-pc98/build.sh
```

The build output is exposed through a safe wrapper:

```text
adapters/mame-pc98/work/mame
```

The extracted source tree lives separately:

```text
adapters/mame-pc98/work/mame-src
```

The raw built executable is also linked for explicit diagnostics:

```text
adapters/mame-pc98/work/mame.raw
```

`launch.sh` automatically uses that binary before looking for `mame` on
`PATH`.  If an older checkout has `work/mame` as a directory, `launch.sh`
ignores it and `build.sh` removes it before writing the wrapper.  Put
emulator-source changes under `adapters/mame-pc98/patches/` as normal
`patch -p1` files; they are applied in sorted order on each clean source
extract. An installed binary selected through `PATH` must supply the same required native hooks.

Set `MAME_WORK=/path/to/build-dir` only to an empty directory or a directory
previously created by `build.sh`.  The script refuses non-empty custom work
directories unless they carry its ownership marker, so a mistaken path such as
the user's home directory is not cleaned as a build cache.

First call emucap MCP `bootstrap` and use its `listening_port` plus
`runtime_paths`. If the content path is known, call `launch_plan(content_path,
system="pc98")`; it returns preferred MCP `launch` tool args plus legacy fallback
argv for the current port. Prefer `launch_plan.preferred_launcher` over searching
the filesystem; `runtime_paths` also includes the repo root, build path, wrapper
paths, token file, and legacy command templates. Calling `status` first is still
valid, but `bootstrap` is the intended first tool when an agent does not know
what to launch yet. If content or system is unknown, ask the question returned
by `bootstrap.question_to_user_if_content_unknown`; do not infer a launch
command from `status` command templates alone.

If an agent cannot see `bootstrap`/`launch_plan`, or `status` does not include
`runtime_paths`, it is talking to an older `emucap-mcp` release.  Rebuild
`target/release/emucap-mcp` and reconnect the MCP server before attempting a
PC-98 launch.  The path-collision regression is fixed on
`main`; a current launcher ignores stale `work/mame` directories and only uses
`work/mame` when it is an executable regular file.

```sh
MAME_ROMPATH=/path/to/mame-roms \
adapters/mame-pc98/launch.sh "/path/to/system.hdm" <listening_port> pc98-session pc9821
```

The MAME romset is user-supplied — see "What the user must provide" above.  MAME
resolves each machine's romset by driver name, under the rompath in a folder
named for the machine:

```text
<rompath>/<mame-driver-name>/     # e.g. <rompath>/pc9801rs/ for the pc9801rs machine
```

The default rompath is an existing `~/mame/roms` or `%USERPROFILE%/mame/roms`
(override with `MAME_ROMPATH`).  You can point MAME at an existing local set
with a symlink named for the driver:

```text
<rompath>/pc9801rs -> <your-local-romset>
```

The launcher uses `~/mame/roms` or `%USERPROFILE%/mame/roms` as the default
rompath when either directory exists.  Otherwise it creates an emucap-owned
empty rompath under the per-OS data root. Managed launch writes MAME runtime state, pidfiles and
logs in the launch-generation capsule so probe runs do not create `cfg/`, `nvram/`, or `snap/` in
the repo. The legacy shell fallback keeps its pidfile, log and writable home in its own port-scoped
directory unless `EMUCAP_LOG` or `MAME_HOME` overrides it.
It ignores the user's global `mame.ini` by default and forces
`SDL_VIDEODRIVER=dummy`, `-video none`, `-window`, and `-nomaximize` in
headless mode; this prevents saved fullscreen/window settings from opening a
visible MAME window during agent-run probes.  Visible mode is blocked unless it
is explicit.  The MCP `launch` tool accepts `display: true` and authorizes the
safe wrapper automatically.  For the legacy shell launcher, use both
`MAME_HEADLESS=0` and `MAME_ALLOW_VISIBLE=1` only when a window is intentional.
Visible launches use MAME's real video and keyboard providers and request a
windowed, non-maximized window.

Host audio is also off by default and is independent of display visibility. Use
`launch(..., sound:true)` with either display mode. The launcher leaves MAME's
audio provider on `auto`, so each supported host selects its own available
backend instead of inheriting a macOS-specific provider name. For the legacy
shell path, set `MAME_SOUND=1`. This controls host audio output only.

The MCP launcher separately accepts optional
`pc98_sound_board:"pc9801_26"` or
`pc98_sound_board:"pc9801_86"`. Omission keeps C-bus slot 0 empty. Selecting a
board installs that emulated device but does not enable host output, so audible
sound normally requires both `sound:true` and `pc98_sound_board`. The matching
MAME `pc9801_26.zip` or `pc9801_86.zip` ROM set must be available on the MAME
rompath; emucap does not distribute or copy it. The pinned MAME 0.289 source also lists the
PC-9801-118, but its board ROM is undumped in the pinned source, so emucap does
not advertise it as a supported choice.

Do not run raw MAME directly for PC-98 probes.  If a direct diagnostic command
is needed, use `adapters/mame-pc98/work/mame` or
`EMUCAP_MAME_RAW_BIN=/path/to/mame adapters/mame-pc98/mame-headless.sh ...`.
Those paths append the headless options after caller arguments, so even saved
fullscreen options in a local MAME configuration cannot steal focus.  Running
`work/mame.raw` or a system `mame` directly is only allowed with
`MAME_ALLOW_VISIBLE=1` when a visible window is intentional.

The current local `pc9801rs` set is enough for a headless boot when the default
`pc9801_26` sound card is disabled.  `launch.sh` now applies that default for
`pc9801rs` when `MAME_CBUS0` is not set, so the normal command is:

```sh
adapters/mame-pc98/launch.sh "/path/to/system.hdm" <listening_port> pc98-session pc9801rs
```

For MCP launches, use `pc98_sound_board` rather than an environment variable.
The legacy shell path retains `MAME_CBUS0=<slot>` as an escape hatch when the
matching sound-card ROMs are present. An explicit MCP argument takes precedence
over a server-process `MAME_CBUS0` value.

Optional:

```sh
MAME_FLOP2="/path/to/sampling.hdm" \
MAME_GDB_PORT=3264 \
MAME_HEADLESS=1 \
MAME_SOUND=1 \
MAME_HOME=/path/to/custom-mame-home \
EMUCAP_LOG=/path/to/custom.log \
adapters/mame-pc98/launch.sh "/path/to/system.hdm" <listening_port>
```

`pc9801rs` exposes live media devices such as `flop1` and `flop2` in
`status.media_devices`. For a mid-game disk prompt, call `pause`, then
`change_media({device:"flop1", path:"/absolute/disk2.hdm"})`, verify the returned
readback, and call `resume`. Use `eject:true` instead of `path` to eject. The
bridge rejects a running guest and reset-on-load devices, validates an optional
`expected_sha1`, and attempts to restore the previous image after a failed load.

For HDI media, MCP connection only proves that MAME and the bridge reached a
PC-98 machine.  If the HDD controller ROMs or boot path are missing, the machine
can connect and still land at N88-BASIC instead of DOS/game code; confirm with a
screenshot, TVRAM, or game-visible memory before treating an HDI smoke as a game
boot.

The launcher starts:

1. MAME with `-debug -debugger none` and repo-local Lua plugin
   `emucap_gdbstub`.
2. The installed `emucap-mame-pc98-bridge` Rust binary, which connects to
   MAME's GDB port and then to emucap's TCP listener.

The Python bridge is not part of the installed runtime. A missing Rust bridge
fails launch explicitly instead of switching implementations.

It refuses to launch if the emucap listener is missing or if the port already
has an established emulator/bridge connection after cleaning its own pidfiles.

## Supported methods

This is the adapter wire surface. The Control MCP publishes both stepping paths as
`step(count, unit)` and keeps `step_instructions` internal for adapter compatibility.

- `status`
- `read_memory`
- `write_memory`
- `find_pattern`
- `dump_memory`
- `screenshot`
- `get_rom_info`
- `save_state`
- `load_state`
- `probe`
- `set_input`
- `press_buttons`
- `move_pointer` (only when the pinned relative-input patch is present)
- `get_state`
- `pause`
- `resume`
- `step`
- `step_instructions`
- `run_frames`
- `disassemble`
- `set_breakpoint`
- `watch_register`
- `clear_breakpoint`
- `list_breakpoints`
- `clear_all_breakpoints`
- `set_trace`
- `get_trace`
- `call_stack`
- `reset`
- `break_on_reset`
- `poll_events`

Memory types:

| memory_type | Base |
| --- | ---: |
| `physical`, `cpu`, `ram` | `0x00000` |
| `tvram` | `0xA0000` |
| `gvram_b` | `0xA8000` |
| `gvram_r` | `0xB0000` |
| `gvram_g` | `0xB8000` |
| `gvram_i` | `0xE0000` |

`dump_memory` writes `ram.bin`, `tvram.bin`, `gvram_b.bin`, `gvram_r.bin`,
`gvram_g.bin`, `gvram_i.bin`, `regions.json`, and the MCP-side `state.json`.
The result can be used with `emucap diff`.

`screenshot` uses the MAME Lua screen snapshot API and works in the default
headless `-video none` launcher mode.

`get_rom_info` hashes the disk image passed to `launch.sh` through
`EMUCAP_CONTENT` and returns `name`, absolute `path`, `sha1`, `size`, and
`media_type`.  For PC-98 this identifies the mounted HDI/HDM/D88 image rather
than a cartridge ROM; regression ROM checks use the same `sha1` field.

`save_state`/`load_state` use an emucap-specific zip bundle with format
`emucap-mame-pc98-state-v2`, not MAME's native `.sta` format.  The bundle stores
the i386 register packet, RAM, TVRAM, GVRAM regions, MAME save-manager items
exposed through Lua, and the last raster image actually presented by MAME;
legacy bundles remain readable. Register packets are validated before restoration.
A legacy v1 bundle without registers loads with `post_restore_instruction_exact=false`;
`probe` requires a complete register packet. A register readback mismatch fails the load.
Loading restores save-manager items first, writes the memory regions back, and
finishes MAME's post-load callbacks before restoring the saved presented raster,
then restores registers through the Lua bridge's `regload` command.  Before
reporting success it rediscovers MAME input fields, reapplies any persistent
input hold to the new field handles, and verifies a frozen backend round trip.
Restoring
the raster does not run a frame or otherwise advance guest time, so an immediate
`screenshot` observes the image saved at that boundary instead of a stale or
newly cleared render buffer.  Older bundles without a captured raster still load,
but report `visual_refresh.status=unavailable`.  This is useful
for memory-surface inspection and includes the registered MAME device items.
After `regload`, the Lua plugin keeps servicing the GDB socket while the
debugger is stopped, so MCP `read_memory` and `get_state` observe the restored
instruction slot before it executes.  This is deterministic replay at the MCP
surface only when the caller keeps the mounted media topology and bytes
unchanged; the bundle does not contain or identify those external media.  It is
still not a native C++ MAME machine-state load.
`load_state` returns `restore_strategy`, `post_restore_instruction_exact`,
`control_health`, `media_boundary`, `visual_refresh` (including
`frames_advanced=0`), and
the observed post-load `observed_pc`/`observed_eip`/`observed_cs` fields.  The
adapter reports `state_restore.deterministic_replay=false` with a
`deterministic_replay_precondition`,
`state_restore.hidden_device_state=true`, and
`state_restore.post_restore_instruction_exact=true` from `hello`, `status`,
`save_state`, and `load_state`, while also reporting
`native_atomic_machine_state_load=false`.  Tools that edit a state bundle's RAM
or CPU register packet must discard the stale `saveitems/` payload unless they
can update those MAME-internal items consistently.

`probe` is supported for PC-98 state bundles.  It stops MAME, restores any
bundled save-manager items, writes the bundle's memory regions, applies the
register packet inside one Lua bridge command, then advances frames and reads
the target memory before returning to MCP.  This closes the old load/read
network gap for repeated frame-boundary predicates, but it does not make
`load_state` use MAME's native `.sta` machinery.

The repository's public development tests include an atomic-restore fixture
generator at `_tests/adapters/pc98/make_atomic_restore_sled.py`. It is a
validation aid, not an installed runtime dependency. The workflow is:

```sh
# 1. In MCP, save a PC-98 state bundle while frozen:
#    save_state("/tmp/pc98_base.state.zip")
_tests/adapters/pc98/make_atomic_restore_sled.py \
  /tmp/pc98_base.state.zip /tmp/pc98_atomic_restore_sled.state.zip
# 2. In MCP, load the generated state and immediately read RAM 0x9000:
#    load_state("/tmp/pc98_atomic_restore_sled.state.zip")
#    read_memory("ram", 0x9000, 1)
```

An exact post-load restore returns `00` and leaves EIP at `0x8000` until the
caller explicitly steps or resumes; `step(count=1, unit="instructions")` then advances the
counter and EIP.  The Lua/GDB bridge passes this gate: `load_state` reports
`post_restore_instruction_exact=true` and `restore_strategy=lua_register_load_hold`.
A future C++ hook can replace this Lua/GDB hold with a native MAME machine-state
load, but it is not required for MCP-level exact post-load observation or
savestate-based regression.

For regression, savestate cases use PC-98 `probe` for memory predicates, and
`input_replay` cases may start from either `reset` or a deterministic
`load_state` bundle.  Reset-start input replay still avoids state-bundle
identity concerns: MCP replays frozen keyboard input with `set_input` plus frame
`step`, clears transient breakpoints, and reads the predicate target.

`set_input` and `press_buttons` use MAME I/O port field overrides for the
PC-98 keyboard and mouse buttons.  Canonical key names include `enter`, `esc`, `space`, directions,
`backspace`, `tab`, `del`, `ins`, `home`, `help`, `stop`, `copy`, `shift`,
`ctrl`, `f1`..`f10`, `vf1`..`vf5`, letters `a`..`z`, and digits `0`..`9`.
The numeric keypad is a separate device surface: use `kp0`..`kp9`. The aliases
`numpadN`, `kp_N`, and MAME's display spelling `N (pad)` resolve to the same
canonical keypad input without changing ordinary digit keys.
Aliases include `start`/`return` -> `enter`, `escape` -> `esc`, and `select` ->
`space`. Mouse buttons are `mouse_left`, `mouse_right`, and `mouse_middle`.
`press_buttons(["enter"], frames=8)` was verified to advance the
N88-BASIC boot prompt, and `press_buttons(["l"], frames=6)` typed `l` at the
prompt.  `tap(["enter"], press_frames=2, after_frames=10)` was verified to
advance from the boot prompt while returning to frozen state, and
four sequential `tap` calls for `l`, `i`, `s`, and `t` typed `list`.

The pinned MAME patch adds relative analog deltas to MAME's existing mouse
accumulator. It does not use a persistent analog override, so a completed MCP
move does not lock out a visible launch's native mouse. The adapter advertises
`move_pointer` only when that host API and both PC-98 mouse axes are present.
Managed launch also enables MAME's mouse device explicitly. Headless
launch keeps the host provider disabled while accepting injected deltas; visible
launch keeps native mouse input available. PC-98 motion is signed and relative,
with each `dx` and `dy` limited
to -127..127 and a maximum 120-frame movement window. Split larger travel into
acknowledged moves. Absolute coordinates and wheel input are not advertised
because the PC-98 mouse port does not provide those controls.

At the Control MCP surface, call `pointer(operation="describe")` and use
the returned capability revision. A capable session exposes `move_pointer`,
`click_pointer`, and `drag_pointer`: a movement delta enters MAME's device state
before an exact frame advance, while the visible cursor follows the guest's own
mouse poll. Increase movement frames when a later screenshot or click must see
that update. Clicks use left/right/middle buttons, and drags hold the selected
button only during movement. All three return frozen; click and drag also
guarantee an explicit button release or report cleanup failure.

`status`, `step(frames=N)`, and `run_frames(N)` include the MAME screen frame
counter as `frame` when a screen is available.  `step(frames=N)` is a
deterministic frame-step implemented by the Lua plugin: it runs MAME until the
screen frame counter reaches the target, then returns to debugger stop.
`step(count=N, unit="instructions")` uses the GDB single-instruction path for
CPU-level narrowing.  `run_frames(N)` waits for N
frames and leaves the emulator running.  With frame-step available, MCP
repeated `tap` calls can drive PC-98 keyboard input from a frozen state without
relying on host keyboard focus.

`set_breakpoint` supports `exec`, `read`, `write`, and `access` (read+write).  The Lua plugin uses MAME
debugger console commands (`bpset`, `wp`, `bpclear`, `wpclear`) rather than the
Lua `cpu.debug:bpset()` API, because direct `bpset()` crashes the tested
`pc9801rs` build.  For read/write watchpoints, `memory_type` offsets are mapped
through the PC-98 memory table, so `memory_type="tvram", start=0` watches
physical `0xA0000`.  `breakpoint_hit` events include the emucap breakpoint id,
the hit address, hit-time i386 registers, and any requested `snapshot`
captures.  `pc_min`/`pc_max` and `value`/`value_mask`/`value_len` filters are
compiled by the bridge into MAME debugger condition expressions on the
repo-local `bpset`/`wp` command path; direct `cpu.debug:bpset()` is still not
used.  `watch_register` defaults to `pause_on_hit=true`, but `set_breakpoint` defaults
to `pause_on_hit=false` (the MCP path always forwards the flag, so an unset
breakpoint is a tracepoint — pass `pause_on_hit=true` to freeze on hit).  With
`pause_on_hit=true` a hit re-asserts debugger stop and holds the frozen socket so
the emulator stays frozen for inspection; with `pause_on_hit=false` the hit is
only queued through `poll_events` and the emulator keeps running.
`list_breakpoints` includes the generated condition string for audit.

The bridge retains at most 128 public breakpoint/register-watch IDs, including records retained
after one-shot hits. Clear these records to release their slots. The shared MAME Lua backend
separately limits armed exec/watch/register points to 128 across qEmucap and standard GDB commands.
Native hits retire their armed points; Neo Geo can rearm the same public ID. Point IDs remain
monotonic and registration fails before signed native ID exhaustion.
Conditions are passed as separate native arguments, so their text cannot introduce additional
console commands or breakpoint actions. This requires the maintained host binding from patch `0018`.

The bridge retains at most 256 events and 1 MiB of compact JSON, including register/snapshot
enrichment. Overflow removes oldest events; a single oversized event is discarded whole. Each
successful `poll_events` reports and resets the global `dropped` count, including filtered polls.
Unmatched events remain queued within the same limits. Event loss does not change the native stop.

`disassemble(address, count)` uses MAME debugger `dasm` through the same
repo-local Lua bridge and returns i386sx instruction rows with `addr`, `text`,
and `bytes`.  This was verified both at the live `cpu.pc` and immediately after
an exec breakpoint hit.

`watch_register` uses MAME debugger registerpoints (`rpset`/`rpclear`) through
the same repo-local console-command path.  The bridge maps emucap register names
such as `pc`, `sp`, `cpu.eip`, and `cpu.esp` to MAME debugger expressions and
returns `register_break` events with the emucap id, register name, bounds,
hit-time i386 registers, `pc`, and the offending value.

The current MAME path does not enforce `max_instructions`; clear a retained watch explicitly
with `clear_breakpoint`.

`set_trace`/`get_trace` use MAME debugger `trace`/`traceflush` with an
adapter-owned temporary trace file.  `get_trace` parses recent trace rows into
`pc`, `text`, optional `bytes`, and `raw`.  `call_stack` is a best-effort i386
call/return stack reconstructed from that trace log; it is useful for local
hunting, but less authoritative than Mesen's callback-maintained SNES call
stack.

`break_on_reset` arms the repo-local Lua plugin's MAME machine reset notifier.
When a reset occurs while armed, the plugin forces debugger stop and stores a
hit-time reset record.  `poll_events` drains that record through the bridge and
returns a `reset` event with hit-time i386 registers and `pc`.

## Not supported yet

- native C++ MAME machine-state load parity

## BIOS note

Do not commit BIOS files.  For MAME, the required names and checksums are
available from the repo-local binary after `build.sh`, or from a MAME installation matching
the source version:

```sh
adapters/mame-pc98/work/mame -listroms pc9801rs
adapters/mame-pc98/work/mame -listroms pc9821
adapters/mame-pc98/work/mame -listroms pc9821ap2
```

RetroArch-style PC-98 BIOS sets do not by themselves satisfy MAME's PC-98
romset requirements.

A local PC-9801RS BIOS set matches MAME's `pc9801rs` driver
better than `pc9821`.  Expose it through a `pc9801rs` romset directory or symlink
under the rompath; MAME resolves romsets by driver name, not by nearby folder
labels.

`archtaurus/RetroPieBIOS` has the same kind of PC-98 payload: a
RetroArch/NP2Kai-style set with names such as `bios.rom`, `font.rom`,
`itf.rom`, `sound.rom`, and `ym2608.zip`.  That is a good reference for an
NP2Kai/libretro setup, but it is not enough for MAME `pc9821` or `pc9821ap2`,
which require additional MAME romset files such as the `24256c-x*.bin` board
ROMs and other driver-specific dumps.

## Batched memory and execution speed

PC-98 and Neo Geo share the maintained patch stack and Lua backend. The bridge advertises
batch reads when the plugin reports `peek_block`; speed control requires `throttle_wait_hook`,
`fastforward_readback` and `validated_pacing` (native tuple validation from patch 0015).
Earlier producers retain pacing readback and pacing-aware operation deadlines when supported.
`read_memory_batch` reads up to 64 ranges (64 KiB) at one frozen stop with device side effects
disabled, the view MAME's debugger uses; `read_memory` uses the same read.
`debug.execution_speed` drives MAME's own governor (`speed_factor`, 0.1 percent steps from 0.1 to
10000, or unlimited); the launch default is MAME's 100 percent. Fast-forward, refresh-rate speed or
a non-unit throttle rate reads back as `custom`. Read-only requests are answered during throttle
waits, so polling never advances a slow guest; a paced frame advance that would outlive its host
budget stops with `reason: "host_deadline"`.

Backend GDB `m`/`M` requests admit 1–64 KiB within the 32-bit address space and validate the
address, length and complete hex data before accessing memory. Both Rust bridges split larger
direct writes into 16 KiB chunks after checking the whole target region. A failed chunk stops subsequent writes;
bytes already written remain changed.

With the patched scheduler boundary available, completed frame requests publish
frozen state after the native timeslice and timer callbacks unwind. This applies
to PC-98 and Neo Geo. Instruction breakpoints retain their explicit debugger halt;
the PC-98 state-bundle format and media-binding requirements remain unchanged.

## Shared native control I/O

PC-98 and Neo Geo use a mutually authenticated nonblocking native socket. Managed launch creates a
separate native credential for the exact MAME/bridge pair. A bounded candidate pool completes the
challenge before one peer becomes visible to Lua; ordinary GDB/qEmucap bytes, raw interrupts and
wrong or incomplete handshakes cannot reach the dispatcher. The bridge verifies the producer before
returning its client proof, so a process that pre-binds the predictable loopback port learns no
reusable credential. The shared Lua transport then validates checksums and bounds payloads, retained
queues and each service iteration. Authentication and incomplete-frame work use absolute five-second
deadlines. Connection loss retires that backend, attempts input release and retains halt intent. Stop
the existing managed generation before launching its replacement.

Framebuffer restore validates geometry and an opened regular file's exact size before allocation,
with a 16 MiB ceiling. A failed read leaves the presented screen unchanged.


## i386SX instruction recording

The maintained `pc9801rs` build records `pc98_mame_i386sx_instruction` and
its fence over parked screen-frame intervals. Each row contains the native
decoder ordinal, device cycle, CS base and EIP, segment and general registers,
decode widths, actual fetched bytes, and synchronous trap outcome. REP
iterations are counted per native decode. A resumed REP can re-fetch its
opcode. HLT idle time adds no instruction. For external IRQs the first
instruction in the handler carries the next dispatch ordinal.

The launcher stages the selected BIOS and controller firmware plus the mounted
HDI or floppy images in the generation directory. The receipt binds the boot
image(s), native loaded ROM region table and verified MAME build. Recording
checks the mounted paths, content and native mount/write generations at the
start. An eject, remount or disk write retires the initial media identity,
including after a savestate restore. The guest can keep using that disk.

[Decoder and guest disk write tests](../../_tests/live/mame/run-i386sx-dispatch.py) ·
[Managed HDI and dual-floppy recording tests](../../_tests/live/mame/pc98_recording.py)
