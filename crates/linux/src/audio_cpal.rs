//! The microphone through cpal (feature `audio-cpal`): ALSA's default capture device, which on
//! Ubuntu is PipeWire's ALSA plugin, asked for 16 kHz mono i16. Links libasound. Measured
//! against pw-record and the pipewire crate. cpal has no
//! way to name a PipeWire node; `DICTATION_TARGET` is passed on as `PIPEWIRE_NODE`, which
//! the ALSA plugin reads.

use super::audio::{Options, Sink};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{Arc, Mutex};

pub struct CpalStream {
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<Result<Sink, String>>>,
}

impl CpalStream {
    pub fn start(sink: Sink, opts: &Options) -> Result<CpalStream, String> {
        if let Some(t) = &opts.target {
            std::env::set_var("PIPEWIRE_NODE", t);
        }
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        // The stream is not Send: it lives on its own thread, which waits for the stop.
        let thread = std::thread::Builder::new()
            .name("cpal".into())
            .spawn(move || {
                let shared = Arc::new(Mutex::new(Some(sink)));
                let in_cb = shared.clone();
                let built = (|| {
                    let host = cpal::default_host();
                    let dev = host.default_input_device().ok_or("no input device")?;
                    let cfg = cpal::StreamConfig { channels: 1, sample_rate: 16_000, buffer_size: cpal::BufferSize::Default };
                    let s = dev
                        .build_input_stream::<i16, _, _>(
                            cfg,
                            move |data: &[i16], _| {
                                let bytes: &[u8] = unsafe { std::slice::from_raw_parts(data.as_ptr().cast(), data.len() * 2) };
                                if let Some(s) = in_cb.lock().unwrap().as_mut() {
                                    s.push(bytes);
                                }
                            },
                            |e| eprintln!("cpal: {e}"),
                            None,
                        )
                        .map_err(|e| e.to_string())?;
                    s.play().map_err(|e| e.to_string())?;
                    Ok::<_, String>(s)
                })();
                match built {
                    Ok(stream) => {
                        let _ = ready_tx.send(Ok(()));
                        let _ = stop_rx.recv();
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.clone()));
                        return Err(e);
                    }
                }
                let sink = shared.lock().unwrap().take().ok_or("the capture lost its file")?;
                Ok(sink)
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(CpalStream { stop: stop_tx, thread: Some(thread) }),
            Ok(Err(e)) => Err(format!("cpal: {e}")),
            Err(_) => Err("cpal did not answer in 5 s".into()),
        }
    }
}

impl super::audio::Capture for CpalStream {
    fn alive(&mut self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn stop(mut self: Box<Self>) -> Result<Sink, String> {
        let _ = self.stop.send(());
        self.thread.take().unwrap().join().map_err(|_| "the cpal thread panicked".to_string())?
    }
}
