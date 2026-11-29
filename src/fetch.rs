//! Getting APKs onto the device: local files, pinned HTTPS downloads, and
//! F-Droid.

use crate::android::{Source, Target};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::Duration;

const MAX_APK: u64 = 1024 * 1024 * 1024;

/// Installs an app from its [`Source`]. A trait so tests can avoid the network.
pub trait Installer {
    fn install(&self, target: &dyn Target, package: &str, source: &Source) -> Result<String>;
}

pub struct NetInstaller {
    agent: ureq::Agent,
    fdroid_repo: String,
}

impl Default for NetInstaller {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FdroidPackage {
    suggested_version_code: u64,
    #[serde(default)]
    packages: Vec<FdroidVersion>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FdroidVersion {
    version_name: String,
    version_code: u64,
}

impl NetInstaller {
    pub fn new() -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .user_agent(concat!("droidstate/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_global(Some(Duration::from_secs(300)))
            .build()
            .into();
        let fdroid_repo = std::env::var("DROIDSTATE_FDROID_REPO")
            .unwrap_or_else(|_| "https://f-droid.org".to_string());
        Self { agent, fdroid_repo }
    }

    fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        if crate::adb::tracing() {
            eprintln!("[net] GET {url}");
        }
        let mut resp = self
            .agent
            .get(url)
            .call()
            .with_context(|| format!("downloading {url}"))?;
        resp.body_mut()
            .with_config()
            .limit(MAX_APK)
            .read_to_vec()
            .with_context(|| format!("downloading {url}"))
    }

    /// Version codes worth trying, best first. Apps that publish one APK per
    /// CPU architecture have several version codes for the same release, and
    /// the "suggested" one may not match this device.
    fn fdroid_candidates(&self, package: &str) -> Result<Vec<u64>> {
        let url = format!("{}/api/v1/packages/{package}", self.fdroid_repo);
        let info: FdroidPackage = match self.agent.get(&url).call() {
            Ok(mut r) => r.body_mut().read_json().context("bad reply from F-Droid")?,
            Err(ureq::Error::StatusCode(404)) => {
                bail!("{package} is not on F-Droid")
            }
            Err(e) => return Err(e).with_context(|| format!("asking F-Droid about {package}")),
        };
        Ok(fdroid_candidates_from(&info))
    }

    /// Is this package on F-Droid? Used by `capture --fdroid`.
    pub fn on_fdroid(&self, package: &str) -> bool {
        self.fdroid_candidates(package).is_ok_and(|c| !c.is_empty())
    }
}

fn fdroid_candidates_from(info: &FdroidPackage) -> Vec<u64> {
    let mut out = vec![info.suggested_version_code];
    if let Some(name) = info
        .packages
        .iter()
        .find(|v| v.version_code == info.suggested_version_code)
        .map(|v| v.version_name.clone())
    {
        let mut same: Vec<u64> = info
            .packages
            .iter()
            .filter(|v| v.version_name == name && v.version_code != info.suggested_version_code)
            .map(|v| v.version_code)
            .collect();
        same.sort_unstable_by(|a, b| b.cmp(a));
        out.extend(same);
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl Installer for NetInstaller {
    fn install(&self, target: &dyn Target, package: &str, source: &Source) -> Result<String> {
        match source {
            Source::Manual => bail!("{package} is marked manual; install it yourself"),
            Source::Apk { path } => {
                let bytes =
                    std::fs::read(path).with_context(|| format!("cannot read APK {path}"))?;
                target.install(&bytes)?;
                Ok(format!("{} KB from {path}", bytes.len() / 1024))
            }
            Source::Url { url, sha256 } => {
                let bytes = self.get_bytes(url)?;
                let got = sha256_hex(&bytes);
                if let Some(want) = sha256
                    && &got != want
                {
                    bail!("SHA-256 mismatch for {url}: expected {want}, got {got}");
                }
                target.install(&bytes)?;
                Ok(format!("{} KB, sha256 {}", bytes.len() / 1024, &got[..12]))
            }
            Source::Fdroid => {
                let candidates = self.fdroid_candidates(package)?;
                let mut last_err = None;
                for code in candidates {
                    let url = format!("{}/repo/{package}_{code}.apk", self.fdroid_repo);
                    let bytes = match self.get_bytes(&url) {
                        Ok(b) => b,
                        Err(e) => {
                            last_err = Some(e);
                            continue;
                        }
                    };
                    match target.install(&bytes) {
                        Ok(()) => {
                            return Ok(format!("F-Droid build {code}, {} KB", bytes.len() / 1024));
                        }
                        // Wrong CPU architecture: try the next build.
                        Err(e) if e.to_string().contains("NO_MATCHING_ABIS") => last_err = Some(e),
                        Err(e) => return Err(e),
                    }
                }
                Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no F-Droid build found")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn abi_split_candidates() {
        let info: FdroidPackage = serde_json::from_str(
            r#"{"packageName":"x","suggestedVersionCode":1042,
                "packages":[{"versionName":"1.0","versionCode":1044},
                            {"versionName":"1.0","versionCode":1042},
                            {"versionName":"1.0","versionCode":1041},
                            {"versionName":"0.9","versionCode":1032}]}"#,
        )
        .unwrap();
        assert_eq!(fdroid_candidates_from(&info), vec![1042, 1044, 1041]);
    }
}
