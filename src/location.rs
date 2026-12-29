//! Does a photo or video say where it was taken? Only presence matters; coordinates are never read out.

use exif::{Error, Exif, In, Reader, Tag};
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

/// Is there EXIF that could not be read, or not all of it? It may hold a location that `has_location` missed.
pub fn has_unread_exif(data: &[u8]) -> bool {
    read_exif(data).1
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
    let has = |exif: Exif| {
        let tags = [Tag::GPSLatitude, Tag::GPSLongitude];
        tags.iter().any(|&tag| exif.get_field(tag, In::PRIMARY).is_some())
    };
    read_exif(data).0.is_some_and(has)
}

/// The EXIF that could be read, and whether there is some that could not be.
fn read_exif(data: &[u8]) -> (Option<Exif>, bool) {
    match Reader::new().continue_on_error(true).read_from_container(&mut Cursor::new(data)) {
        Ok(exif) => (Some(exif), false),
        Err(Error::PartialResult(partial)) => (Some(partial.into_inner().0), true),
        Err(Error::NotFound(_)) => (None, false),
        // also how the reader answers for formats it does not know, and for damaged photos without EXIF
        Err(_) => (None, names_exif(data)),
    }
}

/// Does a photo or video have the label its format puts on EXIF? TIFF has none, but what is wrong inside one
/// comes back as a partial result.
fn names_exif(data: &[u8]) -> bool {
    // JPEG, HEIC and JPEG XL, then PNG, then WebP
    let labels = [&b"Exif\0"[..], b"eXIf", b"EXIF"];
    is_media(data) && labels.iter().any(|label| contains(data, label))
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

    /// A TIFF block with a latitude, and before it a camera name stored at `name_at`.
    fn exif_with_camera_name(name_at: u32) -> Vec<u8> {
        let entry = |tag: u16, kind: u16, count: u32, value: u32| {
            [&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes(), &value.to_le_bytes()].concat()
        };
        [
            &b"II*\0\x08\0\0\0"[..],
            &2u16.to_le_bytes(),
            &entry(0x010f, 2, 8, name_at),
            // points to the GPS directory, which follows this one at byte 38
            &entry(0x8825, 4, 1, 38),
            &0u32.to_le_bytes(),
            &1u16.to_le_bytes(),
            // latitude: three rationals, stored at byte 56
            &entry(2, 5, 3, 56),
            &0u32.to_le_bytes(),
            &[1, 0, 0, 0].repeat(6),
        ]
        .concat()
    }

    #[test]
    fn a_damaged_field_does_not_hide_the_location() {
        assert!(has_location(&exif_with_camera_name(56)));
        assert!(has_location(&exif_with_camera_name(9999)));
    }

    #[test]
    fn exif_is_unread_only_when_it_is_there_and_broken() {
        let whole = exif_with_camera_name(56);
        let jpeg = |exif: &[u8]| {
            let size = (exif.len() as u16 + 8).to_be_bytes();
            [&b"\xff\xd8\xff\xe1"[..], &size, b"Exif\0\0", exif, b"\xff\xd9"].concat()
        };
        let cut_off = &jpeg(&whole)[..40];
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\x09eXIfnot exif\0\0\0\0";
        let webp = b"RIFF\x14\0\0\0WEBPEXIF\x08\0\0\0not exif";
        for broken in [&jpeg(b"not exif")[..], &jpeg(&whole[..50]), cut_off, png, webp, &whole[..20]] {
            assert!(has_unread_exif(broken), "{}", broken.escape_ascii());
        }

        let mp4 = [boxed(b"ftyp", b"isom"), boxed(b"moov", b"")].concat();
        let no_exif: [&[u8]; 6] = [
            b"\xff\xd8\xff\xd9",
            b"\xff\xd8\xff\xdb\0\x43 cut off",
            b"\x89PNG\r\n\x1a\n\0\0\0\0IEND\0\0\0\0",
            b"GIF89a",
            &mp4,
            b"a text about Exif\0",
        ];
        for data in [&jpeg(&whole)[..], &whole].into_iter().chain(no_exif) {
            assert!(!has_unread_exif(data), "{}", data.escape_ascii());
        }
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
