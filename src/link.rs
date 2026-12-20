//! The real USB connection to one controller (implements proto::Link).
//! libusb is built in. On Linux the kernel `xpad` driver is detached when we claim the interface and
//! re-attached automatically when the link is dropped.
use crate::{proto::{Link, DISCONNECTED}, usb::Found};
use rusb::{Context, Device, DeviceHandle, Direction, TransferType, UsbContext};
use std::time::{Duration, Instant};

pub struct UsbLink { h: DeviceHandle<Context>, ep_out: u8, ep_in: u8, bcd: u16 }

fn check_location(d: &Found) -> Result<(), String> {
    if d.bus == 0 || d.address == 0 || d.ports.is_empty() || d.ports.contains(&0) {
        return Err("cannot establish the controller's physical USB port".into());
    }
    Ok(())
}

/// Only an observed restart can change the address and USB firmware descriptor.
/// Never silently fall back to VID/PID if a previously readable serial disappears.
fn check_identity(prev: &Found, cur: &Found, restarted: bool) -> Result<(), String> {
    check_location(prev)?;
    check_location(cur)?;
    if (prev.vid, prev.pid) != (cur.vid, cur.pid) || prev.bus != cur.bus || prev.ports != cur.ports || prev.serial != cur.serial {
        return Err("the controller's USB identity or physical port changed".into());
    }
    if !restarted && (prev.address != cur.address || prev.bcd != cur.bcd) {
        return Err("the controller changed between discovery and opening the connection".into());
    }
    Ok(())
}

fn is_new_session(prev: &Found, address: u8, gone: bool) -> bool { gone || address != prev.address }

/// Absence and an identity mismatch are different: only the former can establish a restart.
fn find_controller(ctx: &Context, prev: &Found) -> Result<Option<Device<Context>>, String> {
    check_location(prev)?;
    let mut found = None;
    for d in ctx.devices().map_err(|e| format!("cannot list USB devices: {e}"))?.iter() {
        let here = d.bus_number() == prev.bus && d.port_numbers().ok().as_ref() == Some(&prev.ports);
        let desc = match d.device_descriptor() {
            Ok(desc) => desc,
            Err(e) if here || (d.bus_number(), d.address()) == (prev.bus, prev.address) => return Err(format!("cannot check the controller identity: {e}")),
            Err(_) => continue,
        };
        let matches = (desc.vendor_id(), desc.product_id()) == (prev.vid, prev.pid);
        if here && !matches { return Err("a different device appeared on the controller's original USB port".into()); }
        if matches {
            if !here || found.is_some() { return Err("a matching controller was found outside the approved USB port or without a unique port path".into()); }
            found = Some(d);
        }
    }
    Ok(found)
}

/// The GIP interface (class ff/47/d0, alternate setting 0) and its interrupt OUT and IN endpoints.
fn endpoints(d: &Device<Context>) -> Result<(u8, u8, u8), String> {
    let cfg = d.active_config_descriptor().map_err(|e| format!("cannot read the controller's configuration: {e}"))?;
    for i in cfg.interfaces() {
        for a in i.descriptors() {
            if a.class_code() == 0xff && a.sub_class_code() == 0x47 && a.protocol_code() == 0xd0 && a.setting_number() == 0 {
                let (mut o, mut n) = (None, None);
                for e in a.endpoint_descriptors() {
                    if e.transfer_type() != TransferType::Interrupt { continue; }
                    match e.direction() { Direction::Out => o = o.or(Some(e.address())), Direction::In => n = n.or(Some(e.address())) }
                }
                if let (Some(o), Some(n)) = (o, n) { return Ok((a.interface_number(), o, n)); }
            }
        }
    }
    Err("the controller does not offer the expected data connection".into())
}

/// Names of programs that currently have this USB device open. Linux only, best effort (sees your own processes).
pub fn holders(bus: u8, addr: u8) -> Vec<String> { holders_of(&format!("/dev/bus/usb/{:03}/{:03}", bus, addr)) }

fn holders_of(target: &str) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(procs) = std::fs::read_dir("/proc") {
        for p in procs.flatten() {
            let pid = p.file_name().to_string_lossy().to_string();
            if !pid.chars().all(|c| c.is_ascii_digit()) { continue; }
            let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
            let hit = fds.flatten().any(|f| std::fs::read_link(f.path()).map(|l| l.to_string_lossy() == target).unwrap_or(false));
            if hit {
                let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string();
                if !name.is_empty() && !names.contains(&name) { names.push(name); }
            }
        }
    }
    names
}

fn open_err(e: rusb::Error) -> String {
    match e {
        rusb::Error::Access => "XPadZap is not allowed to open the controller (install the udev rule; do not run as root).".into(),
        other => format!("cannot open the controller: {other}"),
    }
}

// Enumeration, serial reads and endpoint setup can all block. Check the
// sticky request immediately before the call that can detach the driver.
pub(crate) fn claim_if_running<T>(defer_stop: bool, claim: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if !defer_stop && crate::proto::stop_requested() { return Err(crate::proto::STOP_BEFORE_CLAIM.into()); }
    claim()
}

impl UsbLink {
    fn claim(d: &Device<Context>, h: DeviceHandle<Context>, bcd: u16, defer_stop: bool) -> Result<UsbLink, String> {
        let (iface, ep_out, ep_in) = endpoints(d)?;
        // Do not manually detach on a failed claim: that could leave the
        // controller without its input driver even on a read-only probe.
        h.set_auto_detach_kernel_driver(true).map_err(|e| format!("cannot arrange automatic driver reattachment: {e}"))?;
        claim_if_running(defer_stop, || match h.claim_interface(iface) {
            Ok(()) => Ok(()),
            Err(rusb::Error::Busy) => {
                let who = holders(d.bus_number(), d.address());
                Err(if who.is_empty() { "the controller is busy".into() }
                    else { format!("the controller is busy ({})", who.join(", ")) })
            }
            Err(e) => Err(format!("cannot claim the controller: {e}")),
        })?;
        Ok(UsbLink { h, ep_out, ep_in, bcd })
    }
}

/// Check the identity again on the actual handle that will carry the conversation, before claiming it.
pub fn open_session(expected: &Found, defer_stop: bool) -> Result<UsbLink, String> {
    let ctx = Context::new().map_err(|e| format!("cannot start USB: {e}"))?;
    let d = find_controller(&ctx, expected)?.ok_or("the controller is not connected")?;
    let desc = d.device_descriptor().map_err(|e| format!("cannot check the controller identity: {e}"))?;
    let h = d.open().map_err(open_err)?;
    let current = Found::from_device(&d, &desc, Some(&h), true);
    check_identity(expected, &current, false)?;
    UsbLink::claim(&d, h, current.bcd, defer_stop)
}

/// Wait for a fresh enumeration on the approved port. When handing back to the OS,
/// also require an input device belonging to this particular enumeration.
pub fn wait_restart(prev: &Found, wait: Duration, require_input: bool, mut gone: bool) -> Result<Found, String> {
    let ctx = Context::new().map_err(|e| format!("cannot start USB: {e}"))?;
    let deadline = Instant::now() + wait;
    let mut error = "the controller did not come back after restarting".to_string();
    while Instant::now() < deadline {
        match find_controller(&ctx, prev)? {
            None => gone = true,
            Some(d) if is_new_session(prev, d.address(), gone) => {
                std::thread::sleep(Duration::from_millis(300)); // let the system finish configuring it
                let desc = d.device_descriptor().map_err(|e| format!("cannot check the controller identity: {e}"))?;
                match d.open() {
                    Ok(h) => {
                        let cur = Found::from_device(&d, &desc, Some(&h), true);
                        check_identity(prev, &cur, true)?;
                        if !require_input || input_ready(&cur) { return Ok(cur); }
                        error = "the original controller returned on USB but its gamepad input did not return".into();
                    }
                    Err(e) => error = open_err(e),
                }
            }
            Some(_) => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(error)
}

impl Link for UsbLink {
    fn usb_bcd(&self) -> Option<u16> { Some(self.bcd) }
    fn real_time(&self) -> bool { true }
    fn send(&mut self, pkt: &[u8]) -> Result<(), String> {
        // An OUT stall is not permission to repeat a firmware command, ACK or RESET.
        match self.h.write_interrupt(self.ep_out, pkt, Duration::from_secs(2)) {
            Ok(n) if n == pkt.len() => Ok(()),
            Ok(n) => Err(format!("USB write was cut short ({n} of {} bytes)", pkt.len())),
            Err(rusb::Error::NoDevice) => Err(DISCONNECTED.into()),
            Err(e) => Err(format!("USB write failed: {e}")),
        }
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let mut buf = [0u8; 512];
        for attempt in 0..2 {
            match self.h.read_interrupt(self.ep_in, &mut buf, timeout.max(Duration::from_millis(1))) {
                Ok(n) => return Ok(Some(buf[..n].to_vec())),
                Err(rusb::Error::Timeout) => return Ok(None),
                Err(rusb::Error::NoDevice) => return Err(DISCONNECTED.into()),
                Err(rusb::Error::Pipe) if attempt == 0 => { let _ = self.h.clear_halt(self.ep_in); }
                Err(e) => return Err(format!("USB read failed: {e}")),
            }
        }
        Err("USB read failed: endpoint stalled".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn controller(address: u8) -> Found {
        Found { bus: 1, ports: vec![2], address, vid: 0x045e, pid: 0x0b12, bcd: 0x0509,
            product: None, readable: true, serial: Some("test-a".into()) }
    }
    #[test]
    fn spots_a_system_with_no_xbox_driver() {
        let t = std::env::temp_dir().join(format!("xpz-drv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(t.join("bus/usb/drivers/usbhid")).unwrap();
        std::fs::create_dir_all(t.join("module/joydev")).unwrap();
        assert!(!xbox_driver_present_at(&t));
        std::fs::create_dir_all(t.join("module/xpad")).unwrap();
        assert!(xbox_driver_present_at(&t));
        let _ = std::fs::remove_dir_all(&t);
        assert!(xbox_driver_present_at(std::path::Path::new("/definitely/not/here")));
    }
    #[test]
    fn new_session_detection() {
        assert!(!is_new_session(&controller(5), 5, false)); // still the old device
        assert!(is_new_session(&controller(5), 6, false));  // new address
        assert!(is_new_session(&controller(5), 5, true));   // address reused after disappearance
    }
    #[test]
    fn finds_the_program_holding_a_file_open() {
        // A concurrently spawned test child can inherit the descriptor until exec.
        crate::tests::isolated(&["holder"], |_| {
            let path = std::env::temp_dir().join(format!("xpadzap-holder-{}", std::process::id()));
            let f = std::fs::File::create_new(&path).unwrap();
            let who = holders_of(&path.to_string_lossy());
            assert!(!who.is_empty(), "this process holds the file open, so it must be listed");
            drop(f);
            assert!(holders_of(&path.to_string_lossy()).is_empty());
            std::fs::remove_file(path).unwrap();
        });
    }
    #[test]
    fn claim_if_running_honors_a_stop_after_identity_validation() {
        crate::tests::isolated(&["before claim"], |_| {
            check_identity(&controller(5), &controller(5), false).unwrap();
            crate::proto::STOP.store(true, std::sync::atomic::Ordering::SeqCst);
            let result = claim_if_running::<()>(false, || panic!("must not detach"));
            assert_eq!(result.unwrap_err(), crate::proto::STOP_BEFORE_CLAIM);
            assert!(claim_if_running(true, || Ok(())).is_ok());
            assert!(crate::proto::stop_requested());
        });
    }
    #[test]
    fn check_identity_binds_claim_and_restarts_to_one_controller() {
        let original = controller(5);
        assert!(check_identity(&original, &controller(5), false).is_ok());
        assert!(check_identity(&original, &controller(9), false).is_err());
        let upgraded = Found { bcd: 0x0517, ..controller(5) };
        assert!(check_identity(&original, &upgraded, false).is_err());
        assert!(check_identity(&original, &upgraded, true).is_ok());
        assert!(check_identity(&original, &controller(9), true).is_ok());
        for changed in [
            Found { bus: 2, ..controller(5) },
            Found { ports: vec![2, 1], ..controller(5) },
            Found { ports: vec![], ..controller(5) },
            Found { pid: 0x02ea, ..controller(5) },
            Found { serial: Some("test-b".into()), ..controller(5) },
            Found { serial: None, ..controller(5) },
        ] {
            for restarted in [false, true] {
                let error = check_identity(&original, &changed, restarted).unwrap_err();
                assert!(!error.contains("test-a") && !error.contains("test-b"));
            }
        }
        let unknown = Found { ports: vec![], ..controller(5) };
        assert!(check_identity(&unknown, &unknown, true).is_err());
        // Read-only diagnostics can still match topology when no serial is available.
        let no_serial = Found { serial: None, ..controller(5) };
        assert!(check_identity(&no_serial, &Found { serial: None, ..controller(9) }, true).is_ok());
    }
}

// ---------- what the kernel driver is doing with the controller (Linux, read-only) ----------

/// One USB interface of a controller as the kernel sees it: its sysfs name, whether it is the GIP data interface
/// (class ff/47/d0), and the driver bound to it (None = nothing is bound, so there is no input device).
#[derive(Clone, Debug, PartialEq)]
pub struct IfaceState { pub name: String, pub gip: bool, pub driver: Option<String>, pub input: bool, pub bus: u8, pub address: u8 }

fn read_trim(p: &std::path::Path) -> String { std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default() }

/// Interfaces of every connected controller with this VID/PID, from sysfs. Empty on other systems or when it is not connected.
pub fn driver_state(vid: u16, pid: u16) -> Vec<IfaceState> { driver_state_at(std::path::Path::new("/sys/bus/usb/devices"), vid, pid) }

fn driver_state_at(root: &std::path::Path, vid: u16, pid: u16) -> Vec<IfaceState> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else { return out };
    let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    for dev in names.iter().filter(|n| !n.contains(':')) {
        let d = root.join(dev);
        if read_trim(&d.join("idVendor")) != format!("{vid:04x}") || read_trim(&d.join("idProduct")) != format!("{pid:04x}") { continue; }
        let bus: u8 = read_trim(&d.join("busnum")).parse().unwrap_or(0);
        let address: u8 = read_trim(&d.join("devnum")).parse().unwrap_or(0);
        for i in names.iter().filter(|n| n.starts_with(&format!("{dev}:"))) {
            let p = root.join(i);
            let gip = read_trim(&p.join("bInterfaceClass")) == "ff" && read_trim(&p.join("bInterfaceSubClass")) == "47" && read_trim(&p.join("bInterfaceProtocol")) == "d0";
            let driver = std::fs::read_link(p.join("driver")).ok().and_then(|l| l.file_name().map(|n| n.to_string_lossy().to_string()));
            // the game controller (evdev) the system made for this interface, if any: <iface>/input/inputN/eventM
            let input = std::fs::read_dir(p.join("input")).map(|rd| rd.flatten().any(|n| gamepad_event(&n.path(), vid, pid))).unwrap_or(false);
            out.push(IfaceState { name: i.clone(), gip, driver, input, bus, address });
        }
    }
    out
}


/// Is any Xbox controller driver (xpad, xone, Valve's xbox-gip) loaded or built in? `sys` is /sys. Where /sys has no USB driver list at all
/// (not Linux), answers true so nothing is flagged. A live USB image whose kernel has no such driver answers false.
pub fn xbox_driver_present_at(sys: &std::path::Path) -> bool {
    let names = |dir: &str| -> Option<Vec<String>> { std::fs::read_dir(sys.join(dir)).ok().map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect()) };
    let Some(usb) = names("bus/usb/drivers") else { return true };
    let hit = |n: &String| n.contains("xpad") && !n.contains("xpadneo") || n.contains("xone") || n.contains("xbox") || n.contains("gip");
    usb.iter().any(hit) || names("module").map_or(false, |m| m.iter().any(hit)) || sys.join("bus/gip").exists()
}
pub fn xbox_driver_present() -> bool { xbox_driver_present_at(std::path::Path::new("/sys")) }

// Linux prints these masks as space-separated hexadecimal longs, high
// word first. Require the same BTN_SOUTH and ABS_X as the evdev tester.
fn capability(mask: &str, bit: usize) -> bool {
    let bits = usize::BITS as usize;
    mask.split_whitespace().rev().nth(bit / bits)
        .and_then(|word| usize::from_str_radix(word, 16).ok())
        .is_some_and(|word| word & (1usize << (bit % bits)) != 0)
}

pub(crate) fn gamepad_event(input: &std::path::Path, vid: u16, pid: u16) -> bool {
    if !read_trim(&input.join("id/vendor")).eq_ignore_ascii_case(&format!("{vid:04x}"))
        || !read_trim(&input.join("id/product")).eq_ignore_ascii_case(&format!("{pid:04x}"))
        || !capability(&read_trim(&input.join("capabilities/key")), 0x130)
        || !capability(&read_trim(&input.join("capabilities/abs")), 0) { return false; }
    let Ok(rd) = std::fs::read_dir(input) else { return false };
    rd.flatten().any(|e| e.file_name().to_string_lossy().strip_prefix("event")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
}

fn input_ready(d: &Found) -> bool {
    input_ready_at(std::path::Path::new("/sys/bus/usb/devices"), std::path::Path::new("/sys/class/input"), d)
}

fn input_ready_at(usb: &std::path::Path, input: &std::path::Path, d: &Found) -> bool {
    if check_location(d).is_err() { return false; }
    let ports = d.ports.iter().map(u8::to_string).collect::<Vec<_>>().join(".");
    let prefix = format!("{}-{ports}:", d.bus);
    driver_state_at(usb, d.vid, d.pid).iter().any(|i| {
        if !i.gip || i.driver.is_none() || i.bus != d.bus || i.address != d.address || !i.name.starts_with(&prefix) { return false; }
        if i.input { return true; }
        // Drivers such as xone can put input on a child bus. Its sysfs ancestry
        // must still prove the relationship; a VID/PID match alone is not enough.
        let Ok(iface) = usb.join(&i.name).canonicalize() else { return false };
        let Ok(rd) = std::fs::read_dir(input) else { return false };
        rd.flatten().any(|e| {
            let Ok(path) = e.path().canonicalize() else { return false };
            e.file_name().to_string_lossy().starts_with("input") && path.starts_with(&iface) && gamepad_event(&path, d.vid, d.pid)
        })
    })
}

#[cfg(test)]
mod sysfs_tests {
    use super::*;
    fn w(p: &std::path::Path, t: &str) { std::fs::create_dir_all(p.parent().unwrap()).unwrap(); std::fs::write(p, t).unwrap(); }
    #[test]
    fn reads_driver_and_input_node_from_sysfs() {
        let root = std::env::temp_dir().join(format!("xpz-sysfs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dev = root.join("1-2");
        w(&dev.join("idVendor"), "045e\n"); w(&dev.join("idProduct"), "0b12\n"); w(&dev.join("busnum"), "1\n"); w(&dev.join("devnum"), "7\n");
        let i0 = root.join("1-2:1.0");
        w(&i0.join("bInterfaceClass"), "ff\n"); w(&i0.join("bInterfaceSubClass"), "47\n"); w(&i0.join("bInterfaceProtocol"), "d0\n");
        std::fs::create_dir_all(root.join("drivers/xpad")).unwrap();
        // bound to xpad but no input node yet
        std::os::unix::fs::symlink(root.join("drivers/xpad"), i0.join("driver")).unwrap();
        let st = driver_state_at(&root, 0x045e, 0x0b12);
        assert_eq!(st.len(), 1);
        assert!(st[0].gip && st[0].driver.as_deref() == Some("xpad") && !st[0].input && st[0].bus == 1 && st[0].address == 7);
        // the system makes the game controller
        let pad = i0.join("input/input23");
        std::fs::create_dir_all(pad.join("event9")).unwrap();
        w(&pad.join("id/vendor"), "045e"); w(&pad.join("id/product"), "0b12");
        assert!(!input_ready_at(&root, &root.join("class"), &tests::controller(7)));
        w(&pad.join("capabilities/key"), "1000000000000 0 0 0 0");
        assert!(!input_ready_at(&root, &root.join("class"), &tests::controller(7)));
        w(&pad.join("capabilities/abs"), "3");
        assert!(driver_state_at(&root, 0x045e, 0x0b12)[0].input);
        let class = root.join("class");
        assert!(input_ready_at(&root, &class, &tests::controller(7)));
        assert!(!input_ready_at(&root, &class, &tests::controller(8)));
        assert!(!input_ready_at(&root, &class, &Found { ports: vec![2, 1], ..tests::controller(7) }));
        // another model is not picked up
        assert!(driver_state_at(&root, 0x045e, 0x02ea).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn input_ready_requires_an_event_under_the_returned_usb_interface() {
        let root = std::env::temp_dir().join(format!("xpz-classinput-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let d = Found { ports: vec![2, 3], ..tests::controller(7) };
        let dev = root.join("1-2.3");
        w(&dev.join("idVendor"), "045e"); w(&dev.join("idProduct"), "0b12");
        w(&dev.join("busnum"), "1"); w(&dev.join("devnum"), "7");
        let iface = root.join("1-2.3:1.0");
        w(&iface.join("bInterfaceClass"), "ff"); w(&iface.join("bInterfaceSubClass"), "47"); w(&iface.join("bInterfaceProtocol"), "d0");
        std::os::unix::fs::symlink(root.join("drivers/xone"), iface.join("driver")).unwrap();
        let class = root.join("class");
        let other = class.join("input3");
        w(&other.join("id/vendor"), "045e"); w(&other.join("id/product"), "0b12");
        std::fs::create_dir_all(other.join("event3")).unwrap();
        assert!(!input_ready_at(&root, &class, &d)); // same model, unrelated device
        let xone = iface.join("gip/input/input9");
        w(&xone.join("id/vendor"), "045E"); w(&xone.join("id/product"), "0b12");
        std::os::unix::fs::symlink(&xone, class.join("input9")).unwrap();
        assert!(!input_ready_at(&root, &class, &d)); // not yet an input event device
        std::fs::create_dir_all(xone.join("event9")).unwrap();
        w(&xone.join("capabilities/abs"), "1");
        w(&xone.join("capabilities/key"), "2000000000000 0 0 0 0");
        assert!(!input_ready_at(&root, &class, &d));
        w(&xone.join("capabilities/key"), "3000000000000 0 0 0 0");
        assert!(input_ready_at(&root, &class, &d));
        std::fs::remove_file(iface.join("driver")).unwrap();
        assert!(!input_ready_at(&root, &class, &d));
        let _ = std::fs::remove_dir_all(&root);
    }
}
