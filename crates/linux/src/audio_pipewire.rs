//! The microphone through the pipewire crate (feature `audio-pipewire`): a capture stream of
//! 16 kHz mono S16LE (PipeWire converts) on its own thread with its own main loop, opened at the
//! start of a recording and closed at the stop. Links libpipewire-0.3. Measured against
//! pw-record and cpal by measurement on an XFCE desktop.

use super::audio::{Options, Sink};
use pipewire as pw;
use pw::spa;
use std::cell::RefCell;
use std::rc::Rc;

pub struct PwStream {
    stop: pw::channel::Sender<()>,
    thread: Option<std::thread::JoinHandle<Result<Sink, String>>>,
}

fn run(sink: Sink, opts: Options, stop: pw::channel::Receiver<()>, ready: std::sync::mpsc::Sender<Result<(), String>>) -> Result<Sink, String> {
    pw::init();
    let e = |e: pw::Error| e.to_string();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_rc(None).map_err(e)?;
    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => dictation_core::identity_name!(),
    };
    if let Some(t) = &opts.target {
        props.insert("target.object", t.as_str());
    }
    if opts.capture_sink {
        props.insert("stream.capture.sink", "true");
    }
    let stream = pw::stream::StreamBox::new(&core, concat!(dictation_core::brand_display_name!(), " dictation"), props).map_err(e)?;
    let slot = Rc::new(RefCell::new(Some(sink)));
    let in_cb = slot.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            if let Some(mut buffer) = stream.dequeue_buffer() {
                let datas = buffer.datas_mut();
                if let Some(d) = datas.first_mut() {
                    let n = d.chunk().size() as usize;
                    let off = d.chunk().offset() as usize;
                    if let (Some(bytes), Some(sink)) = (d.data(), in_cb.borrow_mut().as_mut()) {
                        let end = (off + n).min(bytes.len());
                        sink.push(&bytes[off.min(end)..end]);
                    }
                }
            }
        })
        .register()
        .map_err(e)?;
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::S16LE);
    info.set_rate(16_000);
    info.set_channels(1);
    let obj = spa::pod::Object { type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(), id: spa::param::ParamType::EnumFormat.as_raw(), properties: info.into() };
    let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj)).map_err(|e| format!("{e:?}"))?.0.into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&values).ok_or("the format pod")?];
    // Not RT_PROCESS: the callback writes a file, which a realtime thread must not do.
    stream.connect(spa::utils::Direction::Input, None, pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS, &mut params).map_err(e)?;
    let ml = mainloop.clone();
    let _stop = stop.attach(mainloop.loop_(), move |()| ml.quit());
    let _ = ready.send(Ok(()));
    mainloop.run();
    let _ = stream.disconnect();
    let sink = slot.borrow_mut().take().ok_or("the capture lost its file")?;
    Ok(sink)
}

impl PwStream {
    pub fn start(sink: Sink, opts: &Options) -> Result<PwStream, String> {
        let (stop_tx, stop_rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let opts = opts.clone();
        let err_tx = ready_tx.clone();
        let thread = std::thread::Builder::new()
            .name("pipewire".into())
            .spawn(move || {
                let r = run(sink, opts, stop_rx, ready_tx);
                if let Err(e) = &r {
                    let _ = err_tx.send(Err(e.clone()));
                }
                r
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(PwStream { stop: stop_tx, thread: Some(thread) }),
            Ok(Err(e)) => Err(format!("PipeWire: {e}")),
            Err(_) => Err("PipeWire did not answer in 5 s".into()),
        }
    }
}

impl super::audio::Capture for PwStream {
    fn alive(&mut self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn stop(mut self: Box<Self>) -> Result<Sink, String> {
        let _ = self.stop.send(());
        self.thread.take().unwrap().join().map_err(|_| "the PipeWire thread panicked".to_string())?
    }
}
