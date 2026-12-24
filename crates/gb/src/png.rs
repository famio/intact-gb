//! Reads the test suites' reference screenshots: non-interlaced greyscale, RGB, RGBA or
//! palette PNGs.

pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<[u8; 3]>,
}

impl Image {
    /// One grey level per pixel; fails on the first pixel that is not grey.
    pub fn grey(&self) -> Result<Vec<u8>, String> {
        self.rgb
            .iter()
            .enumerate()
            .map(|(i, &[r, g, b])| {
                if r == g && g == b {
                    Ok(r)
                } else {
                    Err(format!(
                        "pixel ({}, {}) is not grey",
                        i % self.width,
                        i / self.width
                    ))
                }
            })
            .collect()
    }
}

pub fn decode(bytes: &[u8]) -> Result<Image, String> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if !bytes.starts_with(SIGNATURE) {
        return Err("not a PNG".into());
    }
    let mut pos = SIGNATURE.len();
    let mut header = None;
    let mut palette = Vec::new();
    let mut data = Vec::new();
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let end = pos + 8 + len;
        let body = bytes.get(pos + 8..end).ok_or("truncated chunk")?;
        let stored = u32::from_be_bytes(
            bytes
                .get(end..end + 4)
                .ok_or("missing CRC")?
                .try_into()
                .unwrap(),
        );
        if crc32(&bytes[pos + 4..end]) != stored {
            return Err(format!("bad CRC in {}", String::from_utf8_lossy(kind)));
        }
        match kind {
            b"IHDR" => header = Some(body.to_vec()),
            b"PLTE" => palette = body.as_chunks::<3>().0.to_vec(),
            b"IDAT" => data.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos = end + 4;
    }
    let header = header.ok_or("no IHDR")?;
    let width = u32::from_be_bytes(header[0..4].try_into().unwrap()) as usize;
    let height = u32::from_be_bytes(header[4..8].try_into().unwrap()) as usize;
    let (depth, colour, interlace) = (header[8] as usize, header[9], header[12]);
    let channels = match colour {
        0 | 3 => 1,
        2 => 3,
        6 => 4,
        _ => return Err(format!("colour type {colour} unsupported")),
    };
    if interlace != 0 || (channels > 1 && depth != 8) {
        return Err("interlaced or deep colour PNGs are unsupported".into());
    }
    let raw = zlib(&data)?;
    let row_bytes = (width * channels * depth).div_ceil(8);
    let bpp = (channels * depth).div_ceil(8);
    let mut previous = vec![0u8; row_bytes];
    let mut rgb = Vec::with_capacity(width * height);
    for y in 0..height {
        let start = y * (row_bytes + 1);
        let filter = *raw.get(start).ok_or("short image data")?;
        let mut row = raw
            .get(start + 1..start + 1 + row_bytes)
            .ok_or("short image data")?
            .to_vec();
        unfilter(filter, &mut row, &previous, bpp)?;
        for x in 0..width {
            let pixel = if channels == 1 {
                let bit = x * depth;
                let value = (row[bit / 8] >> (8 - depth - bit % 8)) & ((1 << depth) - 1) as u8;
                if colour == 3 {
                    *palette
                        .get(value as usize)
                        .ok_or(format!("pixel ({x}, {y}) is past the palette"))?
                } else {
                    let level = (value as usize * 255 / ((1 << depth) - 1)) as u8;
                    [level; 3]
                }
            } else {
                let p = &row[x * channels..x * channels + 3];
                [p[0], p[1], p[2]]
            };
            rgb.push(pixel);
        }
        previous = row;
    }
    Ok(Image { width, height, rgb })
}

fn unfilter(filter: u8, row: &mut [u8], previous: &[u8], bpp: usize) -> Result<(), String> {
    for i in 0..row.len() {
        let a = if i >= bpp { row[i - bpp] as i16 } else { 0 };
        let b = previous[i] as i16;
        let c = if i >= bpp {
            previous[i - bpp] as i16
        } else {
            0
        };
        let predictor = match filter {
            0 => 0,
            1 => a,
            2 => b,
            3 => (a + b) / 2,
            4 => {
                let p = a + b - c;
                let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                }
            }
            _ => return Err(format!("filter {filter} unsupported")),
        };
        row[i] = row[i].wrapping_add(predictor as u8);
    }
    Ok(())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                crc >> 1 ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn zlib(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 6
        || bytes[0] & 0x0F != 8
        || !u16::from_be_bytes([bytes[0], bytes[1]]).is_multiple_of(31)
    {
        return Err("bad zlib header".into());
    }
    let out = inflate(&bytes[2..bytes.len() - 4])?;
    let stored = u32::from_be_bytes(bytes[bytes.len() - 4..].try_into().unwrap());
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &out {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    if b << 16 | a != stored {
        return Err("bad Adler-32".into());
    }
    Ok(out)
}

struct Bits<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Result<u32, String> {
        let byte = *self
            .bytes
            .get(self.pos / 8)
            .ok_or("deflate stream ended early")?;
        let bit = (byte >> (self.pos % 8)) & 1;
        self.pos += 1;
        Ok(bit as u32)
    }

    fn bits(&mut self, count: u32) -> Result<u32, String> {
        let mut value = 0;
        for i in 0..count {
            value |= self.bit()? << i;
        }
        Ok(value)
    }
}

/// Canonical Huffman code: counts per length, then symbols in code order.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Self {
        let mut counts = [0u16; 16];
        for &len in lengths {
            counts[len as usize] += 1;
        }
        counts[0] = 0;
        let mut offsets = [0u16; 16];
        for len in 1..16 {
            offsets[len] = offsets[len - 1] + counts[len - 1];
        }
        let mut symbols = vec![0; lengths.len()];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len != 0 {
                symbols[offsets[len as usize] as usize] = symbol as u16;
                offsets[len as usize] += 1;
            }
        }
        Self { counts, symbols }
    }

    fn decode(&self, bits: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= bits.bit()? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("bad Huffman code".into())
    }
}

fn inflate(bytes: &[u8]) -> Result<Vec<u8>, String> {
    const LENGTH_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LENGTH_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CODE_LENGTH_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut bits = Bits { bytes, pos: 0 };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = bits.bit()? == 1;
        match bits.bits(2)? {
            0 => {
                bits.pos = bits.pos.div_ceil(8) * 8;
                let len = bits.bits(16)? as usize;
                if bits.bits(16)? as usize != !len & 0xFFFF {
                    return Err("bad stored block length".into());
                }
                let start = bits.pos / 8;
                out.extend_from_slice(
                    bytes
                        .get(start..start + len)
                        .ok_or("stored block ended early")?,
                );
                bits.pos += len * 8;
            }
            kind @ (1 | 2) => {
                let (literals, distances) = if kind == 1 {
                    let mut lengths = [8u8; 288];
                    lengths[144..256].fill(9);
                    lengths[256..280].fill(7);
                    (Huffman::new(&lengths), Huffman::new(&[5; 30]))
                } else {
                    let literal_count = bits.bits(5)? as usize + 257;
                    let distance_count = bits.bits(5)? as usize + 1;
                    let code_count = bits.bits(4)? as usize + 4;
                    let mut code_lengths = [0u8; 19];
                    for &index in &CODE_LENGTH_ORDER[..code_count] {
                        code_lengths[index] = bits.bits(3)? as u8;
                    }
                    let codes = Huffman::new(&code_lengths);
                    let mut lengths = Vec::with_capacity(literal_count + distance_count);
                    while lengths.len() < literal_count + distance_count {
                        let (value, repeat) = match codes.decode(&mut bits)? {
                            symbol @ 0..=15 => (symbol as u8, 1),
                            16 => (
                                *lengths.last().ok_or("repeat with no previous length")?,
                                3 + bits.bits(2)?,
                            ),
                            17 => (0, 3 + bits.bits(3)?),
                            _ => (0, 11 + bits.bits(7)?),
                        };
                        lengths.extend(std::iter::repeat_n(value, repeat as usize));
                    }
                    lengths.truncate(literal_count + distance_count);
                    (
                        Huffman::new(&lengths[..literal_count]),
                        Huffman::new(&lengths[literal_count..]),
                    )
                };
                loop {
                    let symbol = literals.decode(&mut bits)? as usize;
                    match symbol {
                        0..=255 => out.push(symbol as u8),
                        256 => break,
                        _ => {
                            let i = symbol - 257;
                            let len = *LENGTH_BASE.get(i).ok_or("bad length symbol")? as usize
                                + bits.bits(LENGTH_EXTRA[i] as u32)? as usize;
                            let d = distances.decode(&mut bits)? as usize;
                            let distance = *DIST_BASE.get(d).ok_or("bad distance symbol")? as usize
                                + bits.bits(DIST_EXTRA[d] as u32)? as usize;
                            let start = out
                                .len()
                                .checked_sub(distance)
                                .ok_or("distance too far back")?;
                            for k in 0..len {
                                out.push(out[start + k]);
                            }
                        }
                    }
                }
            }
            _ => return Err("reserved block type".into()),
        }
        if last {
            return Ok(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_and_adler_match_known_values() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        // zlib stream of "hello hello hello" with a fixed Huffman block and a back-reference.
        let stream = [
            0x78, 0xDA, 0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0xC8, 0x40, 0x90, 0x00, 0x3A, 0x2E,
            0x06, 0x7D,
        ];
        assert_eq!(zlib(&stream).unwrap(), b"hello hello hello");
        let mut corrupt = stream;
        corrupt[15] ^= 1;
        assert!(zlib(&corrupt).is_err());
        let mut corrupt = stream;
        corrupt[5] ^= 0x10;
        assert!(zlib(&corrupt).is_err());
    }
}

#[cfg(test)]
mod reference_images {
    use super::decode;
    use std::path::PathBuf;

    // Prints every decoded image as hex so another decoder can be diffed against it.
    #[test]
    #[ignore = "manual cross-check against another PNG decoder"]
    fn dump_reference_images() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/roms");
        for dir in ["dmg-acid2", "mealybug-tearoom-tests/ppu", "blargg"] {
            let mut paths: Vec<_> = std::fs::read_dir(root.join(dir))
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            paths.sort();
            for path in paths.iter().filter(|p| {
                p.extension().is_some_and(|e| e == "png")
                    && p.to_string_lossy().contains("dmg")
                    && !p.to_string_lossy().ends_with("-cgb.png")
            }) {
                let image = decode(&std::fs::read(path).unwrap()).unwrap();
                let hex: String = image
                    .grey()
                    .unwrap()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                assert_eq!((image.width, image.height), (160, 144));
                println!("{} {hex}", path.file_name().unwrap().to_string_lossy());
            }
        }
    }
}
