use aes_gcm::{
    aead::{Aead, OsRng},
    AeadCore, Aes256Gcm, KeyInit, Nonce,
};
use anyhow::{anyhow, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Serialize, Deserialize)]
pub(super) struct Purchase {
    pub body: Value,
    pub key: String,
    pub quote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metering: Option<Value>,
    // Absent on older fixed purchases, which always used inference-mistral at one credit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<(String, u64)>,
    // Local duplicate guard only. The quoted body is always replayed verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_fingerprint: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Refresh {
    pub key: String,
    pub started: u64,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Stage {
    Ready,
    CashOut,
    Paying(Box<Purchase>),
    Refreshing(Refresh),
}

#[derive(Serialize, Deserialize)]
pub(super) struct Balance {
    pub token: String,
    pub amount: u64,
    pub stage: Stage,
    pub last: Option<(String, Value)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_source: Option<String>,
}

pub(super) struct Journal {
    _lock: File,
    path: PathBuf,
    cipher: Aes256Gcm,
}

impl Journal {
    pub fn open(create: bool) -> Result<Self> {
        let dir = crate::config::paths::Paths::state_dir().join("clear402");
        Self::at(&dir, |exists| key(create && !exists))
    }

    pub fn at(dir: &Path, get_key: impl FnOnce(bool) -> Result<[u8; 32]>) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("lock"))?;
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| anyhow!("Clear402 balance busy"))?;
        let path = dir.join("balance.v1");
        let cipher = Aes256Gcm::new(&get_key(path.try_exists()?)?.into());
        Ok(Self {
            _lock: lock,
            path,
            cipher,
        })
    }
    pub fn load(&self) -> Result<Option<Balance>> {
        if !self.path.try_exists()? {
            return Ok(None);
        }
        let bytes = fs::read(&self.path)?;
        ensure!(bytes.len() >= 28, "Damaged Clear402 journal");
        let plain = self
            .cipher
            .decrypt(Nonce::from_slice(&bytes[..12]), &bytes[12..])
            .map_err(|_| anyhow!("Cannot unlock Clear402 journal"))?;
        Ok(Some(
            serde_json::from_slice(&plain).map_err(|_| anyhow!("Invalid Clear402 journal"))?,
        ))
    }
    pub fn save(&self, b: &Balance) -> Result<()> {
        let dir = self.path.parent().unwrap();
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let encrypted = self
            .cipher
            .encrypt(&nonce, serde_json::to_vec(b)?.as_slice())
            .map_err(|_| anyhow!("Cannot encrypt Clear402 journal"))?;
        let mut temp = NamedTempFile::new_in(dir)?;
        temp.write_all(&nonce)?;
        temp.write_all(&encrypted)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    }
}

#[cfg(feature = "system-keyring")]
fn key(create: bool) -> Result<[u8; 32]> {
    ensure!(
        std::env::var_os("GOOSE_DISABLE_KEYRING").is_none(),
        "Clear402 requires the system keyring"
    );
    let entry = keyring::Entry::new("goose.clear402", "balance-v1")?;
    match entry.get_secret() {
        Ok(v) => v.try_into().map_err(|_| anyhow!("Invalid Clear402 key")),
        Err(keyring::Error::NoEntry) if create => {
            let k = rand::random::<[u8; 32]>();
            entry.set_secret(&k)?;
            ensure!(entry.get_secret()? == k, "Cannot verify Clear402 key");
            Ok(k)
        }
        _ => anyhow::bail!("Clear402 key unavailable. Unlock the system keyring."),
    }
}
#[cfg(not(feature = "system-keyring"))]
fn key(_: bool) -> Result<[u8; 32]> {
    anyhow::bail!("Funded inference requires a Goose build with system-keyring")
}
