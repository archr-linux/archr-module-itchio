//! Just enough of the zip format to take one ROM out of a downloaded
//! archive: the central directory, stored and deflated entries, CRC-32.
//! Many itch.io games ship the ROM inside a zip next to a manual and box
//! art; the launcher gets the ROM alone.

use crate::systems::{self, System};

pub struct Entry {
    pub name: String,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
}

const EOCD: u32 = 0x0605_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

pub fn entries(data: &[u8]) -> Result<Vec<Entry>, String> {
    let search_from = data.len().saturating_sub(22 + 65535);
    let eocd = (search_from..data.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(data, i) == Some(EOCD))
        .ok_or("zip: no end of central directory")?;
    let count = u16_at(data, eocd + 10).ok_or("zip: truncated")? as usize;
    let mut at = u32_at(data, eocd + 16).ok_or("zip: truncated")? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if u32_at(data, at) != Some(CENTRAL) {
            return Err("zip: bad central directory".into());
        }
        let field = |off| u32_at(data, at + off).ok_or("zip: truncated");
        let method = u16_at(data, at + 10).ok_or("zip: truncated")?;
        let crc = field(16)?;
        let compressed = field(20)? as u64;
        let size = field(24)? as u64;
        let name_len = u16_at(data, at + 28).ok_or("zip: truncated")? as usize;
        let extra_len = u16_at(data, at + 30).ok_or("zip: truncated")? as usize;
        let comment_len = u16_at(data, at + 32).ok_or("zip: truncated")? as usize;
        let offset = field(42)? as u64;
        let name = data.get(at + 46..at + 46 + name_len).ok_or("zip: truncated")?;
        out.push(Entry { name: String::from_utf8_lossy(name).into_owned(), method, crc, compressed, size, offset });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

/// The best ROM for `system` inside the archive, if any. Entries in
/// `__MACOSX/` and hidden files are ignored.
pub fn pick<'a>(entries: &'a [Entry], system: &System) -> Option<&'a Entry> {
    entries
        .iter()
        .filter(|e| !e.name.ends_with('/') && !e.name.starts_with("__MACOSX/"))
        .filter(|e| !base_name(&e.name).starts_with('.'))
        .filter_map(|e| systems::rank(&e.name, system).map(|r| (r, e)))
        .min_by_key(|(r, e)| (*r, std::cmp::Reverse(e.size)))
        .map(|(_, e)| e)
}

pub fn base_name(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

pub fn extract(data: &[u8], entry: &Entry, limit: u64) -> Result<Vec<u8>, String> {
    if entry.size > limit {
        return Err("zip: file too large".into());
    }
    let at = entry.offset as usize;
    if u32_at(data, at) != Some(LOCAL) {
        return Err("zip: bad local header".into());
    }
    let name_len = u16_at(data, at + 26).ok_or("zip: truncated")? as usize;
    let extra_len = u16_at(data, at + 28).ok_or("zip: truncated")? as usize;
    let start = at + 30 + name_len + extra_len;
    let raw = data.get(start..start + entry.compressed as usize).ok_or("zip: truncated entry")?;
    let bytes = match entry.method {
        0 => raw.to_vec(),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(raw, limit as usize)
            .map_err(|_| "zip: bad deflate data".to_string())?,
        m => return Err(format!("zip: unsupported method {m}")),
    };
    if bytes.len() as u64 != entry.size || crc32(&bytes) != entry.crc {
        return Err("zip: checksum mismatch".into());
    }
    Ok(bytes)
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A stored-only zip, for tests.
    pub fn make_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in files {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let mut header = |sig: u32, central_entry: bool| {
                let mut h = Vec::new();
                h.extend(sig.to_le_bytes());
                if central_entry {
                    h.extend(20u16.to_le_bytes());
                }
                h.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                h.extend(crc.to_le_bytes());
                h.extend((data.len() as u32).to_le_bytes());
                h.extend((data.len() as u32).to_le_bytes());
                h.extend((name.len() as u16).to_le_bytes());
                h.extend(0u16.to_le_bytes());
                if central_entry {
                    // comment length, disk, internal and external attributes
                    h.extend([0u8; 10]);
                    h.extend(offset.to_le_bytes());
                }
                h.extend(name.as_bytes());
                h
            };
            out.extend(header(LOCAL, false));
            out.extend(*data);
            central.extend(header(CENTRAL, true));
        }
        let cd_offset = out.len() as u32;
        let cd_len = central.len() as u32;
        out.extend(central);
        out.extend(EOCD.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend(cd_len.to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    #[test]
    fn crc() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn picks_and_extracts_the_rom() {
        let zip = make_zip(&[
            ("tobu/manual.pdf", b"%PDF"),
            ("__MACOSX/tobu/._tobu.gb", b"junk"),
            ("tobu/tobu.gb", b"ROMDATA"),
        ]);
        let list = entries(&zip).unwrap();
        assert_eq!(list.len(), 3);
        let gb = crate::systems::by_id("gb").unwrap();
        let rom = pick(&list, gb).unwrap();
        assert_eq!(rom.name, "tobu/tobu.gb");
        assert_eq!(extract(&zip, rom, 1024).unwrap(), b"ROMDATA");
        assert!(pick(&list, crate::systems::by_id("nes").unwrap()).is_none());
    }

    #[test]
    fn rejects_garbage_and_oversize() {
        assert!(entries(b"not a zip at all, definitely not").is_err());
        let zip = make_zip(&[("a.gb", b"0123456789")]);
        let list = entries(&zip).unwrap();
        assert!(extract(&zip, &list[0], 4).is_err());
    }
}
