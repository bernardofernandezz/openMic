//! The filter that sits between a microphone and every application.
//!
//! Two streams: one captures from the microphone, the other is an
//! `Audio/Source` marked as a WirePlumber *smart filter* for that microphone.
//! WirePlumber then routes every application that opens the microphone through
//! it, including those that ask for the microphone by name. When nothing is
//! recording both streams are paused and the microphone can sleep.

use super::pod::{self, Fifo};
use crate::processor::Processor;
use anyhow::Result;
use pipewire as pw;
use pw::properties::properties;
use pw::spa::utils::Direction;
use pw::stream::{StreamFlags, StreamListener, StreamRc, StreamState};
use pw::sys;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Largest cycle we accept in one go; PipeWire's own limit is 8192.
const MAX_BLOCK: usize = 16_384;
/// Backlog beyond one cycle that is thrown away rather than kept as delay.
const MAX_BACKLOG: usize = 1024;

pub struct Target<'a> {
    pub node_name: &'a str,
    pub description: &'a str,
}

/// Used by the audio thread only.
struct Rt {
    capture: *mut sys::pw_stream,
    source: *mut sys::pw_stream,
    processor: Processor,
    block: Box<[f32]>,
    fifo: Fifo,
    reset: Arc<AtomicBool>,
}

impl Rt {
    /// # Safety
    /// Only from the source stream's process callback.
    unsafe fn run(&mut self) {
        if self.reset.swap(false, Relaxed) {
            self.fifo.clear();
            self.processor.reset();
        }
        let mut n = 0;
        let block = &mut self.block;
        unsafe {
            pod::drain_capture(self.capture, |s| {
                let take = s.len().min(MAX_BLOCK - n);
                block[n..n + take].copy_from_slice(&s[..take]);
                n += take;
            });
        }
        self.processor.process(&mut self.block[..n]);
        self.fifo.push(&self.block[..n]);
        let fifo = &mut self.fifo;
        unsafe {
            pod::fill_playback(self.source, n, |out| {
                fifo.pop(out);
                if fifo.len() > MAX_BACKLOG + out.len() {
                    fifo.skip(fifo.len() - out.len());
                }
            });
        }
    }
}

pub struct Pipeline {
    // Order matters: removing the listeners waits for the audio thread, and
    // only then may what the callbacks point to go away.
    listeners: Vec<StreamListener<()>>,
    _rt: Box<Rt>,
    source: StreamRc,
    capture: StreamRc,
    latency: usize,
}

impl Pipeline {
    pub fn new(core: &pw::core::CoreRc, target: &Target, processor: Processor) -> Result<Self> {
        // Unique per microphone: the node name already is.
        let name = format!("openmic.{}", target.node_name);
        let group = format!("{name}-{}", std::process::id());
        let capture = StreamRc::new(
            core.clone(),
            "openmic capture",
            properties! {
                "node.name" => format!("{name}.capture"),
                "node.description" => format!("{} (entrada do openMic)", target.description),
                "media.type" => "Audio",
                "media.category" => "Capture",
                "media.role" => "DSP",
                "node.group" => group.clone(),
                "node.link-group" => group.clone(),
                "node.virtual" => "true",
                // Both streams must share one audio thread.
                "node.loop.name" => "data-loop.0",
                // Do not keep the microphone awake by ourselves.
                "node.passive" => "true",
                "target.object" => target.node_name,
                // Unplugged? Wait for it instead of grabbing another mic.
                "node.dont-fallback" => "true",
                "node.linger" => "true",
                "state.restore-props" => "false",
                "state.restore-target" => "false",
            },
        )?;
        let source = StreamRc::new(
            core.clone(),
            "openmic source",
            properties! {
                "node.name" => name.clone(),
                "node.description" => format!("{} (openMic)", target.description),
                "node.nick" => target.description,
                "media.class" => "Audio/Source",
                "media.type" => "Audio",
                "media.role" => "DSP",
                "device.icon-name" => "audio-input-microphone",
                "node.group" => group.clone(),
                "node.link-group" => group,
                "node.virtual" => "true",
                "node.loop.name" => "data-loop.0",
                "filter.smart" => "true",
                "filter.smart.name" => name,
                "filter.smart.target" => serde_json::json!({ "node.name": target.node_name }).to_string(),
            },
        )?;

        let reset = Arc::new(AtomicBool::new(true));
        let mut rt = Box::new(Rt {
            capture: capture.as_raw_ptr(),
            source: source.as_raw_ptr(),
            processor,
            block: vec![0.0; MAX_BLOCK].into(),
            fifo: Fifo::new(MAX_BLOCK * 2),
            reset: reset.clone(),
        });
        let rt_ptr: *mut Rt = &mut *rt;

        let mut listeners = Vec::new();
        listeners.push(
            capture
                .add_local_listener::<()>()
                .state_changed(move |s, _, _, new| {
                    if new == StreamState::Paused {
                        reset.store(true, Relaxed);
                        let _ = s.flush(false);
                    }
                })
                .register()?,
        );
        let (capture_ptr, source_ptr) = (capture.as_raw_ptr(), source.as_raw_ptr());
        listeners.push(
            capture
                .add_local_listener::<()>()
                // SAFETY: both streams outlive their listeners, see `Pipeline`.
                .process(move |_, _| unsafe {
                    if sys::pw_stream_trigger_process(source_ptr) < 0 {
                        pod::drain_capture(capture_ptr, |_| {});
                    }
                })
                .register()?,
        );
        listeners.push(
            source
                .add_local_listener::<()>()
                // SAFETY: `rt` outlives this listener and nothing else uses it.
                .process(move |_, _| unsafe { (*rt_ptr).run() })
                .register()?,
        );

        let format = pod::format();
        let base = StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
        // The source first: it has to be there when the capture triggers it.
        source.connect(
            Direction::Output,
            None,
            base | StreamFlags::TRIGGER,
            &mut [pod::as_pod(&format)],
        )?;
        let asynchronous = StreamFlags::from_bits_retain(sys::pw_stream_flags_PW_STREAM_FLAG_ASYNC);
        capture.connect(
            Direction::Input,
            None,
            base | asynchronous,
            &mut [pod::as_pod(&format)],
        )?;
        Ok(Self {
            listeners,
            _rt: rt,
            source,
            capture,
            latency: 0,
        })
    }

    pub fn source_id(&self) -> u32 {
        self.source.node_id()
    }

    pub fn capture_id(&self) -> u32 {
        self.capture.node_id()
    }

    /// Advertise the processing delay when it changes.
    pub fn report_latency(&mut self, frames: usize) {
        if frames != self.latency {
            self.latency = frames;
            let _ = self
                .source
                .update_params(&mut [pod::as_pod(&pod::latency(frames as i32))]);
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.capture.set_active(false);
        let _ = self.source.set_active(false);
        self.listeners.clear();
    }
}

/// An invisible listener on our own source. While it exists the microphone and
/// the filter run even though no application is recording, so the window can
/// show live levels.
pub struct KeepAlive {
    listener: Option<StreamListener<()>>,
    stream: StreamRc,
}

impl KeepAlive {
    pub fn new(core: &pw::core::CoreRc, mic_node_name: &str) -> Result<Self> {
        let stream = StreamRc::new(
            core.clone(),
            "openmic meter",
            properties! {
                "node.name" => "openmic.meter",
                "node.description" => "openMic (medidor)",
                "media.type" => "Audio",
                "media.category" => "Capture",
                "media.role" => "DSP",
                "stream.monitor" => "true",
                "target.object" => mic_node_name,
                "node.dont-fallback" => "true",
                "node.linger" => "true",
                "node.latency" => "256/48000",
                "state.restore-props" => "false",
                "state.restore-target" => "false",
            },
        )?;
        let ptr = stream.as_raw_ptr();
        let listener = stream
            .add_local_listener::<()>()
            // SAFETY: the stream outlives its listener, see `Drop`.
            .process(move |_, _| unsafe { pod::drain_capture(ptr, |_| {}) })
            .register()?;
        stream.connect(
            Direction::Input,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut [pod::as_pod(&pod::format())],
        )?;
        Ok(Self {
            listener: Some(listener),
            stream,
        })
    }

    pub fn node_id(&self) -> u32 {
        self.stream.node_id()
    }
}

impl Drop for KeepAlive {
    fn drop(&mut self) {
        let _ = self.stream.set_active(false);
        self.listener = None;
    }
}
