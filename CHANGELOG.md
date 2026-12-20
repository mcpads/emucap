# Changelog

Release compatibility is defined in [COMPATIBILITY.md](COMPATIBILITY.md).

## Unreleased

### 1.2.0 highlights since 1.1.0

- Run Mesen headless with `display=false`, start supported Game Boy and
  Game Boy Color games with `execution_profile="repeatable"`, and collect
  up to 64 CPU breakpoint hits in one `observe_breakpoint` call.
- Record instruction sequences on Nintendo 64, Nintendo DS, Neo Geo and
  MSX. Compare runs with `emucap compare-instruction-campaigns` and archive
  recordings with `emucap pack-recording` and `emucap restore-recording`.
- Windows packages improve handling of non-ASCII paths, controller
  reconnection and recording under load. See the
  [release candidate notes](#120-rc0) for adapter-specific changes.

### Before upgrading

- **MCP file access** — Set `EMUCAP_EXPORT_ROOT` to an existing absolute
  directory before using `save_state` or exporting files. Set
  `EMUCAP_MEMORY_IMPORT_ROOT` for file inputs such as `write_memory.input_file`
  and `launch.battery_path`. See the [agent guide](AGENT_GUIDE.md) for
  the affected operations.
- Keep the previous emulator builds and matching game files for native
  save states you need to reopen. The following limits apply to emulator
  snapshots. In-game saves use separate formats.
  - **PSP** — PPSSPP accepts `SaveStart` revisions 7–9. The offline
    `inspect-psp-save` command can read marked revisions 5 and 8 but cannot
    convert them. See the [PSP restore notes](adapters/ppsspp/README.md#operational-notes).
  - **Xbox** — xemu requires NV2A format 6 and rejects older formats.
    See the [Xbox state requirements](adapters/xemu/README.md).
  - **SNES** — Older Mesen snapshots taken while the sound CPU was in
    STOP or SLEEP can load and then incorrectly resume that CPU. To
    reproduce the halt, replay from a checkpoint taken before it.
- **Linux x86-64** — The packaged Mesen host ran on Ubuntu 24.04 with
  .NET 10. Its bundled `libstdc++.so.6` requires `GLIBC_2.38`, so the
  loader fails on Debian 12 with glibc 2.36. Use a distribution with
  current security updates. Other adapters may have different requirements.

### Changes since 1.2.0-rc.0

- Update the native adapters to PPSSPP 2.0.1, Dolphin 2609b, openMSX 22.0
  and xemu 0.8.141. Rebuild each changed adapter with its matching source
  and patch stack. Rebuild MesenCE 2.2.1 with the .NET 10 SDK. Linux and
  Windows users need the .NET 10 runtime. Windows source builds use
  Visual Studio 2026 with MSVC v143. See the [Mesen build requirements](adapters/mesen2/README.md#1-build-the-compatible-mesence-host).
- Restore the SNES sound CPU's STOP and SLEEP state when loading a new
  Mesen save. Read GBA KEYCNT in little-endian order. Native Lua callbacks
  for physical memory now receive the region offset and the original bus
  address. See the [Mesen callback contract](adapters/mesen2/README.md#native-callbacks-and-saves).
- Clients negotiating MCP 2025-11-25 should read top-level arrays such
  as Mesen disassembly from the first text block as JSON when
  `structuredContent` is absent. Object responses keep `structuredContent`.
- Source builds now require Rust 1.89 or newer. Update bundled SQLite
  through rusqlite 0.44.0 to address [RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html).
  Update the ZIP reader to 9.10.0.
  The PSP desktop build uses SDL 3.4.22. Mednafen uses nlohmann JSON 3.12.0
  to parse control requests.

### Known issues on Windows

- **PSP** — One launch timed out while waiting for the adapter to report
  readiness. Three retries succeeded. The cause remains unknown.
- **Xbox** — Restoring the same snapshot reproduced the saved image and
  CPU registers in testing. After 30 frames, register values varied
  across runs and one run also produced a different image. Allow for
  this variation when comparing replays.

## 1.2.0-rc.0

- Update the Windows core and regenerate the Windows native packages.
  Packages include SDL3 when SDL2 loads it at run time. Mednafen uses
  decoded paths for saves, restores, probes and memory dumps.
- Mesen requests UTF-8 for its Lua runtime. Windows packaging also selects
  a UTF-8 process code page for DeSmuME, Flycast, both MAME hosts, openMSX,
  PCSX2 and PPSSPP before recording the executable hashes. Use these
  packaged hosts for non-ASCII paths. Windows 10 version 1903 or later
  supports the process setting. Updating the manifest keeps the staged
  executable's access permissions for other users.
- Start Windows xemu from its private runtime directory. Its command line
  carries the configuration filename. The UTF-8 settings file carries
  the absolute disc path used by the bridge for state verification.
- The Windows DeSmuME CLI passes only the cartridge filename under
  `fat:/` to the DS guest. Use matching filenames for cross-host traces.
- Keep the Windows NP2kai runtime with its private core copy and load the
  packaged SDL3 for Mupen64Plus. Both use the package file hashes. N64
  screenshots now wait for completion on the rendered frame clock.
- Check TCP readiness before polling for a terminal response or cancellation
  on Windows. A partial message survives the wait. The same operation and
  cancellation deadlines apply.
- Batch socket reads and file writes for dense instruction traces. The
  recording deadline, per-event limits and authentication size stay the same.
- Windows recording writers wait for socket readiness and resume at the
  first unsent byte. This prevents duplicate events when the reader falls
  behind. Rebuild Flycast and Mednafen to pick up the native writer.
- N64 startup waits for the first debugger stop before releasing the
  initial pause. When a host or bridge exits during launch, check
  `startup_exits` in the failure details for any observed exit status.
- Xbox snapshot submission and polling share one ten-second deadline.
  A slow submission no longer triggers a separate five-second timeout.
- Rebuild Dolphin to verify speed changes under settings contention.
  The host retries the readback within the original operation deadline
  and sends the speed change only once.
- Update the PC-98 MAME plugin with the bridge. A frame halt now exposes
  stable registers even before the next instruction callback. New pairs
  stage device state in one stream while preserving the named ZIP entries.
  Older pairs can still exchange individual files.
- The Control schemas name the expanded stepping and launch choices
  `StepUnitV2` and `LaunchExecutionProfileV2`. Use `vertical_interrupts`
  or `instruction_recording` only on hosts that advertise them. The
  `tap` timing schema lists the two supported units, `frames` and
  `input_polls`. Unsupported timing still returns `bad_params`.
- Reconnect a replacement Windows controller to the existing listener.
  The openMSX bridge bounds stdin writes and advertises cancellable stepping
  on Windows. Use status to verify the halt and released inputs after a tap.
- Match Dolphin's normalized boot path when checking a recording launch.
  Flycast marked saves recheck the same export directory before using a
  Windows drive path. PPSSPP supports headless OpenGL renderer checks with
  `EMUCAP_PPSSPP_HEADLESS_GRAPHICS=gles`. Software remains the default.
- Pin a multi-file regression with `regression add --content-id` and the
  managed `get_rom_info.rom_sha1` value. The runner checks it against the
  media identified before launch. NP2kai regression states keep their
  validated `.emucap.json` companion file.
- For hidden launches with `start_frozen=true`, select `nds_fixed_rtc` to
  drive the DS clock from emulated time, or `instruction_recording` on N64
  to fix PI/SI interrupt timing with RSP HLE. The timing settings are part
  of the recorded runtime identity. Normal launches retain their clocks.
- Rebuild optional cxd4 with the patched Rice bundle on Windows. Rice now
  skips empty texture rows. Existing 0024 VI captures remain readable.
- Managed N64 launches keep save RAM, Controller Paks and native states
  in a fresh directory per launch. Existing global saves stay untouched.
  Rebuild Mupen64Plus with patch 0026 for stable new Controller Pak IDs
  during HLE instruction recording and repeatable cxd4 runs.
- A refused savestate probe reports `error_code=unsafe_halt` in the
  corresponding regression case or determinism result. Check the halt
  before retrying. The controller leaves CPU advancement to the caller.

- Rebuild Mednafen and both MAME profiles. Mednafen checks restored Mega Drive,
  Neo Geo Pocket and WonderSwan clocks, audio offsets and Saturn display bounds.
  MAME checks PC-98 screen geometry before resizing its buffers.
- Retry a refused save at a safe halt using the same unused path. If a save
  request timed out or lost its connection, inspect the session and any existing
  file first. Trusted external saves still load without registration.
- Replay CLI regression cases for Mednafen cartridges using the file SHA-1.
  Cases with an existing Mednafen MD5 identifier continue to work.
- Control finds adapter launchers relative to its executable. Set
  `EMUCAP_REPO_ROOT` if the executable lives outside the installation.
  Reading status preserves the previous controller’s lease after it exits.
- Recording and audio exports recheck the selected directory before writing.
  An incomplete recording with an invalid frame range now records a failure
  and retains the observed counters. PC-98 disk mismatch errors omit hashes.
- Release xemu controller input on disconnect. If xemu cannot confirm release,
  stop that generation before continuing.
- Rebuild Flycast and Mednafen to use the shared recording transport. Flycast
  can still read captures from the earlier fixed-clock build.
- Verify the PPSSPP executable and asset tree with CMake on each host.
  Keep recording metadata with packaged Flycast, DeSmuME and MAME hosts.
- Create private recording archives and restore directories with the current
  user's permissions from the start, including elevated Windows sessions.
- Use the same relative firmware names in PC-98 recording manifests on all hosts.
- Resume an interrupted PPSSPP WebSocket transfer on the same connection.
  Keep the original request ticket, exchange deadline and polling limit.
- Resume interrupted recording reads on the same connection. Keep the
  received bytes, the original deadline and cancellation checks.
- Save each recording progress report together with its phase. Readers
  see the matching frame and event counts when recording begins.
- Save an explicit recording refusal in three writes when no progress,
  received data, errors, snapshots or terminal readout require more work.
  Keep the session blocked when a failure after progress or a malformed
  first event leaves cleanup uncertain.
- Initialize PPSSPP's Game Sharing and HTML viewer pointers before the
  first save. Loading a save still restores the stored addresses.

- Rebuild PPSSPP for repeatable headless sessions. Kernel libc time now
  agrees with the fixed RTC at boot, reset and load. A game can still
  retain a previous date in its own memory.
- Managed Linux PPSSPP launches prefer a private memory file for guest RAM.
  If only POSIX shared memory is available, startup checks that the full
  mapping fits before the first guest access.
- Stage up to eight verified PPSSPP headless assets at once. Each launch
  still receives a private copy of every asset.
- Rebuild PPSSPP before making new managed hardware saves. Supported
  single-sample profiles save color, depth, stencil and presentation
  history. Use the same backend and settings to restore them. Keep the
  previous producer for older hardware saves. See the
  [restore requirements](adapters/ppsspp/README.md#operational-notes).
- Send short broker messages with their delimiters and flush each bridge
  reply. A cancelled tap can now save its release timestamp with the
  final cleanup record after the emulator confirms a frozen stop.
- Start a managed producer on a dedicated broker with
  `EMUCAP_BROKER=1` and `EMUCAP_BROKER_MANAGED=1`. Restart Control with the
  same session and check the exact launch ID. The
  [openMSX setup](adapters/openmsx/README.md) describes the tested profile.

- Combine timestamp updates for rapid repeated status and memory reads
  and empty event polls. After a controller crash the last saved response
  time may trail by up to 250 ms. Every request still reaches the emulator.

- Mesen can collect up to 64 CPU breakpoint hits in a single
  `debug(operation="observe_breakpoint")` call. The result carries callback
  clocks, registers, requested memory snapshots and the reason for stopping.
  Check `debug(operation="describe")` for support.

- Reduce session file writes for managed `step` calls. The controller saves
  ownership before dispatch and commits the final response with cleanup.
  Each intervening request still checks the current owner. A missing or
  mismatched operation marker blocks further steps.
- Rebuild Mesen, Mednafen and Dolphin after updating. Each adapter now applies
  one `0000-baseline.patch` followed by any later patches. Existing
  recordings retain their original build identities. Use `build.sh --print-patchset`
  to inspect the local digest without compiling. Dolphin on Windows also
  restores patch targets when reusing a checkout.
- Skip inactive GBA interval tags in Mesen while keeping the history needed
  for the next recording.
- Trace GBA EWRAM instructions and NES NROM internal RAM opcodes back to
  their recorded writes across consecutive Mesen windows.
  RAM writer lookups for GBA, NES, GB, GBC and SNES also read
  `pack-recording` archives and accept
  `--from-ordinal` to page through later executions.
- Launch standalone GB and GBC with `execution_profile="repeatable"` to
  start at the first boot instruction with fixed RAM and a fresh MBC3 clock.
  Rebuild the pinned Mesen host and restart the Control MCP. Ordinary
  launches keep Mesen's randomized power-on settings.
- Give a macOS process up to seven extra seconds to exit when the kernel
  reports that shutdown is in progress. The stop command still verifies
  that the original process exited.
- Query and compare SNES PPU campaign archives directly with the existing
  lookup and comparison commands. Each packed input requires its manifest
  chain and can also be checked against its archive digest. No extraction
  directory is needed.
- Run managed Mesen without a desktop using `launch(..., display=false)`. The
  launch plan recommends this mode and the host reports it in
  `status.launch_start.headless`. Omitting `display` keeps the GUI. Rebuild
  the pinned Mesen host and restart the Control MCP after updating.
- Keep the current session usable when a temporal operation is cancelled
  locally before the first admission write. A missing producer reply still
  blocks subsequent mutations.
- Compare verified, decoded SNES pixel and display writer records across
  hosts. The `packed` counts preserve differences in compression without
  reporting a change to the emulated frame.
- Stream consecutive Mesen SNES OBJ reads losslessly into ordinary v2 recordings.
  Selecting both frame markers and OBJ reads on a qualified runtime allows up
  to 1,000,000 expanded events and 320 MiB. A filtered event stop now waits for
  the requested class even when a frame ends first.
- Add `emucap pack-recording` and `restore-recording` for private, streaming
  tar.zst archives checked against the original recording manifest digest.
- Restrict MCP-selected host paths to explicit operator roots. Control memory-file, declared
  battery, recording movie/external-save and snapshot-copy imports, bounded regression suite/case
  staging, and Tracking artifact hashing now require
  `EMUCAP_MEMORY_IMPORT_ROOT`; Control and Tracking file exports require
  `EMUCAP_EXPORT_ROOT`, an existing parent, and a fresh destination. Calls without path options
  still return inline results, and inline `write_memory.hex` remains available. NP2kai state saves
  also reserve and publish their `.emucap.json` companion without replacing caller data; repeated
  instruction snapshot keys remain observation-only. Mesen and Dolphin state-save staging no
  longer removes a pre-existing caller-derived entry; rebuild Dolphin against the updated pinned
  patchset. Xemu distinguishes the MCP-owned empty reservation from a replaceable state container.
  Neo Geo and Nintendo 64 native saves stage in exclusive temporary directories, and common atomic
  publication cleanup no longer removes a colliding entry it did not create.
- Verify native instruction streams across adjoining recording windows and compare the complete
  observed dispatch sequence across independent launches with `compare-instruction-campaigns`.
  Saturn master SH-2 campaigns start at a frame boundary. SNES 65816 and SPC700 use separate
  dispatch streams and clocks.
- Replay standard Nintendo 64 port 0 controller reads with a 32-bit button and stick value.
  The bounded response history reports which queued values reached the PIF response buffer.
- Resolve Game Boy and Game Boy Color breakpoint, trace and call-stack ROM banks from the
  native address mapping. This includes banked ROM0 in standard MBC1 mode 1.
- Report the native ARM or Thumb opcode observed at Nintendo DS interpreter stops on ARM9 and
  ARM7. Execution breakpoints capture the prefetched instruction. An instruction step reports
  the opcode that the decoder consumed and its dispatch-start scheduler tick.
- Record IA-32 decode attempts on the NP2kai PC-98 backend with consumed instruction bytes,
  REP iteration counts and faults. Preserve the uPD4990 timer deadline on restore and bind
  recording to the HDI bytes copied before launch.
- Record pure-interpreter R4300 dispatches, including executed branch delay slots, between
  N64 rendered-task callbacks. Each window binds the loaded core, plugins, data and ROM.
- Record Nintendo DS ARM9 and ARM7 dispatches individually or in scheduler order between
  VBlanks. Receipts verify independent CPU counters and ticks, including idle intervals.
- Record MAME Neo Geo MVS, AES and CDZ primary M68000 dispatch intervals between screen
  frame boundaries. The recorder binds the loaded ROM regions, firmware, media and host binary.
  The region inventory is available through `get_rom_info`.
- openMSX host API 8 records Z80 instructions and their EmuTime ticks between VDP frame
  boundaries. Recording receipts bind the host binary, patch set, media and firmware.
  Rebuild the native host, Rust bridge and Control together.

## 1.1.0

### Added
- Add N64 analog-stick input and exact `input_polls` stepping/tap timing through the existing
  `step` and `tap` tools.

### Changed
- Make explicit `tap` timing exact: guest progress is `press_frames + after_frames`, with no
  hidden release frame. Omitted frame timing defaults to 2 held frames and 1 released frame.
- Enforce the limits published by `status` for synchronous advances, analysis, recording and
  transport input. Longer workflows use multiple bounded terminal operations.
- Keep public validation and native package workflows manually dispatched.

### Fixed
- Authenticate managed xemu QMP and GDB peers before either native frontend opens. xemu host API 4
  binds the new transport to its bridge; rebuild the producer and bridge together.
- Mutually authenticate every managed producer and its direct Control or broker listener before
  capabilities, ownership or ordinary requests. Per-launch front keys are role- and port-bound;
  hello no longer carries reusable credential material. Rebuild native adapter hosts and restart
  Control and broker together.
- Reject symlink, special-file, oversized and replacement races across snapshots, dumps, recordings,
  media graphs and published bundles. Output replacement remains atomic and generation-owned.
- Bound broker admission, adapter transports, event queues, debugger points and tracking queries;
  cancellation and disconnect retain ownership until native cleanup completes.
- Match Windows content aliases by filesystem identity, keep openMSX disk-state scratch paths short,
  and bound fragmented PPSSPP and PCSX2 control reads without losing cancellation.
- Repair Windows and Linux native build closure for Dolphin, PPSSPP and PCSX2, including PCSX2 Qt
  plugins and the declared Rust 1.88 toolchain floor.
- Authenticate reused native CI inputs and release assembly provenance, and pin third-party Actions
  by immutable revision.

## 1.0.0

### Changed
- Establish the stable 1.x MCP, CLI and versioned-record compatibility policy.
- Provide core binary packages for Windows x64, Linux x64 and Apple Silicon.
- Separate the project overview from the agent installation and operation guide.
- Update native adapter patch stacks. Rebuild adapter hosts and bridges together;
  Dolphin and Mupen64Plus now use host API 8.

### Fixed
- Publish newly generated Xbox EEPROM files only after writing is complete.
- Release TCP listeners, handshake sockets and worker threads with their connection.
- Preserve native memory-writer exclusion and pure observation across memory batches.
- Apply pacing changes through the native emulator and keep control responsive at
  minimum speeds, including cancellation and input release.
- Bind abandoned capture recovery to its staging directory and ownership record.
- Preserve profile hashes across Windows checkouts and use native directory publication.

## 0.18.0

### Added
- Xbox host API 3 adds frozen native RAM batches with ordered, overlapping ranges and an NV2A
  writer barrier. Rebuild with `adapters/xemu/build.sh`.
- openMSX frozen `read_memory_batch` reads multiple validated ranges in one native command and
  reports a native stop boundary (`runtime_generation`, `stop_epoch`, `memory_mapping_epoch`).
- Agent-controlled openMSX host pacing through `debug` operation `execution_speed`: arbitrary
  supported percentages or unlimited speed, with native readback and preserved execution state.
- Common batch and pacing contracts: adapters advertise `memory_batch_capability` and
  `execution_speed_capability` with the method; Control admits requests against them before
  forwarding, verifies replies, and returns `busy` for pacing changes during another operation.
- NP2kai, MAME PC-98, MAME Neo Geo, Mesen2, Mednafen, Flycast, Dolphin, DeSmuME, PCSX2,
  PPSSPP and Mupen64Plus advertise `read_memory_batch` and `execution_speed`. Dolphin, DeSmuME,
  PCSX2 and PPSSPP `status` now report `frame`.
  NP2kai paces its own frame loop; MAME keeps its native governor with a maintained throttle hook.

### Changed
- Compact, self-contained agent guidance uses live tool metadata for memory and CPU selection;
  recording setup and interpretation are available through `debug(operation="describe")`.
- NP2kai frame steps, input pulses and pointer moves follow the pacing policy (launch default 100
  percent). Set `unlimited` for maximum-speed stepping. A paced advance that would outlive its
  host budget returns `interrupted` with `reason: "host_deadline"` and the reached count.
- NP2kai and MAME `read_memory` read without device side effects where the native view allows it,
  so PC-98 graphics VRAM reads no longer drive GRCG/EGC latches.
- openMSX requires host API 6 (patch 0005); rebuild the native host with `adapters/openmsx/build.sh`.
- MAME and NP2kai builds scrub Homebrew toolchain overrides like the other native adapters.
- Mesen2 requires host API 5 (patch 0014). Mesen launches are silent unless `sound:true`, and
  Mesen `read_memory` uses the debug view. `freeze_policy.savestate_safe` moved to the dynamic
  status field `halt_savestate_safe`.
- Mednafen frame steps, deferred frame operations and probes follow the pacing policy, and
  `pause` from a running guest stops at the current frame boundary instead of one frame later.
  The build scrubs Homebrew toolchain overrides; rebuild with `adapters/mednafen/build.sh`.
- Flycast paces on a host clock over generated audio samples instead of the audio device, so
  pacing no longer depends on an audio backend. Frame steps park at the reported vblank and a
  pause from a running guest parks at the current vblank; both previously ran one more frame.
  Rebuild with `adapters/flycast/build.sh`.
- Adapter builds run their git commands without fsmonitor, whose daemons held the build lock.
- Dolphin requires host API 7; a budget-stopped advance reports `reason: "host_deadline"` instead
  of `deadline`. Dolphin builds configure from a fresh CMake cache with the bundled fmt.
- DeSmuME paces at the DS refresh rate instead of a fixed 60 frames per second and builds
  optimized; a frame step that spends its host budget returns `interrupted` with
  `reason: "host_deadline"` instead of an error. Rebuild with `adapters/desmume-nds/build.sh`.
- PCSX2 requires host API 7; a budget-stopped frame advance reports `reason: "host_deadline"`, and
  a launch whose PINE socket path exceeds the Unix socket limit is refused with that reason.
- PPSSPP headless debugger sessions are now paced at 100 percent instead of running unthrottled;
  set `unlimited` for the former behavior. Rebuild with `adapters/ppsspp/build.sh`.
- Mupen64Plus requires host API 6 (core patches through 0007); a pause or speed change no longer waits out a
  slow limiter sleep, and a budget-stopped frame step returns `interrupted` with
  `reason: "host_deadline"` instead of an error. Rebuild with `adapters/mupen64plus/build.sh`.

### Validation scope
- Batch reads and pacing are implemented across the advertised adapters. Runtime checks cover
  selected games and profiles; exhaustive fault, output and platform qualification continues.
  Further snapshot presentation-history work, including Mednafen integration, remains open.

### Fixed
- N64 native snapshots preserve interrupt-jitter state. Native M64P file loads validate and retain
  their input before releasing the frozen guest, so rejected inputs preserve RAM and registers.
  Legacy snapshots lack the historical jitter sequence; PJ64 and slot imports retain their
  existing behavior. Rebuild the maintained Mupen64Plus host and bridge together.
- Native pacing anchors reset after actual debugger/frame parks, preserving the first resumed
  interval at low speed. Repairs cover MAME, DeSmuME, Mupen64Plus, Mednafen and Flycast.
- Pacing requests reject concurrent operations before waiting on the session lock. Native pacing
  mutation failures close unverified control sessions while preserving the last confirmed policy.
- DeSmuME, PCSX2 and PPSSPP memory batches use one native acquisition per request.
- PPSSPP reports network-governed pacing before local limiter settings.
- Flycast loads a saved state deterministically. A frozen stop now parks at the end of the SH4
  timeslice instead of inside the vblank scheduler callback, where a load let the scheduler finish
  the tick with the pre-load timeline; the same state gave different guest memory and input
  outcomes from run to run. A state saved by an earlier build, which lacks the pending scanline
  event, gets it rescheduled from the restored video state on load. Rebuild with
  `adapters/flycast/build.sh`.
- MAME Neo Geo CD (`neogeo_cd`) supports native `save_state`/`load_state` and therefore `probe`.
  Shared MAME patch 0008 registers the CD controller state, marks CDZ save-capable and keeps the
  Neo Geo post-load hook off the audio ROM bank the CD models lack. Rebuild MAME with
  `adapters/mame-neogeo/build.sh` and `adapters/mame-pc98/build.sh`.
- WonderSwan `status` lists its input buttons (X1–X4, Y1–Y4, A, B, Start); it previously offered
  none although `set_input` accepted them. Rebuild Control and reconnect.

## 0.17.1

### Added
- openMSX disk launches expose frozen drive-A insertion/ejection through `change_media`.
  Inserted images are copied into the managed generation and optional SHA-1 preconditions
  apply to the imported bytes. Outgoing disks are exported with guest writes for recovery
  and reinsertion; state restore also returns the outgoing disk export. Empty-drive saves
  are rejected before serialization. Rebuild Control and the openMSX bridge and reconnect;
  the maintained native host remains API 5.

## 0.17.0

### Changed
- Ordinary button/key input uses `tap`. Mouse movement, clicking and dragging now use the
  `pointer` drawer; persistent input, touch, running-time pulses and `hold_until` use `debug`.
  The `input_control` MCP tool is removed. Refresh the Control connection and discover the new
  routes; operation arguments, capability checks and execution/cleanup contracts are unchanged.

### Fixed
- openMSX disk snapshots include native machine state and snapshot-time disk bytes in one
  atomically published file. Restore uses a current-generation disk copy, verifies the native
  checksum and retains the original frozen machine until the candidate passes validation.
  Rejected candidates preserve the original session. Legacy disk states restore only when the
  unchanged admitted source matches the saved disk checksum; historical media paths are not used.
  DSK checksums include buffered guest writes, and command timeouts close the XML channel so a
  late reply cannot be mistaken for a rollback response. Rebuild the maintained openMSX host
  (API 5), bridge and Control, then reconnect Control before planning a new launch.
- openMSX frozen screenshots retain the latest completed VDP raster during unthrottled execution.
  Capture reports native raster identity separately from the halted PC and frame/cycle; stale or
  unavailable rasters, including immediately after restore, are rejected without advancing the guest.
  Rebuild the maintained openMSX host (API 5), bridge and Control together.
- openMSX breakpoint events preserve multiple ordered snapshot ranges, and the contract registry
  covers the supported MSX, MSX1, MSX2 and MSX2+ profiles. Button metadata reports the actual system.
  Managed debugger integrity failures retain their original reason before generation shutdown.
  Rebuild Control and the openMSX bridge.
- macOS managed stop recognizes the OS-reported exit of an unreaped child instead of reporting
  an unknown process identity. Other process-observation failures remain fail-closed.
- PPSSPP revalidates the primary texture after selecting a matching secondary-cache entry.
  Repeated draws in the same texture sync domain no longer fall back to stale primary pixels,
  fixing menu-return glyph corruption. Rebuild the maintained PPSSPP host.

## 0.16.4

### Fixed
- PPSSPP screenshots preserve an existing CPU halt and read the PSP display framebuffer at
  480×272, excluding host UI and postprocessing. Native readback owns each result through PNG
  encoding; failed, cancelled, timed-out, or replaced-stop requests cannot return stale images.
  Rebuild both the maintained PPSSPP host and Rust bridge. Unbuffered hardware rendering that
  exposes only a host backbuffer is rejected instead of returning a misleading capture.
- Mednafen frame steps and probes remain frozen at the completed frame boundary instead of
  executing an additional frame. Screen capture occurs before the boundary is serviced, so
  observations refer to the frame just completed. Rebuild the maintained Mednafen host.

## 0.16.3

### Added
- Mesen SNES can issue retained instruction-halt snapshot receipts independently of recording.
  Receipts bind exact artifact, launch/generation, saved-byte digest, CPU halt and clock domains;
  `snapshot_receipt` revalidates the retained snapshot after reconnect or producer restart.
  Snapshot export and interrupted outcome recovery preserve the producer-owned evidence.

### Fixed
- Mednafen PSX restoration discards stale destination device clocks and GPU presentation state
  before execution continues from a debugger halt, preventing post-load assertion failures.
- Mednafen Mega Drive states preserve CPU, scheduler, VDP, sound and controller clock origins.
  PSG restoration no longer advances the abandoned timeline. Rebuild the maintained Mednafen host.
  Legacy frame states remain supported; old instruction snapshots lack the omitted timing data.
- NP2kai propagates state-file I/O and native restoration errors, preserves high-resolution timer
  events and divider phases, and rejects unmapped events during serialization. Failed loads
  invalidate old presentation without promising rollback. Rebuild the maintained NP2kai core;
  its exact-core state identity rejects incompatible older snapshots.
- PPSSPP state loads acknowledge completion only after the native CPU is frozen and no longer
  resume a previously running caller. Unresolved state operations do not automatically resume;
  timeout does not imply cancellation. Rebuild the maintained PPSSPP host.
- Snapshot capability changes participate in the status capability revision.

- Dolphin frame and instruction stepping follow the shared 5,000-count, 250-second operation
  limits. Long requests emit progress; disconnection cancels the advance and joins cleanup before
  another session starts. Rebuild the maintained native adapter (host API 5).
- PCSX2 frame stepping and probes follow the shared 5,000-frame request limit and 250-second
  operation budget. Native replies report actual progress and interruption; pending frame work is
  discarded before returning frozen. Rebuild the maintained PCSX2 host (host API 5).

## 0.16.2

### Fixed
- Relocated Control binaries discover adapter repositories from runtime configuration and location,
  never from the build machine's embedded checkout path.
- Git checkouts preserve native patch bytes, including DeSmuME hunks with upstream CRLF endings,
  so the committed patch stacks continue to match their pinned SHA-256 values.
- Mesen native-halt state I/O now requires a proven main-CPU instruction boundary. PPU/frame,
  cycle, idle, and breakpoint halts reject save/load before file access or guest mutation instead
  of restoring a machine under an unfinished native instruction. Explicitly step one instruction
  and verify the safe halt before retrying. Exact frame stepping keeps its original terminal point.
- MAME PC-98 saves now prepare device buffers and preserve items after empty arrays. Load and probe
  share postload handling: callbacks run only when device data was restored, including correct
  handling of empty legacy items. Memory-only loads leave unrelated device callbacks untouched;
  failed output writes close staged files before cleanup. Rebuild the maintained MAME host.
- Pinned MAME sources include their directly used standard-library declarations for current
  compilers instead of relying on transitive includes.
- Windows all-target builds include the environment-restoration helper used by composite media
  launch tests; platform-only helpers and Mesen parameters no longer produce Windows warnings.
- Managed file publication uses one replace-existing, write-through Windows operation instead of
  temporarily removing the destination. No-follow reads validate the opened Windows disk handle
  and reject reparse points rather than treating matching length and modification time as identity.
- Licensing and adapter documentation describe the maintained openMSX native patches and evolving
  DeSmuME patch stack. Operational guidance reflects DeSmuME's shared ARM9/ARM7 scheduler and exact
  VBlank frame step, and directs surviving managed bridges through reattachment after a Control drop.

### Changed
- Maintained Mesen SNES no longer advertises frame-state recording until its native format can
  preserve PPU-frame continuations. Next-frame and repeatable reset-release recording and terminal
  PPU observations remain available independently. Rebuild the maintained Mesen host.
- The maintained Linux and Windows Zig cross-check uses the locked release dependency graph and
  rejects compiler warnings; its explicit `all-targets` mode also covers tests and examples.
- Rust build instructions use the locked Cargo manifest's complete binary inventory.

## 0.16.1

### Fixed
- The source lockfile now selects non-yanked `chacha20` 0.10.2, so packaging no longer warns about
  the previously locked 0.10.1 release.
- Repository-built Rust adapters now report the source revision embedded in their own binary
  instead of trusting a launch-time environment value. PPSSPP and PCSX2 also include the build and
  managed content path in their hello identity, so live status no longer degrades to an unknown or
  incomplete adapter identity.
- Status now gives one lifecycle answer after an exact managed stop: completed terminal history
  reports `launch_allowed` in both task entry and the retained runtime capsule instead of leaving
  stale missing-lease advice that tells agents to inspect an already returned lease.
- Native atomic probes now have their terminal runtime state and exact read length verified by
  Control before success is returned. Mesen probes now stop at the sampled boundary instead of
  resuming free-running execution after the response, and scalar Mesen state groups such as
  `frameCount` remain projectable through the common group filter.
- Native atomic probes now also require a defined terminal status and an exact completed-frame
  count. The PC-98 MAME probe reports that evidence explicitly, and unavailable library-level probe
  calls fail before an unadvertised wire request is sent.
- PlayStation Mednafen state loads and resets issued from an instruction-bound halt now discard
  the pre-replacement CPU timestamp and pipeline before resuming at the restored boundary. The
  request completes only after that boundary is serviceable, preventing the next frame step from
  aborting the emulator or dropping the control connection.
- Mednafen `get_state` now applies case-insensitive runtime register-group filters, advertises the
  available group names in `status.state_groups`, and rejects unknown names before returning state.
- CPU-aware debug calls now resolve canonical targets and aliases from the connected generation's
  `status.cpu_targets`; disassembly modes are validated per target, and `get_state` projections are
  checked against `status.state_groups` before results are returned. Maintained single-CPU adapters
  now advertise their real target instead of silently accepting arbitrary selectors.

### Added
- PPSSPP now provides bounded `find_pattern` and an atomic state-load, exact-frame, frozen-memory
  `probe`. PCSX2 now provides the same atomic probe over its existing frozen state and native frame
  operations. Both are advertised only as working methods; speculative `planned_methods` metadata
  has been removed.
- Control now supplies the same atomic `probe` on validated adapters that already provide pause and
  resume, frozen state restore, exact frame step, and bounded memory read. The whole sequence holds one link
  lock, preflights an otherwise unbounded memory range before state mutation, validates every frozen
  boundary, and is removed from live status if any dependency is downgraded. Regression and
  bisection use the same executor rather than bypassing it with a native-only wire call.

## 0.16.0

### Added
- Added a managed original Xbox path based on a pinned xemu fork. It provides isolated machine
  generations, controlled pre-first-instruction start, bounded QMP/GDB control, CPU memory and
  debugging, exact frame and instruction stepping, explicit audio output with a silent default,
  native-safe button and analog input, screenshots, reset, and optical-disc replacement. Analog
  sticks and triggers are exposed only through live per-port axis capabilities; invalid ranges and
  conflicting full-trigger aliases fail before mutation, while empty state returns native ownership.
  A representative game XISO
  reached game-visible menus and responded to injected confirm and directional input; audible output
  was also observed with `sound:true`. Startup now retries a listener that has not emitted its QMP
  greeting yet without accepting malformed protocol data. Frame stepping now consumes its terminal
  GDB stop before any post-continue QMP query, preventing immediate watchpoints from poisoning the
  control connection. The pinned host patch preserves existing QEMU big-lock ownership during TCG
  watchpoint re-entry and defers BQL-held x86 interrupt-access stops until the matched access has
  completed. Ordinary MTTCG watchpoints now retranslate one instruction without invalidating their
  still-executing translation block, instead of aborting or stalling the host. Instruction stepping
  reports watchpoint and exec-breakpoint preemption instead of consuming it. Disassembly uses the
  absolute CPU address view, while controlled launch advertises the exact x86 reset linear address
  separately from the segmented EIP register. Decoder lookahead is bounded at the selected address
  space, so the valid `0xfffffff0` reset vector remains disassemblable. The `main` memory view now
  uses xemu's physical-RAM mode for complete bounded reads, writes, searches, and dumps, restoring
  virtual CPU addressing before every terminal response instead of failing on an unmapped
  `0x80000000` page. Frozen state save/load now publishes a generation-bound container over the
  internal VM/HDD snapshot, complete EEPROM bytes, exact current disc, host build, machine inputs,
  and controller topology. Load verifies QMP/GDB serviceability and restores the prior frozen
  snapshot on failure; foreign generations and changed media fail before snapshot mutation. A
  negotiated debug probe composes one exact state load, bounded frame advance, and frozen memory
  read without a caller-latency gap, preserving breakpoint preemption and identifying the exact
  state-container bytes it consumed.

### Changed
- Original Xbox capability metadata no longer exposes obsolete duplicate controls or optional
  instrumentation as `planned_methods`; the live method list and negotiated drawers are the whole
  callable surface for that generation.

## 0.15.1

### Fixed
- PC-98 MAME state restore now refreshes discovered input fields, reapplies persistent holds, and
  keeps request-local adapter failures from tearing down the bridge connection. A frozen
  `change_media` → `load_state` → input or status sequence therefore remains serviceable.
- PC-98 state-load responses now disclose that mounted media is external to the state bundle and
  no longer claim deterministic replay unless the caller provides and verifies the media identity.

## 0.15.0

### Added
- Added an explicit NP2kai compatibility backend for PC-98 `.hdi` media that MAME cannot model
  faithfully. It runs a pinned, license-audited libretro core in an emucap-owned headless profile
  and exposes the standard PC-98 Control/Debug surface with capability-reported device limits,
  identity-bound states, and verified `hdd0` replacement.
- Mednafen Mega Drive sessions can opt into repeatable reset-origin recordings. A disposable home
  captures a bounded pre-instruction guest state and restores it with declared non-savestate
  controls before reset and dense movie input, without clearing ordinary Mednafen saves.
- Maintained Mesen SNES sessions can explicitly preserve a frozen frame-boundary state as a
  producer-managed receipt and use its opaque ID as the origin of an atomic bounded recording
  window. The transaction requires a dense input movie, publishes the exact initial state in the
  bundle, and leaves ordinary save/load and recording behavior unchanged.
- PCSX2 managed sessions can now inspect and replace the two main `.ps2` memory-card slots through
  the generic frozen-only `change_media` contract. Busy-card rejection, rollback status, writable
  attach-time identity, target-slot isolation, and PCSX2's guest-visible reinsertion delay are
  reported without hidden guest-time advancement.

### Fixed
- PC-98 now exposes numeric-keypad inputs as `kp0` through `kp9`, keeps them distinct from the
  ordinary digit row, accepts common MAME/keypad aliases, and reports only callable canonical names
  in the runtime `input_buttons.available` list.
- Mesen frame steps now stop at a main-CPU opcode boundary suitable for native savestates, allowing
  a frame-boundary receipt without serializing a half-executed instruction. Recording cleanup also
  distinguishes input ownership that was never acquired from ownership whose release is unknown.
- Generated Mesen work trees disable Git fsmonitor so a detached repository daemon cannot inherit
  and indefinitely retain the adapter build lock.

## 0.14.6

### Fixed
- Managed CUE, GDI, CCD, TOC, and M3U launches now bind a SHA-256 identity over the entry and every
  loader-declared member before starting the emulator. This includes Mednafen's implicit SBI
  sidecar. `get_rom_info` reports the pre-launch identity bound to the managed generation instead of
  treating a layout identifier, descriptor-only hash, or later mutable source read as that identity.
- Composite-media admission now rejects path escape, symlinks in any member component, special or
  empty files, self-reference, ambiguous CloneCD metadata, malformed track boundaries, oversized
  graphs, and excessive playlist recursion before guest execution.
- Selecting a descriptor no longer authorizes or probes every file under its directory. `launch_plan`
  discloses an exact bounded member set for review before metadata, content, or hashes are read;
  nested M3U descriptors reveal one approved frontier at a time, and direct launch without the
  server-produced approval fails before changing a runtime generation.

## 0.14.5

### Added
- Maintained Mesen SNES recordings can opt into exact modes 0–6 tiled-background character-data
  VRAM-word fetches, with producer-declared address, layer, and scanline filters and exact
  occurrence stops. The event does not claim final compositing or displayed-pixel contribution.

### Fixed
- SNES OBJ, CGRAM, and BG-fetch records now take scanline, dot, and horizontal-clock coordinates
  from the live PPU counters instead of a debugger state snapshot that could be stale.
- Tracking and regression identifiers now reject path syntax and punctuation before filesystem
  access, missing runs return stable `run_not_found` errors, and stored record identities must
  match their managed paths.
- Managed ledger, dump, regression, recording, and legacy-bundle members reject symlink escapes,
  oversized metadata, and identity or size mismatches. CUE launches require a closed regular-file
  graph under the CUE directory, PC-98 state ZIP extraction is bounded, and explicit JSON offloads
  replace their destination atomically without following a destination symlink.
- Screenshot, state, runtime-copy, and regression payload writes now use collision-resistant
  sibling staging and atomic replacement; file-backed screenshots and debugger output are bounded,
  large state hashes are streamed, and PC-98 trace reads inspect only a bounded tail. Emulator build
  sidecars, openMSX session manifests and screenshots, and diagnostic PID files are also read through
  bounded regular-file paths; standalone Neo Geo scratch directories no longer reuse a PID-only name.

## 0.14.4

### Added
- Expanded the baseline debugger surface with exact Mesen main-CPU instruction stepping, exact
  VBlank-boundary frame stepping for Nintendo DS and PSP, frozen best-effort call stacks for GBA,
  Nintendo 64, Neo Geo, and PSP, and bounded Dolphin read/write watchpoints and native reset.
- Recording event classes can opt into producer-advertised transaction or observation scopes.
  Omitted overrides preserve each producer's existing default, and invalid selections fail before
  guest mutation.
- MCP discovery now states that `write_memory` accepts either inline hexadecimal data or a bounded
  raw-file slice on the MCP host.

### Fixed
- Mesen runtime refresh now preserves battery saves and other portable data. Repeatable SNES
  launches use a separate disposable profile instead of clearing the ordinary emucap profile.
- PPSSPP frame stepping preserves native debugger stop reasons, and Mednafen breakpoint handling
  preserves the requested address identity and terminal execution provenance.
- WonderSwan reset-origin recording now arms its native reset guard without requiring an address
  space that the event does not have.

## 0.14.3

### Added
- PC-98 launches can select a PC-9801-26K or PC-9801-86 C-bus sound board independently of
  host audio output. Omitting the option keeps the sound slot empty, and launch planning reports
  the available choices and ROM requirement.

### Fixed
- PC-98 managed and legacy launches now honor explicit audio independently of display visibility.
  Silent-by-default probes remain silent, while `sound:true` uses MAME's host-selected audio
  provider without implying that a C-bus sound board or its ROMs are installed.
- PC-98 save states now preserve and restore the last presented raster image without advancing
  guest time, preventing a restored frozen state from displaying a stale black frame.

## 0.14.2

### Added
- Added capability-scoped relative pointer movement, left/right/middle clicks, and drags for
  PC-98. Each operation advances an explicit number of guest frames, releases transient buttons,
  and returns frozen without replacing native input ownership after completion.

### Fixed
- PC-98 managed launch now enables the MAME mouse device and establishes a real GDB interrupt
  before reporting its initial frozen state, instead of mistaking the initial stop reply for a
  completed pause.

## 0.14.1

### Added
- Added an opt-in Mesen SNES event for bounded CGRAM renderer lookups. Its payload distinguishes
  shared pre-routing, main-screen, and sub-screen reads without claiming final display contribution,
  and supports capability-scoped filters and exact occurrence stops.

### Fixed
- Exact Mesen steps now let pausing debugger stops preempt the requested advance. The response
  returns frozen interruption evidence while preserving the breakpoint and its hit event instead of
  continuing past the stop.
- Partial-frame recording stops now read terminal memory and state at the actual frozen terminal
  frame, so published terminal members and manifest coordinates describe the same guest position.

## 0.14.0

### Added
- Added opt-in controlled launch that returns at a frozen guest boundary, plus a capability-bound
  Mesen SNES execution profile for repeatable reset-origin recordings with explicit input movies.
  Maintained Mednafen systems now halt before their first guest instruction when controlled launch
  is requested, without claiming a repeatable initial-state profile.
- Added capability-scoped recording filters and occurrence stops. The maintained Mesen SNES profile
  can narrow OBJ-consumption reads by memory kind and address, then close the capture on an exact
  persisted matching occurrence without routing high-rate records through the live event queue.
- Added native Mesen power-cycle control and exact managed-generation discovery and reattachment.
  A returned generation can move to another control session only through its advertised
  `launch_id`, private reconnect capability, process identity, and returned lease.

### Fixed
- Mednafen managed launches now use a per-port emucap-owned home and stage canonical BIOS files from
  the shared emucap firmware inventory instead of reading or changing `~/.mednafen`.
- Recording preserves frame-domain terminal coordinates on interrupted and partial-frame paths,
  keeps a non-frame stop's own clock domain, and publishes only canonical terminal stop facts.
- Foreign or unverifiable runtime generations no longer become implicit cleanup targets. Runtime
  inventory reports the exact safe handoff action without requiring edits to session files.

### Changed
- Broker sessions no longer transfer control because a heartbeat is absent or time elapsed.
  Reconnection requires the same broker registration, or an already-returned front session and the
  same durable managed launch identity.

## 0.13.0

### Added
- Added opt-in bounded recording through the capability-scoped debug surface. A recording owns its
  guest-frame interval, returns frozen, and atomically publishes a validated, hashed evidence
  bundle. Negotiated capabilities cover reset-origin capture, warmup intervals, dense input movies,
  typed event classes and stops, event-aligned initial memory, and terminal memory or state without
  changing the default bounded request.
- Added capability-scoped input and debugger drawers while retaining memory access, disassembly,
  call stacks, the complete breakpoint lifecycle, event polling, exact `step`, and live media
  replacement as direct basic controls.
- Added final MCP 2026-07-28 stdio discovery and request metadata support while preserving the
  legacy initialization lifecycle.

### Fixed
- Mesen now separates the current halt cause from recording-boundary eligibility, keeps internal
  occurrence bookkeeping out of public event anchors, and reconciles terminal recording state
  after reconnect or cancellation.
- Direct sessions report the listener port actually selected by the operating system instead of
  treating the port-search base as the assigned endpoint.
- Nintendo DS disassembly and call-stack requests preserve explicit ARM9/ARM7 routing, and
  disassembly also preserves explicit ARM, Thumb, or automatic instruction-mode selection.

### Changed
- Recording event classes use generic producer contracts with exact per-class accounting. Mesen
  installs requested observation hooks only for the active bounded window, and unsupported
  Mednafen profiles remain unchanged.
- Consolidated persistent, real-time, and device-specific controls behind capability discovery.
  Exact `step` and `tap` return frozen; free-running waits are not exposed as basic MCP controls,
  and real-time input operations are named by their running terminal state.
- Runtime-advertised memory regions provide exact finite bounds where supported, and optional
  recording snapshots are admitted only inside those live bounds.

## 0.12.1

### Fixed
- A malformed, unreadable, or oversized `adapter-failure.json` now degrades exact crash evidence
  without blocking a new emulator generation when the ownership, process, and lease records still
  prove that the transition is safe. Corrupt ownership metadata remains fail-closed.
