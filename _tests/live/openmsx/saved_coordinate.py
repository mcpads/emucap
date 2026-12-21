"""Read the pinned openMSX 22 native save from a cartridge or disk witness."""
import gzip
import hashlib
import xml.etree.ElementTree as ET
import zipfile


def check_saved_coordinate(path, observation):
    assert observation['before'] == observation['after']
    raw = path.read_bytes()
    assert observation['bytes'] == len(raw)
    assert observation['sha256'] == hashlib.sha256(raw).hexdigest()
    if zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as archive:
            raw = archive.read('machine.state')
    root = ET.fromstring(gzip.decompress(raw))
    assert root.get('openmsx_version') == 'openMSX 22.0'
    cpu = root.find('machine/cpu')
    assert cpu.findtext('z80Active') == 'true'
    regs = cpu.find('z80/regs')
    assert regs.get('version') == '3'
    stored = {n.upper(): int(regs.findtext(n)) for n in
              ('af', 'bc', 'de', 'hl', 'af2', 'bc2', 'de2', 'hl2', 'ix', 'iy',
               'pc', 'sp', 'i', 'r', 'im')}
    iff1, iff2 = (regs.findtext(n) == 'true' for n in ('iff1', 'iff2'))
    after_ei = bool(int(regs.findtext('previous')) & 0x100)
    stored['IFF'] = int(iff1) | int(iff2) << 1 | int(iff1 and not after_ei) << 2
    before = observation['before']
    assert stored == before['state'], (stored, before['state'])
    vdp, = root.findall("machine/config/device[@type='VDP']/frameCount")
    assert int(vdp.text) == before['vdp_frame']
    tick = before['processor_observation']['clock']['value']
    assert int(cpu.findtext('z80/clock/lastTick/time')) == tick
    return stored


def check_verified_restore(witness, path, observation):
    assert witness.call('status')['verified_state_load']['argument'] == 'expected_sha256'
    before = witness.call('get_state')
    digest = observation['sha256']
    wrong = ('0' if digest[0] != '0' else '1') + digest[1:]
    failure = witness.call('load_state', dict(path=str(path), expected_sha256=wrong), error=True)
    assert 'declared identity' in str(failure), failure
    assert witness.call('get_state') == before
    receipt = witness.call('load_state', dict(path=str(path), expected_sha256=digest))
    assert (receipt['loaded'], receipt['bytes'], receipt['sha256']) == (
        str(path), observation['bytes'], digest)
    restored = witness.call('get_state')
    parked = observation['before']
    assert restored['state'] == parked['state']
    assert restored['processor_observation']['clock'] == parked['processor_observation']['clock']
    assert restored['processor_observation']['clock_epoch'] != before['processor_observation']['clock_epoch']
    return receipt
