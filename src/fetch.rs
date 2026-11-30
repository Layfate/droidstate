//! Getting APKs onto the device: local files (single or split), pinned HTTPS
//! downloads, and F-Droid.
//!
//! Every APK is inspected *before* it is installed: package name, SDK range,
//! CPU architecture, required hardware and, when pinned, the signing
//! certificate. Nothing reaches the device unless all of that checks out.

use crate::android::{DeviceInfo, Source, Target};
use crate::apk::{self, ApkInfo, DeviceCaps, Problem};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const MAX_APK: u64 = 1024 * 1024 * 1024;

/// What an install did.
#[derive(Debug, Clone)]
pub struct Installed {
    pub summary: String,
    /// SHA-256 of the signing certificate, for pinning.
    pub signer: Option<String>,
    /// Whether the profile pinned (and we checked) the signer.
    pub pinned: bool,
}

/// Installs an app from its [`Source`]. A trait so tests can avoid the network.
pub trait Installer {
    fn install(
        &self,
        target: &dyn Target,
        package: &str,
        source: &Source,
        cert: Option<&str>,
    ) -> Result<Installed>;
}

/// Run [`apk::check`] for a device. With `force`, problems that Android
/// itself tolerates (missing optional hardware) are dropped.
pub fn problems_for(
    infos: &[ApkInfo],
    package: &str,
    cert: Option<&str>,
    device: &DeviceInfo,
    features: Option<&BTreeSet<String>>,
    force: bool,
) -> Vec<Problem> {
    let caps = DeviceCaps {
        sdk: device.sdk,
        abis: &device.abis,
        features,
    };
    apk::check(infos, package, cert, &caps)
        .into_iter()
        .filter(|p| !(force && p.overridable()))
        .collect()
}

fn describe(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(Problem::message)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Inspect APK bytes and check them against the device; returns the parsed
/// APKs, or an error naming every problem.
pub fn preflight(
    target: &dyn Target,
    package: &str,
    apks: &[Vec<u8>],
    cert: Option<&str>,
    force: bool,
) -> Result<std::result::Result<Vec<ApkInfo>, Vec<Problem>>> {
    let infos: Vec<ApkInfo> = apks
        .iter()
        .map(|b| apk::inspect(b))
        .collect::<Result<_>>()?;
    let device = target.info()?;
    let features = if infos.iter().any(|i| !i.required_features.is_empty()) {
        Some(target.features()?)
    } else {
        None
    };
    let problems = problems_for(&infos, package, cert, &device, features.as_ref(), force);
    Ok(if problems.is_empty() {
        Ok(infos)
    } else {
        Err(problems)
    })
}

/// Expand APK paths: a folder means every `*.apk` inside it.
pub fn local_apk_files(paths: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            let mut found: Vec<String> = std::fs::read_dir(path)
                .with_context(|| format!("cannot read folder {p}"))?
                .flatten()
                .map(|e| e.path())
                .filter(|f| f.extension().is_some_and(|x| x.eq_ignore_ascii_case("apk")))
                .map(|f| f.display().to_string())
                .collect();
            found.sort();
            if found.is_empty() {
                bail!("folder {p} contains no .apk files");
            }
            out.extend(found);
        } else {
            out.push(p.clone());
        }
    }
    Ok(out)
}

fn read_local(paths: &[String]) -> Result<Vec<Vec<u8>>> {
    local_apk_files(paths)?
        .iter()
        .map(|p| std::fs::read(p).with_context(|| format!("cannot read APK {p}")))
        .collect()
}

/// Verify, then install. Returns what happened.
fn verify_and_install(
    target: &dyn Target,
    package: &str,
    apks: &[Vec<u8>],
    cert: Option<&str>,
    force: bool,
    origin: &str,
) -> Result<std::result::Result<Installed, Vec<Problem>>> {
    let infos = match preflight(target, package, apks, cert, force)? {
        Ok(i) => i,
        Err(problems) => return Ok(Err(problems)),
    };
    target.install(apks)?;
    let kb: usize = apks.iter().map(Vec::len).sum::<usize>() / 1024;
    let base = infos
        .iter()
        .find(|i| i.split.is_none())
        .unwrap_or(&infos[0]);
    let version = base
        .version_name
        .clone()
        .or(base.version_code.map(|c| c.to_string()))
        .unwrap_or_else(|| "?".into());
    let splits = if apks.len() > 1 {
        format!(" + {} split(s)", apks.len() - 1)
    } else {
        String::new()
    };
    Ok(Ok(Installed {
        summary: format!("{version}{splits} from {origin}, {kb} KB"),
        signer: base.primary_signer().map(str::to_string),
        pinned: cert.is_some(),
    }))
}

pub struct NetInstaller {
    agent: ureq::Agent,
    fdroid_repo: String,
    force: bool,
    /// A download that sends nothing for this long is abandoned and retried.
    stall: Duration,
    /// No progress line (several devices are installing at once).
    quiet: bool,
    /// Downloads kept for the rest of the run, so applying to several
    /// devices fetches each APK once. Capped at [`CACHE_LIMIT`] bytes.
    cache: std::sync::Mutex<std::collections::HashMap<String, Slot>>,
}

const CACHE_LIMIT: usize = 1024 * 1024 * 1024;

/// One URL's cache entry. Its lock is held for the whole download, so
/// devices asking for the same APK at once wait for one download instead
/// of each starting their own.
type Slot = std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<Vec<u8>>>>>;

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
            // Mirrors can be slow; progress is shown, so allow a long download
            // rather than failing a large APK on a slow link.
            .timeout_recv_body(Some(Duration::from_secs(30 * 60)))
            .build()
            .into();
        let fdroid_repo = std::env::var("DROIDSTATE_FDROID_REPO")
            .unwrap_or_else(|_| "https://f-droid.org".to_string());
        Self {
            agent,
            fdroid_repo,
            force: false,
            stall: Duration::from_secs(60),
            quiet: false,
            cache: Default::default(),
        }
    }

    /// Don't draw download progress.
    pub fn quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        self
    }

    /// Install even when an APK requires hardware the device lacks.
    pub fn force(mut self, force: bool) -> Self {
        self.force = force;
        self
    }

    fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let slot = self
            .cache
            .lock()
            .unwrap()
            .entry(url.to_string())
            .or_default()
            .clone();
        let mut entry = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = entry.as_ref() {
            return Ok(hit.to_vec());
        }
        if self.quiet {
            // No progress bar while several devices work at once, but say
            // what is being waited for.
            eprintln!(
                "    ↓ downloading {}",
                url.rsplit('/').next().unwrap_or(url)
            );
        }
        let bytes = with_retry(|| self.get_bytes_once(url))?;
        let used: usize = self
            .cache
            .lock()
            .unwrap()
            .values()
            .filter_map(|s| s.try_lock().ok()?.as_ref().map(|b| b.len()))
            .sum();
        if used + bytes.len() <= CACHE_LIMIT {
            *entry = Some(std::sync::Arc::new(bytes.clone()));
        }
        Ok(bytes)
    }

    fn get_bytes_once(&self, url: &str) -> Result<Vec<u8>> {
        if crate::adb::tracing() {
            eprintln!("[net] GET {url}");
        }
        let mut resp = self
            .agent
            .get(url)
            .call()
            .with_context(|| format!("downloading {url}"))?;
        let total: Option<u64> = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        if total.is_some_and(|t| t > MAX_APK) {
            bail!("{url} is larger than {} MB", MAX_APK / 1024 / 1024);
        }
        // Read on a helper thread so a connection that stops sending data
        // fails after `stall` instead of hanging until the 30-minute deadline;
        // with_retry then starts a fresh download. A stalled helper thread
        // is left behind and ends when its socket times out or we exit.
        let (tx, rx) = std::sync::mpsc::sync_channel::<std::io::Result<Vec<u8>>>(8);
        std::thread::spawn(move || {
            let mut reader = resp.body_mut().with_config().limit(MAX_APK).reader();
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                let r = reader.read(&mut chunk).map(|n| chunk[..n].to_vec());
                let end = !matches!(&r, Ok(c) if !c.is_empty());
                if tx.send(r).is_err() || end {
                    break;
                }
            }
        });
        let name = url.rsplit('/').next().unwrap_or(url);
        let show = !self.quiet && std::io::stderr().is_terminal() && !crate::adb::tracing();
        let mut buf = Vec::with_capacity(total.unwrap_or(1 << 20) as usize);
        let mut last = Instant::now();
        loop {
            let data = match rx.recv_timeout(self.stall) {
                Ok(r) => r.with_context(|| format!("downloading {url}"))?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => bail!(
                    "download of {url} stalled: no data for {:.0} s ({} bytes received)",
                    self.stall.as_secs_f32(),
                    buf.len()
                ),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("download of {url} ended unexpectedly")
                }
            };
            if data.is_empty() {
                break;
            }
            buf.extend_from_slice(&data);
            if show && last.elapsed() > Duration::from_millis(250) {
                last = Instant::now();
                let mb = |b: u64| b as f64 / 1_048_576.0;
                let line = match total {
                    Some(t) => format!(
                        "    ↓ {name}  {:.1} / {:.1} MB",
                        mb(buf.len() as u64),
                        mb(t)
                    ),
                    None => format!("    ↓ {name}  {:.1} MB", mb(buf.len() as u64)),
                };
                let mut err = std::io::stderr();
                let _ = write!(err, "\r{line:<72}");
                let _ = err.flush();
            }
        }
        if show {
            let _ = write!(std::io::stderr(), "\r{:<72}\r", "");
        }
        if let Some(t) = total
            && buf.len() as u64 != t
        {
            bail!(
                "download of {url} was cut short ({} of {t} bytes)",
                buf.len()
            );
        }
        Ok(buf)
    }

    /// Version codes worth trying, best first. Apps that publish one APK per
    /// CPU architecture have several version codes for the same release, and
    /// the "suggested" one may not match this device.
    fn fdroid_candidates(&self, package: &str) -> Result<Vec<u64>> {
        let url = format!("{}/api/v1/packages/{package}", self.fdroid_repo);
        let info: FdroidPackage = with_retry(|| match self.agent.get(&url).call() {
            Ok(mut r) => r
                .body_mut()
                .read_json()
                .with_context(|| format!("asking F-Droid about {package}")),
            Err(ureq::Error::StatusCode(404)) => {
                Err(ureq::Error::StatusCode(404)).context(format!("{package} is not on F-Droid"))
            }
            Err(e) => Err(e).with_context(|| format!("asking F-Droid about {package}")),
        })?;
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

/// Network errors worth retrying: anything but an HTTP 4xx answer.
fn transient(e: &anyhow::Error) -> bool {
    !e.chain().any(|c| {
        matches!(
            c.downcast_ref::<ureq::Error>(),
            Some(ureq::Error::StatusCode(400..=499))
        )
    })
}

/// Try up to three times, backing off 2 s then 6 s, so one dropped
/// connection to a busy mirror doesn't fail the whole install.
fn with_retry<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let mut wait = Duration::from_secs(2);
    let mut attempt = 1;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if attempt < 3 && transient(&e) => {
                if crate::adb::tracing() {
                    eprintln!("[net] attempt {attempt} failed: {e:#}; retrying in {wait:?}");
                }
                std::thread::sleep(wait);
                wait *= 3;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl Installer for NetInstaller {
    fn install(
        &self,
        target: &dyn Target,
        package: &str,
        source: &Source,
        cert: Option<&str>,
    ) -> Result<Installed> {
        let done = |r: std::result::Result<Installed, Vec<Problem>>| {
            r.map_err(|p| anyhow!("refusing to install {package}: {}", describe(&p)))
        };
        match source {
            Source::Manual => bail!("{package} is marked manual; install it yourself"),
            Source::Apk { paths } => {
                let apks = read_local(paths)?;
                done(verify_and_install(
                    target,
                    package,
                    &apks,
                    cert,
                    self.force,
                    "local file",
                )?)
            }
            Source::Url { url, sha256 } => {
                let bytes = self.get_bytes(url)?;
                let got = sha256_hex(&bytes);
                if let Some(want) = sha256
                    && &got != want
                {
                    bail!("SHA-256 mismatch for {url}: expected {want}, got {got}");
                }
                let host = url.split('/').nth(2).unwrap_or(url);
                done(verify_and_install(
                    target,
                    package,
                    &[bytes],
                    cert,
                    self.force,
                    host,
                )?)
            }
            Source::Fdroid => {
                let candidates = self.fdroid_candidates(package)?;
                let mut last_err = None;
                // Only say "doesn't fit" when every build was the wrong CPU.
                let mut only_abi = true;
                for code in candidates {
                    let url = format!("{}/repo/{package}_{code}.apk", self.fdroid_repo);
                    let bytes = match self.get_bytes(&url) {
                        Ok(b) => b,
                        Err(e) => {
                            last_err = Some(e);
                            only_abi = false;
                            continue;
                        }
                    };
                    let origin = format!("F-Droid (build {code})");
                    match verify_and_install(target, package, &[bytes], cert, self.force, &origin) {
                        Ok(Ok(installed)) => return Ok(installed),
                        // Built for another CPU: try the next build, nothing installed.
                        Ok(Err(p)) if p.iter().all(|x| matches!(x, Problem::Abi(_))) => {
                            last_err = Some(anyhow!("{}", describe(&p)));
                        }
                        Ok(Err(p)) => bail!("refusing to install {package}: {}", describe(&p)),
                        Err(e) if e.to_string().contains("NO_MATCHING_ABIS") => last_err = Some(e),
                        Err(e) => return Err(e),
                    }
                }
                let err = last_err.unwrap_or_else(|| anyhow!("no F-Droid build found"));
                if only_abi {
                    Err(err).context(format!("no F-Droid build of {package} fits this device"))
                } else {
                    Err(err)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An HTTP server that announces 64 KB and then, for `/stall`, sends
    /// 1 KB and goes quiet with the connection open.
    fn serve() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::spawn(move || {
                    let mut req = [0u8; 1024];
                    let n = conn.read(&mut req).unwrap_or(0);
                    let stall = String::from_utf8_lossy(&req[..n]).starts_with("GET /stall");
                    let body = vec![7u8; 64 * 1024];
                    let _ = write!(
                        conn,
                        "HTTP/1.1 200 OK
Content-Length: {}
Connection: close

",
                        body.len()
                    );
                    if stall {
                        let _ = conn.write_all(&body[..1024]);
                        let _ = conn.flush();
                        std::thread::sleep(Duration::from_secs(10));
                    } else {
                        let _ = conn.write_all(&body);
                    }
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    #[test]
    fn stalled_downloads_fail_fast() {
        let (base, _) = serve();
        let mut net = NetInstaller::new();
        net.stall = Duration::from_millis(500);
        assert_eq!(
            net.get_bytes_once(&format!("{base}/ok")).unwrap().len(),
            64 * 1024
        );
        let started = Instant::now();
        let err = net.get_bytes_once(&format!("{base}/stall")).unwrap_err();
        assert!(format!("{err:#}").contains("stalled"), "{err:#}");
        assert!(transient(&err));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn devices_share_one_download() {
        let (base, hits) = serve();
        let net = NetInstaller::new().quiet(true);
        let url = format!("{base}/app.apk");
        let got = crate::android::parallel_map(&[0, 1, 2, 3], 4, |_| net.get_bytes(&url).unwrap());
        assert!(got.iter().all(|b| b.len() == 64 * 1024));
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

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

    #[test]
    fn retries_only_transient_errors() {
        let mut calls = 0;
        let r: Result<u8> = with_retry(|| {
            calls += 1;
            Err(ureq::Error::StatusCode(404)).context("not there")
        });
        assert!(r.is_err());
        assert_eq!(calls, 1, "a 404 is final");
        assert!(transient(&anyhow!(std::io::Error::other(
            "peer disconnected"
        ))));
        assert!(!transient(
            &anyhow::Error::new(ureq::Error::StatusCode(403)).context("x")
        ));
        assert!(transient(
            &anyhow::Error::new(ureq::Error::StatusCode(503)).context("x")
        ));
    }

    #[test]
    fn folders_expand_to_their_apks() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/apk");
        let files = local_apk_files(&[dir.display().to_string()]).unwrap();
        assert!(files.len() >= 5, "{files:?}");
        assert!(files.iter().all(|f| f.ends_with(".apk")));
        let empty = std::env::temp_dir().join(format!("droidstate-noapk-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        assert!(local_apk_files(&[empty.display().to_string()]).is_err());
        std::fs::remove_dir_all(empty).ok();
    }
}
