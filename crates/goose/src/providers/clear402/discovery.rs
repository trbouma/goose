use super::{metered, protocol::*};
use anyhow::{ensure, Context, Result};
use serde_json::Value;

pub(super) fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_./:".contains(&c))
}

pub(super) fn route(v: &Value) -> Result<&str> {
    v["route_id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        })
        .context("Invalid Clear402 route")
}

pub(super) fn coding(o: &Value) -> Result<()> {
    let model = o["model"]
        .as_str()
        .filter(|m| valid_model(m))
        .context("Invalid coding model")?;
    let provider = o["provider"].as_str().context("Missing provider")?;
    let c = &o["coding"];
    route(o)?;
    ensure!(
        asset(o, "keyset")
            && valid_model(provider)
            && model.split_once("://").is_none_or(|(p, _)| p == provider)
            && c["version"] == 1
            && c["tools"] == true
            && c["stream"] == false
            && c["early_reply"] == false
            && o.get("preview").is_none_or(|v| v == false)
            && o.get("paid_stub").is_none_or(|v| v == false),
        "Unsupported Clear402 coding offer"
    );
    Ok(())
}

pub(super) fn fixed(o: &Value) -> Result<u64> {
    coding(o)?;
    let price = o["price"].as_u64().context("Missing fixed price")?;
    ensure!(
        o["paid_stub"] == false
            && o.get("pricing").is_none()
            && (1..=MAX_TURN_CHARGE).contains(&price)
            && o["coding"]["max_tokens"]
                .as_u64()
                .is_some_and(|n| (1..=16384).contains(&n))
            && (o["model"] != MODEL || (price == 1 && o["route_id"] == ROUTE))
            && (o["model"] == MODEL || o["route_id"] != ROUTE)
            && o["route_id"] != metered::ROUTE
            && o["route_id"] != metered::QWEN_ROUTE
            && o["model"] != metered::MODEL
            && o["model"] != metered::QWEN,
        "Unsupported fixed coding terms"
    );
    Ok(price)
}

pub(super) fn catalog(f: &Value, m: &Value) -> Result<Vec<Value>> {
    let mut offers = Vec::new();
    for row in f["data"].as_array().context("Invalid fixed catalog")? {
        for o in row["clear402"].as_array().into_iter().flatten() {
            if o["model"] == row["id"] && fixed(o).is_ok() {
                offers.push(o.clone());
            }
        }
    }
    for o in m["data"].as_array().context("Invalid metered catalog")? {
        if metered::validate_offer(o).is_ok() {
            offers.push(o.clone());
        }
    }
    let mut models = std::collections::HashSet::new();
    let mut routes = std::collections::HashSet::new();
    for o in &offers {
        ensure!(
            models.insert(&o["model"]) && routes.insert(route(o)?),
            "Ambiguous Clear402 coding offers"
        );
    }
    Ok(offers)
}

pub(super) fn check_shape(body: &Value, caps: &Value) -> Result<()> {
    let within = |array: &Value, name: &str, local: usize| {
        let limit = caps
            .get(name)
            .map_or(local, |n| n.as_u64().unwrap_or(0) as usize);
        array.as_array().is_none_or(|a| a.len() <= local.min(limit))
    };
    ensure!(
        within(&body["tools"], "max_tools", 64)
            && within(&body["messages"], "max_messages", 128)
            && body["messages"]
                .as_array()
                .is_some_and(|a| a.iter().all(|m| within(
                    &m["tool_calls"],
                    "max_calls_per_message",
                    16
                ))),
        "Request exceeds advertised coding limits. Reduce tools or history. No payment submitted"
    );
    Ok(())
}

pub(super) fn clamp(body: &mut Value, limit: u64) -> Result<()> {
    ensure!(
        body.get("max_tokens").is_none() || body.get("max_completion_tokens").is_none(),
        "Conflicting output limits"
    );
    for field in ["max_tokens", "max_completion_tokens"] {
        if let Some(n) = body.get_mut(field) {
            let requested = n
                .as_u64()
                .filter(|n| *n > 0)
                .context("Invalid output limit")?;
            *n = Value::from(requested.min(limit));
        }
    }
    Ok(())
}
