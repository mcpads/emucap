#!/usr/bin/env python3
"""Drive a real core, debugger and graphics task callback over the native library ABI."""
import argparse
import ctypes as C
import hashlib
import json
import os
import shutil
from pathlib import Path
from contextlib import nullcontext
import struct
import traceback


FIXTURE_BASE = 0x803f0000

def inject_register_fixture(core):
    pc = 0x800fb45c  # first decoder PC after frame 1 in the pinned diagnostic ROM
    # Preserve the two original straight-line instructions at a rendered task
    # return, then return to the same game code. The private test memory checks
    # FR mode changes, 64-bit integer/FPR paths, LL/SC, and an annulled branch.
    original = [core.DebugMemRead32(pc+i*4) for i in range(2)]
    assert original == [0x8fbf0014, 0x27bd0018], (hex(pc), original)
    words = [
        0x3c1a803f, 0x375a0800, 0xff480000, 0xff5b0008,
        0x00004010, 0xff480010, 0x00004012, 0xff480018,
        0x40086000, 0xaf480020, 0x3c1b2400, 0x011b4025,
        0x40886000, 0x3408abcd, 0x0008403c, 0x35089876,
        0x01000011, 0x01000013, 0x44a83000, 0x00000000,
        0x3c1bfbff, 0x377bffff, 0x40086000, 0x011b4024,
        0x40886000, 0x34083210, 0x44883800, 0xc3480040,
        0xe3480040, 0x51000001, 0x3408dead, 0x00000000,
        0xdf480010, 0x01000011, 0xdf480018, 0x01000013,
        0x8f480020, 0x40886000, 0xdf480000, 0xdf5b0008,
    ]
    jump = lambda addr: 0x08000000 | ((addr >> 2) & 0x03ffffff)
    words.extend([original[0], jump(pc+8), original[1]])
    for index, value in enumerate(words):
        core.DebugMemWrite32(FIXTURE_BASE+4*index, value)
    core.DebugMemWrite32(pc, jump(FIXTURE_BASE))
    core.DebugMemWrite32(pc+4, 0)
    return words


def check_register_fixture(rows, words):
    # Rows use the exact 700-byte native order, including CP0 and the FR-selected FPR view.
    by_pc = {r[2]-FIXTURE_BASE: r for r in rows}
    assert all(r[4] == words[(r[2]-FIXTURE_BASE)//4] for r in rows)
    assert 0x78 not in by_pc                    # not-taken BEQL annuls its delay slot
    row = by_pc[0x4c]                           # after MTHI, MTLO and DMTC1
    expected = 0x0000abcd00009876
    assert row[14] == row[38] == row[39] == row[78] == expected and row[52] & 1<<26
    row = by_pc[0x6c]                           # FR=0, odd single view changed
    assert not (row[52] & 1<<26) and row[78:80] == (0x9876,0x3210)
    assert by_pc[0x70][-1] == 1 and by_pc[0x74][-1] == 0
    assert by_pc[0x74][14] == 1 and by_pc[0x7c][14] != 0xdead
    assert by_pc[(len(words)-1)*4][5] == 1
    return dict(count=len(rows), hi_lo_f6=expected, fr0_f7=row[79], llbit_after_ll=1,
                llbit_after_sc=0, annulled_pc=FIXTURE_BASE+0x78)


def run(root, output, mode, rom_file, synthetic, boot=False, entry_bound=None, block_bytes=None, block_output=None, expect_block_loss=False):
    output.mkdir(parents=True, exist_ok=False)
    os.environ['EMUCAP_N64_DISPLAY'] = '0'
    core_path = next(p for p in (root/'libmupen64plus.dylib', root/'libmupen64plus.so.2',
                                 root/'mupen64plus.dll') if p.is_file())
    core = C.CDLL(str(core_path))
    pointer = C.c_void_p
    log_type = C.CFUNCTYPE(None, pointer, C.c_int, C.c_char_p)
    state_type = C.CFUNCTYPE(None, pointer, C.c_int, C.c_int)
    callback = C.CFUNCTYPE(None)
    callback_u32 = C.CFUNCTYPE(None, C.c_uint32)
    log_file = (output/'core.log').open('w')

    @log_type
    def log(_, level, msg):
        log_file.write(f'{level} {msg.decode(errors="replace")}\n')

    @state_type
    def state(_, param, value):
        pass

    def require(rc):
        assert rc == 0, rc

    config = output / 'config'
    config.mkdir()
    # Rice edits its shared-data INI at shutdown. A raw diagnostic run owns its
    # own exact copy of all runtime data and leaves the verified build immutable.
    data = output / 'data'
    data.mkdir()
    metadata = json.loads((root / 'emucap-mupen64plus-build.json').read_text())
    for name, digest in metadata['data_sha256'].items():
        target = data / name
        shutil.copy2(root / name, target)
        assert hashlib.sha256(target.read_bytes()).hexdigest() == digest
    require(core.CoreStartup(0x020001, os.fsencode(config), os.fsencode(data), None, log, None, state))
    section = pointer()
    require(core.ConfigOpenSection(b'Core', C.byref(section)))
    for name, typ, value in [(b'R4300Emulator',1,mode),(b'EnableDebugger',3,1),(b'OnScreenDisplay',3,0)]:
        require(core.ConfigSetParameter(section, name, typ, C.byref(C.c_int(value))))
    if rom_file is None:
        rom = early_task_rom()
        (output/'early-task.z64').write_bytes(rom)
    else:
        rom = rom_file.read_bytes()
    require(core.CoreDoCommand(1, len(rom), C.c_char_p(rom)))
    plugins = []
    for kind, stem in [(2,'mupen64plus-video-rice'),(4,'mupen64plus-input-sdl'),(1,'mupen64plus-rsp-hle')]:
        path = next(root.glob(stem+'.*'))
        plugin = C.CDLL(str(path))
        require(plugin.PluginStartup(pointer(core._handle), None, log))
        require(core.CoreAttachPlugin(kind, pointer(plugin._handle)))
        plugins.append((kind,plugin))

    @callback
    def initialized():
        if not boot:
            core.DebugSetRunState(2)

    @callback_u32
    def updated(pc):
        if not boot:
            return
        try:
            last = (C.c_uint64*8)()
            if 'boot' not in state_result:
                assert pc == 0xa4000040 and core.DebugEmucapLastDispatch(last,8) == 0
                core.DebugGetCPUDataPtr.restype = C.c_void_p
                def regs(kind, typ, size):
                    return list(C.cast(core.DebugGetCPUDataPtr(kind), C.POINTER(typ))[:size])
                words = [core.DebugMemRead32(0xa4000000+i) for i in range(0x40,0x1000,4)]
                logical = logical_rom(rom[:0x1000])
                assert struct.pack('>1008I',*words) == logical[0x40:0x1000]
                gpr = regs(2, C.c_uint64, 32); cp0 = regs(5, C.c_uint32, 32)
                assert cp0[12] == 0x34000000 and cp0[16] == 0x7006e463
                assert gpr[11] == 0xffffffffa4000040 and gpr[19] == gpr[21] == 0
                assert core.DebugMemRead32(0xa4040010)&1, 'RSP must start halted'
                state_result['boot'] = dict(pc=pc, gpr=gpr, cp0=cp0, first_word=words[0],
                    dmem_copy_sha256=hashlib.sha256(logical[0x40:0x1000]).hexdigest())
                if entry_bound is not None:
                    entry = (C.c_uint64*5)()
                    assert core.DebugEmucapTraceLaunch(0, entry, 5)==1
                    assert list(entry)[0:4]==[0,1,0,0] and entry[4]==words[0]
                    if block_bytes:
                        assert core.DebugEmucapTraceBlockLaunch(entry_bound,block_bytes,entry,5)==1
                    else:
                        assert core.DebugEmucapTraceLaunch(entry_bound,entry,5)==1
                    state_result['opening']=list(entry)
                require(core.DebugStep())
            else:
                assert core.DebugEmucapLastDispatch(last,8) == 1
                assert last[1] == 0 and last[3] == 0xa4000040 and last[4] == 0x04000040
                assert last[5] == state_result['boot']['first_word'] and last[6]==0
                state_result['first_dispatch'] = list(last)
                require(core.DebugSetRunState(2))
        except BaseException:
            errors.append(traceback.format_exc())
            core.DebugSetRunState(2);core.CoreDoCommand(6,0,None)

    @callback
    def vi():
        pass

    u64 = C.c_uint64
    core.DebugEmucapTraceStart.argtypes = [u64,C.c_uint,C.POINTER(u64),C.c_uint]
    core.DebugMemRead32.restype = C.c_uint32
    before = (u64*4)()
    after = (u64*5)()
    state_result = {}
    words = []
    errors = []

    @callback_u32
    def frame(raw):
        try:
            available = core.DebugEmucapTraceVersion()
            if mode != 0:
                assert available == 0 and core.DebugEmucapTracePosition(before,4) == 0
                state_result['unsupported_mode'] = mode
                core.CoreDoCommand(6,0,None)
                return
            assert available == 1
            if boot:
                assert raw == 0 and core.DebugEmucapTracePosition(before,4) == 1
                assert before[0] == 1 and before[1] == state_result['first_dispatch'][0]
                assert before[2] > 0
                state_result['first_rendered_callback'] = list(before)
                if entry_bound is not None:
                    assert core.DebugEmucapTraceLaunch(0,(u64*5)(),5)==0
                    finished=(u64*5)();rc=core.DebugEmucapTraceFinish(finished,5)
                    if block_bytes:
                        assert rc == (-2 if expect_block_loss else 1), (rc, expect_block_loss)
                    if block_bytes and rc == 1:
                        assert list(finished) == [*before, before[2]]
                        count = core.DebugEmucapTraceBlockPart(0,None,0)
                        assert count > 0
                        total = size = last_tick = 0
                        digest = hashlib.sha256()
                        buf = (C.c_uint8*24576)()
                        with (block_output.open('xb') if block_output else nullcontext()) as sink:
                            for i in range(count):
                                n = core.DebugEmucapTraceBlockPart(i,buf,len(buf))
                                assert 708 <= n <= len(buf)
                                data = bytes(buf[:n])
                                magic,cells,rows,ordinal,tick = struct.unpack_from('<4sHHQQ',data)
                                assert magic == b'EIB1' and cells == 171 and 1<=rows<=4096
                                assert ordinal==total and last_tick<=tick<=before[3]
                                if not i:
                                    assert tick == 0 and list(struct.unpack_from('<4I',data,24)) == list(state_result['first_dispatch'])[3:7]
                                    assert list(struct.unpack_from('<32Q',data,40))==state_result['boot']['gpr']
                                    assert list(struct.unpack_from('<32I',data,312))==state_result['boot']['cp0']
                                total += rows
                                last_tick=tick
                                size += n
                                digest.update(data)
                                if sink:
                                    sink.write(struct.pack('<I',n))
                                    sink.write(data)
                        assert total == before[2] and size <= block_bytes
                        state_result['blocks']=dict(count=count,bytes=size,rows=total,sha256=digest.hexdigest())
                    elif block_bytes or before[2]>entry_bound:
                        assert rc==-2
                        state_result['overflow_rejected']=True
                    else:
                        assert rc==1 and list(finished)==[*before,before[2]]
                        rows=[]
                        for i in range(before[2]):
                            b=(C.c_uint8*700)()
                            assert core.DebugEmucapTracePart(i,1,b,700)==1
                            ordinal,tick,pc,physical,op,slot=struct.unpack_from('<QQIIII',bytes(b))
                            assert ordinal==i and (ordinal or [tick,pc,physical,op,slot]==list(state_result['first_dispatch'])[2:7])
                            if not ordinal:
                                assert list(struct.unpack_from('<32Q',bytes(b),32))==state_result['boot']['gpr']
                                assert list(struct.unpack_from('<32I',bytes(b),304))==state_result['boot']['cp0']
                            rows.append(dict(ordinal=ordinal,tick=tick,pc=pc,physical=physical,opcode=op,delay_slot=slot))
                        state_result['rows']=rows
                    assert core.DebugEmucapTraceClear()==1
                core.CoreDoCommand(6,0,None)
            elif raw == 0:
                core.DebugGetCPUDataPtr.restype = C.POINTER(C.c_uint32)
                pc = core.DebugGetCPUDataPtr(1)[0]
                if synthetic:
                    words.extend(inject_register_fixture(core))
                state_result['entry_pc'] = pc
                state_result['entry_opcodes'] = [core.DebugMemRead32(pc+i*4) for i in range(6)]
                assert core.DebugEmucapTracePosition(before,4) == 1 and before[0] == 1
                assert core.DebugEmucapTraceStart(before[0],500000,before,4) == 1
            elif raw == 1:
                assert core.DebugEmucapTraceFinish(after,5) == 1
                assert after[0] == before[0] + 1 and after[1] == before[1]
                assert after[4] == after[2] - before[2] > 256
                digest = hashlib.sha256()
                slots = 0
                last_tick = before[3]
                samples = []
                fixture_rows = []
                for offset in range(0,after[4],256):
                    count = min(256,after[4]-offset)
                    buf = (C.c_ubyte*(count*700))()
                    assert core.DebugEmucapTracePart(offset,count,buf,len(buf)) == count
                    data = bytes(buf)
                    digest.update(data)
                    for i, row in enumerate(struct.iter_unpack('<2Q4I34Q32I32Q3I',data)):
                        ordinal,tick,pc,physical,op,delay = row[:6]
                        if offset == 0 and i < 10:
                            state_result.setdefault('entry_dispatches', []).append([pc,op,delay])
                        assert ordinal == before[2]+offset+i and last_tick <= tick <= after[3], (ordinal,last_tick,tick,after[3])
                        last_tick = tick
                        if words and FIXTURE_BASE <= pc < FIXTURE_BASE + 4 * len(words):
                            fixture_rows.append(row)
                        assert pc % 4 == 0 and physical % 4 == 0 and delay in (0,1) and row[6] == 0
                        if pc & 0xc0000000 == 0x80000000:
                            assert physical == pc & 0x1ffffffc
                        if not row[52] & (1<<26):  # cp0[12] Status.FR
                            assert all(value < 2**32 for value in row[72:104])
                        if delay:
                            slots += 1
                            if len(samples) < 4:
                                assert core.DebugMemRead32(pc) == op
                                samples.append(dict(pc=pc,physical=physical,op=op,ordinal=ordinal,tick=tick))
                if words:
                    state_result["synthetic"] = check_register_fixture(fixture_rows, words)
                assert slots > 0
                state_result.update(opening=list(before),closing=list(after),delay_slots=slots,samples=samples,
                                    rows_sha256=digest.hexdigest())
                assert core.DebugEmucapTraceClear() == 1
                assert core.DebugEmucapTraceStart(after[0],1,before,4) == 1
            elif raw == 2:
                assert core.DebugEmucapTraceFinish(after,5) == -2
                assert core.DebugEmucapTraceClear() == 1
                state_result['overflow_rejected'] = True
                core.CoreDoCommand(6,0,None)
        except BaseException:
            errors.append(traceback.format_exc())
            core.CoreDoCommand(6,0,None)

    require(core.DebugSetCallbacks(initialized,updated,vi))
    require(core.CoreDoCommand(15,0,C.cast(frame,pointer)))
    assert core.DebugEmucapTracePosition(before,4) == 0
    require(core.CoreDoCommand(5,0,None))
    assert core.DebugEmucapTracePosition(before,4) == 0
    for kind,plugin in reversed(plugins):
        require(core.CoreDetachPlugin(kind))
        require(plugin.PluginShutdown())
    require(core.CoreDoCommand(2,0,None))
    require(core.CoreShutdown())
    log_file.close()
    assert not errors, errors
    assert state_result
    state_result['core_sha256'] = hashlib.sha256(core_path.read_bytes()).hexdigest()
    state_result['rom_sha256'] = hashlib.sha256(rom).hexdigest()
    (output/'result.json').write_text(json.dumps(state_result,indent=2)+'\n')


def early_task_rom():
    # The R4300 writes an OSTask type of one to SP DMEM, then clears SP halt.
    # do_SP_Task calls new_frame on this very store, before the branch runs.
    image=bytearray(0x20000)
    image[:4]=bytes.fromhex('80371240')
    image[0x20:0x34]=b'EMUCAP HLE ENTRY    '
    image[0x3e]=0x45
    words=[0x3c08a400,0x34090001,0xad090fc0,0x3c0aa404,0xad490010,0x34090005,0x1000fffd,0]
    struct.pack_into('>8I',image,0x40,*words)
    return bytes(image)


def logical_rom(rom):
    unit = {bytes.fromhex('80371240'):1, bytes.fromhex('37804012'):2,
            bytes.fromhex('40123780'):4}[rom[:4]]
    return b''.join(rom[i:i+unit][::-1] for i in range(0,len(rom),unit)) if unit>1 else rom


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--root',type=Path,required=True)
    p.add_argument('--output',type=Path,required=True)
    p.add_argument('--mode',type=int,choices=[0,1,2],default=0)
    media=p.add_mutually_exclusive_group()
    media.add_argument('--rom',type=Path)
    media.add_argument('--early-task',action='store_true')
    p.add_argument('--synthetic', action='store_true')
    p.add_argument('--boot-entry',action='store_true',help='sample HLE cold launch and count to first rendered task')
    p.add_argument('--entry-bound',type=int,help='arm 0021 native entry capture with this capacity')
    p.add_argument('--block-bytes',type=int,help='0022 EIB1 archive byte budget')
    p.add_argument('--block-output',type=Path,help='also retain length-prefixed compact blocks')
    p.add_argument('--expect-block-loss', action='store_true', help='require an unsealable compact interval')
    args = p.parse_args()
    if args.expect_block_loss and not args.block_bytes: p.error('--expect-block-loss requires --block-bytes')
    if args.block_output and not args.block_bytes: p.error('--block-output requires --block-bytes')
    if args.block_bytes is not None and (not args.entry_bound or not 1<=args.block_bytes<=256*1024**2): p.error('--block-bytes requires --entry-bound and a positive budget of at most 256 MiB')
    if args.entry_bound is not None and (not args.boot_entry or not 1<=args.entry_bound<=(32000000 if args.block_bytes else 500000)): p.error('--entry-bound requires --boot-entry, a supported positive capacity')
    if args.boot_entry and (args.mode or args.synthetic): p.error('--boot-entry requires a pure interpreter and untouched guest')
    run(args.root.resolve(),args.output.resolve(),args.mode,None if args.early_task else args.rom or args.root/'m64p_test_rom.v64', args.synthetic,args.boot_entry,args.entry_bound,args.block_bytes,args.block_output,args.expect_block_loss)
