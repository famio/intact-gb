//! A two-pass assembler for the SM83, the Game Boy CPU.
//!
//! Instruction sizes never depend on symbol values, so the first pass only
//! lays out addresses and the second evaluates and emits.

#![forbid(unsafe_code)]

mod encode;
mod syntax;

use std::collections::HashMap;
use std::fmt;

use encode::{Operand, Piece, encode, parse_operand};
use syntax::{BinOp, Expr, Token, UnOp, parse_expr, qualify, tokenize};

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for Error {}

/// Assembles `source` into bytes starting at address 0.
pub fn assemble(source: &str) -> Result<Vec<u8>, Error> {
    let lines = parse(source)?;
    let mut asm = Assembler::default();
    for emit in [false, true] {
        asm.addr = 0;
        asm.output.clear();
        for line in &lines {
            asm.line(line, emit).map_err(|message| Error {
                line: line.number,
                message,
            })?;
        }
    }
    Ok(asm.output)
}

enum Data {
    Expr(Expr),
    Str(String),
}

enum Body {
    Empty,
    Equ(String, Expr),
    Org(Expr),
    Db(Vec<Data>),
    Dw(Vec<Expr>),
    Ds(Expr, Option<Expr>),
    Assert(Expr, Option<String>),
    Instruction(Vec<Piece>),
}

struct Line {
    number: usize,
    label: Option<String>,
    body: Body,
}

fn parse(source: &str) -> Result<Vec<Line>, Error> {
    let mut scope = None;
    source
        .lines()
        .zip(1..)
        .map(|(text, number)| {
            let (label, body) = parse_line(text, &mut scope).map_err(|message| Error {
                line: number,
                message,
            })?;
            Ok(Line {
                number,
                label,
                body,
            })
        })
        .collect()
}

fn split_operands(tokens: &[Token]) -> Vec<&[Token]> {
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut depth = 0i32;
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, t) in tokens.iter().enumerate() {
        match t {
            Token::Punct('(' | '[') => depth += 1,
            Token::Punct(')' | ']') => depth -= 1,
            Token::Punct(',') if depth == 0 => {
                parts.push(&tokens[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&tokens[start..]);
    parts
}

const RESERVED: [&str; 17] = [
    "a", "b", "c", "d", "e", "h", "l", "af", "bc", "de", "hl", "sp", "hli", "hld", "nz", "z", "nc",
];

fn check_name(name: &str) -> Result<(), String> {
    if name.contains('.') {
        return Err(format!(
            "`{name}` cannot contain `.` (only a leading one, for a local label)"
        ));
    }
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(name)) {
        return Err(format!("`{name}` is a register or condition name"));
    }
    Ok(())
}

fn parse_line(text: &str, scope: &mut Option<String>) -> Result<(Option<String>, Body), String> {
    let tokens = tokenize(text)?;
    let mut rest = &tokens[..];
    let mut label = None;
    if let [Token::Ident(name), Token::Punct(':'), tail @ ..] = rest {
        check_name(name.strip_prefix('.').unwrap_or(name))?;
        let full = qualify(name, scope.as_deref())?;
        if !name.starts_with('.') {
            *scope = Some(name.clone());
        }
        label = Some(full);
        rest = tail;
    }
    let scope = scope.as_deref();
    let body = match rest {
        [] => Body::Empty,
        [Token::Ident(name), equ, value @ ..] if equ.is_ident("equ") => {
            check_name(name)?;
            Body::Equ(name.clone(), parse_expr(value, scope)?)
        }
        [Token::Ident(mnemonic), operands @ ..] => {
            let mnemonic = mnemonic.to_ascii_lowercase();
            let parts = split_operands(operands);
            if parts.iter().any(|p| p.is_empty()) {
                return Err("empty operand".into());
            }
            let exprs = || -> Result<Vec<Expr>, String> {
                parts.iter().map(|p| parse_expr(p, scope)).collect()
            };
            match mnemonic.as_str() {
                "db" => Body::Db(
                    parts
                        .iter()
                        .map(|p| match p {
                            [Token::Str(s)] => Ok(Data::Str(s.clone())),
                            _ => parse_expr(p, scope).map(Data::Expr),
                        })
                        .collect::<Result<_, _>>()?,
                ),
                "dw" => Body::Dw(exprs()?),
                "org" | "ds" | "assert" if parts.is_empty() => {
                    return Err(format!("`{mnemonic}` needs an operand"));
                }
                "org" if parts.len() == 1 => Body::Org(parse_expr(parts[0], scope)?),
                "ds" if parts.len() <= 2 => {
                    let mut e = exprs()?.into_iter();
                    Body::Ds(e.next().unwrap(), e.next())
                }
                "assert" => match parts[..] {
                    [cond] => Body::Assert(parse_expr(cond, scope)?, None),
                    [cond, [Token::Str(message)]] => {
                        Body::Assert(parse_expr(cond, scope)?, Some(message.clone()))
                    }
                    _ => return Err("expected `assert condition[, \"message\"]`".into()),
                },
                "org" | "ds" => return Err(format!("too many operands for `{mnemonic}`")),
                _ => {
                    let operands = parts
                        .iter()
                        .map(|p| parse_operand(p, scope))
                        .collect::<Result<Vec<Operand>, _>>()?;
                    Body::Instruction(encode(&mnemonic, &operands)?)
                }
            }
        }
        [other, ..] => return Err(format!("unexpected {other:?}")),
    };
    Ok((label, body))
}

#[derive(Default)]
struct Assembler {
    symbols: HashMap<String, i64>,
    addr: i64,
    output: Vec<u8>,
}

const ADDRESS_SPACE: i64 = 0x10000;

impl Assembler {
    fn define(&mut self, name: &str, value: i64, emit: bool) -> Result<(), String> {
        if emit {
            return Ok(());
        }
        if self.symbols.insert(name.to_string(), value).is_some() {
            return Err(format!("`{name}` is defined twice"));
        }
        Ok(())
    }

    fn line(&mut self, line: &Line, emit: bool) -> Result<(), String> {
        if let Some(label) = &line.label {
            self.define(label, self.addr, emit)?;
        }
        let start = self.addr;
        match &line.body {
            Body::Empty => {}
            Body::Equ(name, value) => {
                let value = self.eval(value, start)?;
                self.define(name, value, emit)?;
            }
            Body::Org(target) => {
                let target = self.eval(target, start)?;
                if target < self.addr {
                    return Err(format!("`org` moves back from {:#06x}", self.addr));
                }
                self.fill(target - self.addr, 0)?;
            }
            Body::Ds(count, fill) => {
                let count = self.eval(count, start)?;
                if count < 0 {
                    return Err("`ds` count is negative".into());
                }
                let fill = match fill {
                    Some(f) if emit => self.byte(f, start)?,
                    _ => 0,
                };
                self.fill(count, fill)?;
            }
            Body::Db(items) => {
                for item in items {
                    match item {
                        Data::Str(s) => {
                            if !s.is_ascii() {
                                return Err("strings must be ASCII".into());
                            }
                            for &b in s.as_bytes() {
                                self.put(b, emit)?;
                            }
                        }
                        Data::Expr(e) => {
                            let b = if emit { self.byte(e, start)? } else { 0 };
                            self.put(b, emit)?;
                        }
                    }
                }
            }
            Body::Dw(items) => {
                for e in items {
                    let w = if emit { self.word(e, start)? } else { 0 };
                    self.put(w as u8, emit)?;
                    self.put((w >> 8) as u8, emit)?;
                }
            }
            Body::Assert(cond, message) => {
                if emit && self.eval(cond, start)? == 0 {
                    return Err(match message {
                        Some(m) => format!("assertion failed: {m}"),
                        None => "assertion failed".into(),
                    });
                }
            }
            Body::Instruction(pieces) => {
                let size: usize = pieces.iter().map(Piece::size).sum();
                for piece in pieces {
                    if !emit {
                        for _ in 0..piece.size() {
                            self.put(0, false)?;
                        }
                        continue;
                    }
                    match piece {
                        Piece::U16(e) => {
                            let w = self.word(e, start)?;
                            self.put(w as u8, true)?;
                            self.put((w >> 8) as u8, true)?;
                        }
                        _ => {
                            let b = self.piece(piece, start, size)?;
                            self.put(b, true)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn piece(&self, piece: &Piece, start: i64, size: usize) -> Result<u8, String> {
        Ok(match piece {
            Piece::Byte(b) => *b,
            Piece::U8(e) => self.byte(e, start)?,
            Piece::I8(e) => self.signed(self.eval(e, start)?)?,
            Piece::Rel(e) => {
                let offset = self.eval(e, start)? - (start + size as i64);
                self.signed(offset)
                    .map_err(|_| format!("jump target is {offset} bytes away, outside -128..127"))?
            }
            Piece::High(e) => match self.eval(e, start)? {
                v @ 0xFF00..=0xFFFF => (v & 0xFF) as u8,
                v @ 0..=0xFF => v as u8,
                v => return Err(format!("`ldh` address {v:#x} is outside $FF00-$FFFF")),
            },
            Piece::Rst(e) => match self.eval(e, start)? {
                v if v & !0x38 == 0 => 0xC7 | v as u8,
                v => return Err(format!("`rst` target {v:#x} is not one of $00, $08 .. $38")),
            },
            Piece::Bit(base, e) => match self.eval(e, start)? {
                v @ 0..=7 => base | (v as u8) << 3,
                v => return Err(format!("bit number {v} is outside 0..7")),
            },
            Piece::U16(_) => unreachable!("words are emitted by the caller"),
        })
    }

    fn put(&mut self, byte: u8, emit: bool) -> Result<(), String> {
        if self.addr >= ADDRESS_SPACE {
            return Err("output runs past $FFFF".into());
        }
        if emit {
            self.output.push(byte);
        }
        self.addr += 1;
        Ok(())
    }

    fn fill(&mut self, count: i64, byte: u8) -> Result<(), String> {
        if count > ADDRESS_SPACE - self.addr {
            return Err("output runs past $FFFF".into());
        }
        self.output
            .extend(std::iter::repeat_n(byte, count as usize));
        self.addr += count;
        Ok(())
    }

    fn byte(&self, e: &Expr, here: i64) -> Result<u8, String> {
        match self.eval(e, here)? {
            v @ -128..=255 => Ok(v as u8),
            v => Err(format!("{v} does not fit in a byte")),
        }
    }

    fn signed(&self, v: i64) -> Result<u8, String> {
        match v {
            -128..=127 => Ok(v as u8),
            _ => Err(format!("{v} does not fit in a signed byte")),
        }
    }

    fn word(&self, e: &Expr, here: i64) -> Result<u16, String> {
        match self.eval(e, here)? {
            v @ -32768..=65535 => Ok(v as u16),
            v => Err(format!("{v} does not fit in a word")),
        }
    }

    fn eval(&self, e: &Expr, here: i64) -> Result<i64, String> {
        Ok(match e {
            Expr::Num(n) => *n,
            Expr::Here => here,
            Expr::Sym(name) => *self
                .symbols
                .get(name)
                .ok_or_else(|| format!("`{name}` is not defined here"))?,
            Expr::Unary(op, inner) => {
                let v = self.eval(inner, here)?;
                match op {
                    UnOp::Neg => v.wrapping_neg(),
                    UnOp::Not => !v,
                    UnOp::LogicalNot => (v == 0) as i64,
                    UnOp::High => (v >> 8) & 0xFF,
                    UnOp::Low => v & 0xFF,
                }
            }
            Expr::Binary(op, lhs, rhs) => {
                let (a, b) = (self.eval(lhs, here)?, self.eval(rhs, here)?);
                match op {
                    BinOp::Or => a | b,
                    BinOp::Xor => a ^ b,
                    BinOp::And => a & b,
                    BinOp::Eq => (a == b) as i64,
                    BinOp::Ne => (a != b) as i64,
                    BinOp::Lt => (a < b) as i64,
                    BinOp::Gt => (a > b) as i64,
                    BinOp::Le => (a <= b) as i64,
                    BinOp::Ge => (a >= b) as i64,
                    BinOp::Shl | BinOp::Shr if !(0..64).contains(&b) => {
                        return Err(format!("shift by {b}"));
                    }
                    BinOp::Shl => a << b,
                    BinOp::Shr => a >> b,
                    BinOp::Add => a.wrapping_add(b),
                    BinOp::Sub => a.wrapping_sub(b),
                    BinOp::Mul => a.wrapping_mul(b),
                    BinOp::Div | BinOp::Rem if b == 0 => return Err("division by zero".into()),
                    BinOp::Div => a.wrapping_div(b),
                    BinOp::Rem => a.wrapping_rem(b),
                }
            }
        })
    }
}
