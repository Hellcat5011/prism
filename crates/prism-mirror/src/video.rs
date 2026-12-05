//! The phone's H.264 stream decoded (FFmpeg, low delay) straight into shared-memory slots
//! that the window turns into wl_buffers. A slot is free, holds a frame waiting to be shown,
//! or is on screen until the compositor releases it; with no free slot a frame is dropped
//! (the next one is newer anyway).

use crate::session::{read_packet, read_codec, Packet};
use ffmpeg_next as ff;
use ff::format::Pixel;
use ff::software::scaling;
use prism_adb::Stream;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

pub const SLOTS: usize = 3;
pub const FREE: u8 = 0;
pub const QUEUED: u8 = 1;
pub const SHOWN: u8 = 2;
/// scrcpy's codec id for H.264 ("h264" as ASCII).
const CODEC_H264: u32 = 0x6832_3634;

pub struct Pool {
    pub fd: OwnedFd,
    map: *mut u8,
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub state: [AtomicU8; SLOTS],
    /// Unique per pool, so the window knows which buffers a frame belongs to.
    pub id: u64,
}

unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

impl Pool {
    fn new(w: u32, h: u32, id: u64) -> std::io::Result<Pool> {
        let stride = w * 4;
        let size = stride as usize * h as usize * SLOTS;
        let fd = unsafe { libc::memfd_create(c"prism-mirror".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        if unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let map = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Pool { fd, map: map as *mut u8, w, h, stride, state: Default::default(), id })
    }

    pub fn slot_size(&self) -> usize {
        self.stride as usize * self.h as usize
    }

    pub fn total_size(&self) -> usize {
        self.slot_size() * SLOTS
    }

    /// Start of slot `i`. Only the decoder writes, and only into a FREE slot it then marks
    /// QUEUED, so no one else reads it meanwhile.
    fn slot_ptr(&self, i: usize) -> *mut u8 {
        unsafe { self.map.add(i * self.slot_size()) }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.map as *mut libc::c_void, self.total_size()) };
    }
}

pub enum VideoMsg {
    /// Frames now come in this pool (first frame, rotation).
    Pool(Arc<Pool>),
    Frame { pool: u64, slot: usize },
    Ended(String),
}

/// Run on its own thread until the stream ends.
pub fn run(mut s: Stream, tx: Sender<VideoMsg>, wake: impl Fn()) {
    let send = |m: VideoMsg| {
        let ok = tx.send(m).is_ok();
        wake();
        ok
    };
    let end = match decode(&mut s, &send) {
        Ok(()) => "the phone ended the mirror".to_string(),
        Err(e) => e,
    };
    send(VideoMsg::Ended(end));
}

fn decode(s: &mut Stream, send: &dyn Fn(VideoMsg) -> bool) -> Result<(), String> {
    ff::init().map_err(|e| format!("FFmpeg: {e}"))?;
    let codec = read_codec(s).map_err(|e| format!("video: {e}"))?;
    match codec {
        0 => return Err("the phone could not capture the screen".into()),
        1 => return Err("the mirror server failed on the phone".into()),
        CODEC_H264 => {}
        other => return Err(format!("unexpected video codec {other:08x}")),
    }
    let h264 = ff::decoder::find(ff::codec::Id::H264).ok_or("FFmpeg has no H.264 decoder")?;
    let mut ctx = ff::codec::context::Context::new_with_codec(h264);
    // Low delay: frames out as soon as they are decoded; slice threads add no latency.
    unsafe {
        (*ctx.as_mut_ptr()).flags |= ff::ffi::AV_CODEC_FLAG_LOW_DELAY as i32;
    }
    ctx.set_threading(ff::threading::Config { kind: ff::threading::Type::Slice, count: 0 });
    let mut dec = ctx.decoder().video().map_err(|e| format!("H.264 decoder: {e}"))?;

    let mut pool: Option<Arc<Pool>> = None;
    let mut pool_id = 0u64;
    let mut scaler: Option<(scaling::Context, Pixel, u32, u32)> = None;
    let mut config: Vec<u8> = Vec::new();
    let mut frame = ff::frame::Video::empty();
    loop {
        let pkt = match read_packet(s) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(format!("video: {e}")),
        };
        let (pts, data) = match pkt {
            Packet::Session => continue,
            Packet::Media { config: true, data, .. } => {
                // SPS/PPS: decoders want them in front of the next frame.
                config = data;
                continue;
            }
            Packet::Media { pts, mut data, .. } => {
                if !config.is_empty() {
                    let mut d = std::mem::take(&mut config);
                    d.append(&mut data);
                    data = d;
                }
                (pts, data)
            }
        };
        let mut p = ff::Packet::copy(&data);
        p.set_pts(Some(pts as i64));
        if let Err(e) = dec.send_packet(&p) {
            eprintln!("[prism-mirror] decode: {e}");
            continue;
        }
        while dec.receive_frame(&mut frame).is_ok() {
            let (w, h) = (frame.width(), frame.height());
            if w == 0 || h == 0 {
                continue;
            }
            if pool.as_ref().is_none_or(|p| p.w != w || p.h != h) {
                pool_id += 1;
                eprintln!("[prism-mirror] picture {w}x{h}");
                let np = Arc::new(Pool::new(w, h, pool_id).map_err(|e| format!("shared memory: {e}"))?);
                if !send(VideoMsg::Pool(np.clone())) {
                    return Ok(());
                }
                pool = Some(np);
            }
            let pl = pool.as_ref().unwrap();
            let Some(slot) = (0..SLOTS).find(|&i| pl.state[i].load(Ordering::Acquire) == FREE) else {
                continue; // all busy: drop this frame
            };
            if scaler.as_ref().is_none_or(|(_, f, sw, sh)| *f != frame.format() || *sw != w || *sh != h) {
                let sc = scaling::Context::get(frame.format(), w, h, Pixel::BGRA, w, h, scaling::Flags::BILINEAR).map_err(|e| format!("scaler: {e}"))?;
                scaler = Some((sc, frame.format(), w, h));
            }
            let (sc, ..) = scaler.as_mut().unwrap();
            // SAFETY: see `slot_ptr`; the slot is FREE, so only we touch it.
            let dst = unsafe { std::slice::from_raw_parts_mut(pl.slot_ptr(slot), pl.slot_size()) };
            convert_into(sc, &frame, dst, pl.stride as usize)?;
            pl.state[slot].store(QUEUED, Ordering::Release);
            if !send(VideoMsg::Frame { pool: pl.id, slot }) {
                return Ok(());
            }
        }
    }
}

/// Scale/convert `src` into BGRA rows of `stride` bytes in `dst`.
fn convert_into(sc: &mut scaling::Context, src: &ff::frame::Video, dst: &mut [u8], stride: usize) -> Result<(), String> {
    unsafe {
        let s = src.as_ptr();
        let mut dst_data: [*mut u8; 4] = [dst.as_mut_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()];
        let dst_stride: [i32; 4] = [stride as i32, 0, 0, 0];
        let r = ff::ffi::sws_scale(sc.as_mut_ptr(), (*s).data.as_ptr() as *const *const u8, (*s).linesize.as_ptr(), 0, src.height() as i32, dst_data.as_mut_ptr(), dst_stride.as_ptr());
        if r < 0 {
            return Err("scaler failed".into());
        }
    }
    Ok(())
}
