use super::{journal::Purchase, metered, protocol::*};
use anyhow::{anyhow, ensure, Result};
use reqwest::{header::HeaderValue, Client, RequestBuilder};
use serde_json::{json, Value};
use std::time::Duration;

const CODING_TIMEOUT: Duration = Duration::from_secs(270);
const CHAT: &str = "/v1/chat/completions?route=inference-mistral";
const CANCEL: &str = "/v1/payments/cancel?route=inference-mistral";

pub(super) struct Gateway {
    origin: String,
    client: Client,
    pub(super) context_policy: Option<std::ffi::OsString>,
}

fn private(value: &str) -> Result<HeaderValue> {
    let mut v = HeaderValue::from_str(value).map_err(|_| anyhow!("Invalid payment header"))?;
    v.set_sensitive(true);
    Ok(v)
}

fn transport_error(error: reqwest::Error) -> anyhow::Error {
    if error.is_timeout() {
        anyhow!("Goose timed out waiting for Clear402")
    } else {
        anyhow!("Clear402 connection interrupted")
    }
}

fn coding_request(request: RequestBuilder) -> RequestBuilder {
    request
        .header("X-Clear402-Coding", "1")
        .timeout(CODING_TIMEOUT)
}

async fn receive(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await.map_err(transport_error)?;
    if response.status() != 200 {
        // Never display arbitrary gateway messages, which may echo bearer material.
        let status = response.status().as_u16();
        // Only render bounded counters and known finish reasons. Never echo provider text.
        let mut details = Vec::new();
        for field in ["Limit", "Input", "Output"] {
            if let Some(n) = response
                .headers()
                .get(format!("X-Clear402-Coding-{field}"))
                .and_then(|h| h.to_str().ok())
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|v| *v <= 1048576)
            {
                details.push(format!("{field} {n}"));
            }
        }
        if let Some(finish @ ("length" | "stop" | "tool_calls" | "content_filter")) = response
            .headers()
            .get("X-Clear402-Coding-Finish")
            .and_then(|h| h.to_str().ok())
        {
            details.push(format!("finish {finish}"));
        }
        let legacy;
        let failure = if let Some(header) = response.headers().get("X-Clear402-Failure") {
            header.to_str().ok()
        } else if matches!(status, 409 | 502 | 504) {
            // Older metered gateways report the code only in the OpenAI error body.
            legacy = tokio::time::timeout(Duration::from_secs(2), bounded_json(response, 8192))
                .await
                .ok()
                .and_then(Result::ok);
            legacy
                .as_ref()
                .and_then(|body| body["error"]["code"].as_str())
        } else {
            None
        };
        let reason = match (status, failure) {
            (504, Some("coding_timeout")) => "Clear402 timed out waiting for coding inference",
            (504, Some("coding_proxy_timeout")) => "The reverse proxy timed out waiting for Clear402",
            (504, _) => "Gateway timeout. The outcome is unknown",
            (502, Some("coding_output_limit")) => "The model reached its output limit. After verified cancellation, ask for a smaller edit",
            (502, Some("coding_invalid_response")) => "The model returned an incomplete or invalid coding response",
            (502, Some("provider_unavailable")) => "The model provider is temporarily unavailable",
            (409, Some("purchase_cancelled")) => "The gateway reports cancellation. Run goose clear402 cancel to verify it",
            (413, _) => "The request is too large. Reduce conversation history or enabled tools",
            (502, _) => "The gateway failed without a confirmed cause",
            _ => "Request failed",
        };
        if !details.is_empty() && matches!(status, 502 | 504) {
            anyhow::bail!(
                "Clear402 HTTP {status}. {reason}. Coding tokens ({})",
                details.join(", ")
            );
        }
        anyhow::bail!("Clear402 HTTP {status}. {reason}");
    }
    read_json(response).await
}

async fn read_json(response: reqwest::Response) -> Result<Value> {
    bounded_json(response, super::MAX_BYTES).await
}

async fn bounded_json(mut response: reqwest::Response, limit: usize) -> Result<Value> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        ensure!(
            data.len() + chunk.len() <= limit,
            "Oversized Clear402 response"
        );
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| anyhow!("Invalid Clear402 response"))
}

impl Gateway {
    pub fn new() -> Result<Self> {
        Ok(Self {
            origin: "https://compute.safebox.dev".into(),
            context_policy: std::env::var_os("GOOSE_CLEAR402_CONTEXT_POLICY"),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(120))
                .build()?,
        })
    }
    #[cfg(test)]
    pub fn mock(origin: String) -> Self {
        Self {
            origin,
            context_policy: None,
            ..Self::new().unwrap()
        }
    }

    async fn check_refresh(&self, amount: u64) -> Result<()> {
        let info = receive(self.client.get(format!("{}/info", self.origin))).await?;
        ensure!(
            info["funding_credits"]
                .as_array()
                .is_some_and(|a| a.iter().any(|o| asset(o, "keyset_id")
                    && o["fee"] == 0
                    && o.get("max_refresh_amount")
                        .unwrap_or(&o["max_amount"])
                        .as_u64()
                        .unwrap_or(0)
                        >= amount - 1
                    && o["refresh"] == REFRESH
                    && o["recovery_seconds"] == 86400)),
            "Change refresh unavailable"
        );
        Ok(())
    }

    pub async fn metered_offer(&self) -> Result<Value> {
        self.offer_for(metered::ROUTE).await
    }
    pub async fn offer_for(&self, route: &str) -> Result<Value> {
        let catalog = receive(self.client.get(format!(
            "{}/v1/models?operation=metered-coding",
            self.origin
        )))
        .await?;
        let mut offers = catalog["data"]
            .as_array()
            .ok_or_else(|| anyhow!("Invalid coding catalog"))?
            .iter()
            .filter(|o| o["route_id"] == route);
        let offer = offers
            .next()
            .ok_or_else(|| anyhow!("Metered coding unavailable for {route}"))?;
        ensure!(offers.next().is_none(), "Ambiguous coding route");
        metered::validate_offer(offer)?;
        Ok(offer.clone())
    }

    // Unpaid configuration check only. The probe must cover the prompt overhead.
    pub async fn probe_metered(&self, body: Value) -> Result<()> {
        let offer = self.offer_for(metered::route(&body["model"])?).await?;
        let amount = offer["max_tender"].as_u64().unwrap_or_default().min(1000);
        self.quote_metered(offer, body, amount, amount).await?;
        Ok(())
    }

    pub async fn metered_preflight(&self, body: Value, amount: u64, cap: u64) -> Result<Purchase> {
        self.quote_metered(
            self.offer_for(metered::route(&body["model"])?).await?,
            body,
            amount,
            cap,
        )
        .await
    }

    async fn quote_metered(
        &self,
        offer: Value,
        mut body: Value,
        amount: u64,
        cap: u64,
    ) -> Result<Purchase> {
        let (credit_aware,pass) = match self.context_policy.as_deref() {
            None => (false,false),
            Some(v) if v == "standard" => (false,false),
            Some(v) if v == "credit-aware" => (true,false),
            Some(v) if v == metered::PASS_THROUGH => (false,true),
            _ => anyhow::bail!("Set GOOSE_CLEAR402_CONTEXT_POLICY to standard, credit-aware or pass-through. No payment submitted"),
        };
        let (max_chars, max_bytes) = metered::context_limits(&offer);
        if pass && offer["coding"]["sealed_tool_context"] == true && max_chars > 65536 {
            body["clear402_context"] = json!(true);
        } else if let Some(messages) = body["messages"].as_array_mut() {
            for message in messages {
                metered::strip_context(message);
            }
        }
        let cap = cap.min(amount);
        ensure!(
            offer["max_tender"].as_u64().is_some_and(|v| v >= amount),
            "Metered allowance too large"
        );
        if credit_aware {
            metered::fit_context(&mut body, &offer, cap)?;
        } else {
            ensure!(
                body["messages"]
                    .as_array()
                    .is_some_and(|messages| messages.len() <= 128),
                "Too many coding messages. Start a fresh session. No payment submitted"
            );
        }
        let bound = if pass {
            ensure!(
                body["model"] == offer["model"]
                    && body.get("max_charge").is_none()
                    && (1..=MAX_TURN_CHARGE).contains(&cap),
                "Invalid pass-through request"
            );
            None
        } else {
            let n = metered::input_bound(&body)?;
            metered::output_budget(&offer, cap, n)?;
            Some(n)
        };
        if amount > 1 {
            self.check_refresh(amount).await?;
        }
        body["max_charge"] = json!(cap);
        let encoded = body.to_string();
        ensure!(
            encoded.len() < max_bytes && encoded.chars().count() <= max_chars,
            "Metered coding context too large"
        );
        let mut quote = coding_request(self.client.post(format!(
            "{}{}",
            self.origin,
            if body["model"] == metered::QWEN {
                metered::QWEN_CHAT
            } else {
                metered::CHAT
            }
        )));
        if pass {
            quote = quote.header(metered::MODE_HEADER, metered::PASS_THROUGH);
        }
        let response = quote.json(&body).send().await.map_err(transport_error)?;
        ensure!(
            response.status() == 402,
            "Metered quote HTTP {}. No payment submitted",
            response.status().as_u16()
        );
        let mut headers = response.headers().get_all("X-Cashu").iter();
        challenge(
            headers
                .next()
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default(),
            cap,
        )?;
        ensure!(headers.next().is_none(), "Duplicate challenge");
        let q = read_json(response).await?;
        metered::purchase(body, &offer, q, bound, cap)
    }

    pub async fn preflight(&self, body: Value, amount: u64) -> Result<Purchase> {
        let t = receive(
            self.client
                .get(format!("{}/api/terms?route={ROUTE}", self.origin)),
        )
        .await?;
        let coding = &t["coding"];
        ensure!(
            t["route_id"] == ROUTE
                && t["model"] == MODEL
                && t["price"] == 1
                && t["paid_stub"] == false
                && t["preview"] == false
                && asset(&t, "keyset")
                && coding["version"] == 1
                && coding["tools"] == true
                && coding["stream"] == false
                && coding["early_reply"] == false,
            "Clear402 coding offer unavailable or changed"
        );
        let mut check = self
            .client
            .post(format!("{}{CHAT}", self.origin))
            .json(&body);
        let mut quote = None;
        if amount > 1 {
            let q = t["change"]["quote"].as_str().unwrap_or_default();
            ensure!(
                q.len() == 64
                    && q.bytes().all(|c| c.is_ascii_hexdigit())
                    && t["change"]["max_tender"].as_u64().unwrap_or(0) >= amount,
                "Change unavailable for this allowance"
            );
            self.check_refresh(amount).await?;
            check = check.header("X-Clear402-Change", q);
            quote = Some(q.to_owned());
        }
        let response = coding_request(check)
            .send()
            .await
            .map_err(transport_error)
            .map_err(|err| anyhow!("{err} during the unpaid challenge. No credits submitted"))?;
        ensure!(
            response.status() != 504,
            "Clear402 HTTP 504. Unpaid challenge timed out. No credits submitted"
        );
        ensure!(response.status()!=413, "Clear402 HTTP 413. Unpaid request too large. Reduce conversation history or enabled tools");
        ensure!(
            response.status() == 402,
            "Expected unpaid challenge, received HTTP {}",
            response.status().as_u16()
        );
        let mut headers = response.headers().get_all("X-Cashu").iter();
        let q = headers
            .next()
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        ensure!(
            headers.next().is_none() && t["challenge"] == q,
            "Conflicting payment challenge"
        );
        challenge(q, 1)?;
        Ok(Purchase {
            body,
            key: retry_key(),
            quote,
            metering: None,
            source_fingerprint: None,
        })
    }

    fn payment(&self, path: &str, p: &Purchase, token: &str) -> Result<RequestBuilder> {
        let mut request = self
            .client
            .post(format!("{}{path}", self.origin))
            .header("X-Cashu", private(token)?)
            .header("Idempotency-Key", private(&p.key)?);
        // Replay the saved purchase mode even if the process policy changed.
        if matches!(path, metered::CHAT | metered::QWEN_CHAT)
            && p.metering
                .as_ref()
                .is_some_and(|t| t["metering_mode"] == metered::PASS_THROUGH)
        {
            request = request.header(metered::MODE_HEADER, metered::PASS_THROUGH);
        }
        if let Some(q) = &p.quote {
            request = request.header(
                if p.metering.is_some() {
                    "X-Clear402-Metered"
                } else {
                    "X-Clear402-Change"
                },
                private(q)?,
            );
        }
        Ok(request)
    }
    pub async fn purchase(&self, p: &Purchase, token: &str) -> Result<Value> {
        receive(
            coding_request(self.payment(
                if p.metering.is_some() {
                    metered::saved_path(p, false)?
                } else {
                    CHAT
                },
                p,
                token,
            )?)
            .json(&p.body),
        )
        .await
    }
    pub async fn refresh(&self, key: &str, token: &str) -> Result<Value> {
        receive(
            self.client
                .post(format!("{}{REFRESH}", self.origin))
                .header("Idempotency-Key", private(key)?)
                .json(&json!({"token":token})),
        )
        .await
    }
    pub async fn cancel(&self, p: &Purchase, token: &str) -> Result<()> {
        let request = if p.metering.is_some() {
            self.payment(metered::saved_path(p, true)?, p, token)?
        } else {
            self.payment(CANCEL, p, token)?.json(&json!({}))
        };
        let receipt = receive(request).await?;
        let a = hash(&p.key);
        let b = hash(token);
        // Clear402 hashes the Python JSON representation, including separator spaces.
        let binding = match &p.quote {
            Some(q) if p.metering.is_some() => {
                format!(r#"["cancel-metered-v1", "{a}", "{b}", "{q}"]"#)
            }
            Some(q) => format!(r#"["cancel-v1", "{a}", "{b}", "{q}"]"#),
            None => format!(
                r#"["cancel-exact-v1", "{a}", "{b}", "{ROUTE}", "{MINT}", "{UNIT}", "{KEYSET}", 1]"#
            ),
        };
        ensure!(
            receipt["status"] == "cancelled"
                && receipt["charged"] == 0
                && receipt["binding"] == hash(&binding),
            "Unverified cancellation, payment remains reserved"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn clear402_request_timeout_is_coding_only() {
        let server = MockServer::start().await;
        let gateway = Gateway::mock(server.uri());
        let normal = gateway.client.post(server.uri()).build().unwrap();
        assert!(normal.timeout().is_none());
        let coding = coding_request(gateway.client.post(server.uri()))
            .build()
            .unwrap();
        assert_eq!(coding.timeout(), Some(&Duration::from_secs(270)));
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(1)))
            .mount(&server)
            .await;
        let slow =
            coding_request(gateway.client.post(server.uri())).timeout(Duration::from_millis(40));
        let error = receive(slow).await.unwrap_err();
        assert!(error.to_string().contains("Goose timed out"));
    }
}
