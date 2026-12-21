# emucap — Flycast (Dreamcast) adapter

Live-debug the Dreamcast (SH-4) with emucap.

`upstream.lock` pins Flycast v2.7 (`5aa091fde632fb332c8d8c34e280d62dc951954c`)
and its exact recursive submodule manifest.

## What the user provides (agent: relay these by name)

You (the agent) run `build.sh` and launch yourself. Three inputs come from the **user** — walk them
through each by exact filename/path and confirm before proceeding:

1. **Flycast source checkout, optional** — `build.sh` uses `FLYCAST_SRC` only as a read-only Git object source.
   It fetches the commit pinned in `upstream.lock` into an emucap-owned cache, checks out the pinned recursive
   submodule graph there, and only then copies source into the patch/build tree. It does not read modified
   working files from, patch, or remove the user's checkout. Normally the agent handles the source:
   ```bash
   adapters/flycast/build.sh
   ```
   — or set `FLYCAST_SRC=<path to an existing checkout>` to reuse its local Git objects as the fetch origin.
   Set `EMUCAP_FLYCAST_BUILD_HOME` only to an empty directory or one previously created by `build.sh`.
   Only involve the user if you cannot reach GitHub or need them to pick a location.

2. **Dreamcast BIOS `dc_boot.bin`** — user-supplied. It is copyrighted Dreamcast firmware, **not included**
   with Flycast or emucap, and **must not be committed** to the repo; it comes from the user's own Dreamcast
   console / their own dumps. Put `dc_boot.bin` in a folder and set that folder (the **directory**, not the
   file itself) as `Dreamcast.BiosPath` in a dedicated `emu.cfg`, then set its absolute path in
   `EMUCAP_FLYCAST_CONFIG` (see Usage). Flycast can **HLE-boot many games without a
   BIOS**, so this is often optional — ask the user for `dc_boot.bin` only when a game refuses to boot without it.

3. **Game disc** — a `.gdi`, `.cdi`, or `.chd` image the user provides. Pass its path to the MCP `launch`
   tool. `launch.sh` is a legacy fallback.

The Windows launcher copies `Flycast.exe` and adjacent DLLs into an emucap-owned portable
directory and writes `emu.cfg` beside that copy.

## Native adapter

A native adapter is the supported path. The build injects `emucap.cpp`/`emucap.h` into the Flycast
work tree (no GDB bridge needed), and `emucap_service()` connects directly to the Control MCP over
NDJSON from `vblank()`. Its advertised methods include status·read_memory·write_memory·get_state
(SH-4 registers)·save_state·load_state·run_frames·screenshot (running or frozen)·set_input·pause·
resume·step (frame)·reset·set_breakpoint·clear_breakpoint·clear_all_breakpoints·list_breakpoints·
poll_events·find_pattern·disassemble·get_rom_info. Server-composed verbs such as `tap` are
available when their primitive dependencies exist. This includes atomic `probe`: Control holds the
generation link while it pauses, restores state, advances exact frames, and reads frozen memory, so
the native adapter does not need a duplicate wire verb. `status.methods` is authoritative.

A frozen stop reached through a vblank parks at the end of that SH4 timeslice, after the scheduler
tick and interrupt update. This lets the restored scheduler resume without an older callback on
the host stack. Managed snapshots also preserve the interpreter's execution-unit and memory-access
cycle history. The native adapter writes a 24-byte `EMUCAPFC` header followed by the upstream
snapshot payload; all header integers are little-endian (unit: u32, memory count: u32, payload
length: u64). Raw snapshots from earlier producers lack this continuation and are rejected before
restore. Create new checkpoints with the maintained producer. Invalid header fields or lengths
are also rejected before changing the machine; the native payload still uses upstream validation.
Managed states are limited to 512 MiB, including the header, on both save and load.
Load checks the opened regular file and fixed header before allocating its payload.

`read_memory_batch` reads up to 64 ranges (64 KiB) of `ram`, `vram` and `aica` at one frozen stop
(vblank park or exec breakpoint) from their backing host arrays. `debug.execution_speed` sets an
integer 1–10000 percent or unlimited. Upstream Flycast paces only through the audio backend's
blocking push; the maintained hook in `audiostream.cpp` instead waits on a host clock over the
generated AICA samples, so pacing is the same with or without an audio device. An audible
limited 100 percent keeps the device wait (`audio_output` host constraint). Waits sleep in 10 ms
slices and answer read-only requests, so polling never advances a slow guest; other requests end
the wait. Above 100 percent or unlimited, the renderers stop waiting for the display refresh on
swap, as they do for Flycast fast-forward, so the display rate does not cap the target. Flycast
fast-forward reads back as unlimited. Frame steps follow the policy and stop
with `reason: "host_deadline"` at the synchronous budget.

A replacement Control MCP can reconnect without restarting Flycast. Do not treat a disconnected
socket as permission to relaunch: inspect `status.continuity`, `status.runtime_instance`, and
`get_failure_context` first. A blocked fatal SH-4 exception preserves its exact registers and recent
PC ring before upstream state changes, then permits read-only diagnostics in a bounded quarantine.
After collecting the evidence, `dismiss_failure` explicitly ends the quarantine and continues the
existing termination path; it is not guest recovery.

Native adapter limitations (graceful refusal): read/write watchpoints·instruction-unit step (given the freeze model)·dump_memory
(a flat-address 16MB dump is a read8 loop, so it is slow). The native adapter does implement
`set_trace`/`get_trace`/`watch_register`/`call_stack`; the fatal PC ring is separate from opt-in tracing.

At an SH-4 interpreter execution breakpoint, `get_state.processor_observation`
and the retained hit in `poll_events` carry the same `flycast.sh4_interpreter`
clock. The native `Sh4Cycles::now()` includes elapsed work inside the current
scheduler timeslice. Compare values within one launch and clock epoch. A native
CPU reset or state load changes the epoch. The clock measures Flycast's modeled
cycles with its configured interpreter ratio and issue pairing. Breakpoints
observe the outer dispatch loop. Each hit carries the absolute next opcode ordinal within its
clock epoch. The opt-in trace starts at the interpreter's actual opcode dispatch, after a
successful fetch and before the handler or FPU-disabled check. It also records nested branch
and RTE delay slots. An instruction-fetch exception produces no decoded opcode.

`get_trace` returns the fetched 16-bit word, ordinal, modeled tick, frame, fetch SR, and
dispatch registers including both integer and floating-point banks. `slot_kind` is 0 for an
ordinary dispatch, 1 for a branch delay slot and 2 for an RTE delay slot. RTE restores SR
between fetching its slot and executing it. The retained opcode supplies the disassembly
after guest RAM changes. The ring holds 4,096 rows and reports the number overwritten since
`set_trace(enabled=true)`. [Managed SH4 execution test](../../_tests/live/flycast/dispatch_trace.py)

**The exec breakpoint is instruction-precise via a hook in the interpreter's Run() loop** — build.sh injects
`if (g_emucap_bp_armed && emucap_exec_bp_check(pc)) emucap_bp_spin(pc);` into sh4_interpreter.cpp (when armed is false it only
checks the guard flag). On a hit, emucap_bp_spin stops and services the socket before that instruction executes.
Read/write watchpoints and `step(unit="instructions")` are refused because the required memory-access and instruction-step
contracts are not available under the native adapter's vblank-frame freeze model.

MCP launch enables audio with `sound:true` (default false). The shell launcher uses
`EMUCAP_MUTE=0`. Both write `aica.Volume` only in the emucap-owned config copy.

**Frozen screenshots use the last presented guest image.** The renderer publishes RGB after
each successful presentation, before the observation fence completes. Screenshot requests encode
that buffer on the emulation thread. Loading a state invalidates the image; advance until the
guest presents again before requesting a screenshot. A vblank without a presentation can retain
the previous image within the same execution generation.

⚠ **Input is injected at the game's consumption point, not into `kcode[]`.** The source of Flycast input is `kcode[4]` (Lua
`pressButtons` writes here too), but writing to the `kcode[]` global gets reset every frame by `os_UpdateInputState` (UI thread) and
races the emu thread's maple polling → dropped input. So build.sh **overrides `pjs->kcode` with the emucap-injected value in
`MapleConfigMap::GetInput` (emu-thread maple DMA, the point the game actually reads)** — deterministic, without races.
(Writing `mapleInputState` directly fails, overwritten by the kcode→mapleInputState copy.)

Build / run:
```bash
adapters/flycast/build.sh                  # sync source into the emucap build tree, inject hooks there, then build
# Preferred: MCP launch {"content_path": "<disc.gdi>", "system": "dc"}
# Fallback: adapters/flycast/launch.sh "<disc.gdi>" <listening_port>
```
The fallback launcher requires the current `status.listening_port`; it no longer defaults to `47800`. Its
per-port config copy, pidfile, and log live under the emucap data root (`EMUCAP_EMU_HOME` override, otherwise
the OS default shown below).
Default build output:
- macOS: `~/Library/Application Support/emucap/flycast-build/work/build/Flycast.app/Contents/MacOS/Flycast`
- Linux: `${XDG_DATA_HOME:-~/.local/share}/emucap/flycast-build/work/build/flycast`
- Windows build path (runtime qualification pending): `%LOCALAPPDATA%\emucap\flycast-build\work\build\Flycast.exe`
`FLYCAST_APP` may point to either the executable or a macOS `Flycast.app` bundle.
The adapter `build` identity uses the form
`<emucap-revision>@flycast-<upstream-revision>`, so `status.emulator_build` distinguishes both inputs.

⚠ macOS arm64: a rebuilt .app has no JIT signature, so **dynarec can crash before the adapter connects**. The build skips
recompiler initialization when the interpreter is selected, and the launcher also forces `Dynarec.Enabled=no` for the isolated
instance.

## Usage

The managed launcher runs Flycast from an emucap-owned launch-generation copy and seeds its isolated
`emu.cfg`. It does not inspect the user's default Flycast profile. Set `EMUCAP_FLYCAST_CONFIG` to an
absolute, bounded regular UTF-8 config file when an explicit import is needed; only the private copy
is changed. The legacy fallback uses `EMUCAP_EMU_HOME/flycast/<port>/` and retains its compatibility
behavior of seeding from an existing user config when present.
When a BIOS is required, the seeded `[config]` includes:
```ini
Dreamcast.BiosPath = <directory containing dc_boot.bin>
```
`Dreamcast.BiosPath` is the **directory** holding the user-supplied `dc_boot.bin` (see "What the user provides"); omit it if HLE-booting.

Procedure:
```bash
# 1) call emucap-mcp bootstrap/status and use the returned listening_port.
# 2) Prefer the MCP launch tool; it prepares the runtime copy, config, and native Flycast adapter.
# 3) Legacy fallback when running outside the MCP launch tool:
adapters/flycast/launch.sh "<disc.gdi>" <listening_port> [name]
# 4) control via emucap MCP tools: status → confirm {adapter:"flycast"}, then pause/get_state/read_memory/step/set_breakpoint
```

Addresses are all SH-4 addresses (main RAM `0x8C......`, 1ST_READ.BIN from `0x8C010000`). hex strings accepted.
For an accurate snapshot, read after `pause` (emucap determinism convention).

Pattern search scans up to 16 MiB per request and returns at most 4096 matches.
Exact hexadecimal patterns support overlapping matches and region-relative alignment.

The native debugger retains up to 128 active breakpoint registrations. Clearing a
registration frees its slot; duplicate addresses keep distinct breakpoint IDs.

### Bounded SH-4 recording

Managed launches with a verified build sidecar can record a single-file ELF, CDI
or CHD that the launcher staged for that generation. Read the advertised
`recording_capability` and request `frame_boundary`, `dreamcast_sh4_instruction`,
`dreamcast_sh4_instruction_fence` and optionally `frame_completed` using
`debug(record_window)`. The origin is `next_frame_boundary`. The producer
refuses an instruction breakpoint park, conflicting control operations, or a
changed content identity. A disc swap invalidates the original drive binding.

A fence records the next interpreter ordinal, the Flycast modeled SH-4 cycle and
the execution epoch at the interpreter park following VBlank. An SH-4 SLEEP
handler can invoke the scheduler internally. The interpreter checks the native
frame again at the park before sealing the interval. Each instruction row gives
the fetched word, fetch SR, execution SR and architectural registers. Slot kind
0 identifies an outer dispatch, 1 an ordinary delay slot and 2 an RTE delay
slot. GPR, banked GPR, FR and XF payloads are hexadecimal little-endian 32-bit
words. FPSCR identifies the selected floating-point bank. Read `host_build` for
the measured boot ROM and initial flash hashes and the observed HLE or external
BIOS choice. `verify-instruction-trace` checks the receipt and native ordinals.

The opt-in managed witness in `_tests/live/flycast/record_window.py` compares
the tail of each archive with the separately retained diagnostic ring. Use
`--kind sparse --compare --restore` to exercise SLEEP, two window partitions
and restore from the same checkpoint. Restore starts a new execution epoch.
The test compares absolute instruction ticks and all register/dispatch fields
while the published receipts retain their original epoch, ordinal and frame
coordinates. `--kind dense --compare --loss` runs an ELF that executes both
delay slot kinds and also forces a four-event limit. `--kind real --content
<single-file-disc> --compare` exercises the actual mounted disc. Run comparisons
on a frozen session after guest boot using `--start-frame`.

Cold starts can produce different initial flash hashes. Flycast writes the AICA
RTC into flash settings and uses that time to generate a missing console ID.
The campaign comparison includes this startup identity. The witness separately
reports equality of the instruction clocks and register payloads.

For large optical images, `--require-admission-progress` checks the managed
capture capsule for multiple zero-frame, zero-event, zero-byte heartbeats while
the native producer rehashes the staged disc. The hash and the archive share
one host deadline. The producer opens the sink and enables guest dispatch
capture after the staged bytes match the declared identity.

On builds advertising `load_state_verified`, `load_state(path, expected_sha256)` at a frozen interpreter VBlank checks the exact EMUCAPFC buffer passed to the deserializer. Inspect `get_state.verified_restore_field` for the receiving frame, opening clock and epoch, the first actual decoded SH-4 instruction with both register banks, and the independent next ordinal and tick at the next native VBlank. A null first row or closing fence means that boundary has yet to be observed. The diagnostic survives trace-ring overwrites. A debugger memory or input write during the observation discards it. The raw save hash identifies its bytes; its header lacks the source launch's frame or media identity.

### Marked SH-4 recording origin

Select `execution_profile="instruction_recording"` at managed Dreamcast launch with a single ELF, CDI or CHD and the generation's own configuration. The interpreter initializes the boot RTC with `0x77000000`. This also supplies the time used to initialize Dreamcast flash settings and seed the console ID generator. The actual initial BIOS/HLE and flash digests remain part of runtime identity.

1. Pause, advance to a native VBlank, then call `save_state(path, mark_external_origin=true)`. Supply a fresh output path. The pending file identifies the source launch, frame, modeled tick, native continuation, host, media, firmware and actual serialized bytes.
2. Launch the same content and profile in a disposable generation. From the same native continuation, use `debug(operation="calibrate_saved_dispatch", arguments={path, output_path})`. Calibration restores the pending state and runs one field to retain the first fetched SH-4 opcode and all 72 state words. A busy guest can park after the scheduler update. A guest whose SLEEP handler runs the scheduler can park after that opcode. A mismatch or an instruction breakpoint is rejected.
3. Run `emucap inspect-flycast-save FINAL` and use the resulting declaration as `save_start` for `record_window` with `external_save_alignment` and classes `frame_boundary`, `dreamcast_sh4_instruction`, `dreamcast_sh4_save_fence`, and `frame_completed`. A successful explicit marked restore resumes the source frame number. Adjacent ordinary windows select `dreamcast_sh4_instruction_fence`. A different first tick or register bit fails the saved window.

The native source and calibrated marker are separate artifacts. The recipe permits up to 64 MiB for the complete marker and includes only bytes emitted by the serializer's data pass. Preserve the expected final marker SHA-256 externally when sharing a recording declaration. Legacy EMUCAPFC files support ordinary state restore. [Managed qualification](../../_tests/live/flycast/saved_window.py)

### Standard controller port A DMA publication

On the recording interpreter with Maple publication support, select `dreamcast_maple_publication` and `dreamcast_maple_fence` alongside the frame boundaries and the SH-4 instruction/fence classes. Next-frame and marked external-save windows support this six-class request. A saved window requires an empty source Maple DMA queue, checked against the native save. Each resulting publication supplies the descriptor, destination, byte order, 16-byte native and applied RAM response, originating sample tick and next SH-4 dispatch ordinal. Frame fences count completed port A standard-controller GetCondition writes.

Use `dreamcast_maple_pad0_replay_v1` with selector 0 and a raw active-low digital word masked to 0x06fe for each expected publication. The scheduler preserves every other bit and writes the full packet to guest RAM. A plan-length mismatch prevents a complete receipt. Verify the bundle with `emucap verify-controller-polls`. The profile covers the standard pad on port A and the input function. VMU, keyboard, analog replay and other ports remain outside its scope.

### Standalone SH-4 ELF opcode lookup

`emucap lookup-dc-elf-fetch BUNDLE --manifest-sha256 DIGEST --elf FILE --address PC`
compares every observed fetch at the selected even PC in a verified native dispatch window
with the original managed ELF32 little-endian SH executable (up to 16 MiB). Reios loads
PT_LOAD entries by virtual address in header order, including zero-filled tails, and boots
at 0x8c010000. The receipt reports the ELF entry separately. Each byte has its own segment
and file offset or zero-fill status, so later overlapping segments take precedence.

The lookup resolves P1/P2 direct-mapped main RAM aliases. Other address segments retain
their observed CPU opcodes with unresolved image coordinates. Results distinguish ordinary
instructions, branch delay slots and RTE delay slots. Guest writes may change the bytes
before fetch. A matching opcode establishes equality with the initial image at that address.
Identifying the last writer requires separate memory evidence. Optical images use a different
boot and loading path.

### Standalone ELF title entry

A hidden managed launch with `execution_profile="instruction_recording"` and
`start_frozen=true` can stop before Reios's first title fetch. The staged
little-endian SH ELF32 executable must be at most 16 MiB and declare entry
`0x8c010000`. Both instruction bytes there must have unique file-backed
PT_LOAD mappings. Reios has already installed its boot state and elapsed SH-4
cycles at this point. Read `status.launch_start` to confirm the actual freeze.

Request `launch_first_instruction` with `frame_boundary`,
`dreamcast_sh4_instruction`, `dreamcast_sh4_elf_launch_fence` and
`frame_completed`. To observe native port A publications, also select
`dreamcast_maple_publication` and `dreamcast_maple_fence`. Entry uses native
input. The first ordinary dispatch must have ordinal zero and match the
opening SH-4 tick, the Reios entry PC, and the staged ELF word. Each later
window opens at `next_frame_boundary` with `dreamcast_sh4_instruction_fence`.
The public `lookup-dc-elf-fetch` command can independently re-read the source
file at the recorded PC. CDI/CHD boot, external BIOS entry, AICA ARM execution
and hardware power-on have separate evidence requirements.

### AICA ARM7 instruction observation

A hidden managed Dreamcast launch with `execution_profile: "flycast_aica_interpreter"` selects Flycast's ARM interpreter for the lifetime of the process. Both the staged executable SHA-256 and the 0009 source digest are checked before launch. The usual macOS arm64 host runs the AICA recompiler. Setting SH4 `Dynarec.Enabled=no` alone leaves that distinction intact. The AICA profile exposes `debug` operation `aica_trace`; use `status` to get the current capability revision after a state load.

With the guest frozen, use `action: "start", capacity: N` (1–131,072 rows), advance the guest with `step`, then call `action: "finish"` at the new frozen boundary. A complete interval satisfies `ordinal - first_ordinal == retained` and `dropped == 0`. Read the closed window using `action: "read"` with its `epoch`, `first_ordinal`, zero-based `offset`, and a `count` of 1–128. Advancing through more dispatches than the limit records the exact shortfall and refuses page reads. A state load discards the prior window and starts a fresh observer epoch. `action: "position"` reports the current epoch, next ordinal, tick, Flycast VBlank frame, reset count and ARM enable state.

Each row records the 32-bit value used by the real ARM interpreter decoder, its fetch PC, the decoder's actual condition-test result, R0–R15, effective CPSR, and the current SPSR with a validity flag. R15 is the operand-visible pipeline PC. The tick is measured before the opcode's own charge in `flycast.aica_arm7_interpreter`, with units `modeled_arm7_work_cycle`. The producer sums Flycast's opcode charges while its scheduler budgets 512 ARM cycles per 44.1 kHz sample. The counter stops while the sound CPU is reset-held. Audio sample time, wall time, and a shared order with SH4 require separate observations. The AICA diagnostic profile and existing SH4 archive profile have separate launch contracts.

### Recording AICA ARM7 instructions and SH4 uploads

On native build 0010, select `flycast_aica_interpreter` at launch and request `debug.record_window` at `next_frame_boundary`. The four default classes are `frame_boundary`, `dreamcast_aica_arm7_instruction`, `dreamcast_aica_arm7_instruction_fence` and `frame_completed`. The opening and closing fences read the native next-fetch ordinal and charged work. A reset-held sound CPU can have equal opening and closing coordinates. The offline reader checks pipeline R15, ARM condition flags, SPSR validity and charged cycles. Rows use the current visible register bank.

For SH4 uploads, replace the ARM-only fence with `dreamcast_aica_upload_fence` and add `dreamcast_aica_sh4_upload`. Flycast observes successful aligned SH4 `MOV.L Rm,@Rn` stores to `0xA0800000..0xA09FFFFC`. Each callback reports the source SH4 instruction and its clock, the committed data and backing word, and the next ARM dispatch ordinal and work clock. `verify-instruction-trace` reports the absolute upload counts and how often the first later ARM fetch at a transferred location found equal or different bytes. That comparison uses writes and fetches within the selected window. Unobserved writers can store the same value. Other SH4 addressing modes, G2 DMA, ARM stores, sound registers and DSP traffic have separate paths. Keep the two processor clocks in their native units.

Use `verify-instruction-campaign` for adjacent windows. It checks both the ARM frontier and the selected upload-count seam. Independent runtime comparisons also compare initial firmware identity. A host-clock-backed flash can yield a different initial hash on another launch.

Build 0011 also accepts the six classes `frame_boundary`, `dreamcast_aica_arm7_instruction`, `dreamcast_aica_sh4_upload`, `dreamcast_aica_wave_dma`, `dreamcast_aica_wave_dma_fence` and `frame_completed`. This view covers accepted AICA-channel G2 copies from contiguous physical main RAM to contiguous wave RAM, with 32-byte-aligned addresses and lengths. A transfer must fit within both regions. The producer compares the destination backing with the actual source after the copy, emits up to 256 bytes per row, then records Holly SPU DMA completion separately. A window with an active hardware DMA at either outer fence is refused.

The standard trace receipt reports ordered copy and completion counts, bytes copied, subsequent direct SH4 overwrites, and first ARM fetches that found equal or different words. Per-address attribution begins within each window. Campaigns require contiguous transfer and row counts across windows. Reverse transfers, mirrors, VRAM sources and unobserved writers are outside this view. A completion may set the Holly pending bit before the SH4 accepts an interrupt.

### Placed SH-4 decode from a recorded ELF

`emucap decode-dc-elf-fetch BUNDLE --manifest-sha256 DIGEST --elf TITLE.elf --ordinal N` verifies the complete instruction interval and hash of the managed standalone ELF, then decodes the serviced opcode at its original virtual PC. The result includes its dispatch ordinal, modeled tick, fetch and execution SR, FPSCR, file/zero-fill coordinates from the initial Reios load, and whether the initial halfword matches. A game can overwrite its own code.

The pinned SH-4 decoder uses FPSCR.PR and SZ to choose the instruction, FR to select the floating bank and execution SR.MD/RB to select the low GPR bank. Static control reports direct targets, indirect target expressions, return sites and slot PCs. For a native ordinary or RTE slot the reader checks the immediately preceding dispatch, the placed slot address and the fetch/execute status registers. For an untaken BF/S or BT/S Flycast executes the sequential successor in its outer loop; the receipt exposes it separately. A required neighbor outside the selected interval, a reserved opcode/mode or contradictory native slot is an error. Indirect target expressions describe the ISA; they do not establish a taken destination. [Managed ELF witness](../../_tests/live/flycast/typed_elf_fetch.py)
