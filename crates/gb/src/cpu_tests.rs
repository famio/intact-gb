use crate::cpu::{Bus, Cpu, Registers};
use crate::json::Json;
use std::path::PathBuf;

#[derive(Debug, PartialEq)]
enum Access {
    Read(u16, u8),
    Write(u16, u8),
    Idle,
}

struct FlatBus {
    memory: Vec<u8>,
    log: Vec<Access>,
    // The cycles in which the incrementer had an address on the bus, and that address.
    stepped: Vec<(usize, u16)>,
    pending: u8,
    // An interrupt that rises during a dispatch, by its last cycle's sample.
    late: u8,
}

impl Bus for FlatBus {
    fn read(&mut self, addr: u16) -> u8 {
        let value = self.memory[addr as usize];
        self.log.push(Access::Read(addr, value));
        value
    }
    fn write(&mut self, addr: u16, value: u8) {
        self.memory[addr as usize] = value;
        self.log.push(Access::Write(addr, value));
    }
    fn idle(&mut self) {
        self.log.push(Access::Idle);
    }
    fn idle_at(&mut self, addr: u16) {
        self.stepped.push((self.log.len(), addr));
        self.idle();
    }
    fn read_stepping(&mut self, addr: u16) -> u8 {
        self.stepped.push((self.log.len(), addr));
        self.read(addr)
    }
    fn peek(&mut self, addr: u16) -> u8 {
        self.memory[addr as usize]
    }
    fn pending_interrupts(&self) -> u8 {
        self.pending
    }
    fn flags_at_fetch(&self) -> u8 {
        self.pending | self.late
    }
    fn acknowledge_interrupt(&mut self, _bit: u8) {}
}

fn field(state: &Json, key: &str) -> u64 {
    state
        .get(key)
        .and_then(Json::as_u64)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn registers(state: &Json) -> Registers {
    Registers {
        a: field(state, "a") as u8,
        f: field(state, "f") as u8,
        b: field(state, "b") as u8,
        c: field(state, "c") as u8,
        d: field(state, "d") as u8,
        e: field(state, "e") as u8,
        h: field(state, "h") as u8,
        l: field(state, "l") as u8,
        sp: field(state, "sp") as u16,
        pc: field(state, "pc") as u16,
    }
}

fn ram(state: &Json) -> Vec<(u16, u8)> {
    state
        .get("ram")
        .map(Json::as_array)
        .unwrap_or_default()
        .iter()
        .map(|pair| {
            let pair = pair.as_array();
            (
                pair[0].as_u64().unwrap() as u16,
                pair[1].as_u64().unwrap() as u8,
            )
        })
        .collect()
}

fn expected_accesses(cycles: &Json) -> Vec<Access> {
    cycles
        .as_array()
        .iter()
        .map(|cycle| {
            let cycle = cycle.as_array();
            let addr = cycle[0].as_u64().map(|a| a as u16);
            let data = cycle[1].as_u64().map(|d| d as u8);
            match cycle[2].as_str() {
                Some("r-m") => Access::Read(addr.unwrap(), data.unwrap()),
                Some("-wm") => Access::Write(addr.unwrap(), data.unwrap()),
                _ => Access::Idle,
            }
        })
        .collect()
}

fn run_case(case: &Json) -> Result<(), String> {
    let name = case.get("name").and_then(Json::as_str).unwrap_or("?");
    let initial = case.get("initial").ok_or("no initial")?;
    let final_state = case.get("final").ok_or("no final")?;

    let mut bus = FlatBus {
        memory: vec![0; 0x10000],
        log: Vec::new(),
        stepped: Vec::new(),
        pending: 0,
        late: 0,
    };
    for (addr, value) in ram(initial) {
        bus.memory[addr as usize] = value;
    }
    let mut cpu = Cpu::new();
    cpu.regs = registers(initial);
    cpu.ime = field(initial, "ime") != 0;
    cpu.set_ime_pending(initial.get("ei").and_then(Json::as_u64) == Some(1));

    let expected = expected_accesses(case.get("cycles").ok_or("no cycles")?);
    while bus.log.len() < expected.len() {
        cpu.step(&mut bus);
    }

    let want = registers(final_state);
    if cpu.regs != want {
        return Err(format!("{name}: registers {:?}, want {want:?}", cpu.regs));
    }
    if cpu.ime != (field(final_state, "ime") != 0) {
        return Err(format!("{name}: ime {}", cpu.ime));
    }
    if let Some(ei) = final_state.get("ei").and_then(Json::as_u64)
        && cpu.ime_pending() != (ei != 0)
    {
        return Err(format!("{name}: ei {}", cpu.ime_pending()));
    }
    for (addr, value) in ram(final_state) {
        if bus.memory[addr as usize] != value {
            return Err(format!(
                "{name}: [{addr:#06x}] = {:#04x}, want {value:#04x}",
                bus.memory[addr as usize]
            ));
        }
    }
    if bus.log != expected {
        return Err(format!("{name}: bus {:?}, want {expected:?}", bus.log));
    }
    Ok(())
}

fn halting_with_an_interrupt_pending(program: &[u8], steps: usize) -> (Cpu, usize) {
    let mut bus = FlatBus {
        memory: vec![0; 0x10000],
        log: Vec::new(),
        stepped: Vec::new(),
        pending: 1,
        late: 0,
    };
    bus.memory[..program.len()].copy_from_slice(program);
    let mut cpu = Cpu::new();
    for _ in 0..steps {
        cpu.step(&mut bus);
    }
    (cpu, bus.log.len())
}

#[test]
fn a_dispatch_takes_a_higher_priority_interrupt_that_rises_during_it() {
    const TIMER: u8 = 4;
    const STAT: u8 = 2;
    for (late, vector) in [(0, 0x50), (STAT, 0x48)] {
        let mut bus = FlatBus {
            memory: vec![0; 0x10000],
            log: Vec::new(),
            stepped: Vec::new(),
            pending: TIMER,
            late,
        };
        let mut cpu = Cpu::new();
        cpu.regs.sp = 0xD000;
        cpu.ime = true;
        cpu.step(&mut bus);
        assert_eq!(cpu.regs.pc, vector);
    }
}

#[test]
fn a_dispatch_pushes_pc_in_its_last_two_cycles() {
    let mut bus = FlatBus {
        memory: vec![0; 0x10000],
        log: Vec::new(),
        stepped: Vec::new(),
        pending: 4,
        late: 0,
    };
    let mut cpu = Cpu::new();
    cpu.regs.pc = 0x1234;
    cpu.regs.sp = 0xD000;
    cpu.ime = true;
    cpu.step(&mut bus);
    assert_eq!(
        bus.log,
        [
            Access::Read(0x1234, 0),
            Access::Idle,
            Access::Idle,
            Access::Write(0xCFFF, 0x12),
            Access::Write(0xCFFE, 0x34),
        ]
    );
}

// PC is $0100, SP $D000 and BC, DE and HL $C000; Z is clear.
#[test]
fn the_incrementer_drives_the_bus_in_the_cycles_that_step_a_register() {
    const PC: u16 = 0x0100;
    const SP: u16 = 0xD000;
    const RR: u16 = 0xC000;
    let operands = [(1, PC + 1), (2, PC + 2)];
    let cases: [(u8, &[(usize, u16)]); 20] = [
        (0x00, &[]),
        (0x03, &[(1, RR)]),
        (0x1B, &[(1, RR)]),
        (0x33, &[(1, SP)]),
        (0x3B, &[(1, SP)]),
        (0x2A, &[(1, RR)]),
        (0x3A, &[(1, RR)]),
        (0x22, &[]),
        (0x32, &[]),
        (0x09, &[]),
        (0xF9, &[]),
        (0xE8, &operands[..1]),
        (0xF8, &operands[..1]),
        (0xC5, &[(1, SP)]),
        (0xC1, &[(1, SP)]),
        (0xC9, &[(1, SP)]),
        (0xD9, &[(1, SP)]),
        (0xC0, &[(2, SP)]),
        (0xC7, &[(1, SP)]),
        (0xC8, &[]),
    ];
    let run = |opcode: u8, pending: u8| {
        let mut bus = FlatBus {
            memory: vec![0; 0x10000],
            log: Vec::new(),
            stepped: Vec::new(),
            pending,
            late: 0,
        };
        bus.memory[PC as usize] = opcode;
        let mut cpu = Cpu::new();
        cpu.regs.pc = PC;
        cpu.regs.sp = SP;
        [cpu.regs.b, cpu.regs.d, cpu.regs.h] = [(RR >> 8) as u8; 3];
        cpu.ime = pending != 0;
        cpu.step(&mut bus);
        bus.stepped
    };
    for (opcode, after_fetch) in cases {
        let want = [&[(0, PC)], after_fetch].concat();
        assert_eq!(run(opcode, 0), want, "opcode {opcode:#04x}");
    }
    for call in [0xCD, 0xC4] {
        let want = [&[(0, PC)], &operands[..], &[(3, SP)]].concat();
        assert_eq!(run(call, 0), want, "opcode {call:#04x}");
    }
    assert_eq!(run(0xCC, 0), [&[(0, PC)], &operands[..]].concat());
    // A dispatch's own fetch holds PC; nothing measures how that cycle reports.
    let after_fetch: Vec<_> = run(0x00, 1).into_iter().filter(|&(c, _)| c > 0).collect();
    assert_eq!(after_fetch, [(2, SP)]);
}

#[test]
fn halt_bug_runs_the_next_opcode_twice() {
    const INC_A: u8 = 0x3C;
    let (cpu, cycles) = halting_with_an_interrupt_pending(&[0x76, INC_A], 3);
    assert_eq!((cpu.regs.a, cpu.regs.pc, cycles), (2, 2, 3));
}

#[test]
fn halt_bug_on_a_second_halt_repeats_it_a_step_at_a_time() {
    let (cpu, cycles) = halting_with_an_interrupt_pending(&[0x76, 0x76], 4);
    assert_eq!((cpu.regs.pc, cycles), (1, 5));
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn sm83_single_step() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/sm83");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}; run tools/fetch-test-data.sh", dir.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(
        files.len(),
        500,
        "expected every legal opcode in {}",
        dir.display()
    );

    let mut failures = Vec::new();
    let mut cases = 0;
    for file in &files {
        let json = Json::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
        let mut first_error = None;
        let mut failed = 0;
        for case in json.as_array() {
            cases += 1;
            if let Err(error) = run_case(case) {
                failed += 1;
                first_error.get_or_insert(error);
            }
        }
        if let Some(error) = first_error {
            failures.push(format!(
                "{} ({failed} failed) {error}",
                file.file_name().unwrap().to_string_lossy()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} files failed:\n{}",
        failures.len(),
        files.len(),
        failures.join("\n")
    );
    println!("{cases} cases in {} files passed", files.len());
}
