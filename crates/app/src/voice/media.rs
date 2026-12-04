//! Owns every browser media resource, including a stream that arrives after cancellation.

use super::mic::{Mic, RATE};
use futures_channel::oneshot;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::js_sys::{Object, Reflect};
use web_sys::wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{
    AudioBufferSourceNode, AudioContext, AudioProcessingEvent, AudioScheduledSourceNode, Event,
    MediaStream, MediaStreamAudioSourceNode, MediaStreamConstraints, MediaStreamTrack,
    ScriptProcessorNode,
};

const PROCESSOR: u32 = 2048;
const LEAD_S: f64 = 0.08;
// The hub can return up to two seconds of playback. Never accumulate a longer backlog.
const PLAYBACK_S: f64 = 2.0;
const PLAYBACK_NODES: usize = 100;

struct Context(AudioContext);

impl Drop for Context {
    fn drop(&mut self) {
        if let Ok(closed) = self.0.close() {
            // Observe a close rejection too (the browser might already have closed it).
            spawn_local(async move { drop(JsFuture::from(closed).await) });
        }
    }
}

struct Stream(MediaStream);

impl Drop for Stream {
    fn drop(&mut self) {
        for track in self.0.get_tracks().iter() {
            track.unchecked_into::<MediaStreamTrack>().stop();
        }
    }
}

pub(super) struct Pending {
    context: Context,
    resume: JsFuture,
    stream: oneshot::Receiver<Result<Stream, JsValue>>,
}

impl Pending {
    /// Invoke both APIs synchronously in the owner's click, with context rollback already armed.
    pub(super) fn open() -> Result<Self, JsValue> {
        let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window"))?;
        let devices = window.navigator().media_devices()?;
        let audio = Object::new();
        for key in ["echoCancellation", "noiseSuppression", "autoGainControl"] {
            Reflect::set(&audio, &key.into(), &JsValue::TRUE)?;
        }
        Reflect::set(&audio, &"channelCount".into(), &JsValue::from(1))?;
        let constraints = MediaStreamConstraints::new();
        constraints.set_audio(&audio);
        let context = Context(AudioContext::new()?);
        let resume = JsFuture::from(context.0.resume()?);
        let media = devices.get_user_media_with_constraints(&constraints)?;
        let (sender, stream) = oneshot::channel();
        // A permission promise cannot be canceled. Only this delivery future outlives a canceled
        // press; once its receiver is gone, the late Stream is dropped and all its tracks stop.
        spawn_local(async move {
            let result = JsFuture::from(media)
                .await
                .and_then(JsCast::dyn_into::<MediaStream>)
                .map(Stream);
            drop(sender.send(result));
        });
        Ok(Self {
            context,
            resume,
            stream,
        })
    }

    pub(super) async fn audio(self) -> Result<Audio, JsValue> {
        let Self {
            context,
            resume,
            stream,
        } = self;
        let stream = async {
            stream
                .await
                .map_err(|_| JsValue::from_str("microphone acquisition ended"))?
        };
        let (stream, _) = futures_util::try_join!(stream, resume)?;
        Audio::new(context, stream)
    }
}

pub(super) fn describe(error: &JsValue) -> String {
    error
        .dyn_ref::<web_sys::js_sys::Error>()
        .map_or_else(|| format!("{error:?}"), |e| String::from(e.message()))
}

type Fault = Rc<RefCell<Option<oneshot::Sender<()>>>>;

fn fail(sender: &Fault) {
    if let Some(sender) = sender.borrow_mut().take() {
        drop(sender.send(()));
    }
}

pub(super) struct Audio {
    context: Context,
    _stream: Stream,
    source: MediaStreamAudioSourceNode,
    processor: ScriptProcessorNode,
    tracks: Vec<MediaStreamTrack>,
    on_ended: Closure<dyn FnMut(Event)>,
    on_context: Closure<dyn FnMut(Event)>,
    on_audio: Closure<dyn FnMut(AudioProcessingEvent)>,
    pub(super) fault: oneshot::Receiver<()>,
    mic: Rc<RefCell<Mic>>,
    playing: VecDeque<(AudioBufferSourceNode, f64)>,
    next_at: f64,
}

impl Audio {
    fn new(context: Context, stream: Stream) -> Result<Self, JsValue> {
        let tracks = stream
            .0
            .get_audio_tracks()
            .iter()
            .map(JsCast::unchecked_into::<MediaStreamTrack>)
            .collect::<Vec<_>>();
        if tracks.is_empty() || !stream.0.active() {
            return Err(JsValue::from_str("the microphone stream is inactive"));
        }
        let mic = Rc::new(RefCell::new(Mic::new(f64::from(context.0.sample_rate()))));
        let source = context.0.create_media_stream_source(&stream.0)?;
        let processor = context.0
            .create_script_processor_with_buffer_size_and_number_of_input_channels_and_number_of_output_channels(
                PROCESSOR, 1, 1,
            )?;
        let (sender, fault) = oneshot::channel();
        let sender = Rc::new(RefCell::new(Some(sender)));
        let signal = Rc::clone(&sender);
        let on_ended = Closure::<dyn FnMut(Event)>::new(move |_| fail(&signal));
        let signal = Rc::clone(&sender);
        let on_context = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
            if event.current_target().is_some_and(|context| {
                Reflect::get(context.as_ref(), &"state".into())
                    .is_ok_and(|s| s.as_string().as_deref() == Some("closed"))
            }) {
                fail(&signal);
            }
        });
        let shared = Rc::clone(&mic);
        let on_audio =
            Closure::<dyn FnMut(AudioProcessingEvent)>::new(move |event: AudioProcessingEvent| {
                match event.input_buffer().and_then(|b| b.get_channel_data(0)) {
                    Ok(samples) => shared.borrow_mut().push(&samples),
                    Err(_) => fail(&sender),
                }
            });
        let audio = Self {
            context,
            _stream: stream,
            source,
            processor,
            tracks,
            on_ended,
            on_context,
            on_audio,
            fault,
            mic,
            playing: VecDeque::new(),
            next_at: 0.0,
        };
        // From here on Drop also rolls back partially connected nodes and handlers.
        audio.source.connect_with_audio_node(&audio.processor)?;
        // This keeps the processor running; no input is copied into its silent output buffer.
        audio.processor.connect_with_audio_node(&audio.context.0.destination())?;
        audio
            .processor
            .set_onaudioprocess(Some(audio.on_audio.as_ref().unchecked_ref()));
        audio
            .context
            .0
            .set_onstatechange(Some(audio.on_context.as_ref().unchecked_ref()));
        for track in &audio.tracks {
            track.set_onended(Some(audio.on_ended.as_ref().unchecked_ref()));
        }
        Ok(audio)
    }

    pub(super) fn take_mic(&self) -> Vec<u8> {
        self.mic.borrow_mut().take()
    }

    pub(super) fn play(&mut self, pcm: &[u8]) -> Result<(), JsValue> {
        let (pairs, _) = pcm.as_chunks::<2>();
        let now = self.context.0.current_time();
        while self.playing.front().is_some_and(|(_, end)| *end <= now) {
            if let Some((node, _)) = self.playing.pop_front() {
                drop(node.disconnect());
            }
        }
        if pairs.is_empty() {
            return Ok(());
        }
        let length = u32::try_from(pairs.len()).map_err(|_| JsValue::from_str("audio is too long"))?;
        let duration = f64::from(length) / RATE;
        let mut at = self.next_at.max(now + LEAD_S);
        if self.playing.len() >= PLAYBACK_NODES || at + duration > now + LEAD_S + PLAYBACK_S {
            // A stalled output must not keep old speech ahead of the live conversation.
            self.flush();
            at = now + LEAD_S;
        }
        let samples: Vec<f32> = pairs
            .iter()
            .map(|&b| f32::from(i16::from_le_bytes(b)) / 32768.0)
            .collect();
        let buffer = self.context.0.create_buffer(1, length, 24_000.0)?;
        buffer.copy_to_channel(&samples, 0)?;
        let node = self.context.0.create_buffer_source()?;
        node.set_buffer(Some(&buffer));
        node.connect_with_audio_node(&self.context.0.destination())?;
        if let Err(error) = node.start_with_when(at) {
            drop(node.disconnect());
            return Err(error);
        }
        self.next_at = at + duration;
        self.playing.push_back((node, self.next_at));
        Ok(())
    }

    pub(super) fn flush(&mut self) {
        for (node, _) in self.playing.drain(..) {
            let scheduled: &AudioScheduledSourceNode = node.as_ref();
            drop(scheduled.stop());
            drop(node.disconnect());
        }
        self.next_at = 0.0;
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.context.0.set_onstatechange(None);
        self.flush();
        self.processor.set_onaudioprocess(None);
        for track in &self.tracks {
            track.set_onended(None);
        }
        drop(self.source.disconnect());
        drop(self.processor.disconnect());
    }
}
