//! Spells every opcode from its bit fields (independently of the assembler's
//! pattern table) and checks that assembling the text gives it back.

use sm83_asm::assemble;

const R: [&str; 8] = ["b", "c", "d", "e", "h", "l", "[hl]", "a"];
const RP: [&str; 4] = ["bc", "de", "hl", "sp"];
const RP2: [&str; 4] = ["bc", "de", "hl", "af"];
const CC: [&str; 4] = ["nz", "z", "nc", "c"];
const ALU: [&str; 8] = [
    "add a,", "adc a,", "sub", "sbc a,", "and", "xor", "or", "cp",
];
const ROT: [&str; 8] = ["rlc", "rrc", "rl", "rr", "sla", "sra", "swap", "srl"];

const N8: &str = "$12";
const N16: &str = "$1234";
// Lands 0x12 bytes past the end of a 2-byte `jr`.
const TARGET: &str = "@ + 2 + $12";

enum Arg {
    None,
    Byte,
    Word,
}

fn base(op: u8) -> Option<(String, Arg)> {
    let (x, y, z) = (op >> 6, (op >> 3 & 7) as usize, op & 7);
    let (p, q) = (y >> 1, y & 1);
    let t = |s: String| Some((s, Arg::None));
    let b = |s: String| Some((s, Arg::Byte));
    let w = |s: String| Some((s, Arg::Word));
    match (x, z) {
        (0, 0) => match y {
            0 => t("nop".into()),
            1 => w(format!("ld [{N16}], sp")),
            2 => Some(("stop".into(), Arg::Byte)),
            3 => b(format!("jr {TARGET}")),
            _ => b(format!("jr {}, {TARGET}", CC[y - 4])),
        },
        (0, 1) if q == 0 => w(format!("ld {}, {N16}", RP[p])),
        (0, 1) => t(format!("add hl, {}", RP[p])),
        (0, 2) => {
            let mem = ["[bc]", "[de]", "[hl+]", "[hl-]"][p];
            t(if q == 0 {
                format!("ld {mem}, a")
            } else {
                format!("ld a, {mem}")
            })
        }
        (0, 3) => t(format!("{} {}", ["inc", "dec"][q], RP[p])),
        (0, 4) => t(format!("inc {}", R[y])),
        (0, 5) => t(format!("dec {}", R[y])),
        (0, 6) => b(format!("ld {}, {N8}", R[y])),
        (0, 7) => t(["rlca", "rrca", "rla", "rra", "daa", "cpl", "scf", "ccf"][y].into()),
        (1, 6) if y == 6 => t("halt".into()),
        (1, _) => t(format!("ld {}, {}", R[y], R[z as usize])),
        (2, _) => t(format!("{} {}", ALU[y], R[z as usize])),
        (3, 0) => match y {
            0..4 => t(format!("ret {}", CC[y])),
            4 => b(format!("ldh [{N8}], a")),
            5 => b(format!("add sp, {N8}")),
            6 => b(format!("ldh a, [{N8}]")),
            _ => b(format!("ld hl, sp + {N8}")),
        },
        (3, 1) if q == 0 => t(format!("pop {}", RP2[p])),
        (3, 1) => t(["ret", "reti", "jp hl", "ld sp, hl"][p].into()),
        (3, 2) => match y {
            0..4 => w(format!("jp {}, {N16}", CC[y])),
            4 => t("ldh [c], a".into()),
            5 => w(format!("ld [{N16}], a")),
            6 => t("ldh a, [c]".into()),
            _ => w(format!("ld a, [{N16}]")),
        },
        (3, 3) => match y {
            0 => w(format!("jp {N16}")),
            6 => t("di".into()),
            7 => t("ei".into()),
            _ => None,
        },
        (3, 4) if y < 4 => w(format!("call {}, {N16}", CC[y])),
        (3, 5) if q == 0 => t(format!("push {}", RP2[p])),
        (3, 5) if p == 0 => w(format!("call {N16}")),
        (3, 6) => b(format!("{} {N8}", ALU[y])),
        (3, 7) => t(format!("rst ${:02X}", y * 8)),
        _ => None,
    }
}

fn prefixed(op: u8) -> String {
    let (x, y, z) = (op >> 6, (op >> 3 & 7) as usize, (op & 7) as usize);
    match x {
        0 => format!("{} {}", ROT[y], R[z]),
        _ => format!("{} {y}, {}", ["bit", "res", "set"][x as usize - 1], R[z]),
    }
}

fn check(text: &str, expected: &[u8]) {
    match assemble(text) {
        Ok(bytes) => assert_eq!(bytes, expected, "`{text}`"),
        Err(e) => panic!("`{text}`: {e}"),
    }
}

#[test]
fn every_base_opcode_assembles_to_itself() {
    let mut covered = 0;
    for op in 0..=255u8 {
        let Some((text, arg)) = base(op) else {
            continue;
        };
        let mut expected = vec![op];
        match arg {
            Arg::None => {}
            Arg::Byte if op == 0x10 => expected.push(0x00),
            Arg::Byte => expected.push(0x12),
            Arg::Word => expected.extend([0x34, 0x12]),
        }
        check(&text, &expected);
        covered += 1;
    }
    // 256 minus the CB prefix and the 11 unused opcodes.
    assert_eq!(covered, 244);
}

#[test]
fn every_prefixed_opcode_assembles_to_itself() {
    for op in 0..=255u8 {
        check(&prefixed(op), &[0xCB, op]);
    }
}

#[test]
fn shorthand_spellings() {
    check(
        "ADD B\nadd a\nLD A, [HLI]\nld [hld], a",
        &[0x80, 0x87, 0x2A, 0x32],
    );
    check("ldi [hl], a\nldd a, [hl]", &[0x22, 0x3A]);
    check("ld [c], a\nld a, [c]", &[0xE2, 0xF2]);
    check("ldh [$FF50], a\nldh a, [$ff44]", &[0xE0, 0x50, 0xF0, 0x44]);
    check("ld hl, sp - 2", &[0xF8, 0xFE]);
}
