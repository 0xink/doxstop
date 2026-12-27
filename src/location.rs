//! Does a photo or video say where it was taken? Only presence matters; coordinates are never read out.

use exif::{In, Tag};
use regex::bytes::Regex;
use std::io::Cursor;
use std::sync::LazyLock;

/// In two parts, so this file does not contain the name it looks for.
const XMP_LATITUDE: &str = concat!("exif:GPS", "Latitude");
/// The field as an attribute or as an element, with a number in it.
static XMP_COORDINATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r#"{XMP_LATITUDE}\s*(?:=\s*["']|>)\s*[0-9]"#)).unwrap());

pub fn has_location(data: &[u8]) -> bool {
    image_gps(data) || video_location(data, 0) || matroska_location(data) || xmp_location(data)
}

/// Photo and video formats, by their first bytes.
pub fn is_media(data: &[u8]) -> bool {
    const STARTS: [&[u8]; 7] = [
        b"\xff\xd8\xff",      // JPEG
        b"\x89PNG\r\n\x1a\n", // PNG
        b"GIF8",              // GIF
        b"II*\0",             // TIFF, and many raw photos
        b"MM\0*",
        b"\x1a\x45\xdf\xa3", // MKV and WebM
        b"\0\0\0\x0cJXL ",   // JPEG XL
    ];
    let webp = data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP");
    // HEIC, AVIF, MP4 and MOV
    let boxes = data.get(4..8) == Some(b"ftyp");
    webp || boxes || STARTS.iter().any(|start| data.starts_with(start))
}

/// XMP is a block of XML that photo software adds to a file or saves next to it. Text that only talks about
/// the GPS field is common, so outside a photo it takes real XMP with a number in it.
fn xmp_location(data: &[u8]) -> bool {
    let may_embed = is_media(data) || [&b"%PDF"[..], b"%!PS", b"8BPS"].iter().any(|start| data.starts_with(start));
    if may_embed {
        return contains(data, XMP_LATITUDE.as_bytes());
    }
    let text = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data).trim_ascii_start();
    let is_xmp = text.starts_with(b"<") && (contains(text, b"<x:xmpmeta") || contains(text, b"<rdf:RDF"));
    is_xmp && XMP_COORDINATE.is_match(text)
}

fn contains(data: &[u8], needle: &[u8]) -> bool {
    data.windows(needle.len()).any(|w| w == needle)
}

/// EXIF GPS in JPEG, PNG, HEIC, WebP and TIFF.
fn image_gps(data: &[u8]) -> bool {
    exif::Reader::new()
        .read_from_container(&mut Cursor::new(data))
        .is_ok_and(|e| [Tag::GPSLatitude, Tag::GPSLongitude].iter().any(|&t| e.get_field(t, In::PRIMARY).is_some()))
}

/// MKV and WebM keep it as a tag named LOCATION.
fn matroska_location(data: &[u8]) -> bool {
    data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) && contains(data, b"LOCATION")
}

/// MP4 and MOV are trees of boxes: 4 bytes of size, 4 of type. Location lives under `moov`.
fn video_location(data: &[u8], depth: u8) -> bool {
    if depth == 0 && data.get(4..8) != Some(b"ftyp") {
        return false;
    }
    if depth == 0 && contains(data, b"com.apple.quicktime.location.ISO6709") {
        return true;
    }
    let mut rest = data;
    while rest.len() >= 8 {
        let kind = &rest[4..8];
        let (header, size) = match u32::from_be_bytes(rest[..4].try_into().unwrap()) {
            1 if rest.len() >= 16 => (16, u64::from_be_bytes(rest[8..16].try_into().unwrap())),
            0 => (8, rest.len() as u64),
            n => (8, u64::from(n)),
        };
        if size < header || size > rest.len() as u64 {
            return false;
        }
        if kind == b"\xa9xyz" || kind == b"loci" {
            return true;
        }
        if depth < 8
            && [&b"moov"[..], b"udta", b"trak"].contains(&kind)
            && video_location(&rest[header as usize..size as usize], depth + 1)
        {
            return true;
        }
        rest = &rest[size as usize..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
    }

    #[test]
    fn finds_a_location_box_in_mp4() {
        let video = |extra: &[u8]| [boxed(b"ftyp", b"isom"), boxed(b"moov", &boxed(b"udta", extra))].concat();
        assert!(has_location(&video(&boxed(b"loci", b"fake"))));
        assert!(!has_location(&video(&boxed(b"name", b"clip"))));
    }

    #[test]
    fn xmp_counts_in_photos_and_xmp_files_but_not_in_text_about_it() {
        let attribute = format!("{XMP_LATITUDE}=\"51,30.5N\"");
        let element = format!("<{XMP_LATITUDE}>51,30.5N</{XMP_LATITUDE}>");
        let packet = |field: &str| format!("<x:xmpmeta><rdf:RDF {field}/></x:xmpmeta>");
        let jpeg = [b"\xff\xd8\xff\xe1", packet(&attribute).as_bytes()].concat();
        assert!(has_location(&jpeg));
        assert!(has_location(packet(&attribute).as_bytes()));
        assert!(has_location(format!("\u{feff}<?xml version='1.0'?>\n{}", packet(&element)).as_bytes()));

        assert!(!has_location(format!("Remove `{attribute}` from the file.").as_bytes()));
        assert!(!has_location(format!("if name == '{XMP_LATITUDE}': drop(name)").as_bytes()));
        assert!(!has_location(packet(&format!("{XMP_LATITUDE}=\"{{lat}}\"")).as_bytes()));
    }

    #[test]
    fn broken_box_sizes_do_not_loop_or_panic() {
        for bad in [0u32, 1, 4, u32::MAX] {
            let data = [boxed(b"ftyp", b"isom"), bad.to_be_bytes().to_vec(), b"moov".to_vec()].concat();
            assert!(!has_location(&data));
        }
    }
}
