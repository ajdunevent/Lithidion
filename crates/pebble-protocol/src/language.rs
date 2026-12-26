//! Language packs (PROTOCOL.md section 25): reading a `.pbl`, and the system messages that list,
//! remove, and select the packs on watches with several slots.

use crate::crc::stm32_crc;
use crate::wire::{err, Reader, Result};

/// The file a transfer fills the first empty slot with.
pub const ADD_FILE: &str = "lang-add";
/// The file of slot 0, the only one older firmware has.
pub const LEGACY_FILE: &str = "lang";
pub const SLOTS: usize = 4;
pub const ENGLISH: u8 = 0xff;
/// Longest locale and name the watch reads, in bytes.
pub const LOCALE_MAX: usize = 5;
pub const NAME_MAX: usize = 29;
/// Largest pack accepted, as in Core Devices' app.
pub const SIZE_MAX: usize = 16 * 1024 * 1024;

const LIST: u8 = 0x0d;
const LIST_RESPONSE: u8 = 0x0e;
const REMOVE: u8 = 0x0f;
const REMOVE_RESPONSE: u8 = 0x10;
const SELECT: u8 = 0x11;
const SELECT_RESPONSE: u8 = 0x13;

pub fn list(token: u8) -> Vec<u8> {
    vec![0, LIST, token]
}

/// `version` and `locale` are what the phone believes the slot holds; the watch refuses
/// otherwise. Zero and empty for English and for packs without a translation.
pub fn remove(token: u8, slot: u8, version: u16, locale: &str) -> Vec<u8> {
    targeted(REMOVE, token, slot, version, locale)
}

pub fn select(token: u8, slot: u8, version: u16, locale: &str) -> Vec<u8> {
    targeted(SELECT, token, slot, version, locale)
}

fn targeted(kind: u8, token: u8, slot: u8, version: u16, locale: &str) -> Vec<u8> {
    let mut out = vec![0, kind, token, slot];
    out.extend_from_slice(&version.to_le_bytes());
    let mut field = [0u8; LOCALE_MAX + 1];
    let bytes = locale.as_bytes();
    let n = bytes.len().min(LOCALE_MAX);
    field[..n].copy_from_slice(&bytes[..n]);
    out.extend_from_slice(&field);
    out
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub slot: u8,
    /// A bad header leaves the file present but unreadable.
    pub readable: bool,
    /// Without one, the pack only adds fonts.
    pub translation: bool,
    pub version: u16,
    pub locale: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    /// The packs present, and the active slot (`None` for English).
    List {
        token: u8,
        active: Option<u8>,
        packs: Vec<Record>,
    },
    Removed {
        token: u8,
        slot: u8,
        success: bool,
    },
    Selected {
        token: u8,
        slot: u8,
        success: bool,
    },
}

/// A system message about language packs, or `None` for any other.
pub fn parse(payload: &[u8]) -> Option<Result<Response>> {
    let kind = *payload.get(1)?;
    if payload.first() != Some(&0) || ![LIST_RESPONSE, REMOVE_RESPONSE, SELECT_RESPONSE].contains(&kind) {
        return None;
    }
    Some(parse_response(kind, &payload[2..]))
}

fn parse_response(kind: u8, body: &[u8]) -> Result<Response> {
    let mut r = Reader::new(body);
    let token = r.u8()?;
    let slot = r.u8()?;
    if kind != LIST_RESPONSE {
        let success = r.u8()? != 0;
        return Ok(if kind == REMOVE_RESPONSE {
            Response::Removed { token, slot, success }
        } else {
            Response::Selected { token, slot, success }
        });
    }
    let mut packs = Vec::new();
    for _ in 0..SLOTS {
        let slot = r.u8()?;
        let flags = r.u8()?;
        let version = r.u16_le()?;
        let locale = r.fixed_string(LOCALE_MAX + 1)?;
        let name = r.fixed_string(NAME_MAX + 1)?;
        if flags & 1 != 0 {
            packs.push(Record { slot, readable: flags & 2 != 0, translation: flags & 4 != 0, version, locale, name });
        }
    }
    Ok(Response::List { token, active: (slot != ENGLISH).then_some(slot), packs })
}

/// What a `.pbl` says of itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Pack {
    Translation {
        locale: String,
        name: String,
        version: u16,
    },
    /// No catalog: the pack only adds fonts.
    Fonts,
}

const STRINGS: u32 = 1;
const TABLE_ENTRIES: usize = 256;
const MO_MAGIC: u32 = 0x9504_12de;
/// The watch reads this much of the catalog's header.
const HEADER_READ: usize = 399;

/// Reads a pack as the watch would, refusing one it could not use.
pub fn read(bytes: &[u8]) -> Result<Pack> {
    if bytes.len() > SIZE_MAX {
        return err("the file is too large for a language pack");
    }
    let mut r = Reader::new(bytes);
    let count = r.u32_le().or(err("the file is not a language pack"))? as usize;
    r.bytes(8).or(err("the file is not a language pack"))?;
    if count == 0 || count > TABLE_ENTRIES {
        return err("the file is not a language pack");
    }
    let data = 12 + TABLE_ENTRIES * 16;
    if bytes.len() < data {
        return err("the file is not a language pack");
    }
    let mut strings = None;
    for i in 0..count {
        let mut e = Reader::new(&bytes[12 + i * 16..12 + i * 16 + 16]);
        let (id, offset, length, crc) = (e.u32_le()?, e.u32_le()? as usize, e.u32_le()? as usize, e.u32_le()?);
        if id as usize != i + 1 {
            return err("the language pack's resource table is damaged");
        }
        let start = data.checked_add(offset).filter(|s| *s <= bytes.len());
        let resource = start.and_then(|s| bytes.get(s..s.checked_add(length)?));
        let Some(resource) = resource else { return err("the language pack is cut short") };
        if stm32_crc(resource) != crc {
            return err("the language pack is damaged");
        }
        if id == STRINGS {
            strings = Some(resource);
        }
    }
    match strings.filter(|s| s.len() >= 4 && u32::from_le_bytes(s[..4].try_into().expect("four bytes")) == MO_MAGIC) {
        Some(catalog) => catalog_info(catalog),
        None => Ok(Pack::Fonts),
    }
}

fn catalog_info(mo: &[u8]) -> Result<Pack> {
    let word = |at: usize| -> Result<usize> {
        match mo.get(at..at + 4) {
            Some(b) => Ok(u32::from_le_bytes(b.try_into().expect("four bytes")) as usize),
            None => err("the language pack's catalog is damaged"),
        }
    };
    let (count, originals, translations) = (word(8)?, word(12)?, word(16)?);
    if count == 0 || word(originals)? != 0 {
        return err("the language pack's catalog has no header");
    }
    let (length, offset) = (word(translations)?, word(translations + 4)?);
    let Some(header) = mo.get(offset..offset.saturating_add(length.min(HEADER_READ))) else {
        return err("the language pack's catalog is damaged");
    };
    let header = String::from_utf8_lossy(header);
    let property = |name: &str, max: usize| -> Option<String> {
        let start = header.find(name)? + name.len();
        let value = &header[start..start + header[start..].find('\n')?];
        (value.len() <= max).then(|| value.to_string())
    };
    let Some(locale) = property("Language: ", LOCALE_MAX) else {
        return err(format!("the language pack's locale is missing or longer than {LOCALE_MAX} characters"));
    };
    let name = property("Name: ", NAME_MAX).unwrap_or_else(|| locale.clone());
    let version = property("Project-Id-Version: ", 9).and_then(|v| parse_c_number(&v));
    let Some(version) = version else { return err("the language pack has no version") };
    Ok(Pack::Translation { locale, name, version: version as u16 })
}

/// The leading number as C's `strtol(s, _, 0)` reads it.
fn parse_c_number(s: &str) -> Option<i64> {
    let s = s.trim_start();
    let (negative, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (radix, digits) = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (16, h)
    } else if s.len() > 1 && s.starts_with('0') {
        (8, &s[1..])
    } else {
        (10, s)
    };
    let end = digits.find(|c: char| !c.is_digit(radix)).unwrap_or(digits.len());
    if end == 0 {
        return (radix == 8).then_some(0);
    }
    let value = i64::from_str_radix(&digits[..end], radix).ok()?;
    Some(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(slot: u8, flags: u8, version: u16, locale: &str, name: &str) -> Vec<u8> {
        let mut out = vec![slot, flags];
        out.extend_from_slice(&version.to_le_bytes());
        let mut l = [0u8; 6];
        l[..locale.len()].copy_from_slice(locale.as_bytes());
        let mut n = [0u8; 30];
        n[..name.len()].copy_from_slice(name.as_bytes());
        out.extend_from_slice(&l);
        out.extend_from_slice(&n);
        out
    }

    #[test]
    fn requests() {
        assert_eq!(list(7), [0, 0x0d, 7]);
        assert_eq!(select(1, ENGLISH, 0, ""), [0, 0x11, 1, 0xff, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(remove(2, 1, 0x0102, "de_DE"), [0, 0x0f, 2, 1, 2, 1, b'd', b'e', b'_', b'D', b'E', 0]);
    }

    #[test]
    fn list_response() {
        let mut p = vec![0, 0x0e, 9, 1];
        p.extend(record(0, 7, 22, "de_DE", "Deutsch"));
        p.extend(record(1, 7, 3, "fr_FR", "Français"));
        p.extend(record(2, 1, 0, "", ""));
        p.extend(record(3, 0, 0, "", ""));
        let Some(Ok(Response::List { token, active, packs })) = parse(&p) else { panic!() };
        assert_eq!((token, active, packs.len()), (9, Some(1), 3));
        assert_eq!(packs[1].name, "Français");
        assert!(!packs[2].readable && !packs[2].translation);
        let english = [
            vec![0, 0x0e, 9, 0xff],
            [record(0, 0, 0, "", ""), record(1, 0, 0, "", "")].concat(),
            record(2, 0, 0, "", ""),
            record(3, 0, 0, "", ""),
        ]
        .concat();
        assert!(matches!(parse(&english), Some(Ok(Response::List { active: None, .. }))));
        assert_eq!(parse(&[0, 0x10, 2, 1, 1]), Some(Ok(Response::Removed { token: 2, slot: 1, success: true })));
        assert_eq!(parse(&[0, 0x13, 2, 0xff, 0]), Some(Ok(Response::Selected { token: 2, slot: 0xff, success: false })));
        assert_eq!(parse(&[0, 0x02]), None);
    }

    fn mo(header: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for w in [MO_MAGIC, 0, 1, 28, 36, 0, 0] {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&44u32.to_le_bytes());
        out.extend_from_slice(&(header.len() as u32).to_le_bytes());
        out.extend_from_slice(&45u32.to_le_bytes());
        out.push(0);
        out.extend_from_slice(header.as_bytes());
        out
    }

    fn pack(resources: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(resources.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        let mut data = Vec::new();
        for (i, r) in resources.iter().enumerate() {
            for w in [i as u32 + 1, data.len() as u32, r.len() as u32, stm32_crc(r)] {
                out.extend_from_slice(&w.to_le_bytes());
            }
            data.extend_from_slice(r);
        }
        out.resize(12 + 256 * 16, 0);
        out.extend(data);
        out
    }

    #[test]
    fn reads_packs() {
        let good = pack(&[mo("Project-Id-Version: 16\nLanguage: zh_TW\nName: Chinese\n"), vec![1, 2, 3]]);
        assert_eq!(read(&good), Ok(Pack::Translation { locale: "zh_TW".into(), name: "Chinese".into(), version: 16 }));
        let unnamed = pack(&[mo("Project-Id-Version: 0x10\nLanguage: fr\n")]);
        assert_eq!(read(&unnamed), Ok(Pack::Translation { locale: "fr".into(), name: "fr".into(), version: 16 }));
        assert!(read(&pack(&[mo("Project-Id-Version: 1\nLanguage: zh_Hant\n")])).is_err());
        assert!(read(&pack(&[mo("Language: de\n")])).is_err());
        assert_eq!(read(&pack(&[vec![9; 40], vec![1]])), Ok(Pack::Fonts));
        let mut damaged = good.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(read(&damaged).is_err());
        assert!(read(&good[..100]).is_err());
        assert!(read(b"PK\x03\x04 not a pack").is_err());
    }

    /// Reads a real pack: `LITHIDION_PBL=/path/zh_Hant.pbl cargo test --workspace -- --ignored real_pack`.
    #[test]
    #[ignore]
    fn real_pack() {
        let bytes = std::fs::read(std::env::var("LITHIDION_PBL").expect("LITHIDION_PBL names a .pbl")).unwrap();
        println!("{:?}", read(&bytes));
        assert!(matches!(read(&bytes), Ok(Pack::Translation { .. })));
    }
}
