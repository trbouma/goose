//! OakGate wraps the original V4 bytes and a Base64 padding count in Bech32m.
use super::journal::{Balance, Journal, Stage};
use super::protocol::proofs;
use anyhow::{anyhow, ensure, Context, Result};
use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use bech32::{u5, FromBase32, ToBase32, Variant};

const MAX_STANDARD: usize = 8192;
const MAX_SHARED: usize = 14 + ((MAX_STANDARD - 6) * 6).div_ceil(5);

fn invalid() -> anyhow::Error {
    anyhow!("Invalid Clear402 sharing token")
}

pub(super) fn standard(value: &str) -> Result<String> {
    if value.starts_with("cashuB") && value.len() <= MAX_STANDARD {
        return Ok(value.to_owned());
    }
    ensure!(
        value.is_ascii() && value.len() <= MAX_SHARED,
        "Invalid Clear402 token size"
    );
    let (hrp, words, variant) = bech32::decode(value).map_err(|_| invalid())?;
    ensure!(
        hrp == "cashub" && variant == Variant::Bech32m,
        "Expected cashub1 Bech32m token"
    );
    let (padding, data) = words.split_first().ok_or_else(invalid)?;
    let bytes = Vec::<u8>::from_base32(data).map_err(|_| invalid())?;
    let padded = URL_SAFE.encode(bytes);
    let bare = padded.trim_end_matches('=');
    let count = usize::from(padding.to_u8());
    ensure!(
        count == 0 || count == padded.len() - bare.len(),
        "Invalid token padding"
    );
    let token = format!("cashuB{}", if count == 0 { bare } else { &padded });
    ensure!(token.len() <= MAX_STANDARD, "Clear402 input too large");
    Ok(token)
}

pub(super) fn shared(value: &str) -> Result<String> {
    let data = value.strip_prefix("cashuB").ok_or_else(invalid)?;
    let bare = data.trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD.decode(bare).map_err(|_| invalid())?;
    let padding = u5::try_from_u8((data.len() - bare.len()).try_into()?)?;
    let mut words = vec![padding];
    words.extend(bytes.to_base32());
    let text = bech32::encode("cashub", words, Variant::Bech32m)?;
    ensure!(standard(&text)? == value, "Cannot preserve original token");
    Ok(text)
}

pub(super) fn cash_out(
    j: &Journal,
    legacy: bool,
    copy: impl FnOnce(&str) -> Result<()>,
) -> Result<u64> {
    let mut b = super::funded::load(j)?;
    ensure!(
        matches!(b.stage, Stage::Ready | Stage::CashOut),
        "Resolve the pending payment or refresh before cashing out"
    );
    ensure!(b.amount > 0, "No credits to cash out");
    proofs(&b.token, b.amount)?;
    let text = if legacy {
        b.token.clone()
    } else {
        shared(&b.token)?
    };
    // Reserve before handing out bearer value, including on a partial clipboard write.
    if matches!(b.stage, Stage::Ready) {
        b.stage = Stage::CashOut;
        j.save(&b)?;
    }
    copy(&text).context("Copy failed. Retry goose clear402 cash-out for the same credits")?;
    Ok(b.amount)
}

pub(super) fn confirm(j: &Journal) -> Result<()> {
    let mut b: Balance = super::funded::load(j)?;
    ensure!(matches!(b.stage, Stage::CashOut), "No cash-out pending");
    b.amount = 0;
    b.token.clear();
    b.stage = Stage::Ready;
    j.save(&b)
}

#[cfg(target_os = "macos")]
pub(super) fn clipboard(text: &str) -> Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .context("No clipboard input")?
        .write_all(text.as_bytes());
    let status = child.wait()?;
    written?;
    ensure!(status.success(), "Clipboard unavailable");
    Ok(())
}
