use super::{
    gateway::Gateway,
    journal::{Balance, Journal, Refresh, Stage},
    metered,
    protocol::*,
    sharing,
};
use crate::conversation::message::Message;
use anyhow::{bail, ensure, Context, Result};
use oi_kit_providers::{formats::openai, images::ImageFormat, model::ModelConfig};
use rmcp::model::Tool;
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn fingerprint(body: &Value) -> String {
    hash(&body.to_string())
}

pub(super) fn conversation(
    model: &ModelConfig,
    system: &str,
    messages: &[Message],
    tools: &[Tool],
) -> Result<Value> {
    ensure!(
        matches!(
            model.model_name.as_str(),
            MODEL | metered::MODEL | metered::QWEN
        ),
        "Choose Clear402 Mistral Small, metered DeepSeek 1017 or Qwen3 Coder"
    );
    let mut config = model.clone();
    config.request_params = None;
    config.supports_vision = Some(false);
    let mut body = openai::create_request(
        &config,
        system,
        messages,
        tools,
        &ImageFormat::OpenAi,
        false,
    )?;
    body["model"] = json!(model.model_name);
    body["stream"] = json!(false);
    if system.trim().is_empty() {
        let turns = body["messages"]
            .as_array_mut()
            .context("Expected coding messages")?;
        if turns
            .first()
            .is_some_and(|m| matches!(m["role"].as_str(), Some("system" | "developer")))
        {
            turns.remove(0);
        }
        if tools.is_empty() {
            body["tools"] = json!([]);
        }
    }
    if model.model_name == MODEL {
        if let Some(turns) = body["messages"].as_array_mut() {
            for turn in turns {
                metered::strip_context(turn);
            }
        }
        let encoded = body.to_string();
        ensure!(
            encoded.chars().count() <= 65536 && encoded.len() < 96 * 1024,
            "Clear402 coding context too large"
        );
    }
    Ok(body)
}

pub(super) fn deposit(j: &Journal, token: String, amount: u64) -> Result<()> {
    let token = sharing::standard(&token)?;
    proofs(&token, amount)?;
    ensure!(
        j.load()?
            .is_none_or(|b| b.amount == 0 && matches!(b.stage, Stage::Ready)),
        "Use the current balance or recover the pending purchase before funding"
    );
    j.save(&Balance {
        amount,
        token,
        stage: Stage::Ready,
        last: None,
        last_source: None,
    })
}

pub(super) fn load(j: &Journal) -> Result<Balance> {
    j.load()?
        .context("No allowance. Use goose clear402 fund --amount N with a token on standard input.")
}

pub(super) async fn buy(j: &Journal, api: &Gateway, body: Value) -> Result<Value> {
    let cap = std::env::var("GOOSE_CLEAR402_MAX_CHARGE")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    buy_with_cap(j, api, body, cap).await
}

pub(super) async fn buy_with_cap(
    j: &Journal,
    api: &Gateway,
    body: Value,
    cap: Option<u64>,
) -> Result<Value> {
    let mut b = load(j)?;
    ensure!(
        !matches!(b.stage, Stage::CashOut),
        "Cash-out pending. Redeem the copied credits and run goose clear402 confirm-cash-out"
    );
    ensure!(
        matches!(b.stage, Stage::Ready),
        "Clear402 payment pending. Use goose clear402 recover"
    );
    ensure!(b.amount > 0, "Inference Credits depleted");
    let source = fingerprint(&body);
    ensure!(
        b.last_source.as_ref() != Some(&source)
            && !b.last.as_ref().is_some_and(|(id, _)| *id == source),
        "This turn already settled. Inspect goose clear402 last before continuing"
    );
    proofs(&b.token, b.amount)?;
    let purchase = if metered::route(&body["model"]).is_ok() {
        let cap = cap
            .filter(|n| (1..=MAX_TURN_CHARGE).contains(n))
            .context("Set GOOSE_CLEAR402_MAX_CHARGE to 1–10,000 credits per metered turn")?;
        let mut purchase = api.metered_preflight(body, b.amount, cap).await?;
        let submitted = fingerprint(&metered::payload(&purchase.body)?);
        if submitted != source {
            ensure!(
                !b.last.as_ref().is_some_and(|(id, _)| *id == submitted),
                "This turn already settled. Inspect goose clear402 last before continuing"
            );
            purchase.source_fingerprint = Some(source);
        }
        purchase
    } else {
        api.preflight(body, b.amount).await?
    };
    b.stage = Stage::Paying(purchase);
    j.save(&b)?;
    settle(j, api, b).await
}

pub(super) async fn settle(j: &Journal, api: &Gateway, mut b: Balance) -> Result<Value> {
    if let Stage::Paying(p) = &b.stage {
        let old = proofs(&b.token, b.amount)?;
        let response = api.purchase(p, &b.token).await.map_err(|err| anyhow::anyhow!(
            "{err}. Payment remains reserved. Use goose clear402 recover for the same request or goose clear402 cancel to verify cancellation before starting over"
        ))?;
        let charge = if let Some(terms) = &p.metering {
            metered::verify(p, terms, &b.token, &response)?
        } else {
            let expected = format!("chatcmpl-{:.32}", hash(&format!("completion:{}", b.token)));
            ensure!(
                response["id"] == expected && response["model"] == MODEL,
                "Mismatched completion"
            );
            1
        };
        ensure!(
            response["object"] == "chat.completion" && response.get("ticket").is_none(),
            "Invalid completion"
        );
        let choices = &response["choices"];
        ensure!(
            choices.as_array().is_some_and(|v| v.len() == 1)
                && choices[0]["message"]["role"] == "assistant"
                && matches!(
                    choices[0]["finish_reason"].as_str(),
                    Some("stop" | "tool_calls")
                ),
            "Invalid coding response"
        );
        let mut answer = json!({"model":response["model"],"choices":choices});
        if p.metering.is_some() {
            answer["usage"] = response["usage"].clone();
            answer["charged"] = json!(charge);
        }
        let id = fingerprint(&metered::payload(&p.body)?);
        b.last_source = p.source_fingerprint.clone();
        let remaining = b
            .amount
            .checked_sub(charge)
            .context("Charge exceeds balance")?;
        if remaining == 0 && p.metering.is_none() {
            ensure!(
                response.get("payment").is_none()
                    && (response.get("settlement").is_none()
                        || response["settlement"] == "settled"),
                "Exact payment unresolved"
            );
            b.token.clear();
            b.stage = Stage::Ready;
        } else {
            let paid = &response["payment"];
            ensure!(
                response["settlement"] == "settled"
                    && asset(paid, "keyset")
                    && paid["received"] == b.amount
                    && paid["charged"] == charge
                    && paid["change"] == remaining
                    && paid.get("fee").is_none_or(|f| f == 0),
                "Invalid change receipt"
            );
            if remaining == 0 {
                ensure!(paid.get("change_token").is_none(), "Unexpected change");
                b.token.clear();
                b.stage = Stage::Ready;
            } else {
                let change =
                    sharing::standard(paid["change_token"].as_str().context("Missing change")?)?;
                ensure!(
                    old.is_disjoint(&proofs(&change, remaining)?),
                    "Overlapping change proofs"
                );
                b.token = change;
                b.stage = Stage::Refreshing(Refresh {
                    key: retry_key(),
                    started: now()?,
                });
            }
        }
        b.last = Some((id, answer));
        b.amount = remaining;
        j.save(&b)?;
    }
    if let Stage::Refreshing(refresh) = &b.stage {
        ensure!(
            now()?
                .checked_sub(refresh.started)
                .is_some_and(|age| age < 86400),
            "Refresh outside recovery window. Preserve journal for manual review"
        );
        let result = api.refresh(&refresh.key, &b.token).await.map_err(|err| anyhow::anyhow!(
            "{err}. Payment settled. Change refresh pending. Use goose clear402 recover within 24 hours of the first refresh attempt"
        ))?;
        ensure!(
            asset(&result, "keyset_id") && result["amount"] == b.amount,
            "Unexpected refresh receipt"
        );
        let fresh = sharing::standard(
            result["token"]
                .as_str()
                .context("Missing refreshed token")?,
        )?;
        ensure!(
            proofs(&b.token, b.amount)?.is_disjoint(&proofs(&fresh, b.amount)?),
            "Repeated refresh proofs"
        );
        b.token = fresh;
        b.stage = Stage::Ready;
        j.save(&b)?;
    }
    Ok(b.last.context("No completed turn")?.1)
}

pub(super) async fn cancel(j: &Journal, api: &Gateway, mut b: Balance) -> Result<()> {
    let Stage::Paying(p) = &b.stage else {
        bail!("Only unresolved payments can be cancelled")
    };
    api.cancel(p, &b.token).await?;
    b.stage = Stage::Ready;
    j.save(&b)
}

pub enum Action {
    Fund(u64),
    CashOut { legacy: bool },
    ConfirmCashOut,
    Balance,
    Metered,
    Qwen,
    Recover,
    Cancel,
    Last,
}

pub(super) fn format_balance(b: &Balance) -> String {
    let state = match b.stage {
        Stage::Ready => "available",
        Stage::CashOut => {
            "pending cash-out (0 available). Repeat goose clear402 cash-out to copy again"
        }
        Stage::Paying(_) => "reserved for payment",
        Stage::Refreshing(_) => "reserved for change refresh",
    };
    let unit = if b.amount == 1 { "Credit" } else { "Credits" };
    format!("{} Inference {unit} {state}", b.amount)
}

/// Only the amount and reservation state may leave the journal for the chat UI.
pub fn balance_status() -> Result<String> {
    let journal = Journal::open(false)?;
    Ok(format_balance(&load(&journal)?))
}

pub async fn command(action: Action) -> Result<()> {
    use std::io::{IsTerminal, Read};
    if matches!(action, Action::Metered | Action::Qwen) {
        let api = Gateway::new()?;
        let offer = if matches!(action, Action::Qwen) {
            api.offer_for(metered::QWEN_ROUTE).await?
        } else {
            api.metered_offer().await?
        };
        println!("{}", serde_json::to_string_pretty(&offer)?);
        return Ok(());
    }
    let j = Journal::open(matches!(action, Action::Fund(_)))?;
    match action {
        Action::Metered | Action::Qwen => unreachable!(),
        Action::Fund(amount) => {
            ensure!(
                !std::io::stdin().is_terminal(),
                "Pipe a cashub1 or cashuB token on standard input"
            );
            let mut input = String::new();
            std::io::stdin().take(16385).read_to_string(&mut input)?;
            ensure!(input.len() <= 16384, "Token too large");
            let token = input
                .chars()
                .filter(|c| !c.is_whitespace() && !matches!(*c, '\u{200b}' | '\u{ad}'))
                .collect();
            deposit(&j, token, amount)?;
            println!("Loaded {amount} Inference Credits. Settlement verifies spendability.");
        }
        #[cfg(target_os = "macos")]
        Action::CashOut { legacy } => {
            let amount = sharing::cash_out(&j, legacy, sharing::clipboard)?;
            println!("Copied {amount} Inference Credits. Redeem once in OakGate, clear the clipboard, then run goose clear402 confirm-cash-out.");
        }
        #[cfg(not(target_os = "macos"))]
        Action::CashOut { .. } => bail!("Clipboard cash-out requires macOS"),
        Action::ConfirmCashOut => {
            sharing::confirm(&j)?;
            println!("Cash-out acknowledged. Local token removed.");
        }
        Action::Balance => {
            let b = load(&j)?;
            println!("{}", format_balance(&b));
            if b.last_source.is_some() {
                println!("Goose adjusted earlier tool context for the last settled turn.");
            }
            if let Some((_, reply)) = b.last.filter(|(_, v)| v.get("charged").is_some()) {
                println!(
                    "Last metered turn used {} credits ({} input, {} output tokens)",
                    reply["charged"],
                    reply["usage"]["prompt_tokens"],
                    reply["usage"]["completion_tokens"]
                );
            }
        }
        Action::Recover => {
            let b = load(&j)?;
            ensure!(
                matches!(b.stage, Stage::Paying(_) | Stage::Refreshing(_)),
                "No payment pending. Use goose clear402 last to review the last reply"
            );
            settle(&j, &Gateway::new()?, b).await?;
            println!(
                "Recovered. Review goose clear402 last and local tool effects before continuing."
            );
        }
        Action::Cancel => {
            cancel(&j, &Gateway::new()?, load(&j)?).await?;
            println!("Cancellation verified. Original balance released.");
        }
        Action::Last => {
            let b = load(&j)?;
            ensure!(
                matches!(b.stage, Stage::Ready | Stage::CashOut),
                "Recovery required"
            );
            let (_, mut answer) = b.last.context("No saved answer")?;
            metered::strip_context(&mut answer["choices"][0]["message"]);
            println!(
                "{}",
                serde_json::to_string_pretty(&answer["choices"][0]["message"])?
            );
        }
    }
    Ok(())
}
