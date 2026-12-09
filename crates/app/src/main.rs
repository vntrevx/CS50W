//! The Cataly workspace in a browser, connected to the owner's hub through the gate.

mod alerts_page;
mod approvals;
#[path = "../../../hub/src/sys/base64.rs"]
mod base64;
mod board;
mod lane_board;
mod link;
mod ops;
mod sessions;
mod socket;
mod transcript;
mod ui;
mod voice;

use std::rc::Rc;
use web_sys::wasm_bindgen::{JsValue, UnwrapThrowExt};

fn main() {
    mount().unwrap_throw();
}

fn mount() -> Result<(), JsValue> {
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or_else(|| JsValue::from_str("Cataly requires a browser document"))?;
    let token = link::saved_token();
    // The gate decides between a local session and the saved pairing before any form appears.
    let mut workspace = link::Workspace::new(false);
    let view = Rc::new(ui::View::new(&document)?);
    workspace.messages.mount(view.transcript.clone())?;
    view.render(&workspace);
    // The static shell lives for the document. Its handlers own the single command sender.
    let (sender, receiver) = futures_channel::mpsc::channel(16);
    view.bind(sender)?;
    wasm_bindgen_futures::spawn_local(async move {
        link::run(receiver, workspace, &view, token).await;
    });
    Ok(())
}
