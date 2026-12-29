//! Turns one file into every readable "view" of it: the bytes themselves, plus anything compressed or
//! encoded inside. Everything happens in memory. Nothing is written to disk and nothing is executed.

use crate::location::is_media;
use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use flate2::read::{MultiGzDecoder, ZlibDecoder};
use std::borrow::Cow;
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

    /// Reads a decompressor's output up to the size limits, and says why if that is not all of it.
    fn read_capped(&self, reader: impl Read) -> (Vec<u8>, Option<&'static str>) {
        let room = self.limits.entry_bytes.min(self.limits.total_bytes - self.used_bytes);
        let mut out = Vec::new();
        // one byte past the limit tells "exactly full" apart from "too big"
        let result = reader.take(room as u64 + 1).read_to_end(&mut out);
        let problem = if out.len() > room {
            out.truncate(room);
            Some("too large when unpacked")
        } else if result.is_err() {
            Some("damaged, could not unpack")
        } else {
            None
        };
        (out, problem)
    }

    /// Everything a decompressor gives, or nothing (and a report) if it is damaged or too large.
    fn inflate(&mut self, reader: impl Read, place: &str) -> Option<Vec<u8>> {
        let (out, problem) = self.read_capped(reader);
        if let Some(why) = problem {
            self.skip(place, why);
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
        if let Some(why) = unsupported(&data) {
            self.skip(&place, why);
        } else if depth < self.limits.depth {
            self.open(&place, &data, depth + 1);
        } else if has_more_inside(&place, &data) {
            self.skip(&place, "nested too deeply");
        }
        self.views.push(View { place, data });
    }

    fn open(&mut self, place: &str, data: &[u8], depth: u8) {
        match Format::of(data) {
            Format::Zip => self.zip(place, data, depth),
            Format::Gzip => self.gzip(place, data, depth),
            Format::Tar => self.tar(place, data, depth),
            Format::Png => self.png(place, data, depth),
            Format::Pdf => self.pdf(place, data, depth),
            Format::Utf16 => {
                self.add(format!("{place}!utf16"), utf16(&data[2..], data[0] == 0xfe), depth);
            }
            Format::Other => self.base64(place, data, depth),
        }
    }

    /// A gzip file can be several joined together, which unpack to one file.
    fn gzip(&mut self, place: &str, data: &[u8], depth: u8) {
        let (out, problem) = self.read_capped(MultiGzDecoder::new(data));
        if let Some(why) = problem {
            self.skip(place, why);
        }
        // junk or a bomb after a good part must not hide that part, so what was read is still checked
        self.used_bytes += out.len();
        self.add(format!("{place}!gzip"), out, depth);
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

    fn png(&mut self, place: &str, data: &[u8], depth: u8) {
        for stream in compressed_png_text(data) {
            if let Some(out) = self.inflate(ZlibDecoder::new(stream), place) {
                self.add(format!("{place}!text"), out, depth);
            }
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

    fn base64(&mut self, place: &str, data: &[u8], depth: u8) {
        let text = without_notebook_wrapping(place, data);
        for out in decoded_base64(&text) {
            if self.used_entries >= self.limits.entries {
                return self.skip(place, "too many entries");
            }
            if self.used_bytes + out.len() > self.limits.total_bytes {
                self.skip(place, "too large when unpacked");
                continue;
            }
            self.used_bytes += out.len();
            self.add(format!("{place}!base64"), out, depth);
        }
    }
}

/// The formats that can be opened.
#[derive(PartialEq)]
enum Format {
    Zip,
    Gzip,
    Tar,
    Png,
    Pdf,
    Utf16,
    /// Anything else, which may still have base64 in it.
    Other,
}

impl Format {
    fn of(data: &[u8]) -> Self {
        match data {
            _ if data.starts_with(b"PK\x03\x04") => Self::Zip,
            _ if data.starts_with(&[0x1f, 0x8b]) => Self::Gzip,
            _ if data.get(257..262) == Some(b"ustar") => Self::Tar,
            _ if data.starts_with(b"\x89PNG\r\n\x1a\n") => Self::Png,
            _ if data.starts_with(b"%PDF") => Self::Pdf,
            _ if data.starts_with(&[0xff, 0xfe]) || data.starts_with(&[0xfe, 0xff]) => Self::Utf16,
            _ => Self::Other,
        }
    }
}

/// Why a compressed format cannot be opened, if it is one of those.
fn unsupported(data: &[u8]) -> Option<&'static str> {
    const FORMATS: [(&[u8], &str); 4] = [
        (b"\xfd7zXZ\0", "xz is not supported"),
        (b"\x28\xb5\x2f\xfd", "zstd is not supported"),
        (b"7z\xbc\xaf\x27\x1c", "7z is not supported"),
        (b"Rar!\x1a\x07", "rar is not supported"),
    ];
    // the digit is the block size, 1 to 9
    if data.starts_with(b"BZh") && data.get(3).is_some_and(|b| matches!(b, b'1'..=b'9')) {
        return Some("bzip2 is not supported");
    }
    FORMATS.iter().find(|(magic, _)| data.starts_with(magic)).map(|&(_, why)| why)
}

/// Would opening this show anything that its plain bytes do not?
fn has_more_inside(place: &str, data: &[u8]) -> bool {
    match Format::of(data) {
        Format::Png => !compressed_png_text(data).is_empty(),
        Format::Other => {
            let text = without_notebook_wrapping(place, data);
            decoded_base64(&text).next().is_some()
        }
        _ => true,
    }
}

/// PNG text chunks may be zlib-compressed, which a plain text search cannot see.
fn compressed_png_text(data: &[u8]) -> Vec<&[u8]> {
    let mut streams = Vec::new();
    let mut at = 8;
    while at + 12 <= data.len() {
        let len = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let kind = &data[at + 4..at + 8];
        let Some(body) = data.get(at + 8..(at + 8).saturating_add(len)) else { break };
        streams.extend(match kind {
            // keyword, NUL, method byte, zlib stream
            b"zTXt" => body.iter().position(|&b| b == 0).and_then(|n| body.get(n + 2..)),
            // keyword, NUL, flag, method, language, NUL, translated keyword, NUL, zlib stream
            b"iTXt" => body
                .iter()
                .position(|&b| b == 0)
                .filter(|n| body.get(n + 1) == Some(&1))
                .and_then(|n| body.get(n + 3..)?.splitn(3, |&b| b == 0).nth(2)),
            _ => None,
        });
        at = at.saturating_add(12 + len);
    }
    streams
}

/// Notebooks wrap base64 with a literal backslash-n.
fn without_notebook_wrapping<'a>(place: &str, data: &'a [u8]) -> Cow<'a, [u8]> {
    if place.ends_with(".ipynb") {
        String::from_utf8_lossy(data).replace("\\n", "").into_bytes().into()
    } else {
        data.into()
    }
}

fn is_base64(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')
}

/// Notebook outputs, data URLs and source maps carry base64. Short runs are mostly ordinary words.
fn base64_runs(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|b| !is_base64(b)).filter(|run| run.len() >= 24)
}

/// Wrapped blocks come first, so that their single lines cannot use up the entry limit before them. The single
/// lines are still needed: a list with one photo on each line looks like a wrapped block too.
fn decoded_base64(text: &[u8]) -> impl Iterator<Item = Vec<u8>> {
    let wrapped = wrapped_blocks(text).filter_map(|block| block.decode(text));
    wrapped.chain(base64_runs(text).filter_map(decode_base64))
}

/// Base64 that may go on over several lines, as offsets into the text. A word just before or after can look
/// like part of it, so there are two places where it could start and two where it could end.
struct WrappedBlock {
    /// The first line and the second.
    starts: [usize; 2],
    /// The last line and the one before it.
    ends: [usize; 2],
}

impl WrappedBlock {
    fn decode(&self, text: &[u8]) -> Option<Vec<u8>> {
        for end in self.ends {
            for start in self.starts {
                let Some(lines) = text.get(start..end) else { continue };
                // a single line is decoded on its own anyway, and a list of short words is not base64
                if !lines.contains(&b'\n') || base64_runs(lines).next().is_none() {
                    continue;
                }
                let joined: Vec<u8> = lines.iter().copied().filter(is_base64).collect();
                if let Some(out) = decode_base64(&joined) {
                    return Some(out);
                }
            }
        }
        None
    }
}

/// Finds lines of base64 that follow each other. All are equally long, except that the first can start after
/// other text, such as a YAML key, and the last can be shorter.
fn wrapped_blocks(text: &[u8]) -> impl Iterator<Item = WrappedBlock> {
    let mut at = 0;
    let runs = text.split(|b| !is_base64(b)).map(move |run| {
        let start = at;
        at += run.len() + 1;
        start..start + run.len()
    });
    let mut runs = runs.filter(|run| !run.is_empty()).peekable();
    std::iter::from_fn(move || {
        let first = runs.next()?;
        let mut block = WrappedBlock { starts: [first.start; 2], ends: [first.end; 2] };
        let mut last = first.clone();
        while let Some(next) = runs.peek().cloned() {
            let is_second = last == first;
            let fits = is_second || next.len() <= last.len();
            let padded = text[last.end - 1] == b'=';
            if !fits || padded || !is_line_break(&text[last.end..next.start]) {
                break;
            }
            if is_second {
                block.starts[1] = next.start;
            }
            block.ends = [next.end, last.end];
            // a shorter line ends this block, but it could also be where the next one starts
            if next.len() < last.len() {
                break;
            }
            last = next;
            runs.next();
        }
        Some(block)
    })
}

/// One line break, with any indentation around it.
fn is_line_break(gap: &[u8]) -> bool {
    gap.trim_ascii().is_empty() && gap.iter().filter(|&&b| b == b'\n').count() == 1
}

/// Decodes a run if the result is text or a known format. Checksums and long names also decode, to noise that
/// a short private word could match by chance.
fn decode_base64(run: &[u8]) -> Option<Vec<u8>> {
    const ANY_PADDING: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let out = ANY_PADDING.decode(&run[..run.len() - run.len() % 4]).ok()?;
    let archive = || matches!(Format::of(&out), Format::Zip | Format::Gzip | Format::Tar | Format::Pdf);
    let known = std::str::from_utf8(&out).is_ok() || is_media(&out) || archive() || unsupported(&out).is_some();
    known.then_some(out)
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
    fn every_part_of_a_joined_gzip_is_read() {
        // the word is cut in two, as it can be when a compressor works in blocks
        let (views, skipped) = unpack([gzip(b"first nee"), gzip(b"dle last")].concat(), &Limits::default());
        assert!(views.iter().any(|v| v.place == "f!gzip" && v.data == b"first needle last"));
        assert_eq!(skipped, []);
    }

    #[test]
    fn what_follows_a_good_gzip_part_is_reported_and_does_not_hide_it() {
        let mut cut_short = gzip(&[7; 4000]);
        cut_short.truncate(12);
        for tail in [b"junk".to_vec(), vec![0; 512], cut_short] {
            let (views, skipped) = unpack([gzip(b"needle"), tail].concat(), &Limits::default());
            assert!(views.iter().any(|v| v.data == b"needle"));
            assert_eq!(skipped, [("f".to_string(), "damaged, could not unpack")]);
        }
    }

    #[test]
    fn size_limits_count_all_parts_of_a_joined_gzip() {
        let parts = [gzip(b"needle"), gzip(&[b' '; 600]), gzip(&[b' '; 600])].concat();
        for limits in
            [Limits { entry_bytes: 1000, ..Limits::default() }, Limits { total_bytes: 1000, ..Limits::default() }]
        {
            let (views, skipped) = unpack(parts.clone(), &limits);
            let unpacked = views.iter().find(|v| v.place == "f!gzip").expect("the part that fits is kept");
            assert!(unpacked.data.starts_with(b"needle"));
            assert_eq!(unpacked.data.len(), 1000);
            assert_eq!(skipped, [("f".to_string(), "too large when unpacked")]);
        }
    }

    #[test]
    fn a_decompressor_is_not_read_past_the_limit() {
        let mut source = Cursor::new(vec![0; 1 << 20]);
        let limits = Limits { entry_bytes: 1000, ..Limits::default() };
        let (out, problem) = Unpacker::new(&limits).read_capped(&mut source);
        assert_eq!((out.len(), problem), (1000, Some("too large when unpacked")));
        assert_eq!(source.position(), 1001);
    }

    fn png_chunk(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let png = b"\x89PNG\r\n\x1a\n";
        [&png[..], &(body.len() as u32).to_be_bytes(), kind, body, &[0; 4]].concat()
    }

    #[test]
    fn everything_left_closed_at_the_depth_limit_is_reported() {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_size(2);
        header.set_cksum();
        tar.append_data(&mut header, "a.txt", &b"hi"[..]).unwrap();
        let limits = Limits { depth: 0, ..Limits::default() };
        let deep = [
            ("zip", zip(&[("a.txt", b"hi")])),
            ("gzip", gzip(b"hi")),
            ("tar", tar.into_inner().unwrap()),
            ("pdf", b"%PDF-1.7".to_vec()),
            ("png text", png_chunk(b"zTXt", b"note\0\0stream")),
            ("utf16", b"\xff\xfeh\0i\0".to_vec()),
            ("base64", ANY.encode("a sentence that is long enough").into_bytes()),
        ];
        for (name, data) in deep {
            let (_, skipped) = unpack(data, &limits);
            assert_eq!(skipped, [("f".to_string(), "nested too deeply")], "{name}");
        }
        let (_, skipped) = unpack(b"7z\xbc\xaf\x27\x1cxxxx".to_vec(), &limits);
        assert_eq!(skipped, [("f".to_string(), "7z is not supported")]);
    }

    #[test]
    fn plain_files_at_the_depth_limit_are_not_reported() {
        let limits = Limits { depth: 0, ..Limits::default() };
        let checksum = b"0123456789abcdef0123456789abcdef01234567".to_vec();
        for data in [b"hello".to_vec(), checksum, png_chunk(b"IDAT", b"pixels")] {
            let (views, skipped) = unpack(data, &limits);
            assert_eq!(views.len(), 1);
            assert_eq!(skipped, []);
        }
    }

    #[test]
    fn known_formats_in_base64_are_looked_at_and_noise_is_not() {
        let formats: [&[u8]; 8] = [
            b"%PDF-1.7\xff",
            b"RIFF\x10\0\0\0WEBP\xff",
            b"\0\0\0\x18ftypheic\xff",
            b"\0\0\0\x18ftypisom\xff",
            b"II*\0\xff",
            b"MM\0*\xff",
            b"\x1a\x45\xdf\xa3\xff",
            b"\xff\xd8\xff\xe1",
        ];
        for start in formats {
            let file = [start, &[0xa5; 30]].concat();
            let (views, _) = unpack(ANY.encode(&file).into_bytes(), &Limits::default());
            let found = views.iter().any(|v| v.place == "f!base64" && v.data.starts_with(start));
            assert!(found, "{}", start.escape_ascii());
        }
        let (_, skipped) =
            unpack(ANY.encode([&b"\xfd7zXZ\0"[..], &[0xa5; 30]].concat()).into_bytes(), &Limits::default());
        assert_eq!(skipped, [("f!base64".to_string(), "xz is not supported")]);
        let (views, _) = unpack(ANY.encode([0xa5; 64]).into_bytes(), &Limits::default());
        assert_eq!(views.len(), 1);
    }

    /// Not text, and long enough for several lines.
    fn photo() -> Vec<u8> {
        [&b"\xff\xd8\xff\xe1"[..], &[0xa5; 200]].concat()
    }

    fn wrap(data: &[u8], line_break: &str) -> String {
        let encoded = ANY.encode(data);
        let lines: Vec<&str> = encoded.as_bytes().chunks(76).map(|l| std::str::from_utf8(l).unwrap()).collect();
        lines.join(line_break)
    }

    fn finds(text: &str, data: &[u8]) -> bool {
        let (views, _) = unpack(text.into(), &Limits::default());
        views.iter().any(|v| v.place == "f!base64" && v.data == data)
    }

    #[test]
    fn base64_wrapped_over_lines_is_joined() {
        let photo = photo();
        for line_break in ["\n", "\r\n", "\n    ", "\r\n\t"] {
            let block = wrap(&photo, line_break);
            for text in [
                block.clone(),
                format!("image: {block}{line_break}next: 1"),
                format!("image: |{line_break}{block}{line_break}"),
                // here the word touches the block like one more line of it
                format!("My photo{line_break}{block}{line_break}Another one"),
            ] {
                assert!(finds(&text, &photo), "{text:?}");
            }
        }
    }

    #[test]
    fn a_word_after_wrapped_base64_does_not_hide_it() {
        // fills its last line exactly, so there is no padding to mark the end
        let note = "a needle in hay ".repeat(8)[..114].to_string();
        assert!(finds(&format!("{}\nnext: 1", wrap(note.as_bytes(), "\n")), note.as_bytes()));
    }

    #[test]
    fn two_wrapped_blocks_in_a_row_are_both_read() {
        let photo = photo();
        let other = [&b"GIF89a\xff"[..], &[0x5a; 200]].concat();
        let text = format!("{}\n{}", wrap(&photo, "\n"), wrap(&other, "\n"));
        assert!(finds(&text, &photo) && finds(&text, &other));
        // the first one fills its last line, so only the padding shows where it ends
        let full = &photo[..113];
        let text = format!("{}\n{}", wrap(full, "\n"), wrap(&other, "\n"));
        assert!(finds(&text, full) && finds(&text, &other));
        // a longer line of something else, straight before
        let text = format!("{}\n{}", "0123456789abcdef".repeat(8), wrap(&photo, "\n"));
        assert!(finds(&text, &photo));
    }

    #[test]
    fn base64_on_separate_lines_is_still_read_line_by_line() {
        let photos = [[&b"\xff\xd8\xff\xe1"[..], &[1; 200]].concat(), [&b"\xff\xd8\xff\xe1"[..], &[2; 200]].concat()];
        let text = photos.each_ref().map(|p| ANY.encode(p)).join("\n");
        assert!(finds(&text, &photos[0]) && finds(&text, &photos[1]));
    }

    #[test]
    fn lines_that_are_not_wrapped_base64_are_left_alone() {
        let words = "able\nacid\naged\nalso\narea\narmy\naway\nbaby\n".repeat(20);
        // these would decode to zero bytes, which count as text
        let letters = "A\n".repeat(100);
        let checksums = "0123456789abcdef0123456789abcdef01234567\n".repeat(20);
        // the start of a photo, but in two paragraphs
        let apart = wrap(&photo(), "\n\n");
        for text in [words, letters, checksums] {
            let (views, _) = unpack(text.clone().into(), &Limits::default());
            assert_eq!(views.len(), 1, "{text:?}");
        }
        assert!(!finds(&apart, &photo()));
    }

    #[test]
    fn wrapped_base64_at_the_depth_limit_is_reported() {
        // the first line is too short to be read on its own, and the others are noise
        let encoded = ANY.encode(photo());
        let text = format!("image: {}\n{}\n{}", &encoded[..12], &encoded[12..88], &encoded[88..164]);
        let (_, skipped) = unpack(text.into(), &Limits { depth: 0, ..Limits::default() });
        assert_eq!(skipped, [("f".to_string(), "nested too deeply")]);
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
