"""Synthetic SNES ROM uploading a small SPC700 program through the IPL protocol."""
from pathlib import Path
import subprocess


def build_fixture(out, stopped=False):
    program = bytes.fromhex("e8 11 8f 0c f2 c4 f3 ab 20 e4 f3 2f fa")
    if stopped:
        program = program[:5] + bytes([0xff]) + program[6:]
    build_port_fixture(out, program, "Loop:\n  bra Loop")


def build_port_fixture(out, program, main_loop, nmi_handler="EmptyHandler"):
    if not 1 <= len(program) <= 254:
        raise ValueError("IPL fixture requires 1..254 bytes")
    here = Path(__file__).resolve().parent
    header = (here / 'snes-dma-observation.asm').read_text().split('.SECTION "program" FORCE')[0]
    assembly = header.replace('NMI EmptyHandler', f'NMI {nmi_handler}') + f'''
.SECTION "program" FORCE
Reset:
  sei
  clc
  xce
  rep #$10
  sep #$20
  lda #$aa
WaitIPL:
  cmp $2140
  bne WaitIPL
  lda #$00
  sta $2142
  lda #$04
  sta $2143
  lda #$01
  sta $2141
  lda #$cc
  sta $2140
WaitReady:
  cmp $2140
  bne WaitReady
  ldx.w #$0000
Upload:
  lda.w Program,x
  sta $2141
  txa
  sta $2140
WaitByte:
  cmp $2140
  bne WaitByte
  inx
  cpx.w #${len(program):04x}
  bne Upload
  stz $2141
  stz $2142
  lda #$04
  sta $2143
  lda #${len(program)+1:02x}
  sta $2140
{main_loop}
Program:
  .db {",".join(f"${byte:02x}" for byte in program)}
EmptyHandler:
  rti
.ENDS
'''
    (out / 'fixture.asm').write_text(assembly)
    (out / 'fixture.link').write_text('[objects]\nfixture.o\n')
    subprocess.run(['wla-65816', '-o', 'fixture.o', 'fixture.asm'], cwd=out, check=True)
    subprocess.run(['wlalink', 'fixture.link', 'fixture.sfc'], cwd=out, check=True)
