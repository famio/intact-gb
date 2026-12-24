//! Save states for every core: every part of a machine writes and reads its own fields through
//! [`Snapshot`], and [`snapshot!`] lists them so a field left out fails to compile.
//!
//! A state carries the layout it was written with, and is read by it: fields are matched by
//! name, one the core no longer has is passed over, and one it has gained keeps the value of
//! a machine just started, or its type's default inside an `Option` or a list. A renamed field
//! is a lost one and a gained one.

use std::collections::VecDeque;
use std::fmt;

// A buffer the machine starts without, such as a FIFO, holds no more than this.
const MAX_GROWN_LEN: usize = 0x1000;
// The core's own layout is under 4 KiB and nests less than ten deep.
const MAX_LAYOUT_LEN: usize = 0x10000;
const MAX_LAYOUT_DEPTH: usize = 32;

/// Why a state was not taken or did not load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StateError {
    /// The machine has no game running to take a state of, or to put one into.
    NotRunning,
    /// Not one of these files at all.
    NotAState,
    /// Written in a way this core cannot read: another format, or a field of another type.
    Incompatible,
    /// Taken of another game.
    OtherGame,
    /// Damaged, or cut short.
    Corrupt,
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::NotRunning => "no game is running",
            Self::NotAState => "not a save state",
            Self::Incompatible => "saved by another version",
            Self::OtherGame => "saved for another game",
            Self::Corrupt => "damaged",
        })
    }
}

impl std::error::Error for StateError {}

pub struct Reader<'a> {
    bytes: &'a [u8],
    // Values still to pass over before the state counts as damaged: a count in it may say more
    // values, of no size, than a reader could finish.
    skips: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            skips: 2 * bytes.len() + 0x1000,
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], StateError> {
        if n > self.bytes.len() {
            return Err(StateError::Corrupt);
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], StateError> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    pub fn tag(&mut self) -> Result<u8, StateError> {
        Ok(self.array::<1>()?[0])
    }

    pub fn read_len(&mut self, current: usize) -> Result<usize, StateError> {
        let len = u32::from_le_bytes(self.array()?) as usize;
        // A buffer of another size is another core's.
        match current {
            0 if len <= MAX_GROWN_LEN => Ok(len),
            0 => Err(StateError::Corrupt),
            _ if len == current => Ok(len),
            _ => Err(StateError::Incompatible),
        }
    }
}

/// How a value was written, parsed from what [`Snapshot::layout`] spelled.
#[derive(Debug, PartialEq)]
pub enum Layout {
    Plain(String),
    Option(Box<Layout>),
    Pair(Box<Layout>, Box<Layout>),
    Array(Box<Layout>, usize),
    List(Box<Layout>),
    Struct(Vec<(String, Layout)>),
    Enum(Vec<String>),
}

impl Layout {
    pub fn parse(text: &str) -> Option<Self> {
        let mut rest = text;
        let layout = Self::take(&mut rest, MAX_LAYOUT_DEPTH)?;
        (rest.is_empty() && text.len() <= MAX_LAYOUT_LEN).then_some(layout)
    }

    fn take(rest: &mut &str, depth: usize) -> Option<Self> {
        let depth = depth.checked_sub(1)?;
        let eat = |rest: &mut &str, token: &str| {
            let after = rest.strip_prefix(token)?;
            *rest = after;
            Some(())
        };
        if eat(rest, "(").is_some() {
            let first = Self::take(rest, depth)?;
            eat(rest, ",")?;
            let second = Self::take(rest, depth)?;
            eat(rest, ")")?;
            return Some(Self::Pair(first.into(), second.into()));
        }
        if eat(rest, "[").is_some() {
            let item = Self::take(rest, depth)?;
            eat(rest, ";")?;
            let len = Self::name(rest).parse().ok()?;
            eat(rest, "]")?;
            return Some(Self::Array(item.into(), len));
        }
        let name = Self::name(rest);
        if name.is_empty() {
            return None;
        }
        if eat(rest, "<").is_some() {
            let item = Self::take(rest, depth)?;
            eat(rest, ">")?;
            return match name {
                "Option" => Some(Self::Option(item.into())),
                "Vec" | "VecDeque" => Some(Self::List(item.into())),
                _ => None,
            };
        }
        if eat(rest, "{").is_some() {
            let mut fields = Vec::new();
            while eat(rest, "}").is_none() {
                let field = Self::name(rest).to_owned();
                eat(rest, ":")?;
                fields.push((field, Self::take(rest, depth)?));
                eat(rest, ",")?;
            }
            return Some(Self::Struct(fields));
        }
        if eat(rest, "(").is_some() {
            let mut variants = Vec::new();
            while eat(rest, ")").is_none() {
                variants.push(Self::name(rest).to_owned());
                eat(rest, "|")?;
            }
            return Some(Self::Enum(variants));
        }
        Some(Self::Plain(name.to_owned()))
    }

    fn name<'a>(rest: &mut &'a str) -> &'a str {
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        *rest = after;
        name
    }

    /// Passes over a value the core no longer has a place for.
    pub fn skip(&self, r: &mut Reader) -> Result<(), StateError> {
        r.skips = r.skips.checked_sub(1).ok_or(StateError::Corrupt)?;
        match self {
            Self::Plain(name) => {
                let size = match name.as_str() {
                    "u8" | "i8" | "bool" => 1,
                    "u16" | "i16" => 2,
                    "u32" | "i32" => 4,
                    "u64" | "i64" | "usize" => 8,
                    "u128" => 16,
                    _ => return Err(StateError::Incompatible),
                };
                r.take(size).map(|_| ())
            }
            Self::Option(item) => {
                let mut some = false;
                some.load_from(r, &Self::Plain("bool".into()))?;
                if some { item.skip(r) } else { Ok(()) }
            }
            Self::Pair(first, second) => {
                first.skip(r)?;
                second.skip(r)
            }
            Self::Array(item, len) => (0..*len).try_for_each(|_| item.skip(r)),
            Self::List(item) => {
                let len = u32::from_le_bytes(r.array()?);
                (0..len).try_for_each(|_| item.skip(r))
            }
            Self::Struct(fields) => fields.iter().try_for_each(|(_, field)| field.skip(r)),
            Self::Enum(_) => r.take(1).map(|_| ()),
        }
    }
}

/// A part of the machine as a state holds it. `load_from` writes over a machine built for the
/// state's model and cartridge, so what a part takes from those is left out of its fields.
pub trait Snapshot {
    /// Spells the layout `save_to` writes, which goes into the state.
    fn layout(out: &mut String);
    fn save_to(&self, out: &mut Vec<u8>);
    /// Reads a value written as `from`.
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError>;
    /// Writes `items` one after another, as an array or a list does.
    fn save_items(items: &[Self], out: &mut Vec<u8>)
    where
        Self: Sized,
    {
        items.iter().for_each(|item| item.save_to(out));
    }
    /// Reads `items` each written as `from`.
    fn load_items(items: &mut [Self], r: &mut Reader, from: &Layout) -> Result<(), StateError>
    where
        Self: Sized,
    {
        items
            .iter_mut()
            .try_for_each(|item| item.load_from(r, from))
    }
}

macro_rules! primitive {
    ($($ty:ty),*) => {$(
        impl Snapshot for $ty {
            fn layout(out: &mut String) {
                out.push_str(stringify!($ty));
            }
            fn save_to(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
                if !matches!(from, Layout::Plain(name) if name == stringify!($ty)) {
                    return Err(StateError::Incompatible);
                }
                *self = <$ty>::from_le_bytes(r.array()?);
                Ok(())
            }
        }
    )*};
}
primitive!(u16, u32, u64, u128, i8, i16, i32, i64);

impl Snapshot for u8 {
    fn layout(out: &mut String) {
        out.push_str("u8");
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        out.push(*self);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        Self::load_items(std::slice::from_mut(self), r, from)
    }
    fn save_items(items: &[Self], out: &mut Vec<u8>) {
        out.extend_from_slice(items);
    }
    fn load_items(items: &mut [Self], r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        if items.is_empty() {
            return Ok(());
        }
        if !matches!(from, Layout::Plain(name) if name == "u8") {
            return Err(StateError::Incompatible);
        }
        items.copy_from_slice(r.take(items.len())?);
        Ok(())
    }
}

impl Snapshot for usize {
    fn layout(out: &mut String) {
        out.push_str("usize");
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (*self as u64).save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        if !matches!(from, Layout::Plain(name) if name == "usize") {
            return Err(StateError::Incompatible);
        }
        let value = u64::from_le_bytes(r.array()?);
        *self = usize::try_from(value).map_err(|_| StateError::Corrupt)?;
        Ok(())
    }
}

impl Snapshot for bool {
    fn layout(out: &mut String) {
        out.push_str("bool");
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        if !matches!(from, Layout::Plain(name) if name == "bool") {
            return Err(StateError::Incompatible);
        }
        *self = match r.array::<1>()? {
            [0] => false,
            [1] => true,
            _ => return Err(StateError::Corrupt),
        };
        Ok(())
    }
}

impl<T: Snapshot + Default> Snapshot for Option<T> {
    fn layout(out: &mut String) {
        out.push_str("Option<");
        T::layout(out);
        out.push('>');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        self.is_some().save_to(out);
        if let Some(value) = self {
            value.save_to(out);
        }
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::Option(item) = from else {
            return Err(StateError::Incompatible);
        };
        let mut some = false;
        some.load_from(r, &Layout::Plain("bool".into()))?;
        *self = if some {
            let mut value = self.take().unwrap_or_default();
            value.load_from(r, item)?;
            Some(value)
        } else {
            None
        };
        Ok(())
    }
}

impl<T: Snapshot> Snapshot for Box<T> {
    fn layout(out: &mut String) {
        T::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (**self).save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        (**self).load_from(r, from)
    }
}

/// A value kept up to date only when it is saved, like a position the core works out from
/// others while it runs.
impl<T: Snapshot + Copy> Snapshot for std::cell::Cell<T> {
    fn layout(out: &mut String) {
        T::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        self.get().save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        self.get_mut().load_from(r, from)
    }
}

impl<T: Snapshot> Snapshot for &mut T {
    fn layout(out: &mut String) {
        T::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (**self).save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        (**self).load_from(r, from)
    }
}

impl<A: Snapshot, B: Snapshot> Snapshot for (A, B) {
    fn layout(out: &mut String) {
        out.push('(');
        A::layout(out);
        out.push(',');
        B::layout(out);
        out.push(')');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        self.0.save_to(out);
        self.1.save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::Pair(first, second) = from else {
            return Err(StateError::Incompatible);
        };
        self.0.load_from(r, first)?;
        self.1.load_from(r, second)
    }
}

impl<T: Snapshot, const N: usize> Snapshot for [T; N] {
    fn layout(out: &mut String) {
        out.push('[');
        T::layout(out);
        out.push_str(&format!(";{N}]"));
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        T::save_items(self, out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        match from {
            Layout::Array(item, len) if *len == N => T::load_items(self, r, item),
            _ => Err(StateError::Incompatible),
        }
    }
}

/// A buffer the fresh machine already holds keeps its length; one it starts empty may grow to
/// `MAX_GROWN_LEN`.
impl<T: Snapshot + Default> Snapshot for Vec<T> {
    fn layout(out: &mut String) {
        out.push_str("Vec<");
        T::layout(out);
        out.push('>');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (self.len() as u32).save_to(out);
        T::save_items(self, out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::List(item) = from else {
            return Err(StateError::Incompatible);
        };
        let len = r.read_len(self.len())?;
        self.resize_with(len, T::default);
        T::load_items(self, r, item)
    }
}

impl<T: Snapshot + Default> Snapshot for VecDeque<T> {
    fn layout(out: &mut String) {
        out.push_str("VecDeque<");
        T::layout(out);
        out.push('>');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (self.len() as u32).save_to(out);
        self.iter().for_each(|item| item.save_to(out));
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::List(item) = from else {
            return Err(StateError::Incompatible);
        };
        let len = r.read_len(self.len())?;
        self.resize_with(len, T::default);
        self.iter_mut().try_for_each(|own| own.load_from(r, item))
    }
}

/// Implements [`Snapshot`] for a struct from all its fields, each with its type, then the ones
/// a state leaves out after `skip`.
#[macro_export]
macro_rules! snapshot {
    ($ty:ident { $($field:ident: $fty:ty),* $(,)? } $(skip { $($(#[$m:meta])* $skip:ident),* $(,)? })?) => {
        impl $crate::Snapshot for $ty {
            fn layout(out: &mut String) {
                out.push_str(concat!(stringify!($ty), "{"));
                $(
                    out.push_str(concat!(stringify!($field), ":"));
                    <$fty as $crate::Snapshot>::layout(out);
                    out.push(',');
                )*
                out.push('}');
            }
            fn save_to(&self, out: &mut Vec<u8>) {
                let $ty { $($field,)* $($($(#[$m])* $skip: _,)*)? } = self;
                $(<$fty as $crate::Snapshot>::save_to($field, out);)*
            }
            fn load_from(
                &mut self,
                r: &mut $crate::Reader,
                from: &$crate::Layout,
            ) -> Result<(), $crate::StateError> {
                let $crate::Layout::Struct(fields) = from else {
                    return Err($crate::StateError::Incompatible);
                };
                let $ty { $($field,)* $($($(#[$m])* $skip: _,)*)? } = self;
                for (name, written) in fields {
                    match name.as_str() {
                        $(stringify!($field) => {
                            <$fty as $crate::Snapshot>::load_from($field, r, written)?
                        })*
                        _ => written.skip(r)?,
                    }
                }
                Ok(())
            }
        }
    };
}

/// Implements [`Snapshot`] for a fieldless enum, one byte per variant in the order given.
#[macro_export]
macro_rules! snapshot_enum {
    ($ty:ident { $($variant:ident),* $(,)? }) => {
        impl $crate::Snapshot for $ty {
            fn layout(out: &mut String) {
                out.push_str(concat!(stringify!($ty), "(", $(stringify!($variant), "|",)* ")"));
            }
            fn save_to(&self, out: &mut Vec<u8>) {
                let all = [$($ty::$variant),*];
                out.push(all.iter().position(|v| v == self).unwrap() as u8);
            }
            fn load_from(
                &mut self,
                r: &mut $crate::Reader,
                from: &$crate::Layout,
            ) -> Result<(), $crate::StateError> {
                let $crate::Layout::Enum(variants) = from else {
                    return Err($crate::StateError::Incompatible);
                };
                let written = variants
                    .get(r.tag()? as usize)
                    .ok_or($crate::StateError::Corrupt)?;
                *self = match written.as_str() {
                    $(stringify!($variant) => $ty::$variant,)*
                    _ => return Err($crate::StateError::Incompatible),
                };
                Ok(())
            }
        }
    };
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xCBF2_9CE4_8422_2325, |hash, &b| {
        (hash ^ b as u64).wrapping_mul(0x0100_0000_01B3)
    })
}

/// What leads a state: the model, the game, and the layout its parts are written in.
pub struct Header<'a> {
    pub layout: &'a str,
    pub model: u8,
    pub game: u64,
}

pub fn layout_of<T: Snapshot>() -> String {
    let mut layout = String::new();
    T::layout(&mut layout);
    layout
}

/// Starts a state with the core's `magic` and `format`: the format is bumped by hand when a
/// field keeps its name and type but changes what it means, and a state of another is refused.
pub fn begin(out: &mut Vec<u8>, magic: &[u8; 8], format: u16, header: &Header) {
    out.clear();
    out.extend_from_slice(magic);
    format.save_to(out);
    header.model.save_to(out);
    header.game.save_to(out);
    (header.layout.len() as u32).save_to(out);
    out.extend_from_slice(header.layout.as_bytes());
}

pub fn finish(out: &mut Vec<u8>, sealed: bool) {
    let sum = if sealed { fnv1a(out) } else { 0 };
    sum.save_to(out);
}

/// Checks the frame of a state and reads its header and the layout it was written in,
/// leaving the reader at the machine.
pub fn open<'a>(
    state: &'a [u8],
    magic: &[u8; 8],
    format: u16,
    sealed: bool,
) -> Result<(Header<'a>, Layout, Reader<'a>), StateError> {
    if state.len() < magic.len() + 8 || &state[..magic.len()] != magic {
        return Err(StateError::NotAState);
    }
    let (body, sum) = state.split_at(state.len() - 8);
    if sealed && fnv1a(body).to_le_bytes() != sum {
        return Err(StateError::Corrupt);
    }
    let mut r = Reader::new(body);
    r.take(magic.len())?;
    let written = u16::from_le_bytes(r.array()?);
    let model = r.tag()?;
    let game = u64::from_le_bytes(r.array()?);
    let len = u32::from_le_bytes(r.array()?);
    let layout = std::str::from_utf8(r.take(len as usize)?).map_err(|_| StateError::Corrupt)?;
    if written != format {
        return Err(StateError::Incompatible);
    }
    let parsed = Layout::parse(layout).ok_or(StateError::Incompatible)?;
    Ok((
        Header {
            layout,
            model,
            game,
        },
        parsed,
        r,
    ))
}

pub fn fingerprint(bytes: &[u8]) -> u64 {
    fnv1a(bytes)
}

pub fn end(r: &Reader) -> Result<(), StateError> {
    r.bytes.is_empty().then_some(()).ok_or(StateError::Corrupt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum Old {
        #[default]
        Idle,
        Busy,
        Gone,
    }
    snapshot_enum!(Old { Idle, Busy, Gone });

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum New {
        Added,
        Busy,
        #[default]
        Idle,
    }
    snapshot_enum!(New { Added, Busy, Idle });

    #[derive(Default)]
    struct OldInner {
        dropped: Vec<u16>,
        kept: u8,
    }
    snapshot!(OldInner { dropped: Vec<u16>, kept: u8 });

    #[derive(Debug, Default, PartialEq)]
    struct NewInner {
        kept: u8,
        gained: u32,
    }
    snapshot!(NewInner {
        kept: u8,
        gained: u32
    });

    #[derive(Default)]
    struct OldPart {
        first: u16,
        dropped: Option<(u16, [u8; 3])>,
        mode: Old,
        inner: OldInner,
        last: bool,
    }
    snapshot!(OldPart {
        first: u16,
        dropped: Option<(u16, [u8; 3])>,
        mode: Old,
        inner: OldInner,
        last: bool,
    });

    #[derive(Debug, PartialEq)]
    struct NewPart {
        last: bool,
        gained: i32,
        inner: Box<NewInner>,
        mode: New,
        first: u16,
    }
    snapshot!(NewPart {
        last: bool,
        gained: i32,
        inner: Box<NewInner>,
        mode: New,
        first: u16,
    });

    fn fresh() -> NewPart {
        NewPart {
            last: false,
            gained: -7,
            inner: Box::new(NewInner { kept: 0, gained: 9 }),
            mode: New::Added,
            first: 0,
        }
    }

    fn read<T: Snapshot, U: Snapshot>(written: &T, into: &mut U) -> Result<(), StateError> {
        let mut bytes = Vec::new();
        written.save_to(&mut bytes);
        let layout = Layout::parse(&layout_of::<T>()).unwrap();
        let mut r = Reader::new(&bytes);
        into.load_from(&mut r, &layout)?;
        end(&r)
    }

    fn old(mode: Old) -> OldPart {
        OldPart {
            first: 0x1234,
            dropped: Some((5, [1, 2, 3])),
            mode,
            inner: OldInner {
                dropped: vec![7; 4],
                kept: 0x56,
            },
            last: true,
        }
    }

    #[test]
    fn fields_are_read_by_name_whatever_was_dropped_gained_or_moved() {
        let mut part = fresh();
        read(&old(Old::Busy), &mut part).unwrap();
        let expected = NewPart {
            last: true,
            gained: -7,
            inner: Box::new(NewInner {
                kept: 0x56,
                gained: 9,
            }),
            mode: New::Busy,
            first: 0x1234,
        };
        assert_eq!(part, expected);
        read(&old(Old::Idle), &mut part).unwrap();
        assert_eq!(part.mode, New::Idle);
    }

    #[test]
    fn every_primitive_can_be_passed_over() {
        let mut bytes = Vec::new();
        (-1i8, (u128::MAX, 2u8)).save_to(&mut bytes);
        let layout = Layout::parse(&layout_of::<(i8, (u128, u8))>()).unwrap();
        let mut r = Reader::new(&bytes);
        layout.skip(&mut r).unwrap();
        end(&r).unwrap();
    }

    #[test]
    fn a_value_the_core_cannot_hold_any_more_is_refused() {
        assert_eq!(
            read(&old(Old::Gone), &mut fresh()),
            Err(StateError::Incompatible)
        );
        assert_eq!(read(&7u16, &mut 0u8), Err(StateError::Incompatible));
        assert_eq!(
            read(&[0u8; 3], &mut [0u8; 4]),
            Err(StateError::Incompatible)
        );
        assert_eq!(read(&Some(1u8), &mut 0u8), Err(StateError::Incompatible));
    }

    #[test]
    fn every_layout_the_core_spells_parses_and_others_do_not() {
        assert!(Layout::parse(&layout_of::<(OldPart, (NewPart, Vec<Option<Old>>))>()).is_some());
        for text in [
            "",
            "u8,",
            "Vec<u8",
            "Part{a:u8}",
            "[u8;x]",
            "Map<u8>",
            "(u8)",
        ] {
            assert_eq!(Layout::parse(text), None, "{text}");
        }
    }

    #[test]
    fn counts_of_values_without_a_size_are_not_walked_for_ever() {
        let layout = Layout::parse("[[[[Empty{};999];999];999];999]").unwrap();
        assert_eq!(
            layout.skip(&mut Reader::new(&[0; 8])),
            Err(StateError::Corrupt)
        );
        let layout = Layout::parse("Vec<Empty{}>").unwrap();
        assert_eq!(
            layout.skip(&mut Reader::new(&[0xFF; 8])),
            Err(StateError::Corrupt)
        );
    }

    #[test]
    fn a_layout_nested_beyond_any_the_core_spells_is_refused() {
        let deep = format!("{}u8{}", "Option<".repeat(20_000), ">".repeat(20_000));
        assert_eq!(Layout::parse(&deep), None);
        let wide = format!("P{{{}}}", "a:u8,".repeat(MAX_LAYOUT_LEN / 5));
        assert_eq!(Layout::parse(&wide), None);
    }
}
