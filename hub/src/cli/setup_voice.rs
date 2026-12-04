//! The voice step of `cataly setup`: `--voice on` turns browser voice calls on and fills in every
//! `[voice]` key the file does not set yet; `--voice off` turns it off and keeps the rest.
//!
//! The defaults: the models, voice and prices are the voice crate's starting values; the zone is
//! the system's; the caps keep voice's defaults unless `--voice-daily-minutes` or `--voice-cap-usd`
//! says otherwise. The provider key is the file named by `--voice-key-file`, else
//! `secrets/voice-key`. Cataly does not look for a key stored by OMP: OMP keeps provider keys in its
//! own credential store, and no public OMP command names a key file without reading the key itself.
//! With no key file the run stops before it enables anything. A call starts only when the owner
//! presses the call button in the web workspace.
//!
//! With voice on, a later run changes only what a voice flag names.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use super::Failure;
use super::args::Parsed;
use super::setup::{Item, in_file, switch};
use crate::config;
use crate::config::file::{set_rendered, toml_string};
use crate::sys::paths::Paths;

/// The flags that change one voice setting while voice is on.
const TUNING: [&str; 3] = [
    "--voice-daily-minutes",
    "--voice-cap-usd",
    "--voice-key-file",
];
const SECTION: &str = "voice";

/// Voice was turned on or tuned: after the owner's yes, the written file is checked to start.
pub(super) struct Pending;

/// The voice settings the flags ask for, written into `text`, with the summary's lines.
pub(super) fn decide(
    p: &Parsed,
    paths: &Paths,
    _planned: &config::Config,
    mut text: String,
    items: &mut Vec<Item>,
) -> Result<(String, Option<Pending>), Failure> {
    let flag = switch(p, "--voice")?;
    let tuned: Vec<&str> = TUNING
        .iter()
        .copied()
        .filter(|f| p.value(f).is_some())
        .collect();
    let on = enabled(&text);
    if let Some(first) = tuned.first()
        && (flag == Some(false) || (flag.is_none() && !on))
    {
        return Err(Failure::Usage(format!(
            "{first}: voice is off; add --voice on"
        )));
    }
    match flag {
        Some(false) => {
            if on {
                text = set_rendered(&text, SECTION, "enabled", "false");
            }
            items.push(Item::new(
                "voice",
                "off (the other [voice] keys are kept)",
                on,
            ));
            Ok((text, None))
        }
        Some(true) => turn_on(p, paths, text, items, true),
        None if !tuned.is_empty() => turn_on(p, paths, text, items, false),
        None => {
            if on {
                describe(&text, items, false, false);
            } else {
                items.push(Item::new(
                    "voice",
                    "off: `--voice on` adds browser voice calls, paid on your OpenAI key",
                    false,
                ));
            }
            Ok((text, None))
        }
    }
}

/// `--voice on` (`fill`), or a voice flag while voice is on.
fn turn_on(
    p: &Parsed,
    paths: &Paths,
    mut text: String,
    items: &mut Vec<Item>,
    fill: bool,
) -> Result<(String, Option<Pending>), Failure> {
    let starting = starting()?;
    let before = text.clone();
    let key = key_file(p, paths, &text, fill)?;
    if fill && !enabled(&text) {
        text = set_rendered(&text, SECTION, "enabled", "true");
    }
    if fill {
        for (k, v) in starting {
            if !in_file(&text, SECTION, k) {
                text = set_rendered(&text, SECTION, k, &v);
            }
        }
        if !in_file(&text, SECTION, "zone") {
            text = set_rendered(&text, SECTION, "zone", &toml_string(&zone()));
        }
    }
    // The caps the flags name replace whatever the file says.
    if let Some(v) = p.value("--voice-daily-minutes") {
        let minutes = v
            .parse::<u32>()
            .ok()
            .filter(|m| (1..=24 * 60).contains(m))
            .ok_or_else(|| Failure::Usage("--voice-daily-minutes: expected 1-1440".into()))?;
        text = set_rendered(&text, SECTION, "daily_minutes", &minutes.to_string());
    }
    if let Some(v) = p.value("--voice-cap-usd") {
        let usd = v
            .parse::<f64>()
            .ok()
            .filter(|u| u.is_finite() && *u > 0.0)
            .ok_or_else(|| Failure::Usage("--voice-cap-usd: expected USD above 0".into()))?;
        text = set_rendered(&text, SECTION, "spending_cap_usd", &format!("{usd:?}"));
    }
    if let Some(path) = key {
        text = set_rendered(
            &text,
            SECTION,
            "key_file",
            &toml_string(&path.display().to_string()),
        );
    }
    let cost = |t: &str| {
        let v = table(t);
        ["daily_minutes", "spending_cap_usd", "key_file"].map(|k| v.get(k).cloned())
    };
    let cost_change = cost(&before) != cost(&text);
    describe(&text, items, text != before, cost_change);
    Ok((text, Some(Pending)))
}

/// The two summary lines of voice that is on.
fn describe(text: &str, items: &mut Vec<Item>, change: bool, cost_change: bool) {
    let v = table(text);
    let shown = |key: &str| match v.get(key) {
        Some(toml::Value::String(s)) => s.clone(),
        Some(toml::Value::Integer(i)) => i.to_string(),
        Some(toml::Value::Float(f)) => format!("{f:?}"),
        Some(_) => "?".to_string(),
        None => "the default".to_string(),
    };
    items.push(Item::new(
        "voice",
        format!(
            "on: calls start from the web workspace's call button; models {} / {} / {}, voice {}",
            shown("speech_model"),
            shown("backend_model"),
            shown("summary_model"),
            shown("voice")
        ),
        change,
    ));
    let minutes = shown("daily_minutes");
    let usd = shown("spending_cap_usd");
    let key = v
        .get("key_file")
        .and_then(toml::Value::as_str)
        .unwrap_or("secrets/voice-key");
    items.push(Item::new(
        "voice cost",
        format!(
            "calls cost money on your OpenAI key ({key}); capped at {minutes} minutes and {usd} USD \
             a day; check the prices in [voice] against OpenAI's price list"
        ),
        cost_change,
    ));
}

/// After the owner's yes: checks that voice would start with what is written.
pub(super) fn apply(_pending: &Pending, text: String) -> Result<String, String> {
    let config = config::parse(&text).map_err(|e| config::describe(&e))?;
    if let config::voice::VoiceConfig::Refused(errors) = &config.voice {
        return Err(format!(
            "voice would not start ({}); nothing was enabled",
            config::describe(errors)
        ));
    }
    Ok(text)
}

/// The key file to write, if one is to be written. Turning voice on needs the file to exist,
/// owner-only; without one the run stops here, before anything is enabled.
fn key_file(p: &Parsed, paths: &Paths, text: &str, fill: bool) -> Result<Option<PathBuf>, Failure> {
    if let Some(flag) = p.value("--voice-key-file") {
        let path = std::path::absolute(flag)
            .map_err(|e| Failure::Usage(format!("--voice-key-file: {e}")))?;
        check_key(&path)?;
        return Ok(Some(path));
    }
    if !fill {
        return Ok(None);
    }
    if let Some(set) = table(text).get("key_file").and_then(toml::Value::as_str) {
        check_key(Path::new(set))?;
        return Ok(None);
    }
    let default = paths
        .config_file
        .parent()
        .unwrap_or(Path::new("/"))
        .join("secrets/voice-key");
    check_key(&default)?;
    Ok(Some(default))
}

fn check_key(path: &Path) -> Result<(), Failure> {
    let shown = path.display();
    match std::fs::metadata(path) {
        Ok(m) if !m.is_file() => Err(Failure::Refused(format!(
            "{shown} is not a file; save your OpenAI API key there, then run setup again"
        ))),
        Ok(m) if m.mode() & 0o077 != 0 => Err(Failure::Refused(format!(
            "{shown} is open to others; run `chmod 600 {shown}`, then run setup again"
        ))),
        Ok(_) => Ok(()),
        Err(_) => Err(Failure::Refused(format!(
            "no voice key: save your OpenAI API key in {shown} (`chmod 600 {shown}`), or name \
             another file with --voice-key-file <path>, then run `cataly setup --voice on` again; \
             voice was not enabled"
        ))),
    }
}

/// Whether the file turns voice on.
fn enabled(text: &str) -> bool {
    table(text)
        .get("enabled")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
}

/// The `[voice]` table of the file.
fn table(text: &str) -> toml::Table {
    toml::from_str::<toml::Table>(text)
        .ok()
        .and_then(|t| t.get(SECTION)?.as_table().cloned())
        .unwrap_or_default()
}

/// The system's IANA time zone, else UTC.
fn zone() -> String {
    let system = jiff::tz::TimeZone::system();
    system
        .iana_name()
        .filter(|z| jiff::tz::TimeZone::get(z).is_ok())
        .unwrap_or("UTC")
        .to_string()
}

/// The starting models, voice, prices and caps, rendered as TOML.
#[cfg(feature = "voice")]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the same signature as the build without voice, which refuses"
)]
fn starting() -> Result<Vec<(&'static str, String)>, Failure> {
    use cataly_voice::Prices;
    use cataly_voice::settings::{defaults, starting as s};
    let prices = |p: Prices| {
        format!(
            "{{ input = {:?}, cached_input = {:?}, cache_write = {:?}, output = {:?} }}",
            p.input, p.cached_input, p.cache_write, p.output
        )
    };
    Ok(vec![
        ("speech_model", toml_string(s::SPEECH_MODEL)),
        ("backend_model", toml_string(s::BACKEND_MODEL)),
        ("summary_model", toml_string(s::SUMMARY_MODEL)),
        ("voice", toml_string(s::VOICE)),
        ("backend_prices", prices(s::BACKEND_PRICES)),
        ("summary_prices", prices(s::SUMMARY_PRICES)),
        ("search_price", format!("{:?}", s::SEARCH_PRICE)),
        (
            "speech_price_per_minute",
            format!("{:?}", s::SPEECH_PRICE_PER_MINUTE),
        ),
        (
            "daily_minutes",
            (defaults::DAILY_CAP.as_secs() / 60).to_string(),
        ),
        (
            "spending_cap_usd",
            format!("{:?}", defaults::SPENDING_CAP_USD),
        ),
    ])
}

#[cfg(not(feature = "voice"))]
fn starting() -> Result<Vec<(&'static str, String)>, Failure> {
    Err(Failure::Refused(
        "this cataly is built without voice; install a release with voice, then \
         `cataly setup --voice on`"
            .into(),
    ))
}
