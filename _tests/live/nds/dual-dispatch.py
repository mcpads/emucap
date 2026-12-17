#!/usr/bin/env python3
"""Capture one mixed ARM/Thumb frame on both interpreter cores over authenticated RSP."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import struct
import subprocess
import time

from instruction_stops import cartridge, free_port, program


class Stub:
    def __init__(self, port):
        for attempt in range(200):
            try:
                self.socket = socket.create_connection(('127.0.0.1', port), timeout=5)
                break
            except OSError:
                if attempt == 199:
                    raise
                time.sleep(.025)
        self.socket.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.stream = self.socket.makefile('rb')

    def close(self):
        self.stream.close()
        self.socket.close()

    def receive(self):
        while (byte := self.stream.read(1)) != b'$':
            assert byte == b'+', byte
        data = bytearray()
        while True:
            available = self.stream.peek()
            assert available
            end = available.find(b'#')
            if end >= 0:
                data.extend(self.stream.read(end))
                self.stream.read(1)
                break
            data.extend(self.stream.read(len(available)))
        assert int(self.stream.read(2), 16) == sum(data) % 256
        self.socket.sendall(b'+')
        return data.decode()

    def command(self, text):
        data = text.encode()
        self.socket.sendall(b'$' + data + b'#' + f'{sum(data) % 256:02x}'.encode())
        return self.receive()



def interrupt_program(cpu):
    # Set a synthetic BIOS callback, enable VBlank, initialize distinct user and FIQ
    # banks, then sleep via ARM9 CP15 WFI or the ARM7 HALTCNT register. The
    # callback acknowledges IF before returning through the built-in IRQ vector.
    words = [
        0xe321f01f, 0xe3a08088, (0xe59f4058, 0xe59f4060)[cpu], (0xe28f5044, 0xe28f504c)[cpu], 0xe5845000,
        0xe3a04301, 0xe3a05008, 0xe1c450b4, 0xe3a05001, 0xe5845210, 0xe5845208,
        0xe321f0d1, 0xe3a08055, 0xe3a0d077, 0xe3a0e066, 0xe361f01f, 0xe321f01f,
        0xe3580088, 0x13a060de, 0xe3a070aa,
    ]
    words.extend([0xee075f90, 0xeafffff4] if cpu == 0 else [0xe59f401c, 0xe3a05080, 0xe5c45000, 0xeafffff2])
    words.extend([0xe3a04301, 0xe3a05001, 0xe5845214, 0xe12fff1e,
                  0x00803ffc if cpu == 0 else 0x03fffffc, 0x04000301])
    return struct.pack('<' + 'I' * len(words), *words)


def check_interrupt_rows(cpu, base, words, rows):
    vector = (0xffff0018, 0x18)[cpu]
    assert rows[0][3:5] == (vector, (0xea000095, 0xea000000)[cpu]), rows[0][3:5]
    guest = {r[3] - base: r for r in rows if base <= r[3] < base + len(words)}
    switch = guest[0x40]
    assert switch[22] & 31 == 17 and switch[24] == 1
    assert switch[14] == 0x55 and switch[25] == 0x88 and switch[32] == 0x55
    assert switch[37:39] == (0x77, 0x66) and switch[47] & 31 == 31
    skipped, following = guest[0x48], guest[0x4c]
    assert skipped[4] == 0x13a060de and skipped[22] & (1 << 30)
    assert skipped[12] == following[12] != 0xde
    assert skipped[22] & 31 == 31 and skipped[23:25] == (0, 0)
    assert skipped[14] == skipped[25] == 0x88 and skipped[32] == 0x55
    assert rows[0][22] & 31 == 18 and rows[0][23] & 31 == 31
    assert rows[0][24] == 1 and rows[0][49] == rows[0][23]
    assert rows[0][41:43] == rows[0][19:21]
    assert rows[-1][3] == base + (0x50, 0x58)[cpu]
    return dict(cpu=cpu, rows=len(rows), first_pc=vector, first_tick=rows[0][2],
                wait_pc=rows[-1][3], wait_tick=rows[-1][2], inactive_fiq_r8=skipped[32])
def verify(binary, out, interrupts, irq_transitions=False):
    out.mkdir(parents=True, exist_ok=False)
    rom = out / 'mixed.nds'
    words = [interrupt_program(0), interrupt_program(1)] if interrupts else [program(3), program(7)]
    cartridge(rom, words)
    token = secrets.token_hex(24)
    ports = [free_port(), free_port()]
    with ExitStack() as stack:
        log = stack.enter_context((out / 'native.log').open('wb'))
        proc = subprocess.Popen([str(binary), '--arm9gdb', str(ports[0]), '--arm7gdb', str(ports[1]),
                                 '--disable-sound', str(rom)], cwd=out, stdout=log, stderr=log,
                                env=dict(os.environ, EMUCAP_NATIVE_DEBUG_TOKEN=token))
        def stop():
            proc.terminate()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        stack.callback(stop)
        stubs = [Stub(port) for port in ports]
        for stub in stubs:
            stack.callback(stub.close)
            assert stub.command('qEmucap,auth:' + token.encode().hex()) == 'OK'
        stub = stubs[0]
        assert stub.command('qEmucap,traceVersion') == 'NDT1'
        def step_frame():
            assert stub.command('QEmucap,framestep:1').startswith(('S','T'))
            for _ in range(100):
                if 'parked' in stub.command('qEmucap,haltstate'):
                    return
                time.sleep(.002)
            raise AssertionError('scheduler failed to park')
        if irq_transitions:
            assert stub.command('qEmucap,irqVersion') == 'NIRQ1'
        step_frame()
        if irq_transitions:
            epoch, _, first = map(int, stub.command('qEmucap,irqCursor').split())
        opening = list(map(int, stub.command('qEmucap,tracePosition').split()))
        assert list(map(int, stub.command(f'qEmucap,traceStart:{opening[0]},3,1200000').split())) == opening
        step_frame()
        closing = list(map(int, stub.command('qEmucap,traceFinish').split()))
        assert closing[:2] == [opening[0] + 1, opening[1]]
        assert closing[-1] == closing[2] - opening[2]
        ordering = bytearray(closing[-1])
        digest = hashlib.sha256()
        irq_events = []
        if irq_transitions:
            epoch2, retained, end = map(int, stub.command('qEmucap,irqCursor').split())
            assert epoch2 == epoch and retained <= first < end
            assert end - first == 4
            raw = list(map(int, stub.command(f'qEmucap,irqRead:{epoch},{first},4').split()))
            assert len(raw) == 64
            irq_events = [raw[i:i+16] for i in range(0,64,16)]
            assert stub.command(f'qEmucap,irqRead:{epoch+1},{first},1') == 'OFF_FENCE'
            assert stub.command(f'qEmucap,irqRead:{epoch},{end},1') == 'OFF_FENCE'
        examples = []
        for cpu, base in enumerate((0x02000000, 0x03800000)):
            local = 3 + 2 * cpu
            rows = closing[local] - opening[local]
            assert (0 < rows < 100) if interrupts else rows > 256
            last = opening[local + 1]
            widths = set()
            interrupt_rows = []
            for offset in range(0, rows, 256):
                count = min(256, rows - offset)
                encoded = stub.command(f'qEmucap,tracePart:{cpu},{offset},{count}')
                data = bytes.fromhex(encoded)
                assert len(data) == 220 * count
                digest.update(data)
                for i, row in enumerate(struct.iter_unpack('<3Q49I', data)):
                    ordinal, absolute, tick, pc, opcode, width = row[:6]
                    registers = row[6:22]
                    cpsr, spsr, valid = row[22:25]
                    assert ordinal == opening[local] + offset + i
                    idx = absolute - opening[2]
                    assert 0 <= idx < len(ordering) and not ordering[idx]
                    ordering[idx] = cpu + 1
                    assert last <= tick <= closing[local + 1]
                    last = tick
                    assert width == (2 if cpsr & 32 else 4)
                    assert registers[15] == pc + 2 * width
                    if interrupts:
                        interrupt_rows.append(row)
                        continue
                    assert base <= pc < base + len(words[cpu])
                    assert opcode == int.from_bytes(words[cpu][pc-base:pc-base+width], 'little')
                    mode = cpsr & 31
                    assert valid == (mode not in (16,31))
                    if not valid:
                        assert spsr == 0 and list(row[25:32]) == list(registers[8:15])
                    if width not in widths:
                        examples.append(dict(cpu=cpu, ordinal=ordinal, global_ordinal=absolute,
                                             tick=tick, pc=pc, opcode=opcode, cpsr=cpsr))
                    widths.add(width)
            if interrupts:
                examples.append(check_interrupt_rows(cpu, base, words[cpu], interrupt_rows))
                if irq_transitions:
                    taken, returned = [e for e in irq_events if e[1] == cpu]
                    assert (taken[2], returned[2]) == (0, 1)
                    vector, resume = taken[7], taken[6]
                    assert vector == (0xffff0018, 0x18)[cpu] and taken[12] == resume + 4
                    assert taken[13] & taken[14] & 1 and taken[15] and not taken[9] & 128
                    assert taken[11] == taken[9] and taken[10] & 0xbf == 0x92
                    # The other core may dispatch before this processor reaches its vector.
                    dispatch = {r[0]: r for r in interrupt_rows}
                    row = dispatch[taken[4]]
                    assert (row[3], row[4], row[22], row[23]) == (vector,taken[8],taken[10],taken[11])
                    assert row[1] >= taken[3] and row[2] >= taken[5]
                    row = dispatch[returned[4]]
                    assert (row[1],row[2],row[3],row[4],row[22],row[23]) == (returned[3],returned[5],returned[6],returned[8],returned[9],returned[11])
                    assert returned[10] == taken[9] == returned[11]
                    assert dispatch[returned[4]+1][3] == returned[7] == resume
            else:
                assert widths == {2,4}
        assert all(ordering) and closing[-1] == closing[3]-opening[3]+closing[5]-opening[5]
        assert stub.command('qEmucap,traceClear') == 'OK'
        assert stub.command(f'qEmucap,traceStart:{closing[0]},3,1') != 'OFF_FENCE'
        step_frame()
        assert stub.command('qEmucap,traceFinish') == 'TRACE_LOST'
        assert stub.command('qEmucap,traceClear') == 'OK'
        restore = {}
        if interrupts:
            # Saved clock and bank state can be replayed while producer ordinals
            # remain process-local and a new scheduler epoch identifies the restore.
            state = (out / 'at-vblank.state').as_posix().encode().hex()
            assert stub.command('QEmucap,savestate:' + state) == 'OK'
            observed = []
            for iteration in range(2):
                if iteration:
                    assert stub.command('QEmucap,loadstate:' + state) == 'OK'
                    assert stub.command('qEmucap,tracePosition') == 'OFF_FENCE'
                step_frame()
                fence = list(map(int, stub.command('qEmucap,tracePosition').split()))
                assert stub.command(f'qEmucap,traceStart:{fence[0]},1,200') == ' '.join(map(str, fence))
                step_frame()
                stop = list(map(int, stub.command('qEmucap,traceFinish').split()))
                assert stop[-1] == stop[3] - fence[3] and stop[5] > fence[5]
                assert stub.command('qEmucap,tracePart:1,0,1') == 'BAD_ARGS'
                buf = bytes.fromhex(stub.command(f'qEmucap,tracePart:0,0,{stop[-1]}'))
                observed.append((fence, b''.join(buf[i+16:i+220] for i in range(0,len(buf),220))))
                assert stub.command('qEmucap,traceClear') == 'OK'
            assert observed[0][0][1] != observed[1][0][1]
            assert observed[0][1] == observed[1][1]
            restore = dict(epochs=[obs[0][1] for obs in observed],
                           same_arm9_coordinate_sha256=hashlib.sha256(observed[0][1]).hexdigest())
        fetched = []
        if not interrupts:
            fence = list(map(int, stub.command('qEmucap,tracePosition').split()))
            for cpu, (core, base) in enumerate(zip(stubs, (0x02000000, 0x03800000))):
                sample = core.command('qEmucap,clockRegs').split('|')
                regs = struct.unpack('<17I', bytes.fromhex(sample[-1]))
                pc, cpsr = regs[15:]
                width = 2 if cpsr & 32 else 4
                before = int.from_bytes(words[cpu][pc-base:pc-base+width], 'little')
                # A NOP on the first latched ADD avoids changing the ARM/Thumb loop.
                if before == (0xe2800003, 0xe2800007)[cpu]:
                    after = 0xe1a00000
                elif before == 0x3201:
                    after = 0x3202
                else:
                    after = before ^ 1 if before & 0xff00 == 0x2200 else None
                assert after is not None, (cpu, pc, before)
                data = after.to_bytes(width, 'little').hex()
                assert core.command(f'M{pc:x},{width:x}:{data}') in ('', 'OK')
                assert core.command(f'm{pc:x},{width:x}') == data
                fetched.append(dict(cpu=cpu, pc=pc, before=before, replacement=after))
            assert stub.command(f'qEmucap,traceStart:{fence[0]},3,1200000') == ' '.join(map(str, fence))
            step_frame()
            assert len(stub.command('qEmucap,traceFinish').split()) == 8
            for witness in fetched:
                page = bytes.fromhex(stub.command(f"qEmucap,tracePart:{witness['cpu']},0,32"))
                rows = list(struct.iter_unpack('<3Q49I', page))
                first = rows[0]
                assert first[3:5] == (witness['pc'], witness['before'])
                assert any(r[3:5] == (witness['pc'], witness['replacement']) for r in rows[1:])
            assert stub.command('qEmucap,traceClear') == 'OK'
        (out / 'result.json').write_text(json.dumps(dict(opening=opening, closing=closing, examples=examples,
                native_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(), rows_sha256=digest.hexdigest(),
                global_order_sha256=hashlib.sha256(ordering).hexdigest(), overflow_rejected=True, restore=restore, prefetched=fetched, irq_events=irq_events),indent=2)+'\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--interrupts', action='store_true')
    parser.add_argument('--irq-transitions', action='store_true', help='validate both accepted IRQ and exception-return hooks against dispatched instructions')
    args = parser.parse_args()
    if args.irq_transitions and not args.interrupts:
        parser.error('--irq-transitions requires --interrupts')
    verify(args.binary.resolve(), args.output.resolve(), args.interrupts, args.irq_transitions)
