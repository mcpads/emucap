# MAME Neo Geo adapter

This adapter accepts three explicit profiles: `neogeo_mvs`, `neogeo_aes`, and
`neogeo_cd`. Hyper Neo Geo 64 is not an alias. Neo Geo Pocket/Color is the separate Mednafen
`ngp` profile.

Build the dedicated pinned MAME subset and the Rust bridge:

```sh
adapters/mame-neogeo/build.sh
cargo build --locked --release --bin emucap-mame-neogeo-bridge
```

The Neo Geo build has its own `adapters/mame-neogeo/work` tree. It does not reuse or replace the
PC-98 subset under `adapters/mame-pc98/work`. BIOS files, game sets, and disc media are user-supplied
and are never copied into this repository. For MVS, run MAME's `-verifyroms <driver>` against the
game and `neogeo.zip`; an old or decrypted set with different CRCs is not compatible merely because
its ZIP name matches. AES uses the `aes` driver, an official `aes.zip`, and the pinned
`neogeo.xml` software list from the MAME build. The cartridge ZIP stem selects an AES-compatible
software-list entry; set `EMUCAP_NEOGEO_HASH_PATH` only when that build-owned hash directory is
stored elsewhere. CD uses the `neocdz` driver, an official `neocdz.zip` BIOS (`neocd.bin` plus
`000-lo.lo`), and a CUE entry file. The launcher explicitly selects official BIOS variants and
rejects a missing CUE reference before starting. MAME's whole-set audit may still report optional
Universe BIOS variants that are not selected by these profiles.

The MCP launch path uses an emucap-owned MAME home and a dedicated 68000 bridge. `display:true`
explicitly authorizes the repository's fail-closed MAME wrapper to open a window; the default
remains headless. The supported surface includes:

- machine-global pause/resume selected through the M68000 main CPU;
- bounded profile-specific RAM reads and writes, 68000 state, instruction step, frame step, and
  run-frames;
- pausing 68000 exec/read/write breakpoints with public IDs, hit-time registers, bounded atomic RAM
  snapshots, one-shot event polling, and frozen-PC disassembly;
- a frozen-only, best-effort 68000 call stack from MAME's bounded native call/return history, with
  explicit completeness and dropped-history fields;
- frozen-frame PNG capture with frame and SHA-256 provenance;
- player-one A/B/C/D and directions with explicit ownership release; MVS adds coin/start/service,
  while AES and CD add start/select;
- native MAME save/load at a paused, settled scheduler boundary. Save completes after native
  serialization and file close; load completes after native restore and postload, without
  advancing guest time. Instruction hooks and pending anonymous timers reject with `unsafe_halt`.
  An uncertain restore terminates control. These operations require the maintained host's
  `settled_state_io` and `native_raster_state` capabilities. Both raster buffers, their display
  indices and partial-update state are preserved. Native files from before raster-history
  registration are rejected.
  Control composes state I/O with exact frame step and bounded RAM read into an atomic public
  `probe`. MAME 0.288 left the CDZ CD controller state unregistered and the
  driver unmarked for saves; shared MAME patch 0008 registers that state, marks CDZ save-capable
  and keeps the Neo Geo post-load hook from touching the audio ROM bank the CD models lack.

The main M68000 emits `neogeo_m68k_instruction` from the full native opcode handler. Each record contains the pipeline PC and fetched word, status register, data and address registers, both stack pointers, and the pre-handler device-cycle coordinate. A resumed microprogram keeps its previous ordinal. A supervisor STOP contributes one dispatch across repeated native wait callbacks. A faulting user-mode instruction contributes its original opcode and the exception vector leads to the next guest dispatch. After loading a save at an ambiguous retained STOP, a fresh decode or interrupt is required to reestablish the native ordinal.

The `neogeo_m68k_instruction_fence` samples the next native ordinal and total device cycles at the machine frame notifier. The producer accepts one interval per buffer, bounded to 131,072 opcodes. It requires the same screen frame, ordinal and tick when arming from the paused machine. The native snapshot of loaded ROM regions binds the selected MAME driver, BIOS index, software-list selection and SHA-256 of each allocated region after device initialization, before guest execution. Tags, sizes, storage order and word widths describe the bytes that were hashed. [Native prefetch, MOVEM, STOP, exception and reset witness](tests/m68k-dispatch.lua)

CD content identity uses the CUE entry file plus every unique referenced file. It includes the
declared filename, size, and bytes of each file, and reports per-file SHA-1 values so changing an
audio or data track changes the disc identity.

The shared source pin is MAME 0.289. Maintained macOS and Linux ARM64 subset builds pass
selected CDZ observation/pacing, input equivalence and repeated restore with breakpoints
at the Twinkle Star Sprites loading screen. Further game/profile checks, Windows and
Linux x86-64 remain open.

The maintained representative-game smoke was previously run with Metal Slug 2 and a matching MAME 0.288 set. It
verifies RAM mutation and native-state restore, `CREDIT 0` to `CREDIT 1` after coin input, and the
transition to the `HOW TO PLAY` screen after start input. Runtime media is not stored in the
repository:

```sh
cargo run --locked --release --example mame_neogeo_smoke -- \
  /path/to/mslug2.zip /path/to/neogeo.zip --display
```

The same smoke validates AES software-list launch, the 64 KiB RAM boundary, native state restore,
frozen screenshots, select ownership release, and the start transition:

```sh
cargo run --locked --release --example mame_neogeo_smoke -- \
  /path/to/mslug2.zip /path/to/aes.zip --aes
```

The maintained CD smoke uses a representative multi-track disc and verifies the complete CUE
graph, the 2 MiB RAM boundary, frozen-PC disassembly, exact frame step, frozen screenshots, and
start/select input cleanup. Optional evidence settings add a no-input control interval and keep
candidate/control/action PNGs. A semantic transition claim requires a stable no-input title
class, a bounded released action, a recognizable destination, and two independent cold runs:

```sh
cargo run --locked --release --example mame_neogeo_cd_smoke -- \
  /path/to/disc.cue /path/to/neocdz.zip
```

One synchronous frame advance is capped by `status.execution_limits.frame.max_count`; longer
travel must be split into terminally acknowledged calls. The current adapter does not expose
trace or the Z80 state. Breakpoint conditions, value filters, non-pausing hits, and
memory types other than the profile RAM are rejected before mutation. Results for MVS, AES, CD,
and Pocket/Color remain profile-specific and do not establish Hyper Neo Geo 64 support.

## Batched memory and execution speed

Neo Geo uses the [shared MAME memory and pacing contract](../mame-pc98/README.md#batched-memory-and-execution-speed).
`read_memory_batch` observes up to 64 ranges (64 KiB) at one frozen stop. `debug.execution_speed`
controls MAME's native governor from 0.1 to 10000 percent or unlimited when the connected producer
advertises the required bindings. The shared contract owns capability gates, backend memory
limits, write chunking and pacing-aware deadlines.

### Sound Z80 instruction windows

MVS, AES and CDZ can record the audio CPU with `frame_boundary`,
`neogeo_z80_instruction`, `neogeo_z80_instruction_fence`, and
`frame_completed` from `next_frame_boundary`. The native buffer holds up to
131,072 rows per frame. The managed archive also enforces its negotiated event
and byte limits. The 68000 and Z80 each have an independent view.

The MAME Z80 observer sees the first successful M1 bus read, before charging
that read or advancing PC and R. The opcode is the latched byte. Additional
prefix reads, HALT refreshes and interrupt entry do not emit guest
instructions. A row retains both sets of AF/BC/DE/HL, IX, IY, SP, WZ, I, R,
IM, IFF1/2, Q and QT. Its device clock is MAME's audio-CPU `total_cycles()`.
Fences carry its next dispatch ordinal, debugger epoch, cumulative HALT
refreshes, IRQ/NMI entries and device resets plus the external HALT/RESET and
instruction-HALT states sampled at that park. A device can consume scheduled
cycles across a frame with zero guest opcodes.

Every fetch carries a backing kind and byte offset. Kinds 1–4 denote the
loaded cartridge audio program, SM1 audio BIOS, cartridge board RAM, and CD
audio RAM, respectively. The cartridge view includes the low-area selector
and the bank entries for F000, E000, C000 and 8000. Offsets refer to the
runtime region as installed by MAME, including the banked ROM reload.
CD exposes flat 64 KiB audio RAM. An uploaded program's origin on disc needs a
separate media comparison.

The generated fixture in `tests/z80-dispatch.lua` exercises independent
prefix dispatch, register state, a selected cartridge ROM fetch, HALT refresh
and the CD hardware bus hold and reset. Set `EMUCAP_Z80_RESULT` to a writable
output and load it with MAME's `-debug -autoboot_script` using local firmware
and media. The managed qualification in
`_tests/live/mame/neogeo_sound_recording.py` verifies the archive offline,
compares two one-frame windows with a two-frame window, reloads a native save,
and compares actual opcode bytes against local media. Its reference fixtures
are Neo Bomberman for MVS/AES and the ISO9660 `Z80.Z80` file in the first
2352-byte data track of Twinkle Star Sprites for CDZ. The cart test uses
`--start-frame 420` on MVS or `80` on AES. The CD test uses
`--start-frame 2600 --data-track PATH`.

### Joint M68000 and Z80 recording

MAME patch 0024 adds an opt-in view for AES, MVS and CDZ. Select
`frame_boundary`, `neogeo_scheduler_instruction`,
`neogeo_scheduler_instruction_fence`, `neogeo_sound_latch`,
`neogeo_sound_latch_fence` and `frame_completed` with
`origin=next_frame_boundary`. Each dispatch retains the local CPU ordinal,
device cycle, PC, fetched opcode and full state from its independent profile.
The common tick is the order in which MAME invokes its interpreter hooks.
The M68000 and Z80 cycle counts belong to different clocks.

Both CPU counters and clocks, the two CPU epochs, sound interrupt and reset
counts, external HALT/RESET line states and guest HALT status are sampled at
the parked frame ends. The sound latch has its own absolute count. Each event
records the next common dispatch, the command or reply channel, the actual
byte and the native operation. A write request and its later synchronized
application are distinct events. The actor comes from MAME's currently
executing scheduler device. This identifies reads performed while no CPU is
executing, including input-port sampling. The trace covers the two command
and reply devices. YM2610 register transactions are outside this profile.

The native limits per frame are 262144 dispatches and 131072 latch operations.
An overflow invalidates the interval. To check the managed recorder on an
owned cartridge or disc, run `_tests/live/mame/neogeo_joint_recording.py --help`.
The CDZ witness accepts a local CUE and its ISO9660 data track for opcode
comparison. The generated native test is `tests/joint-dispatch.lua`.

The MVS power-on calendar affects the main CPU's earlier execution path.
The witness can load an owned native save before both independent launches
with `--shared-save FILE --shared-save-sha256 SHA256`. It requires that the
loaded state reports the frame immediately before the requested opening.
Both recordings still use `next_frame_boundary`; the state hash is test
evidence for the shared precondition. A comparison of cold runs preserves
differences in the absolute native ordinals.

### External saves at a 68000 screen fence

On a managed 0025 host, stop at a settled screen frame with the main 68000 recorder available. Clear breakpoints, drain stop events and release held inputs. Call `save_state` with a path and `mark_external_origin: true`. MAME serializes the ordinary native state. The bridge observes the first actual dispatch while advancing a frame, restores the exact state bytes, and previews the first dispatch again. It checks the fetched PC and opcode, all data and address registers, SR, both stack pointers and device cycles. The machine returns to the saved screen frame and tick in a fresh debugger epoch. A held STOP with ambiguous dispatch history cannot issue a mark.

The marked file wraps those MAME bytes with the screen coordinate, restored first row, driver, content, firmware, loaded ROM regions and emulator build identities. Use `emucap inspect-neogeo-save FILE` to obtain the `save_start` declaration. Pass it to `debug.record_window` with `external_save_alignment`, zero alignment frames, and the classes `frame_boundary`, `neogeo_m68k_save_fence`, `neogeo_m68k_instruction` and `frame_completed`. The recorder arms at restored ordinal zero. Its first fetched instruction may occur later than the opening device tick. Subsequent windows use `next_frame_boundary` with the regular instruction fence. The archive binds the marked file's digest and verifies the first actual dispatch again. A regular `save_state` still produces a native MAME file. [External-save and independent launch test](../../_tests/live/mame/neogeo_saved_dispatch.py)

### Replaying 68000 controller reads

On hosts advertising `neogeo_controller_poll_replay_v1`, add `neogeo_controller_read` and `neogeo_controller_read_fence` to the four main CPU classes. Use a marked save from the same emulator build or a subsequent screen boundary. Omitting `poll_replay` observes the values the guest received. For replay, supply ordered `{selector, controller_word}` entries. An empty plan requires zero reads. A plan may span multiple frames in one capture.

| Selector | Guest port | Active-low bits supplied by replay |
|---|---|---|
| 0 | P1 at `0x300000` and its mirrors | `0xff00` for directions and A/B/C/D |
| 1 | P2 at `0x340000` and its mirrors | `0xff00` for directions and A/B/C/D |
| 2 | SYSTEM at `0x380000` and its mirrors | MVS `0x0500` for both Start buttons. AES and CD `0x0f00` for Start and Select on both ports. |

The profile requires the standard MVS edge joystick or two standard AES/CD joystick cards. Each qualifying 68000 bus read records the aligned word address, active lanes, device tick, next CPU dispatch ordinal, native word and word delivered to the guest. Byte reads on the high lane and word reads consume entries. Low-lane-only accesses, debugger peeks and the MVS TEST mirrors consume none. The bus retains all bits outside the replay mask. The next dispatch ordinal locates a read even when the saved CPU was partway through an instruction.

Each screen frame has an independent opening and closing read counter. The native buffer holds 8,192 reads per frame. A request accepts up to 1,024 replay entries. An overflow, different selector or entry count mismatch prevents a complete receipt. Check the bundle with `emucap verify-controller-polls`. [Guest RAM and split-window test](../../_tests/live/mame/neogeo_controller_recording.py)

### Fixed program ROM fetches on Neo Bomberman

`emucap lookup-neogeo-cart-fetch BUNDLE --manifest-sha256 DIGEST --cart neobombe.zip --rom-info INFO.json --address PC`
checks the cartridge ZIP, the known 1 MiB `093-p1.p1` member and the entire native
`:cslot1:maincpu` region. Supply the JSON object returned by `get_rom_info` on the
same mounted game. The canonical region-table hash must match the bundle. The
reader also checks the selected driver, AES software and slot, region width,
size and byte order before comparing the CPU's recorded opcode with the file.

MAME maps this standard cartridge directly in the even PC range 0x000080
through 0x0FFFFE on AES and MVS. The low opcode byte is at member offset PC
and the high byte at PC+1. For vector addresses, the banked cartridge window
and other memory the receipt retains observed opcodes and omits file offsets.
The native recorder observes the CPU's decoded instruction register. A matching
word establishes equality with the fixed program member at that PC. Other
cartridge boards can install protection handlers or decrypt and bank their ROMs;
the reader currently qualifies Neo Bomberman. Neo Geo CD uses a separate RAM loader.

### Neo Geo CD IPL program fetches

`emucap lookup-neogeo-cd-fetch BUNDLE --manifest-sha256 DIGEST --cue GAME.cue --address PC`
verifies the disc graph from the native 68000 recording, then reads the original
ISO9660 root `IPL.TXT` and its named area-zero PRG files. The receipt includes
the CUE, track, IPL and PRG SHA-256 values, each PRG's start LBA and declared RAM
address, each instruction byte's PRG and track offsets, and the actual CPU
ordinal, clock and opcode samples. The initial disc file uses big-endian
68000 word order.

The supported layout has one MODE1/2048 or MODE1/2352 data track as track 01,
one binary file per track, one INDEX 01 in the data track, and up to 256 MiB of
data-track bytes. Contiguous root PRGs must fit the 2 MiB main RAM range.
Overlapping declarations remain visible as separate candidates, even if their
bytes agree. A unique declaration covering the whole word permits a comparison
outside the switched vector range. The CPU evidence records the word executed
from RAM. Determining which transfer or later writer supplied it requires
additional device or bus observations.

### Typed main-CPU dispatch

`lookup-neogeo-m68k-dispatch BUNDLE --manifest-sha256 HASH --ordinal N` applies the pinned MC68000 decoder to actual handler words, using the recorded logical PC and SR. It checks exact re-encoding and returns static accesses, control flow and the next observed dispatch when available. Repeat `--ordinal` to inspect multiple dispatches in one pass.

The original scalar class contains the incoming opcode word. The opt-in `neogeo_m68k_consumed_instruction` class additionally samples DBIN where the selected full handler uses the signed displacement for BRA.W and the fourteen conditional Bcc.W forms. Select it with `frame_boundary`, `neogeo_m68k_instruction_fence` and `frame_completed` under `next_frame_boundary`. A `bcc_extension` of 65536 marks a row without a qualified extension; all 65536 possible word values remain representable. BSR.W, DBcc and other extended forms require separate native operand hooks. Device ticks retain the original full-handler coordinate. The typed result does not substitute bytes read from the guest address space or a cartridge file.

The 0029 `neogeo_m68k_branch_instruction` field selects the same architectural rows and fence with additional BSR.W and DBcc operands. Request exactly this class, `neogeo_m68k_instruction_fence`, `frame_boundary` and `frame_completed` from `next_frame_boundary`. `lookup-neogeo-m68k-dispatch` returns the extension from the actual DBIN input to the target addition and whether that use occurred in a resumed handler. DBcc computes its candidate address before testing the condition. If the condition is false it decrements only the low word of Dn and branches unless that result is $ffff. BSR.W uses its displacement after the first stack bus write. The lookup exposes expected register, SR and successor alongside the next observed dispatch, when present. A pending exception can change the next dispatched PC.

The native side page pairs each operand with a fresh dispatch inside the same field. A partial instruction already in progress at the opening has no owned row. An owned BSR.W that has not reached the target addition at close cannot yield a complete branch field. Earlier classes retain their narrower contract. These operands establish the value used by the CPU regardless of RAM, BIOS or cartridge address; mapping to bytes in a named file requires separate source evidence.
