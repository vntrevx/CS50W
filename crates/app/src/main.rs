//! The Cataly mobile app. UI design is not decided yet: this screen only proves the path
//! phone → gate → hub, so it shows raw state and raw hub replies.

mod link;

use dioxus::prelude::*;

use link::Cmd;

fn main() {
    dioxus::launch(App);
}

#[component]
fn App() -> Element {
    let paired = use_signal(|| link::saved_token().is_some());
    let state = use_signal(|| String::from("idle"));
    let reply = use_signal(String::new);
    let mut code = use_signal(String::new);
    let link = use_coroutine(move |commands| link::run(commands, paired, state, reply));

    rsx! {
        main {
            p { "gate: {state}" }
            if paired() {
                button { onclick: move |_| link.send(Cmd::Status), "status" }
            } else {
                input {
                    placeholder: "pairing token",
                    value: "{code}",
                    oninput: move |e| code.set(e.value()),
                }
                button {
                    onclick: move |_| link.send(Cmd::Pair(code().trim().to_owned())),
                    "pair"
                }
            }
            pre { "{reply}" }
        }
    }
}
