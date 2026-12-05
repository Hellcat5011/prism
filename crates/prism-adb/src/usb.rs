//! ADB over USB (libusb): the phone's ADB interface is class 0xff, subclass 0x42, protocol 1
//! with one bulk endpoint each way. Each write is one transfer (header and payload apart,
//! a zero-length packet after a payload that fills whole packets).

use crate::conn::{Reader, Transport, Writer};
use rusb::{Direction, TransferType, UsbContext};
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct UsbPhone {
    pub serial: String,
    pub name: String,
    bus: u8,
    address: u8,
}

/// Phones with USB debugging on (their ADB interface is visible even before we are allowed).
pub fn list() -> Vec<UsbPhone> {
    let mut out = Vec::new();
    let Ok(devices) = rusb::devices() else { return out };
    for d in devices.iter() {
        if find_interface(&d).is_none() {
            continue;
        }
        let (mut serial, mut name) = (String::new(), String::new());
        if let (Ok(desc), Ok(h)) = (d.device_descriptor(), d.open()) {
            serial = h.read_serial_number_string_ascii(&desc).unwrap_or_default();
            let maker = h.read_manufacturer_string_ascii(&desc).unwrap_or_default();
            let product = h.read_product_string_ascii(&desc).unwrap_or_default();
            name = format!("{maker} {product}").trim().to_string();
        }
        out.push(UsbPhone { serial, name, bus: d.bus_number(), address: d.address() });
    }
    out
}

/// (interface, in endpoint, out endpoint, max packet size of out)
fn find_interface<T: UsbContext>(d: &rusb::Device<T>) -> Option<(u8, u8, u8, usize)> {
    let cfg = d.active_config_descriptor().ok()?;
    for iface in cfg.interfaces() {
        for alt in iface.descriptors() {
            if alt.class_code() != 0xff || alt.sub_class_code() != 0x42 || alt.protocol_code() != 0x01 {
                continue;
            }
            let (mut inp, mut out, mut max) = (None, None, 512);
            for ep in alt.endpoint_descriptors() {
                if ep.transfer_type() != TransferType::Bulk {
                    continue;
                }
                match ep.direction() {
                    Direction::In => inp = Some(ep.address()),
                    Direction::Out => {
                        out = Some(ep.address());
                        max = ep.max_packet_size() as usize;
                    }
                }
            }
            if let (Some(i), Some(o)) = (inp, out) {
                return Some((alt.interface_number(), i, o, max));
            }
        }
    }
    None
}

pub struct UsbTransport {
    handle: Arc<rusb::DeviceHandle<rusb::GlobalContext>>,
    ep_in: u8,
    ep_out: u8,
    max_packet: usize,
}

impl UsbTransport {
    pub fn open(phone: &UsbPhone) -> Result<UsbTransport, String> {
        let devices = rusb::devices().map_err(|e| format!("USB: {e}"))?;
        let d = devices.iter().find(|d| d.bus_number() == phone.bus && d.address() == phone.address).ok_or("USB: the phone is gone")?;
        let (iface, ep_in, ep_out, max_packet) = find_interface(&d).ok_or("USB: no ADB interface")?;
        let handle = d.open().map_err(|e| match e {
            rusb::Error::Access => "USB: no permission for the phone (install android-udev, then plug it in again)".to_string(),
            e => format!("USB: {e}"),
        })?;
        let _ = handle.set_auto_detach_kernel_driver(true);
        handle.claim_interface(iface).map_err(|e| format!("USB: cannot claim the ADB interface ({e}); is another adb running?"))?;
        // Start clean: stale data from an earlier session would break the first message.
        let _ = handle.clear_halt(ep_in);
        let _ = handle.clear_halt(ep_out);
        Ok(UsbTransport { handle: Arc::new(handle), ep_in, ep_out, max_packet })
    }
}

struct UsbReader {
    handle: Arc<rusb::DeviceHandle<rusb::GlobalContext>>,
    ep: u8,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
}

impl Read for UsbReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.len {
            match self.handle.read_bulk(self.ep, &mut self.buf, Duration::from_secs(3600)) {
                Ok(n) => {
                    self.pos = 0;
                    self.len = n;
                }
                Err(rusb::Error::Timeout) => continue,
                Err(e) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, format!("USB: {e}"))),
            }
        }
        let n = out.len().min(self.len - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct UsbWriter {
    handle: Arc<rusb::DeviceHandle<rusb::GlobalContext>>,
    ep: u8,
    max_packet: usize,
}

impl Write for UsbWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut sent = 0;
        while sent < data.len() {
            match self.handle.write_bulk(self.ep, &data[sent..], Duration::from_secs(10)) {
                Ok(n) => sent += n,
                Err(e) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, format!("USB: {e}"))),
            }
        }
        if !data.is_empty() && data.len().is_multiple_of(self.max_packet) {
            let _ = self.handle.write_bulk(self.ep, &[], Duration::from_secs(10));
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Transport for UsbTransport {
    fn split(self: Box<Self>) -> io::Result<(Reader, Writer)> {
        let r = UsbReader { handle: self.handle.clone(), ep: self.ep_in, buf: vec![0u8; 1024 * 1024 + 64], pos: 0, len: 0 };
        let w = UsbWriter { handle: self.handle, ep: self.ep_out, max_packet: self.max_packet.max(1) };
        Ok((Box::new(r), Box::new(w)))
    }
}
