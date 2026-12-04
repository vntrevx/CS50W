//! A single paid attachment and its bidirectional media exchange.

use super::{
    Panel,
    media::{Pending, describe},
    mic,
    view::{JoinOffer, opaque_id},
    wire::Wire,
};
use crate::base64 as b64;
use futures_util::{FutureExt, select_biased};
use gloo_timers::future::TimeoutFuture;
use proto::web;
use serde_json::json;

const POLL_MS: u32 = 100;
/// Two seconds of 24 kHz mono s16le, matching the maximum native playback response.
const PLAYBACK_B64_MAX: usize = 128_000;
const MEDIA_ENDED: &str = "오디오 연결이 끊어져 통화가 끝났어요.";

pub(super) async fn run(
    wire: &mut Wire,
    panel: &mut Panel,
    offer: JoinOffer,
    pending: Result<Pending, String>,
) -> Result<String, String> {
    panel.view.can_start = false;
    panel.view.starting = true;
    "마이크를 여는 중".clone_into(&mut panel.view.status);
    panel.render();
    let pending = pending.map_err(|why| format!("마이크를 열 수 없어요: {why}"))?;
    let mut audio = select_biased! {
        why = wire.peer_end().fuse() => return Err(why),
        ready = pending.audio().fuse() => ready.map_err(|e| format!("마이크 또는 오디오를 열 수 없어요: {}", describe(&e)))?,
    };
    "음성 통화 연결 중".clone_into(&mut panel.view.status);
    panel.render();
    let joined = select_biased! {
        _ = (&mut audio.fault).fuse() => return Err(MEDIA_ENDED.into()),
        joined = wire.rpc(web::WEB_VOICE_JOIN, json!(offer)).fuse() => {
            joined?.map_err(|why| format!("통화를 시작하지 못했어요: {why}"))?
        }
    };
    let call = opaque_id(&joined["call"]).ok_or("통화 ID를 받지 못했어요.")?;
    wire.attached(call.to_owned());
    panel.view.starting = false;
    panel.view.live = true;
    panel.view.other_call = false;
    state_text("waiting").clone_into(&mut panel.view.status);
    panel.render();

    let mut seq = 0u64;
    let mut observed_session = false;
    loop {
        select_biased! {
            _ = (&mut audio.fault).fuse() => return Err(MEDIA_ENDED.into()),
            why = wire.peer_end().fuse() => return Err(why),
            () = TimeoutFuture::new(POLL_MS).fuse() => {},
        }
        seq += 1;
        let pcm = b64::encode(&audio.take_mic());
        let reply = select_biased! {
            _ = (&mut audio.fault).fuse() => return Err(MEDIA_ENDED.into()),
            reply = wire.rpc(web::VOICE_AUDIO, json!({"call": call, "seq": seq, "pcm": pcm})).fuse() => {
                reply?.map_err(|why| format!("통화가 끝났어요: {why}"))?
            }
        };
        if let Some(reason) = reply["held"].as_str() {
            return Err(format!("음성이 보류됐어요: {reason}"));
        }
        if let Some(cap) = reply["capped"].as_str() {
            return Err(format!("음성 한도에 도달해 통화가 끝났어요: {cap}"));
        }
        let state = reply["state"].as_str().unwrap_or_default();
        observed_session |= matches!(state, "starting" | "live" | "winding down" | "closing");
        if state == "closed" || (state == "idle" && observed_session) {
            return Ok(state_text("closed").into());
        }
        if reply["flush"] == true {
            audio.flush();
        }
        let out = reply["pcm"]
            .as_str()
            .filter(|pcm| pcm.len() <= PLAYBACK_B64_MAX)
            .and_then(b64::decode)
            .filter(|pcm| pcm.len().is_multiple_of(mic::FRAME * 2))
            .ok_or("허브의 재생 오디오를 읽을 수 없어요.")?;
        audio
            .play(&out)
            .map_err(|e| format!("오디오를 재생할 수 없어요: {}", describe(&e)))?;
        let status = state_text(state);
        if panel.view.status != status {
            status.clone_into(&mut panel.view.status);
            panel.render();
        }
    }
}

fn state_text(state: &str) -> &'static str {
    match state {
        "waiting" => "연결하는 중",
        "idle" => "듣는 중 (말하면 세션이 열려요)",
        "starting" => "모델에 연결하는 중",
        "live" => "대화 중",
        "winding down" => "한도에 닿아 마무리하는 중",
        "closing" => "세션을 닫는 중",
        "closed" => "세션이 끝났어요.",
        _ => "상태 확인 중",
    }
}
