//! `cataly config migrate`: the web settings for a config written for the removed Discord relay.
//! The plan is made from the text alone, with no network and no token read. It keeps every
//! unrelated byte, moves the question and approval rules to `[web]` (approvals stay off unless the
//! file turned them on), turns each Discord destination into a web room, carries each room's
//! context note to the web room its channel became, takes the Discord-only voice keys out and
//! removes `[discord]`. Anything it cannot map one to one refuses the whole plan with what to do:
//! an unknown key, a note whose channel has no single web room, values that disagree with `[web]`,
//! a table it cannot edit in place, or a result that would not load. Its messages name settings,
//! never their values.

use std::collections::{BTreeMap, BTreeSet};

use toml::{Table, Value};

use super::file::{remove_key, remove_section, set_key, set_rendered, toml_string};
use super::{WEB_HOME_ROOM, ops, parse, valid_name};

/// The `[discord]` keys that have a `[web]` equivalent of the same name and meaning.
const MOVED: [&str; 3] = ["remote_approvals", "form_default_after", "away"];
/// The other `[discord]` keys the relay read: they set up only the Discord connection and go.
const TRANSPORT: [&str; 11] = [
    "token_file",
    "guild",
    "api_base",
    "owner",
    "channels",
    "follow_threads",
    "home",
    "profile",
    "others",
    "others_alert",
    "others_drop",
];
/// The `[voice]` keys that named Discord channels.
const VOICE_CHANNELS: [&str; 2] = ["voice_channel", "text_channel"];
/// The keys a Discord destination may have: `room` chooses its web room.
const DESTINATION_KEYS: [&str; 3] = ["kind", "channel", "room"];

/// What happens to one setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// Its value moves, unchanged, to this setting.
    MovedTo(String),
    /// The setting is written with this TOML value (Cataly's own values only).
    Set(String),
    Removed,
}

/// One planned change, named by setting path; a removed or moved value is never shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) setting: String,
    pub(crate) action: Action,
    pub(crate) why: &'static str,
}

impl Change {
    fn new(setting: impl Into<String>, action: Action, why: &'static str) -> Self {
        Self {
            setting: setting.into(),
            action,
            why,
        }
    }

    /// One line for the owner.
    pub(crate) fn line(&self) -> String {
        match &self.action {
            Action::MovedTo(to) => format!("{} -> {to}: {}", self.setting, self.why),
            Action::Set(value) => format!("{} = {value}: {}", self.setting, self.why),
            Action::Removed => format!("{} removed: {}", self.setting, self.why),
        }
    }
}

/// The migrated text and what changed, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The whole new file: written, never shown.
    pub(crate) text: String,
    pub(crate) changes: Vec<Change>,
    /// Things for the owner to do by hand, such as deleting a token file no longer read.
    pub(crate) notes: Vec<String>,
}

/// The migration of `text`; an empty change list when there is nothing to migrate.
pub(crate) fn plan(text: &str) -> Result<Plan, String> {
    let table: Table = toml::from_str(text).map_err(|e| {
        let line = e
            .span()
            .and_then(|s| text.get(..s.start))
            .map_or(String::new(), |before| {
                format!(" at line {}", before.matches('\n').count() + 1)
            });
        format!("not valid TOML{line}; fix it first, `cataly config check` shows why")
    })?;
    let mut plan = Plan {
        text: text.to_string(),
        changes: Vec::new(),
        notes: Vec::new(),
    };
    let discord = match table.get("discord") {
        None => None,
        Some(Value::Table(d)) => Some(d),
        Some(_) => return Err("discord is not a table; move its settings by hand".into()),
    };
    let home = match discord {
        Some(d) => discord_home(d)?,
        None => None,
    };
    if let Some(d) = discord {
        settings(&table, d, &mut plan)?;
    }
    let rooms = destinations(&table, home.as_deref(), &mut plan)?;
    voice(&table, &mut plan)?;
    notes(&table, &rooms, &mut plan)?;
    if plan.changes.is_empty() {
        return Ok(plan);
    }
    parse(&plan.text).map_err(|errors| {
        let at: BTreeSet<&str> = errors.iter().map(|e| e.path.as_str()).collect();
        format!(
            "the migrated config would not load (at {}); `cataly config check` names each problem: \
             fix them and run again",
            at.into_iter().collect::<Vec<_>>().join(", ")
        )
    })?;
    Ok(plan)
}

/// A string setting, if set; anything else refuses.
fn string<'a>(t: &'a Table, path: &str, key: &str) -> Result<Option<&'a str>, String> {
    match t.get(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("{path}.{key} is not a string; fix it by hand")),
    }
}

/// The Discord home channel: `home`, else the only watched channel.
fn discord_home(d: &Table) -> Result<Option<String>, String> {
    if let Some(home) = string(d, "discord", "home")? {
        return Ok(Some(home.to_string()));
    }
    Ok(
        match d.get("channels").and_then(Value::as_array).map(Vec::as_slice) {
            Some([one]) => one.as_str().map(str::to_string),
            _ => None,
        },
    )
}

/// Whether `text` has the table header `[section]` on a line of its own.
fn has_header(text: &str, section: &str) -> bool {
    let header = format!("[{section}]");
    text.lines()
        .any(|l| l.split('#').next().unwrap_or_default().trim() == header)
}

fn need_header(text: &str, section: &str) -> Result<(), String> {
    if has_header(text, section) {
        Ok(())
    } else {
        Err(format!(
            "{section} is not written as its own [{section}] table, so it cannot be edited in \
             place; write it as one and run again"
        ))
    }
}

/// A moved value as TOML: the moved keys hold only booleans and duration strings.
fn rendered(key: &str, v: &Value) -> Result<String, String> {
    match v {
        Value::Boolean(b) => Ok(b.to_string()),
        Value::String(s) => Ok(toml_string(s)),
        _ => Err(format!(
            "discord.{key} holds an unexpected kind of value; fix it by hand"
        )),
    }
}

/// `[discord]`: the rules move to `[web]`, the connection settings go, and so does the section.
fn settings(table: &Table, d: &Table, plan: &mut Plan) -> Result<(), String> {
    need_header(&plan.text, "discord")?;
    if let Some(key) = d
        .keys()
        .find(|k| !MOVED.contains(&k.as_str()) && !TRANSPORT.contains(&k.as_str()))
    {
        return Err(format!(
            "discord.{key} is not a setting Cataly knew, so it is not removed on a guess; delete \
             or move it by hand and run again"
        ));
    }
    let web = match table.get("web") {
        None => None,
        Some(Value::Table(w)) => Some(w),
        Some(_) => return Err("web is not a table; fix it by hand".into()),
    };
    for key in MOVED {
        let Some(v) = d.get(key) else { continue };
        match web.and_then(|w| w.get(key)) {
            Some(have) if have != v => {
                return Err(format!(
                    "discord.{key} and web.{key} differ; keep the one you want and run again"
                ));
            }
            Some(_) => plan.changes.push(Change::new(
                format!("discord.{key}"),
                Action::Removed,
                "web already has the same value",
            )),
            None => {
                plan.text = set_rendered(&plan.text, "web", key, &rendered(key, v)?);
                plan.changes.push(Change::new(
                    format!("discord.{key}"),
                    Action::MovedTo(format!("web.{key}")),
                    "the same rule for the web inbox",
                ));
            }
        }
    }
    // Written out, so a later `cataly setup` keeps approvals as the Discord relay had them.
    if !d.contains_key("remote_approvals") && web.and_then(|w| w.get("remote_approvals")).is_none()
    {
        plan.text = set_rendered(&plan.text, "web", "remote_approvals", "false");
        plan.changes.push(Change::new(
            "web.remote_approvals",
            Action::Set("false".into()),
            "the Discord relay's default: permission requests are not answered remotely",
        ));
    }
    // Discord's home came before Telegram's; keep the home with the lead's own room.
    let intake = d.contains_key("owner")
        && d.get("channels")
            .and_then(Value::as_array)
            .is_some_and(|c| !c.is_empty());
    let telegram_owner = table
        .get("telegram")
        .and_then(|t| t.get("owner"))
        .is_some();
    if intake && telegram_owner && web.and_then(|w| w.get("home")).is_none() {
        plan.text = set_rendered(&plan.text, "web", "home", "true");
        plan.changes.push(Change::new(
            "web.home",
            Action::Set("true".into()),
            "the home room stays the web inbox's, as Discord's came before Telegram's",
        ));
    }
    plan.notes.push(match string(d, "discord", "token_file")? {
        Some(file) => format!(
            "the Discord bot token file {file} is no longer read; delete it when you no longer need it"
        ),
        None => "the Discord bot token file (secrets/discord-token next to the config) is no \
                 longer read; delete it when you no longer need it"
            .into(),
    });
    for key in TRANSPORT {
        if d.contains_key(key) {
            plan.changes.push(Change::new(
                format!("discord.{key}"),
                Action::Removed,
                "only the Discord connection used it",
            ));
        }
    }
    plan.text = remove_section(&plan.text, "discord");
    Ok(())
}

/// The table path of destination `name`, as `set_key` writes its header.
fn destination_section(name: &str) -> String {
    if name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        format!("destinations.{name}")
    } else {
        format!("destinations.{}", toml_string(name))
    }
}

/// Each `kind = "discord"` destination becomes a web room: its `room` if it names one, else
/// `cataly-ops` the ops room, the one that posted to the Discord home the home room, any other the
/// room of its own name. Returns the web rooms each Discord channel became.
fn destinations(
    table: &Table,
    home: Option<&str>,
    plan: &mut Plan,
) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let mut rooms: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if let Some(h) = home {
        rooms
            .entry(h.to_string())
            .or_default()
            .insert(WEB_HOME_ROOM.to_string());
    }
    let Some(dests) = table.get("destinations").and_then(Value::as_table) else {
        return Ok(rooms);
    };
    for (name, value) in dests {
        let Some(d) = value.as_table() else { continue };
        if d.get("kind").and_then(Value::as_str) != Some("discord") {
            continue;
        }
        if !valid_name(name) {
            return Err(format!(
                "destinations.{name}: the name is not valid; rename it by hand"
            ));
        }
        let path = format!("destinations.{name}");
        let section = destination_section(name);
        need_header(&plan.text, &section)?;
        if let Some(other) = d.keys().find(|k| !DESTINATION_KEYS.contains(&k.as_str())) {
            return Err(format!(
                "{path}.{other} has no web equivalent; remove it and run again"
            ));
        }
        let channel = string(d, &path, "channel")?;
        let chosen = string(d, &path, "room")?;
        let room = chosen.unwrap_or(if name == ops::DEFAULT_DESTINATION {
            ops::DEFAULT_ROOM
        } else if channel.is_some() && channel == home {
            WEB_HOME_ROOM
        } else {
            name.as_str()
        });
        plan.text = remove_key(&plan.text, &section, "channel");
        plan.text = set_key(&plan.text, &section, "kind", "web");
        plan.changes.push(Change::new(
            format!("{path}.kind"),
            Action::Set(toml_string("web")),
            "a web inbox room in place of the Discord channel",
        ));
        if channel.is_some() {
            plan.changes.push(Change::new(
                format!("{path}.channel"),
                Action::Removed,
                "the room replaces the channel",
            ));
        }
        if chosen.is_none() {
            plan.text = set_key(&plan.text, &section, "room", room);
            plan.changes.push(Change::new(
                format!("{path}.room"),
                Action::Set(toml_string(room)),
                "the web room its notices go to",
            ));
        }
        if let Some(c) = channel {
            rooms
                .entry(c.to_string())
                .or_default()
                .insert(room.to_string());
        }
    }
    Ok(rooms)
}

/// `[voice]` loses the keys that named Discord channels; every other key stays.
fn voice(table: &Table, plan: &mut Plan) -> Result<(), String> {
    let Some(v) = table.get("voice").and_then(Value::as_table) else {
        return Ok(());
    };
    for key in VOICE_CHANNELS {
        if v.contains_key(key) {
            need_header(&plan.text, "voice")?;
            plan.text = remove_key(&plan.text, "voice", key);
            plan.changes.push(Change::new(
                format!("voice.{key}"),
                Action::Removed,
                "calls take place in the browser",
            ));
        }
    }
    Ok(())
}

/// `[context.notes]`: each Discord room's note moves to the one web room its channel became.
/// A note whose channel became no room, or several, refuses: a note is never dropped.
fn notes(
    table: &Table,
    rooms: &BTreeMap<String, BTreeSet<String>>,
    plan: &mut Plan,
) -> Result<(), String> {
    let Some(notes) = table
        .get("context")
        .and_then(|c| c.get("notes"))
        .and_then(Value::as_table)
    else {
        return Ok(());
    };
    // The notes the result holds, by key: the web and other relays' ones, then the moved ones.
    let mut kept: BTreeMap<String, String> = notes
        .iter()
        .filter(|(k, _)| !k.starts_with("discord:"))
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect();
    for (key, note) in notes {
        let Some(id) = key.strip_prefix("discord:") else {
            continue;
        };
        let path = format!("context.notes.\"{key}\"");
        need_header(&plan.text, "context.notes")?;
        let Some(text) = note.as_str() else {
            return Err(format!("{path} is not a string; fix it by hand"));
        };
        let room = match rooms.get(id).map(|r| r.iter().collect::<Vec<_>>()).as_deref() {
            Some([one]) => (*one).clone(),
            Some(several) if !several.is_empty() => {
                let list: Vec<&str> = several.iter().map(|r| r.as_str()).collect();
                return Err(format!(
                    "{path}: Discord channel {id} becomes several web rooms ({}), so its note \
                     has no one room; give those destinations the same `room`, or move the note \
                     to \"web:<room>\" by hand, then run again",
                    list.join(", ")
                ));
            }
            _ => {
                return Err(format!(
                    "{path}: Discord channel {id} becomes no web room, so its note would be lost; \
                     add [destinations.<name>] with kind = \"discord\" and channel = \"{id}\" (it \
                     becomes web room <name>; `room` chooses another), or move or delete the \
                     note by hand, then run again"
                ));
            }
        };
        let web_key = format!("web:{room}");
        match kept.get(&web_key) {
            Some(have) if have != text => {
                return Err(format!(
                    "{path} and context.notes.\"{web_key}\" differ; keep the one you want and \
                     run again"
                ));
            }
            Some(_) => {}
            None => {
                plan.text = set_rendered(
                    &plan.text,
                    "context.notes",
                    &toml_string(&web_key),
                    &toml_string(text),
                );
                kept.insert(web_key.clone(), text.to_string());
            }
        }
        let before = plan.text.clone();
        for quoted in [toml_string(key), format!("'{key}'")] {
            plan.text = remove_key(&plan.text, "context.notes", &quoted);
        }
        if plan.text == before {
            return Err(format!(
                "{path} is written in a form that cannot be edited in place; move it by hand"
            ));
        }
        plan.changes.push(Change::new(
            path,
            Action::MovedTo(format!("context.notes.\"{web_key}\"")),
            "the note of the web room its channel became",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Destination, HOME_DESTINATION};

    const LEGACY: &str = "# mine\n[hub]\nlog_level = \"info\"\n\n[discord]\nguild = \"1500000000000000001\"\nowner = \"900000000000000002\"\nchannels = [\"1500000000000000003\", \"1500000000000000004\"]\nremote_approvals = true\nhome = \"1500000000000000003\"\naway = \"2h\"\n\n# ops room\n[destinations.cataly-ops]\nkind = \"discord\"\nchannel = \"1500000000000000005\"\n\n[destinations.owner-dm]\nkind = \"discord\"\nchannel = \"1500000000000000003\"\n\n[destinations.work]\nkind = \"discord\"\nchannel = \"1500000000000000004\"\n\n[context.notes]\n\"discord:1500000000000000003\" = \"the lead's room\"\n\"discord:1500000000000000004\" = \"work\"\n\"telegram:7\" = \"phone\"\n\n[jobs.health]\nkind = \"health\"\ndestinations = [\"cataly-ops\", \"owner-dm\"]\n";

    fn room(c: &crate::config::Config, name: &str) -> String {
        match &c.destinations[name] {
            Destination::Web { room } => room.clone(),
            other => panic!("{name}: {other:?}"),
        }
    }

    #[test]
    fn a_discord_config_becomes_an_equivalent_web_config() {
        assert!(parse(LEGACY).is_err(), "the legacy file no longer loads");
        let plan = plan(LEGACY).unwrap();
        let c = parse(&plan.text).unwrap();
        assert!(plan.text.starts_with("# mine\n[hub]\n"), "{}", plan.text);
        assert!(plan.text.contains("# ops room\n[destinations.cataly-ops]"));
        assert!(!plan.text.contains("discord"), "{}", plan.text);
        assert!(c.web.remote_approvals && c.web.home);
        assert_eq!(c.web.away, std::time::Duration::from_hours(2));
        assert_eq!(
            (
                room(&c, "cataly-ops"),
                room(&c, "owner-dm"),
                room(&c, "work")
            ),
            ("ops".into(), "home".into(), "work".into())
        );
        assert_eq!(c.ops.destination.as_deref(), Some("cataly-ops"));
        assert_eq!(
            c.destination(HOME_DESTINATION),
            Some(Destination::Web {
                room: "home".into()
            })
        );
        assert_eq!(c.context.notes["web:home"], "the lead's room");
        assert_eq!(c.context.notes["web:work"], "work");
        assert_eq!(c.context.notes["telegram:7"], "phone");
        assert_eq!(c.context.notes.len(), 3);
        assert_eq!(c.jobs["health"].destinations, ["cataly-ops", "owner-dm"]);
        assert!(plan.notes.iter().any(|n| n.contains("no longer read")));
        assert!(plan.changes.contains(&Change::new(
            "discord.away",
            Action::MovedTo("web.away".into()),
            "the same rule for the web inbox"
        )));
        // No line shows a removed or moved value.
        for change in &plan.changes {
            let line = change.line();
            assert!(
                !line.contains("1500000000000000001") && !line.contains("the lead's room"),
                "{line}"
            );
        }
        // Migrating the result changes nothing.
        let again = super::plan(&plan.text).unwrap();
        assert!(again.changes.is_empty() && again.text == plan.text);
    }

    #[test]
    fn remote_approvals_stay_off_unless_the_file_turned_them_on() {
        let off = plan("[discord]\nowner = \"9\"\nchannels = [\"3\"]\n").unwrap();
        assert!(off.text.contains("[web]\nremote_approvals = false\n"), "{}", off.text);
        assert!(!parse(&off.text).unwrap().web.remote_approvals);
        let on = plan("[discord]\nremote_approvals = true\n").unwrap();
        assert!(parse(&on.text).unwrap().web.remote_approvals);
        let kept = plan("[discord]\nowner = \"9\"\n\n[web]\nremote_approvals = true\n").unwrap();
        assert!(!kept.text.contains("remote_approvals = false"), "{}", kept.text);
    }

    #[test]
    fn telegram_keeps_the_home_only_without_a_discord_home() {
        let both = "[telegram]\nowner = 7\n\n[discord]\nowner = \"9\"\nchannels = [\"3\"]\n";
        let c = parse(&plan(both).unwrap().text).unwrap();
        assert!(c.web.home, "Discord's home came first, so the web inbox keeps it");
        let only = "[telegram]\nowner = 7\n";
        assert!(plan(only).unwrap().changes.is_empty());
        let c = parse(only).unwrap();
        assert_eq!(
            c.destination(HOME_DESTINATION),
            Some(Destination::Telegram {
                chat: 7,
                topic: None
            })
        );
    }

    #[test]
    fn the_voice_channels_go_and_the_rest_of_voice_stays() {
        let text = "[voice]\nenabled = false\nvoice_channel = \"6\"\ntext_channel = \"3\"\nvoice = \"marin\"\n";
        let plan = plan(text).unwrap();
        assert_eq!(plan.text, "[voice]\nenabled = false\nvoice = \"marin\"\n");
        assert_eq!(plan.changes.len(), 2);
    }

    #[test]
    fn a_destination_may_choose_its_room_and_its_note_follows() {
        let text = "[destinations.alerts]\nkind = \"discord\"\nchannel = \"4\"\nroom = \"pager\"\n\n[context.notes]\n\"discord:4\" = \"urgent only\"\n";
        let plan = plan(text).unwrap();
        let c = parse(&plan.text).unwrap();
        assert_eq!(room(&c, "alerts"), "pager");
        assert_eq!(c.context.notes["web:pager"], "urgent only");
    }

    #[test]
    fn notes_are_never_dropped() {
        // A watched channel no destination names: the note has no room.
        let unmapped = "[discord]\nowner = \"9\"\nchannels = [\"3\", \"4\"]\nhome = \"3\"\n\n[context.notes]\n\"discord:4\" = \"work\"\n";
        let err = plan(unmapped).unwrap_err();
        assert!(err.contains("becomes no web room") && err.contains("channel = \"4\""), "{err}");
        // Two destinations on one channel become two rooms: which one is not guessed.
        let ambiguous = "[destinations.a]\nkind = \"discord\"\nchannel = \"4\"\n\n[destinations.b]\nkind = \"discord\"\nchannel = \"4\"\n\n[context.notes]\n\"discord:4\" = \"work\"\n";
        let err = plan(ambiguous).unwrap_err();
        assert!(err.contains("several web rooms (a, b)"), "{err}");
        assert!(!err.contains("work\""), "the note's text is not shown: {err}");
        // The same rooms chosen: one room, the note follows.
        let chosen = ambiguous.replace("channel = \"4\"\n", "channel = \"4\"\nroom = \"w\"\n");
        let c = parse(&plan(&chosen).unwrap().text).unwrap();
        assert_eq!(c.context.notes["web:w"], "work");
    }

    #[test]
    fn unsafe_or_ambiguous_configs_are_refused() {
        for (text, needle) in [
            (
                "[discord]\nremote_approvals = true\n[web]\nremote_approvals = false\n",
                "differ",
            ),
            ("[discord]\nshard = 2\n", "discord.shard is not a setting Cataly knew"),
            ("discord = { owner = \"1\" }\n", "own [discord] table"),
            (
                "[destinations]\nd = { kind = \"discord\", channel = \"1\" }\n",
                "own [destinations.d] table",
            ),
            (
                "[destinations.d]\nkind = \"discord\"\nchannel = \"1\"\ncolor = \"red\"\n",
                "no web equivalent",
            ),
            ("[discord\n", "not valid TOML at line 1"),
            ("[discord]\naway = \"forever\"\n", "would not load (at web.away)"),
            (
                "[discord]\nowner = \"1\"\n[hub]\ncolour = 1\n",
                "would not load (at hub.colour)",
            ),
        ] {
            let err = plan(text).unwrap_err();
            assert!(err.contains(needle), "{text:?}: {err}");
        }
    }

    #[test]
    fn a_notes_conflict_is_refused() {
        let text = "[discord]\nowner = \"9\"\nchannels = [\"3\"]\n\n[context.notes]\n\"discord:3\" = \"old\"\n\"web:home\" = \"new\"\n";
        assert!(plan(text).unwrap_err().contains("differ"));
        let same = text.replace("\"new\"", "\"old\"");
        let c = parse(&plan(&same).unwrap().text).unwrap();
        assert_eq!(c.context.notes["web:home"], "old");
        assert_eq!(c.context.notes.len(), 1);
    }

    #[test]
    fn errors_name_places_not_values() {
        let err = plan("[discord]\ntoken_file = \"/sekret/\n").unwrap_err();
        assert!(err.contains("at line 2") && !err.contains("sekret"), "{err}");
    }

    #[test]
    fn a_config_without_discord_is_left_alone() {
        let text = "# just mine\n[hub]\nlog_level = \"debug\"\n";
        let plan = plan(text).unwrap();
        assert!(plan.changes.is_empty() && plan.notes.is_empty());
        assert_eq!(plan.text, text);
    }
}
