use crate::syntax::{Expr, Token, parse_expr};

const A: u8 = 7;
const M: u8 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pair {
    Bc,
    De,
    Hl,
    Sp,
    Af,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indirect {
    Bc,
    De,
    HlInc,
    HlDec,
    C,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    /// B, C, D, E, H, L, [HL], A in opcode order.
    Reg(u8),
    Pair(Pair),
    Cond(u8),
    Indirect(Indirect),
    Mem(Expr),
    Imm(Expr),
    SpOffset(Expr),
}

pub fn parse_operand(tokens: &[Token], scope: Option<&str>) -> Result<Operand, String> {
    if let [Token::Ident(name)] = tokens {
        let reg = |code| Ok(Operand::Reg(code));
        return match name.to_ascii_lowercase().as_str() {
            "b" => reg(0),
            "c" => reg(1),
            "d" => reg(2),
            "e" => reg(3),
            "h" => reg(4),
            "l" => reg(5),
            "a" => reg(A),
            "bc" => Ok(Operand::Pair(Pair::Bc)),
            "de" => Ok(Operand::Pair(Pair::De)),
            "hl" => Ok(Operand::Pair(Pair::Hl)),
            "sp" => Ok(Operand::Pair(Pair::Sp)),
            "af" => Ok(Operand::Pair(Pair::Af)),
            "nz" => Ok(Operand::Cond(0)),
            "z" => Ok(Operand::Cond(1)),
            "nc" => Ok(Operand::Cond(2)),
            _ => Ok(Operand::Imm(parse_expr(tokens, scope)?)),
        };
    }
    if let [Token::Punct('['), inner @ .., Token::Punct(']')] = tokens {
        let indirect = |i| Ok(Operand::Indirect(i));
        return match inner {
            [t] if t.is_ident("hl") => Ok(Operand::Reg(M)),
            [t] if t.is_ident("bc") => indirect(Indirect::Bc),
            [t] if t.is_ident("de") => indirect(Indirect::De),
            [t] if t.is_ident("c") => indirect(Indirect::C),
            [t] if t.is_ident("hli") => indirect(Indirect::HlInc),
            [t] if t.is_ident("hld") => indirect(Indirect::HlDec),
            [t, Token::Punct('+')] if t.is_ident("hl") => indirect(Indirect::HlInc),
            [t, Token::Punct('-')] if t.is_ident("hl") => indirect(Indirect::HlDec),
            _ => Ok(Operand::Mem(parse_expr(inner, scope)?)),
        };
    }
    if let [first, rest @ ..] = tokens
        && first.is_ident("sp")
        && matches!(rest.first(), Some(Token::Punct('+' | '-')))
    {
        return Ok(Operand::SpOffset(parse_expr(rest, scope)?));
    }
    if wrapped_in_parentheses(tokens) {
        return Err("write memory operands with `[ ]`; `( )` here would be an immediate".into());
    }
    Ok(Operand::Imm(parse_expr(tokens, scope)?))
}

fn wrapped_in_parentheses(tokens: &[Token]) -> bool {
    if tokens.first() != Some(&Token::Punct('(')) {
        return false;
    }
    let mut depth = 0;
    for (i, t) in tokens.iter().enumerate() {
        match t {
            Token::Punct('(') => depth += 1,
            Token::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    return i == tokens.len() - 1;
                }
            }
            _ => {}
        }
    }
    false
}

/// One part of an encoded instruction; every variant but `U16` is one byte.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Byte(u8),
    U8(Expr),
    U16(Expr),
    I8(Expr),
    Rel(Expr),
    /// An address in $FF00-$FFFF, or its low byte.
    High(Expr),
    Rst(Expr),
    /// A CB opcode with its bit number still to fill in.
    Bit(u8, Expr),
}

impl Piece {
    pub fn size(&self) -> usize {
        if matches!(self, Piece::U16(_)) { 2 } else { 1 }
    }
}

const MNEMONICS: &[&str] = &[
    "nop", "stop", "halt", "di", "ei", "rlca", "rrca", "rla", "rra", "daa", "cpl", "scf", "ccf",
    "reti", "ret", "jp", "jr", "call", "rst", "push", "pop", "inc", "dec", "ld", "ldh", "add",
    "adc", "sub", "sbc", "and", "xor", "or", "cp", "rlc", "rrc", "rl", "rr", "sla", "sra", "swap",
    "srl", "bit", "res", "set", "ldi", "ldd",
];

const ALU: [&str; 8] = ["add", "adc", "sub", "sbc", "and", "xor", "or", "cp"];
const SHIFTS: [&str; 8] = ["rlc", "rrc", "rl", "rr", "sla", "sra", "swap", "srl"];
const BITS: [&str; 3] = ["bit", "res", "set"];

fn cond(op: &Operand) -> Option<u8> {
    match op {
        Operand::Cond(c) => Some(*c),
        Operand::Reg(1) => Some(3),
        _ => None,
    }
}

fn pair(op: &Operand, table: [Pair; 4]) -> Option<u8> {
    match op {
        Operand::Pair(p) => table.iter().position(|t| t == p).map(|i| i as u8),
        _ => None,
    }
}

const SP_TABLE: [Pair; 4] = [Pair::Bc, Pair::De, Pair::Hl, Pair::Sp];
const AF_TABLE: [Pair; 4] = [Pair::Bc, Pair::De, Pair::Hl, Pair::Af];

pub fn encode(mnemonic: &str, ops: &[Operand]) -> Result<Vec<Piece>, String> {
    use Operand::{Imm, Indirect as Ind, Mem, Reg, SpOffset};
    use Piece::{Byte, I8, Rel, U8, U16};
    let one = |b: u8| Ok(vec![Byte(b)]);
    let simple = [
        ("nop", 0x00),
        ("halt", 0x76),
        ("di", 0xF3),
        ("ei", 0xFB),
        ("rlca", 0x07),
        ("rrca", 0x0F),
        ("rla", 0x17),
        ("rra", 0x1F),
        ("daa", 0x27),
        ("cpl", 0x2F),
        ("scf", 0x37),
        ("ccf", 0x3F),
        ("reti", 0xD9),
    ];
    if let Some(&(_, b)) = simple.iter().find(|(m, _)| *m == mnemonic)
        && ops.is_empty()
    {
        return one(b);
    }
    if let Some(op) = ALU.iter().position(|&m| m == mnemonic) {
        let op = op as u8;
        let source = match ops {
            [Operand::Pair(Pair::Hl), rr] if op == 0 => {
                if let Some(p) = pair(rr, SP_TABLE) {
                    return one(0x09 | p << 4);
                }
                None
            }
            [Operand::Pair(Pair::Sp), Imm(e)] if op == 0 => {
                return Ok(vec![Byte(0xE8), I8(e.clone())]);
            }
            [Reg(A), source] | [source] => Some(source),
            _ => None,
        };
        return match source {
            Some(Reg(r)) => one(0x80 | op << 3 | r),
            Some(Imm(e)) => Ok(vec![Byte(0xC6 | op << 3), U8(e.clone())]),
            _ => Err(format!("invalid operands for `{mnemonic}`")),
        };
    }
    if let Some(op) = SHIFTS.iter().position(|&m| m == mnemonic)
        && let [Reg(r)] = ops
    {
        return Ok(vec![Byte(0xCB), Byte((op as u8) << 3 | r)]);
    }
    if let Some(op) = BITS.iter().position(|&m| m == mnemonic)
        && let [Imm(n), Reg(r)] = ops
    {
        return Ok(vec![
            Byte(0xCB),
            Piece::Bit((op as u8 + 1) << 6 | r, n.clone()),
        ]);
    }
    let pieces = match (mnemonic, ops) {
        ("stop", []) => vec![Byte(0x10), Byte(0x00)],
        ("ret", []) => vec![Byte(0xC9)],
        ("ret", [c]) if cond(c).is_some() => vec![Byte(0xC0 | cond(c).unwrap() << 3)],
        ("jp", [Operand::Pair(Pair::Hl)]) => vec![Byte(0xE9)],
        ("jp", [Imm(e)]) => vec![Byte(0xC3), U16(e.clone())],
        ("jp", [c, Imm(e)]) if cond(c).is_some() => {
            vec![Byte(0xC2 | cond(c).unwrap() << 3), U16(e.clone())]
        }
        ("call", [Imm(e)]) => vec![Byte(0xCD), U16(e.clone())],
        ("call", [c, Imm(e)]) if cond(c).is_some() => {
            vec![Byte(0xC4 | cond(c).unwrap() << 3), U16(e.clone())]
        }
        ("jr", [Imm(e)]) => vec![Byte(0x18), Rel(e.clone())],
        ("jr", [c, Imm(e)]) if cond(c).is_some() => {
            vec![Byte(0x20 | cond(c).unwrap() << 3), Rel(e.clone())]
        }
        ("rst", [Imm(e)]) => vec![Piece::Rst(e.clone())],
        ("push", [rr]) if pair(rr, AF_TABLE).is_some() => {
            vec![Byte(0xC5 | pair(rr, AF_TABLE).unwrap() << 4)]
        }
        ("pop", [rr]) if pair(rr, AF_TABLE).is_some() => {
            vec![Byte(0xC1 | pair(rr, AF_TABLE).unwrap() << 4)]
        }
        ("inc", [Reg(r)]) => vec![Byte(0x04 | r << 3)],
        ("dec", [Reg(r)]) => vec![Byte(0x05 | r << 3)],
        ("inc", [rr]) if pair(rr, SP_TABLE).is_some() => {
            vec![Byte(0x03 | pair(rr, SP_TABLE).unwrap() << 4)]
        }
        ("dec", [rr]) if pair(rr, SP_TABLE).is_some() => {
            vec![Byte(0x0B | pair(rr, SP_TABLE).unwrap() << 4)]
        }
        ("ldh", [Mem(e), Reg(A)]) => vec![Byte(0xE0), Piece::High(e.clone())],
        ("ldh", [Reg(A), Mem(e)]) => vec![Byte(0xF0), Piece::High(e.clone())],
        ("ldh" | "ld", [Ind(Indirect::C), Reg(A)]) => vec![Byte(0xE2)],
        ("ldh" | "ld", [Reg(A), Ind(Indirect::C)]) => vec![Byte(0xF2)],
        ("ldi", [Reg(M), Reg(A)]) => vec![Byte(0x22)],
        ("ldi", [Reg(A), Reg(M)]) => vec![Byte(0x2A)],
        ("ldd", [Reg(M), Reg(A)]) => vec![Byte(0x32)],
        ("ldd", [Reg(A), Reg(M)]) => vec![Byte(0x3A)],
        ("ld", [Reg(M), Reg(M)]) => return Err("`ld [hl], [hl]` does not exist".into()),
        ("ld", [Reg(d), Reg(s)]) => vec![Byte(0x40 | d << 3 | s)],
        ("ld", [Reg(d), Imm(e)]) => vec![Byte(0x06 | d << 3), U8(e.clone())],
        ("ld", [rr, Imm(e)]) if pair(rr, SP_TABLE).is_some() => {
            vec![
                Byte(0x01 | pair(rr, SP_TABLE).unwrap() << 4),
                U16(e.clone()),
            ]
        }
        ("ld", [Ind(i), Reg(A)]) => vec![Byte(indirect_opcode(*i))],
        ("ld", [Reg(A), Ind(i)]) => vec![Byte(indirect_opcode(*i) | 0x08)],
        ("ld", [Mem(e), Operand::Pair(Pair::Sp)]) => vec![Byte(0x08), U16(e.clone())],
        ("ld", [Mem(e), Reg(A)]) => vec![Byte(0xEA), U16(e.clone())],
        ("ld", [Reg(A), Mem(e)]) => vec![Byte(0xFA), U16(e.clone())],
        ("ld", [Operand::Pair(Pair::Sp), Operand::Pair(Pair::Hl)]) => vec![Byte(0xF9)],
        ("ld", [Operand::Pair(Pair::Hl), SpOffset(e)]) => vec![Byte(0xF8), I8(e.clone())],
        _ if MNEMONICS.contains(&mnemonic) => {
            return Err(format!("invalid operands for `{mnemonic}`"));
        }
        _ => return Err(format!("unknown instruction `{mnemonic}`")),
    };
    Ok(pieces)
}

fn indirect_opcode(i: Indirect) -> u8 {
    match i {
        Indirect::Bc => 0x02,
        Indirect::De => 0x12,
        Indirect::HlInc => 0x22,
        Indirect::HlDec => 0x32,
        Indirect::C => unreachable!("[c] is matched before"),
    }
}
