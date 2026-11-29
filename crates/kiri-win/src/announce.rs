//! A release's announcement: the feed's `announce` object, a short list of
//! parts (image, title, text, figures, command, list, note, button) that the
//! window draws itself. No page is loaded. An image part either carries its
//! picture (`data`, for a small one) or names a file under Kiri's download
//! address with its SHA-256 (`src`, `sha256`): that file is fetched here,
//! checked, and handed to the window as a `data:` address, the only kind its
//! content policy shows. An image that cannot be had is left out, and the
//! words still show. The same rules as the Mac and Linux window
//! (`kiri/src/ui/announce.rs`).

// The fetch is Windows'; the rules are tested everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

use std::io;
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::update::Release;

const HOST: &str = "https://download.runkiri.com/";
/// The biggest picture accepted.
const MAX_IMAGE: u64 = 1 << 20;
/// The last picture fetched and checked, by its SHA-256: the 6-hourly check
/// finds the same release again and need not fetch it again.
static LAST: Mutex<Option<(String, String)>> = Mutex::new(None);

/// `http://127.0.0.1:<port>/` when the feed is a test feed on this machine
/// (`KIRI_UPDATE_URL`): its pictures may come from the same place.
fn loopback_base(feed: Option<&str>) -> Option<String> {
    let feed = feed?.trim();
    let rest = feed.strip_prefix("http://127.0.0.1:").or_else(|| feed.strip_prefix("http://localhost:"))?;
    let port = rest.split('/').next()?;
    (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).then(|| format!("{}{port}/", &feed[..feed.len() - rest.len()]))
}

/// Whether a picture may be fetched from `src`: a plain path under Kiri's
/// download address, or under a local test feed.
fn src_ok(src: &str, feed: Option<&str>) -> bool {
    let path_ok = |rest: &str| !rest.is_empty() && !rest.contains("..") && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b));
    src.strip_prefix(HOST).is_some_and(path_ok) || loopback_base(feed).is_some_and(|base| src.strip_prefix(base.as_str()).is_some_and(path_ok))
}

/// What kind of picture the bytes are, from how they start.
fn mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    let head = head.trim_start_matches('\u{feff}').trim_start();
    (head.starts_with("<svg") || (head.starts_with("<?xml") && head.contains("<svg"))).then_some("image/svg+xml")
}

/// The picture as a `data:` address, when it is the one the feed promised.
fn data_url(bytes: &[u8], sha256: &str) -> Option<String> {
    let sum: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    if sha256.trim().is_empty() || !sum.eq_ignore_ascii_case(sha256.trim()) {
        return None;
    }
    Some(format!("data:{};base64,{}", mime(bytes)?, b64(bytes)))
}

fn b64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { A[n as usize & 63] as char } else { '=' });
    }
    out
}

/// The picture at `src` as a `data:` address: from an allowed place, and the
/// one the feed promised.
fn picture(src: &str, sha256: &str, feed: Option<&str>, fetch: &dyn Fn(&str, u64) -> io::Result<Vec<u8>>) -> Option<String> {
    if !src_ok(src, feed) {
        return None;
    }
    let want = sha256.trim().to_ascii_lowercase();
    if let Some((sum, data)) = LAST.lock().ok()?.as_ref()
        && *sum == want
    {
        return Some(data.clone());
    }
    let data = data_url(&fetch(src, MAX_IMAGE).ok()?, &want)?;
    *LAST.lock().ok()? = Some((want, data.clone()));
    Some(data)
}

/// Fetches and checks the pictures of `release`'s announcement. Windows
/// fetches over HTTPS only (curl's `--proto`), so a local test feed's
/// pictures are not taken here: no feed is passed to the rules.
#[cfg(windows)]
pub fn prepare(release: &mut Release) {
    prepare_with(release, None, &crate::update::fetch_small);
}

fn prepare_with(release: &mut Release, feed: Option<&str>, fetch: &dyn Fn(&str, u64) -> io::Result<Vec<u8>>) {
    let Some(blocks) = release.announce.as_mut().and_then(|a| a.get_mut("blocks")).and_then(|b| b.as_array_mut()) else {
        return;
    };
    // One picture: the window draws the first, so no other is fetched or sent.
    let mut pictures = 0;
    blocks.retain_mut(|b| {
        if b["type"] != "image" {
            return true;
        }
        pictures += 1;
        if pictures > 1 {
            return false;
        }
        let Some(src) = b["src"].as_str().map(str::to_owned) else {
            // The picture is in the feed itself; the window checks its form.
            return b["data"].is_string();
        };
        let sha = b["sha256"].as_str().unwrap_or_default().to_owned();
        match picture(&src, &sha, feed, fetch) {
            Some(data) => {
                b["data"] = data.into();
                true
            }
            None => {
                false
            }
        }
    });
}

/// Once per version, after an update: the announcement the feed carries for
/// the Kiri now running.
#[cfg(windows)]
pub fn after_update(mut r: Release) {
    let current = env!("CARGO_PKG_VERSION");
    if crate::engine::prefs()["announceSeen"].as_str() == Some(current) || r.version != current || r.announce.is_none() {
        return;
    }
    prepare(&mut r);
    crate::engine::emit(serde_json::json!({"type": "announce", "release": r}).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn release(announce: serde_json::Value) -> Release {
        Release { version: "0.3.0".into(), announce: Some(announce), ..Release::default() }
    }

    #[test]
    fn pictures_come_only_from_kiris_downloads_or_a_local_test_feed() {
        assert!(src_ok("https://download.runkiri.com/announce/0.3.0/forge.png", None));
        assert!(src_ok("http://127.0.0.1:4731/forge.png", Some("http://127.0.0.1:4731/latest-mac-arm64.json")));
        for bad in [
            "https://download.runkiri.com/",
            "https://download.runkiri.com/a/../b.png",
            "https://download.runkiri.com/a.png?x=1",
            "https://download.runkiri.com.evil.example/a.png",
            "http://download.runkiri.com/a.png",
            "https://example.com/a.png",
            "http://127.0.0.1:4731/forge.png",
            "file:///etc/passwd",
        ] {
            assert!(!src_ok(bad, None), "{bad}");
        }
        assert!(!src_ok("http://127.0.0.1:9/forge.png", Some("http://127.0.0.1:4731/latest.json")));
        assert!(!src_ok("http://127.0.0.1:4731/forge.png", Some("https://download.runkiri.com/latest.json")));
    }

    #[test]
    fn a_checked_picture_becomes_a_data_address_and_others_are_left_out() {
        let serve = |url: &str, _: u64| Ok(if url.ends_with("not-a-picture.png") { b"<html>".to_vec() } else { PNG.to_vec() });
        let one = |image: serde_json::Value| {
            let mut r = release(serde_json::json!({"style": "wide", "blocks": [image, {"type": "title", "text": "Kiri Forge"}]}));
            prepare_with(&mut r, None, &serve);
            r.announce.unwrap()["blocks"].as_array().unwrap().clone()
        };
        // Refused ones first: a picture already checked is kept by its sum, never by its address.
        for bad in [
            serde_json::json!({"type": "image", "src": "https://download.runkiri.com/wrong-sum.png", "sha256": "00"}),
            serde_json::json!({"type": "image", "src": "https://download.runkiri.com/no-sum.png"}),
            serde_json::json!({"type": "image", "src": "https://download.runkiri.com/not-a-picture.png", "sha256": sha(b"<html>")}),
            serde_json::json!({"type": "image", "src": "https://example.com/a.png", "sha256": sha(PNG)}),
        ] {
            let blocks = one(bad.clone());
            assert_eq!((blocks.len(), blocks[0]["type"].as_str()), (1, Some("title")), "{bad}");
        }
        let blocks = one(serde_json::json!({"type": "image", "src": "https://download.runkiri.com/a.png", "sha256": sha(PNG).to_uppercase()}));
        assert!(blocks[0]["data"].as_str().unwrap().starts_with("data:image/png;base64,"), "{blocks:?}");
        assert_eq!(blocks[1]["type"], "title");
        // Once checked, the same picture from somewhere else is still refused.
        assert_eq!(one(serde_json::json!({"type": "image", "src": "https://example.com/a.png", "sha256": sha(PNG)})).len(), 1);
        // A picture in the feed itself is left for the window to check; a second picture is dropped.
        let mut r = release(serde_json::json!({"style": "narrow", "blocks": [
            {"type": "image", "data": "data:image/svg+xml;base64,PHN2Zy8+"},
            {"type": "image", "src": "https://download.runkiri.com/a.png", "sha256": sha(PNG)},
        ]}));
        prepare_with(&mut r, None, &serve);
        let blocks = r.announce.unwrap()["blocks"].as_array().unwrap().clone();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["data"], "data:image/svg+xml;base64,PHN2Zy8+");
    }

    #[test]
    fn base64_pads_every_length() {
        assert_eq!((b64(b""), b64(b"f"), b64(b"fo"), b64(b"foo"), b64(b"foob")), (String::new(), "Zg==".into(), "Zm8=".into(), "Zm9v".into(), "Zm9vYg==".into()));
    }

    #[test]
    fn kinds_are_told_from_the_bytes() {
        assert_eq!(mime(PNG), Some("image/png"));
        assert_eq!(mime(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(mime(b"<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>"), Some("image/svg+xml"));
        assert_eq!(mime(b"<html><svg/></html>"), None);
    }
}
