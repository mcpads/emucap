# emucap agent guide

> Human overview: [README.md](README.md) · 한국어: [AGENT_GUIDE.ko.md](AGENT_GUIDE.ko.md)

## Platforms

The Rust core (the two MCPs) and the Rust `launch` tool are cross-platform (macOS
on Apple Silicon + Intel, Linux, Windows). Per-emulator build/launch requirements
vary by OS — where automation falls short the agent installs the emulator from
upstream instructions and points emucap at it, and `status` reports which tools
are actually available on the host. On Windows, prefer the Rust `launch` tool and
documented env overrides over the Unix shell launchers.

## Let the agent do the install

This repository is built so that **an agent (Claude Code, Codex, …) performs the
install itself**. A non-developer can hand the agent the repo and say:

> "Follow AGENT_GUIDE.md to install emucap and register
> it as MCP servers."

The agent installs the released Core first, then prepares the adapter needed for the selected game.

**You (the agent) are the user's interface.** Assume the user is not a developer, may not be
comfortable with a terminal or even with installing desktop programs, and will not read this file — you
read it and do the work. Run the terminal steps yourself. When a step needs the user to click something
in a GUI (for example the Mesen2 setup), walk them through it one action at a time: name the menu and
where it is ("the menu bar along the top"), quote the exact button/checkbox label, and confirm they did
it before moving on. Adapt to the user's OS — this guide's shell commands are Unix-style; on Windows
use the equivalents (and see the Platforms note above).

### 1. Choose the Core installation

Check the host OS and CPU architecture. For a released version, prefer the matching core package
from [GitHub Releases](https://github.com/mcpads/emucap/releases):

| Host | Package target |
| --- | --- |
| Windows x86-64 | `x86_64-pc-windows-msvc.zip` |
| Linux x86-64 | `x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon | `aarch64-apple-darwin.tar.gz` |

Each filename starts with `emucap-<version>-`. Use a source build for a host without a matching
package (including Intel macOS), or when developing a specific source revision.

### 2. Install the Core

**Prebuilt package:** Download the selected archive, `SHA256SUMS` and its matching JSON manifest
from the same release. Compare the archive's SHA-256 with its entry in `SHA256SUMS`
(`shasum -a 256` on macOS, `sha256sum` on Linux, `Get-FileHash -Algorithm SHA256` in PowerShell).
Extract the complete archive to a stable installation directory. Keep `target/release/`, `tools/`
and `adapters/` together, and run the following registration steps from that directory.
`PREBUILT-CORE.md` describes the package layout; `CORE-BUILD.json` records its source revision
and binary hashes. Windows packages require the
[Visual C++ x64 Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist).
This route is ready for step 3; compiler tools are installed later if the chosen adapter needs them.

**Source build:** Check out the intended release tag or development revision. Install Git,
Rust 1.89 or newer, and a C compiler for bundled SQLite. On macOS use Xcode Command Line Tools;
on Linux use the distribution's C build tools; on Windows use MSVC C++ Build Tools. From the
repository root, build the core and adapter host executables:

```sh
cargo build --locked --release --bins
```

Both routes place `emucap-mcp` (Control MCP), `emucap-track-mcp` (Tracking MCP), `emucap`
(bundle/tracking CLI) and `emucap-broker` (multi-session broker) in `target/release/`
(with `.exe` on Windows), alongside the Rust adapter bridges and hosts. Install the selected
native emulator package as described below.

### Native emulator packages

Download the selected adapter archive and its JSON manifest from the same release as the Core.
Native filenames start with `emucap-<version>-<adapter>-<target>`. Compare the SHA-256 of each
file with its entry in the same `SHA256SUMS` used for the Core. You can also use the release's
`NATIVE-SHA256SUMS` for these two files.
Extract the entire package into a stable directory. Keep its libraries,
assets and build metadata together. `NATIVE-PACKAGE.json` gives the executable path relative to that directory.

Set the corresponding variable in the Control MCP server's environment to the absolute executable
path, then restart that MCP server. For Mupen64Plus, use the directory containing the native core and
plugins instead. For NP2kai, also set `EMUCAP_NP2KAI_BUILD_INFO` to the packaged
`emucap-np2kai-build.json` file.

| Adapter | Environment variable |
| --- | --- |
| Mesen2 | `MESEN_BIN` |
| Mednafen | `MEDNAFEN_BIN` |
| Flycast | `FLYCAST_APP` |
| MAME PC-98 | `MAME_BIN` |
| MAME Neo Geo | `EMUCAP_NEOGEO_MAME_BIN` |
| NP2kai | `EMUCAP_NP2KAI_CORE` |
| Mupen64Plus | `EMUCAP_M64P_ROOT` |
| PPSSPP | `EMUCAP_PPSSPP_BIN` |
| Dolphin | `EMUCAP_DOLPHIN_BIN` |
| openMSX | `EMUCAP_OPENMSX_BIN` |
| PCSX2 | `EMUCAP_PCSX2_BIN` |
| DeSmuME | `EMUCAP_DESMUME_BIN` |
| xemu | `EMUCAP_XEMU_BIN` |

For a packaged GUI executable, use `EMUCAP_PPSSPP_GUI_BIN` or `EMUCAP_DOLPHIN_GUI_BIN`;
Dolphin's headless executable can be selected with `EMUCAP_DOLPHIN_HEADLESS_BIN`.
macOS packages target Apple Silicon; PCSX2 uses its Intel build through Rosetta.
Provide the game's ROM and required firmware separately. Use the adapter's build recipe when
compiling from source; the release also provides the patched native sources and recipes.

### 3. Register the MCP servers (two of them)

emucap is split into **two MCPs, and you register both** — the agent composes
them (see the composition section below).

- **Control MCP** (`emucap-mcp`) — the emulator-driving engine. Reads memory,
  state, and screen; controls input, save-states, and breakpoints; and returns
  results from optional analysis operations. Its static tool list is a compact
  basic remote. Use `tap` for button/key input, mouse controls with
  `pointer(operation="describe")`; input held across debugger calls, touch, and composite debugger operations with
  `debug(operation="describe")`, and reproducibility analysis with
  `analysis(operation="describe")`. Each drawer returns only the current
  runtime's operations and schemas; execute through that same tool. Core
  debugger primitives—memory write, disassembly, call stacks, breakpoints, and event
  polling—remain direct tools. Live media changes are also direct and require a
  frozen guest plus a device ID from `status.media_devices`. Exact guest-time
  advance uses `step`, which returns the guest frozen; adapter free-running frame waits are
  compatibility wire operations and are not exposed to MCP agents.
  `tap` holds one or more buttons together for `press_frames`, releases them, advances
  `after_frames`, and returns frozen. For advertised poll timing, replace both frame fields with
  `timing={"unit":"input_polls","press":2,"after":1}` to hold for two polls and advance one after release.
  A real-time pulse that leaves the guest running is available only as the explicitly named
  `pulse_while_running` operation in the debug drawer when the runtime supports it.
- **Tracking MCP** (`emucap-track-mcp`) — the experiment ledger (`.emucap/`).
  Starts (`run_start`), records (`log_*`), and queries (`query_runs` /
  `compare_runs` / `summarize_runs`) runs. It **knows nothing about emulators**
  (emulator-less). It is an add-on layered on the Control MCP, so the Control MCP
  works fine without it.

For upgrades, follow [CHANGELOG.md](CHANGELOG.md), install the selected core and adapter revisions,
then reconnect the MCP servers and refresh discovery.

**Claude Code:**

```sh
claude mcp add emucap-control -- "$(pwd)/target/release/emucap-mcp"
claude mcp add emucap-track   -- "$(pwd)/target/release/emucap-track-mcp"
```

**Codex**:

```sh
tools/register-codex-mcp.sh
```

On Windows, run `tools/register-codex-mcp.ps1` in PowerShell. The scripts use the
installed binaries from `target/release/` and register `emucap` plus
`emucap-track`.

Configure process environment variables on the indicated MCP server before restarting it:

| Variable | Server | Behavior |
| --- | --- | --- |
| `EMUCAP_REPO_ROOT` | Control | Set this to the emucap installation directory if you move the server binary outside it. Automatic launcher discovery starts at the binary and searches its parent directories. |
| `EMUCAP_PORT` | Control | Base port 47800 by default; advances to the next available port when needed. |
| `EMUCAP_TRACK_ROOT` | Tracking | Ledger location; defaults to `.emucap` at the working repository's Git root. |
| `EMUCAP_EXPORT_ROOT` | Control and Tracking | Enables optional tool-result file output below this existing absolute directory. File-output options are disabled when unset. |
| `EMUCAP_MEMORY_IMPORT_ROOT` | Control and Tracking | Enables file-backed imports below this existing absolute directory: Control `write_memory.input_file`, `launch.battery_path`, recording movie/external-save inputs, optional `snapshot_receipt.path`, and regression suite/case directories; Tracking `log_artifact.path`. Those path options are disabled when unset. |

`EMUCAP_EXPORT_ROOT` has no working-directory fallback. When it is configured, direct file or
directory destinations accept only a fresh leaf below the root whose parent already exists; the
server neither creates missing parents nor replaces caller data. Recording and audio `output_root`
values name an existing real directory below the same root, where the producer creates a fresh
child. Parent traversal below the root is no-follow. Omitting optional `output_path` or `save_path`
keeps the existing inline JSON or image response.

Give `save_state` a fresh path under `EMUCAP_EXPORT_ROOT`. After `unsafe_halt`, if advancing
is acceptable, step one CPU instruction and check `status.halt_savestate_safe`. Retry at a safe
halt with the same path if it remains unused. Choose a new `snapshot_key` if required, since
reusing a key only observes the previous attempt. After a timeout or disconnect, check runtime
status before retrying and leave any existing file intact.

A GB, GBC or GBA CPU may sleep through instruction steps. If advancing is acceptable,
pause on an execution breakpoint on its next instruction fetch. Check the breakpoint ID,
remove your breakpoint, then step one instruction and verify the halt again. A probe can
end at another unsafe halt. `analysis` reports `error_code: "unsafe_halt"` on the refused
case or determinism measurement. The [round-trip check](_tests/live/state_roundtrip.py)
shows the sequence.

Ordinary `load_state` accepts trusted external saves without registration. Use the same game
and a compatible emulator build. When `status.verified_state_load` is present, you can also
check the file against a known `expected_sha256`.

`EMUCAP_MEMORY_IMPORT_ROOT` applies to the file-backed options listed above. Each direct file must
be an existing single-link regular file below the root; symbolic links, linked parent components,
and hard-linked files are rejected. The admitted open handle supplies the consumed or hashed
bytes. Regression directories are pinned and their bounded case, movie and state members are
copied into private per-request staging before emulator contact; suite aggregate limits apply
during staging. Omitting `write_memory.input_file` and using `hex`, or omitting the optional
snapshot copy, keeps the ordinary path-free behavior.

Use a dedicated export directory that does not contain source code, Git metadata, credentials,
runtime-managed state, or the Tracking ledger. These roots constrain MCP clients; they are not an
isolation boundary against another local process running as the same OS user and concurrently
renaming directories used by path-only emulator producers. Offloads, screenshots, and instruction
snapshot publication use retained handles; other adapter-native file operations retain the
admission check but still cross that local same-user boundary by pathname.

When either root variable is set before running the registration script, the script persists it in
both Codex MCP entries. Control and Tracking receive both roots because each exposes a bounded
file-import or file-export option.

After registering, reconnect the agent session (`/mcp`). Since **each MCP exposes
its own `bootstrap`**, success means both the Control MCP's `bootstrap` (emulator
entry) and the Tracking MCP's `bootstrap` (ledger entry) appear in the tool list.
Check both servers' reported versions and compare Control's `status.server_build` with the
package's `CORE-BUILD.json` source revision, or the intended source-build commit. If discovery or
identity differs, check the registered executable paths and reconnect the selected release binaries.

For several memory ranges, pause a running guest and use advertised `read_memory_batch` within
`status.memory_batch_capability` windows and limits. For collection speed or human handoff,
describe `debug`, query `execution_speed` with `{}`, then set an advertised rate: `limited` with
percent (100 = normal), or `unlimited` with mode only. Check the returned policy and state.

For MCP 2025-11-25 clients, read object results from `structuredContent` and parse
top-level arrays such as disassembly from the first text block as JSON.

### 3b. Three tiers, composed by the agent

Three tiers work together but stay independent (analogy: ② Tracking MCP is
MLflow, ① Control MCP is TensorFlow):

1. **Emulator control** (Control MCP) — a domain-agnostic live-control engine.
   Complete on its own (you can debug without any tracking).
2. **Experiment management** (Tracking MCP) — an add-on. It *need not know* about
   ①; it layers on top to record and query experiments.
3. **Application / methodology** (e.g. a localization-patch skill) — the top tier
   that *composes* ① and ②. **This slot is replaceable** (localization, fan
   games, AI TAS — whatever sits here reuses the two tiers below unchanged).

The two MCPs never call each other — **the agent composes them**:

- **Pass rom_sha1**: read the opaque Tracking identifier via the Control MCP's
  `get_rom_info` (`.rom_sha1`) and pass it unchanged to the Tracking MCP's
  `run_start(rom_sha1=…)`. Managed descriptor media bind a pre-launch `content_identity` to the
  entry and every loader-declared member before execution; the compatibility `rom_sha1` slot carries
  that SHA-256 identity. Reuse the same `connection_ref` and `rom_sha1` to resume an unfinished
  run (`resumed:true`). Use `status.emulator_identity.name` or `port:N` with the actual listening
  port as the connection reference. Starting a different ROM on that connection closes the
  previous run as `aborted`. To select a running experiment by ID, use `run_resume(run_id)`.
- **Keep returned identities opaque**: pass `rom_sha1`, `run_id`, and `finding_id`
  back unchanged. Managed identifiers contain only ASCII letters and digits joined by
  single hyphens; path syntax, dots, underscores, and platform-reserved device names are
  rejected before filesystem access.
- **Analysis verbs only return**: call `analysis(operation="describe")` when
  `regression_run` / `verify_determinism` are needed, then execute the selected
  operation through that same tool. Analysis drives the emulator and *returns*
  a result without writing to the ledger. To record it, log the result via the
  Tracking MCP's `log_gate` / `log_metric`.
- **Replay multi-file media** with the managed pre-launch identity. For CUE,
  CCD, TOC, M3U or GDI pass the entry path to `regression add --rom` and the
  exact `sha256-…` value from `get_rom_info.rom_sha1` to `--content-id`.
  The live runner checks the pinned identity. For NP2kai keep the save and
  its `<save>.emucap.json` companion together when copying the suite.
- **Frame-boundary search composes the debug `probe` operation**: binary-search
  the frame range with repeated atomic probes. Each call restores the same base state,
  advances, and reads the predicate without an externally visible gap. A maintained adapter may
  provide one native transaction, or Control may hold the generation link and compose validated
  pause/resume/load/exact-step/read operations; live `status.methods` exposes only the callable result.
- **Interventions are logged explicitly**: state changes like `write_memory` /
  `load_state` / `reset` / input are not recorded automatically, so log them via
  the Tracking MCP's `log_intervention` to preserve reproduction fidelity.

### 4. First run (the agent starts with bootstrap)

Call Control `bootstrap()` and follow `entry.primary_action`. The response includes the
bound `listener.port`, supported system IDs, catalog revision and managed runtime count.
Request `include=["systems"]` for routing or `include=["installation"]` for paths and prerequisites.

- **Continue a session.** Use `bootstrap(include=["runtimes"])` and pass the selected
  available entry's exact arguments to `reattach`.
- **Start a session.** Call `launch_plan` with `content_path` and, if needed, `system`.
  Once the plan is ready, pass its launch arguments to managed `launch`. After the adapter
  connects, check the emulator identity and runtime binding with full `status`.

Managed CUE, GDI, CCD, TOC, and M3U entries are closed media graphs. Selecting a descriptor authorizes
only that entry. When `launch_plan` returns `next_action.kind=review_input`, check every
relative name in `next_action.review` against the selected media. Once confirmed, call
`launch_plan` again with `next_action.then_call.arguments` unchanged. This passes the server's
`indirect_media_approval` before it reads the members' metadata or contents. Repeat for each
nested M3U review. References must remain portable and below the entry directory and resolve to real regular files without
symlinks. Planning and launch fail before emulator startup when review or graph validation fails.
`content_identity_binding: "prelaunch"` describes the resulting identity; it is not a claim that a
mutable source path was snapshotted or that the emulator consumed every byte.

For a paused first observation, request `start_frozen: true` and verify `state=frozen`.
For repeatable initial conditions such as RAM and RTC, also select
`execution_profile: "repeatable"` when advertised. To require a repeatable recording
origin, set `require_repeatable: true` in the `record_window` arguments.

For `debug` and `pointer`, call `operation="describe"` first. Pass the selected operation's
inputs in `arguments` and its tool's returned `capability_revision` as `known_capability_revision`.
For example, when listed, query pacing with
`debug(operation="execution_speed", arguments={}, known_capability_revision=revision)`.

For Mesen SNES, refreshing the isolated runtime preserves the ordinary profile's battery saves and
other portable data. Its repeatable profile uses a separate disposable portable root, so obtaining
fresh initial conditions never deletes the ordinary profile's data or the user's standard Mesen
files. Mednafen Mega Drive provides the same opt-in negotiation with a separate disposable home. It
captures a bounded guest state before the first instruction and restores it before each eligible
`reset_release` recording, so earlier execution or debugger writes in that process do not become
undeclared recording inputs. Ordinary Mednafen profiles and saves are not changed.

`listener.base_port` is only where direct-mode port search begins. It may already
belong to another live MCP session. Launchers use the assigned `listener.port`
or full-status `listening_port`. Stopping an emulator generation does not close
its owning MCP listener; that listener is released when the MCP session exits.

A full connected `status` returns `capability_revision`. Pass it back as
`known_capability_revision` on repeated checks to omit an unchanged capability
catalog while retaining current execution, continuity, generation, and
ownership state.

When full `status` includes `recording_capability`, use the `record_window` operation in
`debug` to capture a fixed frame interval independent of client latency. Supply a frame
count and the absolute path of an existing directory under `EMUCAP_EXPORT_ROOT` as
`output_root`. The operation returns frozen with a verified bundle path and
manifest hash. The live capability is the authority for event classes and limits.
Optional origin, input movie, and event-stop arguments are valid only when that exact capability
advertises them; omitting them retains the bounded next-frame behavior.
The maintained Mesen SNES host currently omits the `state_load` origin: arbitrary PPU-frame CPU continuations
are not serializable. After a frame halt, explicitly step one instruction and verify the safe halt
before ordinary save/load; unsafe state I/O is rejected before file access or guest mutation.
For managed direct profiles advertising `instruction_snapshot_capture`, ordinary `save_state`
requires an absolute `path` and a caller-chosen `snapshot_key` (1–64 lowercase ASCII letters,
digits or hyphens). It returns `snapshot_receipt` with the exact source/build/launch identity,
snapshot SHA-256 and length, PC/program bank, halt classification and domain-labelled clocks.
No recording is needed. Reusing a key observes the original attempt; it never saves again.
`snapshot_receipt(snapshot_key, path?, expected_launch_id?)` revalidates the producer's retained
bytes and optional consumer copy, even after the emulator and Control server restart. Retention
uses the same `EMUCAP_EMU_HOME`; keep that storage while retaining snapshots. A failed export can
still have `receipt_issued=true`. Inspect the key after any failure or lost response.
See the [Mesen instruction receipt interface](adapters/mesen2/README.md#instruction-snapshot-receipts)
for boundaries, bounds, representation and consumer verification responsibilities.

When `recording_capability.state_load` is advertised, `save_state` with
`preserve_for_recording=true` and an absolute path also carries a producer-managed
`snapshot_receipt`. A later `record_window(origin="state_load")` accepts only that
receipt's opaque `snapshot_id`, not a caller path, digest, or boundary assertion. Only a receipt
created at a proven frame boundary is eligible. Core reopens the managed bytes, revalidates their
runtime generation and hash, copies them into the bundle, and dispatches one load-and-window
transaction. The adapter restores that exact frame coordinate, owns the dense input movie, hooks,
and sink before releasing guest execution, and returns frozen. An instruction-boundary receipt
still describes a successful save but is deliberately ineligible for a frame window. Omitting
`preserve_for_recording` leaves ordinary save behavior unchanged when omitted or false, and omitting
`state_load` leaves ordinary load and recording behavior unchanged.
High-rate event classes may additionally advertise filterable integer payload fields. Optional
per-class half-open ranges narrow only the declared observation scope; excluded callbacks are not
reported as drops, while matching events retain the ordinary sequence, limit, and integrity rules.
Unadvertised fields and invalid ranges are rejected before guest mutation.
When `recording_capability.warmup` exists, `warmup_frames` keeps the producer's default transaction
classes active while delaying observation event emission until the exact guest boundary. Classes
listed in `warmup.selectable_event_scopes` may instead use an advertised scope through
`event_arming_overrides`; omission preserves the producer default. The selected scope controls the
stream and its event, byte, and drop accounting, not whether a native emulator hook remains
installed. The input movie covers both intervals in one request.
When a selected event is marked `startable`, optional `start_on` can align the observation interval
to its first occurrence. `initial_snapshots` additionally require the capability's callback-safe
memory type and bounds; Core receives them through a separate authenticated binary sink and binds
their hashes to the exact anchor event in the manifest.
Optional terminal snapshots additionally require bounds in `recording_capability.terminal_snapshots`
and an exact finite entry in `status.memory_regions`. Core validates every range before arming,
reads it only after the terminal frame is frozen, and publishes it as a hashed bundle member.
Omitting the field performs no extra memory read.
An advertised `recording_capability.terminal_state` profile may likewise be selected to preserve
one producer-defined, canonical JSON state member at the same frozen terminal boundary. Consumers
project that representation on their side; their schemas are not part of emucap.
Longer windows are explicit and capability-bounded. A short request keeps the established failure
deadline, while Core derives proportionally more host cleanup time for a longer requested window;
host time never changes the movie's guest-frame schedule.
Unsupported adapters reject the call without installing hooks or advancing the
guest. `status.recording_capture` retains a bounded active or terminal capsule
across a Control MCP restart; event bytes and private staging paths stay out of
status.

A timeout or `connected: false` reports transport state, not proof that the
emulator exited. Inspect `status.continuity.runtime_binding`,
`status.runtime_instance` or `status.stale_runtime_instance`, and
`get_failure_context` before relaunching. Automatic reattach is limited to the same stable control
identity; otherwise select an available exact generation from bootstrap runtime discovery and call
`reattach(launch_id=...)`;
use `launch(..., replace: true)` only for an intentional, identity-verified
replacement. On a Flycast fatal quarantine, read the preserved context first and
call debug operation `dismiss_failure` only when `status.methods` advertises it.

To end a managed emulator, read `status.runtime_instance.launch_id` and call
`stop(launch_id=...)`. The Control MCP verifies the current generation, control
lease, and process-start identities, then waits for the emulator and its recorded
bridge to exit. It preserves failure evidence and refuses stale, broker-owned, or
unmanaged processes instead of asking the agent to kill by process name.

## Per-emulator adapters (the agent installs when needed)

Pick one to start. Use the matching native package from the same release, or the listed build recipe.
The emucap patches provide native control while the guest is halted.

- **Mesen2 (SNES · Game Gear · Game Boy · GBC · GBA · NES)** — run
  `adapters/mesen2/build.sh` (Windows: `build.ps1`). It fetches pinned MesenCE 2.2.1 into a
  local directory excluded from version control and applies the GPLv3 patch stack. The release
  package includes this patched build. Per-system Lua entries cover them (65816 for SNES,
  Z80 for Game Gear / Master System, SM83 for Game Boy / GBC, ARM7 for GBA, 6502 for
  NES). An unmodified Mesen build is rejected for live control because it lacks the patched native
  halt service and safe savestate event.
  For automation, use `launch(..., display:false)` and check `status.launch_start.headless`.
  Omit `display` or set it to true for local input and the GUI. Headless sessions support MCP
  input and screenshots. Host sound is independent of display.
  GBA needs a real BIOS (`gba_bios.bin`, not committed); SNES / Game Gear / GB /
  GBC / NES need none. → `adapters/mesen2/README.md`
- **Mednafen (Saturn · PSX · PCE · PC-FX · MD · WonderSwan/WSC · Neo Geo Pocket/Color)** — build the fork with
  `adapters/mednafen/build.sh` (needs SDL: macOS `brew install sdl2`, Linux
  `libsdl2-dev`). Its source archive and checksum are pinned. One binary handles all seven system families.
  PSX, PCE-CD, and PC-FX need BIOS files (not committed to the repo). PC-FX requires an explicit
  version 1.00 BIOS and runs with an emucap-owned Mednafen profile. Neo Geo Pocket and
  Pocket Color share the patched `ngp` module. Its deliberately narrow TLCS-900/H debugger
  exposes side-effect-free RAM/ROM/BIOS views, RAM writes, exact instruction stepping, safe
  disassembly, and exec-only breakpoints. Sound-Z80 state, read/write breakpoints, trace, and
  call-stack classification remain outside this profile.
  → `adapters/mednafen/README.md`
- **Flycast (Dreamcast)** — build with `adapters/flycast/build.sh`; it builds in an
  emucap-owned work tree, pins the commit and recursive submodule graph, and treats any
  `FLYCAST_SRC` checkout as a read-only Git object source.
  → `adapters/flycast/README.md`
- **DeSmuME (Nintendo DS)** — build the headless fork with
  `adapters/desmume-nds/build.sh` (needs meson/ninja/SDL2/glib). No NDS BIOS is
  needed (HLE direct-boot). The dual CPUs (ARM9/ARM7) each get a GDB stub, like the
  PC-98 adapter. Use `execution_profile="nds_fixed_rtc"`, `display=false` and
  `start_frozen=true` for a clock starting at 2000-01-01 and advancing with the
  saved scheduler. Ordinary launches read the host clock. → `adapters/desmume-nds/README.md`
- **PPSSPP (PSP)** — build the headless fork with `adapters/ppsspp/build.sh` (needs
  CMake and a C++ toolchain). No PSP firmware is needed. The adapter is a pure
  WebSocket client against PPSSPP's own debugger protocol, so it's a single
  headless process plus the bridge — no GDB stub. → `adapters/ppsspp/README.md`
- **PCSX2 (PlayStation 2)** — build the pinned fork with
  `adapters/pcsx2/build.sh`, then set `EMUCAP_PCSX2_BIOS` to an absolute path to
  an operator-supplied BIOS dump. The isolated headless path supports EE memory
  and registers, pattern search and dumps, frame stepping, disassembly, frozen
  savestates, screenshots, controller input, pausing EE breakpoints with register
  snapshots, best-effort call stacks, atomic state/frame/memory probes, and synchronous reset
  through a bounded PINE bridge.
  → `adapters/pcsx2/README.md`
- **Dolphin (GameCube · Wii)** — build the pinned native fork with
  `adapters/dolphin/build.sh` (Windows: `build.ps1`). The default launch is
  headless; `display: true` uses DolphinQt when the GUI build is available. The
  adapter provides PowerPC memory and registers, exact instruction stepping,
  disassembly, best-effort call stacks, exec breakpoints with register snapshots,
  bounded screenshots, and synchronous savestates. GameCube supports port-0
  controller input; Wii supports emulated Wii Remote 1 core buttons without
  claiming IR, motion, or extensions. → `adapters/dolphin/README.md`
- **MAME (PC-98)** — build MAME from source with `adapters/mame-pc98/build.sh`
  (slow, uses a lot of disk). The pinned build provides keyboard input plus
  relative pointer movement, frozen click, and drag operations without taking
  persistent ownership from a visible native mouse. → `adapters/mame-pc98/README.md`
- **NP2kai (optional PC-98 HDI compatibility backend)** — run
  `adapters/np2kai/build.sh`, build `emucap-np2kai`, and provide legally obtained
  firmware through `EMUCAP_NP2KAI_FIRMWARE`. Select it explicitly with
  `pc98_backend: "np2kai"`; omission keeps MAME. Its patched core and direct
  host expose the complete MAME PC-98 Control/Debug method set: bounded memory
  access and dumps, breakpoints and events, register state, instruction stepping,
  disassembly, trace and best-effort call stacks, exact frames, input, screenshots,
  native states, and verified `hdd0` replacement. Device semantics still differ:
  NP2kai is headless, has no host-audio launch path, cannot eject `hdd0`, limits
  disassembly to the current CPU mode, and captures breakpoint memory snapshots
  only at pausing hits. This backend accepts `.hdi` only; read breakpoints do not
  claim an authoritative access value, while write breakpoints support value
  filters.
  → `adapters/np2kai/README.md`
- **MAME (Neo Geo MVS/AES/CD)** — build the dedicated pinned MAME subset with
  `adapters/mame-neogeo/build.sh`, then build `emucap-mame-neogeo-bridge`. Launch
  requires an explicit system ID. MVS uses a user-supplied `neogeo.zip` plus a matching
  game ROM set. AES uses `aes.zip` and a cartridge set whose ZIP stem names an
  AES-compatible entry in MAME's pinned Neo Geo software list. CD uses an official
  `neocdz.zip` BIOS plus a CUE entry file whose referenced tracks all exist; its content
  identity covers the complete CUE graph. All three profiles expose bounded RAM, 68000
  state and stepping, exec/read/write breakpoints with hit-time evidence, disassembly,
  frame control, frozen-frame screenshots, port-0 input, and native save/load (CDZ through
  a maintained MAME patch).
  → `adapters/mame-neogeo/README.md`
- **Mupen64Plus (Nintendo 64)** — run
  `adapters/mupen64plus/build.sh`, then build `emucap-mupen64plus`. Standard cartridge
  ROMs need no BIOS. The current pure-interpreter adapter supports isolated headless or
  visible launch, pause/resume, R4300 instruction stepping, CPU state, and bounded frozen
  RDRAM access. Both modes expose port-0 input holds with explicit native-ownership release.
  Both modes also expose synchronous reset, R4300 exec/read/write breakpoints with hit-time
  evidence, event polling, and disassembly. Visible launch additionally exposes exact
  rendered-frame advance, bounded input pulses, current PNG capture, and
  completion-checked native save/load. Headless launch remains instruction-only and omits those
  rendered-frame operations. RSP state remains outside this profile.
  → `adapters/mupen64plus/README.md`
- **openMSX (MSX profiles)** — run
  `adapters/openmsx/build.sh`, then build `emucap-openmsx-bridge`. The official
  launcher accepts only the pinned openMSX 22.0 sidecar built with the
  maintained emucap host patches. It runs that host
  with an emucap-owned launch-generation `HOME` and does not read the user's emulator
  profile. `msx` is C-BIOS MSX2+; `msx1`, `msx2`, and `msx2p` select
  explicit user-supplied real-firmware profiles. The cartridge surface includes Z80
  state and instruction step, exact headless or visible frame step, bounded CPU
  memory/main RAM/VRAM access, frozen save/load, keyboard-matrix and two-port
  joystick input, exec/read/write breakpoints, event polling, and disassembly.
  Screenshots require `display: true`. MSX2 disk qualification covers bounded boot,
  input, capture and cross-generation state restoration, including guest disk writes.
  Other disk profiles and cassette runtime remain unproven; turboR/R800 is not implemented. Generic `.rom` files require an explicit
  MSX system ID.
  → `adapters/openmsx/README.md`
- **xemu (original Xbox)** — build the pinned GPLv2 fork with
  `adapters/xemu/build.sh`, then build `emucap-xemu-bridge`. Set
  `EMUCAP_XEMU_FIRMWARE` to an operator-owned directory containing the required MCPX,
  flash ROM, and HDD template; an EEPROM image is optional. Managed launch copies the
  machine inputs into an isolated generation and never opens the user's normal xemu
  profile. It supports controlled frozen start, CPU state and memory, exact frame and
  instruction stepping, independently selected display and sound with a silent default,
  button and analog input with native handback, screenshots, reset, disc replacement,
  breakpoints, disassembly, a best-effort call stack, and frozen save/load. The state container
  binds an internal VM/HDD snapshot to the generation EEPROM, exact current disc, host build, and
  controller topology; it is intentionally valid only in the same managed launch generation.
  Negotiated debug operations also include an atomic state-load, exact-frame, frozen-memory probe
  for within-generation analysis. A representative
  game XISO smoke test reached game-visible menus, consumed confirm and directional input, and
  produced audible output with `sound:true`; this is not a broad game-compatibility claim.
  → `adapters/xemu/README.md`

## Known issues

See [Windows notes](CHANGELOG.md#known-issues-on-windows) for PSP startup and Xbox replay.

On Windows, DeSmuME may intermittently time out while verifying a halt, and MAME
PC-98 may time out when restoring a state. If this occurs, preserve the checkpoint,
check `status` and `get_failure_context()`, and relay the symptom to the user. If
control is unavailable, stop the affected managed `launch_id` and relaunch.

## Learn more

- What is built and why, and the binaries → `CLAUDE.md`
- Per-emulator memory types, button names, breakpoints, and launch
  troubleshooting → each `adapters/*/README.md`

Binaries: `emucap` (case bundles: `finalize` / `inspect`), `emucap-mcp` (Control
MCP — live emulator control, stdio), `emucap-track-mcp` (Tracking MCP —
experiment ledger, emulator-less, stdio), `emucap-broker` (multi-session
connection sharing), the N64 frontend, and the PC-98/Neo Geo/NDS/PSP/PS2/MSX/Xbox launch bridges
listed in the build section.
