use super::super::super::ledger::{Kind, Origin};
use super::*;

fn at(cpu: u64) -> Stamp {
    Stamp {
        frame: 1,
        id: cpu as u32 * 3,
        startup: false,
        master: cpu * 64,
        cpu,
        ordinal: cpu as u32,
        pairs: 0,
    }
}

fn event(cpu: u64, kind: u8, a: u32, value: u8) -> Event {
    Event {
        when: at(cpu),
        a,
        b: 0,
        c: 0,
        kind,
        actor: 0,
        value,
        aux: 0,
    }
}

fn instruction(cpu: u64, a: u16, p: u8) -> Row {
    Row {
        frame: 1,
        ordinal: cpu as u32,
        master: at(cpu).master - 22,
        cpu,
        kind: Kind::AluBegin,
        bus: 0x8000,
        offset: u32::from(p),
        owner: 0x8000,
        value: a,
        actor: 0,
        opcode: 0x8d,
    }
}

fn store(s: &mut Display, port: u16, value: u8, effect: u32) -> Result<()> {
    let cpu = s.writes + 1;
    let rom = [0x8d, port as u8, (port >> 8) as u8];
    let m = Memory {
        rom: &rom,
        ..Default::default()
    };
    let r = instruction(cpu, u16::from(value), 0x30);
    s.observe(r);
    let fetch = Event {
        actor: 1,
        ..event(cpu, 6, r.master as u32, 0x30)
    };
    let regs = Event {
        b: u32::from(value),
        aux: 0x8d,
        ..event(cpu, 7, 0x8000, 0)
    };
    let sink = Event {
        b: 0x8000,
        c: effect,
        aux: 0x8d,
        ..event(cpu, 1, u32::from(port), value)
    };
    let mut f = Default::default();
    for e in [fetch, regs, sink] {
        s.service(e, &mut f, &m)?;
    }
    Ok(())
}

fn history() -> History<'static> {
    History {
        power: None,
        prefix: 0,
        steps: &[],
        proofs: &[],
    }
}

#[test]
fn equal_bytes_of_indexed_word_store_keep_their_lanes_and_one_dispatch() {
    let mut s = Display::default();
    let m = Memory {
        rom: &[0x9d, 0xff, 0x20],
        ..Default::default()
    };
    let row = Row {
        opcode: 0x9d,
        ..instruction(1, 0x0f0f, 0x10)
    };
    s.observe(row);
    let word = |s: &mut Display, address, tick| -> Result<()> {
        let fetch = Event {
            actor: 1,
            ..event(1, 6, row.master as u32, 0x10)
        };
        let registers = Event {
            b: 1 << 16 | 0x0f0f,
            c: 0x80 << 16,
            aux: row.opcode,
            ..event(1, 7, row.owner, 0)
        };
        let write = Event {
            b: row.owner,
            aux: row.opcode,
            ..event(1, 1, address, 0x0f)
        };
        for mut e in [fetch, registers, write] {
            e.when.master = tick;
            s.service(e, &mut Default::default(), &m)?;
        }
        Ok(())
    };
    word(&mut s, 0x802100, 64).unwrap();
    s.bus.versions.clear();
    word(&mut s, 0x802101, 70).unwrap();
    let value = s.reg.describe([5, 5], &history());
    for (p, i) in [("2100", 0), ("2101", 1)] {
        let writer = &value["registers"][p]["writer"];
        assert_eq!(writer["dispatch_ordinal"], 0);
        assert_eq!(writer["lane"], i);
    }
    assert!(word(&mut s, 0x802101, 76).is_err());
    assert!(word(&mut Display::default(), 0x802100, 64).is_err());
}

#[test]
fn low_oam_needs_the_odd_service_and_high_table_mirrors() {
    let mut s = Display::default();
    s.oam.power([99; 544]);
    store(&mut s, 0x2104, 11, 0).unwrap();
    assert_eq!(s.oam.commits, 0);
    assert_eq!(s.oam_bytes()[0], 99);
    // A read increments the address but leaves the low latch intact.
    s.oam
        .cursor(
            Event {
                b: 2,
                c: 0,
                ..event(1, 3, 1, 0)
            },
            &s.reg,
        )
        .unwrap();
    store(&mut s, 0x2104, 13, 2).unwrap();
    store(&mut s, 0x2104, 14, 3).unwrap();
    assert_eq!(s.oam_bytes()[..4], [99, 99, 13, 14]);
    store(&mut s, 0x2103, 1, 0).unwrap();
    store(&mut s, 0x2102, 0x10, 0).unwrap();
    store(&mut s, 0x2104, 0xaa, 0x220).unwrap();
    assert_eq!(s.oam_bytes()[512], 0xaa);
    assert_eq!(s.oam.commits, 3);
    assert!(store(&mut s, 0x2104, 7, 0x220).is_err());
}

#[test]
fn rendering_redirect_writes_the_physical_high_table_and_advances_the_programmed_cursor() {
    let mut s = Display::default();
    s.oam.power([0; 544]);
    store(&mut s, 0x2100, 15, 0).unwrap();
    store(&mut s, 0x2104, 0xe8, 0xc30).unwrap();
    assert_eq!(s.oam_bytes()[515], 0xe8);
    assert_eq!(s.oam_bytes()[48], 0);
    store(&mut s, 0x2100, 0x80, 0).unwrap();
    store(&mut s, 0x2104, 0x15, 1).unwrap();
    assert_eq!(&s.oam_bytes()[..2], &[0xe8, 0x15]);
    assert_eq!(s.oam.commits, 3);
    assert!(store(&mut s, 0x2104, 0, 0xc30).is_err());
}

#[test]
fn position_and_attributes_can_come_from_distinct_versions_of_one_object() {
    let mut s = Display::default();
    s.oam.power([0; 544]);
    for (offset, v) in [8, 40, 6, 0x30].into_iter().enumerate() {
        store(&mut s, 0x2104, v, offset as u32).unwrap();
    }
    // Give the shared high byte a concrete writer as well.
    store(&mut s, 0x2103, 1, 0).unwrap();
    store(&mut s, 0x2104, 0, 512).unwrap();
    store(&mut s, 0x2103, 0, 0).unwrap();
    let mut f = sprite::Fetches::default();
    let p = Event {
        c: 8 | 40 << 8,
        ..event(9, 4, 40, 0)
    };
    f.position(p, &s.oam, &s.reg).unwrap();
    store(&mut s, 0x2102, 0, 0).unwrap();
    for (offset, v) in [19, 41, 7, 0x70].into_iter().enumerate() {
        store(&mut s, 0x2104, v, offset as u32).unwrap();
    }
    let col = Event {
        b: p.when.id,
        c: 8 << 16 | 7 << 4,
        aux: 0x70,
        ..event(15, 5, 40, 7)
    };
    f.column(col, &s.oam, &s.reg).unwrap();
    let v = f.selected(col.when.id).unwrap().describe(&history());
    assert_eq!(v["x"], 8);
    assert_eq!(v["y"], 40);
    assert_eq!(v["oam"]["tile"]["value"], 7);
    assert_eq!(v["oam"]["attributes"]["value"], 0x70);
    assert_eq!(v["oam"]["x"]["writer"]["dispatch_ordinal"], 0);
    assert_eq!(v["oam"]["x"]["committed_by"]["dispatch_ordinal"], 1);
    assert!(f.selected(p.when.id).is_err());
    assert!(f.column(col, &s.oam, &s.reg).is_err());
}

#[test]
fn dma_uses_the_version_before_a_later_equal_valued_overwrite() {
    let mut s = Display::default();
    store(&mut s, 0x420c, 4, 0).unwrap();
    let mut f = sprite::Fetches::default();
    let old = Cell::new(6, Origin::Direct(13));
    let new = Cell::new(6, Origin::Direct(71));
    let memory = Memory {
        wram: &[Some(new)],
        ..Default::default()
    };
    let r = Row {
        kind: Kind::WramWrite,
        offset: 0,
        ordinal: 4,
        ..instruction(4, 6, 0x30)
    };
    s.before_write(r, Some(old));
    let read = Event {
        b: 0x2132,
        actor: 0xc2,
        aux: 2,
        ..event(2, 2, 0x7e0000, 6)
    };
    s.service(read, &mut f, &memory).unwrap();
    s.bus.versions.clear();
    // The B-bus half may arrive on the other side of a frame halt.
    let when = Stamp {
        frame: 2,
        master: read.when.master + 4,
        ..read.when
    };
    let sink = Event {
        when,
        actor: 0xc2,
        ..event(2, 1, 0x2132, 6)
    };
    s.service(sink, &mut f, &memory).unwrap();
    let desc = s.reg.describe([5, 5], &history());
    let w = &desc["registers"]["2132"]["writer"];
    assert_eq!(w["source"]["path"]["prg_offset"], 13);
    assert_eq!(w["enable"]["dispatch_ordinal"], 0);
    assert_eq!(w["kind"], "hdma");
    assert_eq!(w["channel"], 2);
    assert!(s.service(sink, &mut f, &memory).is_err());
    store(&mut s, 0x420c, 0, 0).unwrap();
    assert!(s.service(read, &mut f, &memory).is_err());
}

#[test]
fn color_components_scroll_latches_and_windows_retain_their_own_writers() {
    let mut s = Display::default();
    for (p, v) in [
        (0x2132, 0xe3),
        (0x2132, 0x44),
        (0x210d, 0x07),
        (0x2110, 0xa8),
        (0x210d, 2),
        (0x2125, 0x20),
        (0x2126, 4),
        (0x2127, 9),
        (0x212c, 1),
        (0x2100, 15),
    ] {
        store(&mut s, p, v, 0).unwrap();
    }
    let desc = s.reg.describe([0, 5], &history());
    let fixed = &desc["fixed_color"];
    assert_eq!(fixed["red"]["dispatch_ordinal"], 0);
    assert_eq!(fixed["green"]["dispatch_ordinal"], 1);
    assert_eq!(fixed["blue"]["dispatch_ordinal"], 0);
    assert_eq!(desc["scroll_at_draw"]["210D"]["value"], 0x2af);
    let mut raw = [0u8; 16];
    raw[8..10].copy_from_slice(&(3u16 | 4 << 5 | 3 << 10).to_le_bytes());
    raw[11] = 15;
    raw[13] = 128;
    let c = Controls::decode(&raw).unwrap();
    for x in [4, 9] {
        s.reg.check(&c, x, [0, 5]).unwrap();
    }
    for x in [3, 10] {
        assert!(s.reg.check(&c, x, [0, 5]).is_err());
    }
    assert!(s.reg.check(&c, 4, [0, 0]).is_err());
    store(&mut s, 0x2123, 2, 0).unwrap();
    store(&mut s, 0x212e, 1, 0).unwrap();
    assert!(s.reg.check(&c, 4, [0, 5]).is_err());
}
