use anyhow::{anyhow, ensure, Result};
use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use ciborium::Value as Cbor;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(super) const MODEL: &str = "openrouter://mistralai/mistral-small-3.2-24b-instruct";
pub(super) const ROUTE: &str = "inference-mistral";
pub(super) const MINT: &str = "https://brazil-mint.safebox.dev";
pub(super) const UNIT: &str = "cmu-008057f10479383f";
pub(super) const KEYSET: &str =
    "01cce3f368fe30d2557424c024ad6f6d5320f7934129c7d6b914fd9e2e5e3354e7";
pub(super) const REFRESH: &str = "/v1/funding/refresh";
pub(super) const MAX_ALLOWANCE: u64 = 100_000;
pub(super) const MAX_TURN_CHARGE: u64 = 10_000;

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

pub(super) fn hash(input: &str) -> String {
    hex(&Sha256::digest(input.as_bytes()))
}
pub(super) fn retry_key() -> String {
    format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    )
}
pub(super) fn asset(data: &Value, key: &str) -> bool {
    data["mint"] == MINT && data["unit"] == UNIT && data[key] == KEYSET
}
fn invalid() -> anyhow::Error {
    anyhow!("Invalid Clear402 credit or challenge")
}
fn decode(raw: &str, prefix: &str) -> Result<Cbor> {
    ensure!(raw.len() <= 8192, "Clear402 input too large");
    let input = raw.strip_prefix(prefix).ok_or_else(invalid)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(input)
        .or_else(|_| URL_SAFE.decode(input))
        .map_err(|_| invalid())?;
    let mut slice = bytes.as_slice();
    let data =
        ciborium::de::from_reader_with_recursion_limit(&mut slice, 32).map_err(|_| invalid())?;
    ensure!(slice.is_empty(), "Trailing credit data");
    Ok(data)
}
fn field<'a>(data: &'a Cbor, name: &str) -> Result<&'a Cbor> {
    let mut fields = data
        .as_map()
        .ok_or_else(invalid)?
        .iter()
        .filter(|(k, _)| k.as_text() == Some(name));
    let (_, v) = fields.next().ok_or_else(invalid)?;
    ensure!(fields.next().is_none(), "Duplicate credit field");
    Ok(v)
}
fn number(data: &Cbor, name: &str) -> Result<u64> {
    field(data, name)?
        .as_integer()
        .and_then(|v| u64::try_from(v).ok())
        .ok_or_else(invalid)
}
pub(super) fn challenge(data: &str, amount: u64) -> Result<()> {
    let q = decode(data, "creqA")?;
    ensure!(
        q.as_map().is_some_and(|m| m.len() == 3)
            && number(&q, "a")? == amount
            && field(&q, "u")?.as_text() == Some(UNIT)
            && field(&q, "m")?
                .as_array()
                .is_some_and(|v| v.len() == 1 && v[0].as_text() == Some(MINT)),
        "Unexpected Clear402 challenge"
    );
    Ok(())
}
pub(super) fn proofs(token: &str, amount: u64) -> Result<HashSet<String>> {
    ensure!(
        (1..=MAX_ALLOWANCE).contains(&amount),
        "Use a token worth 1 to 100,000 Inference Credits"
    );
    let data = decode(token, "cashuB")?;
    ensure!(
        field(&data, "m")?.as_text() == Some(MINT) && field(&data, "u")?.as_text() == Some(UNIT),
        "Expected Clear Brazil Inference Credits"
    );
    let [group] = field(&data, "t")?
        .as_array()
        .ok_or_else(invalid)?
        .as_slice()
    else {
        return Err(invalid());
    };
    let key = field(group, "i")?.as_bytes().ok_or_else(invalid)?;
    ensure!(key.len() == 33 && hex(key) == KEYSET, "Wrong credit keyset");
    let mut seen = HashSet::new();
    let mut total = 0;
    for note in field(group, "p")?.as_array().ok_or_else(invalid)? {
        let a = number(note, "a")?;
        let s = field(note, "s")?.as_text().ok_or_else(invalid)?;
        let c = field(note, "c")?.as_bytes().ok_or_else(invalid)?;
        ensure!(
            a.is_power_of_two()
                && a <= amount
                && !s.trim().is_empty()
                && s.len() <= 512
                && !s.trim_start().starts_with(['[', '{'])
                && seen.insert(hash(s))
                && c.len() == 33
                && matches!(c[0], 2 | 3)
                && !note
                    .as_map()
                    .unwrap()
                    .iter()
                    .any(|(k, _)| k.as_text() == Some("w")),
            "Invalid or restricted proof"
        );
        total += a;
    }
    ensure!(total == amount, "Credit amount mismatch");
    Ok(seen)
}
