//! The client may drain several pushes before notifying the window. Keep
//! one change and a serial. A missed change needs a new authoritative page,
//! not an ever-growing log of events.
use armageddon_proto::local_api::activity::{ActivityItem, ActivityPage};

pub(crate) struct Feed {
    pub(super) serial: u64,
    pub(super) epoch: u64,
    pub(super) first: ActivityPage,
    pub(super) last: Option<Box<ActivityItem>>,
}

impl Feed {
    pub(crate) fn snapshot(&mut self, page: ActivityPage) {
        self.serial += 1;
        self.epoch = self.serial;
        self.first = page;
        self.last = None;
    }

    pub(crate) fn push(&mut self, item: Box<ActivityItem>) {
        self.serial += 1;
        self.last = Some(item);
    }
}

pub(super) fn empty() -> ActivityPage {
    ActivityPage {
        items: Vec::new(),
        next: None,
    }
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            first: empty(),
            serial: 0,
            epoch: 0,
            last: None,
        }
    }
}
