//! Read-only USB discovery (libusb is built in; no system packages needed).
use rusb::{Context, Device, DeviceDescriptor, DeviceHandle, UsbContext};
use std::time::Duration;

pub struct Found {
    pub bus: u8,
    pub address: u8,
    pub vid: u16,
    pub pid: u16,
    pub bcd: u16,
    pub product: Option<String>,
    pub readable: bool,
    pub(crate) ports: Vec<u8>,
    // In-memory session binding only. Never print or persist this value.
    pub(crate) serial: Option<String>,
}

impl Found {
    pub(crate) fn from_device(d: &Device<Context>, desc: &DeviceDescriptor, h: Option<&DeviceHandle<Context>>, session: bool) -> Self {
        let v = desc.device_version();
        let bcd = ((v.major() as u16) << 8) | ((v.minor() as u16) << 4) | v.sub_minor() as u16;
        let serial = if session { h.and_then(|h| {
            desc.serial_number_string_index()?;
            let timeout = Duration::from_secs(1);
            let lang = *h.read_languages(timeout).ok()?.first()?;
            h.read_serial_number_string(lang, desc, timeout).ok().filter(|s| !s.trim().is_empty())
        }) } else { None };
        Found { bus: d.bus_number(), address: d.address(), vid: desc.vendor_id(), pid: desc.product_id(), bcd,
            product: if session { None } else { h.and_then(|h| h.read_product_string_ascii(desc).ok()) },
            readable: h.is_some(), ports: d.port_numbers().unwrap_or_default(), serial }
    }
}

pub fn bcd_version(bcd: u16) -> String { format!("{}.{}", bcd >> 8, bcd & 0xff) }

pub fn list_microsoft() -> Result<Vec<Found>, String> {
    let ctx = rusb::Context::new().map_err(|e| e.to_string())?;
    let mut v = Vec::new();
    for d in ctx.devices().map_err(|e| e.to_string())?.iter() {
        let desc = match d.device_descriptor() { Ok(x) => x, Err(_) => continue };
        if desc.vendor_id() != 0x045e { continue; }
        v.push(Found::from_device(&d, &desc, d.open().ok().as_ref(), false));
    }
    Ok(v)
}

/// Xbox accessories: Microsoft devices that speak GIP (vendor class 0xff/0x47/0xd0) or have a known PID.
pub fn list_xbox() -> Result<Vec<Found>, String> { xbox_devices(false) }

/// Only operations that claim the controller need its USB serial, not status polling.
pub fn list_for_session() -> Result<Vec<Found>, String> { xbox_devices(true) }

fn xbox_devices(session: bool) -> Result<Vec<Found>, String> {
    let ctx = rusb::Context::new().map_err(|e| e.to_string())?;
    let mut v = Vec::new();
    for d in ctx.devices().map_err(|e| e.to_string())?.iter() {
        let desc = match d.device_descriptor() { Ok(x) => x, Err(_) => continue };
        if desc.vendor_id() != 0x045e { continue; }
        let gip = d.active_config_descriptor().map(|c| c.interfaces().any(|i| i.descriptors().any(|a| a.class_code() == 0xff && a.sub_class_code() == 0x47 && a.protocol_code() == 0xd0))).unwrap_or(false);
        if !gip && crate::known::model_for_pid(desc.product_id()).is_none() { continue; }
        v.push(Found::from_device(&d, &desc, d.open().ok().as_ref(), session));
    }
    Ok(v)
}
