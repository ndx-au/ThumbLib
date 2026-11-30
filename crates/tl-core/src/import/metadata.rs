//! Bounded, panic-free legacy XMP XML parser (Adobe Bridge/Lightroom, Darktable, DigiKam).

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use thiserror::Error;

pub const MAX_XMP_BYTES: usize = 1024 * 1024;
pub const MAX_XML_DEPTH: usize = 64;
pub const MAX_XML_NODES: usize = 16_384;

#[derive(Debug, Error)]
pub enum MetadataError {
    #[error("XMP input exceeds the {MAX_XMP_BYTES}-byte limit")]
    XmpTooLarge,
    #[error("XMP XML exceeds the maximum nesting depth of {MAX_XML_DEPTH}")]
    XmlTooDeep,
    #[error("XMP XML exceeds the maximum element count of {MAX_XML_NODES}")]
    XmlTooManyNodes,
    #[error("XMP XML forbids DTD declarations and custom entity expansion")]
    XmlEntityForbidden,
    #[error("malformed or truncated XMP XML: {0}")]
    MalformedXml(String),
    #[error("corrupt EXIF/IPTC header: {0}")]
    CorruptExif(String),
    #[error("I/O error reading metadata: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtractedMetadata {
    pub title: Option<String>,
    pub description: Option<String>,
    pub label: Option<String>,
    pub rating: Option<f64>,
    pub subjects: Vec<String>,
    pub hierarchical_subjects: Vec<String>,
}

impl ExtractedMetadata {
    pub fn merge_from(&mut self, other: ExtractedMetadata) {
        if self.title.is_none() {
            self.title = other.title;
        }
        if self.description.is_none() {
            self.description = other.description;
        }
        if self.label.is_none() {
            self.label = other.label;
        }
        if self.rating.is_none() {
            self.rating = other.rating;
        }
        for s in other.subjects {
            if !self.subjects.contains(&s) {
                self.subjects.push(s);
            }
        }
        for s in other.hierarchical_subjects {
            if !self.hierarchical_subjects.contains(&s) {
                self.hierarchical_subjects.push(s);
            }
        }
    }
}

/// Read and parse a companion `.xmp` file under strict size, depth, node, and entity budgets.
pub fn parse_xmp_file(path: &Path) -> Result<ExtractedMetadata, MetadataError> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(MetadataError::MalformedXml(
            "XMP path is not a regular file".to_owned(),
        ));
    }
    if meta.len() > MAX_XMP_BYTES as u64 {
        return Err(MetadataError::XmpTooLarge);
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_XMP_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    parse_xmp_bytes(&bytes)
}

/// Parse an XMP XML byte slice under strict size, depth, node, and entity budgets.
pub fn parse_xmp_bytes(bytes: &[u8]) -> Result<ExtractedMetadata, MetadataError> {
    if bytes.len() > MAX_XMP_BYTES {
        return Err(MetadataError::XmpTooLarge);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|err| MetadataError::MalformedXml(format!("invalid UTF-8: {err}")))?;
    let trimmed = text.trim_start_matches('\u{feff}');

    // Reject any DTD or entity declarations upfront (immune to billion-laughs XML bombs).
    let upper = trimmed.to_ascii_uppercase();
    if upper.contains("<!DOCTYPE") || upper.contains("<!ENTITY") {
        return Err(MetadataError::XmlEntityForbidden);
    }

    let mut out = ExtractedMetadata::default();
    let mut stack: Vec<String> = Vec::new();
    let mut nodes: usize = 0;
    let mut cursor = 0_usize;
    let bytes_ref = trimmed.as_bytes();
    let len = bytes_ref.len();
    let mut text_buf = String::new();
    let mut saw_root_element = false;

    while cursor < len {
        let Some(lt_rel) = trimmed[cursor..].find('<') else {
            let tail = &trimmed[cursor..];
            if !stack.is_empty() {
                text_buf.push_str(&unescape_xml(tail)?);
            } else if !tail.trim().is_empty() {
                return Err(MetadataError::MalformedXml(
                    "unexpected trailing text outside XML root".to_owned(),
                ));
            }
            break;
        };

        if lt_rel > 0 {
            let segment = &trimmed[cursor..cursor + lt_rel];
            if !stack.is_empty() {
                text_buf.push_str(&unescape_xml(segment)?);
            } else if !segment.trim().is_empty() {
                return Err(MetadataError::MalformedXml(
                    "unexpected character data outside XML root".to_owned(),
                ));
            }
        }
        cursor += lt_rel;

        if trimmed[cursor..].starts_with("<!--") {
            let Some(end_rel) = trimmed[cursor + 4..].find("-->") else {
                return Err(MetadataError::MalformedXml(
                    "unclosed XML comment".to_owned(),
                ));
            };
            cursor += 4 + end_rel + 3;
            continue;
        }
        if trimmed[cursor..].starts_with("<?") {
            let Some(end_rel) = trimmed[cursor + 2..].find("?>") else {
                return Err(MetadataError::MalformedXml(
                    "unclosed processing instruction".to_owned(),
                ));
            };
            cursor += 2 + end_rel + 2;
            continue;
        }
        if trimmed[cursor..].starts_with("<![CDATA[") {
            let Some(end_rel) = trimmed[cursor + 9..].find("]]>") else {
                return Err(MetadataError::MalformedXml(
                    "unclosed CDATA section".to_owned(),
                ));
            };
            if !stack.is_empty() {
                text_buf.push_str(&trimmed[cursor + 9..cursor + 9 + end_rel]);
            }
            cursor += 9 + end_rel + 3;
            continue;
        }
        if trimmed[cursor..].starts_with("<!") {
            return Err(MetadataError::XmlEntityForbidden);
        }

        let Some(gt_rel) = find_tag_end(&trimmed[cursor..]) else {
            return Err(MetadataError::MalformedXml(
                "truncated XML tag (missing '>')".to_owned(),
            ));
        };
        let tag_inner = trimmed[cursor + 1..cursor + gt_rel].trim();
        cursor += gt_rel + 1;

        if tag_inner.is_empty() {
            return Err(MetadataError::MalformedXml("empty XML tag".to_owned()));
        }

        if let Some(close_name) = tag_inner.strip_prefix('/') {
            let close_name = close_name.trim();
            let Some(open_name) = stack.pop() else {
                return Err(MetadataError::MalformedXml(format!(
                    "unexpected closing tag </{close_name}>"
                )));
            };
            if open_name != close_name {
                return Err(MetadataError::MalformedXml(format!(
                    "mismatched closing tag </{close_name}> for <{open_name}>"
                )));
            }
            record_element_text(&stack, &open_name, &text_buf, &mut out);
            text_buf.clear();
            continue;
        }

        let (self_closing, content) = match tag_inner.strip_suffix('/') {
            Some(stripped) => (true, stripped.trim()),
            None => (false, tag_inner),
        };
        let (tag_name, attrs) = parse_tag_name_and_attrs(content)?;
        nodes += 1;
        if nodes > MAX_XML_NODES {
            return Err(MetadataError::XmlTooManyNodes);
        }
        saw_root_element = true;

        // Inspect rdf:Description attributes (Adobe/Darktable/DigiKam frequently store
        // xmp:Label and xmp:Rating as attributes on rdf:Description).
        if is_local_name(tag_name, "Description") {
            for (attr_name, attr_val) in &attrs {
                let decoded = unescape_xml(attr_val)?;
                apply_attribute(attr_name, &decoded, &mut out);
            }
        }

        if !self_closing {
            if stack.len() + 1 > MAX_XML_DEPTH {
                return Err(MetadataError::XmlTooDeep);
            }
            stack.push(tag_name.to_owned());
            text_buf.clear();
        }
    }

    if !saw_root_element {
        return Err(MetadataError::MalformedXml(
            "empty XMP document (no XML elements found)".to_owned(),
        ));
    }
    if !stack.is_empty() {
        return Err(MetadataError::MalformedXml(format!(
            "truncated XMP document: unclosed tag <{}>",
            stack[stack.len() - 1]
        )));
    }

    Ok(out)
}

fn find_tag_end(slice: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in slice.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

type ParsedTag<'a> = (&'a str, Vec<(&'a str, &'a str)>);

fn parse_tag_name_and_attrs(content: &str) -> Result<ParsedTag<'_>, MetadataError> {
    let bytes = content.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let name = &content[..idx];
    if name.is_empty() {
        return Err(MetadataError::MalformedXml("missing tag name".to_owned()));
    }
    let mut attrs = Vec::new();
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }
        let key_start = idx;
        while idx < bytes.len() && bytes[idx] != b'=' && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        let key = &content[key_start..idx];
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || bytes[idx] != b'=' {
            return Err(MetadataError::MalformedXml(format!(
                "expected '=' after attribute {key:?}"
            )));
        }
        idx += 1;
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || (bytes[idx] != b'"' && bytes[idx] != b'\'') {
            return Err(MetadataError::MalformedXml(format!(
                "unquoted attribute value for {key:?}"
            )));
        }
        let quote = bytes[idx];
        idx += 1;
        let val_start = idx;
        while idx < bytes.len() && bytes[idx] != quote {
            idx += 1;
        }
        if idx >= bytes.len() {
            return Err(MetadataError::MalformedXml(format!(
                "unclosed attribute value for {key:?}"
            )));
        }
        let val = &content[val_start..idx];
        idx += 1;
        attrs.push((key, val));
    }
    Ok((name, attrs))
}

fn apply_attribute(attr_name: &str, value: &str, out: &mut ExtractedMetadata) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return;
    }
    if attr_name.eq_ignore_ascii_case("xmp:Label") || is_local_name(attr_name, "Label") {
        if out.label.is_none() {
            out.label = Some(trimmed.to_owned());
        }
    } else if (attr_name.eq_ignore_ascii_case("xmp:Rating") || is_local_name(attr_name, "Rating"))
        && out.rating.is_none()
        && let Ok(num) = trimmed.parse::<f64>()
        && num.is_finite()
    {
        out.rating = Some(num);
    }
}

fn record_element_text(
    ancestors: &[String],
    element: &str,
    raw_text: &str,
    out: &mut ExtractedMetadata,
) {
    let value = raw_text.trim();
    if value.is_empty() {
        return;
    }

    if is_local_name(element, "Label") && out.label.is_none() {
        out.label = Some(value.to_owned());
        return;
    }
    if is_local_name(element, "Rating")
        && out.rating.is_none()
        && let Ok(num) = value.parse::<f64>()
        && num.is_finite()
    {
        out.rating = Some(num);
        return;
    }

    // Check direct element or <rdf:li> nested inside a container element.
    let container = if is_local_name(element, "li") {
        ancestors
            .iter()
            .rev()
            .find(|name| {
                !is_local_name(name, "Bag")
                    && !is_local_name(name, "Seq")
                    && !is_local_name(name, "Alt")
            })
            .map(String::as_str)
    } else {
        Some(element)
    };

    let Some(target) = container else {
        return;
    };

    if is_local_name(target, "subject") {
        if !out.subjects.iter().any(|existing| existing == value) {
            out.subjects.push(value.to_owned());
        }
    } else if is_local_name(target, "hierarchicalSubject") || is_local_name(target, "TagsList") {
        if !out
            .hierarchical_subjects
            .iter()
            .any(|existing| existing == value)
        {
            out.hierarchical_subjects.push(value.to_owned());
        }
    } else if is_local_name(target, "title") {
        if out.title.is_none() {
            out.title = Some(value.to_owned());
        }
    } else if is_local_name(target, "description") && out.description.is_none() {
        out.description = Some(value.to_owned());
    }
}

fn is_local_name(qualified: &str, expected: &str) -> bool {
    let local = qualified
        .rsplit_once(':')
        .map_or(qualified, |(_, tail)| tail);
    local.eq_ignore_ascii_case(expected)
}

fn unescape_xml(input: &str) -> Result<String, MetadataError> {
    if !input.contains('&') {
        return Ok(input.to_owned());
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            return Err(MetadataError::MalformedXml(
                "unterminated XML entity reference".to_owned(),
            ));
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            num if num.starts_with("#x") || num.starts_with("#X") => {
                let code = u32::from_str_radix(&num[2..], 16).map_err(|_| {
                    MetadataError::MalformedXml(format!("invalid hex char entity &{num};"))
                })?;
                let ch = char::from_u32(code).ok_or_else(|| {
                    MetadataError::MalformedXml(format!("invalid Unicode scalar &{num};"))
                })?;
                out.push(ch);
            }
            num if num.starts_with('#') => {
                let code: u32 = num[1..].parse().map_err(|_| {
                    MetadataError::MalformedXml(format!("invalid decimal char entity &{num};"))
                })?;
                let ch = char::from_u32(code).ok_or_else(|| {
                    MetadataError::MalformedXml(format!("invalid Unicode scalar &{num};"))
                })?;
                out.push(ch);
            }
            _ => return Err(MetadataError::XmlEntityForbidden),
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}
