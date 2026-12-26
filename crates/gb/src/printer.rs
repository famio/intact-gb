//! The Game Boy Printer on the serial port, from Pan Docs ("Game Boy Printer") and the packet
//! notes it links to: packets of `$88 $33`, command, compression, length, data and checksum,
//! after which the printer answers `$81` and its status.
//!
//! The printer only listens while nothing else is on the cable, and only answers once a packet's
//! magic bytes have come: until then the port shifts in `$FF` as with nothing plugged in, so a
//! game looking for another Game Boy finds none.

use crate::CLOCK_HZ;

/// Pixels across a printout, the width of the printer's 20 tiles.
pub const WIDTH: usize = 160;

// The printer's 8 KiB of RAM: 200 rows of 160 pixels at 2 bits each.
const BUFFER: usize = 0x2000;
// Bytes of one band of 20 tiles, 8 rows.
const BAND: usize = WIDTH / 8 * 16;
// A packet whose bytes stop coming for this long is dropped.
const PACKET_TIMEOUT: u64 = CLOCK_HZ as u64 / 10;
// How long the head takes to burn, before and after the rows it prints.
const PRINT_START: u64 = CLOCK_HZ as u64 / 10;
const PRINT_ROW: u64 = CLOCK_HZ as u64 / 200;
// A sheet the game prints onto without feeding paper out ends once it has had nothing for this
// long: games that print a picture in parts print each part right after the last.
const SHEET_IDLE: u64 = CLOCK_HZ as u64 * 2;
// Finished sheets kept until the host takes them.
const KEPT: usize = 8;

const STATUS_CHECKSUM: u8 = 1;
const STATUS_PRINTING: u8 = 2;
const STATUS_FULL: u8 = 4;
const STATUS_UNPROCESSED: u8 = 8;

/// A sheet out of the printer: `WIDTH` pixels a row, each a shade from 0 (paper) to 3 (black).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Printout {
    /// The pixels, row by row from the top.
    pub shades: Vec<u8>,
}

impl Printout {
    /// Its rows.
    pub fn height(&self) -> usize {
        self.shades.len() / WIDTH
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    #[default]
    // Listening for the first magic byte, answering as an empty port.
    Idle,
    Magic,
    Command,
    Compression,
    LengthLow,
    LengthHigh,
    Data,
    ChecksumLow,
    ChecksumHigh,
    Ack,
    Status,
}

#[derive(Clone, Default)]
struct Packet {
    command: u8,
    compressed: bool,
    length: u16,
    data: Vec<u8>,
    sum: u16,
    checksum: u16,
}

crate::state::snapshot_enum!(Step {
    Idle, Magic, Command, Compression, LengthLow, LengthHigh, Data, ChecksumLow, ChecksumHigh, Ack,
    Status,
});

crate::state::snapshot!(Packet {
    command: u8,
    compressed: bool,
    length: u16,
    data: Vec<u8>,
    sum: u16,
    checksum: u16,
});

// What the printer is in the middle of goes with a state; the paper out of it stays with the host.
crate::state::snapshot!(Printer {
    step: Step,
    packet: Packet,
    last_byte: u64,
    buffer: Vec<u8>,
    closed: bool,
    flags: u8,
    printing_until: u64,
    sheet_at: u64,
} skip { sheet, done });

pub(crate) struct Printer {
    step: Step,
    packet: Packet,
    // When the last byte came, in dots.
    last_byte: u64,
    // The image the game has sent since the last print.
    buffer: Vec<u8>,
    // Whether an empty data packet has closed the image, which the print command needs.
    closed: bool,
    flags: u8,
    printing_until: u64,
    // The sheet still in the printer, and when it was last printed onto.
    sheet: Vec<u8>,
    sheet_at: u64,
    done: Vec<Printout>,
}

impl Default for Printer {
    fn default() -> Self {
        Printer {
            step: Step::Idle,
            packet: Packet::default(),
            last_byte: 0,
            buffer: Vec::new(),
            closed: false,
            flags: 0,
            printing_until: 0,
            sheet: Vec::new(),
            sheet_at: 0,
            done: Vec::new(),
        }
    }
}

impl Printer {
    /// Takes `byte` shifted out at dot `now` and returns the byte shifted back for it, which the
    /// printer settled on before `byte` came.
    pub fn exchange(&mut self, byte: u8, now: u64) -> u8 {
        self.settle(now);
        self.last_byte = now;
        let reply = match self.step {
            Step::Idle => 0xFF,
            Step::Ack => 0x81,
            Step::Status => self.status(now),
            _ => 0x00,
        };
        self.take(byte, now);
        reply
    }

    /// Ends a sheet the game has left alone long enough, and hands over the oldest finished one.
    pub fn take_printout(&mut self, now: u64) -> Option<Printout> {
        self.settle(now);
        (!self.done.is_empty()).then(|| self.done.remove(0))
    }

    /// The Game Boy's clock has jumped, as a state with no printer in it loads: a packet under
    /// way is dropped, the sheet in the printer comes out, and the head is free.
    pub fn moved(&mut self) {
        self.step = Step::Idle;
        self.packet = Packet::default();
        self.last_byte = 0;
        self.printing_until = 0;
        self.sheet_at = 0;
        self.finish_sheet();
    }

    /// Takes on what `from`, loaded from a state, was in the middle of: the sheet in this one
    /// comes out first, since the paper does not go back in time.
    pub fn resume(&mut self, from: &mut Printer) {
        self.finish_sheet();
        from.sheet = Vec::new();
        from.done = std::mem::take(&mut self.done);
        std::mem::swap(self, from);
    }

    #[cfg(test)]
    pub fn mid_packet(&self) -> bool {
        self.step != Step::Idle
    }

    fn settle(&mut self, now: u64) {
        if self.step != Step::Idle && now.saturating_sub(self.last_byte) > PACKET_TIMEOUT {
            self.step = Step::Idle;
        }
        if !self.sheet.is_empty() && self.step == Step::Idle && now >= self.printing_until + SHEET_IDLE
            && now >= self.sheet_at + SHEET_IDLE
        {
            self.finish_sheet();
        }
    }

    fn status(&self, now: u64) -> u8 {
        let printing = if now < self.printing_until { STATUS_PRINTING } else { 0 };
        let bad = if self.packet.sum != self.packet.checksum { STATUS_CHECKSUM } else { 0 };
        self.flags | printing | bad
    }

    fn take(&mut self, byte: u8, now: u64) {
        let packet = &mut self.packet;
        let add = |packet: &mut Packet, byte: u8| packet.sum = packet.sum.wrapping_add(byte as u16);
        self.step = match self.step {
            Step::Idle | Step::Magic if byte == 0x88 => Step::Magic,
            Step::Idle => Step::Idle,
            Step::Magic if byte == 0x33 => {
                *packet = Packet::default();
                Step::Command
            }
            Step::Magic => Step::Idle,
            Step::Command => {
                packet.command = byte;
                add(packet, byte);
                Step::Compression
            }
            Step::Compression => {
                packet.compressed = byte & 1 != 0;
                add(packet, byte);
                Step::LengthLow
            }
            Step::LengthLow => {
                packet.length = byte as u16;
                add(packet, byte);
                Step::LengthHigh
            }
            Step::LengthHigh => {
                packet.length |= (byte as u16) << 8;
                add(packet, byte);
                if packet.length == 0 { Step::ChecksumLow } else { Step::Data }
            }
            Step::Data => {
                packet.data.push(byte);
                add(packet, byte);
                if packet.data.len() >= packet.length as usize { Step::ChecksumLow } else { Step::Data }
            }
            Step::ChecksumLow => {
                packet.checksum = byte as u16;
                Step::ChecksumHigh
            }
            Step::ChecksumHigh => {
                packet.checksum |= (byte as u16) << 8;
                Step::Ack
            }
            Step::Ack => Step::Status,
            Step::Status => {
                if packet.sum == packet.checksum {
                    self.run(now);
                }
                Step::Idle
            }
        };
    }

    pub(crate) fn sane(&self) -> bool {
        self.buffer.len() <= BUFFER && self.packet.data.len() <= self.packet.length as usize
    }

    // Carries out the packet just ended, after its status went back.
    fn run(&mut self, now: u64) {
        let packet = std::mem::take(&mut self.packet);
        match packet.command {
            1 => {
                self.buffer.clear();
                self.closed = false;
                self.flags = 0;
                self.printing_until = 0;
            }
            2 if packet.data.len() >= 4 && self.closed && now >= self.printing_until => {
                self.print(&packet.data, now)
            }
            4 if packet.data.is_empty() => self.closed = true,
            4 => {
                let room = BUFFER - self.buffer.len();
                let mut data = if packet.compressed { unpack(&packet.data) } else { packet.data };
                data.truncate(room);
                self.buffer.extend_from_slice(&data);
                self.closed = false;
                self.flags |= STATUS_UNPROCESSED;
            }
            _ => {}
        }
    }

    fn print(&mut self, args: &[u8], now: u64) {
        let (sheets, margins, palette) = (args[0], args[1], args[2]);
        // A palette that turns every colour to paper would print nothing; such a byte is taken
        // as the usual one.
        let palette = if palette == 0 { 0xE4 } else { palette };
        if margins >> 4 != 0 {
            self.finish_sheet();
        }
        let image = std::mem::take(&mut self.buffer);
        let rows = if sheets == 0 { 0 } else { image.len() / BAND * 8 };
        for band in image.chunks_exact(BAND).take(rows / 8) {
            for line in 0..8 {
                for tile in band.chunks_exact(16) {
                    let (low, high) = (tile[line * 2], tile[line * 2 + 1]);
                    for bit in (0..8).rev() {
                        let colour = (low >> bit & 1) | (high >> bit & 1) << 1;
                        self.sheet.push(palette >> (colour * 2) & 3);
                    }
                }
            }
        }
        self.closed = false;
        self.flags = (self.flags & !STATUS_UNPROCESSED) | STATUS_FULL;
        self.printing_until = now + PRINT_START + rows as u64 * PRINT_ROW;
        self.sheet_at = self.printing_until;
        if margins & 0xF != 0 || sheets == 0 {
            self.finish_sheet();
        }
    }

    fn finish_sheet(&mut self) {
        if self.sheet.is_empty() {
            return;
        }
        if self.done.len() >= KEPT {
            self.done.remove(0);
        }
        let shades = std::mem::take(&mut self.sheet);
        self.done.push(Printout { shades });
    }
}

// The packet notes' run-length coding: a byte with bit 7 clear is followed by that many plus one
// bytes as they are; one with it set by a single byte repeated that many (bits 0-6) plus two.
fn unpack(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let control = data[at];
        at += 1;
        if control & 0x80 != 0 {
            let Some(&byte) = data.get(at) else { break };
            at += 1;
            out.extend(std::iter::repeat_n(byte, (control & 0x7F) as usize + 2));
        } else {
            let end = (at + (control as usize) + 1).min(data.len());
            out.extend_from_slice(&data[at..end]);
            at = end;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(command: u8, compressed: bool, data: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x88, 0x33, command, compressed as u8, data.len() as u8, (data.len() >> 8) as u8];
        bytes.extend_from_slice(data);
        let sum = bytes[2..].iter().fold(0u16, |sum, &b| sum.wrapping_add(b as u16));
        bytes.extend_from_slice(&[sum as u8, (sum >> 8) as u8, 0, 0]);
        bytes
    }

    // Sends a packet a byte each 1/8192 s * 8 and returns the ack and status.
    fn send(printer: &mut Printer, now: &mut u64, bytes: &[u8]) -> (u8, u8) {
        let replies: Vec<u8> = bytes
            .iter()
            .map(|&b| {
                *now += 4096;
                printer.exchange(b, *now)
            })
            .collect();
        (replies[replies.len() - 2], replies[replies.len() - 1])
    }

    fn band(colour: u8) -> Vec<u8> {
        let (low, high) = (if colour & 1 != 0 { 0xFF } else { 0 }, if colour & 2 != 0 { 0xFF } else { 0 });
        (0..BAND / 2).flat_map(|_| [low, high]).collect()
    }

    #[test]
    fn follows_the_pan_docs_example() {
        let (mut p, mut now) = (Printer::default(), 0);
        assert_eq!(send(&mut p, &mut now, &packet(1, false, &[])), (0x81, 0x00));
        let mut image = band(1);
        image.extend(band(3));
        assert_eq!(send(&mut p, &mut now, &packet(4, false, &image)), (0x81, 0x00));
        assert_eq!(send(&mut p, &mut now, &packet(0xF, false, &[])), (0x81, 0x08));
        assert_eq!(send(&mut p, &mut now, &packet(4, false, &[])), (0x81, 0x08));
        assert_eq!(send(&mut p, &mut now, &packet(2, false, &[1, 0x13, 0xE4, 0x40])), (0x81, 0x08));
        assert_eq!(send(&mut p, &mut now, &packet(0xF, false, &[])), (0x81, 0x06));
        now += CLOCK_HZ as u64;
        assert_eq!(send(&mut p, &mut now, &packet(0xF, false, &[])), (0x81, 0x04));
        let out = p.take_printout(now).expect("a sheet after a feed");
        assert_eq!(out.height(), 16);
        assert!(out.shades[..WIDTH * 8].iter().all(|&s| s == 1));
        assert!(out.shades[WIDTH * 8..].iter().all(|&s| s == 3));
        assert_eq!(p.take_printout(now), None);
    }

    #[test]
    fn a_state_taken_with_the_buffer_full_loads() {
        use crate::state::{Layout, Reader, Snapshot};
        let (mut p, mut now) = (Printer::default(), 0);
        for _ in 0..BUFFER / BAND + 1 {
            send(&mut p, &mut now, &packet(4, false, &band(3)));
        }
        assert_eq!(p.buffer.len(), BUFFER);
        let load = |p: &Printer| {
            let mut saved = Vec::new();
            p.save_to(&mut saved);
            let layout = Layout::parse(&intact_state::layout_of::<Printer>()).unwrap();
            let mut loaded = Printer::default();
            loaded.load_from(&mut Reader::new(&saved), &layout).unwrap();
            loaded
        };
        let loaded = load(&p);
        assert!(loaded.buffer == p.buffer && loaded.sane());
        p.buffer.push(0);
        assert!(!load(&p).sane());

        // Half a packet is sound; one with more data than its length is not.
        let mut p = Printer::default();
        send(&mut p, &mut now, &packet(4, false, &band(3))[..100]);
        assert!(load(&p).sane());
        p.packet.length = 1;
        assert!(!load(&p).sane());
    }

    #[test]
    fn answers_ff_with_no_packet() {
        let (mut p, mut now) = (Printer::default(), 0);
        for byte in [0x00, 0x01, 0xFE, 0x60] {
            now += 4096;
            assert_eq!(p.exchange(byte, now), 0xFF);
        }
    }

    #[test]
    fn flags_a_bad_checksum_and_ignores_the_packet() {
        let (mut p, mut now) = (Printer::default(), 0);
        let mut bad = packet(4, false, &band(2));
        let at = bad.len() - 4;
        bad[at] ^= 1;
        assert_eq!(send(&mut p, &mut now, &bad), (0x81, 0x01));
        assert_eq!(send(&mut p, &mut now, &packet(0xF, false, &[])), (0x81, 0x00));
    }

    #[test]
    fn joins_parts_printed_without_margins() {
        let (mut p, mut now) = (Printer::default(), 0);
        for (i, colour) in [1, 2, 3].into_iter().enumerate() {
            send(&mut p, &mut now, &packet(4, false, &band(colour)));
            send(&mut p, &mut now, &packet(4, false, &[]));
            let margins = if i == 0 { 0x10 } else if i == 2 { 0x03 } else { 0 };
            send(&mut p, &mut now, &packet(2, false, &[1, margins, 0xE4, 0x40]));
            assert_eq!(p.take_printout(now).is_some(), i == 2);
            now += CLOCK_HZ as u64 / 2;
        }
    }

    #[test]
    fn ends_a_sheet_left_alone() {
        let (mut p, mut now) = (Printer::default(), 0);
        send(&mut p, &mut now, &packet(4, false, &band(3)));
        send(&mut p, &mut now, &packet(4, false, &[]));
        send(&mut p, &mut now, &packet(2, false, &[1, 0, 0xE4, 0x40]));
        assert_eq!(p.take_printout(now + CLOCK_HZ as u64), None);
        assert_eq!(p.take_printout(now + 3 * CLOCK_HZ as u64).map(|s| s.height()), Some(8));
    }

    #[test]
    fn ends_a_sheet_when_the_next_packet_stops_short() {
        let (mut p, mut now) = (Printer::default(), 0);
        send(&mut p, &mut now, &packet(4, false, &band(3)));
        send(&mut p, &mut now, &packet(4, false, &[]));
        send(&mut p, &mut now, &packet(2, false, &[1, 0, 0xE4, 0x40]));
        send(&mut p, &mut now, &packet(0xF, false, &[])[..5]);
        assert_eq!(p.take_printout(now + 3 * CLOCK_HZ as u64).map(|s| s.height()), Some(8));
    }

    #[test]
    fn ignores_print_without_closing_data() {
        let (mut p, mut now) = (Printer::default(), 0);
        send(&mut p, &mut now, &packet(4, false, &band(3)));
        send(&mut p, &mut now, &packet(2, false, &[1, 0x13, 0xE4, 0x40]));
        assert_eq!(send(&mut p, &mut now, &packet(0xF, false, &[])), (0x81, 0x08));
        assert_eq!(p.take_printout(now + 10 * CLOCK_HZ as u64), None);
    }

    #[test]
    fn unpacks_runs() {
        assert_eq!(unpack(&[0x82, 0xAA, 0x01, 1, 2]), vec![0xAA, 0xAA, 0xAA, 0xAA, 1, 2]);
        let (mut p, mut now) = (Printer::default(), 0);
        // A band of colour 3: 320 bytes of $FF as runs of up to 129.
        let mut packed = Vec::new();
        let mut left = BAND;
        while left > 0 {
            let n = left.min(129);
            packed.extend_from_slice(&[0x80 | (n - 2) as u8, 0xFF]);
            left -= n;
        }
        send(&mut p, &mut now, &packet(4, true, &packed));
        send(&mut p, &mut now, &packet(4, false, &[]));
        send(&mut p, &mut now, &packet(2, false, &[1, 0x13, 0xE4, 0x40]));
        let out = p.take_printout(now).unwrap();
        assert_eq!(out.height(), 8);
        assert!(out.shades.iter().all(|&s| s == 3));
    }

    #[test]
    fn drops_a_packet_that_stalls() {
        let (mut p, mut now) = (Printer::default(), 0);
        let bytes = packet(0xF, false, &[]);
        send(&mut p, &mut now, &bytes[..4]);
        now += CLOCK_HZ as u64;
        // The rest arrives too late and is not a packet: the ack is not given.
        assert_eq!(send(&mut p, &mut now, &bytes[4..]), (0xFF, 0xFF));
    }
}
