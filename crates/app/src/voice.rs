//! Browser voice calls through the gate: this page's microphone and speaker are the call's.
//!
//! Opening a [`Voice`] only reads `voice.status` and shows the configured provider, model and
//! caps; nothing is captured and nothing is paid. A paid call starts only from the owner's press
//! ([`Voice::start`], inside its click handler): the microphone opens, `voice.join` attaches this
//! browser, and every 100 ms one `voice.audio` carries the microphone in and the call's playback
//! out, with exactly one request in flight. A lost gate connection ends the call and is never
//! reconnected on its own; the owner presses again.

use crate::base64 as b64;
use crate::socket::WebSocket;
use futures_channel::mpsc;
use futures_util::{FutureExt, SinkExt, StreamExt, select_biased};
use gloo_net::websocket::Message;
use gloo_timers::future::TimeoutFuture;
use proto::gate::{Hello, Welcome};
use proto::{Reply, Request, Response};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::rc::Rc;
use wasm_bindgen_futures::JsFuture;
use web_sys::js_sys::{Object, Promise, Reflect};
use web_sys::wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{
    AudioBufferSourceNode, AudioContext, AudioProcessingEvent, AudioScheduledSourceNode,
    MediaStream, MediaStreamAudioSourceNode, MediaStreamConstraints, MediaStreamTrack,
    ScriptProcessorNode,
};

/// The call's PCM both ways: 24 kHz mono, 16-bit.
const RATE: f64 = 24_000.0;
/// One 20 ms frame; `voice.audio` carries whole frames only.
const FRAME: usize = 480;
/// Most microphone audio in one request and most kept waiting: 1 s.
const MIC_MAX: usize = 24_000;
/// How often the call exchanges audio with the hub.
const POLL_MS: u32 = 100;
/// A request without its reply this long ends the call.
const RPC_MS: u32 = 8_000;
const HANDSHAKE_MS: u32 = 10_000;
/// Samples per microphone callback (about 43 ms at 48 kHz).
const PROCESSOR: u32 = 2048;
/// Playback starts this far ahead of the audio clock, absorbing request jitter.
const LEAD_S: f64 = 0.08;

/// What the voice control shows. Every text is the owner's language.
#[derive(Clone, Default)]
pub(crate) struct VoiceView {
    /// What voice is doing now.
    pub(crate) status: String,
    /// The provider, model and caps a paid call runs under; shown before the owner starts one.
    pub(crate) offer: Option<String>,
    /// The owner may start a call now.
    pub(crate) can_start: bool,
    /// A call is running; the control offers to end it.
    pub(crate) live: bool,
    /// The voice connection ended. Drop this handle; a later owner press opens a new one.
    pub(crate) closed: bool,
}

enum Cmd {
    Start(Result<(AudioContext, Promise), String>),
    Stop,
}

/// One page's voice control. Dropping it ends any call and its connection.
pub(crate) struct Voice {
    commands: mpsc::Sender<Cmd>,
}

impl Voice {
    /// Connects and shows the offer; captures nothing and starts nothing paid.
    pub(crate) fn open(token: String, on_view: Rc<dyn Fn(&VoiceView)>) -> Self {
        let (commands, receiver) = mpsc::channel(4);
        wasm_bindgen_futures::spawn_local(run(token, receiver, on_view));
        Self { commands }
    }

    /// Starts a paid call. Call it from the owner's click handler: the browser lets a page open
    /// the microphone and its audio output only during the user's own gesture.
    pub(crate) fn start(&self) {
        let started = open_media().map_err(|e| describe(&e));
        let _ = self.commands.clone().try_send(Cmd::Start(started));
    }

    /// Ends the call; the connection stays and shows the offer again.
    pub(crate) fn stop(&self) {
        let _ = self.commands.clone().try_send(Cmd::Stop);
    }
}

fn open_media() -> Result<(AudioContext, Promise), JsValue> {
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window"))?;
    let devices = window.navigator().media_devices()?;
    let audio = Object::new();
    for key in ["echoCancellation", "noiseSuppression", "autoGainControl"] {
        Reflect::set(&audio, &key.into(), &JsValue::TRUE)?;
    }
    Reflect::set(&audio, &"channelCount".into(), &JsValue::from(1))?;
    let constraints = MediaStreamConstraints::new();
    constraints.set_audio(&audio);
    let media = devices.get_user_media_with_constraints(&constraints)?;
    let context = AudioContext::new()?;
    // Inside the gesture, so playback is allowed to start.
    drop(context.resume());
    Ok((context, media))
}

/// Lets go of a microphone and audio output opened by a press that starts no call.
fn release(context: &AudioContext, media: Promise) {
    drop(context.close());
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(stream) = JsFuture::from(media).await {
            stop_tracks(&stream.unchecked_into());
        }
    });
}

fn stop_tracks(stream: &MediaStream) {
    for track in stream.get_tracks().iter() {
        track.unchecked_into::<MediaStreamTrack>().stop();
    }
}

fn describe(error: &JsValue) -> String {
    error
        .dyn_ref::<web_sys::js_sys::Error>()
        .map_or_else(|| format!("{error:?}"), |e| String::from(e.message()))
}

/// The owner's language for a call state the hub reports.
fn state_text(state: &str) -> &'static str {
    match state {
        "waiting" => "연결하는 중",
        "idle" => "듣는 중 (말하면 세션이 열려요)",
        "starting" => "모델에 연결하는 중",
        "live" => "대화 중",
        "winding down" => "한도에 닿아 마무리하는 중",
        "closing" => "세션을 닫는 중",
        "closed" => "세션이 끝났어요",
        _ => "상태 확인 중",
    }
}

/// The provider and caps line from `voice.status` or `voice.join`.
fn offer_text(v: &Value) -> Option<String> {
    let provider = v["provider"].as_str()?;
    let caps = &v["caps"];
    let mut text = format!(
        "유료 통화: {provider} · {} ({}) · 하루 {}분, {:.2} USD 한도",
        v["speech_model"].as_str().unwrap_or("?"),
        v["transport"].as_str().unwrap_or("?"),
        caps["daily_minutes"].as_u64().unwrap_or(0),
        caps["spending_cap_usd"].as_f64().unwrap_or(0.0),
    );
    if let Some(total) = caps["total_minutes"].as_u64().filter(|t| *t > 0) {
        let _ = write!(text, ", 전체 {total}분");
    }
    if let Some(today) = v.get("today").filter(|t| t.is_object()) {
        let _ = write!(
            text,
            " · 오늘 {:.1}분, {:.2} USD 사용",
            today["speech_seconds"].as_f64().unwrap_or(0.0) / 60.0,
            today["spend_usd"].as_f64().unwrap_or(0.0),
        );
    }
    Some(text)
}

struct Task {
    socket: WebSocket,
    next_id: u64,
    view: VoiceView,
    on_view: Rc<dyn Fn(&VoiceView)>,
}

async fn run(token: String, mut commands: mpsc::Receiver<Cmd>, on_view: Rc<dyn Fn(&VoiceView)>) {
    let mut view = VoiceView {
        status: "음성 연결 확인 중".into(),
        ..VoiceView::default()
    };
    on_view(&view);
    let socket = match connect(&token).await {
        Ok(socket) => socket,
        Err(why) => {
            view.status = why;
            view.closed = true;
            on_view(&view);
            return;
        }
    };
    let mut task = Task {
        socket,
        next_id: 0,
        view,
        on_view,
    };
    let why = task.serve(&mut commands).await;
    task.view = VoiceView {
        status: why,
        closed: true,
        ..VoiceView::default()
    };
    task.render();
}

async fn connect(token: &str) -> Result<WebSocket, String> {
    let location = web_sys::window().ok_or("no window")?.location();
    let host = location.host().map_err(|_| "no host")?;
    let scheme = match location.protocol().map_err(|_| "no protocol")?.as_str() {
        "http:" => "ws",
        _ => "wss",
    };
    let mut socket = WebSocket::open(&format!("{scheme}://{host}/ws"))?;
    let hello = serde_json::to_string(&Hello {
        token: token.to_owned(),
    })
    .map_err(|e| e.to_string())?;
    let handshake = async {
        socket
            .send(Message::Text(hello))
            .await
            .map_err(|_| "음성 연결을 열지 못했어요.".to_string())?;
        match socket.next().await {
            Some(Ok(Message::Text(text)))
                if serde_json::from_str::<Welcome>(&text).is_ok_and(|w| !w.gate.is_empty()) =>
            {
                Ok(())
            }
            _ => Err("게이트가 음성 연결을 받지 않았어요.".to_string()),
        }
    };
    select_biased! {
        r = handshake.fuse() => r?,
        () = TimeoutFuture::new(HANDSHAKE_MS).fuse() => {
            return Err("음성 연결 시간이 초과됐어요.".into());
        }
    }
    Ok(socket)
}

impl Task {
    fn render(&self) {
        (self.on_view)(&self.view);
    }

    /// Runs until the connection or the handle ends; returns why.
    async fn serve(&mut self, commands: &mut mpsc::Receiver<Cmd>) -> String {
        loop {
            if let Err(why) = self.offer().await {
                return why;
            }
            // Waiting for the owner: nothing runs but the socket's own end.
            let cmd = select_biased! {
                cmd = commands.next() => cmd,
                message = self.socket.next().fuse() => match message {
                    Some(Ok(_)) => continue,
                    _ => return "음성 연결이 끊어졌어요. 다시 누르면 새로 연결해요.".into(),
                },
            };
            match cmd {
                None => return "음성을 닫았어요.".into(),
                Some(Cmd::Stop) => {}
                Some(Cmd::Start(Err(why))) => {
                    self.view.status = format!("마이크를 열 수 없어요: {why}");
                    self.render();
                }
                Some(Cmd::Start(Ok((context, media)))) if self.view.can_start => {
                    match self.call(context, media, commands).await {
                        Ok(None) => {}
                        Ok(Some(why)) => {
                            self.view.status = why;
                            self.render();
                            // The call ended for a reason the owner reads before the offer
                            // replaces it; the offer comes back on the next status read.
                            TimeoutFuture::new(2_000).await;
                        }
                        Err(why) => return why,
                    }
                }
                Some(Cmd::Start(Ok((context, media)))) => release(&context, media),
            }
        }
    }

    /// Reads `voice.status` and shows the offer, or why voice is off.
    async fn offer(&mut self) -> Result<(), String> {
        let status = self.rpc("voice.status", json!({})).await?;
        let v = match status {
            Ok(v) => v,
            Err(why) => {
                self.view = VoiceView {
                    status: format!("음성을 쓸 수 없어요: {why}"),
                    ..VoiceView::default()
                };
                self.render();
                return Ok(());
            }
        };
        let held = v["held"].as_str();
        let running = v["state"] == "running";
        self.view = VoiceView {
            status: match (running, held) {
                (_, Some(reason)) => format!("음성이 보류됐어요: {reason}"),
                (false, None) => format!(
                    "음성이 꺼져 있어요: {}",
                    v["reason"].as_str().unwrap_or("설정을 확인해 주세요")
                ),
                (true, None) if v["browser"] == true => "다른 창에서 통화 중이에요".into(),
                (true, None) => "통화를 시작할 수 있어요".into(),
            },
            offer: offer_text(&v),
            can_start: running && held.is_none(),
            ..VoiceView::default()
        };
        self.render();
        Ok(())
    }

    /// One paid call. `Ok(Some(why))`: it ended for that reason; `Err`: the connection ended.
    async fn call(
        &mut self,
        context: AudioContext,
        media: Promise,
        commands: &mut mpsc::Receiver<Cmd>,
    ) -> Result<Option<String>, String> {
        self.view.can_start = false;
        self.view.status = "마이크를 여는 중".into();
        self.render();
        let stream = match JsFuture::from(media).await {
            Ok(stream) => stream.unchecked_into::<MediaStream>(),
            Err(e) => {
                drop(context.close());
                return Ok(Some(format!("마이크를 열 수 없어요: {}", describe(&e))));
            }
        };
        let mut audio = match Audio::new(context, stream) {
            Ok(audio) => audio,
            Err(e) => return Ok(Some(format!("오디오를 시작할 수 없어요: {}", describe(&e)))),
        };
        let joined = match self.rpc("voice.join", json!({})).await? {
            Ok(v) => v,
            Err(why) => return Ok(Some(format!("통화를 시작하지 못했어요: {why}"))),
        };
        let Some(call) = joined["call"].as_str().map(str::to_owned) else {
            return Ok(Some("통화 ID를 받지 못했어요.".into()));
        };
        self.view = VoiceView {
            status: state_text("waiting").into(),
            offer: offer_text(&joined),
            live: true,
            ..VoiceView::default()
        };
        self.render();
        let mut seq = 0u64;
        let ended = loop {
            let cmd = select_biased! {
                cmd = commands.next() => Some(cmd),
                () = TimeoutFuture::new(POLL_MS).fuse() => None,
            };
            match cmd {
                // A second press during the call: its microphone is released at once.
                Some(Some(Cmd::Start(Ok((context, media))))) => {
                    release(&context, media);
                    continue;
                }
                Some(Some(Cmd::Start(Err(_)))) => continue,
                Some(Some(Cmd::Stop) | None) => break None,
                None => {}
            }
            seq += 1;
            let pcm = audio.take_mic();
            let reply = self
                .rpc(
                    "voice.audio",
                    json!({"call": call, "seq": seq, "pcm": b64::encode(&pcm)}),
                )
                .await?;
            let v = match reply {
                Ok(v) => v,
                Err(why) => break Some(format!("통화가 끝났어요: {why}")),
            };
            if v["flush"] == true {
                audio.flush();
            }
            if let Some(out) = v["pcm"].as_str().and_then(b64::decode) {
                audio.play(&out);
            }
            if let Some(reason) = v["held"].as_str() {
                break Some(format!("음성이 보류됐어요: {reason}"));
            }
            let status = state_text(v["state"].as_str().unwrap_or_default());
            if self.view.status != status {
                status.clone_into(&mut self.view.status);
                self.render();
            }
        };
        drop(audio);
        // The hub detaches a silent browser by itself; leaving says so at once.
        let _ = self.rpc("voice.leave", json!({"call": call})).await?;
        Ok(ended)
    }

    /// One request and its reply: `Ok(Err)` is the hub's refusal, `Err` the connection's end.
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Result<Value, String>, String> {
        self.next_id += 1;
        let id = self.next_id;
        let line = Request::new(id, method, params)
            .encode()
            .map_err(|e| e.to_string())?;
        let lost = || "음성 연결이 끊어졌어요. 다시 누르면 새로 연결해요.".to_string();
        self.socket
            .send(Message::Text(line))
            .await
            .map_err(|_| lost())?;
        let mut timer = TimeoutFuture::new(RPC_MS).fuse();
        loop {
            let message = select_biased! {
                message = self.socket.next().fuse() => message,
                () = timer => return Err("허브가 음성 요청에 답하지 않았어요.".into()),
            };
            let Some(Ok(Message::Text(text))) = message else {
                return Err(lost());
            };
            let Ok(response) = Response::decode(&text) else {
                return Err("허브의 음성 응답을 읽을 수 없어요.".into());
            };
            if response.id != id {
                continue;
            }
            return Ok(match response.reply {
                Reply::Ok(v) => Ok(v),
                Reply::Err(e) => Err(e.message),
                Reply::Item(_) => Err("예상하지 않은 응답이에요.".into()),
            });
        }
    }
}

/// Microphone samples brought to 24 kHz by linear interpolation, carried across callbacks.
struct Mic {
    step: f64,
    pos: f64,
    last: f32,
    pending: VecDeque<i16>,
}

impl Mic {
    fn new(rate: f64) -> Self {
        Self {
            step: rate / RATE,
            pos: 1.0,
            last: 0.0,
            pending: VecDeque::new(),
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "positions are small and samples are clamped to the i16 range"
    )]
    fn push(&mut self, input: &[f32]) {
        let at = |i: usize| {
            if i == 0 {
                self.last
            } else {
                input.get(i - 1).copied().unwrap_or(0.0)
            }
        };
        let len = input.len() + 1;
        let mut out = Vec::new();
        while self.pos + 1.0 < len as f64 {
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            let s = at(i) * (1.0 - frac) + at(i + 1) * frac;
            out.push((s.clamp(-1.0, 1.0) * 32767.0) as i16);
            self.pos += self.step;
        }
        self.pos -= input.len() as f64;
        if let Some(last) = input.last() {
            self.last = *last;
        }
        self.pending.extend(out);
        // A slow hub keeps at most 1 s waiting; older speech is useless to a live call.
        let over = self.pending.len().saturating_sub(MIC_MAX);
        self.pending.drain(..over);
    }

    /// Whole frames of waiting audio, up to 1 s, as little-endian bytes.
    fn take(&mut self) -> Vec<u8> {
        let n = self.pending.len().min(MIC_MAX) / FRAME * FRAME;
        self.pending.drain(..n).flat_map(i16::to_le_bytes).collect()
    }
}

/// The call's audio graph: microphone into a processor, provider audio scheduled on the clock.
struct Audio {
    context: AudioContext,
    stream: MediaStream,
    source: MediaStreamAudioSourceNode,
    processor: ScriptProcessorNode,
    _listener: Closure<dyn FnMut(AudioProcessingEvent)>,
    mic: Rc<RefCell<Mic>>,
    playing: VecDeque<(AudioBufferSourceNode, f64)>,
    next_at: f64,
}

impl Audio {
    fn new(context: AudioContext, stream: MediaStream) -> Result<Self, JsValue> {
        let mic = Rc::new(RefCell::new(Mic::new(f64::from(context.sample_rate()))));
        let source = context.create_media_stream_source(&stream)?;
        let processor = context
            .create_script_processor_with_buffer_size_and_number_of_input_channels_and_number_of_output_channels(
                PROCESSOR, 1, 1,
            )?;
        let shared = Rc::clone(&mic);
        let on_audio =
            Closure::<dyn FnMut(AudioProcessingEvent)>::new(move |event: AudioProcessingEvent| {
                if let Ok(samples) = event.input_buffer().and_then(|b| b.get_channel_data(0)) {
                    shared.borrow_mut().push(&samples);
                }
            });
        processor.set_onaudioprocess(Some(on_audio.as_ref().unchecked_ref()));
        source.connect_with_audio_node(&processor)?;
        // A processor runs only while connected to the output; it writes silence there.
        processor.connect_with_audio_node(&context.destination())?;
        Ok(Self {
            context,
            stream,
            source,
            processor,
            _listener: on_audio,
            mic,
            playing: VecDeque::new(),
            next_at: 0.0,
        })
    }

    fn take_mic(&self) -> Vec<u8> {
        self.mic.borrow_mut().take()
    }

    /// Schedules 24 kHz PCM right after what is already scheduled.
    fn play(&mut self, pcm: &[u8]) {
        let (pairs, _) = pcm.as_chunks::<2>();
        if pairs.is_empty() {
            return;
        }
        let samples: Vec<f32> = pairs
            .iter()
            .map(|&b| f32::from(i16::from_le_bytes(b)) / 32768.0)
            .collect();
        let now = self.context.current_time();
        while self.playing.front().is_some_and(|(_, end)| *end <= now) {
            self.playing.pop_front();
        }
        let Ok(length) = u32::try_from(samples.len()) else {
            return;
        };
        #[allow(clippy::cast_possible_truncation, reason = "24 kHz is exact in f32")]
        let Ok(buffer) = self.context.create_buffer(1, length, RATE as f32) else {
            return;
        };
        if buffer.copy_to_channel(&samples, 0).is_err() {
            return;
        }
        let Ok(node) = self.context.create_buffer_source() else {
            return;
        };
        node.set_buffer(Some(&buffer));
        if node
            .connect_with_audio_node(&self.context.destination())
            .is_err()
        {
            return;
        }
        let at = self.next_at.max(now + LEAD_S);
        if node.start_with_when(at).is_ok() {
            self.next_at = at + buffer.duration();
            self.playing.push_back((node, self.next_at));
        }
    }

    /// Drops scheduled playback (barge-in, session end).
    fn flush(&mut self) {
        for (node, _) in self.playing.drain(..) {
            let node: &AudioScheduledSourceNode = node.as_ref();
            drop(node.stop());
        }
        self.next_at = 0.0;
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.flush();
        self.processor.set_onaudioprocess(None);
        drop(self.source.disconnect());
        drop(self.processor.disconnect());
        stop_tracks(&self.stream);
        drop(self.context.close());
    }
}

#[cfg(test)]
mod tests {
    use super::{FRAME, MIC_MAX, Mic};

    #[test]
    fn microphone_audio_is_halved_from_48_khz_and_sent_in_whole_frames() {
        let mut mic = Mic::new(48_000.0);
        mic.push(&vec![0.5; 2048]);
        mic.push(&vec![0.5; 2048]);
        // 4096 samples at 48 kHz are 2048 at 24 kHz, give or take the carried position.
        let n = mic.pending.len();
        assert!((2046..=2048).contains(&n), "{n}");
        let bytes = mic.take();
        assert_eq!(bytes.len(), n / FRAME * FRAME * 2);
        assert_eq!(&bytes[2..4], &16383i16.to_le_bytes());
        assert_eq!(mic.pending.len(), n % FRAME);
    }

    #[test]
    fn a_stalled_hub_keeps_only_the_newest_second() {
        let mut mic = Mic::new(24_000.0);
        mic.push(&vec![0.1; MIC_MAX]);
        mic.push(&vec![-0.1; FRAME]);
        assert_eq!(mic.pending.len(), MIC_MAX);
        assert!(mic.pending.back().is_some_and(|s| *s < 0));
    }
}
