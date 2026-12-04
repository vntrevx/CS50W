//! The browser's reviewable paid offer and cap checks.

use cataly_voice::{Caps, Day, Settings, ledger, link::Endpoint};
use serde_json::{Value, json};

use crate::sys::secrets;

/// Offer, replacement and audio tokens must be independent and never predictable.
pub(super) fn token() -> Option<String> {
    use ring::rand::SecureRandom as _;
    let mut bytes = [0; 16];
    ring::rand::SystemRandom::new().fill(&mut bytes).ok()?;
    Some(crate::sys::hex(&bytes))
}

fn provider(settings: &Settings) -> Option<&str> {
    let base = &settings.api_base;
    Endpoint::parse(base).ok()?;
    (secrets::mask_all(base) == *base).then_some(base.as_str())
}

fn model(settings: &Settings) -> Option<&str> {
    let name = &settings.speech_model;
    (secrets::mask_all(name) == *name).then_some(name.as_str())
}

fn estimate(settings: &Settings) -> Option<(f64, f64)> {
    let rate = settings.speech_price_per_minute?;
    // The existing ledger caps speech separately from estimated backend spend. This is an
    // estimate at those configured caps, not a bound on the provider's invoice.
    let speech = if settings.total_cap.is_zero() {
        settings.daily_cap
    } else {
        settings.daily_cap.min(settings.total_cap)
    };
    let usd = speech.as_secs_f64() / 60.0 * rate + settings.spending_cap_usd;
    (rate.is_finite() && rate > 0.0 && usd.is_finite() && usd > 0.0).then_some((rate, usd))
}

pub(super) fn fields(s: &Settings) -> Value {
    let price = estimate(s);
    json!({
        "provider": provider(s),
        "transport": s.transport.name(),
        "speech_model": model(s),
        "caps": {
            "daily_minutes": s.daily_cap.as_secs() / 60,
            "total_minutes": s.total_cap.as_secs() / 60,
            "spending_cap_usd": s.spending_cap_usd,
            "speech_price_per_minute": price.map(|(rate, _)| rate),
            "estimated_daily_usd": price.map(|(_, usd)| usd),
        },
    })
}

pub(super) fn reviewable(s: &Settings) -> Result<(), String> {
    if provider(s).is_none() || model(s).is_none() {
        return Err("voice provider or model cannot be displayed safely".into());
    }
    if estimate(s).is_none() {
        return Err("voice needs a finite positive speech price and bounded cost estimate".into());
    }
    Ok(())
}

pub(super) fn within_caps(s: &Settings, day: &Day, total: f64) -> Result<(), String> {
    if !day.sound() || !total.is_finite() || total < 0.0 {
        return Err("voice ledger is corrupt".into());
    }
    let caps = Caps {
        daily: s.daily_cap,
        total: s.total_cap,
        spending_usd: s.spending_cap_usd,
    };
    match ledger::reached(day, total, &caps) {
        Some(cap) => Err(format!("voice {cap} reached")),
        None => Ok(()),
    }
}
