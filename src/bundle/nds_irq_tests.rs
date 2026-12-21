use super::*;

#[test]
fn pending_vector_survives_empty_window_and_requires_its_cpu_and_banked_state() {
    let target = Target {
        pc: 0x18,
        cpsr: 0x92,
        tick: 12,
        vector: Some((0xe51ff004, 0x1f, 0x02000404)),
    };
    let dispatch = Dispatch {
        global: 20,
        tick: 14,
        pc: target.pc,
        opcode: 0xe51ff004,
        cpsr: target.cpsr,
        spsr: 0x1f,
        lr: 0x02000404,
    };
    let mut seam = Edges {
        first: [None; 2],
        target: [None, Some(target)],
    };
    seam.join(&Edges::default()).unwrap();
    let observe = |cpu, first| {
        let mut edges = Edges::default();
        edges.first[cpu] = Some(first);
        edges
    };
    seam.join(&observe(0, First::Dispatch(dispatch))).unwrap();
    assert!(seam
        .join(&observe(1, First::Dispatch(Dispatch { lr: 0, ..dispatch })))
        .is_err());
    assert!(seam
        .join(&observe(
            1,
            First::Acceptance {
                pc: 0x18,
                cpsr: 0x92,
                tick: 15
            }
        ))
        .is_err());
    seam.join(&observe(1, First::Dispatch(dispatch))).unwrap();
    assert!(seam.target[1].is_none());
}
