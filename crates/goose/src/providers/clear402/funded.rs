use super::{
    gateway::Gateway,
    journal::{Balance, Journal, Refresh, Stage},
    protocol::*,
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
        model.model_name == MODEL,
        "Select the supported Clear402 Mistral Small model"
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
    body["model"] = json!(MODEL);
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
    let encoded = body.to_string();
    ensure!(
        encoded.chars().count() <= 65536 && encoded.len() < 96 * 1024,
        "Clear402 coding context too large"
    );
    Ok(body)
}

pub(super) fn deposit(j: &Journal, token: String, amount: u64) -> Result<()> {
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
    })
}

pub(super) fn load(j: &Journal) -> Result<Balance> {
    j.load()?
        .context("No allowance. Use goose clear402 fund --amount N with a token on standard input.")
}

pub(super) async fn buy(j: &Journal, api: &Gateway, body: Value) -> Result<Value> {
    let mut b = load(j)?;
    ensure!(
        matches!(b.stage, Stage::Ready),
        "Clear402 payment pending. Use goose clear402 recover"
    );
    ensure!(b.amount > 0, "Inference Credits depleted");
    ensure!(
        !b.last
            .as_ref()
            .is_some_and(|(id, _)| *id == fingerprint(&body)),
        "This turn already settled. Inspect goose clear402 last before continuing"
    );
    proofs(&b.token, b.amount)?;
    let purchase = api.preflight(body, b.amount).await?;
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
        let expected = format!("chatcmpl-{:.32}", hash(&format!("completion:{}", b.token)));
        ensure!(
            response["id"] == expected
                && response["object"] == "chat.completion"
                && response["model"] == MODEL
                && response.get("ticket").is_none(),
            "Mismatched completion"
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
        let answer = json!({"model":MODEL,"choices":choices});
        let id = fingerprint(&p.body);
        if b.amount == 1 {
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
                    && paid["charged"] == 1
                    && paid["change"] == b.amount - 1
                    && paid.get("fee").is_none_or(|f| f == 0),
                "Invalid change receipt"
            );
            let change = paid["change_token"].as_str().context("Missing change")?;
            ensure!(
                old.is_disjoint(&proofs(change, b.amount - 1)?),
                "Overlapping change proofs"
            );
            b.token = change.to_owned();
            b.stage = Stage::Refreshing(Refresh {
                key: retry_key(),
                started: now()?,
            });
        }
        b.last = Some((id, answer));
        b.amount -= 1;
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
        let fresh = result["token"]
            .as_str()
            .context("Missing refreshed token")?;
        ensure!(
            proofs(&b.token, b.amount)?.is_disjoint(&proofs(fresh, b.amount)?),
            "Repeated refresh proofs"
        );
        b.token = fresh.to_owned();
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
    Balance,
    Recover,
    Cancel,
    Last,
}

pub async fn command(action: Action) -> Result<()> {
    use std::io::{IsTerminal, Read};
    let j = Journal::open(matches!(action, Action::Fund(_)))?;
    match action {
        Action::Fund(amount) => {
            ensure!(
                !std::io::stdin().is_terminal(),
                "Pipe a cashuB token on standard input"
            );
            let mut input = String::new();
            std::io::stdin().take(8195).read_to_string(&mut input)?;
            ensure!(input.len() < 8195, "Token too large");
            deposit(&j, input.trim().to_owned(), amount)?;
            println!("Loaded {amount} Inference Credits. Settlement verifies spendability.");
        }
        Action::Balance => {
            let b = load(&j)?;
            let state = match b.stage {
                Stage::Ready => "available",
                Stage::Paying(_) => "reserved for payment",
                Stage::Refreshing(_) => "reserved for change refresh",
            };
            println!("{} Inference Credits {state}", b.amount);
        }
        Action::Recover => {
            let b = load(&j)?;
            ensure!(
                !matches!(b.stage, Stage::Ready),
                "Nothing pending. Use goose clear402 last to review the last reply"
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
            ensure!(matches!(b.stage, Stage::Ready), "Recovery required");
            let (_, answer) = b.last.context("No saved answer")?;
            println!(
                "{}",
                serde_json::to_string_pretty(&answer["choices"][0]["message"])?
            );
        }
    }
    Ok(())
}
