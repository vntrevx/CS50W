use super::View;
use crate::lane_board::{LaneIntent, Open};
use crate::link::Cmd;
use crate::ops::{PostRef, request_id};
use futures_channel::mpsc::Sender;
use web_sys::{Element, Event};

impl View {
    pub(in crate::ui) fn lane_source(&self, sender: &mut Sender<Cmd>, button: &Element) {
        let lane = &self.lanes;
        let Some(row) = button.closest("[data-post-ref]").ok().flatten() else { return };
        let Some(source) = row.get_attribute("data-post-ref").as_deref().and_then(PostRef::parse) else { return };
        if lane.create.source.borrow().as_ref() != Some(&source) {
            lane.create.form.reset();
            drop(lane.create.request_id.borrow_mut().take());
            let preview = row.query_selector(".message-text").ok().flatten()
                .and_then(|el| el.text_content()).unwrap_or_default();
            lane.create.task.set_value(&preview);
            lane.create.source_label.set_text_content(Some(&format!("원래 요청: {} · 메시지 #{}", source.room, source.id)));
            *lane.create.source.borrow_mut() = Some(source);
        }
        lane.board.set_hidden(true);
        lane.create.form.set_hidden(false);
        if !lane.panel.open() && lane.panel.show_modal().is_err() {
            return;
        }
        if lane.connected.get() {
            lane.send(sender, Cmd::Lane(LaneIntent::Refresh));
        }
    }

    pub(super) fn edit_lane_form(&self, _: &mut Sender<Cmd>, _: Event) {
        drop(self.lanes.create.request_id.borrow_mut().take());
    }

    pub(super) fn create_lane(&self, sender: &mut Sender<Cmd>, event: Event) {
        event.prevent_default();
        let lane = &self.lanes;
        if !lane.can_create.get() {
            return;
        }
        let Some(source) = lane.create.source.borrow().clone() else { return };
        let mut remembered = lane.create.request_id.borrow_mut();
        let Some(request_id) = remembered.clone().or_else(request_id) else {
            lane.status.set_text_content(Some("요청 식별자를 만들지 못했어요."));
            return;
        };
        let form = &lane.create;
        let open = Open {
            source,
            request_id,
            key: form.key.value().trim().into(),
            title: form.title.value().trim().into(),
            task: form.task.value(),
            path: form.path.value().trim().into(),
            repo: optional(form.repo.value()),
            worker: optional(form.worker.value()),
        };
        let id = open.request_id.clone();
        if lane.send(sender, Cmd::Lane(LaneIntent::Open(Box::new(open)))) {
            *remembered = Some(id);
        }
    }
}

fn optional(value: String) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}
