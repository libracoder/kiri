//! Tar numbers as Go's `archive/tar`, so Docker, reads them: a numeric header
//! field that is empty, only NULs or spaces, is 0. tar-rs refuses one
//! ("numeric field was not a number"), and some image builders leave a
//! directory's size, uid and gid empty, so their layers did not unpack (#618).

use std::cell::RefCell;
use std::ffi::CString;
use std::io::{self, Read};
use std::rc::Rc;

const BLOCK: usize = 512;

/// Shared slot receiving the unmodified raw PAX `'x'` payload for each unpacked
/// archive entry so `layers::entry_xattrs` can parse length-prefixed binary
/// `SCHILY.xattr.*` values containing `0x0a` (#1068).
pub type RawPaxSlot = Rc<RefCell<Option<Vec<u8>>>>;

/// The size field, which tar-rs reads in every header, as (start, end).
const SIZE: (usize, usize) = (124, 136);
/// mode, uid, gid and mtime, which it reads for an entry it unpacks, not for
/// an extension header (PAX, GNU long name): tar-rs itself leaves those
/// empty there.
const ENTRY: [(usize, usize); 4] = [(100, 108), (108, 116), (116, 124), (136, 148)];
/// devmajor and devminor, which it reads for a device of a ustar or GNU
/// header only.
const DEVICE: [(usize, usize); 2] = [(329, 337), (337, 345)];
/// realsize, which it reads for a GNU sparse header only.
const REALSIZE: [(usize, usize); 1] = [(483, 495)];

/// Passes a tar stream through, writing each empty number of a header as 0
/// and making that header's checksum again. Only a header whose checksum is
/// right is touched: a broken one goes on as it came, for tar-rs to refuse.
/// Headers are found where tar-rs looks for them: after each entry's data,
/// whose size a PAX `size` record overrides, and after a GNU sparse header's
/// extension blocks. A zero block ends the archive for tar-rs, and from there
/// on everything passes as it is.
pub struct GoNumbers<R> {
    inner: R,
    block: [u8; BLOCK],
    /// The bytes of `block` read, and how many of them have gone out.
    len: usize,
    at: usize,
    /// Bytes of entry data, with padding, before the next header.
    data: u64,
    /// A GNU sparse extension block comes next.
    sparse_ext: bool,
    /// Active PAX `'x'` payload capture and streaming newline scrubber.
    pax: Option<PaxCapture>,
    /// Unmodified raw PAX `'x'` bytes waiting for the entry header they describe.
    pending_raw_pax: Option<Vec<u8>>,
    /// Optional caller slot updated when each non-extension entry header is read.
    pax_out: Option<RawPaxSlot>,
    /// The size a PAX `x` entry gave the entry after it.
    pax_size: Option<u64>,
    passthrough: bool,
}

/// Captures unmodified PAX `'x'` bytes for length-prefixed xattr parsing while
/// replacing interior `0x0a` bytes inside non-path record values with `0x00` in
/// the stream passed to `tar-rs`, whose `PaxExtensions` splits on `\n` (#1068).
struct PaxCapture {
    raw: Vec<u8>,
    scrubbed: Vec<u8>,
    left: u64,
    state: PaxScrub,
}

enum PaxScrub {
    Len { digits: usize, len: u64 },
    Key { rem: u64, key_buf: [u8; 9], key_len: usize },
    Value { rem: u64, scrub_nl: bool },
    Broken,
}

impl PaxCapture {
    fn new(size: u64) -> Self {
        Self {
            raw: Vec::new(),
            scrubbed: Vec::new(),
            left: size,
            state: PaxScrub::Len { digits: 0, len: 0 },
        }
    }

    fn feed(&mut self, chunk: &mut [u8]) {
        self.raw.extend_from_slice(chunk);
        for b in chunk.iter_mut() {
            let after = self.left - 1;
            self.state = match self.state {
                PaxScrub::Len { digits, len } => {
                    if b.is_ascii_digit() && digits < 20 {
                        match len.checked_mul(10).and_then(|v| v.checked_add(u64::from(*b - b'0'))) {
                            Some(next) => PaxScrub::Len { digits: digits + 1, len: next },
                            None => PaxScrub::Broken,
                        }
                    } else if *b == b' ' && digits > 0 {
                        match len.checked_sub(digits as u64 + 1) {
                            Some(rem) if rem >= 2 && rem <= after => PaxScrub::Key { rem, key_buf: [0; 9], key_len: 0 },
                            _ => PaxScrub::Broken,
                        }
                    } else {
                        PaxScrub::Broken
                    }
                }
                PaxScrub::Key { rem, mut key_buf, mut key_len } => {
                    if *b == b'=' {
                        let k = &key_buf[..key_len];
                        let is_path = k == b"path" || k == b"linkpath";
                        PaxScrub::Value { rem: rem - 1, scrub_nl: !is_path }
                    } else if *b == b'\n' || rem <= 2 {
                        PaxScrub::Broken
                    } else {
                        if key_len < key_buf.len() {
                            key_buf[key_len] = *b;
                            key_len += 1;
                        }
                        PaxScrub::Key { rem: rem - 1, key_buf, key_len }
                    }
                }
                PaxScrub::Value { rem, scrub_nl } => {
                    if rem > 1 {
                        if scrub_nl && *b == b'\n' {
                            *b = 0;
                        }
                        PaxScrub::Value { rem: rem - 1, scrub_nl }
                    } else if *b == b'\n' {
                        PaxScrub::Len { digits: 0, len: 0 }
                    } else {
                        PaxScrub::Broken
                    }
                }
                PaxScrub::Broken => PaxScrub::Broken,
            };
            self.left -= 1;
        }
        self.scrubbed.extend_from_slice(chunk);
    }
}

impl<R: Read> GoNumbers<R> {
    #[allow(dead_code)]
    pub fn new(inner: R) -> GoNumbers<R> {
        GoNumbers {
            inner,
            block: [0; BLOCK],
            len: 0,
            at: 0,
            data: 0,
            sparse_ext: false,
            pax: None,
            pending_raw_pax: None,
            pax_out: None,
            pax_size: None,
            passthrough: false,
        }
    }

    pub fn with_pax(inner: R, pax_out: RawPaxSlot) -> GoNumbers<R> {
        GoNumbers {
            pax_out: Some(pax_out),
            ..Self::new(inner)
        }
    }

    /// The next block, read whole if the stream has one.
    fn next_block(&mut self) -> io::Result<()> {
        let mut len = 0;
        while len < BLOCK {
            match self.inner.read(&mut self.block[len..]) {
                Ok(0) => break,
                Ok(n) => len += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        (self.len, self.at) = (len, 0);
        if len < BLOCK {
            // The end, or a cut-off block tar-rs will report.
            self.passthrough = true;
        }
        Ok(())
    }

    fn header(&mut self) {
        let h = &mut self.block;
        if h.iter().all(|&b| b == 0) || Some(checksum(h)) != octal(&h[148..156]) {
            self.passthrough = true;
            return;
        }
        let ustar = &h[257..263] == b"ustar\0" && &h[263..265] == b"00";
        let gnu = &h[257..263] == b"ustar " && &h[263..265] == b" \0";
        let kind = h[156];
        let extension = matches!(kind, b'L' | b'K' | b'x' | b'g');
        let continues = (ustar || gnu) && matches!(kind, b'L' | b'K' | b'x');
        let device = (ustar || gnu) && matches!(kind, b'3' | b'4');
        let sparse = gnu && kind == b'S';
        let entry: &[(usize, usize)] = if extension { &[] } else { &ENTRY };
        let devices: &[(usize, usize)] = if device { &DEVICE } else { &[] };
        let realsize: &[(usize, usize)] = if sparse { &REALSIZE } else { &[] };
        let mut changed = false;
        for &(a, b) in std::iter::once(&SIZE).chain(entry).chain(devices).chain(realsize) {
            let lead = h[a..b].iter().take_while(|&&c| c == 0 || c == b' ').count();
            if lead == b - a {
                h[a..b - 1].fill(b'0');
                h[b - 1] = 0;
                changed = true;
            } else if h[a..a + lead].contains(&0) {
                // Leading NULs before the digits: Go skips them (parseOctal
                // trims " \x00"); tar-rs would stop at the first one.
                h[a..a + lead].fill(b'0');
                changed = true;
            }
        }
        if changed {
            let sum = format!("{:06o}\0 ", checksum(h));
            h[148..156].copy_from_slice(sum.as_bytes());
        }

        let Some(mut size) = number(&h[SIZE.0..SIZE.1]) else {
            self.passthrough = true;
            return;
        };
        if !continues {
            let raw_pax = self.pending_raw_pax.take();
            if let Some(slot) = &self.pax_out {
                *slot.borrow_mut() = if extension { None } else { raw_pax };
            }
            if let Some(pax) = self.pax_size.take()
                && !extension
            {
                size = pax;
            }
        }
        self.sparse_ext = sparse && h[482] == 1;
        self.data = size.div_ceil(BLOCK as u64).saturating_mul(BLOCK as u64);
        if kind == b'x' && (ustar || gnu) {
            self.pax = Some(PaxCapture::new(size));
            self.end_of_data();
        }
    }

    /// An entry's data has all gone: a PAX entry's records take effect.
    fn end_of_data(&mut self) {
        if self.data == 0
            && let Some(cap) = self.pax.take()
        {
            self.pax_size = pax_size(&cap.scrubbed);
            self.pending_raw_pax = Some(cap.raw);
        }
    }
}

impl<R: Read> Read for GoNumbers<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.at < self.len {
                let n = buf.len().min(self.len - self.at);
                buf[..n].copy_from_slice(&self.block[self.at..self.at + n]);
                self.at += n;
                return Ok(n);
            }
            if self.passthrough {
                return self.inner.read(buf);
            }
            if self.sparse_ext {
                self.next_block()?;
                self.sparse_ext = self.len == BLOCK && self.block[504] == 1;
                continue;
            }
            if self.data > 0 {
                let want = buf.len().min(usize::try_from(self.data).unwrap_or(usize::MAX));
                let n = self.inner.read(&mut buf[..want])?;
                if n == 0 {
                    return Ok(0);
                }
                if let Some(cap) = &mut self.pax {
                    let take = (n as u64).min(cap.left) as usize;
                    cap.feed(&mut buf[..take]);
                }
                self.data -= n as u64;
                self.end_of_data();
                return Ok(n);
            }
            self.next_block()?;
            if !self.passthrough {
                self.header();
            }
        }
    }
}

/// The header's checksum as tar-rs reckons it: its bytes, the checksum field
/// counted as spaces.
fn checksum(h: &[u8; BLOCK]) -> u64 {
    h[..148].iter().chain(&h[156..]).map(|&b| u64::from(b)).sum::<u64>() + 8 * 32
}

/// An octal field as tar-rs reads it: up to its first NUL, spaces trimmed.
fn octal(field: &[u8]) -> Option<u64> {
    let text = field.split(|&b| b == 0).next().unwrap_or_default();
    u64::from_str_radix(std::str::from_utf8(text).ok()?.trim(), 8).ok()
}

/// A numeric field, octal or (high bit set) base-256, as tar-rs reads it.
fn number(field: &[u8]) -> Option<u64> {
    if field[0] & 0x80 == 0 {
        return octal(field);
    }
    let (first, rest) = if field.len() == 8 { (u64::from(field[0] ^ 0x80), &field[1..]) } else { (0, &field[field.len() - 8..]) };
    Some(rest.iter().fold(first, |n, &b| (n << 8) | u64::from(b)))
}

/// The `size` record of PAX extension data, the first one, as tar-rs takes it.
fn pax_size(data: &[u8]) -> Option<u64> {
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() {
            break;
        }
        let space = line.iter().position(|&b| b == b' ')?;
        let len: usize = std::str::from_utf8(&line[..space]).ok()?.parse().ok()?;
        if line.len() + 1 != len {
            return None;
        }
        let rest = &line[space + 1..];
        let eq = rest.iter().position(|&b| b == b'=')?;
        if &rest[..eq] == b"size" {
            return std::str::from_utf8(&rest[eq + 1..]).ok()?.parse().ok();
        }
    }
    None
}

fn malformed_pax() -> io::Error {
    io::Error::other("malformed pax extension")
}

type PaxRecord<'a> = ((&'a [u8], &'a [u8]), &'a [u8]);

/// Parses one length-prefixed POSIX PAX record (`"<len> <key>=<value>\n"`),
/// advancing strictly by `<len>` bytes so binary values containing `0x0a`,
/// `0x00`, or `'='` are preserved whole (#1068).
fn next_pax_record(rest: &[u8]) -> io::Result<Option<PaxRecord<'_>>> {
    if rest.is_empty() {
        return Ok(None);
    }
    let sp = rest.iter().position(|&b| b == b' ').ok_or_else(malformed_pax)?;
    if sp == 0 || sp > 20 || !rest[..sp].iter().all(u8::is_ascii_digit) {
        return Err(malformed_pax());
    }
    let len: usize = std::str::from_utf8(&rest[..sp])
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(malformed_pax)?;
    if len <= sp + 2 || len > rest.len() || rest[len - 1] != b'\n' {
        return Err(malformed_pax());
    }
    let kv = &rest[sp + 1..len - 1];
    let eq = kv.iter().position(|&b| b == b'=').ok_or_else(malformed_pax)?;
    let key = &kv[..eq];
    if key.is_empty() || key.contains(&b'\n') {
        return Err(malformed_pax());
    }
    Ok(Some(((key, &kv[eq + 1..]), &rest[len..])))
}

/// Extracts allowed `SCHILY.xattr.*` records from raw PAX `'x'` data by
/// decimal record length rather than splitting on `0x0a` (#1068).
pub fn pax_xattrs(data: &[u8], allow: fn(&[u8]) -> bool) -> io::Result<Vec<(CString, Vec<u8>)>> {
    let mut out = Vec::new();
    let mut rest = data;
    while let Some(((key, value), tail)) = next_pax_record(rest)? {
        rest = tail;
        let Some(name) = key.strip_prefix(b"SCHILY.xattr.") else { continue };
        if name.is_empty() || !allow(name) {
            continue;
        }
        let k = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        out.push((k, value.to_vec()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(path: &str, kind: tar::EntryType, size: u64) -> tar::Header {
        let mut h = tar::Header::new_ustar();
        h.set_path(path).unwrap();
        h.set_entry_type(kind);
        h.set_size(size);
        h.set_mode(0o755);
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(1);
        h.set_cksum();
        h
    }

    /// What the servicebus-emulator layer has (#618): a directory whose size,
    /// uid and gid are all NULs, its checksum right.
    fn blank(h: &mut tar::Header) {
        let b = h.as_mut_bytes();
        b[108..136].fill(0);
        let sum = format!("{:06o}\0 ", checksum(b));
        b[148..156].copy_from_slice(sum.as_bytes());
    }

    fn archive(blank_dir: bool) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        // A PAX header first, as in the layer, and a long name after it.
        b.append_pax_extensions([("mtime", &b"1.5"[..])]).unwrap();
        let mut dir = header("app", tar::EntryType::Directory, 0);
        if blank_dir {
            blank(&mut dir);
        }
        b.append(&dir, io::empty()).unwrap();
        let long = format!("app/{}", "n".repeat(120));
        b.append_data(&mut header("x", tar::EntryType::Regular, 5), &long, &b"hello"[..]).unwrap();
        b.append(&header("app/b", tar::EntryType::Regular, 600), &[7u8; 600][..]).unwrap();
        b.into_inner().unwrap()
    }

    fn entries(bytes: &[u8]) -> io::Result<Vec<(String, u64, Vec<u8>)>> {
        let mut a = tar::Archive::new(GoNumbers::new(bytes));
        let mut out = Vec::new();
        for e in a.entries()? {
            let mut e = e?;
            let mut data = Vec::new();
            e.read_to_end(&mut data)?;
            out.push((e.path()?.to_string_lossy().into_owned(), e.header().uid()?, data));
        }
        Ok(out)
    }

    #[test]
    fn empty_numbers_read_as_zero_like_go() {
        let bytes = archive(true);
        let err = tar::Archive::new(&bytes[..]).entries().unwrap().find_map(Result::err).expect("tar-rs alone refuses it");
        assert!(err.to_string().contains("numeric field was not a number"), "{err}");
        let got = entries(&bytes).unwrap();
        assert_eq!(got.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["app", &format!("app/{}", "n".repeat(120)), "app/b"]);
        assert_eq!(got[0].1, 0, "an empty uid is root's");
        assert_eq!(got[1].2, b"hello");
        assert_eq!(got[2].2, [7u8; 600]);
    }

    /// Passes `bytes` through, failing at the first byte that changed.
    fn assert_unchanged(bytes: &[u8]) {
        let mut out = Vec::new();
        GoNumbers::new(bytes).read_to_end(&mut out).unwrap();
        if let Some(i) = out.iter().zip(bytes).position(|(a, b)| a != b) {
            panic!("byte {i} (block {}, offset {}) changed: {:?} -> {:?}", i / BLOCK, i % BLOCK, bytes[i] as char, out[i] as char);
        }
        assert_eq!(out.len(), bytes.len());
    }

    #[test]
    fn a_complete_archive_passes_unchanged() {
        let bytes = archive(false);
        assert_unchanged(&bytes);
    }

    #[test]
    fn data_that_looks_like_a_header_is_left_alone() {
        // A file holding a header with empty numbers, then a PAX size that
        // makes the next entry's data longer than its header says.
        let mut inner = header("fake", tar::EntryType::Directory, 0);
        blank(&mut inner);
        let mut b = tar::Builder::new(Vec::new());
        b.append(&header("tarball", tar::EntryType::Regular, 512), &inner.as_bytes()[..]).unwrap();
        b.append_pax_extensions([("size", &b"512"[..])]).unwrap();
        b.append(&header("sized", tar::EntryType::Regular, 0), &inner.as_bytes()[..]).unwrap();
        let bytes = b.into_inner().unwrap();
        assert_unchanged(&bytes);
    }

    #[test]
    fn a_header_with_a_wrong_checksum_is_not_mended() {
        let mut bytes = archive(true);
        // The directory's header follows the PAX header and its data.
        let dir = bytes.chunks(BLOCK).position(|b| b.starts_with(b"app\0")).unwrap() * BLOCK;
        bytes[dir + 150] ^= 1;
        assert_unchanged(&bytes);
        assert!(entries(&bytes).is_err());
    }

    #[test]
    fn numbers_and_pax_records_parse_as_in_tar_rs() {
        assert_eq!(octal(b"0000755\0"), Some(0o755));
        assert_eq!(octal(b" 755 \0\0\0"), Some(0o755));
        assert_eq!(octal(b"\0\0\0\0"), None);
        assert_eq!(number(&[0x80, 0, 0, 0, 0, 0, 1, 0]), Some(256));
        assert_eq!(number(&[0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1]), Some(513));
        assert_eq!(pax_size(b"20 path=a/b/c/d/e/f\n12 size=600\n"), Some(600));
        assert_eq!(pax_size(b"12 size=600\n11 size=10\n"), Some(600));
        assert_eq!(pax_size(b"28 mtime=1768240195.7895585\n\0\0\0"), None);
        assert_eq!(pax_size(b"99 size=1\n"), None);
        assert_eq!(pax_size(b"11 size=512"), None, "missing trailing newline");
        assert_eq!(pax_size(b"24 comment=a\n12 size=512\n"), None, "embedded newline breaks line length");
        assert_eq!(pax_size(b"11 foobar!\n12 size=512\n"), None, "record without '=' aborts parsing");
    }

    /// A reader that yields at most `step` bytes at a time, and `Interrupted`
    /// every other call, as a decompressor or pipe may.
    struct Trickle<'a> {
        bytes: &'a [u8],
        step: usize,
        tick: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.tick += 1;
            if self.tick.is_multiple_of(2) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let n = buf.len().min(self.step).min(self.bytes.len());
            buf[..n].copy_from_slice(&self.bytes[..n]);
            self.bytes = &self.bytes[n..];
            Ok(n)
        }
    }

    #[test]
    fn short_reads_and_interrupted_reads_stay_in_sync() {
        let raw = archive(true);
        let mut expected = Vec::new();
        GoNumbers::new(&raw[..]).read_to_end(&mut expected).unwrap();

        for step in [1, 7, 73, 511, 512, 513] {
            let mut r = GoNumbers::new(Trickle { bytes: &raw, step, tick: 0 });
            let mut got = Vec::new();
            let mut chunk = vec![0u8; step];
            loop {
                match r.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => got.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => panic!("step {step}: {e}"),
                }
            }
            assert_eq!(got, expected, "step {step}");
        }
    }

    #[test]
    fn pax_size_tracks_tar_rs_across_global_longname_and_padding() {
        let mut fake = header("fake", tar::EntryType::Directory, 0);
        blank(&mut fake);
        let mut real = header("after", tar::EntryType::Directory, 0);
        blank(&mut real);

        // 1. PAX `x` followed by GNU `L` longname: `x`'s size=512 still applies
        //    to the regular file after `L`, so its 512-byte payload (a blank-number
        //    header) is left untouched, while `real` after it is mended.
        let mut b = tar::Builder::new(Vec::new());
        b.append_pax_extensions([("size", &b"512"[..])]).unwrap();
        let long = format!("dir/{}", "l".repeat(120));
        let mut lhdr = tar::Header::new_gnu();
        lhdr.set_entry_type(tar::EntryType::GNULongName);
        lhdr.set_size(long.len() as u64 + 1);
        lhdr.set_cksum();
        let mut ldata = long.clone().into_bytes();
        ldata.push(0);
        b.append(&lhdr, &ldata[..]).unwrap();
        let mut bytes = b.into_inner().unwrap();
        bytes.truncate(bytes.len() - 2 * BLOCK);
        bytes.extend_from_slice(header("short", tar::EntryType::Regular, 0).as_bytes());
        let payload_at = bytes.len();
        bytes.extend_from_slice(fake.as_bytes());
        bytes.extend_from_slice(real.as_bytes());
        bytes.extend_from_slice(&[0u8; 2 * BLOCK]);

        let mut out = Vec::new();
        GoNumbers::new(&bytes[..]).read_to_end(&mut out).unwrap();
        assert_eq!(&out[payload_at..payload_at + BLOCK], fake.as_bytes(), "file payload after PAX x + GNU L must not be touched");
        let got = entries(&bytes).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, long);
        assert_eq!(got[0].2, fake.as_bytes());
        assert_eq!(got[1].0, "after");

        // 2. PAX `x` (size=512) followed by PAX global `g` (size=0): tar-rs
        //    yields `g` and drops `x`'s pax_extensions, so the next entry
        //    ("zero", header size=0) has 0 bytes of data, and `real` right
        //    after it is a header that must be mended.
        let mut b = tar::Builder::new(Vec::new());
        b.append_pax_extensions([("size", &b"512"[..])]).unwrap();
        let mut bytes = b.into_inner().unwrap();
        bytes.truncate(bytes.len() - 2 * BLOCK);
        let mut g = header("pax_global", tar::EntryType::XGlobalHeader, 0);
        g.set_cksum();
        bytes.extend_from_slice(g.as_bytes());
        bytes.extend_from_slice(header("zero", tar::EntryType::Regular, 0).as_bytes());
        bytes.extend_from_slice(real.as_bytes());
        bytes.extend_from_slice(&[0u8; 2 * BLOCK]);

        let got = entries(&bytes).unwrap();
        assert_eq!(got.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["pax_global", "zero", "after"]);

        // 3. PAX `x` whose unpadded size is 11 ("11 foo=bar\n"), with
        //    "12 size=512\n" hidden in the 512-byte block padding after byte 11:
        //    tar-rs reads only 11 bytes of `x`, so "zero" has size 0 and `real`
        //    right after it is a header that must be mended.
        let mut x = tar::Header::new_ustar();
        x.set_entry_type(tar::EntryType::XHeader);
        x.set_size(11);
        x.set_cksum();
        let mut xblock = [0u8; BLOCK];
        xblock[..23].copy_from_slice(b"11 foo=bar\n12 size=512\n");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(x.as_bytes());
        bytes.extend_from_slice(&xblock);
        bytes.extend_from_slice(header("zero", tar::EntryType::Regular, 0).as_bytes());
        bytes.extend_from_slice(real.as_bytes());
        bytes.extend_from_slice(&[0u8; 2 * BLOCK]);

        let got = entries(&bytes).unwrap();
        assert_eq!(got.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["zero", "after"]);
    }

    #[test]
    fn base256_size_and_symlink_with_nonzero_size_keep_payload_untouched() {
        let mut fake = header("fake", tar::EntryType::Directory, 0);
        blank(&mut fake);
        let mut real = header("after", tar::EntryType::Directory, 0);
        blank(&mut real);

        // 1. Regular file with GNU base-256 size = 512 holding `fake` as data.
        let mut h256 = header("big", tar::EntryType::Regular, 0);
        h256.as_mut_bytes()[124..136].copy_from_slice(&[0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0]);
        h256.set_cksum();

        // 2. Symlink (`2`) with non-zero size = 512: tar-rs advances `self.next`
        //    past the 512-byte data block (`fake`), so GoNumbers must treat it
        //    as data and not mutate it, then mend `real` after it.
        let mut sym = header("sym", tar::EntryType::Symlink, 512);
        sym.set_link_name("target").unwrap();
        sym.set_cksum();

        // 3. Character device (`3`) with empty mode, uid, gid, size, mtime,
        //    devmajor and devminor.
        let mut chr = header("null", tar::EntryType::Char, 0);
        {
            let b = chr.as_mut_bytes();
            b[100..148].fill(0);
            b[329..345].fill(0);
            let sum = format!("{:06o}\0 ", checksum(b));
            b[148..156].copy_from_slice(sum.as_bytes());
        }

        let mut bytes = Vec::new();
        bytes.extend_from_slice(h256.as_bytes());
        let p1 = bytes.len();
        bytes.extend_from_slice(fake.as_bytes());
        bytes.extend_from_slice(sym.as_bytes());
        let p2 = bytes.len();
        bytes.extend_from_slice(fake.as_bytes());
        bytes.extend_from_slice(chr.as_bytes());
        bytes.extend_from_slice(real.as_bytes());
        bytes.extend_from_slice(&[0u8; 2 * BLOCK]);

        let mut out = Vec::new();
        GoNumbers::new(&bytes[..]).read_to_end(&mut out).unwrap();
        assert_eq!(&out[p1..p1 + BLOCK], fake.as_bytes(), "base-256 file payload must not be mutated");
        assert_eq!(&out[p2..p2 + BLOCK], fake.as_bytes(), "symlink skipped data block must not be mutated");

        let mut a = tar::Archive::new(GoNumbers::new(&bytes[..]));
        let mut names = Vec::new();
        for e in a.entries().unwrap() {
            let e = e.unwrap();
            if e.header().entry_type().is_character_special() {
                assert_eq!(e.header().device_major().unwrap(), Some(0));
                assert_eq!(e.header().device_minor().unwrap(), Some(0));
            }
            names.push(e.path().unwrap().to_string_lossy().into_owned());
        }
        assert_eq!(names, ["big", "sym", "null", "after"]);
    }

    #[test]
    fn gnu_sparse_extended_headers_and_data_stay_in_sync() {
        let mut fake = header("fake", tar::EntryType::Directory, 0);
        blank(&mut fake);
        let mut real = header("after", tar::EntryType::Directory, 0);
        blank(&mut real);

        // GNU sparse header ('S') with isextended = 1 (offset 482), two
        // GnuExtSparseHeader blocks (first with offset 504 = 1, second with 0),
        // and 1 block (512 bytes) of sparse data holding `fake`.
        let mut sp = tar::Header::new_gnu();
        sp.set_path("sparse.bin").unwrap();
        sp.set_entry_type(tar::EntryType::GNUSparse);
        sp.set_mode(0o644);
        sp.set_uid(0);
        sp.set_gid(0);
        sp.set_mtime(1);
        sp.set_size(512);
        {
            let gnu = sp.as_gnu_mut().unwrap();
            gnu.sparse[0].set_offset(0);
            gnu.sparse[0].set_length(512);
            gnu.set_is_extended(true);
            gnu.set_real_size(512);
        }
        sp.set_cksum();

        let mut ext1 = [0u8; BLOCK];
        ext1[504] = 1;
        let ext2 = [0u8; BLOCK];

        let mut bytes = Vec::new();
        bytes.extend_from_slice(sp.as_bytes());
        bytes.extend_from_slice(&ext1);
        bytes.extend_from_slice(&ext2);
        let payload_at = bytes.len();
        bytes.extend_from_slice(fake.as_bytes());
        bytes.extend_from_slice(real.as_bytes());
        bytes.extend_from_slice(&[0u8; 2 * BLOCK]);

        let mut out = Vec::new();
        GoNumbers::new(&bytes[..]).read_to_end(&mut out).unwrap();
        assert_eq!(&out[payload_at..payload_at + BLOCK], fake.as_bytes(), "sparse file payload must not be mutated");

        let got = entries(&bytes).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "sparse.bin");
        assert_eq!(got[0].2, fake.as_bytes());
        assert_eq!(got[1].0, "after");
    }

    #[test]
    fn leading_nuls_before_octal_digits_parse_as_in_go() {
        // #993: Go's archive/tar trims both spaces and NULs from the left of
        // numeric fields (`\0\0\00644\0` -> 0o644), whereas tar-rs stops at the
        // first NUL and reads 0.
        let mut h = tar::Header::new_gnu();
        h.set_path("hello.txt").unwrap();
        h.set_entry_type(tar::EntryType::Regular);
        h.as_mut_bytes()[100..108].copy_from_slice(b"\x00\x00\x000644\x00");
        h.as_mut_bytes()[108..116].copy_from_slice(b"\x00\x0001750\x00");
        h.as_mut_bytes()[116..124].copy_from_slice(b"\x00\x0001750\x00");
        h.as_mut_bytes()[124..136].copy_from_slice(b"\x00\x00\x00\x00\x00\x00\x00\x00005\x00");
        h.as_mut_bytes()[136..148].copy_from_slice(b"\x000000001750\x00");
        h.set_cksum();

        let mut bytes = Vec::new();
        bytes.extend_from_slice(h.as_bytes());
        let mut payload = [0u8; BLOCK];
        payload[..5].copy_from_slice(b"world");
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(&[0u8; 2 * BLOCK]);

        let mut archive = tar::Archive::new(GoNumbers::new(&bytes[..]));
        let mut list = archive.entries().unwrap();
        let mut entry = list.next().unwrap().unwrap();
        assert_eq!(entry.header().mode().unwrap(), 0o644);
        assert_eq!(entry.header().uid().unwrap(), 0o1750);
        assert_eq!(entry.header().gid().unwrap(), 0o1750);
        assert_eq!(entry.header().size().unwrap(), 5);
        assert_eq!(entry.header().mtime().unwrap(), 0o1750);
        let mut body = Vec::new();
        entry.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"world");
        assert!(list.next().is_none());
    }

    #[test]
    fn pax_xattrs_with_embedded_newlines_and_posix_acl_unpack_cleanly() {
        // #1068: POSIX ACL for gid 10 encodes 0x0a 00 00 00, and xattr values
        // may hold newlines, NULs, `=`, and spoofed `\n13 path=evil` text.
        let acl_gid_10: &[u8] = &[
            0x02, 0x00, 0x00, 0x00, // ACL_EA_VERSION
            0x01, 0x00, 0x07, 0x00, 0xff, 0xff, 0xff, 0xff, // ACL_USER_OBJ rwx
            0x08, 0x00, 0x05, 0x00, 0x0a, 0x00, 0x00, 0x00, // ACL_GROUP gid=10 r-x
            0x10, 0x00, 0x05, 0x00, 0xff, 0xff, 0xff, 0xff, // ACL_MASK r-x
            0x20, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, // ACL_OTHER ---
        ];
        let spoof_val = b"a\nb\x00=z\n13 path=evil\n12 size=999";

        let mut b = tar::Builder::new(Vec::new());
        // Entry 1: directory `var/log/journal` with binary ACL + user.test + mtime + uid/gid.
        b.append_pax_extensions([
            ("SCHILY.xattr.system.posix_acl_access", acl_gid_10),
            ("SCHILY.xattr.trusted.overlay.opaque", &b"y\nnope"[..]),
            ("SCHILY.xattr.user.test", &b"a\nb"[..]),
            ("mtime", &b"1700000000.25"[..]),
            ("uid", &b"3000000"[..]),
            ("gid", &b"3000001"[..]),
        ])
        .unwrap();
        let d = header("var/log/journal", tar::EntryType::Directory, 0);
        b.append(&d, io::empty()).unwrap();

        // Entry 2: regular file with spoofed path/size inside xattr value before real uid/gid/size,
        // plus a GNU long name in between `x` and the file header.
        b.append_pax_extensions([
            ("SCHILY.xattr.user.spoof", &spoof_val[..]),
            ("uid", &b"4242424"[..]),
            ("gid", &b"4242425"[..]),
            ("size", &b"7"[..]),
        ])
        .unwrap();
        let mut f = header("real/file.txt", tar::EntryType::Regular, 0);
        f.set_cksum();
        let mut raw = b.into_inner().unwrap();
        raw.truncate(raw.len() - 2 * BLOCK);
        raw.extend_from_slice(f.as_bytes());
        let mut fblock = [0u8; BLOCK];
        fblock[..7].copy_from_slice(b"payload");
        raw.extend_from_slice(&fblock);
        // Entry 3: plain file with no PAX header, proving slot resets to None.
        raw.extend_from_slice(header("plain.txt", tar::EntryType::Regular, 0).as_bytes());
        raw.extend_from_slice(&[0u8; 2 * BLOCK]);

        // Test under 1-byte short reads as well as whole-block reads.
        struct ShortReads<'a> {
            bytes: &'a [u8],
            step: usize,
        }
        impl Read for ShortReads<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = buf.len().min(self.step).min(self.bytes.len());
                buf[..n].copy_from_slice(&self.bytes[..n]);
                self.bytes = &self.bytes[n..];
                Ok(n)
            }
        }

        for step in [1usize, 13, 512, 4096] {
            let slot: RawPaxSlot = Rc::new(RefCell::new(None));
            let reader = ShortReads { bytes: &raw, step };
            let mut ar = tar::Archive::new(GoNumbers::with_pax(reader, Rc::clone(&slot)));
            let mut items = Vec::new();
            for entry in ar.entries().unwrap() {
                let mut e = entry.unwrap_or_else(|err| panic!("step {step}: {err}"));
                let px = slot.borrow_mut().take();
                let xattrs = match px.as_deref() {
                    Some(bytes) => pax_xattrs(bytes, |n| !n.starts_with(b"trusted.")).unwrap(),
                    None => Vec::new(),
                };
                let mut body = Vec::new();
                e.read_to_end(&mut body).unwrap();
                items.push((
                    e.path().unwrap().to_string_lossy().into_owned(),
                    e.header().uid().unwrap(),
                    e.header().gid().unwrap(),
                    body,
                    xattrs,
                ));
            }
            assert_eq!(items.len(), 3, "step {step}");
            assert_eq!(items[0].0, "var/log/journal");
            assert_eq!((items[0].1, items[0].2), (3_000_000, 3_000_001));
            assert_eq!(
                items[0].4,
                vec![
                    (CString::new("system.posix_acl_access").unwrap(), acl_gid_10.to_vec()),
                    (CString::new("user.test").unwrap(), b"a\nb".to_vec()),
                ]
            );
            assert_eq!(items[1].0, "real/file.txt", "embedded path=evil in xattr value must not spoof path");
            assert_eq!((items[1].1, items[1].2), (4_242_424, 4_242_425));
            assert_eq!(items[1].3, b"payload");
            assert_eq!(items[1].4, vec![(CString::new("user.spoof").unwrap(), spoof_val.to_vec())]);
            assert_eq!(items[2].0, "plain.txt");
            assert!(items[2].4.is_empty());
        }

        // Genuinely malformed PAX records are cleanly rejected without panic or overflow.
        for bad in [
            &b"99 SCHILY.xattr.user.test=a\nb\n"[..],
            &b"0 SCHILY.xattr.user.test=a\n"[..],
            &b"99999999999999999999999999999999 SCHILY.xattr.user.test=a\n"[..],
            &b"12 no_equals\n"[..],
            &b"28 SCHILY.xattr.user.test=abcX"[..],
            &b"29 SCHILY.xattr.user\0bad=abc\n"[..],
        ] {
            assert!(pax_xattrs(bad, |_| true).is_err(), "expected error for {bad:?}");
        }
    }
}
