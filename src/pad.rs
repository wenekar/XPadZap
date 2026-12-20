//! Controller tester: reads the controller's buttons, sticks and triggers and can make it vibrate.
//!   xpadzap pad [pid-hex | --device ID]   -> JSON lines on stdout: {"event":"ready",...}, then {"state":{...}} whenever something changes.
//! Commands on stdin (one JSON object per line): {"rumble":{"strong":0-65535,"weak":0-65535,"ms":400}} or {"quit":true}.
//! Linux only for now (evdev: no extra driver or permission beyond what a game needs).
use crate::api::DeviceSelection;
use serde_json::{json, Value};
#[cfg(target_os = "linux")]
use std::{os::fd::{AsRawFd, RawFd}, path::{Path, PathBuf}};

/// Raw axis value to 0..1 (triggers) or -1..1 (sticks).
pub fn norm(v: i32, min: i32, max: i32, signed: bool) -> f64 {
    if max <= min { return 0.0; }
    let t = ((v - min) as f64 / (max - min) as f64).clamp(0.0, 1.0);
    if signed { t * 2.0 - 1.0 } else { t }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct State {
    pub buttons: Vec<&'static str>,
    pub lx: f64, pub ly: f64, pub rx: f64, pub ry: f64, pub lt: f64, pub rt: f64,
    pub dx: i32, pub dy: i32,
}

pub fn button_name(code: u16) -> Option<&'static str> {
    Some(match code {
        0x130 => "A", 0x131 => "B", 0x133 => "X", 0x134 => "Y",
        0x136 => "LB", 0x137 => "RB", 0x13a => "View", 0x13b => "Menu", 0x13c => "Guide",
        0x13d => "LS", 0x13e => "RS",
        _ => return None,
    })
}

/// Every button the tester draws, with its evdev code.
pub const ALL_BUTTONS: [u16; 11] = [0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e];

/// Names of drawn buttons the input device does not declare at all (so it can never report them), given a "declared?" test.
pub fn undeclared_buttons(declared: impl Fn(u16) -> bool) -> Vec<&'static str> {
    ALL_BUTTONS.iter().filter(|c| !declared(**c)).filter_map(|c| button_name(*c)).collect()
}

/// A key code the tester does not draw (and that is not one of the four d-pad button codes).
pub fn is_unmapped_key(code: u16) -> bool { button_name(code).is_none() && !(0x220..=0x223).contains(&code) }

impl State {
    pub fn set_button(&mut self, code: u16, down: bool) {
        // some drivers report the d-pad as four buttons instead of a hat
        match code {
            0x220 => { self.dy = if down { -1 } else if self.dy == -1 { 0 } else { self.dy }; return; }
            0x221 => { self.dy = if down { 1 } else if self.dy == 1 { 0 } else { self.dy }; return; }
            0x222 => { self.dx = if down { -1 } else if self.dx == -1 { 0 } else { self.dx }; return; }
            0x223 => { self.dx = if down { 1 } else if self.dx == 1 { 0 } else { self.dx }; return; }
            _ => {}
        }
        if let Some(n) = button_name(code) {
            let has = self.buttons.contains(&n);
            if down && !has { self.buttons.push(n); }
            if !down && has { self.buttons.retain(|b| *b != n); }
        }
    }
    /// `code` is the evdev axis number; `min`/`max` its range.
    pub fn set_axis(&mut self, code: u16, v: i32, min: i32, max: i32) {
        match code {
            0 => self.lx = norm(v, min, max, true), 1 => self.ly = norm(v, min, max, true),
            3 => self.rx = norm(v, min, max, true), 4 => self.ry = norm(v, min, max, true),
            2 => self.lt = norm(v, min, max, false), 5 => self.rt = norm(v, min, max, false),
            16 => self.dx = v.signum(), 17 => self.dy = v.signum(),
            _ => {}
        }
    }
    pub fn to_json(&self) -> Value {
        let r = |x: f64| (x * 1000.0).round() / 1000.0;
        json!({"state": {"buttons": self.buttons, "lx": r(self.lx), "ly": r(self.ly), "rx": r(self.rx), "ry": r(self.ry),
                          "lt": r(self.lt), "rt": r(self.rt), "dx": self.dx, "dy": self.dy}})
    }
}

pub struct Cand { pub vid: u16, pub pid: u16, pub gamepad: bool, pub name: String }

pub(crate) enum Target { Any, Pid(u16), Device(DeviceSelection) }

/// An explicit request needs exactly one matching gamepad, never the first of several.
fn pick(cands: &[Cand], want_pid: Option<u16>) -> Option<usize> {
    let mut matches = cands.iter().enumerate().filter(|(_, c)| c.vid == 0x045e && c.gamepad
        && want_pid.map_or(true, |pid| c.pid == pid));
    let (index, _) = matches.next()?;
    if want_pid.is_some() && matches.next().is_some() { return None; }
    Some(index)
}

#[cfg(target_os = "linux")]
fn event_matches(path: &Path, selected: DeviceSelection) -> bool {
    // xone can insert a child bus between the GIP interface and the event.
    let Some(iface) = path.ancestors().find(|p| p.join("bInterfaceClass").is_file()) else { return false; };
    let Some(usb) = iface.parent() else { return false; };
    let attr = |p: &Path, name: &str| std::fs::read_to_string(p.join(name)).unwrap_or_default().trim().to_owned();
    attr(iface, "bInterfaceClass") == "ff" && attr(iface, "bInterfaceSubClass") == "47" && attr(iface, "bInterfaceProtocol") == "d0"
        && attr(usb, "idVendor") == "045e" && attr(usb, "idProduct") == format!("{:04x}", selected.pid)
        && attr(usb, "bcdDevice") == format!("{:04x}", selected.bcd)
        && attr(usb, "busnum") == selected.bus.to_string() && attr(usb, "devnum") == selected.address.to_string()
}

#[cfg(target_os = "linux")]
fn selected_event(class: &Path, selected: DeviceSelection) -> Option<PathBuf> {
    let mut found = None;
    for entry in std::fs::read_dir(class).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        if !name.to_str()?.strip_prefix("event").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) { continue; }
        let event = entry.path().canonicalize().ok()?;
        if event.file_name()? != name { return None; }
        if event_matches(&event, selected) && crate::link::gamepad_event(event.parent()?, 0x045e, selected.pid) {
            if found.is_some() { return None; }
            found = Some(event);
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn event_for_fd(fd: RawFd) -> Option<PathBuf> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let meta = std::fs::metadata(format!("/proc/self/fd/{fd}")).ok()?;
    if !meta.file_type().is_char_device() { return None; }
    let event = format!("/sys/dev/char/{}:{}", libc::major(meta.rdev()), libc::minor(meta.rdev()));
    Path::new(&event).canonicalize().ok()
}

#[cfg(target_os = "linux")]
fn open_selected<T: AsRawFd>(selected: DeviceSelection, class: &Path, input: &Path,
                             resolve: impl Fn(RawFd) -> Option<PathBuf>, open: impl FnOnce(&Path) -> Option<T>) -> Option<(PathBuf, T)> {
    use std::os::unix::fs::OpenOptionsExt;
    let event = selected_event(class, selected)?;
    let node = input.join(event.file_name()?);
    // O_PATH pins the name without opening the evdev driver. Check its device number
    // before granting input access, then check the actual descriptor and USB selection again.
    let pin = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_NOFOLLOW).open(&node).ok()?;
    if resolve(pin.as_raw_fd())? != event { return None; }
    let dev = open(Path::new(&format!("/proc/self/fd/{}", pin.as_raw_fd())))?;
    if resolve(dev.as_raw_fd())? != event || selected_event(class, selected)? != event { return None; }
    Some((node, dev))
}

#[cfg(not(target_os = "linux"))]
pub fn run(_target: Target) -> i32 {
    println!("{}", json!({"error": "the controller test is only available on Linux for now"}));
    1
}

#[cfg(target_os = "linux")]
pub fn run(target: Target) -> i32 {
    use evdev::{FFEffectData, FFEffectKind, FFReplay, FFTrigger};
    use std::io::Write;
    use std::time::{Duration, Instant};

    fn line(v: Value) { let mut o = std::io::stdout().lock(); if writeln!(o, "{v}").is_err() { std::process::exit(0); } let _ = o.flush(); } // closed window: stop quietly

    let (want_pid, selected) = match target {
        Target::Any => (None, None),
        Target::Pid(pid) => (Some(pid), None),
        Target::Device(device) => (Some(device.pid), Some(device)),
    };
    let mut devs: Vec<_> = match selected {
        Some(s) => open_selected(s, Path::new("/sys/class/input"), Path::new("/dev/input"), event_for_fd,
                                 |path| evdev::Device::open(path).ok()).into_iter().collect(),
        None => evdev::enumerate().collect(),
    };
    let cands: Vec<Cand> = devs.iter().map(|(_, d)| Cand {
        vid: d.input_id().vendor(), pid: d.input_id().product(),
        gamepad: d.supported_keys().map_or(false, |k| k.contains(evdev::Key::BTN_SOUTH)) && d.supported_absolute_axes().map_or(false, |a| a.contains(evdev::AbsoluteAxisType::ABS_X)),
        name: d.name().unwrap_or("").to_string(),
    }).collect();
    let found = pick(&cands, want_pid);
    let idx = match found {
        Some(i) => i,
        None if selected.is_some() => {
            line(json!({"error":"cannot uniquely match or open a gamepad input for the selected controller"}));
            return 1;
        }
        None => {
            let any = !devs.is_empty();
            // read-only look at what the system is doing with the controller, for the log
            let st = want_pid.map(|p| crate::link::driver_state(0x045e, p)).unwrap_or_default();
            let gip = st.iter().find(|i| i.gip);
            let seen: Vec<String> = cands.iter().filter(|c| c.vid == 0x045e).map(|c| format!("{} {:04x}:{:04x}{}", c.name, c.vid, c.pid, if c.gamepad { "" } else { " (not a pad)" })).collect();
            let detail = format!("usb={} driver={} input_node={} microsoft_inputs=[{}] inputs_opened={}", !st.is_empty(), gip.and_then(|i| i.driver.clone()).unwrap_or_else(|| "none".into()),
                                 gip.map_or(false, |i| i.input), seen.join("; "), devs.len());
            let text = if cands.iter().any(|c| c.vid == 0x045e && Some(c.pid) == want_pid && c.gamepad) {
                "cannot uniquely match a gamepad input to the selected controller".to_string()
            } else if gip.and_then(|i| i.driver.as_deref()) == Some("usbfs") {
                let who = gip.map(|i| crate::link::holders(i.bus, i.address)).unwrap_or_default();
                format!("another program has taken hold of the controller{}, so the system cannot read it", if who.is_empty() { String::new() } else { format!(" ({})", who.join(", ")) })
            } else if gip.map_or(false, |i| i.driver.is_none()) && !crate::link::xbox_driver_present() {
                "this system has no Xbox controller driver loaded (xpad or xone), so no game controller can be made for it. Some live USB images are built that way; an installed system normally has one".to_string()
            } else if gip.map_or(false, |i| !i.input) {
                "the controller is connected, but the system has not made a game controller for it. Unplug it and plug it back in.".to_string()
            } else if any { "no Xbox controller input found. If the controller is plugged in, it may need a moment, or the system may not allow reading it (input permission).".to_string() }
            else { "cannot read any input devices. The system may not allow it (input permission).".to_string() };
            line(json!({"error": text, "detail": detail}));
            return 1;
        }
    };
    let (path, mut dev) = devs.swap_remove(idx);
    drop(devs);
    let name = cands[idx].name.clone();
    let rumble = dev.supported_ff().map_or(false, |f| f.contains(evdev::FFEffectType::FF_RUMBLE));
    let fd = dev.as_raw_fd();
    unsafe { let fl = libc::fcntl(fd, libc::F_GETFL); libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK); }

    let mut st = State::default();
    if let Ok(keys) = dev.get_key_state() { for k in keys.iter() { st.set_button(k.code(), true); } }
    if let Ok(abs) = dev.get_abs_state() { for (code, a) in abs.iter().enumerate() { st.set_axis(code as u16, a.value, a.minimum, a.maximum); } }
    // what the driver says this input device can report (for the log: a button it never declares can never light up)
    let missing = undeclared_buttons(|c| dev.supported_keys().map_or(false, |k| k.contains(evdev::Key::new(c))));
    let declared: Vec<String> = dev.supported_keys().map(|k| k.iter().map(|x| format!("{:x}", x.code())).collect()).unwrap_or_default();
    let bus = dev.input_id().bus_type().0;
    line(json!({"event":"ready","name":name,"path":path.to_string_lossy(),"rumble":rumble,"pid":format!("{:04x}", cands[idx].pid),
                "bus":bus,"missing":missing,"keys":declared.join(" ")}));
    line(st.to_json());

    // axis ranges once
    let ranges: Vec<(i32, i32)> = match dev.get_abs_state() { Ok(a) => a.iter().map(|x| (x.minimum, x.maximum)).collect(), Err(_) => vec![(0, 1); 64] };
    let mut last_sent = st.clone();
    let mut last_time = Instant::now();
    let mut effect: Option<evdev::FFEffect> = None;
    let mut inbuf = String::new();
    let mut unmapped: Vec<u16> = Vec::new(); // key codes seen that we do not draw, each reported once
    let stdin_fd = 0;
    loop {
        let mut fds = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: stdin_fd, events: libc::POLLIN, revents: 0 }];
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, 40) };
        if n < 0 { continue; }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 { line(json!({"error":"the controller was disconnected"})); return 1; }
        if fds[0].revents & libc::POLLIN != 0 {
            match dev.fetch_events() {
                Ok(it) => for ev in it {
                    match ev.event_type().0 {
                        1 => {
                            if is_unmapped_key(ev.code()) && !unmapped.contains(&ev.code()) { unmapped.push(ev.code()); line(json!({"event":"unmapped_key","code":format!("{:x}", ev.code())})); }
                            st.set_button(ev.code(), ev.value() != 0)
                        }
                        3 => { let (mn, mx) = ranges.get(ev.code() as usize).copied().unwrap_or((0, 1)); st.set_axis(ev.code(), ev.value(), mn, mx) }
                        _ => {}
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => { line(json!({"error":"the controller was disconnected"})); return 1; }
            }
        }
        if st != last_sent && last_time.elapsed() >= Duration::from_millis(16) {
            line(st.to_json()); last_sent = st.clone(); last_time = Instant::now();
        }
        if fds[1].revents & libc::POLLHUP != 0 && fds[1].revents & libc::POLLIN == 0 { return 0; } // the app closed
        if fds[1].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 512];
            let k = unsafe { libc::read(stdin_fd, buf.as_mut_ptr() as *mut _, buf.len()) };
            if k <= 0 { return 0; }
            inbuf.push_str(&String::from_utf8_lossy(&buf[..k as usize]));
            while let Some(p) = inbuf.find('\n') {
                let cmd: String = inbuf.drain(..=p).collect();
                let Ok(v) = serde_json::from_str::<Value>(cmd.trim()) else { continue };
                if v.get("quit").is_some() { return 0; }
                if let Some(r) = v.get("rumble") {
                    if !rumble { line(json!({"event":"no_rumble"})); continue; }
                    let g = |k: &str, d: u64| r.get(k).and_then(|x| x.as_u64()).unwrap_or(d);
                    let (strong, weak, ms) = (g("strong", 0).min(65535) as u16, g("weak", 0).min(65535) as u16, g("ms", 400).clamp(50, 3000) as u16);
                    drop(effect.take()); // erase the previous effect first
                    match dev.upload_ff_effect(FFEffectData { direction: 0, trigger: FFTrigger::default(), replay: FFReplay { length: ms, delay: 0 },
                                                              kind: FFEffectKind::Rumble { strong_magnitude: strong, weak_magnitude: weak } }) {
                        Ok(mut e) => { match e.play(1) { Ok(()) => line(json!({"event":"rumbled"})), Err(x) => line(json!({"event":"rumble_failed","text":x.to_string()})) } effect = Some(e); }
                        Err(x) => line(json!({"event":"rumble_failed","text":x.to_string()})),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn axis_scaling() {
        assert_eq!(norm(-32768, -32768, 32767, true), -1.0);
        assert_eq!(norm(32767, -32768, 32767, true), 1.0);
        assert!(norm(0, -32768, 32767, true).abs() < 0.001);
        assert_eq!(norm(0, 0, 1023, false), 0.0);
        assert_eq!(norm(1023, 0, 1023, false), 1.0);
        assert_eq!(norm(5, 0, 0, false), 0.0); // broken range must not divide by zero
    }
    #[test]
    fn buttons_and_dpad() {
        let mut s = State::default();
        s.set_button(0x130, true); s.set_button(0x136, true);
        assert_eq!(s.buttons, vec!["A", "LB"]);
        s.set_button(0x130, false);
        assert_eq!(s.buttons, vec!["LB"]);
        s.set_axis(16, -1, -1, 1); s.set_axis(17, 1, -1, 1);
        assert_eq!((s.dx, s.dy), (-1, 1));
        s.set_button(0x220, true); assert_eq!(s.dy, -1);
        s.set_button(0x220, false); assert_eq!(s.dy, 0);
    }
    #[test]
    fn reports_buttons_the_driver_does_not_declare() {
        assert!(undeclared_buttons(|_| true).is_empty());
        let no_shoulders = undeclared_buttons(|c| !matches!(c, 0x136 | 0x137 | 0x13d | 0x13e));
        assert_eq!(no_shoulders, vec!["LB", "RB", "LS", "RS"]);
        assert!(is_unmapped_key(0x138) && is_unmapped_key(0x132) && !is_unmapped_key(0x136) && !is_unmapped_key(0x221));
    }
    #[test]
    fn json_shape() {
        let mut s = State::default();
        s.set_axis(2, 1023, 0, 1023);
        let j = s.to_json();
        assert_eq!(j["state"]["lt"], 1.0);
        assert_eq!(j["state"]["dx"], 0);
    }
    #[test]
    fn pick_never_substitutes_another_pad_for_an_explicit_pid() {
        let list = [
            Cand { vid: 0x045e, pid: 0x028e, gamepad: true, name: "virtual".into() },
            Cand { vid: 0x045e, pid: 0x02ea, gamepad: false, name: "not a gamepad".into() },
            Cand { vid: 0x1234, pid: 0x02ea, gamepad: true, name: "other vendor".into() },
        ];
        assert_eq!(pick(&list, Some(0x02ea)), None);
        assert_eq!(pick(&list, Some(0x0b12)), None);
        assert_eq!(pick(&list, None), Some(0));
        let identical = [0, 1].map(|_| Cand { vid: 0x045e, pid: 0x02ea, gamepad: true, name: String::new() });
        assert_eq!(pick(&identical, Some(0x02ea)), None);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn open_selected_checks_sysfs_before_evdev_and_revalidates_the_open_handle() {
        use std::{cell::RefCell, fs};
        let root = std::env::temp_dir().join(format!("xpadzap-selected-event-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let class = root.join("class/input");
        let input = root.join("dev/input");
        fs::create_dir_all(&class).unwrap();
        fs::create_dir_all(&input).unwrap();
        let event = |name: &str, address: &str, n: u8| {
            let usb = root.join(name);
            let iface = usb.join(format!("{name}:1.0"));
            let pad = iface.join(format!("gip/input/input{n}"));
            let node = format!("event{n}");
            fs::create_dir_all(pad.join(&node)).unwrap();
            fs::create_dir_all(pad.join("id")).unwrap();
            fs::create_dir_all(pad.join("capabilities")).unwrap();
            fs::write(pad.join("id/vendor"), "045E").unwrap();
            fs::write(pad.join("id/product"), "02ea").unwrap();
            fs::write(pad.join("capabilities/key"), "1000000000000 0 0 0 0").unwrap();
            fs::write(pad.join("capabilities/abs"), "1").unwrap();
            for (key, value) in [("idVendor", "045e"), ("idProduct", "02ea"), ("bcdDevice", "0517"), ("busnum", "1"), ("devnum", address)] {
                fs::write(usb.join(key), format!("{value}\n")).unwrap();
            }
            for (key, value) in [("bInterfaceClass", "ff"), ("bInterfaceSubClass", "47"), ("bInterfaceProtocol", "d0")] {
                fs::write(iface.join(key), value).unwrap();
            }
            std::os::unix::fs::symlink(pad.join(&node), class.join(&node)).unwrap();
            fs::write(input.join(&node), "").unwrap();
            pad
        };
        event("virtual", "7", 0);
        fs::remove_file(root.join("virtual/virtual:1.0/bInterfaceClass")).unwrap(); // no GIP parent
        event("1-2", "8", 2);
        let pad = event("1-4", "7", 4);
        let other = event("1-4", "7", 5);
        fs::write(other.join("capabilities/abs"), "0").unwrap(); // same interface, not a gamepad
        let selected = DeviceSelection::parse("1:7:045e:02ea:5.23").unwrap();
        let resolve = |fd| {
            let node = fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
            class.join(node.file_name().unwrap()).canonicalize().ok()
        };
        let opened = RefCell::new(Vec::new());
        let open = |path: &Path| {
            opened.borrow_mut().push(fs::read_link(path).unwrap());
            fs::File::open(path).ok()
        };
        let find = |selection| open_selected(selection, &class, &input, resolve, open).map(|(path, _)| path);
        assert_eq!(find(selected), Some(input.join("event4")));
        assert_eq!(find(DeviceSelection { address: 8, ..selected }), Some(input.join("event2")));
        assert_eq!(opened.take(), [input.join("event4"), input.join("event2")]);
        assert_eq!(find(DeviceSelection { address: 9, ..selected }), None);
        assert_eq!(find(DeviceSelection { bus: 2, ..selected }), None);
        assert_eq!(find(DeviceSelection { bcd: 0x0301, ..selected }), None);
        assert_eq!(find(DeviceSelection { pid: 0x0b12, ..selected }), None);
        fs::write(other.join("capabilities/abs"), "1").unwrap();
        fs::remove_file(input.join("event5")).unwrap();
        assert_eq!(find(selected), None); // ambiguous even if one node is inaccessible
        fs::write(other.join("capabilities/key"), "0").unwrap();
        fs::write(pad.join("id/product"), "028e").unwrap();
        assert_eq!(find(selected), None);
        fs::write(pad.join("id/product"), "02ea").unwrap();
        let wrong_node = || class.join("event2").canonicalize().ok();
        assert!(open_selected(selected, &class, &input, |_| wrong_node(), open).is_none());
        assert!(open_selected(selected, &class, &input, event_for_fd, open).is_none()); // not a character device
        assert!(opened.take().is_empty());

        // Even after a valid pre-open match, never return a different descriptor or a stale selection.
        assert!(open_selected(selected, &class, &input, resolve, |path| {
            let _ = open(path)?;
            fs::File::open(input.join("event2")).ok()
        }).is_none());
        assert!(open_selected(selected, &class, &input, resolve, |path| {
            let file = open(path)?;
            fs::write(root.join("1-4/devnum"), "9").unwrap();
            Some(file)
        }).is_none());
        assert_eq!(opened.take(), [input.join("event4"), input.join("event4")]);
        fs::write(root.join("1-4/devnum"), "7").unwrap();
        fs::write(root.join("1-2/devnum"), "7").unwrap();
        assert_eq!(find(selected), None); // two USB parents claiming the same enumeration
        fs::remove_file(root.join("1-4/idProduct")).unwrap();
        fs::write(root.join("1-2/1-2:1.0/bInterfaceProtocol"), "00").unwrap();
        assert_eq!(find(selected), None);
        assert!(opened.take().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn picks_the_real_pad_over_steams_virtual_pad() {
        let c = |pid, gp| Cand { vid: 0x045e, pid, gamepad: gp, name: String::new() };
        let list = vec![c(0x028e, true), c(0x02ea, true), c(0x02ea, false)];
        assert_eq!(pick(&list, Some(0x02ea)), Some(1));
        assert_eq!(pick(&list, None), Some(0));
        assert_eq!(pick(&[Cand { vid: 0x1234, pid: 1, gamepad: true, name: String::new() }], None), None);
    }
}
