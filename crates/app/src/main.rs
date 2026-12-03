//! The Cataly workspace in a browser, connected to the owner's hub through the gate.

mod link;

use dioxus::prelude::document::Stylesheet;
use dioxus::prelude::*;

use link::{Cmd, Connection, LeadState, Role, Workspace};

fn main() {
    dioxus::launch(App);
}

const STYLES: Asset = asset!("/assets/workspace.css");

#[component]
fn App() -> Element {
    let workspace = use_signal(|| Workspace::new(link::saved_token().is_some()));
    let mut draft = use_signal(String::new);
    let mut follow = use_signal(|| true);
    let link = use_coroutine(move |commands| link::run(commands, workspace));
    let view = workspace.read();
    let connected = matches!(view.connection, Connection::Connected);
    let connecting = matches!(view.connection, Connection::Connecting);
    let connection_label = match view.connection {
        Connection::Unpaired => "연결 필요",
        Connection::Connecting => "연결 중",
        Connection::Connected => "게이트 연결됨",
        Connection::Offline => "연결 끊김",
    };
    let connection_class = if connected {
        "connection is-connected"
    } else {
        "connection"
    };
    let message_count = view.messages.len();

    rsx! {
        Stylesheet { href: STYLES }
        div { class: "shell",
            aside { class: "rail", aria_label: "작업공간",
                div { class: "brand",
                    span { class: "mark", aria_hidden: "true", "C" }
                    span { "Cataly" }
                }
                p { class: "workspace-label", "내 작업공간" }
                p { class: "workspace-note", "이 브라우저에서 내 컴퓨터로" }
            }
            main { class: "main",
                header { class: "topbar",
                    span { class: "topbar-title", "Lead 대화" }
                    div { class: "topbar-tools",
                        span { class: "{connection_class}", role: "status", "{connection_label}" }
                        if view.paired && !connected && !connecting {
                            button { class: "action secondary", onclick: move |_| link.send(Cmd::Reconnect), "다시 연결" }
                        }
                        if view.paired {
                            button { class: "action secondary", onclick: move |_| {
                                draft.set(String::new());
                                follow.set(true);
                                link.send(Cmd::Forget);
                            }, "이 브라우저 연결 해제" }
                        }
                    }
                }
                section { class: "conversation", aria_label: "대화 내역", tabindex: "0",
                    onscroll: move |event| {
                        let remaining = f64::from(event.scroll_height() - event.client_height()) - event.scroll_top();
                        follow.set(remaining <= 48.0);
                    },
                    if view.messages.is_empty() {
                        div { class: "content empty",
                            p { class: "hero-label", "Cataly 작업공간" }
                            h1 { class: "hero-title", "무엇을 함께 할까요?" }
                            p { class: "hero-copy", "이곳에서 요청을 보내면 내 컴퓨터의 OMP 세션이 작업을 이어갑니다." }
                            if !view.paired {
                                Pairing {
                                    connecting,
                                    on_pair: move |code| link.send(Cmd::Pair(code)),
                                    notice: view.notice.clone(),
                                }
                            }
                        }
                    } else {
                        h1 { class: "visually-hidden", "Lead 대화" }
                        ol { class: "content transcript", aria_label: "Lead 메시지", aria_live: "polite",
                            for message in &view.messages {
                                li { class: match message.role { Role::Owner => "message owner", Role::Assistant => "message" },
                                    p { class: "message-role",
                                        match message.role { Role::Owner => "요청", Role::Assistant => "Cataly" }
                                    }
                                    p { class: "message-text", "{message.text}" }
                                }
                            }
                        }
                        for count in [message_count] {
                            div { key: "{count}", aria_hidden: "true",
                                onmounted: move |event| async move {
                                    if *follow.peek() {
                                        if let Err(error) = event.scroll_to(ScrollBehavior::Instant).await {
                                            eprintln!("Cataly could not scroll to the latest message: {error}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Composer { workspace, draft, on_send: move |text| link.send(Cmd::Send(text)) }
            }
        }
    }
}

#[component]
fn Pairing(connecting: bool, on_pair: EventHandler<String>, notice: Option<String>) -> Element {
    let mut code = use_signal(String::new);
    let submit = move |event: FormEvent| {
        event.prevent_default();
        let value = code();
        if !connecting && !value.trim().is_empty() {
            on_pair.call(value.trim().to_owned());
        }
    };
    rsx! {
        form { class: "pair-panel", onsubmit: submit,
            h2 { "이 브라우저 연결" }
            p { "Cataly가 실행되는 컴퓨터에서 " code { "gate pair" } "를 실행해 연결 코드를 받으세요." }
            div { class: "pair-fields",
                label { class: "field", "연결 코드",
                    input {
                        class: "token",
                        r#type: "password",
                        autocomplete: "off",
                        spellcheck: "false",
                        required: true,
                        readonly: connecting,
                        value: "{code}",
                        oninput: move |event| code.set(event.value()),
                    }
                }
                button { class: "action", r#type: "submit", disabled: connecting || code.read().trim().is_empty(),
                    if connecting { "연결 중" } else { "연결하기" }
                }
            }
            if let Some(notice) = notice {
                p { class: "notice", role: "alert", "{notice}" }
            }
        }
    }
}

#[component]
fn Composer(
    workspace: Signal<Workspace>,
    mut draft: Signal<String>,
    on_send: EventHandler<String>,
) -> Element {
    let mut sent = use_signal(|| None::<(u64, u64, String)>);
    use_effect(move || {
        let view = workspace.read();
        let finished = view.finished;
        let submitted = view.submitted;
        let pending = sent.peek();
        let Some((finish_before, submit_before, text)) = pending.as_ref() else {
            return;
        };
        if *finish_before == finished {
            return;
        }
        if *submit_before != submitted && *text == *draft.peek() {
            draft.set(String::new());
        }
        drop(pending);
        sent.set(None);
    });

    let view = workspace.read();
    if !view.paired {
        return rsx! {};
    }
    let enabled = matches!(view.connection, Connection::Connected)
        && matches!(view.lead, LeadState::Ready | LeadState::Working)
        && !view.sending;
    let hint = match (&view.connection, &view.lead, view.sending) {
        (Connection::Unpaired | Connection::Connecting | Connection::Offline, _, _) => {
            "연결되면 요청을 보낼 수 있어요."
        }
        (Connection::Connected, _, true) => "허브에 요청을 전송하고 있어요.",
        (Connection::Connected, LeadState::Unknown, false) => "Lead 상태를 확인하고 있어요.",
        (Connection::Connected, LeadState::Unavailable, false) => {
            "컴퓨터에서 cataly lead start를 실행해 주세요."
        }
        (Connection::Connected, LeadState::Working, false) => {
            "Lead가 작업 중입니다. 새 요청은 허브에서 대기할 수 있어요."
        }
        (Connection::Connected, LeadState::Ready, false) => {
            "요청은 내 컴퓨터의 Cataly 허브로 전송됩니다."
        }
    };
    let model = view.model.as_deref();
    let notice = view.notice.as_deref();
    rsx! {
        footer { class: "footer",
            div { class: "content",
                form { class: "composer", onsubmit: move |event| {
                    event.prevent_default();
                    let text = draft();
                    let status = workspace.read();
                    if enabled && !status.sending && sent.peek().is_none() && !text.trim().is_empty() {
                        sent.set(Some((status.finished, status.submitted, text.clone())));
                        on_send.call(text.trim().to_owned());
                    }
                },
                    label { class: "field", "요청",
                        textarea {
                            class: "draft",
                            rows: "2",
                            placeholder: "어떤 작업을 맡길까요?",
                            aria_describedby: "send-help",
                            maxlength: "16000",
                            value: "{draft}",
                            oninput: move |event| draft.set(event.value()),
                        }
                    }
                    button {
                        class: "action",
                        r#type: "submit",
                        disabled: !enabled || draft.read().trim().is_empty(),
                        if view.sending { "전송 중" } else { "보내기" }
                    }
                }
                p { class: "help", id: "send-help", role: "status",
                    "{hint}"
                    if let Some(model) = model { span { class: "model-label", "모델: {model}" } }
                }
                if let Some(notice) = notice {
                    p { class: "notice", role: "alert", "{notice}" }
                }
            }
        }
    }
}
