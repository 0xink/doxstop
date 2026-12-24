//! Does a photo or video say where it was taken? Only presence matters; coordinates are never read out.

use exif::{In, Tag};
use std::io::Cursor;

pub fn has_location(data: &[u8]) -> bool {
    image_gps(data)
        || video_location(data, 0)
        || matroska_location(data)
        || contains(data, concat!("exif:GPS", "Latitude").as_bytes())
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
    fn broken_box_sizes_do_not_loop_or_panic() {
        for bad in [0u32, 1, 4, u32::MAX] {
            let data = [boxed(b"ftyp", b"isom"), bad.to_be_bytes().to_vec(), b"moov".to_vec()].concat();
            assert!(!has_location(&data));
        }
    }
}
