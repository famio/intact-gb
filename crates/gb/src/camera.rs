//! The Game Boy Camera (Pocket Camera) cartridge's controller and its M64282FP sensor, from Pan
//! Docs, "Game Boy Camera" (Antonio Niño Díaz's reverse engineering): the registers in
//! 0xA000-0xA035, the capture's length, and how the sensor and the controller's matrix turn a
//! grey picture into the tiles the controller writes to RAM bank 0 from 0x0100.

use std::sync::Arc;

/// The sensor's picture as the host hands it: 128 by 120 grey bytes (0 black, 255 white), row
/// by row. The controller keeps the 112 rows in the middle.
pub const SENSOR_WIDTH: usize = 128;
/// The rows of it.
pub const SENSOR_HEIGHT: usize = 120;
const PICTURE_HEIGHT: usize = 112;
const EXTRA_ROWS: usize = (SENSOR_HEIGHT - PICTURE_HEIGHT) / 2;

/// Where in RAM bank 0 the controller writes the picture, and its size: 16 by 14 tiles.
pub(crate) const PICTURE_AT: usize = 0x0100;
pub(crate) const PICTURE_LEN: usize = 16 * 14 * 16;

/// A000, A001-A005, then the 4x4 matrix's three thresholds an element.
const REGISTERS: usize = 0x36;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Camera {
    /// The registers as last written; A000 keeps only bits 1 and 2, its bit 0 being the
    /// capture's.
    registers: [u8; REGISTERS],
    /// The dot the running capture ends at; none runs from then on.
    busy_until: u64,
    /// What the sensor sees now, from the host. A state does not carry it.
    pub(crate) picture: Option<Arc<[u8]>>,
}

crate::state::snapshot!(Camera {
    registers: [u8; REGISTERS],
    busy_until: u64,
} skip { picture });

impl Default for Camera {
    fn default() -> Self {
        Self { registers: [0; REGISTERS], busy_until: 0, picture: None }
    }
}

impl Camera {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn busy(&self, now: u64) -> bool {
        now < self.busy_until
    }

    /// A register, mirrored every 0x80 bytes; all but A000 read 0x00.
    pub(crate) fn read(&self, addr: u16, now: u64) -> u8 {
        match addr & 0x7F {
            0 => self.registers[0] | self.busy(now) as u8,
            _ => 0x00,
        }
    }

    /// Writes a register at dot `now`, `dots_per_cycle` dots an M-cycle. A capture writes its
    /// picture into `ram` at once: the game cannot read RAM until the capture ends.
    pub(crate) fn write(&mut self, addr: u16, value: u8, now: u64, dots_per_cycle: u64, ram: &mut [u8]) {
        let reg = (addr & 0x7F) as usize;
        if reg >= REGISTERS {
            return;
        }
        if reg != 0 {
            self.registers[reg] = value;
            return;
        }
        self.registers[0] = value & 0x06;
        let busy = self.busy(now);
        match value & 1 != 0 {
            true if !busy => {
                if let Some(out) = ram.get_mut(PICTURE_AT..PICTURE_AT + PICTURE_LEN) {
                    self.take(out);
                }
                self.busy_until = now + self.cycles() * dots_per_cycle;
            }
            // Stopped: RAM shows again.
            false if busy => self.busy_until = now,
            _ => {}
        }
    }

    /// M-cycles a capture takes (Pan Docs, "Game Boy Camera Timings").
    fn cycles(&self) -> u64 {
        let n = if self.registers[1] & 0x80 != 0 { 0 } else { 512 };
        32446 + n + 16 * self.exposure() as u64
    }

    fn exposure(&self) -> u32 {
        u32::from(self.registers[2]) << 8 | u32::from(self.registers[3])
    }

    /// Takes a picture: the sensor's processing, then the controller's matrix, as tiles.
    fn take(&self, out: &mut [u8]) {
        let r = &self.registers;
        let mut px = vec![0i32; SENSOR_WIDTH * SENSOR_HEIGHT];
        let exposure = self.exposure() as i32;
        let invert = r[4] & 0x08 != 0;
        for (i, p) in px.iter_mut().enumerate() {
            let seen = match &self.picture {
                Some(picture) => picture.get(i).copied().unwrap_or(0x80),
                None => 0x80,
            } as i32;
            // Exposure, then the sensor's output range.
            let value = seen * exposure / 0x0300;
            let value = (128 + (value - 128) / 8).clamp(0, 255);
            let value = if invert { 255 - value } else { value };
            *p = value - 128;
        }
        self.filter(&mut px);

        out.fill(0);
        for y in 0..PICTURE_HEIGHT {
            for x in 0..SENSOR_WIDTH {
                let value = px[(y + EXTRA_ROWS) * SENSOR_WIDTH + x] + 128;
                let base = 6 + ((y & 3) * 4 + (x & 3)) * 3;
                let [t0, t1, t2] = [r[base], r[base + 1], r[base + 2]].map(i32::from);
                // Below the first threshold is black, past the last white.
                let colour = match value {
                    v if v < t0 => 3u8,
                    v if v < t1 => 2,
                    v if v < t2 => 1,
                    _ => 0,
                };
                let at = (y / 8 * 16 + x / 8) * 16 + (y % 8) * 2;
                let bit = 0x80 >> (x % 8);
                if colour & 1 != 0 {
                    out[at] |= bit;
                }
                if colour & 2 != 0 {
                    out[at + 1] |= bit;
                }
            }
        }
    }

    /// The sensor's edge modes on signed values (-128 to 127), by N (A001 bit 7), VH (A001 bits
    /// 5-6) and E3 (A004 bit 7); the 1-D filter's P and M by A000 bits 1-2.
    fn filter(&self, px: &mut [i32]) {
        let r = &self.registers;
        let n = (r[1] >> 7) as u32;
        let vh = ((r[1] >> 5) & 3) as u32;
        let e3 = (r[4] >> 7) as u32;
        let alpha = [0.5f32, 0.75, 1.0, 1.25, 2.0, 3.0, 4.0, 5.0][((r[4] >> 4) & 7) as usize];
        let (p, m) = match (r[0] >> 1) & 3 {
            0 => (0b00, 0b01),
            1 => (0b01, 0b00),
            _ => (0b01, 0b10),
        };
        let (w, h) = (SENSOR_WIDTH, SENSOR_HEIGHT);
        let at = |x: usize, y: usize| y * w + x;
        // P adds the pixel and the one below by its bits, M takes them away.
        let one_d = |src: &[i32], dst: &mut [i32]| {
            for y in 0..h {
                for x in 0..w {
                    let px = src[at(x, y)];
                    let below = src[at(x, (y + 1).min(h - 1))];
                    let mut v = 0;
                    if p & 1 != 0 { v += px; }
                    if p & 2 != 0 { v += below; }
                    if m & 1 != 0 { v -= px; }
                    if m & 2 != 0 { v -= below; }
                    dst[at(x, y)] = v.clamp(-128, 127);
                }
            }
        };
        match n << 3 | vh << 1 | e3 {
            0x0 => {
                let src = px.to_vec();
                one_d(&src, px);
            }
            // 1-D filtering after horizontal enhancement: P + (2P - (W + E)) * alpha.
            0x2 => {
                let mut src = vec![0; px.len()];
                for y in 0..h {
                    for x in 0..w {
                        let c = px[at(x, y)];
                        let west = px[at(x.saturating_sub(1), y)];
                        let east = px[at((x + 1).min(w - 1), y)];
                        let v = c + ((2 * c - west - east) as f32 * alpha) as i32;
                        src[at(x, y)] = v.clamp(-128, 127);
                    }
                }
                one_d(&src, px);
            }
            // 2-D enhancement: P + (4P - (N + S + E + W)) * alpha.
            0xE => {
                let src = px.to_vec();
                for y in 0..h {
                    for x in 0..w {
                        let c = src[at(x, y)];
                        let around = src[at(x, y.saturating_sub(1))]
                            + src[at(x, (y + 1).min(h - 1))]
                            + src[at(x.saturating_sub(1), y)]
                            + src[at((x + 1).min(w - 1), y)];
                        let v = c + ((4 * c - around) as f32 * alpha) as i32;
                        px[at(x, y)] = v.clamp(-128, 127);
                    }
                }
            }
            // Undocumented; one cartridge gives a single colour.
            0x1 => px.fill(0),
            // Other modes: no filtering.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_1d_filter_s_first_mode_takes_the_pixel_away_and_so_inverts_it() {
        let mut camera = Camera::new();
        // Exposure 0x0300, N=0, VH=0, E3=0: 1-D filtering; A000 bits 1-2 = 0: P none, M the pixel.
        camera.registers[2] = 0x03;
        camera.registers[6..REGISTERS].fill(0x80);
        camera.picture = Some(vec![0xFF; SENSOR_WIDTH * SENSOR_HEIGHT].into());
        let mut out = vec![0; PICTURE_LEN];
        camera.take(&mut out);
        assert_eq!(&out[..2], [0xFF, 0xFF], "a light scene comes out dark, not flat");
        camera.picture = Some(vec![0x00; SENSOR_WIDTH * SENSOR_HEIGHT].into());
        camera.take(&mut out);
        assert_eq!(&out[..2], [0x00, 0x00]);
    }
}
