//! Turns one file into every readable "view" of it: the bytes themselves, plus anything compressed or
//! encoded inside. Everything happens in memory. Nothing is written to disk and nothing is executed.

use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use flate2::read::{GzDecoder, ZlibDecoder};
use std::io::{Cursor, Read};

/// Limits against decompression bombs.
pub struct Limits {
    pub depth: u8,
    pub entry_bytes: usize,
    pub total_bytes: usize,
    pub entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { depth: 3, entry_bytes: 20 << 20, total_bytes: 100 << 20, entries: 2000 }
    }
}

pub struct View {
    /// Where this came from, such as `report.docx!word/document.xml`.
    pub place: String,
    pub data: Vec<u8>,
}

pub struct Unpacker<'a> {
    limits: &'a Limits,
    used_bytes: usize,
    used_entries: usize,
    pub views: Vec<View>,
    pub skipped: Vec<(String, &'static str)>,
}

impl<'a> Unpacker<'a> {
    pub fn new(limits: &'a Limits) -> Self {
        Self { limits, used_bytes: 0, used_entries: 0, views: Vec::new(), skipped: Vec::new() }
    }

    fn skip(&mut self, place: &str, why: &'static str) {
        if !self.skipped.iter().any(|(p, w)| p == place && *w == why) {
            self.skipped.push((place.into(), why));
        }
    }

    /// Reads a decompressor's output, giving up (and saying so) rather than growing without bound.
    fn inflate(&mut self, reader: impl Read, place: &str) -> Option<Vec<u8>> {
        let room = self.limits.entry_bytes.min(self.limits.total_bytes - self.used_bytes);
        let mut out = Vec::new();
        // one byte past the limit tells "exactly full" apart from "too big"
        if reader.take(room as u64 + 1).read_to_end(&mut out).is_err() {
            self.skip(place, "damaged, could not unpack");
            return None;
        }
        if out.len() > room {
            self.skip(place, "too large when unpacked");
            return None;
        }
        self.used_bytes += out.len();
        Some(out)
    }

    pub fn add(&mut self, place: String, data: Vec<u8>, depth: u8) {
        self.used_entries += 1;
        if self.used_entries > self.limits.entries {
            return self.skip(&place, "too many entries");
        }
        if data.starts_with(b"version https://git-lfs") {
            self.skip(&place, "Git LFS pointer");
        }
        if depth < self.limits.depth {
            self.open(&place, &data, depth + 1);
        } else if data.starts_with(b"PK\x03\x04") || data.starts_with(&[0x1f, 0x8b]) {
            self.skip(&place, "nested too deeply");
        }
        self.views.push(View { place, data });
    }

    fn open(&mut self, place: &str, data: &[u8], depth: u8) {
        const UNSUPPORTED: [(&[u8], &str); 4] = [
            (b"\xfd7zXZ\0", "xz is not supported"),
            (b"\x28\xb5\x2f\xfd", "zstd is not supported"),
            (b"7z\xbc\xaf\x27\x1c", "7z is not supported"),
            (b"Rar!\x1a\x07", "rar is not supported"),
        ];
        if let Some((_, why)) = UNSUPPORTED.iter().find(|(magic, _)| data.starts_with(magic)) {
            self.skip(place, why);
        }
        // the digit is the block size, 1 to 9
        if data.starts_with(b"BZh") && data.get(3).is_some_and(|b| matches!(b, b'1'..=b'9')) {
            self.skip(place, "bzip2 is not supported");
        }
        match data {
            _ if data.starts_with(b"PK\x03\x04") => self.zip(place, data, depth),
            _ if data.starts_with(&[0x1f, 0x8b]) => {
                if let Some(out) = self.inflate(GzDecoder::new(data), place) {
                    self.add(format!("{place}!gzip"), out, depth);
                }
            }
            _ if data.get(257..262) == Some(b"ustar") => self.tar(place, data, depth),
            _ if data.starts_with(b"\x89PNG\r\n\x1a\n") => self.png(place, data, depth),
            _ if data.starts_with(b"%PDF") => self.pdf(place, data, depth),
            _ if data.starts_with(&[0xff, 0xfe]) || data.starts_with(&[0xfe, 0xff]) => {
                self.add(format!("{place}!utf16"), utf16(&data[2..], data[0] == 0xfe), depth);
            }
            _ => self.base64(place, data, depth),
        }
    }

    fn zip(&mut self, place: &str, data: &[u8], depth: u8) {
        let Ok(mut zip) = zip::ZipArchive::new(Cursor::new(data)) else {
            return self.skip(place, "unreadable zip");
        };
        for i in 0..zip.len() {
            if self.used_entries >= self.limits.entries {
                return self.skip(place, "too many entries");
            }
            let (name, encrypted, is_dir) = match zip.by_index_raw(i) {
                Ok(f) => (f.name().to_string(), f.encrypted(), f.is_dir()),
                Err(_) => return self.skip(place, "unreadable zip"),
            };
            // the name is only a label here, so "../../" in it can never touch the disk
            let inner = format!("{place}!{name}");
            if is_dir {
                continue;
            }
            if encrypted {
                self.skip(&inner, "encrypted");
                continue;
            }
            let out = match zip.by_index(i) {
                Ok(file) => self.inflate(file, &inner),
                Err(_) => {
                    self.skip(&inner, "unsupported compression");
                    None
                }
            };
            if let Some(out) = out {
                self.add(inner, out, depth);
            }
        }
    }

    fn tar(&mut self, place: &str, data: &[u8], depth: u8) {
        let mut archive = tar::Archive::new(Cursor::new(data));
        let Ok(entries) = archive.entries() else { return self.skip(place, "unreadable tar") };
        for entry in entries {
            let Ok(entry) = entry else { return self.skip(place, "unreadable tar") };
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let inner = format!("{place}!{}", String::from_utf8_lossy(&entry.path_bytes()));
            if let Some(out) = self.inflate(entry, &inner) {
                self.add(inner, out, depth);
            }
        }
    }

    /// PNG text chunks may be zlib-compressed, which a plain text search cannot see.
    fn png(&mut self, place: &str, data: &[u8], depth: u8) {
        let mut at = 8;
        while at + 12 <= data.len() {
            let len = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let kind = &data[at + 4..at + 8];
            let Some(body) = data.get(at + 8..(at + 8).saturating_add(len)) else { break };
            let compressed = match kind {
                // keyword, NUL, method byte, zlib stream
                b"zTXt" => body.iter().position(|&b| b == 0).and_then(|n| body.get(n + 2..)),
                // keyword, NUL, flag, method, language, NUL, translated keyword, NUL, zlib stream
                b"iTXt" => body
                    .iter()
                    .position(|&b| b == 0)
                    .filter(|n| body.get(n + 1) == Some(&1))
                    .and_then(|n| body.get(n + 3..)?.splitn(3, |&b| b == 0).nth(2)),
                _ => None,
            };
            if let Some(stream) = compressed
                && let Some(out) = self.inflate(ZlibDecoder::new(stream), place)
            {
                self.add(format!("{place}!text"), out, depth);
            }
            at = at.saturating_add(12 + len);
        }
    }

    /// Tries every stream in the file, so earlier revisions left behind by "save" are read too.
    fn pdf(&mut self, place: &str, data: &[u8], depth: u8) {
        let find = |from: usize, needle: &[u8]| {
            data.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
        };
        if find(0, b"/Encrypt").is_some() {
            self.skip(place, "encrypted PDF");
        }
        let mut at = 0;
        while let Some(start) = find(at, b"stream") {
            let mut body = start + 6;
            body += data[body..].iter().take_while(|&&b| b == b'\r' || b == b'\n').count();
            let Some(end) = find(body, b"endstream") else { break };
            // 0x78 starts a zlib stream; other stream types (such as JPEG) are left alone
            if data.get(body) == Some(&0x78)
                && let Some(out) = self.inflate(ZlibDecoder::new(&data[body..end]), place).filter(|o| !o.is_empty())
            {
                self.add(format!("{place}!stream"), out, depth);
            }
            at = end + 9;
        }
        // metadata strings are often UTF-16: dropping the zero bytes leaves the plain letters
        if data.contains(&0) {
            self.views.push(View {
                place: format!("{place}!utf16"),
                data: data.iter().copied().filter(|&b| b != 0).collect(),
            });
        }
    }

    /// Notebook outputs, data URLs and source maps carry base64. Decode long runs and look again.
    fn base64(&mut self, place: &str, data: &[u8], depth: u8) {
        const ANY_PADDING: GeneralPurpose = GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
        );
        // notebooks wrap base64 with a literal backslash-n
        let joined;
        let text = if place.ends_with(".ipynb") {
            joined = String::from_utf8_lossy(data).replace("\\n", "").into_bytes();
            &joined[..]
        } else {
            data
        };
        let is_b64 = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=');
        for run in text.split(|b| !is_b64(b)).filter(|r| r.len() >= 24) {
            if self.used_entries >= self.limits.entries {
                return self.skip(place, "too many entries");
            }
            let Ok(out) = ANY_PADDING.decode(&run[..run.len() - run.len() % 4]) else { continue };
            let readable = std::str::from_utf8(&out).is_ok()
                || [&b"\x89PNG"[..], b"\xff\xd8\xff", b"PK\x03\x04", &[0x1f, 0x8b]].iter().any(|m| out.starts_with(m));
            if readable {
                if self.used_bytes + out.len() > self.limits.total_bytes {
                    self.skip(place, "too large when unpacked");
                    continue;
                }
                self.used_bytes += out.len();
                self.add(format!("{place}!base64"), out, depth);
            }
        }
    }
}

fn utf16(data: &[u8], big_endian: bool) -> Vec<u8> {
    let units = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| if big_endian { u16::from_be_bytes(pair) } else { u16::from_le_bytes(pair) });
    char::decode_utf16(units).map(|c| c.unwrap_or('\u{fffd}')).collect::<String>().into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD as ANY;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;
    use zip::write::{SimpleFileOptions, ZipWriter};

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::best());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            w.start_file(*name, SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn unpack(data: Vec<u8>, limits: &Limits) -> (Vec<View>, Vec<(String, &'static str)>) {
        let mut u = Unpacker::new(limits);
        u.add("f".into(), data, 0);
        (u.views, u.skipped)
    }

    #[test]
    fn sees_inside_nested_archives() {
        let (views, _) = unpack(zip(&[("a.txt.gz", &gzip(b"needle"))]), &Limits::default());
        assert!(views.iter().any(|v| v.data == b"needle" && v.place == "f!a.txt.gz!gzip"));
    }

    #[test]
    fn a_decompression_bomb_is_stopped_and_reported() {
        let limits = Limits { entry_bytes: 1 << 16, ..Limits::default() };
        let (views, skipped) = unpack(gzip(&vec![0; 8 << 20]), &limits);
        assert!(views.iter().all(|v| v.data.len() <= 1 << 16));
        assert_eq!(skipped[0].1, "too large when unpacked");
    }

    #[test]
    fn total_size_and_entry_count_are_capped() {
        let blob = vec![b' '; 1000];
        let many: Vec<(String, &[u8])> = (0..50).map(|i| (format!("{i}"), &blob[..])).collect();
        let many: Vec<(&str, &[u8])> = many.iter().map(|(n, d)| (n.as_str(), *d)).collect();
        let (views, skipped) = unpack(zip(&many), &Limits { total_bytes: 5000, ..Limits::default() });
        assert!(views.len() <= 6 && !skipped.is_empty());
        let (views, skipped) = unpack(zip(&many), &Limits { entries: 10, ..Limits::default() });
        assert!(views.len() <= 10);
        assert!(skipped.iter().any(|s| s.1 == "too many entries"));
    }

    #[test]
    fn base64_over_the_budget_and_any_bzip2_are_reported() {
        let data = ANY.encode([b'a'; 300]).into_bytes();
        let (_, skipped) = unpack(data, &Limits { total_bytes: 100, ..Limits::default() });
        assert_eq!(skipped[0].1, "too large when unpacked");
        let (_, skipped) = unpack(b"BZh1xxxx".to_vec(), &Limits::default());
        assert_eq!(skipped[0].1, "bzip2 is not supported");
    }

    #[test]
    fn deep_nesting_stops() {
        let mut data = b"x".to_vec();
        for _ in 0..10 {
            data = gzip(&data);
        }
        let (views, skipped) = unpack(data, &Limits::default());
        assert!(views.len() <= 4);
        assert_eq!(skipped[0].1, "nested too deeply");
    }

    #[test]
    fn hostile_entry_names_are_only_labels() {
        let (views, _) = unpack(zip(&[("../../escape", b"hi")]), &Limits::default());
        assert!(views.iter().any(|v| v.place == "f!../../escape"));
        assert!(!std::path::Path::new("../escape").exists());
    }

    #[test]
    fn what_cannot_be_opened_is_reported() {
        let (_, skipped) = unpack(b"\x28\xb5\x2f\xfdxxxx".to_vec(), &Limits::default());
        assert_eq!(skipped[0].1, "zstd is not supported");
        let mut broken = gzip(&[7; 4000]);
        broken.truncate(12);
        let (_, skipped) = unpack(broken, &Limits::default());
        assert_eq!(skipped[0].1, "damaged, could not unpack");
    }

    #[test]
    fn garbage_never_panics() {
        for head in [&b"PK\x03\x04"[..], &[0x1f, 0x8b], b"%PDF stream", b"\x89PNG\r\n\x1a\n\xff\xff\xff\xffzTXt"] {
            unpack([head, &[0xa5; 300]].concat(), &Limits::default());
        }
    }
}
