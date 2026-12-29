use super::{
    journal::Purchase,
    protocol::{hash, retry_key},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const MODE_HEADER: &str = "X-Clear402-Metering";
pub(super) const PASS_THROUGH: &str = "pass-through";
pub(super) const MODEL: &str = "numes-btc://deepseek/deepseek-v4.1-flash-1017";
pub(super) const ROUTE: &str = "metered-numes-deepseek-1017-coding";
pub(super) const QWEN: &str = "openrouter://qwen/qwen3-coder";
pub(super) const QWEN_ROUTE: &str = "metered-openrouter-qwen3-coder";
pub(super) fn saved_path(p: &Purchase, cancel: bool) -> Result<String> {
    let t = p.metering.as_ref().context("Missing metered terms")?;
    let id = super::discovery::route(t)?;
    ensure!(
        t["model"] == p.body["model"] && pinned(t),
        "Mismatched saved coding route"
    );
    let path = if cancel {
        "payments/cancel"
    } else {
        "chat/completions"
    };
    Ok(format!("/v1/{path}?route={id}"))
}

fn pinned(o: &Value) -> bool {
    match o["model"].as_str() {
        Some(MODEL) => o["route_id"] == ROUTE && o["provider"] == "numes-btc",
        Some(QWEN) => o["route_id"] == QWEN_ROUTE && o["provider"] == "openrouter",
        Some(model) => {
            model != super::protocol::MODEL
                && o["route_id"] != ROUTE
                && o["route_id"] != QWEN_ROUTE
                && o["route_id"] != super::protocol::ROUTE
        }
        None => false,
    }
}

// Clear402 binds requests with Python json.dumps(sort_keys=True), including
// ASCII escaping and separator spaces. The compact input bound uses raw UTF-8.
pub(super) fn wire(value: &Value) -> String {
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    let mut out = String::new();
    let mut string = false;
    let mut escaped = false;
    for c in sorted.to_string().chars() {
        if !(' '..='~').contains(&c) {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            out.push(c);
            if c == '"' && !escaped {
                string = !string;
            }
            if !string && matches!(c, ',' | ':') {
                out.push(' ');
            }
        }
        escaped = c == '\\' && !escaped;
    }
    out
}

// Keep previous pilot rates valid for saved purchases.
const MILLION: u64 = 1_000_000;
struct Rates {
    input: u64,
    cached: Option<u64>,
    output: u64,
}

fn rates(terms: &Value) -> Result<Rates> {
    let input = terms["input_per_million"]
        .as_u64()
        .context("Invalid input rate")?;
    let output = terms["output_per_million"]
        .as_u64()
        .context("Invalid output rate")?;
    let cached = match terms["pricing"].as_str() {
        Some("metered-v1") => {
            ensure!(
                terms.get("cached_input_per_million").is_none()
                    && matches!(
                        (input, output),
                        (1_000, 4_000) | (100_000, 400_000) | (MILLION, MILLION)
                    ),
                "Unexpected metered coding rates"
            );
            None
        }
        Some("metered-v2") => {
            let cached = terms["cached_input_per_million"]
                .as_u64()
                .context("Invalid cached input rate")?;
            ensure!(
                cached <= input
                    && input <= 999_999_999
                    && (1..=999_999_999).contains(&output)
                    && terms["usage_fields"]
                        == json!([
                            "prompt_tokens",
                            "completion_tokens",
                            "prompt_tokens_details.cached_tokens"
                        ]),
                "Invalid metered coding rates or usage fields"
            );
            Some(cached)
        }
        _ => anyhow::bail!("Unsupported Clear402 metered pricing"),
    };
    Ok(Rates {
        input,
        cached,
        output,
    })
}

fn output_limit(offer: &Value) -> Result<u64> {
    let limit = offer["output_limit"]
        .as_u64()
        .context("Missing coding output limit")?;
    ensure!(
        (1..=16384).contains(&limit)
            && offer["coding"]
                .get("max_tokens")
                .is_none_or(|n| n.as_u64() == Some(limit)),
        "Unexpected metered coding output limit"
    );
    Ok(limit)
}

fn requested_output(body: &Value, offer: &Value) -> Result<u64> {
    let limit = output_limit(offer)?;
    Ok(body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(limit)
        .min(limit))
}

pub(super) fn context_limits(offer: &Value) -> (usize, usize) {
    let caps = &offer["coding"];
    if caps["max_chars"] == 262144 && caps["max_bytes"] == 393216 {
        (262144, 384 * 1024)
    } else {
        (65536, 96 * 1024)
    }
}

pub(super) fn strip_context(message: &mut Value) {
    if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
        for call in calls.iter_mut().filter_map(Value::as_object_mut) {
            call.remove("clear402_continuation");
        }
    }
}

// Try ordinary trimming first. Only renew when the trimmed turn still
// risks a short reply or the gateway would reject the history.
pub(super) fn fit_context(body: &mut Value, offer: &Value, cap: u64) -> Result<()> {
    let max_chars = context_limits(offer).0 as u64;
    let rate = rates(offer)?;
    let units = cap.checked_mul(MILLION).context("Invalid metered limit")?;
    let requested = requested_output(body, offer)?;
    // Budget for a cache miss. Free input still has a context size limit.
    let room = |tokens| {
        units
            .saturating_sub(rate.output * tokens)
            .checked_div(rate.input)
            .unwrap_or(max_chars)
    };
    let target = room(requested);
    let initial = input_bound(body)?;
    let count = body["messages"]
        .as_array()
        .context("Expected coding messages")?
        .len();
    let floor = room(requested.min(512));
    if count > 128 || initial > floor.min(max_chars) {
        let mut trimmed = body.clone();
        if count <= 128 {
            trim_history(&mut trimmed, initial, target, max_chars)?;
            if input_bound(&trimmed)? <= floor.min(max_chars) {
                *body = trimmed;
                return Ok(());
            }
        }
        // Rebuild from the original transcript, never from clipped tool text.
        if super::renewal::renew(body) {
            let renewed_bound = input_bound(body)?;
            // Keep unrelated large tool results from crowding out the handoff.
            trim_history(body, renewed_bound, target, max_chars)?;
            if input_bound(body)? < input_bound(&trimmed)? {
                return Ok(());
            }
        }
        ensure!(
            count <= 128,
            "Too many coding messages. Start a fresh session. No payment submitted"
        );
        *body = trimmed;
        return Ok(());
    }
    trim_history(body, initial, target, max_chars)
}

fn trim_history(body: &mut Value, initial: u64, target: u64, max_chars: u64) -> Result<()> {
    let messages = body["messages"]
        .as_array_mut()
        .context("Expected coding messages")?;
    if !messages.iter().any(super::renewal::is_handoff) {
        super::inspections::summarize(messages, initial, target.min(max_chars));
    }
    let mut bound = input_bound(body)?;
    let messages = body["messages"]
        .as_array_mut()
        .context("Expected coding messages")?;
    let keep_from = messages
        .iter()
        .rposition(|m| m["role"] != "tool")
        .map_or(0, |i| i + 1);
    for message in &mut messages[..keep_from] {
        if bound <= target && bound <= max_chars {
            break;
        }
        if message["role"] != "tool" || super::renewal::is_handoff(message) {
            continue;
        }
        let Some(text) = message["content"].as_str() else {
            continue;
        };
        if text.len() <= 640 {
            continue;
        }
        let start = text.floor_char_boundary(256);
        let end = text.ceil_char_boundary(text.len() - 256);
        let excerpt = json!(format!(
            "{}\n[... earlier tool output omitted by Goose to fit credit budget ...]\n{}",
            text.get(..start).context("Invalid tool output prefix")?,
            text.get(end..).context("Invalid tool output suffix")?
        ));
        bound -= (message["content"].to_string().len() - excerpt.to_string().len()) as u64;
        message["content"] = excerpt;
    }
    Ok(())
}

// Apply the advertised context window only to new standard quotes. Preserve
// the original request when the server's spending cap already makes it fit.
pub(super) fn fit_output(body: &mut Value, offer: &Value, cap: u64) -> Result<u64> {
    let bound = input_bound(body)?;
    let affordable = output_budget(offer, cap, bound)?;
    let Some(window) = offer["coding"].get("context_tokens") else {
        return Ok(bound);
    };
    let window = window
        .as_u64()
        .filter(|n| *n > 0)
        .context("Invalid coding context limit. No payment submitted")?;
    let requested = requested_output(body, offer)?.min(affordable);
    if requested <= window.saturating_sub(bound) {
        return Ok(bound);
    }

    // The output field itself counts toward the canonical input bound.
    // Find the largest fitting value, including when the field was absent.
    let field = if body.get("max_completion_tokens").is_some() {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    let mut low = 0;
    let mut high = requested;
    while low < high {
        let candidate = low + (high - low).div_ceil(2);
        body[field] = json!(candidate);
        if candidate <= window.saturating_sub(input_bound(body)?) {
            low = candidate;
        } else {
            high = candidate - 1;
        }
    }
    ensure!(
        low > 0,
        "Coding context full. Start a fresh session or reduce tools. No payment submitted"
    );
    body[field] = json!(low);
    let bound = input_bound(body)?;
    output_budget(offer, cap, bound)?;
    Ok(bound)
}

pub(super) fn output_budget(offer: &Value, cap: u64, bound: u64) -> Result<u64> {
    let rate = rates(offer)?;
    let available = cap
        .checked_mul(MILLION)
        .and_then(|units| units.checked_sub(bound.checked_mul(rate.input)?))
        .unwrap_or(0)
        / rate.output;
    ensure!(
        available > 0,
        "Context exceeds the {cap}-credit ceiling. Reduce tools or history. No payment submitted"
    );
    Ok(available)
}

pub(super) fn validate_offer(o: &Value) -> Result<()> {
    let rate = rates(o)?;
    output_limit(o)?;
    super::discovery::coding(o)?;
    ensure!(
        pinned(o)
            && o.get("price").is_none()
            && (o["model"] == MODEL
                || ((rate.cached.is_some() || (rate.input, rate.output) == (MILLION, MILLION))
                    && o["max_charge_limit"].as_u64().is_some_and(|n| n > 0)
                    && o["max_tender"].as_u64().is_some_and(|n| n > 0)
                    && o.get("response_model").is_none()
                    && o["coding"]["sealed_tool_context"] != true))
            && o["denominator"] == 1000000
            && o["rounding"] == "ceil_total"
            && o["prompt_overhead"] == 256,
        "Unexpected metered coding offer or rates"
    );
    let mut unsigned = o.clone();
    unsigned
        .as_object_mut()
        .context("Missing offer")?
        .remove("rate_version");
    ensure!(
        o["rate_version"] == hash(&wire(&json!([unsigned]))),
        "Invalid rate version"
    );
    Ok(())
}
pub(super) fn input_bound(body: &Value) -> Result<u64> {
    ensure!(
        body["model"]
            .as_str()
            .is_some_and(super::discovery::valid_model)
            && body.get("max_charge").is_none(),
        "Invalid coding request"
    );
    Ok(body.to_string().len() as u64 + 256)
}
pub(super) fn payload(body: &Value) -> Result<Value> {
    let mut data = body.clone();
    data.as_object_mut()
        .context("Invalid coding request")?
        .remove("max_charge");
    Ok(data)
}
pub(super) fn purchase(
    body: Value,
    offer: &Value,
    q: Value,
    bound: Option<u64>,
    cap: u64,
) -> Result<Purchase> {
    let quote = q["quote"].as_str().context("Missing metered quote")?;
    let terms = &q["terms"];
    let expiry = terms["expires_at"]
        .as_u64()
        .context("Missing quote expiry")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let (stamp, signature) = quote.split_once('.').context("Malformed quote")?;
    ensure!(
        expiry > now
            && expiry <= now + 330
            && stamp == expiry.to_string()
            && signature.len() == 64
            && signature.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid or expired metered quote"
    );
    let mut limit = requested_output(&body, offer)?;
    let mut expected = offer.clone();
    if let Some(bound) = bound {
        limit = limit.min(output_budget(offer, cap, bound)?);
        expected["input_bound"] = json!(bound);
    } else {
        expected["metering_mode"] = json!(PASS_THROUGH);
    }
    expected["max_tokens"] = json!(limit);
    expected["expires_at"] = json!(expiry);
    expected["max_charge"] = json!(cap);
    expected["request_digest"] = json!(hash(&wire(&json!([payload(&body)?]))));
    ensure!(
        limit > 0 && terms == &expected,
        "Mismatched coding quote. No payment submitted"
    );
    Ok(Purchase {
        body,
        key: retry_key(),
        quote: Some(quote.to_owned()),
        metering: Some(expected),
        fixed: None,
        source_fingerprint: None,
    })
}
pub(super) fn completion_id(p: &Purchase, token: &str) -> Result<String> {
    let operation = json!([
        "metered-coding-v1",
        hash(&p.key),
        hash(token),
        p.quote,
        wire(&payload(&p.body)?),
        p.body["max_charge"]
    ]);
    Ok(format!("chatcmpl-{:.32}", hash(&wire(&operation))))
}
pub(super) fn verify(p: &Purchase, t: &Value, token: &str, r: &Value) -> Result<u64> {
    ensure!(
        r["metering"] == *t
            && r["model"] == p.body["model"]
            && t["model"] == r["model"]
            && pinned(t)
            && super::discovery::route(t).is_ok()
            && r["id"] == completion_id(p, token)?,
        "Mismatched metered receipt"
    );
    let usage = &r["usage"];
    let i = usage["prompt_tokens"]
        .as_u64()
        .context("Missing input usage")?;
    let o = usage["completion_tokens"]
        .as_u64()
        .context("Missing output usage")?;
    let pass = t["metering_mode"] == PASS_THROUGH;
    ensure!(
        i > 0
            && (if pass {
                i <= 1_048_576
            } else {
                i <= t["input_bound"].as_u64().unwrap_or(0)
            })
            && o > 0
            && o <= t["max_tokens"].as_u64().unwrap_or(0)
            && usage["total_tokens"] == i.checked_add(o).context("Invalid token total")?,
        "Invalid metered usage"
    );
    let rate = rates(t)?;
    let cached = if rate.cached.is_some() {
        usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .filter(|n| *n <= i)
            .context("Invalid cached input usage")?
    } else {
        0
    };
    let total = (i - cached)
        .checked_mul(rate.input)
        .and_then(|n| n.checked_add(cached.checked_mul(rate.cached.unwrap_or_default())?))
        .and_then(|n| n.checked_add(o.checked_mul(rate.output)?))
        .context("Invalid metered charge")?;
    let charge = total.div_ceil(MILLION);
    if pass {
        let cap = t["max_charge"]
            .as_u64()
            .context("Missing spending ceiling")?;
        ensure!(
            (1..=super::protocol::MAX_TURN_CHARGE).contains(&cap)
                && t["max_charge"] == p.body["max_charge"],
            "Invalid spending ceiling"
        );
        return Ok(charge.min(cap));
    }
    ensure!(
        charge <= t["max_charge"].as_u64().unwrap_or(0),
        "Charge exceeds metered ceiling"
    );
    Ok(charge)
}
