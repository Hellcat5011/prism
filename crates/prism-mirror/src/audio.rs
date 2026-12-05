//! The phone's sound (Android 11+): raw 48 kHz stereo s16le from the server, played through
//! a PipeWire stream. The ring keeps latency low: playback waits for a small cushion before
//! starting, and anything beyond the cap is dropped (the phone's clock drifts from ours).

use crate::session::{read_codec, read_packet, Packet};
use pipewire as pw;
use pw::{properties::properties, spa};
use prism_adb::Stream;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
/// scrcpy's codec id for raw PCM ("\0raw").
const CODEC_RAW: u32 = 0x0072_6177;
/// Start playing once this much is buffered (samples, both channels).
const CUSHION: usize = RATE as usize * CHANNELS * 40 / 1000;
/// Never keep more than this.
const CAP: usize = RATE as usize * CHANNELS * 150 / 1000;

#[derive(Default)]
struct Ring {
    samples: VecDeque<i16>,
    playing: bool,
}

type Shared = Arc<Mutex<Ring>>;

/// Read the audio stream until it ends (on its own thread).
pub fn run(mut s: Stream) {
    let codec = match read_codec(&mut s) {
        Ok(c) => c,
        Err(_) => return,
    };
    match codec {
        0 => {
            eprintln!("[prism-mirror] the phone does not share its sound (Android 11+ only, some apps forbid it)");
            return;
        }
        CODEC_RAW => {}
        other => {
            eprintln!("[prism-mirror] audio: unexpected codec {other:08x}");
            return;
        }
    }
    let ring: Shared = Default::default();
    let play = ring.clone();
    std::thread::spawn(move || {
        if let Err(e) = playback(play) {
            eprintln!("[prism-mirror] audio: {e}");
        }
    });
    while let Ok(p) = read_packet(&mut s) {
        if let Packet::Media { config: false, data, .. } = p {
            let mut r = ring.lock().unwrap();
            r.samples.extend(data.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)));
            let excess = r.samples.len().saturating_sub(CAP);
            if excess > 0 {
                // Drop whole frames only, keeping left/right in place.
                r.samples.drain(..excess - excess % CHANNELS);
            }
        }
    }
}

fn playback(ring: Shared) -> Result<(), String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| format!("PipeWire: {e}"))?;
    let props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Game",
        *pw::keys::NODE_NAME => "prism-mirror",
        *pw::keys::APP_NAME => "Phone Mirror",
        *pw::keys::NODE_LATENCY => "480/48000",
    };
    let stream = pw::stream::StreamBox::new(&core, "Phone", props).map_err(|e| e.to_string())?;
    let _listener = stream
        .add_local_listener_with_user_data(ring)
        .process(|stream, ring| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let Some(bytes) = d.data() else { return };
            let frames = bytes.len() / (2 * CHANNELS);
            let want = frames * CHANNELS;
            let mut r = ring.lock().unwrap();
            if !r.playing && r.samples.len() >= CUSHION {
                r.playing = true;
            }
            let have = if r.playing { r.samples.len().min(want) } else { 0 };
            for (i, s) in r.samples.drain(..have).enumerate() {
                bytes[i * 2..i * 2 + 2].copy_from_slice(&s.to_le_bytes());
            }
            bytes[have * 2..want * 2].fill(0);
            if have < want {
                // Ran dry: build the cushion up again.
                r.playing = false;
            }
            drop(r);
            let chunk = d.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = (2 * CHANNELS) as i32;
            *chunk.size_mut() = (want * 2) as u32;
        })
        .register()
        .map_err(|e| e.to_string())?;
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::S16LE);
    info.set_rate(RATE);
    info.set_channels(CHANNELS as u32);
    let obj = spa::pod::Object { type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(), id: spa::param::ParamType::EnumFormat.as_raw(), properties: info.into() };
    let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj)).map_err(|e| format!("{e:?}"))?.0.into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&values).ok_or("bad format pod")?];
    stream
        .connect(spa::utils::Direction::Output, None, pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS, &mut params)
        .map_err(|e| e.to_string())?;
    mainloop.run();
    Ok(())
}
