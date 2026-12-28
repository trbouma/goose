//! Clear402 discovery and explicitly funded coding turns. A model ID can have several per-call offers.
//! Never map those prices into Goose's USD-per-token fields.
mod discovery;
mod funded;
mod gateway;
mod inspections;
mod journal;
mod metered;
#[cfg(test)]
mod payments_tests;
mod protocol;
mod renewal;
mod sharing;

pub use funded::{balance_status, command, Action};

use super::api_client::TlsConfig;
use super::base::{MessageStream, Provider, ProviderDef, ProviderDescriptor, ProviderMetadata};
use crate::config::ExtensionConfig;
use crate::conversation::message::Message;
use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use futures::future::BoxFuture;
use oi_kit_providers::{errors::ProviderError, model::ModelConfig};
use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, time::Duration};

const MODELS: &str = "https://compute.safebox.dev/v1/models";
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct Catalog {
    object: String,
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    clear402: Vec<Rate>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Rate {
    pub model: String,
    pub provider: Option<String>,
    pub route_id: Option<String>,
    pub mint: String,
    pub unit: String,
    pub keyset: String,
    pub friendly_name: Option<String>,
    pub price: u64,
    pub change: Option<Change>,
    pub lightning_sats: Option<u64>,
    #[serde(default)]
    pub paid_stub: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Change {
    pub max_tender: u64,
    pub max_fee: Option<u64>,
}

fn valid_text(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(char::is_control)
}

fn parse(bytes: &[u8]) -> Result<Vec<Rate>> {
    let catalog: Catalog = serde_json::from_slice(bytes).context("Invalid Clear402 catalog")?;
    ensure!(catalog.object == "list", "Expected a Clear402 model list");
    let mut models = HashSet::new();
    let mut rates = Vec::new();
    for model in catalog.data {
        ensure!(
            valid_text(&model.id) && models.insert(model.id.clone()),
            "Invalid or duplicate model ID"
        );
        let mut selectors = HashSet::new();
        for rate in model.clear402 {
            let mint = reqwest::Url::parse(&rate.mint).context("Invalid mint URL")?;
            ensure!(
                rate.model == model.id
                    && rate.price > 0
                    && mint.scheme() == "https"
                    && mint.host().is_some()
                    && mint.username().is_empty()
                    && mint.password().is_none()
                    && mint.fragment().is_none()
                    && mint.query().is_none()
                    && valid_text(&rate.mint)
                    && valid_text(&rate.unit)
                    && !rate.keyset.is_empty()
                    && rate.keyset.bytes().all(|b| b.is_ascii_hexdigit())
                    && [
                        rate.route_id.as_deref(),
                        rate.provider.as_deref(),
                        rate.friendly_name.as_deref()
                    ]
                    .into_iter()
                    .flatten()
                    .all(valid_text)
                    && rate
                        .change
                        .as_ref()
                        .is_none_or(|c| c.max_tender >= rate.price)
                    && rate.lightning_sats != Some(0),
                "Invalid Clear402 offer"
            );
            let selector = match &rate.route_id {
                Some(route) => (Some(route.clone()), None),
                None => (None, Some((rate.mint.clone(), rate.unit.clone()))),
            };
            ensure!(selectors.insert(selector), "Ambiguous Clear402 offer");
            rates.push(rate);
        }
    }
    Ok(rates)
}

async fn fetch(url: &str) -> Result<Vec<Rate>> {
    let mut response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?
        .get(url)
        .send()
        .await?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "Clear402 discovery returned {}",
        response.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= MAX_BYTES - bytes.len(),
            "Clear402 catalog too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    parse(&bytes)
}

/// Fetch public offers without a session, wallet or model invocation.
pub async fn rates() -> Result<Vec<Rate>> {
    fetch(MODELS).await
}

#[cfg(test)]
fn model_ids(rates: Vec<Rate>) -> Vec<String> {
    let mut ids: Vec<_> = rates
        .into_iter()
        .filter(|r| !r.paid_stub)
        .map(|r| r.model)
        .collect();
    ids.dedup(); // parse keeps offers grouped and rejects repeated model entries.
    ids
}

pub(super) async fn check_offer(model: &str) -> Result<()> {
    let body = funded::conversation(
        &ModelConfig::new(model),
        "Answer briefly.",
        &[Message::user().with_text("Hello")],
        &[],
    )?;
    let api = gateway::Gateway::new()?;
    api.probe(body).await
}

pub struct Clear402Provider;

impl ProviderDescriptor for Clear402Provider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            "clear402",
            "Clear402",
            "Discover offers with goose clear402-rates. Prepaid inference requires explicit spending opt-in.",
            "https://trbouma.github.io/clear402/api-reference/models/",
            vec![],
        )
    }
}

impl ProviderDef for Clear402Provider {
    type Provider = Self;

    fn from_env(_: Vec<ExtensionConfig>, _: Option<TlsConfig>) -> BoxFuture<'static, Result<Self>> {
        Box::pin(async { Ok(Self) })
    }
}

#[async_trait]
impl Provider for Clear402Provider {
    fn get_name(&self) -> &str {
        "clear402"
    }

    fn skip_canonical_filtering(&self) -> bool {
        true
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        async { gateway::Gateway::new()?.models().await }
            .await
            .map(|offers| {
                offers
                    .into_iter()
                    .filter_map(|o| o["model"].as_str().map(str::to_owned))
                    .collect()
            })
            .map_err(|e| ProviderError::RequestFailed(e.to_string()))
    }

    async fn stream(
        &self,
        model: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        use oi_kit_providers::formats::openai;
        if std::env::var("GOOSE_CLEAR402_SPEND").as_deref() != Ok("1") {
            return Err(ProviderError::UsageError(
                "Clear402 spending disabled. Use goose clear402-rates for discovery.".into(),
            ));
        }
        let purchase = async {
            let body = funded::conversation(model, system, messages, tools)?;
            let store = journal::Journal::open(false)?;
            funded::buy(&store, &gateway::Gateway::new()?, body).await
        }
        .await
        .map_err(|e| {
            ProviderError::UsageError(format!(
                "{e}. Check goose clear402 balance before retrying."
            ))
        })?;
        let message = openai::response_to_message(&purchase).map_err(|_| {
            ProviderError::UsageError(
                "Payment saved. Review goose clear402 last before continuing.".into(),
            )
        })?;
        let usage =
            super::base::ProviderUsage::new(model.model_name.clone(), openai::get_usage(&purchase));
        Ok(super::base::stream_from_single_message(message, usage))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, ResponseTemplate,
    };

    fn catalog() -> Value {
        let offer = json!({
            "model":"openrouter://demo", "price":1, "unit":"cmu-example",
            "mint":"https://mint.example", "keyset":"01ab",
            "friendly_name":"Inference Credits", "provider":"openrouter",
            "change":{"max_tender":1000,"quote":"unused"}
        });
        let mut second = offer.clone();
        second["price"] = json!(2);
        second["route_id"] = json!("alternative");
        json!({"object":"list","data":[{"id":"openrouter://demo", "clear402":[offer,second]}]})
    }

    #[tokio::test]
    async fn clear402_get_only_with_multiple_rates_per_model() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(catalog()))
            .expect(1)
            .mount(&server)
            .await;
        let result = fetch(&format!("{}/v1/models", server.uri())).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].body.is_empty());
        for key in ["authorization", "x-cashu", "cookie", "idempotency-key"] {
            assert!(!requests[0].headers.contains_key(key));
        }
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].change.as_ref().unwrap().max_tender, 1000);
        assert_eq!(result[1].price, 2);
        assert!(!serde_json::to_string(&result).unwrap().contains("unused"));
        assert_eq!(model_ids(result), vec!["openrouter://demo"]);
    }

    #[tokio::test]
    async fn clear402_refuses_redirects() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", "/other"))
            .mount(&server)
            .await;
        assert!(fetch(&format!("{}/v1/models", server.uri())).await.is_err());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[test]
    fn clear402_rejects_invalid_or_ambiguous_rates() {
        for (key, value) in [
            ("model", json!("other")),
            ("price", json!(0)),
            ("price", json!(-1)),
            ("route_id", Value::Null),
            ("mint", json!("http://mint.example")),
            ("keyset", json!("")),
            ("friendly_name", json!("bad\nlabel")),
            ("change", json!({"max_tender":1})),
        ] {
            let mut body = catalog();
            body["data"][0]["clear402"][1][key] = value;
            assert!(parse(&serde_json::to_vec(&body).unwrap()).is_err(), "{key}");
        }
    }

    #[tokio::test]
    async fn clear402_provider_is_keyless_and_blocks_generation() {
        let metadata = Clear402Provider::metadata();
        assert!(metadata.config_keys.is_empty());
        let provider = Clear402Provider::from_env(vec![], None).await.unwrap();
        assert_eq!(metadata.name, provider.get_name());
        let answer = provider
            .stream(&ModelConfig::new("demo"), "", &[], &[])
            .await;
        assert!(matches!(answer, Err(ProviderError::UsageError(_))));
    }
}
