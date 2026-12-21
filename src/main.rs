mod api;
mod catalogue;
mod gip;
mod image;
mod known;
mod link;
mod pad;
#[allow(dead_code)]
mod proto;
mod usb;

use serde_json::json;
use std::io::Read;

const HELP: &str = concat!("xpadzap ", env!("CARGO_PKG_VERSION"), " (Series fork, experimental) - Xbox accessory firmware tool
  Normal builds cannot write firmware. Exact checks, probe and flash --dry-run
  can detach the driver and restart the controller. Input may not return.

USAGE
  xpadzap capabilities                  JSON: engine version, protocol and write capability (no device access)
  xpadzap status                        JSON: USB discovery, candidate files and unresolved updates
  xpadzap refresh                       ask Microsoft for the current firmware list (aka.ms/xboxaccessoriesfwcdnpcga) and keep a copy
  xpadzap download <file>               download + verify one firmware file (used by the app)
  xpadzap manual <file.bin>             JSON: is this file usable for the connected controller (used by the app)
  xpadzap pad [pid | --device ID]       controller tester stream (used by the app)
  xpadzap version [--device ID [--for-confirmation]]   read exact versions and restart the controller
                                        ID from status: BUS:ADDRESS:045e:PID:MAJOR.MINOR
                                        --for-confirmation is for One S and Series 1914 GUI consent only
  xpadzap probe [file.bin]              compare firmware versions and restart; writes no firmware
  xpadzap list                          show connected Microsoft USB devices and their firmware version
  xpadzap inspect <file.bin>            check a firmware file: hash vs. its name, stages, flash addresses
  xpadzap recovery-check <file.bin>     offline Series 1914 failure analysis; no USB, writes or journal changes
  xpadzap catalogue <FirmwareMetadata.json | live>   list what the catalogue offers (live = fetch it now)
  xpadzap fetch <FirmwareMetadata.json> <outdir>   download every file in the catalogue and verify its hash
                                     (files are Microsoft's: for personal use, never redistribute)
  xpadzap flash <file.bin> --expect A.B.C [--allow-unverified] [--dry-run] [--experimental-series-1914]
                                     test build only; --dry-run checks without writing firmware
                                     all writes require a stable USB port and readable serial
                                     Series 1914 writes require --experimental-series-1914, --allow-unverified
                                     and --expect 5.23.6. Healthy 5.9.2709 only. Single-pass upgrade untested;
                                     recovery may require Windows.
                                     GUI: --confirmed-device BUS:ADDRESS:PID:A.B.C:stdin-v1 (proof via stdin)
");

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(args) = args.iter().map(|arg| arg.to_str()).collect::<Option<Vec<_>>>() else {
        std::process::exit(reject("command arguments must be valid UTF-8"));
    };
    let code = match args.as_slice() {
        [] | ["help" | "-h" | "--help"] => { print!("{HELP}"); 0 }
        ["capabilities"] => { println!("{}", api::capabilities()); 0 }
        ["status"] => { println!("{}", api::status()); 0 }
        ["refresh"] => api::refresh(),
        ["download", file] if positional(file) => api::download(file),
        ["manual", file] if positional(file) => api::manual(file),
        ["pad"] => controller_operation(|| pad::run(pad::Target::Any)),
        ["pad", pid] if (1..=4).contains(&pid.len()) && pid.bytes().all(|b| b.is_ascii_hexdigit()) => {
            controller_operation(|| pad::run(pad::Target::Pid(u16::from_str_radix(pid, 16).unwrap())))
        }
        ["pad", "--device", id] => match api::DeviceSelection::parse(id) {
            Some(selected) => controller_operation(|| pad::run(pad::Target::Device(selected))),
            None => reject("invalid USB device selection"),
        },
        ["version", args @ ..] => match parse_version_args(args) {
            Ok((selection, for_confirmation)) => controller_operation(|| api::version(selection, for_confirmation)),
            Err(e) => reject(e),
        },
        ["probe"] => controller_operation(|| api::probe(None)),
        ["probe", file] if positional(file) => controller_operation(|| api::probe(Some(file))),
        ["list"] => cmd_list(),
        ["inspect", file] if positional(file) => cmd_inspect(file),
        ["recovery-check", file] if positional(file) => api::recovery::check(file),
        ["catalogue", file] if positional(file) => cmd_catalogue(file),
        ["fetch", file, out] if positional(file) && positional(out) => cmd_fetch(file, out),
        ["flash", args @ ..] => match parse_flash(args) {
            Ok(options) => controller_operation(|| cmd_flash(options)),
            Err(e) => reject(e),
        },
        _ => reject("unknown command or invalid arguments; see xpadzap --help"),
    };
    std::process::exit(code);
}

fn reject(error: impl std::fmt::Display) -> i32 {
    println!("{}", json!({"ok": false, "error": error.to_string()}));
    2
}

// An abstract Unix socket survives USB resets, not process exit. Both builds and all users
// in the Linux network namespace contend for the same name, independent of HOME and cwd.
#[cfg(target_os = "linux")]
fn operation_lock(name: &[u8]) -> std::io::Result<std::os::unix::net::UnixDatagram> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name)?)
}

#[cfg(target_os = "linux")]
fn locked_operation(run: impl FnOnce() -> i32) -> i32 {
    let _lock = match operation_lock(b"xpadzap.controller-operation") {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return reject("another XPadZap controller operation is in progress"),
        Err(e) => return reject(format!("cannot lock the controller operation: {e}")),
    };
    run()
}

#[cfg(target_os = "linux")]
fn controller_operation(run: impl FnOnce() -> i32) -> i32 {
    locked_operation(|| {
        // Even exact reads restart the device; do not disturb an unfinished update.
        if api::journal_read().is_some() {
            return reject("An earlier update is unresolved. Preserve its journal and seek independent recovery advice before another controller operation.");
        }
        run()
    })
}

#[cfg(not(target_os = "linux"))]
fn controller_operation(_run: impl FnOnce() -> i32) -> i32 {
    reject("exclusive controller operations are only available on Linux")
}

fn positional(s: &str) -> bool { !s.starts_with('-') && !s.trim().is_empty() }

fn parse_version_args(args: &[&str]) -> Result<(Option<api::DeviceSelection>, bool), &'static str> {
    let (id, for_confirmation) = match args {
        [] => return Ok((None, false)), // independent CLI diagnostic
        ["--device", id] => (id, false),
        ["--device", id, "--for-confirmation"] => (id, true),
        _ => return Err("invalid version arguments"),
    };
    let selected = api::DeviceSelection::parse(id).ok_or("invalid USB device selection")?;
    if for_confirmation && !matches!(selected.pid, 0x02ea | 0x0b12) { return Err("only One S and Series 1914 support confirmation"); }
    Ok((Some(selected), for_confirmation))
}

struct FlashOptions<'a> {
    path: &'a str,
    expect: &'a str,
    confirmation: Option<api::Confirmation>,
    allow_unverified: bool,
    dry_run: bool,
    experimental_series_1914: bool,
}

fn valid_version(s: &str) -> bool {
    let mut fields = s.split('.');
    let (Some(a), Some(b), Some(c), None) = (fields.next(), fields.next(), fields.next(), fields.next()) else { return false; };
    let (Ok(a), Ok(b), Ok(c)) = (a.parse::<u16>(), b.parse::<u16>(), c.parse::<u32>()) else { return false; };
    s == format!("{a}.{b}.{c}")
}

fn parse_flash<'a>(args: &[&'a str]) -> Result<FlashOptions<'a>, String> {
    parse_flash_with_input(args, std::io::stdin().lock())
}

fn parse_flash_with_input<'a>(args: &[&'a str], input: impl Read) -> Result<FlashOptions<'a>, String> {
    let (mut path, mut expect, mut confirmation) = (None, None, None);
    let (mut allow_unverified, mut dry_run, mut experimental_series_1914) = (false, false, false);
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--expect" if expect.is_none() => {
                let value = args.next().filter(|s| valid_version(s)).ok_or("--expect needs a version A.B.C")?;
                expect = Some(value);
            }
            "--confirmed-device" if confirmation.is_none() => {
                let device = args.next().ok_or("missing confirmed device")?;
                let fields: Vec<_> = device.split(':').collect();
                let [bus, address, pid, source, "stdin-v1"] = fields.as_slice() else { return Err("invalid confirmed device".into()); };
                let bus = bus.parse::<u8>().ok().filter(|&n| n != 0).ok_or("invalid bus")?;
                let address = address.parse::<u8>().ok().filter(|n| (1..=127).contains(n)).ok_or("invalid address")?;
                let pid = u16::from_str_radix(pid, 16).map_err(|_| "invalid product ID")?;
                if !valid_version(source) || device != format!("{bus}:{address}:{pid:04x}:{source}:stdin-v1") {
                    return Err("invalid confirmed device".into());
                }
                confirmation = Some((bus, address, pid, api::parse_version3(source).ok_or("invalid source firmware")?));
            }
            "--allow-unverified" if !allow_unverified => allow_unverified = true,
            "--dry-run" if !dry_run => dry_run = true,
            "--experimental-series-1914" if !experimental_series_1914 => experimental_series_1914 = true,
            file if positional(file) && path.is_none() => path = Some(file),
            _ => return Err(format!("unknown or repeated argument: {arg}")),
        }
    }
    let path = path.ok_or("flash needs a firmware file")?;
    let expect = expect.ok_or("flash needs --expect A.B.C")?;
    let confirmation = match confirmation {
        Some((bus, address, pid, source)) => {
            let allowed = match pid {
                0x02ea => !allow_unverified && !experimental_series_1914 && matches!(expect, "3.1.1221" | "5.23.6"),
                0x0b12 => allow_unverified && experimental_series_1914 && expect == "5.23.6",
                _ => false,
            };
            if dry_run || !allowed { return Err("installation options do not match the confirmed device".into()); }
            Some(api::Confirmation::from_input(bus, address, pid, source, input)?)
        }
        None => None,
    };
    Ok(FlashOptions {
        path, expect,
        allow_unverified, confirmation, dry_run, experimental_series_1914,
    })
}

fn check_flash_options(options: &FlashOptions, img: &image::Image) -> Result<(), &'static str> {
    if options.expect != format!("{}.{}.{}", img.major, img.minor, img.build) {
        return Err("the firmware version does not match --expect");
    }
    if options.confirmation.as_ref().is_some_and(|c| (img.vid, img.pid) != (0x045e, c.pid)) {
        return Err("the firmware does not match the confirmed controller model");
    }
    let series = (img.vid, img.pid) == (0x045e, 0x0b12);
    if options.experimental_series_1914 && !series {
        return Err("--experimental-series-1914 applies only to Series 1914 firmware");
    }
    if series && !options.dry_run && !(options.experimental_series_1914 && options.allow_unverified && options.expect == "5.23.6") {
        return Err("experimental Series 1914 writes require --experimental-series-1914, --allow-unverified and --expect 5.23.6");
    }
    Ok(())
}

fn cmd_flash(options: FlashOptions) -> i32 {
    if !cfg!(feature = "flash") { return reject("this build cannot write firmware"); }
    // Check the parsed image, not the filename. The API must recheck the actual device and bytes it uses.
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut data = Vec::new();
    if let Err(e) = std::fs::File::open(options.path).and_then(|f| f.take(LIMIT as u64 + 1).read_to_end(&mut data)) {
        return api::preflight_failure(format!("could not read the firmware file: {e}"));
    }
    if data.len() > LIMIT { return api::preflight_failure("firmware file is too large".into()); }
    let img = match image::parse(&data) {
        Ok(img) => img,
        Err(e) => return api::preflight_failure(format!("invalid firmware file: {e}")),
    };
    if let Err(e) = check_flash_options(&options, &img) { return api::preflight_failure(e.into()); }
    // Pass the exact bounded read onward. Never re-open a firmware path after validation.
    api::flash(options.path, data, options.expect, options.allow_unverified, options.confirmation, options.dry_run, options.experimental_series_1914)
}

fn cmd_list() -> i32 {
    match usb::list_microsoft() {
        Ok(v) if v.is_empty() => { println!("no Microsoft USB devices found"); 0 }
        Ok(v) => {
            for d in v {
                println!("bus {} dev {:3}  {:04x}:{:04x}  firmware {}  {}{}", d.bus, d.address, d.vid, d.pid,
                    usb::bcd_version(d.bcd), d.product.unwrap_or_default(), if d.readable { "" } else { "  (cannot open: needs udev rule)" });
            }
            0
        }
        Err(e) => { eprintln!("could not access USB ({e}). On Linux you may need the udev rule in packaging/. Do not run the updater as root."); 1 }
    }
}

fn cmd_inspect(path: &str) -> i32 {
    let data = match std::fs::read(path) { Ok(d) => d, Err(e) => { eprintln!("{path}: {e}"); return 1; } };
    let name = std::path::Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or("");
    let got = image::sha256(&data);
    match image::expected_sha256_from_name(name) {
        Some(want) if want == got => println!("sha256   OK (matches the hash in the file name)"),
        Some(_) => { println!("sha256   MISMATCH - do not use this file"); return 1; }
        None => println!("sha256   {} (file name has no hash to compare)", image::hex(&got)),
    }
    match image::parse(&data) {
        Ok(img) => {
            println!("device   {:04x}:{:04x}  version {}.{}.{}  size {} bytes", img.vid, img.pid, img.major, img.minor, img.build, data.len());
            for s in &img.stages {
                println!("stage {}  file 0x{:06x}  {:>7} bytes  used {}  flash 0x{:08x}  {}.{}.{}{}{}", s.stage, s.file_offset, s.length, s.used, s.flash_addr, s.major, s.minor, s.build,
                    if s.critical() { "  critical (never written)" } else { "" },
                    if image::is_4k_aligned(s) { "" } else { "  (not 4 KB aligned: other flash layout, flashing needs separate research)" });
            }
            0
        }
        Err(e) => { println!("layout   not understood: {e} (this image type may use a different container)"); 0 }
    }
}

fn cmd_catalogue(path: &str) -> i32 {
    let text = if path == "live" {
        match catalogue::fetch_live() { Ok((t, _)) => t, Err(e) => { eprintln!("{e}"); return 1; } }
    } else {
        match std::fs::read_to_string(path) { Ok(t) => t, Err(e) => { eprintln!("{path}: {e}"); return 1; } }
    };
    match catalogue::parse(&text) {
        Ok(c) => {
            println!("base {}   version {}", c.p, c.v);
            for d in &c.d {
                for f in &d.f { println!("{:9} {:18} {}", d.name, d.id, f.p); }
            }
            0
        }
        Err(e) => { eprintln!("cannot read catalogue: {e}"); 1 }
    }
}

fn cmd_fetch(path: &str, out: &str) -> i32 {
    let text = match std::fs::read_to_string(path) { Ok(t) => t, Err(e) => { eprintln!("{path}: {e}"); return 1; } };
    let c = match catalogue::parse(&text) { Ok(c) => c, Err(e) => { eprintln!("{e}"); return 1; } };
    if let Err(e) = std::fs::create_dir_all(out) { eprintln!("{out}: {e}"); return 1; }
    let mut seen = std::collections::BTreeSet::new();
    let mut bad = 0;
    for d in &c.d { for f in &d.f {
        if !seen.insert(f.p.clone()) { continue; }
        if !catalogue::file_name_ok(&f.p) { println!("SKIPPED (unsafe file name)  {}", f.p); bad += 1; continue; }
        let url = catalogue::url_for(&c, &f.p);
        let mut body = Vec::new();
        match ureq::get(&url).call().map_err(|e| catalogue::net_err_hint(&e)).and_then(|r| { r.into_reader().take(16 * 1024 * 1024).read_to_end(&mut body).map_err(|e| e.to_string()) }) {
            Ok(_) => {}
            Err(e) => { println!("FAIL  {}  ({e})", f.p); bad += 1; continue; }
        }
        let ok = image::expected_sha256_from_name(&f.p).map_or(false, |w| w == image::sha256(&body));
        if ok { match std::fs::write(std::path::Path::new(out).join(&f.p), &body) { Ok(()) => println!("OK    {}  {} bytes", f.p, body.len()), Err(e) => { println!("FAIL  {}  could not save the file: {e}", f.p); bad += 1; } } }
        else { println!("HASH MISMATCH (not saved)  {}", f.p); bad += 1; }
    } }
    if bad == 0 { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests that observe process-global signals or file descriptors must not
    // share their process with test threads spawning other executables.
    pub(crate) fn isolated(cases: &[&str], run: impl FnOnce(&str)) {
        const CASE: &str = "XPADZAP_ISOLATED_TEST_CASE";
        if let Ok(case) = std::env::var(CASE) {
            assert!(cases.contains(&case.as_str()));
            return run(&case);
        }
        for case in cases {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CASE, case).output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"),
                "{case}: {}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
        }
    }

    const EXPERIMENT: &str = "--experimental-series-1914";
    const ALLOW: &str = "--allow-unverified";

    #[test]
    fn parse_version_args_requires_one_explicit_selection_for_confirmation() {
        const DEVICE: &str = "1:7:045e:02ea:5.23";
        const FLAG: &str = "--for-confirmation";
        assert!(matches!(parse_version_args(&[]), Ok((None, false))));
        assert!(matches!(parse_version_args(&["--device", DEVICE]), Ok((Some(_), false))));
        assert!(matches!(parse_version_args(&["--device", DEVICE, FLAG]), Ok((Some(_), true))));
        for id in ["1:7:045e:0b12:5.9", "1:7:045e:0b12:5.23"] {
            assert!(matches!(parse_version_args(&["--device", id, FLAG]), Ok((Some(_), true))));
        }
        for invalid in [
            &[FLAG][..], &["--device"], &["--device", FLAG], &["--device", "", FLAG],
            &["--device", "1:7:045e:0b00:5.23", FLAG], &["--device", DEVICE, FLAG, FLAG],
            &["--device", DEVICE, "--device", DEVICE], &["--device", DEVICE, "--unknown"],
        ] {
            assert!(parse_version_args(invalid).is_err());
        }
    }

    #[test]
    fn parse_flash_rejects_missing_duplicate_or_malformed_arguments() {
        for args in [
            &["fw", "--expect", "--dry-run", "--expect", "5.23.6"][..],
            &["fw", "--expect", "--dry-run"],
            &["fw", "--expect", ALLOW],
            &["fw", "--expect", "5.23.6", "--expect", "5.23.6"],
            &["fw", "--expect"], &["fw"], &["--expect", "5.23.6"],
            &["", "--expect", "5.23.6"], &["-x", "--expect", "5.23.6"],
            &["fw", "fw2", "--expect", "5.23.6"],
            &["fw", "--expect", "5.23.6", "--allow-downgrade"],
            &["fw", "--expect", "5.23.6", ALLOW, "--reinstall"],
            &["fw", "--expect", "5.23.6", "--dry-run=true"],
        ] {
            assert!(parse_flash(args).is_err(), "{args:?}");
        }
        for flag in ["--dry-run", EXPERIMENT, ALLOW] {
            assert!(parse_flash(&[flag, "fw", "--expect", "5.23.6", flag]).is_err());
        }
        for value in ["", "5.23", "5.23.6.0", "+5.23.6", "5.023.6", "5.23.-1", "5.x.6", "65536.1.1", "5.23.4294967296"] {
            assert!(parse_flash(&["fw", "--expect", value]).is_err(), "{value}");
        }
    }

    #[test]
    fn confirmed_selection_is_consumed_exactly_once() {
        let args = ["fw", "--expect", "5.23.6", "--confirmed-device", "1:2:02ea:3.1.1221:stdin-v1"];
        let proof = &[b'a'; 96][..];
        let c = parse_flash_with_input(&args, proof).unwrap().confirmation.unwrap();
        assert_eq!((c.bus, c.address, c.pid, c.source), (1, 2, 0x02ea, (3, 1, 1221)));
        for invalid in ["", "1:2:02ea:3.1.1221", "1:2:02ea:3.1:stdin-v1", "1:0:02ea:3.1.1221:stdin-v1",
                        "1:2:0b12:3.1.1221:stdin-v1", "1:2:02ea:3.1.1221:stdin-v2", "--dry-run"] {
            let mut bad = args;
            bad[4] = invalid;
            assert!(parse_flash_with_input(&bad, proof).is_err());
        }
        for invalid in [&b""[..], &proof[..95], &[b'a'; 97], &[b'X'; 96], &[0xff; 96]] {
            assert!(parse_flash_with_input(&args, invalid).is_err());
        }
        for extra in [&args[3..], &["--dry-run"], &[ALLOW], &[EXPERIMENT]] {
            assert!(parse_flash_with_input(&[&args[..], extra].concat(), proof).is_err());
        }
        struct BrokenPipe;
        impl Read for BrokenPipe {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            }
        }
        assert!(parse_flash_with_input(&args, BrokenPipe).is_err());
    }

    #[test]
    fn parse_flash_requires_the_exact_series_confirmation_source_target_and_opt_ins() {
        const ID: &str = "1:2:0b12:5.9.2709:stdin-v1";
        let args = ["fw", "--expect", "5.23.6", "--confirmed-device", ID, ALLOW, EXPERIMENT];
        let proof = &[b'a'; 96][..];
        let options = parse_flash_with_input(&args, proof).unwrap();
        let c = options.confirmation.as_ref().unwrap();
        assert_eq!((c.bus, c.address, c.pid, c.source), (1, 2, 0x0b12, (5, 9, 2709)));
        assert!(options.experimental_series_1914 && options.allow_unverified && !options.dry_run);
        let mut image = image::Image { vid: 0x045e, pid: 0x0b12, major: 5, minor: 23, build: 6, stages: vec![] };
        assert!(check_flash_options(&options, &image).is_ok());
        image.pid = 0x02ea;
        assert!(check_flash_options(&options, &image).is_err());
        for invalid in ["1:2:0b12:5.23.6:stdin-v1", "1:2:0b12:5.9.2710:stdin-v1", "1:2:02ea:3.1.1221:stdin-v1",
            "1:2:0b00:5.9.2709:stdin-v1", "1:2:0B12:5.9.2709:stdin-v1", "1:2:b12:5.9.2709:stdin-v1",
            "1:02:0b12:5.9.2709:stdin-v1", "+1:2:0b12:5.9.2709:stdin-v1", "1:2:0b12:5.9.2709:stdin-v2"] {
            let mut bad = args;
            bad[4] = invalid;
            assert!(parse_flash_with_input(&bad, proof).is_err(), "{invalid}");
        }
        for flags in [&[][..], &[ALLOW], &[EXPERIMENT], &[ALLOW, EXPERIMENT, "--dry-run"],
                      &[ALLOW, EXPERIMENT, "--confirmed-device", ID]] {
            assert!(parse_flash_with_input(&[&args[..5], flags].concat(), proof).is_err());
        }
        for target in ["5.23.7", "3.1.1221", "5.9.2709"] {
            let mut bad = args;
            bad[2] = target;
            assert!(parse_flash_with_input(&bad, proof).is_err());
        }
        for invalid in [&b""[..], &proof[..95], &[b'a'; 97], &[b'A'; 96]] {
            assert!(parse_flash_with_input(&args, invalid).is_err());
        }
    }

    #[test]
    fn parse_flash_preserves_dry_run_at_every_option_boundary() {
        for index in 0..=5 {
            let mut args = vec!["fw", "--expect", "5.23.6", ALLOW, EXPERIMENT];
            args.insert(index, "--dry-run");
            if index == 2 {
                assert!(parse_flash(&args).is_err()); // not a version
            } else {
                let options = parse_flash(&args).unwrap();
                assert!(options.dry_run && options.allow_unverified && options.experimental_series_1914);
                assert_eq!((options.path, options.expect), ("fw", "5.23.6"));
            }
        }
    }

    #[test]
    fn check_flash_options_requires_consent_for_the_actual_series_image_only() {
        let mut img = image::Image { vid: 0x045e, pid: 0x0b12, major: 5, minor: 23, build: 6, stages: vec![] };
        let check = |args: &[&str], img: &image::Image| check_flash_options(&parse_flash(args).unwrap(), img);
        let plain = ["other-model.bin", "--expect", "5.23.6"];
        let approved = ["other-model.bin", "--expect", "5.23.6", ALLOW, EXPERIMENT];
        assert!(check(&plain, &img).is_err());
        assert!(check(&["fw", "--expect", "5.23.6", ALLOW], &img).is_err());
        assert!(check(&["fw", "--expect", "5.23.6", EXPERIMENT], &img).is_err());
        assert!(check(&["fw", "--expect", "5.23.6", ALLOW, "--dry-run"], &img).is_ok());
        assert!(check(&approved, &img).is_ok());
        img.build = 7;
        assert!(check(&approved, &img).is_err());
        assert!(check(&["fw", "--expect", "5.23.7", ALLOW, EXPERIMENT], &img).is_err());
        img.build = 6;
        img.pid = 0x02ea;
        assert!(check(&approved, &img).is_err());
        assert!(check(&plain, &img).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn operation_lock_excludes_a_competing_open_until_released() {
        let name = format!("xpadzap.test.{}", std::process::id());
        let first = operation_lock(name.as_bytes()).unwrap();
        assert_eq!(operation_lock(name.as_bytes()).unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
        drop(first);
        assert!(operation_lock(name.as_bytes()).is_ok());
    }
}
