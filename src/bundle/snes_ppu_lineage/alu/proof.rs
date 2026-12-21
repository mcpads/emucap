//! Bounded data support, not a symbolic execution of control flow. Each result
//! lane needs *all* its inputs. Exceeding the bound loses the proof, never an input.
use super::super::ledger::{Cell, Gap, Origin, Row, Step};
use serde_json::{json, Value};

const MAX_INPUTS: usize = 8;

#[derive(Clone, Copy)]
pub(in super::super) struct Calculation {
    pub dispatch: Row,
    pub operand: Option<u16>,
    pub bus: Option<u32>,
    pub result: u16,
    pub carry_out: bool,
}

#[derive(Clone, Copy)]
pub(in super::super) struct Proof {
    // Sorted, distinct linear cartridge offsets, padded with u32::MAX.
    inputs: [u32; MAX_INPUTS],
    services: [u32; MAX_INPUTS],
    // One observed seed suffices to identify the constant zero. Every
    // participating STZ was checked separately before its byte was admitted.
    pub(in super::super) store_zero: Option<u32>,
    operations: u16,
    depth: u32,
    last: Calculation,
}

const OPERATIONS: &[(u8, &str)] = &[
    (0x09, "ora_immediate"),
    (0x0d, "ora_absolute"),
    (0x29, "and_immediate"),
    (0x0a, "asl_a"),
    (0x2a, "rol_a"),
    (0x2e, "rol_absolute"),
    (0x1a, "inc_a"),
    (0x3a, "dec_a"),
    (0xce, "dec_absolute"),
    (0xee, "inc_absolute"),
    (0x69, "adc_binary_immediate"),
    (0x1d, "ora_absolute_x"),
    (0x3e, "rol_absolute_x"),
    (0xde, "dec_absolute_x"),
    (0xfe, "inc_absolute_x"),
];

impl Proof {
    fn insert(&mut self, offset: u32, service: u32) -> Option<()> {
        if let Err(i) = self.inputs.binary_search(&offset) {
            if self.inputs[MAX_INPUTS - 1] != u32::MAX {
                return None;
            }
            self.inputs[i..].rotate_right(1);
            self.services[i..].rotate_right(1);
            self.inputs[i] = offset;
            self.services[i] = service;
        }
        Some(())
    }

    pub(in super::super) fn has_prg_input(&self) -> bool {
        self.inputs[0] != u32::MAX
    }

    pub(in super::super) fn services(&mut self, mut visit: impl FnMut(&mut u32)) {
        if let Some(id) = &mut self.store_zero {
            visit(id);
        }
        for (offset, id) in self.inputs.iter().zip(&mut self.services) {
            if *offset == u32::MAX {
                break;
            }
            visit(id);
        }
    }

    pub(in super::super) fn describe(&self, history: &History<'_>) -> Value {
        let c = self.last;
        let r = c.dispatch;
        let inputs: Vec<_> = self.offsets().zip(self.services).map(|(n,id)| {
            let service=history.steps[id as usize].row;
            json!({"prg_offset":n, "file_offset":n as usize+history.prefix, "value":service.value,
                "example_service":super::super::report::describe(service)})
        }).collect();
        let operations: Vec<_> = OPERATIONS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.operations & (1 << i) != 0)
            .map(|(_, entry)| entry.1)
            .collect();
        json!({
            "store_zero_example":self.store_zero.map(|i|super::super::report::describe(history.steps[i as usize].row)),
            "prg_inputs":inputs, "operations":operations, "depth":self.depth,
            "last_operation":{
                "ordinal":r.ordinal,"frame":r.frame,"master":r.master,"dispatch_ordinal":r.cpu-1,
                "pc":r.owner,"opcode":r.opcode, "width_bits":if r.offset & 0x20 == 0 {16} else {8},
                "a_before":r.value,"operand":c.operand,"operand_bus_address":c.bus,
                "carry_before": r.offset & 1 != 0, "result":c.result,"carry_after":c.carry_out
            },
        })
    }

    pub(in super::super) fn offsets(&self) -> impl Iterator<Item = u32> + '_ {
        self.inputs.iter().copied().take_while(|n| *n != u32::MAX)
    }
}

impl Calculation {
    // Carry and both accumulator lanes can depend on different subsets.
    pub(super) fn derive(
        self,
        arena: &mut Vec<Proof>,
        value: u8,
        sources: &[Option<Cell>],
    ) -> Option<Cell> {
        let op = OPERATIONS
            .iter()
            .position(|e| e.0 == self.dispatch.opcode)?;
        let mut proof = Proof {
            inputs: [u32::MAX; MAX_INPUTS],
            services: [0; MAX_INPUTS],
            store_zero: None,
            operations: 1 << op,
            depth: 1,
            last: self,
        };
        for source in sources {
            let cell = (*source)?;
            match cell.root {
                Origin::Direct(n) => proof.insert(n, cell.first?)?,
                Origin::Computed(i) => {
                    let parent = &arena[i as usize];
                    for (n, service) in parent.offsets().zip(parent.services) {
                        proof.insert(n, service)?;
                    }
                    proof.store_zero = proof.store_zero.or(parent.store_zero);
                    proof.operations |= parent.operations;
                    proof.depth = proof.depth.max(parent.depth.checked_add(1)?);
                }
                Origin::Unknown(Gap::StoreZero) if cell.value == 0 => {
                    proof.store_zero.get_or_insert(cell.first?);
                }
                Origin::Unknown(_) | Origin::PowerOn(_) => return None,
            }
        }
        let id = u32::try_from(arena.len()).ok()?;
        arena.push(proof);
        Some(Cell::new(value, Origin::Computed(id)))
    }
}

// Links in the copy ledger do not identify both inputs to a binary operator.
// Computed results start a new transfer path with the proof attached.
pub(in super::super) struct History<'a> {
    pub steps: &'a [Step],
    pub proofs: &'a [Proof],
    pub power: Option<&'a super::super::power::Image>,
    pub prefix: usize,
}
