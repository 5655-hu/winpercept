//! Zero-dependency pure-Rust PKZIP writer (`METHOD_STORED` = 0 + IEEE CRC-32).
//!
//! Produces standard PKZIP archives readable by Windows Explorer, `unzip`, and
//! Python's `zipfile.ZipFile` without adding any external crates (`V3` clean).

use crate::error::{ErrorCode, WpError};

const METHOD_STORED: u16 = 0;
const FLAG_UTF8: u16 = 0x0800;
const VERSION_NEEDED: u16 = 20;
const VERSION_MADE_BY: u16 = 20;
// Valid DOS date (1980-01-01) so Python zipfile.ZipInfo.date_time never rejects month/day 0.
const DEFAULT_DOS_TIME: u16 = 0;
const DEFAULT_DOS_DATE: u16 = 0x0021;

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4B50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4B50;
const EOCD_SIG: u32 = 0x0605_4B50;

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Compute standard IEEE 802.3 CRC-32 checksum.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// Build an uncompressed (`METHOD_STORED`) PKZIP archive in memory from `(name, bytes)` entries.
pub fn build_stored_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, WpError> {
    if entries.len() > u16::MAX as usize {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "zip entry count exceeds PKZIP u16 limit",
        ));
    }

    let mut out = Vec::with_capacity(
        entries
            .iter()
            .map(|(n, d)| 96 + n.len() * 2 + d.len())
            .sum::<usize>()
            + 32,
    );
    let mut central_records: Vec<(u32, u32, u32, &[u8])> = Vec::with_capacity(entries.len());

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        if name_bytes.is_empty() || name_bytes.len() > u16::MAX as usize {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("invalid zip entry name length: '{}'", name),
            ));
        }
        if data.len() > u32::MAX as usize || out.len() > u32::MAX as usize {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                "zip entry or archive exceeds 4 GiB PKZIP32 limit",
            ));
        }

        let local_offset = out.len() as u32;
        let checksum = crc32(data);
        let size = data.len() as u32;
        let name_len = name_bytes.len() as u16;

        // Local file header (30 bytes + filename)
        out.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&VERSION_NEEDED.to_le_bytes());
        out.extend_from_slice(&FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&METHOD_STORED.to_le_bytes());
        out.extend_from_slice(&DEFAULT_DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DEFAULT_DOS_DATE.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra field length
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        central_records.push((local_offset, checksum, size, name_bytes));
    }

    if out.len() > u32::MAX as usize {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "zip central directory offset exceeds 4 GiB PKZIP32 limit",
        ));
    }
    let cd_offset = out.len() as u32;

    for (local_offset, checksum, size, name_bytes) in &central_records {
        let name_len = name_bytes.len() as u16;
        // Central directory file header (46 bytes + filename)
        out.extend_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&VERSION_MADE_BY.to_le_bytes());
        out.extend_from_slice(&VERSION_NEEDED.to_le_bytes());
        out.extend_from_slice(&FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&METHOD_STORED.to_le_bytes());
        out.extend_from_slice(&DEFAULT_DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DEFAULT_DOS_DATE.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&local_offset.to_le_bytes());
        out.extend_from_slice(name_bytes);
    }

    let cd_size = (out.len() as u32).saturating_sub(cd_offset);
    let count = central_records.len() as u16;

    // End of central directory record (22 bytes)
    out.extend_from_slice(&EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    Ok(out)
}
