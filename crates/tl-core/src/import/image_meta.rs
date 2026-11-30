//! Bounded header-only image dimension probing and embedded EXIF/IPTC/XMP extraction.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::num::NonZeroU32;
use std::path::Path;

use crate::domain::RenditionFormat;

use super::metadata::{ExtractedMetadata, MetadataError, parse_xmp_bytes};

pub const MAX_IMAGE_HEADER_BYTES: usize = 256 * 1024;
const MAX_JPEG_SEGMENTS: usize = 128;
const MAX_PNG_CHUNKS: usize = 128;
const MAX_IFD_DEPTH: usize = 4;
const MAX_IFD_ENTRIES: usize = 256;
const MAX_IPTC_DATASETS: usize = 256;

#[derive(Debug, Clone, Default)]
pub struct ImageProbe {
    pub width: Option<NonZeroU32>,
    pub height: Option<NonZeroU32>,
    pub metadata: ExtractedMetadata,
    pub warnings: Vec<String>,
}

/// Probe image dimensions and (optionally) embedded EXIF/IPTC/XMP metadata from a bounded
/// header prefix without decoding full pixel buffers.
pub fn probe_image_file(
    path: &Path,
    format: RenditionFormat,
    extract_embedded_metadata: bool,
) -> ImageProbe {
    let mut probe = ImageProbe::default();
    let Ok(file) = File::open(path) else {
        return probe;
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_IMAGE_HEADER_BYTES as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return probe;
    }

    match format {
        RenditionFormat::Png => probe_png(&buf, extract_embedded_metadata, &mut probe),
        RenditionFormat::Jpg => probe_jpeg(&buf, extract_embedded_metadata, &mut probe),
        RenditionFormat::Tiff => probe_tiff(&buf, extract_embedded_metadata, &mut probe),
        RenditionFormat::Webp => probe_webp(&buf, extract_embedded_metadata, &mut probe),
        RenditionFormat::Gif => probe_gif(&buf, &mut probe),
        RenditionFormat::Bmp => probe_bmp(&buf, &mut probe),
        RenditionFormat::Psd => probe_psd(&buf, &mut probe),
        _ => {}
    }
    probe
}

fn probe_png(buf: &[u8], extract_meta: bool, probe: &mut ImageProbe) {
    if buf.len() < 24 || &buf[..8] != b"\x89PNG\r\n\x1a\n" {
        return;
    }
    let mut offset = 8_usize;
    let mut chunks = 0_usize;
    while offset + 12 <= buf.len() && chunks < MAX_PNG_CHUNKS {
        chunks += 1;
        let len = u32::from_be_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        let chunk_type = &buf[offset + 4..offset + 8];
        let data_start = offset + 8;
        let Some(data_end) = data_start.checked_add(len) else {
            break;
        };
        if data_end > buf.len() {
            break;
        }
        let data = &buf[data_start..data_end];
        if chunk_type == b"IHDR" && data.len() >= 8 {
            let w = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
            let h = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
            probe.width = NonZeroU32::new(w);
            probe.height = NonZeroU32::new(h);
        } else if extract_meta && chunk_type == b"iTXt" {
            if let Some(null_pos) = data.iter().position(|b| *b == 0)
                && &data[..null_pos] == b"XML:com.adobe.xmp"
            {
                // iTXt format: keyword\0 compression_flag compression_method lang\0 translated\0 text
                if let Some(after_flags) = data.get(null_pos + 3..)
                    && let Some(lang_end) = after_flags.iter().position(|b| *b == 0)
                    && let Some(after_lang) = after_flags.get(lang_end + 1..)
                    && let Some(trans_end) = after_lang.iter().position(|b| *b == 0)
                    && let Some(xmp_bytes) = after_lang.get(trans_end + 1..)
                {
                    match parse_xmp_bytes(xmp_bytes) {
                        Ok(meta) => probe.metadata.merge_from(meta),
                        Err(err) => probe.warnings.push(format!("embedded PNG XMP: {err}")),
                    }
                }
            }
        } else if extract_meta && chunk_type == b"eXIf" {
            if let Err(err) = parse_tiff_exif(data, &mut probe.metadata, &mut None, &mut None) {
                probe.warnings.push(format!("embedded PNG EXIF: {err}"));
            }
        } else if extract_meta && chunk_type == b"tEXt" {
            if let Some(null_pos) = data.iter().position(|b| *b == 0)
                && let (Ok(key), Ok(val)) = (
                    std::str::from_utf8(&data[..null_pos]),
                    std::str::from_utf8(&data[null_pos + 1..]),
                )
            {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    if key.eq_ignore_ascii_case("Title") && probe.metadata.title.is_none() {
                        probe.metadata.title = Some(trimmed.to_owned());
                    } else if (key.eq_ignore_ascii_case("Description")
                        || key.eq_ignore_ascii_case("Comment"))
                        && probe.metadata.description.is_none()
                    {
                        probe.metadata.description = Some(trimmed.to_owned());
                    }
                }
            }
        } else if chunk_type == b"IEND" {
            break;
        }
        let Some(next) = data_end.checked_add(4) else {
            break;
        };
        offset = next;
    }
}

fn probe_jpeg(buf: &[u8], extract_meta: bool, probe: &mut ImageProbe) {
    if buf.len() < 4 || buf[0] != 0xFF || buf[1] != 0xD8 {
        return;
    }
    let mut offset = 2_usize;
    let mut segments = 0_usize;
    while offset + 2 <= buf.len() && segments < MAX_JPEG_SEGMENTS {
        while offset < buf.len() && buf[offset] != 0xFF {
            offset += 1;
        }
        while offset < buf.len() && buf[offset] == 0xFF {
            offset += 1;
        }
        if offset >= buf.len() {
            break;
        }
        let marker = buf[offset];
        offset += 1;
        // EOI or SOS terminates metadata scanning.
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        // Standalone markers without length
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if offset + 2 > buf.len() {
            if extract_meta {
                probe
                    .warnings
                    .push("corrupt JPEG: truncated segment length".to_owned());
            }
            break;
        }
        let seg_len = u16::from_be_bytes([buf[offset], buf[offset + 1]]) as usize;
        if seg_len < 2 {
            if extract_meta {
                probe
                    .warnings
                    .push("corrupt JPEG: invalid segment length < 2".to_owned());
            }
            break;
        }
        let payload_start = offset + 2;
        let Some(payload_end) = offset.checked_add(seg_len) else {
            break;
        };
        if payload_end > buf.len() {
            if extract_meta && (marker == 0xE1 || marker == 0xED) {
                probe
                    .warnings
                    .push("corrupt JPEG: truncated APP metadata segment".to_owned());
            }
            break;
        }
        let payload = &buf[payload_start..payload_end];
        segments += 1;

        // SOF0..SOF3 dimensions
        if matches!(marker, 0xC0..=0xC3) && payload.len() >= 5 {
            let h = u16::from_be_bytes([payload[1], payload[2]]) as u32;
            let w = u16::from_be_bytes([payload[3], payload[4]]) as u32;
            probe.width = NonZeroU32::new(w);
            probe.height = NonZeroU32::new(h);
        } else if extract_meta && marker == 0xE1 {
            const XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
            const EXIF_PREFIX: &[u8] = b"Exif\0\0";
            if let Some(xmp) = payload.strip_prefix(XMP_PREFIX) {
                match parse_xmp_bytes(xmp) {
                    Ok(meta) => probe.metadata.merge_from(meta),
                    Err(err) => probe.warnings.push(format!("embedded JPEG XMP: {err}")),
                }
            } else if let Some(exif) = payload.strip_prefix(EXIF_PREFIX) {
                let mut w = None;
                let mut h = None;
                if let Err(err) = parse_tiff_exif(exif, &mut probe.metadata, &mut w, &mut h) {
                    probe.warnings.push(format!("embedded JPEG EXIF: {err}"));
                }
                if probe.width.is_none() {
                    probe.width = w;
                }
                if probe.height.is_none() {
                    probe.height = h;
                }
            }
        } else if extract_meta
            && marker == 0xED
            && let Some(ps) = payload.strip_prefix(b"Photoshop 3.0\0")
            && let Err(err) = parse_photoshop_8bim_iptc(ps, &mut probe.metadata)
        {
            probe.warnings.push(format!("embedded JPEG IPTC: {err}"));
        }

        offset = payload_end;
    }
}

fn probe_tiff(buf: &[u8], extract_meta: bool, probe: &mut ImageProbe) {
    let mut meta = ExtractedMetadata::default();
    let mut w = None;
    let mut h = None;
    match parse_tiff_exif(buf, &mut meta, &mut w, &mut h) {
        Ok(()) => {
            probe.width = w;
            probe.height = h;
            if extract_meta {
                probe.metadata.merge_from(meta);
            }
        }
        Err(err) => {
            if extract_meta {
                probe.warnings.push(format!("TIFF/EXIF: {err}"));
            }
        }
    }
}

fn probe_webp(buf: &[u8], extract_meta: bool, probe: &mut ImageProbe) {
    if buf.len() < 16 || &buf[..4] != b"RIFF" || &buf[8..12] != b"WEBP" {
        return;
    }
    let mut offset = 12_usize;
    let mut chunks = 0_usize;
    while offset + 8 <= buf.len() && chunks < MAX_PNG_CHUNKS {
        chunks += 1;
        let fourcc = &buf[offset..offset + 4];
        let size = u32::from_le_bytes([
            buf[offset + 4],
            buf[offset + 5],
            buf[offset + 6],
            buf[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        let Some(data_end) = data_start.checked_add(size) else {
            break;
        };
        if data_end > buf.len() {
            break;
        }
        let data = &buf[data_start..data_end];
        if fourcc == b"VP8X" && data.len() >= 10 {
            let w =
                1 + (u32::from(data[4]) | (u32::from(data[5]) << 8) | (u32::from(data[6]) << 16));
            let h =
                1 + (u32::from(data[7]) | (u32::from(data[8]) << 8) | (u32::from(data[9]) << 16));
            probe.width = NonZeroU32::new(w);
            probe.height = NonZeroU32::new(h);
        } else if fourcc == b"VP8 " && data.len() >= 10 && &data[3..6] == b"\x9d\x01\x2a" {
            let w = u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3FFF);
            probe.width = NonZeroU32::new(w);
            probe.height = NonZeroU32::new(h);
        } else if fourcc == b"VP8L" && data.len() >= 5 && data[0] == 0x2F {
            let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            probe.width = NonZeroU32::new(w);
            probe.height = NonZeroU32::new(h);
        } else if extract_meta && fourcc == b"XMP " {
            match parse_xmp_bytes(data) {
                Ok(meta) => probe.metadata.merge_from(meta),
                Err(err) => probe.warnings.push(format!("embedded WebP XMP: {err}")),
            }
        } else if extract_meta && fourcc == b"EXIF" {
            let tiff_slice = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
            if let Err(err) = parse_tiff_exif(tiff_slice, &mut probe.metadata, &mut None, &mut None)
            {
                probe.warnings.push(format!("embedded WebP EXIF: {err}"));
            }
        }
        let padded = size + (size & 1);
        let Some(next) = data_start.checked_add(padded) else {
            break;
        };
        offset = next;
    }
}

fn probe_gif(buf: &[u8], probe: &mut ImageProbe) {
    if buf.len() >= 10 && (&buf[..6] == b"GIF87a" || &buf[..6] == b"GIF89a") {
        probe.width = NonZeroU32::new(u32::from(u16::from_le_bytes([buf[6], buf[7]])));
        probe.height = NonZeroU32::new(u32::from(u16::from_le_bytes([buf[8], buf[9]])));
    }
}

fn probe_bmp(buf: &[u8], probe: &mut ImageProbe) {
    if buf.len() >= 26 && &buf[..2] == b"BM" {
        let w = i32::from_le_bytes([buf[18], buf[19], buf[20], buf[21]]).unsigned_abs();
        let h = i32::from_le_bytes([buf[22], buf[23], buf[24], buf[25]]).unsigned_abs();
        probe.width = NonZeroU32::new(w);
        probe.height = NonZeroU32::new(h);
    }
}

fn probe_psd(buf: &[u8], probe: &mut ImageProbe) {
    if buf.len() >= 22 && &buf[..4] == b"8BPS" {
        let h = u32::from_be_bytes([buf[14], buf[15], buf[16], buf[17]]);
        let w = u32::from_be_bytes([buf[18], buf[19], buf[20], buf[21]]);
        probe.width = NonZeroU32::new(w);
        probe.height = NonZeroU32::new(h);
    }
}

fn parse_tiff_exif(
    buf: &[u8],
    out: &mut ExtractedMetadata,
    width: &mut Option<NonZeroU32>,
    height: &mut Option<NonZeroU32>,
) -> Result<(), MetadataError> {
    if buf.len() < 8 {
        return Err(MetadataError::CorruptExif(
            "truncated TIFF/EXIF header (< 8 bytes)".to_owned(),
        ));
    }
    let little_endian = match &buf[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => {
            return Err(MetadataError::CorruptExif(
                "invalid TIFF byte-order mark".to_owned(),
            ));
        }
    };
    let magic = read_u16(buf, 2, little_endian)?;
    if magic != 42 {
        return Err(MetadataError::CorruptExif(format!(
            "invalid TIFF magic {magic}"
        )));
    }
    let first_ifd = read_u32(buf, 4, little_endian)? as usize;
    let mut visited = HashSet::new();
    let mut ifd_offset = first_ifd;
    let mut depth = 0_usize;

    while ifd_offset != 0 {
        if depth >= MAX_IFD_DEPTH {
            return Err(MetadataError::CorruptExif(
                "EXIF IFD chain exceeds depth limit".to_owned(),
            ));
        }
        if !visited.insert(ifd_offset) {
            return Err(MetadataError::CorruptExif(format!(
                "cyclic EXIF IFD offset {ifd_offset}"
            )));
        }
        if ifd_offset + 2 > buf.len() {
            return Err(MetadataError::CorruptExif(format!(
                "IFD offset {ifd_offset} out of bounds"
            )));
        }
        let count = read_u16(buf, ifd_offset, little_endian)? as usize;
        if count > MAX_IFD_ENTRIES {
            return Err(MetadataError::CorruptExif(format!(
                "IFD entry count {count} exceeds limit {MAX_IFD_ENTRIES}"
            )));
        }
        let entries_start = ifd_offset + 2;
        let Some(entries_end) = entries_start.checked_add(count.saturating_mul(12)) else {
            return Err(MetadataError::CorruptExif(
                "IFD entry table overflow".to_owned(),
            ));
        };
        if entries_end + 4 > buf.len() {
            return Err(MetadataError::CorruptExif(
                "truncated IFD entry table".to_owned(),
            ));
        }

        for i in 0..count {
            let entry_off = entries_start + i * 12;
            let tag = read_u16(buf, entry_off, little_endian)?;
            let field_type = read_u16(buf, entry_off + 2, little_endian)?;
            let value_count = read_u32(buf, entry_off + 4, little_endian)? as usize;
            let elem_size: usize = match field_type {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => continue,
            };
            let Some(byte_len) = value_count.checked_mul(elem_size) else {
                return Err(MetadataError::CorruptExif(format!(
                    "tag 0x{tag:04X} length overflow"
                )));
            };
            let value_bytes = if byte_len <= 4 {
                &buf[entry_off + 8..entry_off + 8 + byte_len]
            } else {
                let data_off = read_u32(buf, entry_off + 8, little_endian)? as usize;
                let Some(data_end) = data_off.checked_add(byte_len) else {
                    return Err(MetadataError::CorruptExif(format!(
                        "tag 0x{tag:04X} offset overflow"
                    )));
                };
                if data_end > buf.len() {
                    return Err(MetadataError::CorruptExif(format!(
                        "tag 0x{tag:04X} value out of bounds ({data_off}..{data_end} > {})",
                        buf.len()
                    )));
                }
                &buf[data_off..data_end]
            };

            match tag {
                0x0100 => {
                    if let Some(v) = read_scalar_u32(value_bytes, field_type, little_endian) {
                        *width = NonZeroU32::new(v);
                    }
                }
                0x0101 => {
                    if let Some(v) = read_scalar_u32(value_bytes, field_type, little_endian) {
                        *height = NonZeroU32::new(v);
                    }
                }
                0x010E => {
                    if let Some(s) = decode_ascii_trimmed(value_bytes)
                        && out.description.is_none()
                    {
                        out.description = Some(s);
                    }
                }
                0x02BC => {
                    let meta = parse_xmp_bytes(value_bytes)?;
                    out.merge_from(meta);
                }
                0x83BB => {
                    parse_iptc_iim(value_bytes, out)?;
                }
                0x4746 => {
                    if let Some(v) = read_scalar_u32(value_bytes, field_type, little_endian)
                        && out.rating.is_none()
                    {
                        out.rating = Some(f64::from(v));
                    }
                }
                0x9C9B => {
                    if let Some(s) = decode_utf16le_trimmed(value_bytes)
                        && out.title.is_none()
                    {
                        out.title = Some(s);
                    }
                }
                0x9C9E => {
                    if let Some(s) = decode_utf16le_trimmed(value_bytes) {
                        for kw in s.split(';').map(str::trim).filter(|k| !k.is_empty()) {
                            if !out.subjects.iter().any(|existing| existing == kw) {
                                out.subjects.push(kw.to_owned());
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        ifd_offset = read_u32(buf, entries_end, little_endian)? as usize;
        depth += 1;
    }
    Ok(())
}

fn parse_photoshop_8bim_iptc(buf: &[u8], out: &mut ExtractedMetadata) -> Result<(), MetadataError> {
    let mut offset = 0_usize;
    let mut blocks = 0_usize;
    while offset + 12 <= buf.len() && blocks < MAX_IPTC_DATASETS {
        blocks += 1;
        if &buf[offset..offset + 4] != b"8BIM" {
            break;
        }
        let resource_id = u16::from_be_bytes([buf[offset + 4], buf[offset + 5]]);
        let name_len = buf[offset + 6] as usize;
        let name_padded = (name_len + 1) + ((name_len + 1) & 1);
        let size_off = offset + 6 + name_padded;
        if size_off + 4 > buf.len() {
            return Err(MetadataError::CorruptExif(
                "truncated 8BIM resource block".to_owned(),
            ));
        }
        let data_size = u32::from_be_bytes([
            buf[size_off],
            buf[size_off + 1],
            buf[size_off + 2],
            buf[size_off + 3],
        ]) as usize;
        let data_start = size_off + 4;
        let Some(data_end) = data_start.checked_add(data_size) else {
            return Err(MetadataError::CorruptExif("8BIM size overflow".to_owned()));
        };
        if data_end > buf.len() {
            return Err(MetadataError::CorruptExif(
                "8BIM resource block out of bounds".to_owned(),
            ));
        }
        if resource_id == 0x0404 {
            parse_iptc_iim(&buf[data_start..data_end], out)?;
        }
        let padded = data_size + (data_size & 1);
        let Some(next) = data_start.checked_add(padded) else {
            break;
        };
        offset = next;
    }
    Ok(())
}

fn parse_iptc_iim(buf: &[u8], out: &mut ExtractedMetadata) -> Result<(), MetadataError> {
    let mut offset = 0_usize;
    let mut records = 0_usize;
    while offset + 5 <= buf.len() && records < MAX_IPTC_DATASETS {
        if buf[offset] != 0x1C {
            break;
        }
        records += 1;
        let record_num = buf[offset + 1];
        let dataset_num = buf[offset + 2];
        let size = u16::from_be_bytes([buf[offset + 3], buf[offset + 4]]) as usize;
        if size & 0x8000 != 0 {
            return Err(MetadataError::CorruptExif(
                "extended IPTC dataset sizes are unsupported".to_owned(),
            ));
        }
        let data_start = offset + 5;
        let Some(data_end) = data_start.checked_add(size) else {
            return Err(MetadataError::CorruptExif(
                "IPTC dataset overflow".to_owned(),
            ));
        };
        if data_end > buf.len() {
            return Err(MetadataError::CorruptExif(
                "truncated IPTC dataset".to_owned(),
            ));
        }
        if record_num == 2
            && let Ok(text) = std::str::from_utf8(&buf[data_start..data_end])
        {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                match dataset_num {
                    5 => {
                        if out.title.is_none() {
                            out.title = Some(trimmed.to_owned());
                        }
                    }
                    25 => {
                        if !out.subjects.iter().any(|existing| existing == trimmed) {
                            out.subjects.push(trimmed.to_owned());
                        }
                    }
                    120 if out.description.is_none() => {
                        out.description = Some(trimmed.to_owned());
                    }
                    _ => {}
                }
            }
        }
        offset = data_end;
    }
    Ok(())
}

fn read_u16(buf: &[u8], off: usize, le: bool) -> Result<u16, MetadataError> {
    let bytes: [u8; 2] = buf
        .get(off..off + 2)
        .ok_or_else(|| MetadataError::CorruptExif("unexpected EOF reading u16".to_owned()))?
        .try_into()
        .map_err(|_| MetadataError::CorruptExif("invalid u16 slice".to_owned()))?;
    Ok(if le {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    })
}

fn read_u32(buf: &[u8], off: usize, le: bool) -> Result<u32, MetadataError> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .ok_or_else(|| MetadataError::CorruptExif("unexpected EOF reading u32".to_owned()))?
        .try_into()
        .map_err(|_| MetadataError::CorruptExif("invalid u32 slice".to_owned()))?;
    Ok(if le {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

fn read_scalar_u32(bytes: &[u8], field_type: u16, le: bool) -> Option<u32> {
    match field_type {
        3 if bytes.len() >= 2 => {
            let b = [bytes[0], bytes[1]];
            Some(u32::from(if le {
                u16::from_le_bytes(b)
            } else {
                u16::from_be_bytes(b)
            }))
        }
        4 if bytes.len() >= 4 => {
            let b = [bytes[0], bytes[1], bytes[2], bytes[3]];
            Some(if le {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            })
        }
        _ => None,
    }
}

fn decode_ascii_trimmed(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let text = std::str::from_utf8(&bytes[..end]).ok()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn decode_utf16le_trimmed(bytes: &[u8]) -> Option<String> {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .take_while(|u| *u != 0)
        .collect();
    let decoded = String::from_utf16(&units).ok()?;
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}
