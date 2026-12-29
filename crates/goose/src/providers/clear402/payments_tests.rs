use super::{
    funded::*,
    gateway::Gateway,
    journal::{Journal, Stage},
    protocol::*,
    *,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ciborium::{cbor, Value as Cbor};
use oi_kit_providers::formats::openai;
use rmcp::{
    model::{CallToolResult, ContentBlock},
    object,
};
use serde_json::{json, Value};
use tempfile::tempdir;
use wiremock::{matchers::any, Mock, MockServer, Request, ResponseTemplate};

fn encode(data: Cbor) -> String {
    let mut bytes = vec![];
    ciborium::ser::into_writer(&data, &mut bytes).unwrap();
    URL_SAFE_NO_PAD.encode(bytes)
}
fn token(amount: u64, secret: &str) -> String {
    let id: Vec<u8> = (0..KEYSET.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(KEYSET.get(i..i + 2).unwrap(), 16).unwrap())
        .collect();
    let data = cbor!({
        "m" => MINT, "u" => UNIT, "t" => [{
            "i" => Cbor::Bytes(id),
            "p" => [{"a" => amount, "s" => secret, "c" => Cbor::Bytes(vec![2;33])}]
        }]
    })
    .unwrap();
    format!("cashuB{}", encode(data))
}
fn quote() -> String {
    format!(
        "creqA{}",
        encode(cbor!({"m"=>[MINT],"u"=>UNIT,"a"=>1}).unwrap())
    )
}
fn terms() -> Value {
    json!({
        "provider":"openrouter", "model": MODEL, "mint": MINT, "unit": UNIT, "keyset": KEYSET,
        "route_id": ROUTE, "price": 1, "paid_stub": false, "preview": false,
        "coding": {"max_tokens":4096,"version": 1, "tools": true, "early_reply": false, "stream": false},
        "challenge": quote(), "change": {"quote": "a".repeat(64), "max_tender": 1000}
    })
}

fn tool() -> Tool {
    Tool::new(
        "read_score".to_string(),
        "Read score".to_string(),
        object!({"type":"object","properties":{}}),
    )
}
fn body() -> Value {
    conversation(
        &ModelConfig::new(MODEL),
        "Inspect the game.",
        &[Message::user().with_text("Fix scoring")],
        &[tool()],
    )
    .unwrap()
}
fn reply(t: &str) -> Value {
    let mut r = json!({
        "id": format!("chatcmpl-{:.32}",hash(&format!("completion:{t}"))),
        "object": "chat.completion", "model": MODEL,
        "choices": [{"index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "Remove the duplicate increment."}
        }]
    });
    if t == token(2, "start") {
        r["choices"][0] = json!({
            "index": 0, "finish_reason": "tool_calls",
            "message": {"role": "assistant", "content": null, "tool_calls": [{
                "type": "function", "id": "call_1",
                "function": {"name": "read_score", "arguments": "{}"}
            }]}
        });
        r["settlement"] = json!("settled");
        r["payment"] = json!({
            "mint": MINT, "unit": UNIT, "keyset": KEYSET,
            "charged": 1, "received": 2, "change": 1, "change_token": token(1,"change")
        });
    }
    r
}

fn respond(req: &Request) -> ResponseTemplate {
    let ok = ResponseTemplate::new(200);
    match req.url.path() {
        "/v1/models" if req.url.query().is_none() => {
            ok.set_body_json(json!({"data":[{"id":MODEL,"clear402":[terms()]}]}))
        }
        "/v1/models" => ok.set_body_json(json!({"data":[]})),
        "/api/terms" => ok.set_body_json(terms()),
        "/info" => ok.set_body_json(json!({"funding_credits": [{
            "mint": MINT, "unit": UNIT, "keyset_id": KEYSET,
            "recovery_seconds": 86400, "refresh": REFRESH, "fee": 0, "max_amount": 1000
        }]})),
        "/v1/chat/completions" => match req.headers.get("X-Cashu") {
            None => ResponseTemplate::new(402).insert_header("X-Cashu", quote()),
            Some(t) => ok.set_body_json(reply(t.to_str().unwrap())),
        },
        REFRESH => ok.set_body_json(json!({
            "mint": MINT, "unit": UNIT, "keyset_id": KEYSET,
            "amount": 1, "token": token(1,"fresh")
        })),
        _ => ResponseTemplate::new(404),
    }
}

#[test]
fn clear402_private_journal_and_funding_limits() {
    let dir = tempdir().unwrap();
    let open = |key| Journal::at(dir.path(), |_| Ok([key; 32]));
    let j = open(5).unwrap();
    let t = token(2, "start");
    assert!(open(5).is_err());
    assert!(deposit(&j, t.clone(), 1).is_err());
    assert!(deposit(&j, token(131072, "invalid"), 131072).is_err());
    assert!(deposit(&j, "cashuBbad".into(), 2).is_err());
    deposit(&j, t.clone(), 2).unwrap();
    assert!(deposit(&j, t.clone(), 2).is_err());
    drop(j);
    let file = std::fs::read(dir.path().join("balance.v1")).unwrap();
    assert!(!file.windows(t.len()).any(|w| w == t.as_bytes()));
    assert!(open(6).unwrap().load().is_err());
    assert_eq!(load(&open(5).unwrap()).unwrap().amount, 2);
}

#[tokio::test]
async fn clear402_two_turns_recover_payment_and_refresh() {
    let dir = tempdir().unwrap();
    let open = || Journal::at(dir.path(), |_| Ok([4; 32])).unwrap();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    let mut failures = Vec::new();
    for path in ["/v1/chat/completions", REFRESH] {
        let m = Mock::given(wiremock::matchers::path(path))
            .and(wiremock::matchers::header_exists("Idempotency-Key"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        failures.push(m);
    }
    Mock::given(any())
        .respond_with(respond)
        .mount(&server)
        .await;
    let j = open();
    deposit(&j, token(2, "start"), 2).unwrap();
    let first = body();
    assert_eq!(first["tools"][0]["function"]["name"], "read_score");
    assert!(buy(&j, &api, first.clone()).await.is_err());
    assert!(matches!(load(&j).unwrap().stage, Stage::Paying(_)));
    assert!(sharing::cash_out(&j, false, |_| panic!()).is_err());
    assert!(sharing::confirm(&j).is_err());
    assert_eq!(
        funded::format_balance(&load(&j).unwrap()),
        "2 Inference Credits reserved for payment"
    );
    assert!(buy(&j, &api, first.clone()).await.is_err());
    drop(j);
    let j = open();
    assert!(settle(&j, &api, load(&j).unwrap()).await.is_err());
    let saved = load(&j).unwrap();
    assert!(matches!(saved.stage, Stage::Refreshing(_)));
    assert!(sharing::cash_out(&j, false, |_| panic!()).is_err());
    assert!(sharing::confirm(&j).is_err());
    assert_eq!(saved.amount, 1);
    assert_eq!(saved.token, token(1, "change"));
    assert_eq!(
        funded::format_balance(&load(&j).unwrap()),
        "1 Inference Credit reserved for change refresh"
    );
    drop(j);
    let j = open();
    let result = settle(&j, &api, load(&j).unwrap()).await.unwrap();
    assert!(result.get("payment").is_none());
    assert_eq!(load(&j).unwrap().token, token(1, "fresh"));
    assert_eq!(
        funded::format_balance(&load(&j).unwrap()),
        "1 Inference Credit available"
    );
    assert!(buy(&j, &api, first).await.is_err());
    let assistant = openai::response_to_message(&result).unwrap();
    let messages = [
        Message::user().with_text("Fix scoring"),
        assistant,
        Message::user().with_tool_response(
            "call_1",
            Ok(CallToolResult::success(vec![ContentBlock::text(
                "score++; score++;",
            )])),
        ),
    ];
    let next = conversation(
        &ModelConfig::new(MODEL),
        "Inspect the game.",
        &messages,
        &[tool()],
    )
    .unwrap();
    assert_eq!(next["messages"][3]["tool_call_id"], "call_1");
    let answer = buy(&j, &api, next).await.unwrap();
    assert_eq!(answer["choices"][0]["finish_reason"], "stop");
    assert_eq!(load(&j).unwrap().amount, 0);
    assert_eq!(
        funded::format_balance(&load(&j).unwrap()),
        "0 Inference Credits available"
    );
    assert!(buy(&j, &api, body()).await.is_err());
    let requests = server.received_requests().await.unwrap();
    for req in &requests {
        assert_eq!(
            req.headers.contains_key("X-Clear402-Coding"),
            req.url.path() == "/v1/chat/completions"
        );
    }
    let paid: Vec<_> = requests
        .iter()
        .filter(|r| r.headers.contains_key("Idempotency-Key"))
        .collect();
    assert_eq!(paid.len(), 5);
    for pair in [0, 2] {
        assert_eq!(paid[pair].body, paid[pair + 1].body);
        assert_eq!(
            paid[pair].headers["Idempotency-Key"],
            paid[pair + 1].headers["Idempotency-Key"]
        );
    }
    assert_eq!(paid[0].headers["X-Clear402-Change"], "a".repeat(64));
    assert_eq!(paid[4].headers["X-Cashu"], token(1, "fresh"));
    assert!(!paid[4].headers.contains_key("X-Clear402-Change"));
    assert_ne!(
        paid[0].headers["Idempotency-Key"],
        paid[4].headers["Idempotency-Key"]
    );
}

#[tokio::test]
async fn clear402_no_spend_on_changed_terms_or_challenge() {
    for bad in ["price", "challenge", "model", "keyset", "coding"] {
        let server = MockServer::start().await;
        let mut value = terms();
        value[bad] = json!(42);
        Mock::given(wiremock::matchers::path("/api/terms"))
            .respond_with(ResponseTemplate::new(200).set_body_json(value))
            .mount(&server)
            .await;
        Mock::given(any())
            .respond_with(respond)
            .mount(&server)
            .await;
        let api = Gateway::mock(server.uri());
        assert!(api.preflight(body(), 1).await.is_err());
        assert!(server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| !r.headers.contains_key("X-Cashu")));
    }
    assert!(conversation(&ModelConfig::new("wrong"), "", &[], &[]).is_err());
}

#[tokio::test]
async fn clear402_cancel_requires_bound_receipt() {
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([4; 32])).unwrap();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    Mock::given(wiremock::matchers::path("/v1/payments/cancel"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status":"cancelled","charged":0,"binding":"bad"})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(respond)
        .mount(&server)
        .await;
    let t = token(1, "one");
    deposit(&j, t.clone(), 1).unwrap();
    let mut b = load(&j).unwrap();
    let p = api.preflight(body(), 1).await.unwrap();
    let binding = hash(&format!(
        r#"["cancel-exact-v1", "{}", "{}", "{ROUTE}", "{MINT}", "{UNIT}", "{KEYSET}", 1]"#,
        hash(&p.key),
        hash(&t)
    ));
    // A journal from before discovery has no saved fixed terms.
    let mut legacy = serde_json::to_value(p).unwrap();
    legacy.as_object_mut().unwrap().remove("fixed");
    b.stage = Stage::Paying(serde_json::from_value(legacy).unwrap());
    j.save(&b).unwrap();
    assert!(cancel(&j, &api, b).await.is_err());
    server.reset().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status":"cancelled","charged":0,"binding":binding})),
        )
        .mount(&server)
        .await;
    cancel(&j, &api, load(&j).unwrap()).await.unwrap();
    assert!(matches!(load(&j).unwrap().stage, Stage::Ready));
}

#[tokio::test]
#[ignore = "Explicit network opt-in. Only sends an unpaid example."]
async fn clear402_public_tool_challenge() {
    let mut request = body();
    request["max_tokens"] = json!(16384);
    let p = Gateway::new().unwrap().preflight(request, 2).await.unwrap();
    assert_eq!(p.body["max_tokens"], 4096);
    assert!(p.quote.is_some());
}

#[tokio::test]
async fn clear402_rejects_invalid_change_without_releasing_reservation() {
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([4; 32])).unwrap();
    let t = token(2, "start");
    deposit(&j, t.clone(), 2).unwrap();
    let mut result = reply(&t);
    result["payment"]["change_token"] = json!(token(1, "start"));
    Mock::given(wiremock::matchers::header_exists("X-Cashu"))
        .respond_with(ResponseTemplate::new(200).set_body_json(result))
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(respond)
        .mount(&server)
        .await;
    assert!(buy(&j, &api, body()).await.is_err());
    let locked = load(&j).unwrap();
    assert!(matches!(locked.stage, Stage::Paying(_)));
    assert_eq!(locked.token, t);
    assert!(deposit(&j, token(1, "overwrite"), 1).is_err());
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.url.path() != REFRESH));
}

#[tokio::test]
async fn clear402_expired_refresh_preserves_credit_for_review() {
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([2; 32])).unwrap();
    deposit(&j, token(1, "unrefreshed"), 1).unwrap();
    let mut b = load(&j).unwrap();
    b.stage = Stage::Refreshing(journal::Refresh {
        key: retry_key(),
        started: 1,
    });
    j.save(&b).unwrap();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    assert!(settle(&j, &api, b).await.is_err());
    assert!(cancel(&j, &api, load(&j).unwrap()).await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(matches!(load(&j).unwrap().stage, Stage::Refreshing(_)));
}

#[tokio::test]
async fn clear402_failed_turn_reports_safe_reason_and_preserves_reservation() {
    for (code, reason) in [
        ("coding_timeout", "timed out waiting for coding inference"),
        ("coding_proxy_timeout", "reverse proxy timed out"),
        ("generic_timeout", "outcome is unknown"),
        ("coding_output_limit", "reached its output limit"),
        ("coding_invalid_response", "invalid coding response"),
        ("provider_unavailable", "temporarily unavailable"),
        ("untrusted_private_header", "without a confirmed cause"),
    ] {
        let dir = tempdir().unwrap();
        let j = Journal::at(dir.path(), |_| Ok([5; 32])).unwrap();
        let server = MockServer::start().await;
        let api = Gateway::mock(server.uri());
        Mock::given(wiremock::matchers::header_exists("X-Cashu"))
            .respond_with(
                ResponseTemplate::new(if code.ends_with("_timeout") { 504 } else { 502 })
                    .insert_header("X-Clear402-Failure", code)
                    .set_body_string("private upstream diagnostics"),
            )
            .mount(&server)
            .await;
        Mock::given(any())
            .respond_with(respond)
            .mount(&server)
            .await;
        let token = token(2, "start");
        deposit(&j, token.clone(), 2).unwrap();
        let err = buy(&j, &api, body()).await.unwrap_err().to_string();
        assert!(err.contains(reason) && err.contains("reserved"));
        assert!(!err.contains("private") && !err.contains(&token));
        let saved = load(&j).unwrap();
        assert!(matches!(saved.stage, Stage::Paying(_)));
        assert_eq!(saved.token, token);
        assert_eq!(saved.amount, 2);
        assert_eq!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.headers.contains_key("X-Cashu"))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn clear402_oversized_unpaid_request_keeps_balance_available() {
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([3; 32])).unwrap();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    Mock::given(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(413))
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(respond)
        .mount(&server)
        .await;
    deposit(&j, token(1, "one"), 1).unwrap();
    let err = buy(&j, &api, body()).await.unwrap_err().to_string();
    assert!(err.contains("Unpaid request too large"));
    assert!(matches!(load(&j).unwrap().stage, Stage::Ready));
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| !r.headers.contains_key("X-Cashu")));
}

fn deepseek() -> Value {
    conversation(
        &ModelConfig::new(metered::MODEL),
        "Inspect the game.",
        &[Message::user().with_text("Fix scoring")],
        &[tool()],
    )
    .unwrap()
}

fn offer() -> Value {
    let mut o = json!({"route_id":metered::ROUTE,"model":metered::MODEL,"provider":"numes-btc","mint":MINT,"unit":UNIT,"keyset":KEYSET,"pricing":"metered-v1","denominator":1000000,"input_per_million":1000,"output_per_million":4000,"rounding":"ceil_total","prompt_overhead":256,"max_tender":1000,"output_limit":1024,"coding":{"version":1,"tools":true,"stream":false,"early_reply":false}});
    o["rate_version"] = json!(hash(&metered::wire(&json!([o]))));
    o
}

#[test]
fn clear402_python_binding_and_legacy_journal() {
    let b = json!({"model":metered::MODEL,"messages":[{"role":"user","content":"Café 🦆: a,b"}],"stream":false});
    assert_eq!(
        hash(&metered::wire(&json!([b]))),
        "d544d8891986f182046c725cdef3a1c6fb6e9c6bdb4ecae597d1e6dba9128738"
    );
    let mut p: journal::Purchase =
        serde_json::from_value(json!({"body":b,"key":"key","quote":"quote"})).unwrap();
    assert!(p.metering.is_none());
    p.body["max_charge"] = json!(3);
    assert_eq!(
        metered::completion_id(&p, "token").unwrap(),
        "chatcmpl-9850bf19741950bd1bb5a7d0cc032aa9"
    );
}

fn metered_server(req: &Request) -> ResponseTemplate {
    metered_reply(req, false)
}
fn metered_reply(req: &Request, overcharge: bool) -> ResponseTemplate {
    coding_reply(req, overcharge, false)
}

fn coding_reply(req: &Request, overcharge: bool, experiment: bool) -> ResponseTemplate {
    priced_reply(req, overcharge, experiment.then_some((100000, 400000)))
}

fn priced_reply(req: &Request, overcharge: bool, prices: Option<(u64, u64)>) -> ResponseTemplate {
    priced_reply_with_limit(req, overcharge, prices, 4096)
}

fn priced_reply_with_limit(
    req: &Request,
    overcharge: bool,
    prices: Option<(u64, u64)>,
    output: u64,
) -> ResponseTemplate {
    mock_metered(req, overcharge, prices, output, false)
}
fn mock_metered(
    req: &Request,
    overcharge: bool,
    prices: Option<(u64, u64)>,
    output: u64,
    qwen: bool,
) -> ResponseTemplate {
    mock_pricing(req, overcharge, prices, output, qwen, None)
}

fn mock_pricing(
    req: &Request,
    overcharge: bool,
    prices: Option<(u64, u64)>,
    output: u64,
    qwen: bool,
    cached: Option<u64>,
) -> ResponseTemplate {
    let query = if qwen {
        "route=metered-openrouter-qwen3-coder"
    } else {
        "route=metered-numes-deepseek-1017-coding"
    };
    let experiment = prices.is_some();
    let parity = prices == Some((1000000, 1000000)) || cached.is_some();
    let tender = if parity { 100000 } else { 10000 };
    let change = match cached {
        Some(0) => 99788,
        Some(_) => 99576,
        None if parity => 99105,
        None => 9894,
    };
    let mut rates = offer();
    if let Some((input, output_rate)) = prices {
        rates["input_per_million"] = json!(input);
        rates["output_per_million"] = json!(output_rate);
        rates["max_tender"] = json!(tender);
        if parity {
            rates["max_charge_limit"] = json!(10000);
            rates["output_limit"] = json!(output);
            rates["coding"]["max_tokens"] = json!(output);
            if output == 16384 {
                rates["coding"]["max_chars"] = json!(262144);
                rates["coding"]["max_bytes"] = json!(393216);
                rates["coding"]["sealed_tool_context"] = json!(true);
            }
        }
        if qwen {
            rates["route_id"] = json!(metered::QWEN_ROUTE);
            rates["provider"] = json!("openrouter");
            rates["model"] = json!(metered::QWEN);
            rates["coding"]["sealed_tool_context"] = json!(false);
        }
        if let Some(rate) = cached {
            rates["pricing"] = json!("metered-v2");
            rates["cached_input_per_million"] = json!(rate);
            rates["usage_fields"] = json!([
                "prompt_tokens",
                "completion_tokens",
                "prompt_tokens_details.cached_tokens"
            ]);
        }
        rates.as_object_mut().unwrap().remove("rate_version");
        rates["rate_version"] = json!(hash(&metered::wire(&json!([rates]))));
    }
    let ok = ResponseTemplate::new(200);
    match req.url.path() {
        "/v1/models" if req.url.query().is_none()=>ok.set_body_json(json!({"data":[]})),
        "/v1/models" => {
            assert_eq!(req.url.query(), Some("operation=metered-coding"));
            if qwen {ok.set_body_json(json!({"data":[offer(),rates]}))}else{ok.set_body_json(json!({"data":[rates]}))}
        }
        "/v1/chat/completions" => {
            assert_eq!(
                req.url.query(),
                Some(query)
            );
            assert!(!req.headers.contains_key("X-Clear402-Change"));
            let mut data: Value = req.body_json().unwrap();
            let cap = data
                .as_object_mut()
                .unwrap()
                .remove("max_charge")
                .unwrap()
                .as_u64()
                .unwrap();
            let bound = metered::input_bound(&data).unwrap();
            let mut t = rates;
            let pass = req.headers.get(metered::MODE_HEADER).is_some_and(|v|v==metered::PASS_THROUGH);
            if pass {t["metering_mode"]=json!("pass-through");} else {t["input_bound"] = json!(bound);}
            t["max_charge"] = json!(cap);
            t["request_digest"] = json!(hash(&metered::wire(&json!([data]))));
            let requested = data.get("max_tokens").or_else(|| data.get("max_completion_tokens")).and_then(Value::as_u64).unwrap_or(output);
            let available = if pass {output} else if cached == Some(0) {cap/4} else if parity {(cap-bound).min(output)} else {((cap * (if experiment {10}else{1000}) - bound) / 4).min(1024)};
            t["max_tokens"] = json!(requested.min(available));
            if !req.headers.contains_key("X-Cashu") {
                let expiry = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 300;
                t["expires_at"] = json!(expiry);
                let challenge = format!(
                    "creqA{}",
                    encode(cbor!({"m"=>[MINT],"u"=>UNIT,"a"=>cap}).unwrap())
                );
                return ResponseTemplate::new(402)
                    .insert_header("X-Cashu", challenge)
                    .set_body_json(
                        json!({"terms":t,"quote":format!("{expiry}.{}","a".repeat(64))}),
                    );
            }
            let quote = req.headers["X-Clear402-Metered"].to_str().unwrap();
            t["expires_at"] = json!(quote.split_once('.').unwrap().0.parse::<u64>().unwrap());
            let token_in = req.headers["X-Cashu"].to_str().unwrap();
            let p = journal::Purchase {
                body: req.body_json().unwrap(),
                key: req.headers["Idempotency-Key"].to_str().unwrap().into(),
                quote: Some(quote.into()),
                metering: None,
                fixed: None,
                source_fingerprint: None,
            };
            let first = token_in == token(4, "original");
            let mut r = reply(&token(if first { 2 } else { 1 }, "start"));
            r["model"] = p.body["model"].clone();
            r["settlement"] = json!("settled");
            r["id"] = json!(metered::completion_id(&p, token_in).unwrap());
            r["metering"] = t;
            r["usage"] = json!({"prompt_tokens":401,"completion_tokens":150,"total_tokens":551});
            r["payment"] = json!({"mint":MINT,"unit":UNIT,"keyset":KEYSET,"received":if first{4}else{2},"charged":2,"change":if first{2}else{0}});
            if first {
                r["payment"]["change_token"] = json!(token(2, "new"))
            }
            if experiment{
                r["usage"]=json!({"prompt_tokens":842,"completion_tokens":53,"total_tokens":895});
                if cached.is_some() {
                    r["usage"]["prompt_tokens_details"] = json!({"cached_tokens":700});
                }
                r["payment"]=json!({"mint":MINT,"unit":UNIT,"keyset":KEYSET,"received":tender,"charged":tender-change,"change":change,"change_token":bundle(change,"change")});
            }
            if overcharge {
                r["payment"]["charged"] = json!(3);
                r["payment"]["change"] = json!(1);
                r["payment"]["change_token"] = json!(token(1, "short"));
            }
            ok.set_body_json(r)
        }
        "/info" if experiment=>ok.set_body_json(json!({"funding_credits":[{"mint":MINT,"unit":UNIT,"keyset_id":KEYSET,"recovery_seconds":86400,"refresh":REFRESH,"fee":0,"max_amount":1000,"max_refresh_amount":tender}]})),
        REFRESH if experiment=>ok.set_body_json(json!({"mint":MINT,"unit":UNIT,"keyset_id":KEYSET,"amount":change,"token":bundle(change,"fresh")})),
        REFRESH => ok.set_body_json(
            json!({"mint":MINT,"unit":UNIT,"keyset_id":KEYSET,"amount":2,"token":token(2,"fresh")}),
        ),
        "/v1/payments/cancel" => {
            assert_eq!(
                req.url.query(),
                Some(query)
            );
            let binding = hash(&metered::wire(&json!([
                "cancel-metered-v1",
                hash(req.headers["Idempotency-Key"].to_str().unwrap()),
                hash(req.headers["X-Cashu"].to_str().unwrap()),
                req.headers["X-Clear402-Metered"].to_str().unwrap()
            ])));
            ok.set_body_json(json!({"status":"cancelled","charged":0,"binding":binding}))
        }
        _ => respond(req),
    }
}

#[tokio::test]
async fn clear402_metered_tool_recovery_and_exact_payment() {
    let dir = tempdir().unwrap();
    let open = || Journal::at(dir.path(), |_| Ok([1; 32])).unwrap();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    let j = open();
    deposit(&j, token(4, "original"), 4).unwrap();
    for path in ["/v1/chat/completions", REFRESH] {
        Mock::given(wiremock::matchers::path(path))
            .and(wiremock::matchers::header_exists("Idempotency-Key"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    Mock::given(any())
        .respond_with(metered_server)
        .mount(&server)
        .await;
    assert!(buy_with_cap(&j, &api, deepseek(), None).await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(buy_with_cap(&j, &api, deepseek(), Some(3)).await.is_err());
    assert!(matches!(load(&j).unwrap().stage, Stage::Paying(_)));
    drop(j);
    let j = open();
    assert!(settle(&j, &api, load(&j).unwrap()).await.is_err());
    assert!(matches!(load(&j).unwrap().stage, Stage::Refreshing(_)));
    drop(j);
    let j = open();
    let r = settle(&j, &api, load(&j).unwrap()).await.unwrap();
    assert_eq!(r["charged"], 2);
    assert_eq!(r["usage"]["total_tokens"], 551);
    assert_eq!(load(&j).unwrap().token, token(2, "fresh"));
    assert!(buy_with_cap(&j, &api, deepseek(), Some(4)).await.is_err());
    let assistant = openai::response_to_message(&r).unwrap();
    let messages = [
        Message::user().with_text("Fix scoring"),
        assistant,
        Message::user().with_tool_response(
            "call_1",
            Ok(CallToolResult::success(vec![ContentBlock::text(
                "score++; score++;",
            )])),
        ),
    ];
    let next = conversation(
        &ModelConfig::new(metered::MODEL),
        "Inspect the game.",
        &messages,
        &[tool()],
    )
    .unwrap();
    let answer = buy_with_cap(&j, &api, next, Some(3)).await.unwrap();
    assert_eq!(answer["choices"][0]["finish_reason"], "stop");
    assert_eq!(load(&j).unwrap().amount, 0);
    let requests = server.received_requests().await.unwrap();
    let paid: Vec<_> = requests
        .iter()
        .filter(|r| r.headers.contains_key("X-Cashu"))
        .collect();
    assert_eq!(paid.len(), 3);
    for h in ["X-Clear402-Metered", "Idempotency-Key", "X-Cashu"] {
        assert_eq!(paid[0].headers[h], paid[1].headers[h]);
    }
    assert_eq!(paid[0].body, paid[1].body);
}

#[tokio::test]
async fn clear402_metered_guards_and_cancel() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(metered_server)
        .mount(&server)
        .await;
    let api = Gateway::mock(server.uri());
    let mut bad = offer();
    bad["input_per_million"] = json!(1001);
    assert!(metered::validate_offer(&bad).is_err());
    let mut large = deepseek();
    large["messages"][0]["content"] = json!("x".repeat(8000));
    assert!(api.metered_preflight(large, 7, 10).await.is_err());
    let p = api.metered_preflight(deepseek(), 4, 3).await.unwrap();
    let t = p.metering.as_ref().unwrap();
    let tok = token(4, "original");
    let mut r = api.purchase(&p, &tok).await.unwrap();
    assert_eq!(metered::verify(&p, t, &tok, &r).unwrap(), 2);
    r["usage"]["total_tokens"] = json!(550);
    assert!(metered::verify(&p, t, &tok, &r).is_err());
    r["usage"] = json!({"prompt_tokens":400,"completion_tokens":150,"total_tokens":550});
    assert_eq!(metered::verify(&p, t, &tok, &r).unwrap(), 1);
    r["metering"]["max_charge"] = json!(4);
    assert!(metered::verify(&p, t, &tok, &r).is_err());
    api.cancel(&p, &tok).await.unwrap();
}

#[tokio::test]
#[ignore = "Explicit opt-in for a public unpaid coding quote"]
async fn clear402_public_metered_challenge() {
    let api = Gateway::new().unwrap();
    let mut request = body();
    request["model"] = json!(metered::QWEN);
    request["max_tokens"] = json!(32768);
    let p = api.prepare(request, 100000, Some(10000)).await.unwrap();
    let terms = p.metering.unwrap();
    assert_eq!(terms["max_charge"], 10000);
    assert_eq!(p.body["max_tokens"], terms["output_limit"]);
    assert!(terms["max_tokens"].as_u64().unwrap() <= terms["output_limit"].as_u64().unwrap());
}

#[tokio::test]
async fn clear402_metered_failures_keep_the_original_payment_reserved() {
    for (status, code, header, reason) in [
        (502, "coding_output_limit", None, "reached its output limit"),
        (502, "provider_unavailable", None, "temporarily unavailable"),
        (
            504,
            "coding_timeout",
            None,
            "timed out waiting for coding inference",
        ),
        (
            502,
            "coding_invalid_response",
            None,
            "invalid coding response",
        ),
        (
            502,
            "private_diagnostics",
            None,
            "without a confirmed cause",
        ),
        (502, "coding_timeout", None, "without a confirmed cause"),
        (
            502,
            "coding_output_limit",
            Some("provider_unavailable"),
            "temporarily unavailable",
        ),
    ] {
        let dir = tempdir().unwrap();
        let j = Journal::at(dir.path(), |_| Ok([9; 32])).unwrap();
        let server = MockServer::start().await;
        let api = Gateway::mock(server.uri());
        let original = token(4, "original");
        let mut response = ResponseTemplate::new(status).set_body_json(json!({
            "error": {"code": code, "message": original}
        }));
        response = response
            .insert_header("X-Clear402-Coding-Limit", "16384")
            .insert_header("X-Clear402-Coding-Output", "16383")
            .insert_header("X-Clear402-Coding-Input", "private")
            .insert_header("X-Clear402-Coding-Finish", "length");
        if let Some(value) = header {
            response = response.insert_header("X-Clear402-Failure", value);
        }
        Mock::given(wiremock::matchers::header_exists("X-Cashu"))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(any())
            .respond_with(metered_server)
            .mount(&server)
            .await;
        deposit(&j, original.clone(), 4).unwrap();
        let error = buy_with_cap(&j, &api, deepseek(), Some(3))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason) && error.contains("reserved"));
        if status == 502 {
            assert!(error.contains("Limit 16384, Output 16383, finish length"));
        }
        assert!(!error.contains("private") && !error.contains(&original));
        let saved = load(&j).unwrap();
        assert!(matches!(saved.stage, Stage::Paying(_)));
        assert_eq!(saved.token, original);
        assert_eq!(saved.amount, 4);
    }
}

#[tokio::test]
async fn clear402_metered_overcharge_stays_reserved() {
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([9; 32])).unwrap();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    Mock::given(wiremock::matchers::header_exists("X-Cashu"))
        .respond_with(|req: &Request| metered_reply(req, true))
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(metered_server)
        .mount(&server)
        .await;
    deposit(&j, token(4, "original"), 4).unwrap();
    let error = buy_with_cap(&j, &api, deepseek(), Some(3))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Invalid change receipt"));
    let saved = load(&j).unwrap();
    assert!(matches!(saved.stage, Stage::Paying(_)));
    assert_eq!(saved.amount, 4);
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.url.path() != REFRESH));
}

fn bundle(amount: u64, label: &str) -> String {
    let id: Vec<u8> = (0..KEYSET.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(KEYSET.get(i..i + 2).unwrap(), 16).unwrap())
        .collect();
    let notes: Vec<_> = (0..17)
        .map(|i| 1u64 << i)
        .filter(|n| n & amount != 0)
        .map(|n| cbor!({"a"=>n,"s"=>format!("{label}-{n}"),"c"=>Cbor::Bytes(vec![2;33])}).unwrap())
        .collect();
    format!(
        "cashuB{}",
        encode(
            cbor!({"m"=>MINT,"u"=>UNIT,"t"=>[{"i"=>Cbor::Bytes(id),"p"=>Cbor::Array(notes)}]})
                .unwrap()
        )
    )
}

#[tokio::test]
async fn clear402_large_allowance_and_metered_recovery() {
    let dir = tempdir().unwrap();
    let open = || Journal::at(dir.path(), |_| Ok([7; 32])).unwrap();
    let j = open();
    assert!(deposit(&j, bundle(100001, "over"), 100001).is_err());
    deposit(&j, bundle(10000, "start"), 10000).unwrap();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    Mock::given(wiremock::matchers::header_exists("X-Cashu"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(|req: &Request| coding_reply(req, false, true))
        .mount(&server)
        .await;
    let mut b = deepseek();
    b["messages"][0]["content"] = json!("x".repeat(2500));
    assert!(buy_with_cap(&j, &api, b.clone(), Some(10001))
        .await
        .is_err());
    assert!(buy_with_cap(&j, &api, b.clone(), Some(100)).await.is_err());
    assert!(matches!(load(&j).unwrap().stage, Stage::Ready));
    assert!(buy_with_cap(&j, &api, b, Some(1000)).await.is_err());
    assert!(matches!(load(&j).unwrap().stage, Stage::Paying(_)));
    drop(j);
    let j = open();
    let result = settle(&j, &api, load(&j).unwrap()).await.unwrap();
    assert_eq!(result["charged"], 106);
    let balance = load(&j).unwrap();
    assert_eq!(balance.amount, 9894);
    assert_eq!(balance.token, bundle(9894, "fresh"));
    assert!(matches!(balance.stage, Stage::Ready));
    assert!(api.preflight(body(), 9894).await.is_err());
}

fn history(size: usize) -> Value {
    let mut body = deepseek();
    let messages = body["messages"].as_array_mut().unwrap();
    for (id, result) in [
        ("previous", format!("first{}last", "🍎".repeat(size))),
        ("current", "recent result".to_string()),
    ] {
        messages.push(json!({"role":"assistant","tool_calls":[{"id":id,"type":"function","function":{"name":"read_score","arguments":"{}"}}]}));
        messages.push(json!({"role":"tool", "tool_call_id":id, "content":result}));
    }
    body
}

fn credit_aware_gateway(server: &MockServer) -> Gateway {
    let mut api = Gateway::mock(server.uri());
    api.context_policy = Some("credit-aware".into());
    api
}

#[tokio::test]
async fn clear402_standard_preserves_history_even_when_reply_is_shorter() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(|req: &Request| coding_reply(req, false, true))
        .mount(&server)
        .await;
    let mut api = Gateway::mock(server.uri());
    let original = history(5000);
    let cap = metered::input_bound(&original).unwrap().div_ceil(10) + 200;
    for policy in [None, Some("standard".into())] {
        api.context_policy = policy;
        let p = api
            .metered_preflight(original.clone(), 5441, cap)
            .await
            .unwrap();
        assert_eq!(metered::payload(&p.body).unwrap(), original);
        assert!(p.metering.unwrap()["max_tokens"].as_u64().unwrap() < 1024);
    }
}

#[tokio::test]
async fn clear402_standard_refuses_oversize_without_reserving_or_rewriting() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(|req: &Request| coding_reply(req, false, true))
        .mount(&server)
        .await;
    let mut api = Gateway::mock(server.uri());
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([1; 32])).unwrap();
    deposit(&j, bundle(1791, "start"), 1791).unwrap();
    let err = buy_with_cap(&j, &api, history(5000), Some(2000))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("1791-credit ceiling"));
    api.context_policy = Some("typo".into());
    let err = buy_with_cap(&j, &api, deepseek(), Some(2000))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("GOOSE_CLEAR402_CONTEXT_POLICY"));
    let balance = load(&j).unwrap();
    assert_eq!(balance.amount, 1791);
    assert!(matches!(balance.stage, Stage::Ready));
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.method.as_str() == "GET"));
}

#[tokio::test]
async fn clear402_metered_context_tracks_remaining_credit_and_preserves_recent_results() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(|req: &Request| coding_reply(req, false, true))
        .mount(&server)
        .await;
    let api = credit_aware_gateway(&server);
    let original = history(5000);
    let full = api
        .metered_preflight(original.clone(), 5441, 3000)
        .await
        .unwrap();
    assert_eq!(full.body["messages"], original["messages"]);

    for (balance, ceiling) in [(1864, 3000), (5441, 1864)] {
        let p = api
            .metered_preflight(original.clone(), balance, ceiling)
            .await
            .unwrap();
        assert_eq!(p.body["max_charge"], 1864);
        assert_eq!(p.metering.unwrap()["max_tokens"], 1024);
        let excerpt = p.body["messages"][3]["content"].as_str().unwrap();
        assert!(
            excerpt.starts_with("first")
                && excerpt.ends_with("last")
                && excerpt.contains("omitted")
        );
        let mut expected = original.clone();
        expected["messages"][3]["content"] = json!(excerpt);
        expected["max_charge"] = json!(1864);
        assert_eq!(p.body, expected);
    }
    let mut too_large = original;
    too_large["messages"][5]["content"] = json!("z".repeat(20000));
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([3; 32])).unwrap();
    deposit(&j, bundle(1864, "start"), 1864).unwrap();
    assert!(buy_with_cap(&j, &api, too_large, Some(3000))
        .await
        .unwrap_err()
        .to_string()
        .contains("No payment submitted"));
    let balance = load(&j).unwrap();
    assert_eq!(balance.amount, 1864);
    assert!(matches!(balance.stage, Stage::Ready));
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| !req.headers.contains_key("X-Cashu")));
}

#[tokio::test]
async fn clear402_trimmed_turn_replays_verbatim_and_blocks_duplicate_spending() {
    verify_saved_turn(history(25000), 1000).await;
}

#[tokio::test]
async fn clear402_inspection_summary_replays_verbatim_and_blocks_duplicate_spending() {
    verify_saved_turn(repeated_reads(), 2000).await;
}

async fn verify_saved_turn(original: Value, cap: u64) {
    let dir = tempdir().unwrap();
    let open = || Journal::at(dir.path(), |_| Ok([7; 32])).unwrap();
    let j = open();
    deposit(&j, bundle(10000, "start"), 10000).unwrap();
    let server = MockServer::start().await;
    let api = credit_aware_gateway(&server);
    Mock::given(wiremock::matchers::header_exists("X-Cashu"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(|req: &Request| coding_reply(req, false, true))
        .mount(&server)
        .await;
    assert!(buy_with_cap(&j, &api, original.clone(), Some(cap))
        .await
        .is_err());
    let Stage::Paying(p) = load(&j).unwrap().stage else {
        panic!("Expected saved purchase")
    };
    assert!(p.source_fingerprint.is_some());
    let mut compact = p.body.clone();
    compact.as_object_mut().unwrap().remove("max_charge");
    assert_ne!(compact, original);
    drop(j);
    // Recovery must replay the saved credit-aware request even in standard mode.
    let api = Gateway::mock(server.uri());
    let j = open();
    settle(&j, &api, load(&j).unwrap()).await.unwrap();
    assert_eq!(load(&j).unwrap().amount, 9894);
    for input in [original, compact] {
        let err = buy_with_cap(&j, &api, input, Some(3000)).await.unwrap_err();
        assert!(err.to_string().contains("already settled"));
    }
    let requests = server.received_requests().await.unwrap();
    let paid: Vec<_> = requests
        .iter()
        .filter(|r| r.headers.contains_key("X-Cashu"))
        .collect();
    assert_eq!(paid.len(), 2);
    assert_eq!(paid[0].body, paid[1].body);
    for header in ["Idempotency-Key", "X-Clear402-Metered"] {
        assert_eq!(paid[0].headers[header], paid[1].headers[header]);
    }
}

fn add_step(body: &mut Value, name: &str, args: Value, output: &str) {
    let messages = body["messages"].as_array_mut().unwrap();
    let id = format!("step{}", messages.len());
    messages.push(json!({"role":"assistant","tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}));
    messages.push(json!({"role":"tool","tool_call_id":id,"content":output}));
}

fn repeated_reads() -> Value {
    let mut b = deepseek();
    b["tools"][0]["function"]["name"] = json!("shell");
    b["messages"][0]["content"] = json!("x".repeat(7600));
    for (i, cmd) in [
        "ls -la && wc -l index.html",
        "cat instructions.txt && sed -n '1,120p' index.html",
        "sed -n '120,250p' index.html",
        "sed -n '250,342p' index.html",
        "sed -n '1,60p' index.html",
        "sed -n '60,120p' index.html",
        "sed -n '120,200p' index.html",
        "sed -n '200,250p' index.html",
        "sed -n '100,160p' index.html",
        "sed -n '160,200p' index.html",
        r#"awk 'NR>=120 && NR<=160 {printf "%d: %s\n", NR, $0}' index.html"#,
        r#"awk 'NR>=160 && NR<=200 {printf "%d: %s\n", NR, $0}' index.html"#,
    ]
    .iter()
    .enumerate()
    {
        add_step(
            &mut b,
            "shell",
            json!({"command":format!("cd /game && {cmd}")}),
            &format!("part {i} {} end", "🍎".repeat(600)),
        );
    }
    b
}

#[tokio::test]
async fn clear402_repeated_inspections_fit_the_memory_match_budget() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(|req: &Request| coding_reply(req, false, true))
        .mount(&server)
        .await;
    let api = credit_aware_gateway(&server);
    let original = repeated_reads();
    assert!(metered::input_bound(&original).unwrap() > 20000);
    let p = api
        .metered_preflight(original.clone(), 5313, 2000)
        .await
        .unwrap();
    let t = p.metering.unwrap();
    assert_eq!(t["max_charge"], 2000);
    let m = p.body["messages"].as_array().unwrap();
    let last = m.len() - 1;
    assert_eq!(m[last], original["messages"][last]);
    for (i, item) in m.iter().enumerate() {
        if item["role"] == "tool" {
            assert_eq!(
                item["tool_call_id"],
                original["messages"][i]["tool_call_id"]
            );
        } else {
            assert_eq!(item, &original["messages"][i]);
        }
    }
    let note = m[last - 2]["content"].as_str().unwrap();
    assert!(
        note.contains("10 consecutive reads") && note.contains("1-342") && note.contains("No edit")
    );
    assert!(
        t["max_tokens"].as_u64().unwrap() >= 512,
        "bound={}, output={}",
        t["input_bound"],
        t["max_tokens"]
    );
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| !r.headers.contains_key("X-Cashu")));
}

#[test]
fn clear402_inspection_summary_respects_edits_and_distinct_reads() {
    let mut b = deepseek();
    let output = "unchanged result".repeat(35);
    for cmd in [
        "head -n 100 app.rs",
        "sed -n '100,200p' app.rs",
        "cat other.rs",
        "cat other.rs | sort",
        "cat other.rs",
    ] {
        add_step(&mut b, "developer__shell", json!({"command":cmd}), &output);
    }
    let before = b.clone();
    metered::fit_context(&mut b, &offer(), 100).unwrap();
    assert_eq!(b, before);
    add_step(
        &mut b,
        "edit",
        json!({"path":"other.rs"}),
        "Edited other.rs (20 lines -> 20 lines)",
    );
    add_step(&mut b, "shell", json!({"command":"cat other.rs"}), &output);
    let mut one = b.clone();
    metered::fit_context(&mut one, &offer(), 100).unwrap();
    assert_eq!(one, b);
    add_step(&mut b, "shell", json!({"command":"cat other.rs"}), &output);
    let mut changed = b.clone();
    metered::fit_context(&mut changed, &offer(), 100).unwrap();
    let m = changed["messages"].as_array().unwrap();
    assert_eq!(m.last().unwrap()["content"], output);
    let summary = m[m.len() - 3]["content"].as_str().unwrap();
    assert!(summary.contains("Identical output") && summary.contains("since last user message: 1"));
    add_step(
        &mut b,
        "shell",
        json!({"command":"cat other.rs"}),
        "Command exited with code 1",
    );
    let failed = b.clone();
    metered::fit_context(&mut b, &offer(), 100).unwrap();
    assert_eq!(
        b["messages"].as_array().unwrap().last(),
        failed["messages"].as_array().unwrap().last()
    );
    assert!(b.to_string().contains("Earlier reads may be stale"));
    let mut edited = failed;
    add_step(
        &mut edited,
        "developer__edit",
        json!({"path":"other.rs"}),
        "Edited other.rs (20 lines -> 24 lines)",
    );
    let mut projected = edited.clone();
    metered::fit_context(&mut projected, &offer(), 100).unwrap();
    assert!(projected.to_string().contains("since last user message: 2"));
    assert!(!projected.to_string().contains("No edit in this run"));
    edited["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","content":"New task"}));
    let next = edited.clone();
    metered::fit_context(&mut edited, &offer(), 100).unwrap();
    assert_eq!(edited, next);
}

fn rating_history() -> Value {
    let mut b = deepseek();
    b["messages"][0]["content"] = json!("s".repeat(7300));
    b["messages"][1]["content"] =
        json!("Finish the victory screen\n- Award stars by moves\n- Reset the rating on restart");
    b["tools"][0]["function"]["name"] = json!("shell");
    let mut edit = b["tools"][0].clone();
    edit["function"]["name"] = json!("edit");
    b["tools"].as_array_mut().unwrap().push(edit);
    for i in 0..9 {
        if i == 2 || i == 5 {
            let code = if i == 2 {
                ".star-rating { display: block; }"
            } else {
                "<span id='rating-message'></span>"
            };
            add_step(
                &mut b,
                "edit",
                json!({"path":"index.html","before":"old","after":format!("{}{}"," ".repeat(3200),code)}),
                "Edited index.html (1 lines -> 3 lines)",
            );
        } else {
            add_step(
                &mut b,
                "shell",
                json!({"command":format!("sed -n '1,{}p' index.html; echo ---; grep -n victory index.html",i+5)}),
                &format!("section {i} {}", "x".repeat(2400)),
            );
        }
    }
    b
}

#[tokio::test]
async fn clear402_renewal_restores_room_for_rating_assignment() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(|req: &Request| coding_reply(req, false, true))
        .mount(&server)
        .await;
    let api = credit_aware_gateway(&server);
    let original = rating_history();
    let p = api
        .metered_preflight(original.clone(), 1791, 2000)
        .await
        .unwrap();
    assert_eq!(p.body["max_charge"], 1791);
    assert_eq!(p.metering.unwrap()["max_tokens"], 1024);
    assert_eq!(p.body["tools"], original["tools"]);
    let m = p.body["messages"].as_array().unwrap();
    let old = original["messages"].as_array().unwrap();
    assert_eq!(&m[..2], &old[..2]);
    assert_eq!(&m[m.len() - 2..], &old[old.len() - 2..]);
    assert_eq!(m.len(), 6);
    let note = m[3]["content"].as_str().unwrap();
    for detail in [
        "Goose local handoff",
        "2 confirmed file changes",
        "index.html",
        ".star-rating",
        "rating-message",
        "Reset the rating",
    ] {
        assert!(note.contains(detail), "{note}");
    }
    assert!(!note.contains("section 0"));
    assert_eq!(m[2]["tool_calls"][0]["id"], m[3]["tool_call_id"]);
    let large = api
        .metered_preflight(original.clone(), 10000, 10000)
        .await
        .unwrap();
    assert_eq!(large.body["messages"], original["messages"]);
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| !r.headers.contains_key("X-Cashu")));
}

#[tokio::test]
async fn clear402_renewed_turn_replays_without_rebuilding_the_handoff() {
    verify_saved_turn(rating_history(), 1791).await;
}

#[test]
fn clear402_renewal_keeps_unconfirmed_actions_and_parallel_results() {
    let mut b = rating_history();
    add_step(
        &mut b,
        "edit",
        json!({"path":"other.rs","after":"sensitive"}),
        "The tool call returned the following error: denied",
    );
    add_step(
        &mut b,
        "shell",
        json!({"command":"make deploy"}),
        "unknown outcome",
    );
    let m = b["messages"].as_array_mut().unwrap();
    let start = m.len() - 4;
    m.push(json!({"role":"assistant","tool_calls":[{"id":"a"},{"id":"b"}]}));
    for id in ["b", "a"] {
        m.push(json!({"role":"tool","tool_call_id":id,"content":"latest"}));
    }
    let retained = m[start..].to_vec();
    assert!(renewal::renew(&mut b));
    let m = b["messages"].as_array().unwrap();
    assert!(m.ends_with(&retained));
    assert!(!m[3]["content"].as_str().unwrap().contains("sensitive"));
    assert!(!renewal::renew(&mut b));
}

#[test]
fn clear402_renewal_respects_message_limit_and_unaffordable_instructions() {
    let mut b = deepseek();
    for _ in 0..65 {
        add_step(
            &mut b,
            "shell",
            json!({"command":"grep -n score index.html"}),
            "score",
        );
    }
    metered::fit_context(&mut b, &offer(), 100).unwrap();
    assert_eq!(b["messages"].as_array().unwrap().len(), 6);
    let mut large = deepseek();
    large["messages"][1]["content"] = json!("a".repeat(9000));
    let original = large.clone();
    metered::fit_context(&mut large, &offer(), 7).unwrap();
    assert_eq!(original, large);
    assert!(metered::output_budget(&offer(), 7, metered::input_bound(&large).unwrap()).is_err());
}

#[tokio::test]
async fn clear402_renewal_keeps_unrelated_history_trimmed_and_refuses_tiny_budget() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(|req: &Request| coding_reply(req, false, true))
        .mount(&server)
        .await;
    let api = credit_aware_gateway(&server);
    let mut body = rating_history();
    add_step(
        &mut body,
        "shell",
        json!({"command":"run-tests"}),
        &"test log".repeat(2500),
    );
    add_step(
        &mut body,
        "shell",
        json!({"command":"head -n 3 index.html"}),
        "latest",
    );
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([1; 32])).unwrap();
    deposit(&j, bundle(1791, "start"), 1791).unwrap();
    let error = buy_with_cap(&j, &api, body.clone(), Some(100))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("No payment submitted"));
    let balance = load(&j).unwrap();
    assert_eq!(balance.amount, 1791);
    assert!(matches!(balance.stage, Stage::Ready));
    let p = api.metered_preflight(body, 1791, 2000).await.unwrap();
    let m = p.body["messages"].as_array().unwrap();
    assert!(m.iter().any(renewal::is_handoff));
    assert_eq!(m.last().unwrap()["content"], "latest");
    assert!(p.body.to_string().contains("run-tests"));
    assert!(p.body.to_string().contains("earlier tool output omitted"));
    assert_eq!(p.metering.unwrap()["max_tokens"], 1024);
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| !r.headers.contains_key("X-Cashu")));
}

#[tokio::test]
async fn clear402_one_credit_per_input_and_output_token() {
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([7; 32])).unwrap();
    deposit(&j, bundle(100000, "start"), 100000).unwrap();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    Mock::given(any())
        .respond_with(|req: &Request| priced_reply(req, false, Some((1000000, 1000000))))
        .mount(&server)
        .await;
    api.probe(deepseek()).await.unwrap();
    let offer = api.metered_offer().await.unwrap();
    let full = api
        .metered_preflight(deepseek(), 100000, 10000)
        .await
        .unwrap();
    assert_eq!(full.metering.unwrap()["max_tokens"], 4096);
    for name in ["max_tokens", "max_completion_tokens"] {
        let mut short = deepseek();
        short[name] = json!(600);
        let p = api.metered_preflight(short, 100000, 10000).await.unwrap();
        assert_eq!(p.metering.unwrap()["max_tokens"], 600);
    }
    let mut bad = offer.clone();
    bad["coding"]["max_tokens"] = json!(8192);
    assert!(metered::validate_offer(&bad).is_err());
    assert_eq!(metered::output_budget(&offer, 1563, 1065).unwrap(), 498);
    let mut b = deepseek();
    b["messages"][0]["content"] = json!("x".repeat(1000));
    assert!(buy_with_cap(&j, &api, b.clone(), Some(1000)).await.is_err());
    assert!(matches!(load(&j).unwrap().stage, Stage::Ready));
    for cap in [None, Some(0), Some(10001), Some(100000)] {
        assert!(buy_with_cap(&j, &api, b.clone(), cap).await.is_err());
        assert!(matches!(load(&j).unwrap().stage, Stage::Ready));
    }
    let result = buy_with_cap(&j, &api, b, Some(4000)).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    let paid: Vec<_> = requests
        .iter()
        .filter(|r| r.headers.contains_key("X-Cashu"))
        .collect();
    assert_eq!(paid.len(), 1);
    assert_eq!(paid[0].body_json::<Value>().unwrap()["max_charge"], 4000);
    assert_eq!(result["charged"], 895);
    let balance = load(&j).unwrap();
    assert_eq!(balance.amount, 99105);
    assert_eq!(balance.token, bundle(99105, "fresh"));
}

#[tokio::test]
async fn clear402_pass_through_preserves_large_context_and_replays_saved_mode() {
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([7; 32])).unwrap();
    deposit(&j, bundle(100000, "start"), 100000).unwrap();
    let server = MockServer::start().await;
    let mut api = Gateway::mock(server.uri());
    Mock::given(wiremock::matchers::header_exists("X-Cashu"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(|r: &Request| {
            priced_reply_with_limit(r, false, Some((1000000, 1000000)), 16384)
        })
        .mount(&server)
        .await;
    let mut b = deepseek();
    b["messages"][0]["content"] = json!("x".repeat(12000));
    assert!(buy_with_cap(&j, &api, b.clone(), Some(10000))
        .await
        .is_err());
    api.context_policy = Some("pass-through".into());
    assert!(buy_with_cap(&j, &api, b.clone(), Some(10000))
        .await
        .is_err());
    let Stage::Paying(p) = load(&j).unwrap().stage else {
        panic!("missing reservation")
    };
    let t = p.metering.as_ref().unwrap();
    b["clear402_context"] = json!(true);
    assert_eq!(metered::payload(&p.body).unwrap(), b);
    assert!(t.get("input_bound").is_none());
    assert_eq!(t["max_tokens"], 16384);
    let token = bundle(100000, "start");
    let mut r = json!({"id":metered::completion_id(&p,&token).unwrap(),"metering":t,"model":metered::MODEL,
        "usage":{"prompt_tokens":9800,"completion_tokens":16384,"total_tokens":9800+16384}});
    assert_eq!(metered::verify(&p, t, &token, &r).unwrap(), 10000);
    r["usage"]["total_tokens"] = json!(10000);
    assert!(metered::verify(&p, t, &token, &r).is_err());
    api.context_policy = None;
    let result = settle(&j, &api, load(&j).unwrap()).await.unwrap();
    assert_eq!(result["charged"], 895);
    assert_eq!(load(&j).unwrap().amount, 99105);
    let requests = server.received_requests().await.unwrap();
    let calls: Vec<_> = requests
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .collect();
    assert_eq!(calls.len(), 3);
    for call in calls {
        assert_eq!(call.headers[metered::MODE_HEADER], "pass-through");
        assert_eq!(call.body_json::<Value>().unwrap(), p.body);
    }
}

#[tokio::test]
async fn clear402_long_coding_limits_preserve_ceiling_and_request_overrides() {
    for limit in [8192u64, 16384] {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(move |r: &Request| {
                priced_reply_with_limit(r, false, Some((1000000, 1000000)), limit)
            })
            .mount(&server)
            .await;
        let mut api = Gateway::mock(server.uri());
        let b = deepseek();
        let bound = metered::input_bound(&b).unwrap();
        let p = api
            .metered_preflight(b.clone(), 100000, 10000)
            .await
            .unwrap();
        assert_eq!(p.metering.unwrap()["max_tokens"], limit.min(10000 - bound));
        api.context_policy = Some("pass-through".into());
        let p = api
            .metered_preflight(b.clone(), 100000, 10000)
            .await
            .unwrap();
        let t = p.metering.unwrap();
        assert_eq!(t["max_tokens"], limit);
        assert_eq!(p.body.get("clear402_context").is_some(), limit == 16384);
        assert_eq!(t["max_charge"], 10000);
        for field in ["max_tokens", "max_completion_tokens"] {
            let mut short = b.clone();
            short[field] = json!(512);
            let p = api.metered_preflight(short, 100000, 10000).await.unwrap();
            assert_eq!(p.metering.unwrap()["max_tokens"], 512);
        }
    }
}

#[test]
fn clear402_sealed_tool_context_round_trips_without_entering_arguments() {
    let response = json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","clear402_continuation":"sealed-data","function":{"name":"read_score","arguments":"{}"}}]}}]});
    let assistant = openai::response_to_message(&response).unwrap();
    let messages = [
        Message::user().with_text("Fix scoring"),
        assistant,
        Message::user().with_tool_response(
            "call_1",
            Ok(CallToolResult::success(vec![ContentBlock::text(
                "score++;",
            )])),
        ),
    ];
    for model in [metered::MODEL, MODEL] {
        let next = conversation(
            &ModelConfig::new(model),
            "Inspect the game.",
            &messages,
            &[tool()],
        )
        .unwrap();
        let call = &next["messages"][2]["tool_calls"][0];
        assert_eq!(
            call["clear402_continuation"].as_str(),
            (model == metered::MODEL).then_some("sealed-data")
        );
        assert!(!call["function"].to_string().contains("sealed-data"));
    }
}

#[tokio::test]
async fn clear402_extended_history_requires_advertised_bounds() {
    let server = MockServer::start().await;
    let mut api = Gateway::mock(server.uri());
    api.context_policy = Some("pass-through".into());
    let mut b = deepseek();
    b["messages"][1]["content"] = json!("a".repeat(130000));
    Mock::given(any())
        .respond_with(|r: &Request| {
            priced_reply_with_limit(r, false, Some((1000000, 1000000)), 16384)
        })
        .mount(&server)
        .await;
    let p = api
        .metered_preflight(b.clone(), 100000, 10000)
        .await
        .unwrap();
    assert_eq!(p.body["clear402_context"], true);
    assert_eq!(p.body["max_charge"], 10000);
    b["messages"][1]["content"] = json!("a".repeat(262144));
    assert!(api.metered_preflight(b, 100000, 10000).await.is_err());
    assert_eq!(metered::context_limits(&offer()), (65536, 96 * 1024));
}

#[tokio::test]
async fn clear402_qwen_selects_only_matching_offer_and_recovers_original_route() {
    let server = MockServer::start().await;
    let mut api = Gateway::mock(server.uri());
    api.context_policy = Some("pass-through".into());
    Mock::given(wiremock::matchers::header_exists("X-Cashu"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(|r: &Request| mock_metered(r, false, Some((1000000, 1000000)), 16384, true))
        .mount(&server)
        .await;
    let mut b = conversation(
        &ModelConfig::new(metered::QWEN),
        "Inspect",
        &[Message::user().with_text("Repair")],
        &[tool()],
    )
    .unwrap();
    api.probe(b.clone()).await.unwrap();
    let mut bad = api.offer_for(metered::QWEN_ROUTE).await.unwrap();
    bad["output_per_million"] = json!(400000);
    bad["input_per_million"] = json!(100000);
    bad.as_object_mut().unwrap().remove("rate_version");
    bad["rate_version"] = json!(hash(&metered::wire(&json!([bad]))));
    assert!(metered::validate_offer(&bad).is_err());
    let dir = tempdir().unwrap();
    let j = Journal::at(dir.path(), |_| Ok([7; 32])).unwrap();
    deposit(&j, bundle(100000, "start"), 100000).unwrap();
    b["messages"][0]["content"] = json!("x".repeat(100000));
    assert!(buy_with_cap(&j, &api, b, Some(10000)).await.is_err());
    let Stage::Paying(mut p) = load(&j).unwrap().stage else {
        panic!("Missing reservation")
    };
    assert!(p.body.get("clear402_context").is_none());
    assert_eq!(
        p.metering.as_ref().unwrap()["route_id"],
        metered::QWEN_ROUTE
    );
    p.body["model"] = json!(metered::MODEL);
    assert!(metered::saved_path(&p, false).is_err());
    assert!(metered::saved_path(&p, true).is_err());
    api.context_policy = None;
    let r = settle(&j, &api, load(&j).unwrap()).await.unwrap();
    assert_eq!(r["charged"], 895);
    assert_eq!(load(&j).unwrap().amount, 99105);
    let calls = server.received_requests().await.unwrap();
    let paid: Vec<_> = calls
        .iter()
        .filter(|r| r.headers.contains_key("X-Cashu"))
        .collect();
    assert_eq!(paid.len(), 2);
    assert_eq!(paid[0].body, paid[1].body);
    for r in paid {
        assert_eq!(r.url.query(), Some("route=metered-openrouter-qwen3-coder"));
        assert_eq!(r.headers[metered::MODE_HEADER], "pass-through");
    }
    let mut next = deepseek();
    next["model"] = json!(metered::QWEN);
    let p = api.metered_preflight(next, 99105, 10000).await.unwrap();
    api.cancel(&p, &load(&j).unwrap().token).await.unwrap();
}

#[tokio::test]
async fn clear402_qwen_dynamic_pricing_recovery_and_change() {
    for (mode, input, cached, expected) in [
        ("standard", 0, 0, 212),
        ("credit-aware", 0, 0, 212),
        ("pass-through", 1_000_000, 100_000, 424),
    ] {
        let server = MockServer::start().await;
        let mut api = Gateway::mock(server.uri());
        api.context_policy = Some(mode.into());
        Mock::given(wiremock::matchers::header_exists("X-Cashu"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(any())
            .respond_with(move |r: &Request| {
                mock_pricing(
                    r,
                    false,
                    Some((input, 4_000_000)),
                    16384,
                    true,
                    Some(cached),
                )
            })
            .mount(&server)
            .await;
        let dir = tempdir().unwrap();
        let j = Journal::at(dir.path(), |_| Ok([7; 32])).unwrap();
        deposit(&j, bundle(100000, "start"), 100000).unwrap();
        let mut b = deepseek();
        b["model"] = json!(metered::QWEN);
        // The synthetic provider reports 842 prompt tokens, even on a cache hit.
        b["messages"][0]["content"] = json!("Inspect the game. ".repeat(80));
        b["max_tokens"] = json!(16384);
        assert!(buy_with_cap(&j, &api, b, Some(10000)).await.is_err());
        let Stage::Paying(p) = load(&j).unwrap().stage else {
            panic!("Missing reservation")
        };
        let t = p.metering.as_ref().unwrap();
        assert_eq!(
            t["max_tokens"],
            if mode == "pass-through" { 16384 } else { 2500 }
        );
        let result = settle(&j, &api, load(&j).unwrap()).await.unwrap();
        assert_eq!(result["charged"], expected);
        assert_eq!(load(&j).unwrap().amount, 100000 - expected);
        assert_eq!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.url.path() == "/v1/models" && r.url.query().is_some())
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn clear402_cached_usage_rounding_and_invalid_terms() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(|r: &Request| {
            mock_pricing(
                r,
                false,
                Some((1_000_000, 4_000_000)),
                16384,
                true,
                Some(100_000),
            )
        })
        .mount(&server)
        .await;
    let mut api = Gateway::mock(server.uri());
    api.context_policy = Some("pass-through".into());
    let offer = api.offer_for(metered::QWEN_ROUTE).await.unwrap();
    for (field, invalid) in [
        ("pricing", json!("metered-v3")),
        ("usage_fields", json!([])),
        ("cached_input_per_million", json!(1_000_001)),
        ("cached_input_per_million", Value::Null),
        ("input_per_million", json!(false)),
        ("output_per_million", json!(0)),
        ("output_per_million", json!(1_000_000_000)),
    ] {
        let mut bad = offer.clone();
        bad[field] = invalid;
        bad.as_object_mut().unwrap().remove("rate_version");
        bad["rate_version"] = json!(hash(&metered::wire(&json!([bad]))));
        assert!(metered::validate_offer(&bad).is_err());
    }
    let mut b = deepseek();
    b["model"] = json!(metered::QWEN);
    let p = api.metered_preflight(b, 100000, 10000).await.unwrap();
    let t = p.metering.as_ref().unwrap();
    let tok = bundle(100000, "start");
    let mut r = api.purchase(&p, &tok).await.unwrap();
    for bad in [json!(843), json!(-1), json!(0.5), json!("700"), Value::Null] {
        r["usage"]["prompt_tokens_details"]["cached_tokens"] = bad;
        assert!(metered::verify(&p, t, &tok, &r).is_err());
    }
    r["usage"]["prompt_tokens_details"] = json!({});
    assert!(metered::verify(&p, t, &tok, &r).is_err());
    r["usage"]["prompt_tokens_details"] = json!({"cached_tokens":841});
    assert_eq!(metered::verify(&p, t, &tok, &r).unwrap(), 298);
    r["usage"]["completion_tokens"] = json!(3000);
    r["usage"]["total_tokens"] = json!(3842);
    assert_eq!(metered::verify(&p, t, &tok, &r).unwrap(), 10000);
    r["metering"]["cached_input_per_million"] = json!(0);
    assert!(metered::verify(&p, t, &tok, &r).is_err());
}

#[test]
fn clear402_oakgate_sharing_vectors() {
    // Hashes from Acorn's encoder with all three Base64 padding lengths.
    for (n, expected) in [
        "27cddf79dd00b889865a950badf1921cb41d049d420e31c3912dc15304eaef6e",
        "303f28e2b63bd9d0a7126ea0ad25f7a187a9b400ad743ba77653f32a06f20637",
        "467ee3d411115af095385394839c99dc1e96506d4cd232975d906f8e29bfc43e",
    ]
    .into_iter()
    .enumerate()
    {
        let body = cbor!({"m"=>"https://example.invalid","u"=>UNIT,"t"=>[{
            "i"=>Cbor::Bytes(vec![0;8]),"p"=>[{"a"=>1,"s"=>format!("synthetic{}", "x".repeat(n)),
             "c"=>Cbor::Bytes([vec![2], vec![120;32]].concat())}]
        }]})
        .unwrap();
        let mut bytes = vec![];
        ciborium::ser::into_writer(&body, &mut bytes).unwrap();
        let original = format!(
            "cashuB{}",
            base64::engine::general_purpose::URL_SAFE.encode(bytes)
        );
        let wrapped = sharing::shared(&original).unwrap();
        assert_eq!(hash(&wrapped), expected);
        assert_eq!(
            sharing::standard(&wrapped.to_uppercase()).unwrap(),
            original
        );
        assert!(sharing::standard(&wrapped.replacen('c', "C", 1)).is_err());
        assert!(sharing::standard(wrapped.get(..wrapped.len() - 1).unwrap()).is_err());
        let (_, words, _) = bech32::decode(&wrapped).unwrap();
        let wrong = bech32::encode("cashub", words, bech32::Variant::Bech32).unwrap();
        assert!(sharing::standard(&wrong).is_err());
    }
}

#[tokio::test]
async fn clear402_cash_out_survives_failed_copy_and_blocks_spending() {
    let dir = tempdir().unwrap();
    let open = || Journal::at(dir.path(), |_| Ok([4; 32])).unwrap();
    let j = open();
    let original = bundle(100_000, "test");
    let encoded = sharing::shared(&original).unwrap();
    // A mixed-case prefix can look like legacy cashuB. Full proof validation must reject it.
    assert!(deposit(&j, encoded.replacen('b', "B", 1), 100_000).is_err());
    assert!(j.load().unwrap().is_none());
    assert!(deposit(&j, encoded.clone(), 1).is_err());
    deposit(&j, encoded.clone(), 100_000).unwrap();
    assert_eq!(load(&j).unwrap().token, original);
    assert!(sharing::confirm(&j).is_err());
    assert!(sharing::cash_out(&j, false, |_| anyhow::bail!("clipboard failed")).is_err());
    drop(j);
    let j = open();
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    assert!(buy(&j, &api, body()).await.is_err());
    assert!(cancel(&j, &api, load(&j).unwrap()).await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(deposit(&j, token(1, "next"), 1).is_err());
    assert!(format_balance(&load(&j).unwrap()).contains("0 available"));
    for (legacy, expected) in [(false, encoded), (true, original)] {
        let amount = sharing::cash_out(&j, legacy, |s| {
            assert_eq!(s, expected);
            Ok(())
        })
        .unwrap();
        assert_eq!(amount, 100_000);
    }
    sharing::confirm(&j).unwrap();
    let b = load(&j).unwrap();
    assert!(b.token.is_empty() && b.amount == 0);
    assert!(sharing::cash_out(&j, false, |_| panic!()).is_err());
    deposit(&j, token(1, "next"), 1).unwrap();
    assert!(sharing::confirm(&j).is_err());
}

#[tokio::test]
async fn clear402_discovered_fixed_route_clamps_and_replays_without_catalog() {
    let server = MockServer::start().await;
    let api = Gateway::mock(server.uri());
    let mut t = terms();
    t["model"] = json!("openrouter://example/new-coder");
    t["route_id"] = json!("new-coder");
    t["coding"]["max_tokens"] = json!(3072);
    let mut request = body();
    request["model"] = t["model"].clone();
    request["max_completion_tokens"] = json!(16384);
    Mock::given(any())
        .respond_with(move |r: &Request| match r.url.path() {
            "/v1/models" if r.url.query().is_none() => ResponseTemplate::new(200)
                .set_body_json(json!({"data":[{"id":t["model"],"clear402":[t]}]})),
            "/api/terms" => ResponseTemplate::new(200).set_body_json(t.clone()),
            _ => respond(r),
        })
        .mount(&server)
        .await;
    let p = api.prepare(request, 1, None).await.unwrap();
    assert_eq!(p.body["max_completion_tokens"], 3072);
    server.reset().await;
    Mock::given(any())
        .respond_with(respond)
        .mount(&server)
        .await;
    api.purchase(&p, &token(1, "test")).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.query(), Some("route=new-coder"));
}

#[test]
fn clear402_coding_filters_capabilities_and_binds_new_metered_routes() {
    let mut m = offer();
    m["model"] = json!("openrouter://example/other");
    m["provider"] = json!("openrouter");
    m["route_id"] = json!("another-coder");
    m["input_per_million"] = json!(1000000);
    m["output_per_million"] = json!(1000000);
    m["max_charge_limit"] = json!(5000);
    m["output_limit"] = json!(6144);
    m.as_object_mut().unwrap().remove("rate_version");
    m["rate_version"] = json!(hash(&metered::wire(&json!([m]))));
    let mut text = terms();
    text["coding"]["tools"] = json!(false);
    let f = json!({"data":[{"id":MODEL,"clear402":[text,terms()]}]});
    let offers = discovery::catalog(&f, &json!({"data":[m]})).unwrap();
    assert_eq!(offers.len(), 2);
    assert_eq!(offers[1]["output_limit"], 6144);
    assert!(discovery::catalog(&f, &json!({"data":[m,m]})).is_err());
    m["output_limit"] = json!(8192);
    assert!(metered::validate_offer(&m).is_err());
    let mut bad = terms();
    bad["route_id"] = json!("unsafe&route=other");
    assert!(discovery::route(&bad).is_err());
    assert!(discovery::check_shape(&body(), &json!({"max_tools":0})).is_err());
    let mut short = json!({"max_tokens":120});
    discovery::clamp(&mut short, 4096).unwrap();
    assert_eq!(short["max_tokens"], 120);
}

fn clock_follow_up() -> Value {
    let mut b = json!({
        "model":"qwen3:8b", "stream":false, "max_tokens":2048,
        "tools":[{"type":"function","function":{"name":"write","parameters":{"type":"object","properties":{"content":{"type":"string"}}}}}],
        "messages":[
            {"role":"system","content":""},
            {"role":"user","content":"Create a clock."},
            {"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"write","arguments":json!({"content":"x".repeat(1311)}).to_string()}}]},
            {"role":"tool","tool_call_id":"call_1","content":"Saved index.html"}
        ]
    });
    let padding = 7275 - metered::input_bound(&b).unwrap();
    b["messages"][0]["content"] = json!("a".repeat(padding as usize));
    b
}

#[test]
fn clear402_context_window_preserves_tools_and_respects_smaller_limits() {
    let mut rates = offer();
    rates["output_limit"] = json!(2048);
    rates["pricing"] = json!("metered-v2");
    rates["input_per_million"] = json!(0);
    rates["cached_input_per_million"] = json!(0);
    rates["output_per_million"] = json!(500_000);
    rates["usage_fields"] = json!([
        "prompt_tokens",
        "completion_tokens",
        "prompt_tokens_details.cached_tokens"
    ]);
    let original = clock_follow_up();
    let mut b = original.clone();
    metered::fit_output(&mut b, &rates, 563).unwrap();
    assert_eq!(b, original);
    rates["coding"]["context_tokens"] = json!(8192);
    let bound = metered::fit_output(&mut b, &rates, 563).unwrap();
    assert_eq!(bound, 7274);
    assert_eq!(b["max_tokens"], 918);
    assert_eq!(b["messages"], original["messages"]);
    assert_eq!(b["tools"], original["tools"]);
    assert_eq!(metered::fit_output(&mut b, &rates, 563).unwrap(), bound);

    for field in [None, Some("max_completion_tokens")] {
        let mut b = original.clone();
        b.as_object_mut().unwrap().remove("max_tokens");
        if let Some(name) = field {
            b[name] = json!(2048);
        }
        let bound = metered::fit_output(&mut b, &rates, 563).unwrap();
        assert_eq!(
            bound + b[field.unwrap_or("max_tokens")].as_u64().unwrap(),
            8192
        );
        assert_eq!(b.get("max_tokens").is_some(), field.is_none());
    }
    let mut b = original.clone();
    b["max_tokens"] = json!(80);
    metered::fit_output(&mut b, &rates, 563).unwrap();
    assert_eq!(b["max_tokens"], 80);
    // The existing price ceiling already limits this offer to fewer tokens.
    let mut b = original.clone();
    metered::fit_output(&mut b, &rates, 8).unwrap();
    assert_eq!(b, original);
    rates["coding"]["context_tokens"] = json!(7273);
    let mut single = original.clone();
    assert_eq!(metered::fit_output(&mut single, &rates, 563).unwrap(), 7272);
    assert_eq!(single["max_tokens"], 1);
    for limit in [json!(7272), json!(0), json!("8192"), Value::Null] {
        rates["coding"]["context_tokens"] = limit;
        let err = metered::fit_output(&mut original.clone(), &rates, 563).unwrap_err();
        assert!(err.to_string().contains("No payment submitted"));
    }
}

#[tokio::test]
#[ignore = "Explicit opt-in for an unpaid Boumster clock follow-up quote"]
async fn clear402_public_clock_follow_up() {
    let mut api = Gateway::new().unwrap();
    api.context_policy = Some("standard".into());
    let p = api
        .prepare(clock_follow_up(), 563, Some(1024))
        .await
        .unwrap();
    let t = p.metering.unwrap();
    assert_eq!(t["max_charge"], 563);
    assert_eq!(t["max_tokens"], 918);
    assert_eq!(t["input_bound"], 7274);
    assert_eq!(p.body["max_tokens"], 918);
}
