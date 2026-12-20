# emucap — Mednafen (Saturn · PlayStation · PC Engine · PC-FX · Mega Drive · WonderSwan/WSC · Neo Geo Pocket/Color) adapter

Mednafen has no Lua like Mesen, so **we patch Mednafen and inject a socket
client (`emucap.cpp`)** — a C++ port of Mesen's `emucap-core.lua`. It connects to
emucap-mcp and serves the same NDJSON protocol, so the Rust side (TcpLink · tools
· MCP) stays unchanged.

**One binary handles Saturn (ss) · PlayStation (psx) · PC Engine (pce) · PC-FX
(pcfx) · Mega Drive (md) · WonderSwan/WSC (wswan) · Neo Geo Pocket/Color (ngp),
all of them.** Mednafen auto-detects the system from the loaded disc/
ROM, and at runtime emucap branches on `CurGame->shortname` ("ss"/"psx"/"pce"/
"pcfx"/"md"/"wswan"/"ngp") for system-specific behavior (address-space mapping · button table ·
endianness). The common debugger interface works where Mednafen exposes it. PCE
analysis defaults to the accuracy/debugger-first `pce` core. `pce_fast` is also
built, but since Mednafen provides no Debugger pointer there, the memory/register/
breakpoint family of tools is demoted to `no_debugger`. The patched NGP core has a
separate, intentionally narrow TLCS-900/H debugger described below; it does not inherit
the generic trace or call-stack claims.

Mednafen is GPL, so we do not vendor/redistribute it wholesale. Only our
additions (`emucap.cpp`/`.h`) live in this repository, and `build.sh` fetches
upstream Mednafen locally to patch and build it.

`patches/*.patch` change upstream Mednafen sources only and are applied in file-name order.
The [native patch series](patches/0000-baseline.patch) starts with `0000-baseline.patch`, which
includes the previous 102 patches through 0104. Use the next four-digit prefix
within the current series. The first change after a fold starts at 0001.
The `emucap*` sources in this directory are copied into the tree unmodified, so edit them
here. `build.sh` refuses a patch that touches an emucap-owned file.

## Mega Drive timing observations

`status.processor_clock_capability` advertises the native `md.m68k_clock` domain
in MC68000 clock periods. `get_state.processor_observation` captures the clock,
epoch and exception/interrupt/idle counters alongside registers. Nonpausing exec
breakpoints capture the same facts in `poll_events`; use bounded windows and check
`dropped` before treating a window as complete. Compare clocks within one runtime
and clock epoch. A change in the exception, interrupt or idle counters identifies
an interval that includes that work.

Patch 0101 adds `get_state.md_interrupt_service` at a native stop. Each accepted interrupt
records the acknowledged level and vector, the interrupted PC and saved SR, the stack frame
address, the handler PC and SR, and the clock at the start and end of the service. Its
`next_cpu_ordinal` is the handler's first dispatch. Each executed RTE records its own
dispatch ordinal, the frame it read and the restored SR and PC, including returns from
non-interrupt exceptions. The history keeps the latest 16 rows of each kind and clears with
the clock epoch; `valid=false` means a row could not be placed on the clock. It covers the
main 68000 only and does not identify the VDP source or any DMA transfer.

Patch 0102 streams the same services into a recording. Select `frame_boundary`,
`md_cpu_instruction`, `md_instruction_fence`, `md_interrupt_accepted`, `md_rte_return`,
`md_interrupt_service_fence` and `frame_completed` at `reset_release` or
`next_frame_boundary`, with the dense movie the repeatable profile requires.
`verify-instruction-trace` reports `md_interrupt_service` with the accepted and return
counter spans and the accepted count per level. It requires each accepted interrupt to
sit at the next dispatch ordinal, each RTE row to follow its own dispatched `4E73`, and
the next dispatch or accepted interrupt to show the PC, SR and supervisor stack that
service left. A window that ends between a service and its next dispatch is refused, and
one frame holds at most 8,192 services.

### Resolving a 68000 opcode to cartridge bytes

Select `frame_boundary`, `md_cartridge_instruction`, `md_cartridge_instruction_fence`
and `frame_completed` in a reset or adjoining frame recording. Query an even 24-bit bus
address with the same raw cartridge file used for the launch.

```sh
emucap lookup-md-cartridge-fetch BUNDLE --manifest-sha256 DIGEST --rom GAME.md --address 0x080000
```

The reader checks both bytes of every ROM opcode in the interval. The query lists each
observed source at the requested address, including distinct SSF2 banks that returned the
same word. Linear ROM and ROM on an SRAM board report file offsets. Work RAM mirrors
and active cartridge SRAM report RAM offsets. Other boards and open bus report an unknown
source. The coordinate applies to the first opcode word of each dispatch. Extension words,
data reads, and the history of RAM writes require separate observations.

### Neo Geo Pocket cartridge opcode lookup

`emucap lookup-ngp-cartridge-fetch BUNDLE --manifest-sha256 DIGEST --rom GAME.ngc --address PC`
reads a complete, fenced `ngp_cpu_instruction` recording made with one of the pinned 0076, 0077 or 0078 builds.
The raw image (up to 4 MiB) must match the launch byte count and SHA-256.
For each TLCS-900H dispatch the reader uses the first opcode byte consumed by the interpreter.
The low CPU window `0x200000..0x3fffff` begins at file offset zero. The high window
`0x800000..0x9fffff` begins at file offset `0x200000`. Both end at the actual image length.

`cartridge_matching` means the fetched byte equals the original byte at that offset.
Flash rewrites of the same value produce the same observation.
`cartridge_changed` identifies a different current value and reports both bytes.
Changes can originate in guest flash programming, persisted flash or loader adjustments.
The two flash status addresses `0x220000` and `0x230000` always return an ambiguous source.
Work RAM, HLE BIOS and other device or unmapped fetches carry no cartridge offset.
An empty locations list means that PC had zero dispatches within the verified interval.
The lookup covers the first opcode byte. Operand bytes and flash write history
require separate observations.

### PC-FX disc boot image

`emucap lookup-pcfx-ipl-fetch BUNDLE --manifest-sha256 DIGEST --cue DISC.cue --address PC`
compares V810 dispatch halfwords with the original IPL (initial program load) declared
in the disc boot header. It verifies the managed CUE graph and the exact data-track
bytes used for comparison. Accepted layouts have one MODE1/2048 or MODE1/2352 data
track with a single INDEX 01 and one binary file per track. The load interval and
entry must fit in the 2 MiB main RAM. The reported file offset includes the data
track's INDEX 01 position and the raw-sector header where applicable.

Each selected PC has separate matching, differing and outside samples with native
ordinals and ticks. Matching halfwords establish byte equality at the declared RAM
location. Later overlays, guest RAM writes and cache state can alter the opcode.
Tracing CD transfers or establishing the origin of every later RAM write requires a
separate device record.

### Saturn disc initial program

`emucap lookup-saturn-ip-fetch BUNDLE --manifest-sha256 DIGEST --cue DISC.cue --address PC`
checks each recorded master SH-2 pipeline word against the big-endian halfword in
the disc's initial program. The reader binds the CUE graph and verifies the exact
track it reads. The first track must be MODE1/2048 or MODE1/2352 and begin at INDEX
01 at file offset zero. Later audio tracks may share a MODE1/2352 file if their
indices follow the 16-sector system area. The declared IP size at header offset
`0xe0` bounds the image, up to 32 KiB.

The lookup covers the boot IP at Work RAM High `0x06002000` and its cache-through
alias `0x26002000`. Reports count original-matching, differing and outside words.
This comparison measures the decoder's first 16-bit word, including delay-slot
dispatches. The separately loaded game executable, later overlays, slave SH-2
execution and reconstruction of the CD-to-RAM transfer require additional evidence.

## Prerequisites

### Build dependencies (the agent installs these — the user does nothing here)
- brew: `flac libsndfile lzo musepack sdl2-compat zstd gettext`, `pkg-config`, clang.
- `build.sh` fetches and builds Mednafen itself, so there is no separate emulator install for the user.
- Request decoding uses the MIT-licensed nlohmann JSON 3.12.0 header pinned by URL and SHA-256 in `json.lock`; the build downloads and verifies it automatically.

### BIOS files — the USER must supply these (agent: relay this as a checklist)

BIOS files are copyrighted console firmware. **emucap cannot and will not include them** — the user
provides them from their own console or dumps. **Never commit BIOS files to the repository.**

**Where they go.** Managed launches never read or update the user's Mednafen profile. Put canonical
BIOS filenames in the OS-specific emucap data root under `firmware/`, or set
`EMUCAP_MEDNAFEN_FIRMWARE` to an absolute inventory directory. The launcher copies known files into
the launch-generation Mednafen home before spawn. PC-FX is additionally validated by identity: set
`EMUCAP_PCFX_BIOS` to an absolute path, or place `pcfx.rom` in that shared emucap firmware directory.
Windows source-build and runtime qualification remains pending; use the
top-level **Platforms** guidance rather than guessing a host-specific emulator profile path.

**Per system — give the user the exact filename and the exact folder:**

| System | BIOS needed? | Exact file → where |
|--------|--------------|--------------------|
| **PlayStation** (psx) | **Required** — cannot boot without it | `scph5500.bin` (JP) · `scph5501.bin` (NA) · `scph5502.bin` (EU), matching the disc's region → shared emucap firmware directory |
| **PC Engine CD** (pce, CD titles) | **Required** for CD titles | `syscard3.pce` → shared emucap firmware directory |
| **PC-FX** (pcfx) | **Required** — version 1.00 only | `pcfx.rom`, 1 MiB, SHA-256 `4b44ccf5d84cc83daa2e6a2bee00fdafa14eb58bdf5859e96d8861a891675417` → `<emucap-data>/firmware/pcfx.rom`, or set absolute `EMUCAP_PCFX_BIOS` |
| **Saturn** (ss) | Recommended | `sega_101.bin` (JP) or `mpr-17933.bin` (NA/EU) → shared emucap firmware directory |
| **PC Engine HuCard** (`.pce`) | **None** | boots without a BIOS |
| **Mega Drive / Genesis** | **None** | cartridge ROMs (`.md`/`.gen`/`.smd`, or a `.bin` with a header) boot without a BIOS |
| **Neo Geo Pocket / Color** | **None** | cartridge ROMs (`.ngp`/`.ngpc`/`.ngc`/`.npc`) use Mednafen's built-in HLE BIOS |

If the user already runs RetroArch they can copy and reuse the same BIOS files, but the RetroArch system
directory is a host-specific setting, so do not hardcode a local path into docs or scripts.

**How to verify it worked.** After placing the file, launch the disc: a good boot reaches the BIOS/game
screen. The classic failure is a missing or misnamed BIOS — e.g. PSX boot fails with
`Error opening scph5500.bin`. If you see that, the file is absent, in the wrong folder, or spelled wrong
(check the exact name and the region suffix). Unlike Saturn, PSX cannot boot at all without a BIOS.

### Game ROM / disc — the USER must supply this
emucap does not include games. The user provides the ROM or disc image (a `.cue` plus its track files for
CD systems; a single cartridge ROM for Mega Drive/HuCard). Ask the user for the file, confirm its exact
path, and pass it to the MCP `launch` tool (or `launch.sh` only as the legacy fallback; see **Usage**).

## Build
```
./build.sh
```
- Download Mednafen 1.32.1 → inject `emucap.cpp` → re-inject all emucap hooks into the fresh source with perl →
  `./configure --enable-ss --enable-psx --enable-pce --enable-pce-fast --enable-pcfx --enable-md --enable-wswan --enable-debugger` → make.
  Output: `work/mednafen/src/mednafen`.
- `upstream.lock` fixes the release URL and SHA-256. `build.sh` verifies both a newly downloaded archive and
  every cached archive before extraction. It also pins the complete recording-relevant adapter input
  digest and writes an adjacent sidecar containing upstream identity, patch-set SHA-256, and the exact
  produced-binary SHA-256. The launcher verifies that digest before enabling recording. The adapter
  `build` identity combines the emucap revision and `mednafen-1.32.1`.
- **`--enable-ss` required**: configure's Saturn auto-detection only turns it on when `host_cpu` is `aarch64*`/`arm64*`,
  but Apple Silicon reports as `arm` and gets dropped. psx is on by default, but `--enable-psx` pins the intent.
- **Hooks injected by build.sh (no reliance on hand-edits · reproducible)**: ① the main.cpp frame loop (`emucap_service`/
  `emucap_capture`, common driver path), ② input injection `emucap_apply_input(PortData[0])` —
  in the core-agnostic `mednafen.cpp`, at both the pre-Emulate and MidSync phases (common to every enabled module), ③ value-conditioned BP recording
  `emucap_bp_record` — for Saturn `ss/debug.inc` (2 read/write functions), for PSX `CheckCPUBPCallB`
  (a single callback) in `psx/debug.cpp`, for PCE the HuC6280 logical read/write match in `pce/debug.cpp`,
  for PC-FX the V810 read/write match in `pcfx/debug.cpp`, and for MD the 68000 read/write match in
  `md/debug.cpp`, ④ input diagnostics `emucap_game_data_store` — the gamepad update path of
  `ss` · `psx` · `pce` · `pce_fast` · `pcfx` · `md` · `wswan`, ⑤ agent pacing in the driver's
  `RedoFFSF`, `UpdateSoundSync` and real-time syncer (`input.cpp`, `main.cpp`, `ers.cpp`).
  Each injection is verified at build time against a fixed string.
- automake not needed: added directly to OBJECTS in the generated Makefile.
- Set `EMUCAP_MEDNAFEN_WORK=/path/to/build-dir` only to an empty directory or a
  directory previously created by `build.sh`.  Non-empty custom work
  directories are rejected unless they carry the script's ownership marker.

## Batched memory and execution speed

`read_memory_batch` reads up to 64 ranges (64 KiB) at one frozen stop, frame-boundary or CPU
callback, through the debugger address spaces that `read_memory` uses. Saturn `physical` is not
a window. PC-FX CPU observations exclude device I/O at `0x80000000..0x8077FFFF`.
`debug.execution_speed` sets the driver's normal speed (integer 1–10000 percent, or
unlimited); a held fast- or slow-forward key, netplay, or `nothrottle` without sound reads back as
`custom`. Frame waits sleep in 10 ms slices: read-only requests are answered during a wait, so
polling never advances a slow guest, and other requests end the wait. Frame steps, deferred frame
operations and probes follow the policy and stop with `reason: "host_deadline"` at the
synchronous budget. With `sound:true` the audio queue also paces the guest, reported as the
`audio_output` host constraint. Below 25 percent, host playback uses the native 0.25 resampling
floor and the real-time syncer supplies the remaining wait; playback can have gaps.
`diagnostics.host_audio_ratio` reports that ratio separately from the requested guest pacing.

## Usage
The supported path is the MCP `launch` tool. Audio is off by default; enable it explicitly and independently
of display visibility. For example, a PC Engine CD launch with audio is:

```json
{"content_path":"/path/to/pce.cue","system":"pce","sound":true}
```

PC-FX uses an explicit system ID because its disc extensions overlap other CD systems:

```json
{"content_path":"/path/to/pcfx.cue","system":"pcfx","display":false}
```

The Rust launcher gives every Mednafen launch generation its own `MEDNAFEN_HOME`, so it neither reads nor
updates `~/.mednafen`. It stages only the canonical BIOS filenames listed above. The PC-FX version
1.00 image is also validated before spawn.

`launch(..., start_frozen:true)` uses the maintained fork's pre-first-frame hook. It connects and
services MCP control before the first guest instruction, and launch succeeds only after `status`
reports `state="frozen"` with `launch_start.boundary="pre_first_instruction"`. This closes agent and
network delay after launch; it does not claim equal RTC, power-on state, saves, or other initial
conditions across Saturn/PSX/PCE launches. The separate repeatable execution profile remains
limited to the systems that advertise it live. Mega Drive currently advertises
`mednafen_md_repeatable`: the launcher creates a separate disposable home, the fork captures a
bounded guest state before the first instruction, and every eligible `reset_release` recording
restores that state and the declared non-savestate controls before reset and explicit movie input.
Failure to capture or restore refuses repeatability or the transaction without guest advance.
Ordinary Mednafen homes and saves are not cleared.

The repeatable Mega Drive profile can capture 68000-owned port A reads and TH
handshakes from a saved boundary with a declared six-button poll replay.
[Port A recording test](../../_tests/live/mednafen/md-pad-recording.py)

Patch 0055 also exposes `external_save_alignment` under the managed
`mednafen_md_repeatable` profile. To declare the first 68000 instruction:

1. Freeze at a completed native frame and call `save_state(path)`. The external file
   carries that frame marker and its cartridge identity. Keep its byte length and SHA-256.
2. Load that file on the same cartridge, advance through the first opcode fetch, then
   read `get_state.restored_first_dispatch.alignment` while frozen. It contains the
   68000 PC, opcode, clock tick, registers, and the cartridge and save digests.
3. Call `record_window` with `origin=external_save_alignment`, a dense port-zero
   input movie and exactly `frame_boundary`, `md_cpu_instruction`,
   `md_save_instruction_fence`, and `frame_completed`. Set `save_start.path`,
   `bytes`, `sha256`, `alignment_frames=0`, and `alignment` from steps 1 and 2.
   The recorder reloads the file and compares the declaration at the first successful
   opcode fetch. Both native fences carry the hashes and the instruction ordinal.
4. To continue in the same epoch, start the adjacent `next_frame_boundary` window
   with a dense movie and the ordinary `md_instruction_fence`. Any intervening
   operation that changes guest execution invalidates the continuation.

The launcher passes `-sound 1` only when `sound:true` is requested and reports the effective `sound` value in
its result. PC-98 also supports the common `sound` launch option; unsupported adapters reject `true` rather
than silently ignoring it.

`launch.sh` is the legacy fallback. The actual port is authoritatively the `listening_port` from MCP `status`
(the example is 47800). Calling `status` sets up the MCP listener, so do not skip it. `launch.sh` refuses to
launch the emulator if there is no MCP listener on the port, does not kill anything if an emulator is already
connected, and only cleans up orphan Mednafen processes from its own pidfile. It does not return success
until the emucap connection is confirmed. Even right after connecting, it verifies for a default 3 seconds
(`EMUCAP_POST_CONNECT_GRACE`) that the PID and TCP connection stay up, so the "connected" output appears only
after passing the immediate-death case.  By default the per-port binary copy, pidfile, and log live under the
OS-specific emucap data root (`EMUCAP_EMU_HOME` override, otherwise macOS `~/Library/Application Support/emucap`,
Linux `${XDG_DATA_HOME:-~/.local/share}/emucap`, Windows `%LOCALAPPDATA%\emucap`).
So that a parent-shell exit does not propagate SIGHUP in a transient PTY, the launcher, if `python3`
is available, launches Mednafen into a new session with `start_new_session=True` and detaches stdio to the log/
`/dev/null` (falling back to `nohup` only when `python3` is absent).
When an MCP tool call cannot run while a shell command is still active, `status`
before launch prepares the background accept/hello ahead of time. Skipping this procedure means only the TCP
connects while the protocol round-trip lags, and Mednafen may disconnect shortly.

After a disconnect, Mednafen accepts a replacement same-session connection without restarting the
emulator. Unfinished request IDs and transient presses are canceled and transient input ownership is
released; execution state, breakpoints, and explicit `set_input` holds remain. A frozen state remains
frozen while the loopback control connection is re-established; transport loss does not advance its
recorded halt boundary. A timeout alone is not proof that Mednafen exited, so reconnect and query
`status` before launching another process.

An identity-complete maintained build advertises `recording_capability`. `record_window` owns the
negotiated bounded interval, writes its selected events to Core's authenticated bounded sink, and
returns frozen. The capability may independently advertise deterministic port-0 input movies,
event-conditioned stop, and `reset_release`. Regular Saturn omits `reset_release` because its core
does not implement Mednafen's simple reset command; other maintained modules expose it only when the
command cannot be redirected by netplay or suppressed by movie playback. An instruction-bound halt
that cannot be proved to be a frame boundary is rejected. Normal builds without the verified
sidecar retain all prior tools but do not advertise recording.

To select an explicit Japanese Saturn firmware for managed launches, set `EMUCAP_SATURN_JP_BIOS` to an absolute 512 KiB ROM file. The launcher copies the file into the generation's private firmware directory and passes that copy through `ss.bios_jp`. Its basename is preserved for Mednafen's filename, region and model checks. The optional setting applies to Saturn's Japanese BIOS slot. The native save section `BIOS_HASH` identifies the bytes actually loaded. The generated dual-SH-2 witness compares that native digest to its source firmware for each cold run. [Saturn VBlank and FRT campaign](../../_tests/live/mednafen/saturn-vdp-dual-campaign.py)

Saturn patch 0045 keeps the SH-2 fetch and decode addresses with their pipeline halfwords during ordinary frame execution and instruction debugging. On the master SH-2, `g0.PC` is the decode address and `g0.PID & 0xffff` is the instruction word in that stage, including a branch delay slot. A save written by an older build can contain stale addresses until the pipeline advances. [Master SH-2 frame, step and restore test](../../_tests/live/mednafen/saturn-pipeline-pc.py)

From patch 0072, saving while the scheduler is parked between fields with a single inserted optical disc arms a one-shot master SH-2 observation. Resume the unchanged guest, pause, and read `get_state.saved_next_master_dispatch`. Load the same save in a separate launch with the same disc and BIOS, resume, then read `get_state.restored_first_dispatch`. Both observations come from the first actual decoded guest opcode. Pipeline pseudo-operations and retries of an already-dispatched SLEEP can delay or prevent the observation. Compare the two `alignment` objects, including the save SHA-256 and size, native disc game MD5, loaded BIOS SHA-256, source field and tick, relative dispatch latency, PC, delay-slot flag, opcode and registers. Each outer object retains its own epoch, ordinal and actual tick. A restore re-anchors the clock and starts the dispatch count at zero. The test independently hashes the CUE and track members. A native game MD5 covers a different input from those file hashes. For an immediate saved dispatch, `emucap inspect-saturn-save FILE` produces the `save_start` argument. Request `external_save_alignment` with `frame_boundary`, `saturn_master_instruction`, `saturn_master_save_fence` and `frame_completed`. Both fences bind the exact save, the approved mounted CUE graph (including track and present sidecar bytes), the loaded BIOS and the native disc ID. The first archived opcode, registers, delay flag and zero-relative tick must match the saved pipeline. Continue with the ordinary master fence at the next field. The verified sample covers the master lane and mounted single-disc input. Slave order, RTC cold start, and pre-dispatch pipeline retries remain separate measurements. [Optical frame save and independent master dispatch witness](../../_tests/live/mednafen/saturn-saved-master.py)

Saturn patch 0046 exposes the selected master CPU’s `saturn.master_sh2_cycle` and signed frame-local timestamp at an execution stop. The observer accumulates scheduler frame rebases and starts a new origin on load. The inactive slave timestamp is a scheduler sentinel. The master clock is expressed in SH-2 scheduler cycles, including when the machine changes its master-clock divisor.

Saturn patch 0047 records each master SH-2 guest opcode at native decode dispatch. Select `frame_boundary`, `saturn_master_instruction` and `saturn_master_instruction_fence` at `next_frame_boundary`. Each record contains the pipeline PC and opcode, delay-slot flag, sixteen general and six control/system registers, and the pre-handler SH-2 cycle within the load/reset epoch. Fences sample the independent native dispatch count. A waiting SLEEP contributes one dispatch. Standby, DMA stalls and pending exception service advance the scheduler separately. Legacy saves become eligible once native fetch and decode have refreshed the instruction address and any ambiguous SLEEP has resolved. One window accepts up to 400,000 events and 512 MiB. [Native wait, illegal opcode and legacy restore test](../../_tests/live/mednafen/saturn-dispatch-accounting.py)

Saturn patch 0050 adds `saturn_slave_instruction` and `saturn_slave_instruction_fence` at `next_frame_boundary`. Both SH-2 interpreter paths report the slave's decode pipeline word, PC, delay slot and the same register set as the master. The full-cache path counts a suspended instruction only at its original dispatch. The `saturn.slave_active_cycle` clock accumulates native slave scheduler cycles across frame timestamp rebases and holds during SMPC power-off. Each fence reports the enable latch and cumulative applied on/off transitions. State load and console reset start a new observation epoch. The two CPUs have separate windows and clocks. Frozen `get_state` exposes the slave coordinate as `slave_sh2_position`. [Slave power, full-cache dispatch and restore witness](../../_tests/live/mednafen/saturn-slave-recording.py)


For the MD sound CPU, select `md_z80_instruction` and `md_z80_instruction_fence` together with `frame_boundary`. Each dispatch contains the first byte read by Fuse's M1 decoder, PC, both register banks, IX/IY/SP/I/R/IM/IFF1/IFF2 and the MD Z80 bank-window base. The `md.z80_tstates` coordinate sums actual Z80 execution cycles charged by the MD scheduler. The clock advances through accepted IRQs and repeated HALT refresh cycles. RESET and BUSREQ stop scheduling the sound CPU. The architectural HALT opcode appears once on entry. Each fence includes cumulative HALT refreshes, accepted IRQs, reset and bus-request line states and the halted latch. A console reset or state load begins a new observation epoch. These event classes record the sound CPU on its own. For both CPUs in scheduler callback order, select the [joint CPU events](#mega-drive-joint-cpu-recording). A frozen `get_state` includes `sound_z80_position` alongside the 68000 observation.

On MD, select `frame_boundary`, `md_cpu_instruction`, and `md_instruction_fence`
together to record the main MC68000 opcode stream. Add `frame_completed` to retain
each interval's completion event. The instruction records carry PC, opcode, registers,
and the pre-fetch `md.m68k_clock` coordinate. Verify a completed bundle using
`emucap verify-instruction-trace <bundle> --manifest-sha256 <published-digest>`.
The two fences bound the native dispatch ordinals across the requested frame interval.

On PSX, select `frame_boundary`, `psx_cpu_instruction` and `psx_instruction_fence` for the main R3000A. Each actual opcode handler records the fetched word, PC, GPRs, HI/LO, pending load, branch delay state and COP0 SR/Cause/EPC. Its `psx.cpu_clock` tick is sampled before instruction fetch. The producer carries frame-local timestamp rebases into the epoch and samples the native dispatch count independently at each fence. Interrupt service pseudo-operations do not contribute an opcode. Reset and adjacent frame windows can be verified with the same CLI. [PSX execution test](../../_tests/live/mednafen/psx-instruction-recording.py)

For a standalone PS-X EXE, run `emucap lookup-psx-exe-fetch BUNDLE --manifest-sha256 DIGEST --exe PROGRAM --address PC` with the original executable and a word-aligned virtual PC. The reader verifies the published CPU trace and launch image digest, translates the three virtual RAM segments and their 2 MiB mirrors, and compares the four loaded text bytes with the dispatched opcode. It counts matching, changed and outside-text dispatches and reports the first and last observation of each at the selected PC. Last-writer and disc-sector provenance require separate observations. On the controlled EXE profile, a fenced CPU recording can request up to 800,000 events and 768 MiB. The guest test overwrites a RAM instruction before executing it again. [EXE and RAM fetch test](../../_tests/live/mednafen/psx-exe-fetch.py)

Patch 0063 exposes the last 32 R3000A COP0 transitions in `get_state.psx_exception_transitions`. Check `count`, `first_retained` and the clock epoch before consuming the rows. Instruction exceptions carry their dispatched opcode. A CPU interrupt may replace a fetched instruction before dispatch, and an unaligned instruction fetch may fault before an opcode exists. Exception entry selects `0xBFC00180` when SR.BEV is set and `0x80000080` otherwise. In a delay slot the CPU saves `EPC = PC - 4` and the pending target in TAR. Entry pushes the low six SR bits left by two. RFE restores the low four bits from bits 2–5. A separate jump supplies a return destination when the guest uses RFE in its delay slot. The generated VBlank guest checks I_STAT, I_MASK, COP0's IP2 and IEc against actual service and execution of the displaced opcode after return. [COP0 transition test](../../_tests/live/mednafen/psx-cop0-transitions.py) · [VBlank admission test](../../_tests/live/mednafen/psx-vblank-admission.py)

Patch 0069 observes the first R3000A guest opcode dispatched after a successful state load. Use `emucap inspect-psx-save SAVE --bios FIRMWARE` to read the serialized PC/NPC, delay state, pending load, integer registers and COP0 SR/Cause/EPC. The optional firmware argument checks the BIOS digest present in the save. After loading, advance the CPU and read `get_state.restored_first_dispatch` at a native stop. Its alignment contains the save digest, loaded BIOS digest, observed opcode and complete dispatch coordinates; `preceding_transitions` counts COP0 events since the load up to that dispatch. A fetch address error or a pending IRQ can put the handler at ordinal zero. A new load or reset clears this observation.

Patch 0070 exposes `psx_direct_pad_poll` for a digital pad directly connected to physical port 0. At a native stop, use `read_input_polls` to obtain the generation, clock epoch and last sequence, then supply those values to `queue_input_poll_replay`. Each entry uses selector `0x42` and the complete active-low 16-bit response word with bits 1 and 2 set. For example, `0xBF7F` produces wire bytes `7F BF` for Left + Cross. The pad accepts one word on the eighth clock of a valid read command. Subsequent clocks shift `5A`, the low byte and the high byte; the guest can drop DTR before reading them all. Unsupported commands and traffic on the second pad leave the port-zero plan pending.

`get_state.psx_direct_pad_serial` reports the last 64 completed digital-pad bytes across both direct ports, including received and transmitted bytes, the scheduled serial edge tick, service tick and CPU dispatch counter at service. `read_input_polls` independently retains the last 64 port-zero polls and reports how many older entries the cursor missed. A state load clears the interactive plan and history. The emulated pad still restores partially shifted commands and queued response bytes. The [serial transfer test](../../_tests/live/mednafen/psx-pad-serial.py) reads every returned byte from guest RAM; `--firmware DIR` also runs its PS-X EXE after BIOS boot.

With a direct digital pad on port 0, select `frame_boundary`, `frame_completed`, `psx_cpu_instruction`, `psx_instruction_fence`, `psx_direct_pad_byte` and `psx_direct_pad_fence`. Capture from `reset_release` or `next_frame_boundary`. The optional `psx_direct_pad_replay_v1` plan supplies one 16-bit active-low wire word per accepted port 0 command `0x42`. Bits 1 and 2 must be set. Each completed byte from either direct port carries the scheduled SIO tick, service tick, next CPU ordinal, queue lengths and the bytes sent in both directions. `verify-instruction-trace` checks the independently sampled byte and poll counters and reconstructs the digital pad response. Campaign verification carries the queued reply and transfer phase across windows. [CPU and serial recording test](../../_tests/live/mednafen/psx-pad-archive.py)

For a standalone PS-X EXE, patch 0071 also supports `external_save_alignment`. Select the same six CPU and pad classes with `psx_save_instruction_fence` in place of `psx_instruction_fence`. Create a save at a native CPU or frame boundary. Use `emucap inspect-psx-save SAVE --exe PROGRAM --bios FIRMWARE` to check the executable and BIOS against the save. Restore it once and read the first observed dispatch from `get_state.restored_first_dispatch.alignment` for the recording request with `alignment_frames=0`. A pending IRQ or misaligned fetch can make ordinal zero the first handler opcode. The reader checks the actual dispatch and any serial reply already queued in the saved pad before applying new polls. CD, PSF and EXE debugging with an attached disc use the existing recording origins. [External-save recording test](../../_tests/live/mednafen/psx-external-save.py)

On the accurate PCE core, select `frame_boundary`, `pce_cpu_instruction` and `pce_instruction_fence`. Each HuC6280 opcode carries the logical PC, eight MPRs, physical bus address, fetched byte, registers, speed and pre-fetch `pce.master_clock`. The counter advances on the executing CPU. It excludes speculative debugger reads and counts a block transfer that resumes across frames once. The HuCard fixture verifies reset, adjoining windows, clock deltas through CSH/CSL, and different bytes fetched at the same PC after a bank change. [PCE execution test](../../_tests/live/mednafen/pce-instruction-recording.py)

Patch 0059 adds `get_state.pce_accepted_irqs` at a native stop on the accurate HuCard core. The hardware IRQ service branch records the selected vector, interrupted PC, actual handler PC, SP before and after the three stack writes, pushed and handler P, stack/vector MPR, and master ticks before service and after its last cycle. `next_cpu_ordinal` identifies the following opcode position in the current epoch. Reset and ordinary state load start a new count. The frozen observation retains the latest 16 acceptances; `first_retained` counts prior evictions. Check `valid` before using the observation. The instruction archive independently identifies the handler opcode. Standalone persisted IRQ events, RTI completion and NMI are outside this surface.

On the generated HuCard, VDC IRQ1 selected `$fff8` and the timer selected `$fffa`. BRK ran a third handler via `$fff6` without increasing the hardware IRQ count. With the stack in WRAM and vectors in ROM, the eight service cycles measured 24 master ticks after CSH and 96 after CSL. Guest code read back the three pushed bytes. A dense fast-clock frame accepted 115 hardware IRQs, evicted 99 rows and retained the last 16. IRQ2 admission at `$fff6` exists in the accurate core; this fixture exercises only BRK at that address. [Generated HuCard and ordinal checks](../../_tests/live/mednafen/pce-accepted-irqs.py)


Patch 0060 adds accepted hardware IRQs to the HuCard CPU recording. At `reset_release` or `next_frame_boundary`, select `frame_boundary`, `pce_instruction_fence`, `pce_cpu_instruction`, `pce_accepted_irq`, `pce_accepted_irq_fence` and `frame_completed`. Each service event carries the start and end master ticks, selected vector, stack state and the ordinal of the next CPU dispatch. That dispatch must match the handler PC, end tick, SP, P, speed and MPRs for the stack and vector. The CPU and IRQ fences share both the clock tick and the next CPU ordinal. The native core checks the count at every completed frame. An incomplete final handler dispatch or a recording limit prevents a complete receipt.

`verify-instruction-trace` reports the half-open interval of native acceptance indices and counts by vector in `pce_irq`. Adjacent windows must have matching acceptance counters. `compare-instruction-campaigns` includes the IRQ service fields in its stream digest across independent launches. The stream covers hardware acceptance on the accurate HuCard core. Identifying the peripheral's first assertion, following RTI through the stack reads, and capturing CD IRQ2 service are separate observations.

Patch 0062 adds `pce_rti_return` and `pce_rti_return_fence` to the six HuCard IRQ classes above. Select all eight at `reset_release` or `next_frame_boundary`. Each completion identifies the actual `$40` opcode dispatch and its start/end master ticks. The three stack bytes are the status and low/high PC read by the core. `verify-instruction-trace` checks those bytes against the restored P, PC and wrapped SP. Its `pce_irq.returns` field reports the half-open interval `[first_completed, end_completed)`. The original six-class request keeps its existing receipt.

When a return completes immediately before a closing fence, `trailing_return` retains its restored state. `verify-instruction-campaign` checks that state against the next window's first CPU action and carries it across any empty windows. If hardware IRQ service intervenes before the next opcode, the verifier checks the interrupted PC, SP, stack MPR, speed and pushed status (B cleared) against the returned state, then checks the first handler dispatch independently. A campaign ending with `trailing_return` has observed the completed RTI up to that fence; later execution is still open. A BRK handler or a guest-constructed stack can execute the same RTI instruction. Identifying which call or interrupt originally supplied the stack bytes requires separate evidence.

A two-frame generated HuCard kept the stack filled with `$EA` and enabled real timer interrupts. At the first frame fence an RTI had restored PC `$EAEA`, SP `$BB` and P `$EA`; the second window began with those registers at dispatch 4,467, master tick 351,096. Across the two frames, 7,401 returns led directly to an opcode, 219 preceded timer IRQ service, and the last return ended the campaign. Independent split and continuous captures produced the same stream digest. Changing the second window's first P and its RTI owner together passed standalone verification and failed the campaign join. Carrying a pending return through an empty window is covered by the verifier's focused test. [Generated frame-seam test](../../_tests/live/mednafen/pce-rti-seam.py)

For a single direct two-button pad, record each controller data read with its owning HuC6280 instruction, master tick and guest-visible return value. [PC Engine pad recording test](../../_tests/live/mednafen/pce-pad-reads.py)

On PC-FX, select `frame_boundary`, `pcfx_cpu_instruction` and `pcfx_instruction_fence`. Each V810 opcode records its first fetched halfword, PC, all 32 GPRs, ten system registers, timing mode and pre-fetch `pcfx.v810_clock`. Frame timestamp rebases accumulate within each reset/load epoch. A continued bit-string instruction keeps its original dispatch ordinal, a fetch discarded for interrupt service contributes no opcode, and HALT advances scheduler time until an event. Pairing both instruction classes allows up to 400,000 events and 512 MiB per window. Select one frame per window for dense BIOS code. [Fast and accurate V810 execution test](../../_tests/live/mednafen/pcfx-instruction-recording.py)

On WonderSwan, select `frame_boundary`, `wswan_cpu_instruction` and `wswan_instruction_fence`. The V30MZ records the first byte of each outer dispatch, CS:IP, 20-bit bus PC, general and segment registers, flags, bank ports C0–C3 and the pre-fetch `wswan.cpu_cycle` tick. This modeled CPU clock includes HLT time. Prefix decoding within a dispatch and speculative watchpoint reads do not increment its ordinal. Each actual re-fetch after the scheduler rewinds a REP string instruction gets its own ordinal and carries `rep_refetch=true` when the native rewind is known. States written by this build preserve a pending rewind. Older states lack this marker. Raw dispatch counts may therefore include several slices of a single REP. [WonderSwan execution test](../../_tests/live/mednafen/wswan-instruction-recording.py)

Neo Geo Pocket/Color patch 0043 adds `ngp_cpu_instruction` and `ngp_instruction_fence`. Each TLCS-900/H dispatch carries the fetched first byte, 24-bit PC, SR, alternate flags, all four general-register banks and the index/stack registers. SR bits 8–9 select the active bank. The `ngp.scheduler_tick` clock accumulates the value Mednafen passes to its timer update. The core narrows each instruction charge to eight bits before that call, including long block transfers. Reset and load begin a new observation epoch. Exec hits and instruction stops expose the same clock and next dispatch ordinal. [Bank switch, block transfer and RAM execution test](../../_tests/live/mednafen/ngp-instruction-recording.py)

Patch 0067 records the built-in pad byte published to RAM at `$6F82` once per frame and the actual byte, word or long returned by TLCS interpreter data loads that cover it. Select `ngp_input_shadow`, `ngp_input_shadow_fence`, both TLCS instruction classes and both frame classes from reset or a completed frame boundary. A frame movie drives the physical sample. Guest code can overwrite the byte before a subsequent read. The reader checks the frame sample against the movie, the operand against its dispatch PC, opcode and scheduler tick, and the entire input stream against native counters and a SHA-256 digest. Instruction-byte fetches, debugger reads and other bus masters are outside this data-operand stream. [Frame publication and TLCS operand test](../../_tests/live/mednafen/ngp-input-shadow.py)

The host implements the built-in controller register at CPU address `$B0`. The seven active-high bits represent Up, Down, Left, Right, A, B and Option in that order. In a frozen managed NGP session, `read_input_polls` pages TLCS data operands that include this byte. Each entry identifies its owning dispatch, opcode, operand width, scheduler tick and applied controller byte. Queue per-read bytes with selector 176 using the returned launch, epoch and latest sequence. Byte, word and long operands each consume one sample. An empty plan cancels pending samples. The live ring retains 1,024 reads and reports any lost entries. The existing frame publication at `$6F82` remains writable by the game. [MAME NGP I/O map](https://github.com/mamedev/mame/blob/master/src/mame/snk/ngp.cpp) · [Controller port and restored-state test](../../_tests/live/mednafen/ngp-controller-port.py)

The recorder pairs `ngp_controller_port_read` and `ngp_controller_port_fence` with the TLCS instruction stream for `external_save_alignment` or `next_frame_boundary`. Select both device classes, the matching CPU fence, `ngp_cpu_instruction`, `frame_boundary` and `frame_completed`. A request may observe the native pad or supply `poll_replay` with format `ngp_controller_port_replay_v1` and up to 1,024 `{selector:176, controller_word:0..127}` entries. Each serviced CPU data operand spanning the port consumes exactly one entry. The strict reader checks its owner, native count and rolling hash through adjacent windows. Opcode fetches, debugger reads and DMA accesses fall outside this contract. [Saved and continued port recording test](../../_tests/live/mednafen/ngp-direct-port-recording.py)

On Saturn, patch 0083 adds `shared_longwords` to a parked `get_trace(count)` response. It covers aligned register-indirect SH-2 `MOV.L Rm,@Rn` and `MOV.L @Rm,Rn` operands serviced through the uncached high work RAM aliases at `26000000–27ffffff`. Each row carries actual bus value, address, issuing CPU, dispatch ordinal, dispatch clock, PC and opcode. A single sequence orders both processors' observed bus services. Master and slave dispatch clocks have separate domains. Compare the independent read/write counters and `[first_retained,next)` within one epoch before consuming rows. The ring holds 256 records. Cache hits, DMA, other transfer opcodes and other memory regions lie outside this observation, so another writer can alter RAM between two selected accesses. The public witness checks each instruction owner against the corresponding CPU archive and the resulting value against guest RAM. The side observations come from parked debug snapshots. [Saturn two-CPU witness](../../_tests/live/mednafen/saturn-shared-ram.py)

Patch 0084 records both SH-2s and the same work-RAM services in one `next_frame_boundary` window. Select `saturn_scheduler_instruction`, `saturn_scheduler_instruction_fence`, `saturn_shared_ram_access`, `saturn_shared_ram_fence`, `frame_boundary` and `frame_completed` with neutral input. Each opcode retains all SH-2 registers, its local ordinal and its local clock. The combined ordinal follows native instruction callbacks. A bus row identifies its actual issuing instruction and the dispatch frontier when the service completed. Its address and value describe the serviced word. The native count and SHA-256 cover the bus rows between field parks, including an empty interval. The strict reader checks CPU ownership, per-lane counts and clocks, service order, and the native digest. It rejects a transfer whose issuing instruction precedes the window. [Joint recording witness](../../_tests/live/mednafen/saturn-joint-shared-window.py)

Patch 0085 adds `saturn_scu_dma_transfer` and `saturn_scu_dma_fence` to the six-class joint window. A service row identifies the SCU level, actual 32-bit source word returned by the B bus, destination in high work RAM, and the ordinal of the source read whose buffered value the SCU writes. Each source read and committed write also identifies the current SH-2 dispatch and shared-access frontiers. The native SHA-256 covers these fields in service order. Qualified direct transfers use word-aligned addresses, a positive multiple of four bytes, source increment four, and destination increment four. The entire transfer fits in the first 512 KiB of sound RAM and first 1 MiB of high work RAM. All three SCU channels must be idle at the window endpoints. Indirect transfers, other bus pairs, SCU DSP transfers, SH-2 DMACs and cache-hit data reads have separate execution paths. [DMA, disabled and CPU-copy witnesses](../../_tests/live/mednafen/saturn-scu-recording.py)

Use `emucap lookup-saturn-wram-read DIR --manifest-sha256 HASH --ordinal BUS_ORDINAL --address 0x06001044` to select a serviced uncached MOV.L read. The bus ordinal counts both CPUs' reads and writes. The lookup retains the CPU address, owner PC, local ordinal, tick and actual read value, and resolves high work-RAM mirrors to the same word. It returns the most recent earlier word write observed in the same window and compares its value with the read. The six-class profile covers the two SH-2 MOV.L writers. The eight-class profile also includes the three direct SCU DMA levels. A read with no matching observed write returns null for both the writer and value comparison. A mismatch preserves both observed values. Other instructions, byte and halfword writes, cache operations and earlier windows remain outside this query; an equal value alone cannot establish its origin.


Patch 0086 exposes the Saturn SCSP's MC68000 in `get_trace(count).sound_m68k` while paused. The native CPU supplies the successfully fetched opcode and its pre-fetch PC and scheduler tick before execution. Each row contains D0–D7, A0–A7, SR, USP and SSP. The `saturn.sound_m68k_cycle` clock accumulates the sound core's modeled ticks across frame rebases. It advances during STOP and external halt. Use the generation and dispatch ordinal to compare observations. The history retains 256 rows. For two snapshots in the same epoch, a complete read of `[before.next, after.next)` requires `after.first_returned <= before.next`. A load begins a new epoch. This diagnostic has no sealed full-interval archive or measured Saturn hardware timing. [SNDON, SNDOFF and ring capacity checks](../../_tests/live/mednafen/saturn-sound-m68k.py)

Patch 0087 supports a separate four-class Saturn sound CPU recording. Request `next_frame_boundary` with `frame_boundary`, `saturn_sound_m68k_instruction`, `saturn_sound_m68k_instruction_fence` and `frame_completed`. Each native VDP field carries an opening and closing sound fence. Both contain the absolute next dispatch ordinal, native generation, sound scheduler tick, enable latch, STOP and pending reset signals, and cumulative enable/disable transitions and reset requests. A complete field has exactly the instructions between its counter endpoints. The standalone sound clock continues through externally halted and STOP fields. The receipt checks power seams across fields and adjacent campaign windows. The 256-row diagnostic reader remains available as a separate observation. [Managed sound archive witness](../../_tests/live/mednafen/saturn-sound-archive.py)




Patch 0068 marks a parked CPU or frame save with the raw cartridge SHA-256, source frame and TLCS scheduler tick. Run `emucap inspect-ngp-save SAVE --rom CARTRIDGE` to inspect the serialized registers, held pad and input RAM. Load the save, provide the intended pad for the next frame and step to observe `get_state.restored_first_dispatch.alignment`. From a frozen frame boundary, request `external_save_alignment` with that declaration, zero alignment frames, a dense movie and the joint input profile above, substituting `ngp_save_instruction_fence` for the CPU fence in the first window. The first movie row must match the declared pad. A CPU-phase save continues the partial frame with its held input and writable RAM intact. A frame-phase save publishes the first movie row when the new frame starts. Legacy saves still load, but only marked saves qualify for this origin. [External save campaign and RAM opcode test](../../_tests/live/mednafen/ngp-saved-dispatch.py)

Patch 0049 records NGP sound CPU windows with `ngp_z80_instruction` and `ngp_z80_instruction_fence`. The first M1 fetch supplies PC and opcode, with both Z80 register banks, IX/IY/SP/I/R/IM/IFF1/IFF2 sampled before execution. The `ngp.z80_tstates` clock accumulates Fuse execution and interrupt T-states independently of the TLCS scheduler clock. A frozen `get_state` reports both coordinates. Each fence gives the native dispatch ordinal, epoch, enabled and halted latches, repeated HALT refresh count, accepted IRQs, synchronous NMIs and chip-only resets. Console reset and state load begin a new observation epoch.

During HLE power-on the core writes its I/O defaults through addresses 0xB9 and 0xBA. This resets the sound chip and enters NMI before the guest enables it. The reset-release opening is therefore ordinal 0, tick 17, one chip reset, one NMI, disabled and running no guest instruction. A subsequent guest write to 0xBA also enters NMI while disabled. The next enabled dispatch starts at the NMI vector unless the guest resets the sound chip first. [Sound RAM, HALT, interrupts and state restoration witness](../../_tests/live/mednafen/ngp-z80-recording.py)

On 0078, `HALT` with WDMOD bits 3–2 clear enters TLCS-900/H RUN standby.
The scheduler advances timers, graphics and the sound CPU while the main
dispatch counter holds. An accepted interrupt runs its handler and RETI
resumes the saved program counter following HALT. The native save restores
the standby latch. STOP and IDLE keep the earlier unmodeled behavior.
Two independent 3,600-frame runs matched all 18,008 CPU instructions and 3,599 VBlank returns. A masked guest remained halted after a saved-state restore.

The MD and NGP main/sound recording witnesses use managed host discovery when `--binary` is omitted. They hash the selected executable and the launch-generation copy, check the adjacent sidecar against `upstream.lock`, and require the receipt to identify that same build and launch. Pass `--binary PATH` to run a specific candidate in place.



A completed or breakpoint-interrupted `press_buttons` pulse releases its override before the
terminal response. `set_input([])` explicitly returns port 0 to native input; `resume` does not
release an explicit persistent hold. The maintained macOS display-mode gate verifies physical
input before and after both release paths.

```
# Saturn
./launch.sh "/path/to/saturn.cue" 47800
# PlayStation
./launch.sh "/path/to/psx.cue" 47800
# PC Engine CD-ROM2 / HuCard
MEDNAFEN_FORCE_MODULE=pce ./launch.sh "/path/to/pce.cue" 47800
# PC-FX
EMUCAP_PCFX_BIOS="/path/to/pcfx.rom" MEDNAFEN_FORCE_MODULE=pcfx ./launch.sh "/path/to/pcfx.cue" 47800
# Mega Drive / Genesis
MEDNAFEN_FORCE_MODULE=md ./launch.sh "/path/to/game.md" 47800
```
(`launch.sh` uses `SDL_VIDEODRIVER=dummy` · `-sound 0` by default. If you need a screen, use
`EMUCAP_HEADLESS=0`; if you need sound, use `MEDNAFEN_SOUND=1`, adjusting via environment variables.
On macOS both the Rust and shell launchers select Mednafen's `softfb` video driver because the
SDL3-backed SDL2 compatibility layer can block the first OpenGL swap before emulation starts.
Other environment variables:
`MEDNAFEN_BIN` (fork binary path, default `work/mednafen/src/mednafen`), `EMUCAP_LAUNCH_WAIT` (connection wait
seconds, default 20), `EMUCAP_EMU_HOME` (emucap data root), `EMUCAP_MEDNAFEN_FIRMWARE` (absolute shared BIOS inventory),
`EMUCAP_START_FROZEN=1` (legacy-launcher controlled entry), `EMUCAP_LOG` (log path), `EMUCAP_SESSION_TOKEN` (when unspecified, auto-loaded from
the per-port token file reported by `runtime_paths.token_file`). Override the build version with `MEDNAFEN_VER`.)
So if you used `launch.sh`, a separate `SDL_VIDEODRIVER=dummy` retry is not a new measure.
If the log ends near `Initializing video...` followed by `Signal has been caught ... SIGTERM`, the
launcher cleaned up its own process after a connection timeout. First re-query `status` right before
launch and check whether the port is stale. On an older macOS launcher, a stack blocked in
`Cocoa_GL_SwapWindow` identifies the SDL2-compat OpenGL startup deadlock; rebuild or update so the
launcher selects `softfb`.
For diagnosis by connection symptom — such as the PID disappearing after the connection confirmation, `Broken pipe`, or
`CLOSE_WAIT` — check the Mednafen log tail and re-query `status`/`listening_port` right before launch.

PCE analysis uses the exact `pce` core that has a Debugger. If auto-detection falls to `pce_fast` or the CUE is
ambiguous, pin it with `-force_module pce`. For PCE-CD the CUE track layout, not the filename, is authoritative.
An abbreviated/download CUE and the real original CUE can coexist, so first check the DATA track and track count.
Unsupported `CATALOG` and missing `.sbi` in the Mednafen log are usually non-fatal warnings; judge success/
failure by `Using module: pce`, the TOC output, and whether MCP `status` is connected.

MD `.bin` shares its extension with images of other systems. If there is no header or the filename is ambiguous,
pin it with `MEDNAFEN_FORCE_MODULE=md` or the 4th launch argument `md`. For the `md` module the launcher adds
`-md.input.auto 0 -md.input.port1 gamepad6` to pin the 6-button input buffer.

## memory_type = address space (exposed by the debugger)

Address, breakpoint range/value/filter, probe, disassembly, and register-bound arguments are parsed as unsigned
fixed-width values. Decimal and quoted or unquoted `0x` forms are accepted. A negative, malformed, or greater-than-
`0xffffffff` value returns `bad_params` instead of being saturated or wrapped.

- **Saturn (14 kinds)**: `workraml` (1MB) · `workramh` (1MB) · `vdp1vram` (512KB) · `vdp2vram` (512KB) ·
  `vdp1fb0`/`vdp1fb1` · `scspram` (512KB) · `cram` (4KB, VDP2 palette — stored raw; interpret index/color
  format via CRAM_Mode) · `backup` (32KB) · `physical` (SH-2 external bus), etc.
- **PSX (4 kinds)**: `cpu` (32-bit CPU bus — auto-decodes KUSEG/KSEG0/KSEG1 mirrors · scratchpad · BIOS · implemented system-control registers;
  exec BP and value reads happen here) · `ram` (main RAM 2MB direct) · `spu` (SPU RAM 512KB) · `gpu` (VRAM 1MB).
  CPU reads reject native unimplemented device registers at `0x1f801024..0x1f802fff`
  and their KSEG0/KSEG1 aliases, including crossing ranges. Connected batch windows
  advertise the same exclusions; VRAM and sound RAM use `gpu` and `spu`.
  MIPS is little-endian, so multi-byte value assembly is LE. Exec breakpoint ranges accept any
  equivalent KUSEG/KSEG0/KSEG1 address and fold only the native comparison; the public address and
  hit-time raw PC remain unchanged.
- **PCE exact (`pce`)**: `cpu` (HuC6280 16-bit logical — reflects the current MPR mapping, exec/read/write BP and value reads happen here) ·
  `physical` (21-bit physical) · `ram` (8KB, 32KB on SGX) · `vram0` (VDC VRAM, byte address) · `vram1` (SGX VDC-B VRAM, read/write BP) · `sat0` (VDC SAT) ·
  `pram` (VCE palette) · `adpcm` (CD ADPCM RAM, CD titles) · `acram` (Arcade Card) · `bram` · `psgram0..5`.
  HuC6280 is little-endian. `pce_fast` has no Debugger and does not expose these address spaces.
- **PC-FX (`pcfx`, V810 little-endian)**: `cpu` (32-bit physical bus) · `ram` (2 MiB) ·
  `backup` (32 KiB) · `exbackup` (128 KiB) · `bios` (1 MiB) · `track*` (data-track views) ·
  KING/VDC/VCE auxiliary spaces. CPU reads preserve RAM timing history; memory reads, batches
  and pattern scans reject the device I/O aperture `0x80000000..0x8077FFFF`. Writable dedicated RAM/video spaces use their debugger-backed
  put handlers; `cpu`, `bios`, and `track*` are rejected before mutation. Exec BP uses aligned absolute
  V810 addresses. Read/write BP accepts `cpu`, linear `ram`, and `bios` offsets; the interleaved
  `backup`/`exbackup` views require an exact physical `cpu` address. V810 trace and register
  watches are available. `call_stack` uses the advertised
  `mednafen.call-stack.best-effort` shadow-stack exception; it is not an authoritative unwind.
- **MD/Mega Drive**: `cpu` (68000 24-bit CPU physical — exec/read/write BP · value reads · disassemble happen here) ·
  `ram` (Work RAM 64KB, referenced at public offset 0x0000; read/write BP is internally mapped to CPU addresses 0xFF0000~0xFFFFFF) ·
  `zram` (Z80 RAM 8KB) · `vram` (VDP VRAM 64KB) · `cram` (VDP CRAM 128B, unpacked bus color word) ·
  `vsram` (VDP VSRAM 128B) · `vdpreg` (VDP register 32B). 68000 is big-endian. In Mednafen MD a
  `cpu` address-space write is a no-op, so `write_memory("cpu", ...)` is rejected by the adapter. A `vdpreg` write
  can change the screen mode · IRQ · scroll table reference, so use it only when needed during analysis, and keep
  smoke tests read-centric.
  A `cpu` read inside a cartridge save-memory range follows the mapper: where ROM overlaps the range, save
  memory is visible only while the guest has enabled it through `$A130F1`.
- **MD cartridge battery**: `launch(system="md", battery_path=FILE)` places the caller's bytes as the
  cartridge `.sav` in the launch generation's home before the process starts. The launch result,
  `status.runtime_instance.battery_input` and a recording manifest's `runtime.battery_sha256` carry its
  size and SHA-256. The file must have exactly the cartridge's save-memory size. Host patch 0104 refuses
  any other size during load, and the failed launch's `log_tail` carries both sizes. For header SRAM (`RA F8 20`) that is `(end | 1) - (start & ~1) + 1` bytes
  covering both byte lanes; lanes the cartridge does not declare hold `$FF`. Every launch without
  `battery_path` starts with no battery file. While frozen, `debug(operation="save_battery")` has the
  host write the same uncompressed file it writes when the game closes, and returns its path, byte
  length and SHA-256. The operation is advertised only for a cartridge with save memory.
  `launch_plan.battery_contract` reports support.
- **WonderSwan/WSC (wswan, NEC V30MZ x86, little-endian)**: `physical` (20-bit CPU physical — the space exec is
  disassembled from and where read/write BP addresses and value reads live) · `ram` (internal RAM: 16KB mono / 64KB
  WSC, mapped at physical bank 0) · `cs`/`ss`/`ds`/`es` (segment-relative views for `read_memory`, resolved through the
  live segment register). exec BP addresses are the IP offset (16-bit, within the current code segment, same basis as
  `disassemble` and `get_state`'s `V30MZ.IP`); read/write BP addresses are 20-bit `physical` or 16-bit `ram` **only** —
  the `cs`/`ss`/`ds`/`es` segment views are rejected for breakpoints (they are `read_memory` views; a BP does not apply
  the segment, so it would silently watch the wrong physical address). Value-conditioned **read** BPs support `value_len`
  1–4; value-conditioned **write** BPs are `value_len=1` only — V30MZ writes a word/long as separate bytes, so the write
  hook injects one byte and cannot reconstruct a multi-byte value (rejected, not silently missed).
  `break_on_reset` freezes at the architectural reset entry FFFF:0000 (physical 0xFFFF0) and records
  `source:"reset"`; comparing the full CS:IP-derived address avoids false hits at unrelated IP=0
  boundaries. Not supported for wswan: `get_video_state` / `resolve_tile` (video/tile/palette live in main RAM,
  reachable via `ram`/`physical`, but there is no dedicated video decoder); `call_stack` is best-effort (V30MZ opcode
  classification with prefix skipping, no full instruction decode). Everything else in the Mednafen debugger surface
  (read/write, get\_state, disassemble via built-in zedis, screenshot, save/load, exec/read/write BP, find\_pattern,
  dump\_memory, step\_instructions, set\_trace, watch\_register, set\_layer\_enable) is inherited.
- **Neo Geo Pocket/Color (`ngp`, TLCS-900/H)**: `ram` (16 KiB external RAM), `rom`
  (the exact cartridge bytes), and `bios` (64 KiB HLE BIOS) are side-effect-free offset
  views. Only `ram` is writable. Exec breakpoints and disassembly use absolute 24-bit TLCS
  addresses; read/write breakpoints, sound-CPU stepping and breakpoints, diagnostic trace, and call-stack classification are
  intentionally absent. The disassembler reads direct immutable views instead of the flash-
  sensitive CPU bus and restores all shared decoder scratch state before returning.

Button names: Saturn `a/b/c/x/y/z/l/r/start/directions` (`l`=`ls` · `r`=`rs` aliases), PSX `cross/circle/triangle/square/l1/l2/r1/r2/
start/select/directions` (SNES-style `l`=`l1` · `r`=`r1` aliases, plus DualShock `l3/r3`), PCE `i/ii/run/select/directions` (convenience aliases `a/b/start`,
6-button `iii/iv/v/vi`), PC-FX `i/ii/iii/iv/v/vi/run/select/directions/mode1/mode2`
(`a/b/start` aliases), MD `a/b/c/x/y/z/mode/start/directions`, Neo Geo Pocket/Color
`a/b/option/directions` (`start` aliases `option`), WonderSwan `a/b/start` + two discrete cursor pads
`up-x/right-x/down-x/left-x` (aliases `x1..x4` and the default `up/right/down/left`) and `up-y/right-y/down-y/left-y`
(`y1..y4`) — the X and Y pads are independent buttons (up+down can be pressed together), matching the vertical/horizontal
dual orientation. All are active-high. The third argument of Mednafen's `IDIIS_Button*` is
not a BitOffset but a ConfigOrder; the actual raw bit is determined by the core's IDII declaration order and padding.

## Implementation scope
- **Working · proven**: `hello`/`status`/`read_memory`/`write_memory`/`get_state` (registers)/
  `save_state` · `load_state`/`run_frames`/`pause` · `step` · `resume` (freeze state machine: while frozen,
  `emucap_service` spins to block frame advance)/`probe` (atomic load → advance → read, deterministic)/
  `set_breakpoint` · `clear_breakpoint` · `clear_all_breakpoints` · `list_breakpoints` · `poll_events`
  (exec/read/write BP — via `AddBreakPoint`+`SetCPUCallback` the core auto-switches to DebugMode, and on a hit
  spins inside the callback for instruction-granularity freeze; read/write support value conditions (`value`/`value_mask`/`value_len`)
  and `pc_min`/`pc_max` filters. **The write value-condition works across all systems by injecting the *value being written***
  (SS=decoder-cloned 21 opcodes [including RMW] · PSX=GPR[rt] callback threading · PCE=WriteHandler V · MD=cloned bus; width-masked).
  The read value-condition falls back since the value read = current memory. Auxiliary (VDP/video memory) address-space value-BPs
  have no value injection in that write path yet, so they *reject rather than silently ignore* (value injection there is follow-up). **SS write/read BPs
  auto-convert the memory_type (`workraml`/`workramh`/`scspram`/`vdp1vram`/`vdp2vram`/`cram`) to SH-2 external-bus addresses**
  before firing (a non-convertible type is `unsupported` — no accept-but-never-fire; accesses that go only through the cache-through 0x2x
  mirror are uncovered). PCE supports `cpu` logical,
  `physical` 21-bit physical, and `vram0/vram1` VDC AUX BPs. MD access BPs, in addition to `cpu`/`ram`/`zram`,
  support `vram`/`cram`/`vsram`/`vdpreg` write BPs via a VDP write hook. VDP read BPs are not yet supported.
  MD `ram` BP is mapped to CPU address 0xFF0000)/
  `disassemble` (SH-2/MIPS/HuC6280/V810/68000/V30MZ)/
  `find_pattern` (exact pattern search up to 16 MiB per request inside the debugger address space)/
  `reset`/`set_input` · `press_buttons` (controller injection — overwrites `mednafen.cpp`'s PortData[0] with the button
  mask, active-high; tap/hold_until are assembled in Rust from set_input+step)/
  `screenshot` (right after MDFNI_Emulate, PNG-encode espec.surface via `PNGWrite` → base64)/
  `dump_memory` (bulk export the debugger AddressSpace as `.bin`+`regions.json` — a synthetic full-bus [PSX cpu 4GB ·
  SS physical 128MB] is skipped at a 64MB cap [reported in `reply.skipped`]; dedicated RAM/VRAM is exported)/ **Saturn only**:
  `get_video_state` (VDP2 per-NBG decode — effective charno bit width · cell size · bpp · derived cellbytes · plane (name table)
  base absolute address · scroll · BGON, per-field raw+reg_offset; the game's char-base correction constant is not applied = the agent's RE job) ·
  `resolve_tile(nbg,x,y)` (screen coordinate → char data address, resolved per-tile, with intermediate charno · nt_addr · raw PND included)/
  `set_layer_enable` (layer toggle — exposes Mednafen's built-in `MDFNI_SetLayerEnableMask`. Enable only `layers` [name array ·
  case-insensitive] and disable the rest, or `mask` [raw]; when omitted, query. Per-system exposure via `MDFNGameInfo->LayerNames`:
  SS `NBG0/NBG1/NBG2/NBG3/RBG0/RBG1/Sprite`, MD/PCE each their own; PSX has no LayerNames, so
  `unsupported`. Unknown name → `bad_params`, `layers:[]` = query (disable all is `mask:0`). The mask persists until
  changed — restore to enable-all after analysis. For VDP1/VDP2 routing · clean-plate determination).
- **Supported (added from previously unsupported)**: `dump_memory` (dedicated RAM/VRAM with no cap, synthetic full-bus with a 64MB cap-skip),
  `get_rom_info` (name/path/size/media_type from EMUCAP_CONTENT + **content_md5** (`MDFNGameInfo->MD5` — disc
  layout-aware · path-independent, but not a track-byte identity) + sha1 (entry file)). The Control MCP
  adds the launch-bound SHA-256 `content_identity` for CUE graphs and uses it as the opaque Tracking ID.
  `step(unit="instructions")`
  (instruction-granularity advance via the fork's per-instruction CPU callback; SS is 1 instruction
  of the active CPU).
- **Owned cancellation**: identified launches on callback-capable cores advertise frame/instruction
  cancellation with a 50 ms native service bound and a 5-second stop/cleanup budget.
  MCP cancellation verifies a native stop and releases request-owned input before
  admitting follow-up execution. Controller process loss triggers the same native
  cleanup and retains the interrupted MCP operation in quarantine.
- **Unsupported or system-dependent**: set_breakpoint kind `nmi`/`irq`/`dma` is unsupported.
  `break_on_reset` is advertised only for cartridge systems with a meaningful reset vector. Runtime
  `status.methods` is authoritative; `watch_register`, `set_trace`/`get_trace`, and `call_stack` are supported when
  the selected core exposes a debugger.
  **Behavior differences**: `get_state(groups=[...])` applies a case-insensitive filter to the
  runtime register groups listed by `status.state_groups`; omit `groups` or pass `[]` for all groups.
  PSX `g0.TStamp` is read-only: native CPU cycles in the current execution origin at an
  instruction halt, and zero between frames. Load/reset and frame completion rebase this clock;
  it is not a cumulative session counter.
  Unknown groups fail with `bad_params`. Input `port` is limited to port 0. `save_state`/`load_state`
  work both frozen and running. Saves validate complete state bytes before replacing the file;
  write failures preserve the previous checkpoint. Symlink and non-file destinations are rejected.
  New saves bind native state to raster, filter, completed-image and active-frame output
  history in one digest-checked file. Loads return `output_history: "restored"`, or
  `"unavailable"` for legacy native-only files. This field does not qualify internal
  resampler/input history. Loads preserve current frontend input and ownership;
  saved device input resumes at its native sampling phase. State loads stage files
  up to 512 MiB with a 128 MiB native
  prefix; framing, identity and history admission errors return `io_error` with the
  existing halt intact. A failure after native restoration starts
  returns `restore_unverified` and requires a new managed process. A PlayStation load/reset issued from an instruction-bound halt is
  acknowledged only after the restored CPU callback boundary is serviceable. `poll_events` returns at minimum `{pc}` and access
  BPs also carry `{kind,address,length,value}` where possible. MD VDP write BP events also carry `memory_type`,
  `source` (`data_port`/`dma_vbus`/`dma_fill`/`dma_copy`/`control_port`), and for the DMA family a `source_address`
  (no Mesen-style type/channels/dma snapshot, etc.).
- **PCE status**: added the `pce` core build/branch/button/value-conditioned BP recording paths. The synthetic HuCard smoke is
  verified with `cargo run --locked --example mednafen_pce_smoke`. Real-game input is checked with
  `cargo run --locked --example mednafen_pce_input_visual -- <game.cue|game.pce>`. Default verification order:
  `status.system=="pce"` → HuC6280/VDC groups exposed in `get_state` → `read_memory("cpu", 0xE060, ...)`
  → `disassemble(0xE060)` → `tap(["run"])` or `tap(["start"])`.
- **PC-FX status**: the representative-disc smoke verifies exact `pcfx` identity, V810 state and
  disassembly, one-instruction stepping with trace, exec BP freeze/event, BIOS offset↔CPU physical
  agreement, protected-space write rejection, frozen RAM save/load restoration, gamepad delivery
  and ownership release, and PNG screenshot:
  `cargo run --locked --example mednafen_pcfx_smoke -- <game.cue> <pcfx.rom> [mednafen]`.
  This is runtime proof for the common surface, not proof that every game-specific CD timing path
  or every auxiliary breakpoint has been exercised.
- **Neo Geo Pocket/Color status**: the representative `.ngc` smoke verifies exact `ngp`
  identity, ROM byte identity, protected ROM/BIOS writes, RAM mutation/restore, register
  state, side-effect-free disassembly, exact TLCS instruction step, pre-instruction exec
  evidence, stable breakpoint identity across load/reset, A+OPTION delivery and release,
  save/load completion, and a PNG screenshot:
  `cargo run --locked --release --example mednafen_ngp_smoke -- <game.ngp|game.ngc> [mednafen]`.
- **MD status**: added the `md` core build/branch/button/value-conditioned BP recording paths. Default verification order:
  `status.system=="md"` → check the SEGA header with `read_memory("cpu", 0x100, ...)` →
  read the reset vector and `disassemble(reset_pc)` → `write_memory("ram", ...)` round-trip →
  check the runtime surface with `read_memory("vram"/"cram"/"vsram"/"vdpreg"/"zram", ...)` →
  `write_memory("zram"/"vram"/"cram"/"vsram", ...)` round-trip · restore →
  check VDP port/DMA write events with `set_breakpoint(kind="write", memory_type="vram"/"vdpreg", ...)` →
  after `tap(["start"])`/`press_buttons(["start"])`, check `status.last_game_buttons` and screen changes.
- **PSX proof (Waku Puyo Dungeon, JP)**: verified everything — status · get_state (CPU/SPU/timer) · disassemble (MIPS, cross-checked
  against raw bytes) · read_memory (cpu/ram, KSEG mirror folding · LE) · write_memory · save/load_state round-trip ·
  screenshot · input injection (running the menu to completion from title → start → DATA SELECT → new game → character select) · exec/write BP
  freeze.
- **PSX/WS debugger boundary smoke** proves a public low PSX BIOS exec breakpoint against KSEG1
  execution and a WS reset stop at FFFF:0000 on an isolated listener/profile, then terminates only
  the exact child processes it launched:

  ```sh
  cargo run --locked --release --example mednafen_debug_boundaries_smoke -- \
    <psx.cue> <ws.rom> <scph5500.bin>
  ```
- **PSX restore from debugger halts**: the native loader discards destination device clocks before
  restoring state, rebuilds events at timestamp zero, and refreshes the suspended CPU continuation
  before completing the load. Restored GPU presentation starts a fresh host interval. This prevents
  stale destination time from being applied to restored devices; it does not certify every
  peripheral's instruction-time serialization. Run the isolated regression with caller-owned inputs:

  ```sh
  python3 _tests/live/mednafen/psx-state-restore-test.py <disc.cue> <checkpoint.mcs> \
    --output <new-evidence-directory> --firmware <firmware-directory> \
    --write-address <watched-address> --mode instruction --instruction-count 50000 \
    --media-member <reviewed-disc-member.bin>
  ```

  Repeat `--media-member` for each member in the launch-plan review, including optional sidecars.
  Use `--mode frame` or `--mode breakpoint` to exercise other destination parks, and `--repeats`
  for repeated restore/resume. The test never stops another managed launch.
- **Input injection point**: injected not at the driver's `Input_Update` but in the core-agnostic `mednafen.cpp`, right
  before Emulate (same phase as movie/netplay) and at MidSync. An Input_Update injection can be out of phase with when
  the game reads the input snapshot (the Saturn SMPC INTBACK path). PSX has no SMPC, so the game reads PortData directly
  every frame, meaning this injection drives the menu as-is.
- **Input visibility**: the injection state (engaged · mask) is written by the `emucap_service` thread and read by the apply
  hook (the main thread), so it must be `std::atomic` — a plain variable has no visibility and input oscillates between
  no-input ↔ input. status's `last_game_input` exposes the active-high bits that reached the pad latch.
  For Saturn the next stage is the SMPC, so also look at `last_smpc_read_addr`/`last_smpc_read_value`/
  `smpc_read_mask`/`last_smpc_oreg`. Distinguish OREG `0x10..0x2f` reads from direct-port `0x3a/0x3b`
  reads to separate "pad latch" from "game-visible read".
- **ROM reload**: for a rebuilt disc, **restart the fork** (kill, then re-run with the new disc →
  auto-reconnects to emucap-mcp). In-process reload is a non-goal for driver-threading reasons.
- **Follow-up**: a structural JSON parser (the current extractor validates fixed-width numeric values but still
  locates fields with minimal string matching).

## broker multi-instance note

To attach several copies of the same fork to one broker (multi-session isolation), Mednafen blocks concurrent
execution from the same base directory with a lockfile, so `MEDNAFEN_ALLOWMULTI=1` is required (or separate the
base dir per instance). `launch.sh` already sets `MEDNAFEN_ALLOWMULTI=1` by default, so it is automatic on the
launch.sh path; the below is for running `<fork>` directly. Distinguish sessions with `EMUCAP_NAME`. Example:
```
MEDNAFEN_ALLOWMULTI=1 EMUCAP_PORT=47800 EMUCAP_NAME=g1 <fork> -sound 0 <game>
MEDNAFEN_ALLOWMULTI=1 EMUCAP_PORT=47800 EMUCAP_NAME=g2 <fork> -sound 0 <game>
```

### Mega Drive joint CPU recording

Choose `next_frame_boundary` with `frame_boundary`, `md_scheduler_instruction`,
`md_scheduler_instruction_fence`, and `frame_completed`. Each fence samples the
global next callback ordinal, both native next opcode ordinals, both CPU clocks,
and sound reset, BUSREQ, HALT, accepted interrupts and HALT-refresh counters.
Reset or state load starts a new debugger epoch. The receipt reader checks each
CPU stream independently and matches both endpoints across campaign windows.

The clock `md.scheduler_master_frontier` is seven times the frame-rebased 68K
timestamp at the callback. Mednafen uses this target when catching up the sound
CPU. Dispatches can share a target. The global ordinal preserves native callback
order within it. The archive also retains the pre-fetch 68K tick or the active
Z80 T-state count for its own processor. Bus arbitration and the physical order
of memory accesses inside a catch-up batch require separate bus events.

The joint opcode payload includes PC, the actual latched opcode (first M1
byte for Z80), and little-endian `state_le`. The 68K layout is SR (16 bits),
USP, SSP, D0–D7, A0–A7 (32 bits each). The Z80 layout is AF, BC, DE, HL,
AF′, BC′, DE′, HL′, IX, IY, SP (16 bits each), I, R, IM, IFF1, IFF2
(one byte each), then the 32-bit bank base. Existing single-CPU event classes
retain their original layouts and clocks.

Patch 0077 also accepts `md_z80_bus_control` and
`md_z80_bus_control_fence` together with all four joint classes. Each
68000 data callback reports the decoded 24-bit address, transfer width and
complete read or write value at the device, after the scheduler catches up
the Z80. The record identifies the active 68000 instruction and the global
next dispatch independently. Its tick is seven times the rebased 68000
cycle at that access. BUSACK occupies bit 0 of an even-byte read or bit 8 of a
word read. A set BUSREQ suppresses Z80 work; BUSACK reads low when the
request is set and reset is released. The state byte stores the request,
reset-release and raw BUSACK bits in positions 0, 1 and 2. The decoder also
records ZRESET writes. Debug peeks, prefetches and the unconnected odd
BUSREQ/BUSACK byte lane contribute zero events.

Both fences include the native cumulative callback count, current bus state
and a SHA-256 over the selected window's packed callbacks. The strict reader
checks the digest, every active instruction owner, device transition and
CPU-counter seam. To reproduce the generated guest readback and forgery
checks, run
`python3 _tests/live/mednafen/md-bus-control.py --bin /path/to/bin --output /new/directory`.
The optional `--binary` selects a pinned native candidate.

To record all direct Z80 writes to the YM2612 in a window, choose the four
joint CPU classes plus `md_z80_ym2612_write` and `md_z80_ym2612_write_fence`.
Each write carries the Z80 bus address, data, local and scheduler instruction
ordinals, PC, first opcode byte, Z80 T-state count and sound-device master
tick. Kind 0 denotes reset suppression, 1 an address latch and 2 a data write.
The 9-bit latch includes the register bank. A stored byte of 256 denotes no
chip register storage. The sample count reports actual FM sample runs in the
data-write callback before it calls the YM register writer. A zero next-sample
interval denotes that the callback did not update the FM sample clock.

Both native fences seal the absolute number of writes and a SHA-256 of the
ordered callbacks. Repeated equal writes occupy separate ordinals. A parked
`get_state.md_z80_ym2612` retains the most recent 64 callbacks independently
of recording. This profile observes the Z80 direct mirror at 0x4000–0x5fff.
The device latch can also have been set by the 68000. A write without an
active Z80 instruction invalidates the full-window claim.

Run the qualification with the managed release binaries and the candidate host.
The generated cartridges cover bus hold, HALT/IRQ, restore under a new epoch,
and simultaneous catch-up. The optional local cartridge adds a commercial
interval starting after 120 frames.

```sh
python3 _tests/live/mednafen/md-scheduler-recording.py \
  --bin target/release --binary "$MEDNAFEN_BIN" --output "$PROOF_ROOT" \
  --real "$MD_CARTRIDGE"
```

The generated two-frame recording contained 25,573 main opcodes and 32 sound
opcodes. The Madou Monogatari I interval contained 27,222 and 16,932. For both,
one two-frame recording matched two consecutive one-frame recordings and the
registers, PC, opcode, local ordinal and local tick of each single-CPU
recording. A separate MULU/sound-loop cartridge produced 4,568 adjacent callback
pairs with the same frontier tick in one frame.

### Mega Drive restore clocks

The pinned MD patch saves the 68K, Z80 scheduler, VDP, FM, PSG, and six-button-pad time origins
alongside their device state. Loading restores those origins before resuming a halted CPU;
PSG routing restoration does not execute the abandoned oscillator timeline. Queued host audio
is discarded, so continuity of already buffered sound across a load is not promised.
Legacy frame-boundary states use zero for the previously omitted clocks. Legacy instruction
snapshots did not contain enough timing information to reconstruct their exact saved execution.

### WonderSwan restore clocks

Native states preserve both the V30 frame timestamp and the PSG's last processed
timestamp. Their restored difference drives sound-device continuation. Legacy states
default both clocks to zero; older instruction snapshots cannot reconstruct omitted
clock history. This does not preserve queued host playback samples.


### WonderSwan keypad latches

On a managed standard WonderSwan cartridge, `read_input_polls` reports the V30MZ instruction ordinal, physical PC, first opcode and modeled cycle at each guest write to port `0xB5`. The write samples the keys. Subsequent port reads return the same latch until another write. The selector is the four-bit value written in bits 7–4. Its bits 0, 1 and 2 select the Y keys, X keys and buttons respectively. The native low nibble is the bitwise OR of the selected groups. Bit 3 echoes in the returned high nibble.

While frozen, queue up to 1,024 entries with `queue_input_poll_replay`, using the current generation, clock epoch and last sequence. Each entry supplies the selector and the complete returned port byte. The low nibble may vary within the selected key groups. The first selector mismatch clears the remaining plan and delivers the native response. Read the cursor again for `mismatch_sequence`, `replay_remaining` and any samples lost from the 1,024-entry history. Reset and load start a fresh cursor and clear queued inputs. A restored guest keeps the latch already stored in its save. [Generated cartridge and managed restore test](../../_tests/live/mednafen/wswan-keypad.py)

For archived CPU and keypad intervals use the cartridge recording profile. It streams each guest latch and verifies input consumption from reset or a marked CPU or frame save. [Keypad recording and replay test](../../_tests/live/mednafen/wswan-keypad-recording.py)

### PC-FX serviced instruction words

Select `frame_boundary`, `pcfx_v810_program_instruction`, `pcfx_v810_program_fence` and `frame_completed` at reset release or the next field boundary. The 0090 program row records the primary V810 halfword and the extension actually read by its addressing mode. The fence records the native dispatch and halfword counts and a SHA-256 over the serviced words, tick, ordinal, PC and recorded registers.

Use `lookup-pcfx-ipl-fetch BUNDLE --manifest-sha256 HASH --cue DISC --address PC --typed-ordinal N` to decode the executed bytes, compare each available IPL word at its track offset and inspect the next PC and GPRs. For several sites inside the IPL, pass comma-separated native ordinals with `--ipl-ordinals`. A final dispatch without a successor has no register-change result.

### PC-FX compact V810 recording

The recorder accepts `frame_boundary`, `pcfx_v810_instruction_block`,
`pcfx_instruction_fence` and `frame_completed` together. Use `reset_release`
for the first BIOS window and `next_frame_boundary` for subsequent windows.
The reset stream begins at PC `0xfffffff0`, tick zero. Each block carries
the starting ordinal, native tick and a full state followed by changes.
It reconstructs the PC, fetched halfword, timing mode, 32 general registers
and ten system registers for every dispatch.

`emucap verify-instruction-trace` checks the decoded instruction count against
both native fences. On the 1.00 BIOS, compact and scalar recording matched
every field of all 289,137 first-frame dispatches in fast mode and all 158,749
in accurate mode. Use `pcfx_cpu_instruction` for the saved-state and direct
pad profiles described below. [Block and scalar comparison](../../_tests/live/mednafen/pcfx-block-campaign.py)

### PC-FX saved V810 instruction boundary

For a managed single-disc CUE launch, save at a completed native field. In that same launch step until
`get_state.saved_next_v810_dispatch` appears, then use `debug.calibrate_saved_dispatch` with the saved
path and a new output path. Load that output in a separate launch with the same BIOS, staged CUE graph,
native build and V810 timing mode. Step until `get_state.restored_first_dispatch` appears and call
the same calibration operation with a second new output path. Each call seals its own observed
dispatch and leaves the parked CPU in place.

Pass the result of `emucap inspect-pcfx-save <calibrated-file>` as `save_start` in a fresh launch.
Select `external_save_alignment`, zero alignment frames, neutral input and the four classes
`frame_boundary`, `pcfx_cpu_instruction`, `pcfx_v810_save_fence`, and `frame_completed`.
Subsequent windows use the ordinary instruction fence. The archive verifies the actual first consumed
halfword, all 32 general and ten implemented system registers, timing mode, and elapsed V810 cycles
from the saved field. A source with no later dispatch cannot be calibrated. An external-save window
ending before its first dispatch cannot produce a complete first-instruction receipt. This scope
covers V810 execution and binds its disc/firmware inputs. [Public capture test](../../_tests/live/mednafen/pcfx-saved-v810.py)

### PC-FX direct gamepad transfer and guest data reads

With the managed CUE graph, validated BIOS and a standard gamepad directly on port 0, select both `pcfx_pad_transfer` and `pcfx_pad_fence` alongside `frame_boundary`, `frame_completed`, `pcfx_cpu_instruction` and its origin-specific CPU fence. The supported origins are `next_frame_boundary` and `external_save_alignment`. The saved opening binds the native `INPUT` section's existing 32-bit latch and ready bit. A guest can read this inherited value before the first new transfer completes.

A rising START bit schedules a response after 1,536 modeled cycles. At transfer completion, the producer records the word returned by the emulated controller and the word installed in the input latch. `pcfx_pad0_transfer_replay_v1` takes up to 1,024 entries, each with selector 0 and a 12-bit active-high controller word. An explicit plan consumes one entry per publication and preserves all remaining native bits, including mode switches and the device signature.

For guest data reads the stream records the decoded port address, access width and the byte or halfword returned by the handler. These include V810 I/O instructions and memory-mapped accesses to the same guest port. The native counters count transfer completions and data reads separately. The low latch half clears READY, while the high half preserves it. Status-register reads and host input updates are outside the counters. A 32-bit read implemented as two halfword accesses contributes the corresponding serviced halves.

`pcfx.pad_transfer_clock` gives the rebased device hook timestamp. `next_cpu_ordinal` is the observed V810 frontier, including while the CPU is halted. Every complete field remains in stream order, including fields with no CPU dispatch. `verify-controller-polls` checks both native counts, every data lane, replay consumption and the V810 fences. The instruction receipt includes the `pcfx_pad_transfers` opening and closing state. [Generated guest RAM and optical recording witness](../../_tests/live/mednafen/pcfx-pad-archive.py)

Patch 0088 adds two fields to each recent `get_trace(count).sound_m68k.rows` entry.

- `ram_fetch_order` identifies the successful SCSP RAM instruction-bus read used by this dispatch. The native sequence also includes extension reads and attributed B-bus writes, so gaps are expected. Zero means the fetch has no RAM coordinate.
- `ram_byte_writers` contains the last known write for the high and low opcode bytes, in big-endian order. Each external entry gives the actual B-bus word/byte address, transfer width, value, write order and sampled scheduler `bus_tick`. Source 1 is the master SH-2 external bus, 2 the slave, and 3–5 SCU DMA channels 0–2. A split longword can produce two distinct 16-bit writes. The SH-2 tick samples the memory scheduler at the service call. The SCU DMA tick samples its transfer time counter before charging this write. Both use the Saturn scheduler epoch. The dispatch's own tick uses the 68000 sound clock. Compare write and fetch using `order` within the same epoch.
- Source 6 identifies a committed local 68000 write. It carries the sound bus RAM address, sound CPU tick, width, value and order. Its `instruction` gives the owning dispatch ordinal, original CPU PC and opcode. A write while servicing an exception has a null instruction owner. The read-modify-write path records the byte committed by the write half.
- Source 7 identifies an SCSP DMA word committed to sound RAM. `register_address` is the byte offset of the source register. `register_value` is the word returned by that read. With `gate` set, the committed `value` is zero. `sound_address` is the destination byte offset. `scsp_counter` is the device’s raw 32-bit counter sampled at the write. Use `order` to compare this write with a later opcode fetch.
- A byte is null if its writer is unknown. SCSP DSP writes, unclassified B-bus writes and debugger writes invalidate a previous attribution, including when they write an identical value. Power initialization and state restore clear prior ownership. The bytes are checked against the serviced opcode. This diagnostic identifies the device making the final RAM write. It carries no source CD sector, SH-2 instruction PC or guaranteed coverage beyond the retained dispatch ring. [Native writer and overwrite checks](../../_tests/live/mednafen/saturn-sound-writers.py)

### HuC6280 instruction bytes and branch conditions

The accuracy PCE core can record a direct HuCard's program reads with
`frame_boundary`, `pce_hucard_program_instruction`, `pce_hucard_program_fence`
and `frame_completed`. Select an actual dispatch ordinal from the interval and
pass the original primary file to the reader.

```sh
emucap verify-pce-hucard-decode "$bundle" --manifest-sha256 "$sha" --rom "$card" --ordinal 9
```

Each read carries the byte returned to the core, its logical address, the physical
address selected by the MPR, its PCE master clock and its primary-file source.
The verifier checks the original file digest, each available raw source byte,
the native dispatch and operand counts, and the producer's digest. Typed
placement uses the recorded PC and status T flag. A successor is available when
the next native dispatch is inside the window. An intervening interrupt can
change that successor.

The eight ordinary flag branches expose their N, V, C or Z predicate. On an
untaken branch this core skips the displacement without reading it. The reader
reports `incomplete_unserviced_displacement`, the computed fallthrough and the
observed successor. For a taken branch it checks the serviced displacement and
projects the target. Indirect jump pointer reads, stack returns and BRK vector
reads are data accesses. The operand list includes only CPU-serviced instruction
bytes. RAM or synthetic bytes without HuCard file ownership cannot qualify an
ordinal for this cartridge decode.

### WonderSwan channel 1 wavetable diagnostics

On a paused WonderSwan, `get_state.wswan_wave_ch1` reports two independent
epoch counters. The last 64 direct V30MZ writes to ports 80h/81h (11-bit
period), 88h (left/right volume), 8Fh (wave RAM base) and 90h (channel
control) carry the issuing instruction's ordinal, PC, opcode and start tick.
`data` is the byte written and `stored` is the resulting register value.
`next_sample` counts channel 1 wave fetches through the register write.

The last 64 channel 1 synthesis events carry the scheduled V30MZ tick,
32-position wave index, actual RAM address and byte, selected 4-bit sample,
volume and left/right values supplied to the synthesizer. `volume_write` is
the most recent observed volume-write index in that epoch. A restored running
channel can produce samples with a null writer. `first_sample` and
`first_write` give the oldest available index in each ring. These diagnostic
counters cover the wavetable input to synthesis, before output routing,
resampling and host playback.

### WonderSwan sound DMA

For a standard cartridge, select `wswan_sound_dma_transfer`,
`wswan_sound_dma_transfer_fence`, `wswan_cpu_instruction`,
`wswan_instruction_fence`, `frame_boundary` and `frame_completed` in
`record_window`. Origins are `reset_release` and `next_frame_boundary`.
`verify-instruction-trace` validates the transfer chain and both native
endpoint counts. `compare-instruction-campaigns` also checks the device
chain at every seam.

Each transfer's `row_le` contains 59 little-endian bytes in this order:

| Bytes | Meaning |
| --- | --- |
| 0–23 | Three u64s: absolute transfer index, native V30MZ scheduler tick, next CPU dispatch ordinal |
| 24–47 | Six u32s: source, remaining length, source after this transfer, remaining length after it, reload source, reload length. Each is a 20-bit value. |
| 48–54 | Seven u8s: previous control, resulting control, reloaded timer, byte actually read, destination port, byte stored by the sound device, synthesis service flag |
| 55–58 | Two signed i16 values supplied to left and right synthesis when serviced. Both are zero for an unserviced register. |

The source read occurs at the sound DMA scheduler callback. Port 89h changes
the second channel's volume register. When the channel and direct DAC are
enabled, its post-write sound update consumes the value using the current
voice-volume settings. Port 95h changes HyperVoice. Its enabled post-write
update applies signedness, scaling and channel routing. A serviced routed
zero remains distinguishable from an inactive producer. `next CPU dispatch`
places the callback alongside guest execution and can stay constant while
the V30MZ is halted. Per-transfer service precedes final audio mixing.

For paused-state diagnosis, `get_state.wswan_sound_dma` retains the last
512 rows and the cumulative SHA-256 chain. Use
`python3 _tests/live/mednafen/wswan_sound_dma.py OPEN.json CLOSE.json` with
two frozen `get_state` replies from the same runtime and epoch. This reader
rejects a missing prefix when the ring has wrapped beyond the first cursor.
