"""Verify same-valued SM83 writes and restore-inherited code in independent native launches."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
def cartridge(header, system, root):
    rom = bytearray(32768)
    rom[0x104:0x134] = header.read_bytes()[0x104:0x134]
    rom[0x143] = 0x80 if system == "gbc" else 0
    for pc, body in [(0x100,"00 c35001"),(0x150,"f3 31f0df 3e3c ea00c1 3ec9 ea01c1 cd00c1 3e3c ea00e1 cd00c1 c32002"),(0x220,"00 cd00c1 c33002"),(0x230,"18fe")]:
        data=bytes.fromhex(body)
        rom[pc:pc+len(data)]=data
    if system=="gbc":
        # The same execution address reads bank 2, bank 3, and bank 2 again.
        rom[0x169:0x16c]=bytes.fromhex("c38001")
        banked=bytes.fromhex("3e02 e070 3e04 ea00d1 3ec9 ea01d1 cd00d1 "
                             "3e03 e070 3e0c ea00d1 3ec9 ea01d1 cd00d1 "
                             "3e02 e070 cd00d1 c32002")
        rom[0x180:0x180+len(banked)]=banked
    rom[0x14d]=(-sum(rom[0x134:0x14d])-25)&255
    rom[0x14e:0x150]=(sum(rom)&65535).to_bytes(2,"big")
    path=root/("guest."+system)
    path.write_bytes(rom)
    return path

def run(binary, header, system, root):
    path=cartridge(header, system, root)
    for phase in ("origin","restore"):
        env=dict(os.environ, HOME=str(root), XDG_CONFIG_HOME=str(root), GB_WRAM_PHASE=phase,
                 GB_WRAM_OUT=str(root), GB_WRAM_READER=str(HERE.parents[2]/"adapters/mesen2/emucap_gb_wram.lua"))
        subprocess.run([binary,"--gameboy.model="+("GameboyColor" if system=="gbc" else "Gameboy"),"--testRunner","--timeout=15","--donotSaveSettings",
            "--debug.scriptWindow.allowIoOsAccess=true",HERE/"gb-wram-writer.lua",path],
            check=True,timeout=30,env=env,stdout=subprocess.DEVNULL)
    return dict(image_sha256=hashlib.sha256(path.read_bytes()).hexdigest(),origin=(root/"result").read_text(),
                state_sha256=hashlib.sha256((root/"origin.mst").read_bytes()).hexdigest(),restore=(root/"restore-result").read_text())

if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,required=True)
    p.add_argument("--header",type=Path,required=True)
    args=p.parse_args()
    for system in ("gb","gbc"):
        with tempfile.TemporaryDirectory() as tmp:
            print(json.dumps({system:run(args.binary.resolve(),args.header,system,Path(tmp))}),flush=True)
