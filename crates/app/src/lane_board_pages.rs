use super::{Category, LaneRequest};
use std::collections::VecDeque;

const HISTORY_MAX: usize = 64;

#[derive(Default)]
pub(crate) struct Pages {
    pub(crate) category: Category,
    after: Option<String>,
    previous: VecDeque<Option<String>>,
}

impl Pages {
    pub(crate) fn request(&self) -> LaneRequest {
        LaneRequest::List { category: self.category, after: self.after.clone() }
    }

    pub(crate) fn first(&mut self) -> LaneRequest {
        self.after = None;
        self.previous.clear();
        self.request()
    }

    pub(super) fn next(&mut self, cursor: String) -> LaneRequest {
        if self.previous.len() >= HISTORY_MAX {
            self.previous.pop_front();
        }
        self.previous.push_back(self.after.replace(cursor));
        self.request()
    }

    pub(crate) fn has_previous(&self) -> bool {
        self.after.is_some()
    }

    pub(super) fn back(&mut self) -> Option<LaneRequest> {
        self.after.as_ref()?;
        self.after = self.previous.pop_back().flatten();
        Some(self.request())
    }
}
