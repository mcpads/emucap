# xemu original Xbox adapter

This adapter builds xemu from the source commit pinned in `upstream.lock` and applies the checked
patch stack needed for managed input, exact frame stops, hidden rendering, screenshots, and
Xbox-aware disc changes. Build products remain under the ignored `work/` directory.

```sh
./adapters/xemu/build.sh
```

The macOS build needs Xcode command-line tools and `dylibbundler`. xemu's dependency extraction
needs Python 3.8 through 3.13 with PyYAML. Set `EMUCAP_XEMU_PYTHON` if no compatible `python3` is first
on `PATH`. Linux uses xemu's normal source-build prerequisites. The build script verifies
the [DSP56300 0.1.3 archive](https://github.com/xemu-project/dsp56300/releases/tag/v0.1.3)
for the target platform against its SHA-256 before running Meson. The Windows cross build
uses the x86-64 GNU archive even when the build host runs Linux.

Managed launch requires an operator-owned firmware inventory. Set `EMUCAP_XEMU_FIRMWARE` to an
absolute directory containing `mcpx_1.0.bin`, `Complex_4627.bin`, and `xbox_hdd.qcow2`. The launcher
verifies regular-file shape and records the exact digest of every input. It copies MCPX, flash, and
the HDD template into the generation directory; the first two copies are read-only and the HDD copy
is writable. If an optional 256-byte `xemu_eeprom.bin` is present it is copied too, otherwise xemu
creates a generation-local EEPROM. The source inventory and the user's normal xemu profile are never
modified.

The canonical system id is `xbox`. Because `.iso` is shared by many systems, managed launch requires
an explicit system id. A raw XISO is accepted; a loose `default.xbe` and later Xbox platforms are
outside this adapter.

Display and host audio are separate launch choices. Both default to disabled. Use `display:true`
for the isolated native window and `sound:true` for audible output; either may be enabled without
the other. The generation settings bind the requested audio policy explicitly, so hidden launch
does not inherit xemu's audible default.

The generation-local settings also bind xemu's keyboard controller to physical port 1, which is API
port 0. This creates the guest-visible XID device without depending on a user's profile and keeps
native keyboard input available whenever emucap does not own the input override. The native patch rejects
an engaged override if that controller is not bound instead of reporting a false success.
`debug(operation="describe")` reports the callable analog axes and their exact integer
ranges. `set_input` replaces the complete port-0 state: omitted axes are neutral, an explicitly
neutral axis still owns the controller, and empty buttons plus axes return ownership to native
input. The `l` and `r` button names remain full-trigger aliases; combining one with an explicit
value for the same trigger fails before mutation.

Disconnecting Control releases held buttons and axes in both the default and
instruction recording profiles. The bridge verifies native ownership before
accepting another controller. If it cannot confirm release, stop that generation.
The [disconnect check](../../_tests/live/xemu/controller_disconnect.py) uses
`qemu-img` and a generated reset program. Pass `--native PATH_TO_XEMU` for direct
control and add `--broker target/release/emucap-broker` to exercise the broker relay.

The live bridge exposes the common debugger baseline only when both the pinned QMP extension and the
GDB endpoint are ready. The patch stack preserves an already-held QEMU big lock when a TCG data
watchpoint re-enters its interrupt path. A watchpoint hit during x86 interrupt injection completes
the matched guest-memory access and schedules the debugger stop after injection instead of
invalidating a translation block under that lock. Ordinary MTTCG watchpoints likewise retranslate
one instruction without invalidating the translation block that is still executing. Without those
guards, a valid stack watchpoint can abort or stall the host instead of reporting a debugger stop.
xemu always starts with `-S`;
`start_frozen: true` preserves that
pre-first-instruction boundary, while an ordinary launch resumes only after both endpoints pass the
readiness check. The live methods include state, memory, pause/resume, exact frame and instruction stepping, port-0
button and analog input with native handback, screenshot, reset, Xbox-aware disc replacement, CPU
breakpoints, disassembly, best-effort call stack, and frozen save/load. State paths hold an
emucap-owned container rather than a raw xemu snapshot. It binds the same managed generation's
internal VM/HDD snapshot to EEPROM bytes, the exact disc, machine and host build identities, and
controller topology. The ordinary container belongs to its source generation. Loading a different or modified disc is rejected before mutation. Load remains frozen,
reconciles owned breakpoints and input, and proves both QMP and GDB serviceability; a failed load is
rolled back to the prior frozen state or marked unresolved if recovery cannot be proved.
In the instruction-recording profile, saving at a native VBlank fence records its
frame, dispatch epoch, next ordinal and TCG icount. The bridge checks the fence before
and after serialization, then checks its frame, ordinal and tick in the new epoch on
load. A save at an instruction stop reports `boundary: frozen`. An ordinary profile
also reports `frozen` because it does not observe the dispatch fence. The frame counter
remains available in both cases.
A recording-profile VBlank save can also be loaded in a fresh managed session.
After stopping the source VM, keep the standalone QCOW2 file named by
`storage.hdd_path` in the ordinary state JSON. Run the following command with
that closed disk or a byte-identical copy.

```sh
emucap seal-xbox-image-state source-state.json snapshot.qcow2 > image-state.json
```

Launch the same game with `execution_profile="instruction_recording"`,
`start_frozen=true`, `display=false` and `xbox_snapshot_hdd` set to the absolute
path of that QCOW2 file. The launch copies it into the new session. Call
`load_state` with the absolute path of `image-state.json`. Admission checks the
image digest, named VM snapshot, disc, boot firmware, initial EEPROM, executable,
runtime libraries and TCG timing profile. The restored state also has to match
the recorded NV2A frame, next dispatch ordinal and tick. The small JSON receipt
requires the matching snapshot image for future restores.
To record from the external save, capture a complete x86 instruction window immediately after saving in the original generation. Pass its directory and manifest digest to `seal-xbox-image-state` with `--source-window` and `--manifest-sha256`. The seal carries the original dispatch ordinal, TCG tick and 145 state cells. After launching with the sealed HDD, use the declaration from `emucap inspect-xbox-save <seal.json>` as the `save_start` for `record_window`. Select origin `external_save_alignment` and the four classes `frame_boundary`, `xbox_x86_save_fence`, `xbox_x86_instruction_block` and `frame_completed`. The recorder restores the snapshot before arming the first native interval. The source window must contain at least one dispatch.

[Independent managed restore test](../../_tests/live/xemu/saved_vblank.py)

The native LPC v2 snapshot also saves the phase of the alternating field-pin bit
read from the power-management GPIO port. Reset starts in the low phase. An LPC
v1 snapshot has no recorded phase, so its first read after load returns bit 5
set. The managed generation and host identity checks above still apply.
The v0.8.141 build uses NV2A snapshot format 6. It preserves the PTIMER timer,
vertex shader fog state, PGRAPH command attributes and active inline vertices,
rebuilds renderer cache state, and releases FIFO ownership on decode failures.
The PGRAPH payload uses revision 2. The native loader rejects older NV2A formats.
Keep the original host for existing snapshots and start a fresh session after upgrading.

Host API 4 mutually
authenticates both native control transports before QMP sends its greeting or GDB attaches.
The negotiated debug `probe` operation validates its bounded frame and memory request before
mutation, then loads one such container, advances by exact NV2A boundaries, and reads the resulting
frozen memory without a public-request gap. Breakpoint preemption returns the interrupted boundary
and retains its event instead of being flattened into completion.

Host API 2 adds frozen `read_memory_batch`: up to 64 ordered ranges and 64 KiB total from
`main` RAM in one QMP command. All ranges are validated before the NV2A FIFO and PGRAPH writers
are parked for the copy. Repeated and overlapping ranges retain request order. The receipt reports
the generation, stop epoch, frame counter and guest virtual clock. Rebuild with
`adapters/xemu/build.sh`.

The Xbox profile uses host API 4 and fixed instruction-count scheduling for
`debug.execution_speed`: integer 1–1000% or unlimited, while running or frozen. Managed launch
selects single-thread TCG with `shift=3,align=off,sleep=off`; pacing changes only host waits.
The bridge verifies the complete native clock profile against the managed generation.
On the verified single-vCPU TCG profile, `instruction_count_capability` describes
the native `qemu.tcg_icount` instruction-count domain. A frozen `get_state`,
completed GDB instruction step, or bridge-matched instruction-step breakpoint
pairs CS:EIP and registers with the native count and `qemu.virtual_ns` before
any resume. EIP is a segment offset. Compare observations within the same
launch and clock epoch. A bridge-issued state replacement or reset advances
the epoch. A GDB continue breakpoint can be inspected with frozen `get_state`.
Its queued asynchronous event carries no independently captured timing receipt.
The native counter accounts TCG execution, and QEMU virtual time also includes
clock bias such as idle warp. On Xbox, guest RDTSC returns
`floor(virtual_ns * 733333333 / 1000000000) + tsc_offset` modulo 2^64.
The generated reset ROM exercised the zero-offset case under shifts 0 and 3:
a NOP and a MUL BL between RDTSC reads consumed the same virtual interval.
Pentium hardware-cycle timing remains unqualified.

Pacing transaction version 1 returns previous and final policies from one BQL-owned command;
older hosts are rejected before a set. Malformed or lost results retire uncertain control with
available evidence. A bridge-side cached policy is never used for rollback.
Policy survives reset/load within the generation, and a new launch starts at 100%.
NV2A and APU work follow guest virtual time. Host throughput can limit the achieved rate.
This profile passed menu, matched-gameplay and rebuilt-producer lifecycle checks on hidden/muted
macOS Apple Silicon. Remaining display/sound and platform qualification precede broader production adoption.

The `main` memory type is the complete 64 MiB physical RAM region at offset zero. The `cpu` type is
the current i386 virtual address space. The bridge bounds xemu's GDB physical-memory mode to one
`main` request and restores virtual mode on every terminal path, so an unmapped CPU page cannot
make a full RAM dump fail or silently change the meaning of the next debugger request.

The dashboard boot PoC verifies isolated configuration, explicit audio policy, hidden OpenGL
rendering, a three-frame frozen-to-frozen step, GDB register and memory access, input
acquire/release, a 640x480 PNG, and fail-loud missing-disc handling. A separate representative game
XISO smoke reached game-visible menus and consumed confirm and directional input; audible output
was observed with `sound:true`. That smoke is evidence for the managed path, not a broad xemu game
compatibility claim. Narrow debugger validation also completed a full 64 MiB physical-RAM dump,
returned both write-watchpoint and exec-breakpoint interruptions without losing the bridge, replaced
the DVD while frozen, and decoded the controlled reset vector at `0xfffffff0`. The state-container
path has separate fake-transport coverage for save, intervening state change, load, frozen
serviceability, exact EEPROM restoration, failed-load rollback, and atomic probe completion and
interruption. Release runtime validation is a separate gate.

Only `status.methods` and the negotiated MCP drawers describe callable operations. The adapter does
not expose unimplemented operations as a future-method list.

Published state snapshots remain on the managed generation disk until that generation is
removed. Overwriting a container preserves the backing snapshot for any copied containers;
repeated saves can therefore increase the generation disk's size.

## Guest dispatch recording

On macOS, launch with `execution_profile="instruction_recording"`, `start_frozen=true`, and `display=false` to enable the 64-entry diagnostic ring
through `get_trace`, and bounded lossless recording through `record_window`.
The launch receipt records `xbox_tcg_instruction_recording` and a conditions hash covering the single-instruction translation mode and the verified guest clock profile. A regular hidden, start-frozen launch uses the ordinary TCG execution path.
Request `xbox_x86_instruction_block` with `xbox_x86_instruction_fence` from
`next_frame_boundary`. Both endpoints must be stopped NV2A frame boundaries
with the same reset/load epoch. Reset begins an ordinal sequence, and restoring
a managed state restores the saved dispatch ordinal and starts a new epoch.

On a fresh snapshot-image launch, patch 0028 advertises `xbox_xid_report` and
`xbox_xid_report_fence`. Select both alongside the x86 block, its ordinary or
saved fence, and both frame boundaries. Each report records the next x86 ordinal,
TCG tick, endpoint transfer kind, length and the 20 native and delivered bytes.
The `xbox_xid_port0_replay_v1` entries supply an eight-bit digital word,
`xid_controls` (eight pressure bytes followed by four little-endian signed stick
axes), and a selector equal to `(transfer << 8) | length`. Control IN uses
transfer 0 and interrupt IN uses 1. Independent saved launches exercised control
GET_REPORT on the generated guest and checked its OHCI DMA destination.
[Managed USB recording test](../../_tests/live/xemu/xid_recording.py)

The 0029 managed macOS `instruction_recording` profile can record from the
controlled start before any guest dispatch. For the first window request
`launch_first_instruction` with `frame_boundary`, `xbox_x86_instruction_block`,
`xbox_x86_launch_fence` and `frame_completed`. Use `next_frame_boundary` and the
ordinary CPU fence for subsequent windows. The frozen opening has frame, ordinal
and TCG count zero. The first one-instruction TB debits one count before its
pre-body observation. The reader checks physical fetch and CS:EIP against the
architectural reset vector, then checks every decoded byte against the supplied
512-byte MCPX image. The fence's boot proof contains its last 64 bytes, the SHA-256
state after the first 448 bytes, and the firmware manifest's flash, disk-template
and EEPROM digests. Guest execution, a debugger edit or a restore revokes the
launch opening. A later machine reset cannot recreate it.

The native x86 translator latches the decoded bytes and operand/address sizes.
An instrumented single-instruction TCG translation block samples registers before
the guest body, after QEMU charges that block to the instruction counter. A REP
string instruction appears on each native dispatch, including the zero-count
check. HLT idle time can advance virtual time with an empty instruction stream.
The envelope tick is raw `qemu.tcg_icount`. Each row also carries
`qemu.virtual_ns`. Pentium hardware-cycle timing remains unmeasured.

Each EIB1 state has 145 little-endian u32 cells. Multi-cell scalars store the low
word first. The following positions describe the state at dispatch.

| Cells | Value |
| --- | --- |
| 0–6 | Linear PC, EIP, first and last physical fetch addresses (two cells each), byte count |
| 7–16 | Actual decoder bytes (four cells, zero padded), operand/address/code widths, CPL, prefix mask, EFLAGS |
| 17–26 | Virtual ns (two cells), EAX, ECX, EDX, EBX, ESP, EBP, ESI, EDI |
| 27–58 | ES, CS, SS, DS, FS, GS, TR, LDT. Each stores selector, base, limit, flags |
| 59–74 | GDTR base/limit, IDTR base/limit, CR0/2/3/4, DR0/1/2/3/6/7, A20 mask |
| 75–101 | MXCSR, x87 control/status/empty mask, eight physical 80-bit x87 registers (significand low/high, exponent/sign) |
| 102–138 | XMM0–7 (4 cells each), SYSENTER CS/ESP/EIP, EFER (two cells) |
| 139–144 | Interrupt delivery count (two cells), last vector, delivery kind (none, exception, software INT, hardware IRQ), error, physical-fetch validity |

The recorder admits up to 8,000,000 dispatches and 256 MiB of EIB1 data per
frame. An unknown physical fetch, incomplete decoder bytes, inconsistent fence
or exhausted budget invalidates coverage. Frozen exec breakpoints and held
inputs must be cleared before recording. The snapshot of the latest interrupt
delivery supports instruction context. Individual interrupt entry and return
events have a separate contract.

To check whether a recorded interval executed the mounted title, pass its raw XISO
and the manifest SHA-256 returned by the recorder to the live witness.

```sh
python3 _tests/live/xemu/title_dispatch.py \
  --content "$XISO" --bundle "$BUNDLE" --manifest-sha256 "$MANIFEST_SHA256"
```

The command verifies native ordinal coverage and the disc digest, traverses the
XDVDFS root to find `default.xbe`, then compares consecutive dispatches with
the on-disc bytes in its executable sections. The JSON includes 16 matching
ordinals, PCs, file offsets and opcode bytes by default. Use `--count` to
choose a different run length. A kernel-only interval can have complete
dispatch coverage while yielding no title match.

### NV2A submission and interrupt observations

In the managed `instruction_recording` profile, `get_trace` also returns a
`device_events` snapshot. `device_observation_capability` lists the selected
producer hooks. The 256-entry ring retains accepted channel DMA PUTs, PFIFO
attempts to dispatch a nonzero method 0x100, actual NV097 NO_OPERATION
consumption, PGRAPH notification pending, the ensuing PCI pin update and x86
hardware-interrupt delivery. The snapshot reports the current epoch,
`[first_sequence, next_sequence)` and `overwritten`. Reset or state load opens a
new observation epoch. Reads leave the ring intact.

An executing vCPU PUT identifies its own dispatch. Each PFIFO/PGRAPH callback
takes the most recent CPU dispatch sample under the producer's observation
mutex. A sample can stay fixed while the CPU is halted; the device has no
measured guest clock here. PCI pin updates include the before/after masks, pin
number, interrupt-disable state and edge. A hardware interrupt carries the
accepted vector, interrupted PC, architectural interrupt count, icount, virtual
ns and the ordinal of the next CPU dispatch at native interrupt-delivery entry.
The next instruction row supplies the handler PC when gate validation succeeds.
The 0027–0029 CPU event leaves its parent empty.
`parent_role=latest_channel_put` identifies the PUT visible at a PFIFO attempt;
the pull→method→pending→pin links follow the actual synchronous native call.

With patch 0030, capability version 2 adds the actual NV2A INTx assertion,
Xbox LPC routing to IRQ3, the master PIC input transition and the PIC
acknowledgement. The input snapshot contains the real IRR before and after
the callback, its previous input level, the mask and edge/level mode.
A newly observed edge can acquire one input parent. Another high input while
that request is pending makes its ownership `overlapping_inputs`. A level-mode
request, an inherited pending request or a request with no observed edge
reports `unknown`. Both cases leave the acknowledgement's input parent empty.

`cpu_pic_vector_read` identifies the x86 CPU's synchronous PIC vector read.
When this read returns the acknowledged IRQ3 vector, the CPU hardware
interrupt event carries the acknowledgement sequence. A guest handler can
independently inspect the PIC ISR, the device's pending register and the
IRETD stack, then match the next actual dispatch. Requests for other PIC
lines and the GPU worker's hardware cycle count are outside this surface.
[Masked, shared-line and inherited IRQ controls](../../_tests/live/xemu/pic_irq3.py)

To compare an interval, save `next_sequence` before advancing, then read again
while frozen. Check that the epoch is unchanged and that the starting cursor
is still retained. Use the CPU ordinals and native instruction fences to join
these samples with the archive. The device ring covers the two reads; a worker
can run while the CPU is parked. [Generated DMA/IRQ witness](../../_tests/live/xemu/pgraph_notification.py)

### Lookup of executed bytes in a raw XISO

`emucap lookup-xbox-xbe-fetch BUNDLE --manifest-sha256 DIGEST --disc GAME.iso --address LINEAR_PC`
verifies the whole instruction window, pins the disc SHA-256, finds the unique
root `default.xbe` in XDVDFS, and returns the embedded XBE SHA-256 and extent.
The reader compares the actual 1–15 TCG decoder bytes with the nominal XBE
header and section ranges at the linear PC (CS base plus EIP). Each byte has
its own candidate list with section index, executable flag and offsets in both
the XBE and the disc. This handles instructions spanning sections and pages.

A sole file-backed candidate for every byte permits an equality check. Multiple
candidates, a virtual tail, or an address outside the header and sections leave
the comparison unknown. An address can have a nominal file coordinate even
when there were zero dispatches at that PC. Each observed width/equality group
reports its count plus first and last actual CPU samples, including both execute
TLB physical endpoints. Disc attribution expresses equality with the file image.
RAM writes, overlay loaders and identical copied code require separate provenance.
Malformed or unreadable media and incomplete instruction archives fail verification.
