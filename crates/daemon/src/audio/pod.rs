//! SPA pods, stream buffers and a small FIFO shared by all streams.

use pipewire as pw;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pw::spa::pod::{Object, Pod, Property, Value, serialize::PodSerializer};
use pw::spa::sys as ss;
use pw::spa::utils::Id;
use pw::sys;

pub fn serialize(v: &Value) -> Vec<u8> {
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), v)
        .expect("serializing to memory cannot fail")
        .0
        .into_inner()
}

pub fn as_pod(bytes: &[u8]) -> &Pod {
    Pod::from_bytes(bytes).expect("bytes come from `serialize`")
}

/// The only format we speak: 32-bit float, mono, 48 kHz. PipeWire converts.
pub fn format() -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(48_000);
    info.set_channels(1);
    let mut position = [0u32; ss::SPA_AUDIO_MAX_CHANNELS as usize];
    position[0] = ss::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    serialize(&Value::Object(Object {
        type_: ss::SPA_TYPE_OBJECT_Format,
        id: ss::SPA_PARAM_EnumFormat,
        properties: info.into(),
    }))
}

/// Tell applications how old our audio is, so video can be kept in sync.
pub fn latency(frames: i32) -> Vec<u8> {
    serialize(&Value::Object(Object {
        type_: ss::SPA_TYPE_OBJECT_ParamLatency,
        id: ss::SPA_PARAM_Latency,
        properties: vec![
            Property::new(
                ss::SPA_PARAM_LATENCY_direction,
                Value::Id(Id(ss::SPA_DIRECTION_OUTPUT)),
            ),
            Property::new(ss::SPA_PARAM_LATENCY_minRate, Value::Int(frames)),
            Property::new(ss::SPA_PARAM_LATENCY_maxRate, Value::Int(frames)),
        ],
    }))
}

/// Call `f` with every queued capture buffer.
///
/// # Safety
/// `stream` must be a live, connected stream and this its process callback.
pub unsafe fn drain_capture(stream: *mut sys::pw_stream, mut f: impl FnMut(&[f32])) {
    unsafe {
        loop {
            let b = sys::pw_stream_dequeue_buffer(stream);
            if b.is_null() {
                return;
            }
            let buffer = &*(*b).buffer;
            if buffer.n_datas > 0 {
                let d = &*buffer.datas;
                if !d.data.is_null() && !d.chunk.is_null() {
                    let offset = (*d.chunk).offset.min(d.maxsize) as usize;
                    let size = (*d.chunk).size.min(d.maxsize - offset as u32) as usize;
                    f(std::slice::from_raw_parts(
                        d.data.cast::<u8>().add(offset).cast(),
                        size / 4,
                    ));
                }
            }
            sys::pw_stream_queue_buffer(stream, b);
        }
    }
}

/// Fill one playback buffer. `f` receives exactly the samples the graph wants
/// this cycle (`fallback` when it does not say). Returns false without a
/// buffer.
///
/// # Safety
/// Same as [`drain_capture`].
pub unsafe fn fill_playback(
    stream: *mut sys::pw_stream,
    fallback: usize,
    f: impl FnOnce(&mut [f32]),
) -> bool {
    unsafe {
        let b = sys::pw_stream_dequeue_buffer(stream);
        if b.is_null() {
            return false;
        }
        let buffer = &*(*b).buffer;
        if buffer.n_datas > 0 {
            let d = &*buffer.datas;
            if !d.data.is_null() && !d.chunk.is_null() {
                let want = match (*b).requested {
                    0 => fallback,
                    n => n as usize,
                };
                let n = want.min(d.maxsize as usize / 4);
                f(std::slice::from_raw_parts_mut(d.data.cast(), n));
                let chunk = &mut *d.chunk;
                chunk.offset = 0;
                chunk.stride = 4;
                chunk.size = n as u32 * 4;
            }
        }
        sys::pw_stream_queue_buffer(stream, b);
        true
    }
}

/// Fixed-capacity sample queue for use within one thread.
pub struct Fifo {
    buf: Box<[f32]>,
    read: usize,
    len: usize,
}

impl Fifo {
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: vec![0.0; capacity].into(),
            read: 0,
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn clear(&mut self) {
        (self.read, self.len) = (0, 0);
    }

    /// Append, dropping the oldest samples when full.
    pub fn push(&mut self, samples: &[f32]) {
        for &s in samples {
            if self.len == self.buf.len() {
                self.skip(1);
            }
            self.buf[(self.read + self.len) % self.buf.len()] = s;
            self.len += 1;
        }
    }

    /// Fill `out`, padding with silence when there is not enough.
    pub fn pop(&mut self, out: &mut [f32]) {
        for o in out {
            *o = if self.len > 0 {
                self.buf[self.read]
            } else {
                0.0
            };
            self.skip(1);
        }
    }

    pub fn skip(&mut self, n: usize) {
        let n = n.min(self.len);
        self.read = (self.read + n) % self.buf.len();
        self.len -= n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_wraps_pads_and_drops_the_oldest() {
        let mut f = Fifo::new(4);
        f.push(&[1.0, 2.0, 3.0]);
        let mut o = [0.0; 2];
        f.pop(&mut o);
        assert_eq!(o, [1.0, 2.0]);
        f.push(&[4.0, 5.0, 6.0, 7.0]);
        let mut o = [9.0; 5];
        f.pop(&mut o);
        assert_eq!(o, [4.0, 5.0, 6.0, 7.0, 0.0]);
        assert_eq!(f.len(), 0);
    }
}
