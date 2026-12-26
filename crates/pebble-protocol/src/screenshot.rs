//! A picture of the watch's screen (PROTOCOL.md section 24).
//!
//! The request is one byte, 0. The first reply starts with a header (big-endian): a result code,
//! a version, the width, and the height; it and the replies after it carry the pixels. Version 1
//! is one bit a pixel, lowest bit first, set for white; version 2 is a byte a pixel, two bits each
//! of red, green, and blue.

pub const REQUEST: [u8; 1] = [0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub version: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Malformed,
    OutOfMemory,
    InProgress,
    Other(u8),
}

/// The header, and the pixels that follow it in the same reply.
pub fn header(first: &[u8]) -> Option<Result<(Header, &[u8]), Refused>> {
    let (&code, rest) = first.split_first()?;
    match code {
        0 => {}
        1 => return Some(Err(Refused::Malformed)),
        2 => return Some(Err(Refused::OutOfMemory)),
        3 => return Some(Err(Refused::InProgress)),
        c => return Some(Err(Refused::Other(c))),
    }
    let word = |i: usize| rest.get(i * 4..i * 4 + 4).map(|b| u32::from_be_bytes(b.try_into().expect("four bytes")));
    let h = Header { version: word(0)?, width: word(1)?, height: word(2)? };
    Some(Ok((h, &rest[12..])))
}

impl Header {
    /// The bytes of pixels to expect, for the versions known.
    pub fn size(&self) -> Option<usize> {
        let pixels = self.width as usize * self.height as usize;
        match self.version {
            1 => Some(pixels / 8),
            2 => Some(pixels),
            _ => None,
        }
    }

    /// Red, green, and blue bytes for each pixel, row by row.
    pub fn rgb(&self, data: &[u8]) -> Option<Vec<u8>> {
        let (w, h) = (self.width as usize, self.height as usize);
        if data.len() < self.size()? {
            return None;
        }
        let mut out = Vec::with_capacity(w * h * 3);
        for row in 0..h {
            for col in 0..w {
                let (r, g, b) = match self.version {
                    1 => {
                        let on = data[row * (w / 8) + col / 8] >> (col % 8) & 1 == 1;
                        let v = if on { 255 } else { 0 };
                        (v, v, v)
                    }
                    _ => {
                        let p = data[row * w + col];
                        ((p >> 4 & 3) * 85, (p >> 2 & 3) * 85, (p & 3) * 85)
                    }
                };
                out.extend_from_slice(&[r, g, b]);
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_screens_read_two_bits_a_channel() {
        let mut first = vec![0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 1];
        first.extend_from_slice(&[0b11_00_00, 0b00_11_00]);
        let Some(Ok((h, data))) = header(&first) else { panic!("no header") };
        assert_eq!((h.version, h.width, h.height, h.size()), (2, 2, 1, Some(2)));
        assert_eq!(h.rgb(data).unwrap(), [255, 0, 0, 0, 255, 0]);
    }

    #[test]
    fn black_and_white_screens_read_the_lowest_bit_first() {
        let h = Header { version: 1, width: 8, height: 1 };
        assert_eq!(&h.rgb(&[0b0000_0001]).unwrap()[..6], [255, 255, 255, 0, 0, 0]);
        assert_eq!(header(&[3]), Some(Err(Refused::InProgress)));
    }
}
