//! Save states in `intact-state`'s format, marked as this core's.

pub use intact_state::{
    Header, Layout, Reader, Snapshot, StateError, end, fingerprint, finish, layout_of, snapshot,
    snapshot_enum,
};

const MAGIC: &[u8; 8] = b"INTACTGB";
// Bumped by hand when a field keeps its name and type but changes what it means.
const FORMAT: u16 = 1;

pub(crate) fn begin(out: &mut Vec<u8>, header: &Header) {
    intact_state::begin(out, MAGIC, FORMAT, header);
}

pub(crate) fn open(
    state: &[u8],
    sealed: bool,
) -> Result<(Header<'_>, Layout, Reader<'_>), StateError> {
    intact_state::open(state, MAGIC, FORMAT, sealed)
}
