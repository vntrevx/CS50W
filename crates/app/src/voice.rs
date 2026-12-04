//! A dialog's read-only voice offer, and at most one explicitly started browser call.

mod call;
mod media;
mod mic;
mod view;
mod wire;

pub(crate) use view::VoiceView;

use futures_channel::{mpsc, oneshot};
use futures_util::{FutureExt, StreamExt, pin_mut, select_biased};
use media::{Pending, describe};
use proto::web;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;
use view::JoinOffer;
use wire::Wire;

enum Availability {
    Busy,
    Idle(Option<JoinOffer>),
    Closed,
}

enum Command {
    Start(JoinOffer, Result<Pending, String>),
    Refresh,
}

enum Stop {
    HangUp,
    Close,
}

impl Stop {
    const fn reason(self, starting: bool) -> &'static str {
        match self {
            Self::HangUp if starting => "통화 시작을 취소했어요.",
            Self::HangUp => "통화를 끝냈어요.",
            Self::Close => "음성을 닫았어요.",
        }
    }
}

/// Dropping the handle cancels any phase, even a browser permission dialog or an in-flight RPC.
pub(crate) struct Voice {
    commands: RefCell<mpsc::Sender<Command>>,
    stop: RefCell<Option<oneshot::Sender<Stop>>>,
    available: Rc<RefCell<Availability>>,
}

impl Voice {
    pub(crate) fn open(token: String, on_view: Rc<dyn Fn(&VoiceView)>) -> Self {
        let (commands, receiver) = mpsc::channel(1);
        let (stop, stopped) = oneshot::channel();
        let available = Rc::new(RefCell::new(Availability::Busy));
        let panel = Panel {
            available: Rc::clone(&available),
            view: VoiceView {
                status: "음성 연결 확인 중".into(),
                notes_pending: true,
                ..VoiceView::default()
            },
            on_view,
        };
        wasm_bindgen_futures::spawn_local(run(token, receiver, stopped, panel));
        Self {
            commands: RefCell::new(commands),
            stop: RefCell::new(Some(stop)),
            available,
        }
    }

    /// Only after explicit consent for this displayed offer (and its replacement, if any).
    /// Invoke directly from the click so browser permission and playback use that gesture.
    pub(crate) fn start(&self) {
        let offer = {
            let mut available = self.available.borrow_mut();
            let Availability::Idle(slot) = &mut *available else {
                return;
            };
            let Some(offer) = slot.take() else {
                return;
            };
            *available = Availability::Busy;
            offer
        };
        let pending = Pending::open().map_err(|e| describe(&e));
        drop(
            self.commands
                .borrow_mut()
                .try_send(Command::Start(offer, pending)),
        );
    }

    /// Explicit read-only refresh while idle. A closed dialog must open a new read connection.
    pub(crate) fn refresh(&self) {
        let mut available = self.available.borrow_mut();
        if matches!(*available, Availability::Idle(_)) {
            *available = Availability::Busy;
            drop(self.commands.borrow_mut().try_send(Command::Refresh));
        }
    }

    /// Hang up, including while permission or attachment is still pending.
    pub(crate) fn stop(&self) {
        self.finish(Stop::HangUp);
    }

    pub(crate) fn close(&self) {
        self.finish(Stop::Close);
    }

    fn finish(&self, stop: Stop) {
        *self.available.borrow_mut() = Availability::Closed;
        if let Some(sender) = self.stop.borrow_mut().take() {
            drop(sender.send(stop));
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.close();
    }
}

struct Panel {
    available: Rc<RefCell<Availability>>,
    view: VoiceView,
    on_view: Rc<dyn Fn(&VoiceView)>,
}

impl Panel {
    fn render(&self) {
        (self.on_view)(&self.view);
    }

    async fn read(&mut self, wire: &mut Wire) -> Result<(), String> {
        self.view.can_start = false;
        self.view.notes_pending = true;
        "음성 상태와 노트를 확인하는 중".clone_into(&mut self.view.status);
        self.render();
        let binding = self.view.status_read(wire.rpc(web::VOICE_STATUS, json!({})).await?);
        let notes = wire.rpc(web::VOICE_NOTES, json!({})).await?;
        self.view.notes_read(notes);
        *self.available.borrow_mut() = Availability::Idle(binding);
        self.render();
        Ok(())
    }

    fn end(&mut self, reason: String) {
        *self.available.borrow_mut() = Availability::Closed;
        self.view.status = reason;
        self.view.starting = false;
        self.view.live = false;
        self.view.can_start = false;
        self.view.closed = true;
        if self.view.notes_pending {
            self.view.notes_read(Err("연결이 끝나기 전에 노트를 받지 못했어요.".into()));
        }
        self.render();
    }
}

async fn run(
    token: String,
    mut commands: mpsc::Receiver<Command>,
    stopped: oneshot::Receiver<Stop>,
    mut panel: Panel,
) {
    let mut stopped = stopped.fuse();
    let connected = select_biased! {
        stop = stopped => Err(stop.unwrap_or(Stop::Close).reason(false).into()),
        wire = async {
            panel.render();
            Wire::open(token).await
        }.fuse() => wire,
    };
    let reason = match connected {
        Ok(mut wire) => {
            let why = {
                let serve = serve(&mut wire, &mut panel, &mut commands).fuse();
                pin_mut!(serve);
                select_biased! {
                    stop = stopped => Err(stop.unwrap_or(Stop::Close)),
                    result = serve => Ok(result.unwrap_or_else(|why| why)),
                }
            };
            // Dropping serve releases the mic and playback before the bounded leave.
            wire.disconnect().await;
            why.unwrap_or_else(|stop| stop.reason(panel.view.starting).into())
        }
        Err(why) => why,
    };
    panel.end(reason);
}

async fn serve(
    wire: &mut Wire,
    panel: &mut Panel,
    commands: &mut mpsc::Receiver<Command>,
) -> Result<String, String> {
    panel.read(wire).await?;
    loop {
        let cmd = select_biased! {
            why = wire.peer_end().fuse() => return Err(why),
            cmd = commands.next() => cmd,
        };
        match cmd {
            Some(Command::Refresh) => panel.read(wire).await?,
            Some(Command::Start(offer, pending)) => {
                return call::run(wire, panel, offer, pending).await;
            }
            None => return Ok(Stop::Close.reason(false).into()),
        }
    }
}
