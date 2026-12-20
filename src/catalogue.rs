//! The Accessories app's firmware catalogue ("pc_ga" service contract).
//!
//! The app reads it from the public short link `https://aka.ms/xboxaccessoriesfwcdnpcga` (a 301 to a JSON file on
//! Microsoft's Azure Front Door, no sign-in). XPadZap does the same and nothing else: no other site is asked
//! what firmware exists. Shape (seen in a real network capture):
//!   { "g":"pc_ga", "v":"1.0.0.23", "p":"<base url of the firmware files>",
//!     "d":[ { "__n":"merl", "id":"045E_0B12", "f":[ {"__t":"beta","p":"<file name>"} ], "req":[{"v":"5.9.2709.0"}] }, ... ] }
//! The catalogue only lists the NEWEST image per model. Everything coming out of it is untrusted text until it has
//! passed `file_name_ok`, `base_ok`, the sha256 in the file name and the image layout checks.
use serde::{Deserialize, Serialize};
use std::io::Read;

pub const ENTRY_URL: &str = "https://aka.ms/xboxaccessoriesfwcdnpcga";

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct Catalogue {
    #[serde(default)] pub g: String,
    #[serde(default)] pub v: String,
    pub p: String,
    #[serde(default)] pub d: Vec<Device>,
}
#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct Device {
    #[serde(rename = "__n", default)] pub name: String,
    #[serde(default)] pub id: String,
    #[serde(default)] pub f: Vec<File>,
    #[serde(default)] pub req: Option<serde_json::Value>,
}
#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct File {
    #[serde(rename = "__t", default)] pub kind: Option<String>,
    pub p: String,
}

pub fn parse(text: &str) -> Result<Catalogue, String> {
    let c: Catalogue = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !base_ok(&c.p) { return Err("the catalogue points at a download address XPadZap does not trust".into()); }
    Ok(c)
}

/// The firmware base address must be https and on Microsoft's content network (the same hosts the app itself allows).
pub fn base_ok(p: &str) -> bool {
    let rest = match p.strip_prefix("https://") { Some(r) => r, None => return false };
    if rest.contains(['?', '#', '\\', ' ']) || !p.ends_with('/') { return false; }
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-') { return false; }
    if host.starts_with('.') || host.contains("..") { return false; }
    host.ends_with(".azurefd.net") || host.ends_with(".xboxlive.com")
}

/// A catalogue file name becomes a path on the user's disk and part of a URL, so it must be a plain
/// `NAME_VID_PID..._v_a_b_c_d_h_<hash>.bin` and nothing else.
pub fn file_name_ok(n: &str) -> bool {
    n.len() < 200 && n.ends_with(".bin")
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '='))
        && !n.contains("..") && parse_name(n).is_some()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameInfo { pub code: String, pub vid: u16, pub pid: u16, pub major: u16, pub minor: u16, pub build: u32 }

/// `CRET_045E_02EA_v_5_23_6_0_h_<base64url sha256>.bin`, `ORRE_045E_0B17-cc-OE_v_0_0_9_50_h_...`
pub fn parse_name(name: &str) -> Option<NameInfo> {
    let stem = name.strip_suffix(".bin")?;
    let (left, _hash) = stem.rsplit_once("_h_")?;
    let (head, ver) = left.split_once("_v_")?;
    let mut hp = head.split('_');
    let code = hp.next()?.to_string();
    let vid = u16::from_str_radix(hp.next()?, 16).ok()?;
    let pidpart = hp.next()?;
    if hp.next().is_some() { return None; }
    let pid = u16::from_str_radix(pidpart.get(..4)?, 16).ok()?;
    let mut vp = ver.split('_');
    let major: u16 = vp.next()?.parse().ok()?;
    let minor: u16 = vp.next()?.parse().ok()?;
    let build: u32 = vp.next()?.parse().ok()?;
    let _rev: u32 = vp.next()?.parse().ok()?;
    if vp.next().is_some() || code.is_empty() { return None; }
    Some(NameInfo { code, vid, pid, major, minor, build })
}

/// Every file name in the catalogue that is plausible and safe to handle (duplicates removed).
pub fn files(c: &Catalogue) -> Vec<(String, NameInfo)> {
    let mut out: Vec<(String, NameInfo)> = Vec::new();
    for d in &c.d { for f in &d.f {
        if !file_name_ok(&f.p) || out.iter().any(|(n, _)| *n == f.p) { continue; }
        if let Some(i) = parse_name(&f.p) { out.push((f.p.clone(), i)); }
    } }
    out
}

/// A filename describes the image, not the list of compatible devices. In
/// pc_ga, scufmerl (2E95_0504) also references a MERL_045E_0B12 image.
/// Never infer that this is an offer for Microsoft's Series controller.
/// Keep `files` for the unfiltered catalogue listing and bulk download.
pub fn for_model(c: &Catalogue, model: &crate::known::Model) -> Vec<(String, NameInfo)> {
    let id = format!("045E_{:04X}", model.pid);
    let mut out = Vec::new();
    for d in &c.d {
        if !d.id.eq_ignore_ascii_case(&id) || !d.name.eq_ignore_ascii_case(model.code) { continue; }
        for f in &d.f {
            if !file_name_ok(&f.p) || crate::image::expected_sha256_from_name(&f.p).is_none() { continue; }
            let Some(i) = parse_name(&f.p) else { continue };
            if (i.vid, i.pid) == (0x045e, model.pid) && i.code == model.code {
                out.push((f.p.clone(), i));
            }
        }
    }
    out
}

pub fn url_for(c: &Catalogue, file: &str) -> String { format!("{}{}", c.p, file) }

/// Asks Microsoft for the current catalogue (follows the short link's redirect). Returns the raw text and the parsed catalogue.
pub fn fetch_live() -> Result<(String, Catalogue), String> { fetch_from(ENTRY_URL, true) }

/// Where the list may finally come from after the short link's redirect(s): https only, Microsoft's own networks.
pub fn final_host_ok(url: &str) -> bool {
    let rest = match url.strip_prefix("https://") { Some(r) => r, None => return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.contains('@') && !host.contains(':')
        && ["azurefd.net", "microsoft.com", "xboxlive.com", "aka.ms"].iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Adds a plain hint to network errors people can fix themselves (a wrong clock breaks secure connections; so does a network that rewrites them).
pub fn net_err_hint(e: &ureq::Error) -> String {
    let s = e.to_string();
    let lo = s.to_lowercase();
    if lo.contains("cert") || lo.contains("tls") || lo.contains("expired") || lo.contains("notvalidyet") || lo.contains("unknownissuer") || lo.contains("handshake") {
        format!("{s} (check that the date and time on this computer are right; a work or school network can also block secure connections)")
    } else if lo.contains("dns") || lo.contains("lookup") || lo.contains("resolve") || lo.contains("name or service") {
        format!("{s} (check the internet connection and the DNS settings)")
    } else {
        s
    }
}

fn fetch_from(url: &str, strict: bool) -> Result<(String, Catalogue), String> {
    let resp = ureq::get(url)
        .set("Accept", "application/json")
        .set("Cache-Control", "no-cache")
        .timeout(std::time::Duration::from_secs(12))
        .call().map_err(|e| format!("could not reach Microsoft's firmware list: {}", net_err_hint(&e)))?;
    if strict && !final_host_ok(resp.get_url()) { return Err("Microsoft's short link led somewhere XPadZap does not trust, so the list was not used".into()); }
    let mut body = String::new();
    resp.into_reader().take(1_000_000).read_to_string(&mut body).map_err(|e| format!("the firmware list download was cut off: {e}"))?;
    let c = parse(body.trim_start_matches('\u{feff}'))?;
    if c.d.is_empty() { return Err("Microsoft's firmware list came back empty".into()); }
    Ok((body, c))
}

#[cfg(test)]
mod tests {
    use super::*;
    const REAL: &str = include_str!("../tests/golden/catalogue.json");
    #[test]
    fn real_catalogue_parses() {
        let c = parse(REAL).unwrap();
        assert_eq!(c.g, "pc_ga");
        assert_eq!(c.d.len(), 11);
        let f = files(&c);
        assert!(f.iter().any(|(n, i)| n.starts_with("MERL_045E_0B12_v_5_23_6_0_h_") && i.pid == 0x0b12 && (i.major, i.minor, i.build) == (5, 23, 6)));
        assert!(f.iter().any(|(_, i)| i.code == "ORRE" && i.pid == 0x0b17));
        assert_eq!(f.len(), 10, "dura appears twice with one file");
    }
    #[test]
    fn attribution_requires_both_the_parent_and_the_file_to_match() {
        let mut c = parse(REAL).unwrap();
        let model = crate::known::model_for_pid(0x0b12).unwrap();
        let offered = for_model(&c, model);
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].0, model.fws[0].file);
        let merl = c.d.iter_mut().find(|d| d.name == "merl").unwrap();
        merl.id = "2E95_0504".into();
        assert!(for_model(&c, model).is_empty());
    }

    #[test]
    fn fetch_follows_the_short_link_redirect() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            for i in 0..2 {
                let (mut c, _) = l.accept().unwrap();
                let mut buf = [0u8; 2048]; let n = c.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                assert!(req.to_lowercase().contains("accept: application/json"), "{req}");
                if i == 0 { write!(c, "HTTP/1.1 301 Moved Permanently\r\nLocation: http://127.0.0.1:{port}/accessories/M/x.json\r\nContent-Length: 0\r\n\r\n").unwrap(); }
                else { write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", REAL.len(), REAL).unwrap(); }
            }
        });
        let (_, c) = fetch_from(&format!("http://127.0.0.1:{port}/xboxaccessoriesfwcdnpcga"), false).unwrap();
        assert_eq!(c.v, "1.0.0.23");
        h.join().unwrap();
    }
    #[test]
    fn final_address_must_be_https_and_microsoft() {
        assert!(final_host_ok("https://xbaccessories-bhf7bsbfgxdpbrg4.b02.azurefd.net/accessories/M/PC_GA_x.json"));
        assert!(final_host_ok("https://aka.ms/x"));
        assert!(!final_host_ok("http://xbaccessories-bhf7bsbfgxdpbrg4.b02.azurefd.net/a.json"));
        assert!(!final_host_ok("https://evil.example.com/a.json"));
        assert!(!final_host_ok("https://aka.ms.evil.example.com/a.json"));
        assert!(!final_host_ok("https://x.azurefd.net@evil.example.com/a.json"));
        assert!(!final_host_ok("https://evilazurefd.net/a.json"));
    }
    #[test]
    fn strict_mode_rejects_plain_http_even_from_a_friendly_server() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || { let (mut c, _) = l.accept().unwrap(); let mut b = [0u8; 1024]; let _ = c.read(&mut b);
            write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", REAL.len(), REAL).unwrap(); });
        assert!(fetch_from(&format!("http://127.0.0.1:{port}/x"), true).is_err());
        h.join().unwrap();
    }
    #[test]
    fn name_parse() {
        let i = parse_name("CRET_045E_02EA_v_3_1_1221_0_h_jTiIiA-dTfNAZIUbSuoMSX27Ig0xbGGxBRXtY1vHBbg=.bin").unwrap();
        assert_eq!((i.vid, i.pid, i.major, i.minor, i.build), (0x045e, 0x02ea, 3, 1, 1221));
        assert!(parse_name("../../evil.bin").is_none());
        assert!(parse_name("CRET_045E_02EA_v_5_23_h_x.bin").is_none());
    }
    #[test]
    fn hostile_names_and_bases_rejected() {
        assert!(!file_name_ok("../CRET_045E_02EA_v_5_23_6_0_h_AZDo_HtQUW8EyQpUwUP66UomNyKFDktVpGrJvaXjcR0=.bin"));
        assert!(!file_name_ok("a/CRET_045E_02EA_v_5_23_6_0_h_AZDo_HtQUW8EyQpUwUP66UomNyKFDktVpGrJvaXjcR0=.bin"));
        assert!(file_name_ok("CRET_045E_02EA_v_5_23_6_0_h_AZDo_HtQUW8EyQpUwUP66UomNyKFDktVpGrJvaXjcR0=.bin"));
        assert!(base_ok("https://xbaccessories-bhf7bsbfgxdpbrg4.b02.azurefd.net/accessories/FW/"));
        assert!(!base_ok("http://xbaccessories-bhf7bsbfgxdpbrg4.b02.azurefd.net/accessories/FW/"));
        assert!(!base_ok("https://evil.example.com/accessories/FW/"));
        assert!(!base_ok("https://x.azurefd.net@evil.example.com/FW/"));
        assert!(!base_ok("https://evil.example.com/.azurefd.net/"));
        assert!(!base_ok("https://evil.example?.azurefd.net/"), "a ? must not hide the real host");
        assert!(!base_ok("https://evil.example#.azurefd.net/"));
        assert!(!base_ok("https://evil.example\\.azurefd.net/"));
        assert!(!base_ok("https://.azurefd.net/FW/"));
        assert!(!base_ok("https://xbaccessories-bhf7bsbfgxdpbrg4.b02.azurefd.net/FW/?x=1/"));
        assert!(base_ok("https://xbaccessories-bhf7bsbfgxdpbrg4.b02.azurefd.net/accessories/M/"));
        assert!(parse(r#"{"p":"https://evil.example.com/","d":[]}"#).is_err());
    }
}
