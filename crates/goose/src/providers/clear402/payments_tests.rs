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
        "model": MODEL, "mint": MINT, "unit": UNIT, "keyset": KEYSET,
        "route_id": ROUTE, "price": 1, "paid_stub": false, "preview": false,
        "coding": {"version": 1, "tools": true, "early_reply": false, "stream": false},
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
    assert!(deposit(&j, token(16, "invalid"), 16).is_err());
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
    assert!(buy(&j, &api, first.clone()).await.is_err());
    drop(j);
    let j = open();
    assert!(settle(&j, &api, load(&j).unwrap()).await.is_err());
    let saved = load(&j).unwrap();
    assert!(matches!(saved.stage, Stage::Refreshing(_)));
    assert_eq!(saved.amount, 1);
    assert_eq!(saved.token, token(1, "change"));
    drop(j);
    let j = open();
    let result = settle(&j, &api, load(&j).unwrap()).await.unwrap();
    assert!(result.get("payment").is_none());
    assert_eq!(load(&j).unwrap().token, token(1, "fresh"));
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
    b.stage = Stage::Paying(p);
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
    let p = Gateway::new().unwrap().preflight(body(), 2).await.unwrap();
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
