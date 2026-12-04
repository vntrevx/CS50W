//! `[coord]` (milestone 3b): named slots (LANE req. 21, COORD req. 42-46), the owner-notes hour and
//! queued launches (COORD req. 49, LANE req. 23). Removed feature settings are accepted and ignored.

use std::time::Duration;

use super::{ConfigError, Section};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SlotSettings {
    /// Slots per name unless `sizes` names it (LANE req. 21, default 1).
    pub(crate) count: u32,
    /// Grants wait while the one-minute load per core is at or above this per cent (default 80).
    pub(crate) load: u32,
    pub(crate) sizes: Vec<(String, u32)>,
}

impl SlotSettings {
    pub(crate) fn size(&self, name: &str) -> u32 {
        self.sizes
            .iter()
            .find(|(n, _)| n == name)
            .map_or(self.count, |(_, c)| *c)
    }
}

/// `[coord.planner]`: what is left after the planner's removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannerSettings {
    /// Local hour of the daily owner-notes refresh (COORD req. 49).
    pub(crate) notes_hour: Option<i64>,
    /// A queued launch expires after this (LANE req. 23).
    pub(crate) queue_expiry: Duration,
}

impl Default for PlannerSettings {
    fn default() -> Self {
        Self {
            notes_hour: None,
            queue_expiry: Duration::from_hours(24),
        }
    }
}

/// The planner's own keys, kept accepted after its removal.
const PLANNER_RETIRED: [&str; 6] = [
    "enabled",
    "interval",
    "max_open",
    "max_starts",
    "import_label",
    "decision_label",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CoordSettings {
    pub(crate) slots: SlotSettings,
    pub(crate) planner: PlannerSettings,
}

impl Default for SlotSettings {
    fn default() -> Self {
        Self {
            count: 1,
            load: 80,
            sizes: Vec::new(),
        }
    }
}

/// A slot name: a letter or digit, then letters, digits, `_`, `.` or `-`, 64 at most (COORD req. 42).
pub(crate) fn slot_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn parse_slots(errors: &mut Vec<ConfigError>, s: &mut Section<'_>, slots: &mut SlotSettings) {
    if let Some(n) = s.integer(errors, "count", 1, 64) {
        slots.count = u32::try_from(n).unwrap_or(1);
    }
    if let Some(n) = s.integer(errors, "load", 1, 10_000) {
        slots.load = u32::try_from(n).unwrap_or(80);
    }
    if let Some(mut sizes) = s.table(errors, "sizes") {
        for (name, value) in sizes.entries() {
            match value.as_integer().and_then(|n| u32::try_from(n).ok()) {
                Some(n) if slot_name_ok(name) && (1..=64).contains(&n) => {
                    slots.sizes.push((name.clone(), n));
                }
                _ => errors.push(ConfigError {
                    path: sizes.child(name),
                    message: "expected a slot name and a count of 1 to 64".into(),
                }),
            }
        }
        sizes.finish(errors);
    }
}

fn parse_planner(
    errors: &mut Vec<ConfigError>,
    p: &mut Section<'_>,
    planner: &mut PlannerSettings,
    retired: &mut Vec<String>,
) {
    for key in PLANNER_RETIRED {
        p.retired(key, retired);
    }
    planner.notes_hour = p.integer(errors, "notes_hour", 0, 23);
    if let Some(d) = p.duration(
        errors,
        "queue_expiry",
        Duration::from_hours(1),
        Duration::from_hours(24 * 30),
    ) {
        planner.queue_expiry = d;
    }
}

pub(super) fn parse(
    errors: &mut Vec<ConfigError>,
    root: &mut Section<'_>,
    out: &mut CoordSettings,
    retired: &mut Vec<String>,
) {
    let Some(mut c) = root.table(errors, "coord") else {
        return;
    };
    if let Some(mut s) = c.table(errors, "slots") {
        parse_slots(errors, &mut s, &mut out.slots);
        s.finish(errors);
    }
    if let Some(mut p) = c.table(errors, "planner") {
        parse_planner(errors, &mut p, &mut out.planner, retired);
        p.finish(errors);
    }
    c.retired("review", retired);
    c.retired("events", retired);
    c.retired("publish", retired);
    c.retired("board", retired);
    c.finish(errors);
}

#[cfg(test)]
mod tests {
    #[test]
    fn coord_section_parses_and_names_errors() {
        let config = crate::config::parse(
            "[coord.slots]\ncount = 2\nsizes = { build = 1 }\n[coord.planner]\nmax_open = 4\n\
             interval = 3\nnotes_hour = 9\n\
             [coord.events]\nfinished = [\"/bin/echo\", \"{nope}\"]\n\
             [coord.review]\nmodel = 3\n\
             [[coord.publish]]\nurl = \"https://x.test/p\"\n",
        )
        .unwrap();
        assert_eq!(config.coord.slots.size("build"), 1);
        assert_eq!(config.coord.slots.size("test"), 2);
        assert_eq!(config.coord.planner.notes_hour, Some(9));
        assert_eq!(
            config.retired,
            [
                "coord.planner.interval",
                "coord.planner.max_open",
                "coord.review",
                "coord.events",
                "coord.publish"
            ]
        );
        let config = crate::config::parse("[coord]\nboard = [\"x\"]\n").unwrap();
        assert_eq!(config.retired, ["coord.board"]);
    }

    #[test]
    fn notes_hour_is_checked_at_load() {
        let paths = |text: &str| -> Vec<String> {
            crate::config::parse(text)
                .unwrap_err()
                .into_iter()
                .map(|e| e.path)
                .collect()
        };
        assert_eq!(
            paths("[coord.planner]\nnotes_hour = 24\n"),
            ["coord.planner.notes_hour"]
        );
    }
}
