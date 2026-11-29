//! Inspecting APKs before they go anywhere near a device: package name,
//! versions, SDK range, native-code ABIs, required hardware, and the signing
//! certificate.
//!
//! Everything here is a read-only parser over untrusted bytes, so every
//! offset is bounds-checked and nothing panics on malformed input.
//!
//! Certificates are taken from the APK Signature Scheme v3/v2 block (or the
//! v1 JAR signature for old APKs) *without* verifying the signature: Android
//! verifies it during install and rejects a tampered APK. Comparing the
//! claimed signer against a pin, then letting Android verify that signer, is
//! what makes the pin meaningful.

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApkInfo {
    pub package: String,
    pub version_code: Option<u64>,
    pub version_name: Option<String>,
    pub min_sdk: u32,
    pub target_sdk: Option<u32>,
    /// `split="config.xxhdpi"` for split APKs; `None` for a base APK.
    pub split: Option<String>,
    /// From `lib/<abi>/` entries. Empty means no native code.
    pub abis: BTreeSet<String>,
    /// `<uses-feature android:required="true">` names.
    pub required_features: BTreeSet<String>,
    /// SHA-256 of each distinct signing certificate (v3, v2, v3.1, v1 order).
    pub signers: Vec<String>,
}

impl ApkInfo {
    pub fn primary_signer(&self) -> Option<&str> {
        self.signers.first().map(String::as_str)
    }
}

/// Normalize a certificate fingerprint as people paste them:
/// `AB:CD:...`, `ab cd ...` or plain hex.
pub fn normalize_fingerprint(s: &str) -> Option<String> {
    let hex: String = s
        .chars()
        .filter(|c| !matches!(c, ':' | ' ' | '-'))
        .collect::<String>()
        .to_ascii_lowercase();
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())).then_some(hex)
}

pub fn inspect(bytes: &[u8]) -> Result<ApkInfo> {
    let zip = Zip::open(bytes).context("not a valid APK (zip)")?;
    let manifest = zip
        .read("AndroidManifest.xml")?
        .ok_or_else(|| anyhow!("APK has no AndroidManifest.xml"))?;
    let mut info = parse_manifest(&manifest).context("cannot read AndroidManifest.xml")?;
    for name in zip.names() {
        if let Some(rest) = name.strip_prefix("lib/")
            && let Some((abi, file)) = rest.split_once('/')
            && file.ends_with(".so")
            && !abi.is_empty()
        {
            info.abis.insert(abi.to_string());
        }
    }
    let mut signers = Vec::new();
    for id in [SIG_V3, SIG_V2, SIG_V31] {
        if let Some(certs) = zip.signing_block_certs(id) {
            for c in certs {
                let fp = sha256_hex(c);
                if !signers.contains(&fp) {
                    signers.push(fp);
                }
            }
        }
    }
    if signers.is_empty() {
        for name in zip.names() {
            let upper = name.to_ascii_uppercase();
            if upper.starts_with("META-INF/")
                && (upper.ends_with(".RSA") || upper.ends_with(".DSA") || upper.ends_with(".EC"))
                && let Some(pkcs7) = zip.read(name)?
                && let Some(cert) = pkcs7_first_cert(&pkcs7)
            {
                let fp = sha256_hex(cert);
                if !signers.contains(&fp) {
                    signers.push(fp);
                }
            }
        }
    }
    info.signers = signers;
    Ok(info)
}

/// Why an APK can't (or shouldn't) go onto a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The APK's package name isn't the one the profile asked for.
    Package(String),
    /// A split set without exactly one base APK, or mixed packages.
    Splits(String),
    /// Needs a newer Android than the device has.
    Sdk(String),
    /// Native code for CPU architectures the device can't run.
    Abi(String),
    /// Requires hardware the device doesn't report. Android installs these
    /// anyway, so `--force` may override it.
    Feature(String),
    /// Signer doesn't match the pinned certificate. Never overridable.
    Signer(String),
}

impl Problem {
    pub fn message(&self) -> &str {
        match self {
            Problem::Package(m)
            | Problem::Splits(m)
            | Problem::Sdk(m)
            | Problem::Abi(m)
            | Problem::Feature(m)
            | Problem::Signer(m) => m,
        }
    }

    pub fn overridable(&self) -> bool {
        matches!(self, Problem::Feature(_))
    }
}

/// What a device can run, for [`check`].
pub struct DeviceCaps<'a> {
    pub sdk: u32,
    pub abis: &'a [String],
    /// `None` when features weren't read (they are only needed if an APK
    /// requires some).
    pub features: Option<&'a BTreeSet<String>>,
}

/// Every reason `apks` (one APK, or a base plus splits) shouldn't be
/// installed as `expected` on this device.
pub fn check(
    apks: &[ApkInfo],
    expected: &str,
    cert: Option<&str>,
    dev: &DeviceCaps,
) -> Vec<Problem> {
    let mut out = Vec::new();
    if apks.is_empty() {
        out.push(Problem::Splits("no APK files".into()));
        return out;
    }
    let bases: Vec<&ApkInfo> = apks.iter().filter(|a| a.split.is_none()).collect();
    if apks.len() > 1 && bases.len() != 1 {
        out.push(Problem::Splits(format!(
            "expected exactly one base APK among {} files, found {}",
            apks.len(),
            bases.len()
        )));
    }
    let base = bases.first().copied().unwrap_or(&apks[0]);
    if let Some(wrong) = apks.iter().find(|a| a.package != expected) {
        out.push(Problem::Package(format!(
            "the APK is `{}`, but the profile installs it as `{expected}`",
            wrong.package
        )));
    }
    if dev.sdk > 0 && base.min_sdk > dev.sdk {
        out.push(Problem::Sdk(format!(
            "needs Android SDK {}+, the device has SDK {}",
            base.min_sdk, dev.sdk
        )));
    }
    let abis: BTreeSet<&String> = apks.iter().flat_map(|a| a.abis.iter()).collect();
    if !abis.is_empty() && !dev.abis.is_empty() && !abis.iter().any(|a| dev.abis.contains(a)) {
        out.push(Problem::Abi(format!(
            "native code is only for {}, the device runs {}",
            abis.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            dev.abis.join(", ")
        )));
    }
    if let Some(features) = dev.features {
        let missing: Vec<&String> = base
            .required_features
            .iter()
            .filter(|f| !features.contains(*f))
            .collect();
        if !missing.is_empty() {
            out.push(Problem::Feature(format!(
                "requires {} which this device doesn't have",
                missing
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    if let Some(pin) = cert {
        for a in apks {
            match a.primary_signer() {
                None => out.push(Problem::Signer("the APK is not signed".into())),
                Some(_) if a.signers.iter().any(|s| s == pin) => {}
                Some(got) => out.push(Problem::Signer(format!(
                    "signed by {got}, but the profile pins {pin}"
                ))),
            }
        }
    } else if let Some(first) = base.primary_signer()
        && let Some(other) = apks.iter().find(|a| a.primary_signer() != Some(first))
    {
        out.push(Problem::Splits(format!(
            "the files have different signers ({} vs {})",
            first,
            other.primary_signer().unwrap_or("unsigned")
        )));
    }
    out
}

fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

// ---------------------------------------------------------------- bytes

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off + 8)?.try_into().ok()?))
}

// ------------------------------------------------------------------ zip

const SIG_V2: u32 = 0x7109_871a;
const SIG_V3: u32 = 0xf053_68c0;
const SIG_V31: u32 = 0x1b93_ad61;
const MAX_ENTRY: usize = 64 * 1024 * 1024;

struct Entry<'a> {
    name: &'a str,
    method: u16,
    compressed: usize,
    uncompressed: usize,
    local_offset: usize,
}

/// Just enough of a ZIP reader for APKs: the central directory, stored and
/// deflated entries, and the APK signing block that sits before it.
struct Zip<'a> {
    data: &'a [u8],
    cd_offset: usize,
    entries: Vec<Entry<'a>>,
}

impl<'a> Zip<'a> {
    fn open(data: &'a [u8]) -> Result<Self> {
        // End of central directory: 22 bytes plus up to 64 KiB of comment.
        let min = data.len().saturating_sub(22 + 0xffff);
        let eocd = (min..=data.len().saturating_sub(22))
            .rev()
            .find(|&i| data.get(i..i + 4) == Some(b"PK\x05\x06"))
            .ok_or_else(|| anyhow!("no end-of-central-directory record"))?;
        let count = u16_at(data, eocd + 10).unwrap_or(0) as usize;
        let cd_offset = u32_at(data, eocd + 16).unwrap_or(u32::MAX) as usize;
        if cd_offset > eocd {
            bail!("central directory offset out of range");
        }
        let mut entries = Vec::with_capacity(count);
        let mut p = cd_offset;
        for _ in 0..count {
            if data.get(p..p + 4) != Some(b"PK\x01\x02") {
                bail!("corrupt central directory");
            }
            let get16 = |o| u16_at(data, p + o).ok_or_else(|| anyhow!("truncated zip"));
            let get32 = |o| u32_at(data, p + o).ok_or_else(|| anyhow!("truncated zip"));
            let method = get16(10)?;
            let compressed = get32(20)? as usize;
            let uncompressed = get32(24)? as usize;
            let name_len = get16(28)? as usize;
            let extra_len = get16(30)? as usize;
            let comment_len = get16(32)? as usize;
            let local_offset = get32(42)? as usize;
            let name = data
                .get(p + 46..p + 46 + name_len)
                .and_then(|n| std::str::from_utf8(n).ok())
                .ok_or_else(|| anyhow!("bad zip entry name"))?;
            entries.push(Entry {
                name,
                method,
                compressed,
                uncompressed,
                local_offset,
            });
            p += 46 + name_len + extra_len + comment_len;
        }
        Ok(Self {
            data,
            cd_offset,
            entries,
        })
    }

    fn names(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.entries.iter().map(|e| e.name)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(e) = self.entries.iter().find(|e| e.name == name) else {
            return Ok(None);
        };
        if e.uncompressed > MAX_ENTRY {
            bail!("{name} is implausibly large");
        }
        let lo = e.local_offset;
        if self.data.get(lo..lo + 4) != Some(b"PK\x03\x04") {
            bail!("corrupt local header for {name}");
        }
        let n = u16_at(self.data, lo + 26).unwrap_or(0) as usize;
        let x = u16_at(self.data, lo + 28).unwrap_or(0) as usize;
        let start = lo + 30 + n + x;
        let raw = self
            .data
            .get(start..start + e.compressed)
            .ok_or_else(|| anyhow!("truncated entry {name}"))?;
        let out = match e.method {
            0 => raw.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(raw, MAX_ENTRY)
                .map_err(|err| anyhow!("cannot inflate {name}: {err:?}"))?,
            m => bail!("{name} uses unsupported compression method {m}"),
        };
        Ok(Some(out))
    }

    /// Certificates of every signer in the APK signing block entry `id`.
    fn signing_block_certs(&self, id: u32) -> Option<Vec<&'a [u8]>> {
        let d = self.data;
        let cd = self.cd_offset;
        if cd < 32 || d.get(cd - 16..cd)? != b"APK Sig Block 42" {
            return None;
        }
        let size = u64_at(d, cd - 24)? as usize;
        let start = cd.checked_sub(size.checked_add(8)?)?;
        if u64_at(d, start)? as usize != size {
            return None;
        }
        let mut p = start + 8;
        let end = cd - 24;
        while p + 12 <= end {
            let len = u64_at(d, p)? as usize;
            let pair_id = u32_at(d, p + 8)?;
            let value = d.get(p + 12..(p + 8).checked_add(len)?)?;
            if pair_id == id {
                return parse_scheme_signers(value);
            }
            p = (p + 8).checked_add(len)?;
        }
        None
    }
}

/// A length-prefixed (u32 LE) slice at the start of `b`, and what follows.
fn lp(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = u32_at(b, 0)? as usize;
    let body = b.get(4..4 + n)?;
    Some((body, &b[4 + n..]))
}

/// v2/v3 value: lp(seq of lp(signer)); signer = lp(signed data) ...;
/// signed data = lp(digests) lp(seq of lp(cert DER)) ...
fn parse_scheme_signers(value: &[u8]) -> Option<Vec<&[u8]>> {
    let (mut signers, _) = lp(value)?;
    let mut certs = Vec::new();
    while !signers.is_empty() {
        let (signer, rest) = lp(signers)?;
        signers = rest;
        let (signed_data, _) = lp(signer)?;
        let (_digests, after) = lp(signed_data)?;
        let (cert_seq, _) = lp(after)?;
        // The first certificate is the signer's own; the rest are its chain.
        if let Some((cert, _)) = lp(cert_seq) {
            certs.push(cert);
        }
    }
    (!certs.is_empty()).then_some(certs)
}

// ------------------------------------------------------- v1 (PKCS#7) DER

/// One DER element: (tag, content, whole element, rest of input).
type Tlv<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

fn der(b: &[u8]) -> Option<Tlv<'_>> {
    let tag = *b.first()?;
    let first = *b.get(1)? as usize;
    let (len, hdr) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7f;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *b.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let content = b.get(hdr..hdr.checked_add(len)?)?;
    Some((tag, content, &b[..hdr + len], &b[hdr + len..]))
}

/// ContentInfo { oid, [0] SignedData { version, digestAlgs, encapContent,
/// [0] IMPLICIT certificates ... } } -> first certificate DER.
fn pkcs7_first_cert(b: &[u8]) -> Option<&[u8]> {
    let (0x30, ci, _, _) = der(b)? else {
        return None;
    };
    let (0x06, _, _, rest) = der(ci)? else {
        return None;
    };
    let (0xa0, explicit, _, _) = der(rest)? else {
        return None;
    };
    let (0x30, sd, _, _) = der(explicit)? else {
        return None;
    };
    let (_, _, _, rest) = der(sd)?; // version
    let (_, _, _, rest) = der(rest)?; // digestAlgorithms
    let (_, _, _, rest) = der(rest)?; // encapContentInfo
    let (0xa0, certs, _, _) = der(rest)? else {
        return None;
    };
    let (0x30, _, whole, _) = der(certs)? else {
        return None;
    };
    Some(whole)
}

// --------------------------------------------------- binary manifest XML

const RES_STRING_POOL: u16 = 0x0001;
const RES_XML: u16 = 0x0003;
const RES_XML_START_ELEMENT: u16 = 0x0102;
const RES_XML_RESOURCE_MAP: u16 = 0x0180;

// android: attribute resource ids, for manifests whose names are stripped.
const ATTR_NAME: u32 = 0x0101_0003;
const ATTR_VERSION_CODE: u32 = 0x0101_021b;
const ATTR_VERSION_NAME: u32 = 0x0101_021c;
const ATTR_MIN_SDK: u32 = 0x0101_020c;
const ATTR_TARGET_SDK: u32 = 0x0101_0270;
const ATTR_REQUIRED: u32 = 0x0101_028e;

#[derive(Debug, Clone)]
enum Value {
    Str(String),
    Int(u32),
    Bool(bool),
}

impl Value {
    fn as_string(&self) -> String {
        match self {
            Value::Str(s) => s.clone(),
            Value::Int(i) => i.to_string(),
            Value::Bool(b) => b.to_string(),
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Int(i) => Some(*i as u64),
            Value::Str(s) => s.parse().ok(),
            Value::Bool(_) => None,
        }
    }
}

fn string_pool(chunk: &[u8]) -> Option<Vec<String>> {
    let header = u16_at(chunk, 2)? as usize;
    let count = u32_at(chunk, 8)? as usize;
    let flags = u32_at(chunk, 16)?;
    let strings_start = u32_at(chunk, 20)? as usize;
    let utf8 = flags & 0x100 != 0;
    let mut out = Vec::with_capacity(count.min(100_000));
    for i in 0..count {
        let off = u32_at(chunk, header + i * 4)? as usize;
        let p = strings_start.checked_add(off)?;
        let s = if utf8 {
            let len8 = |q: usize| -> Option<(usize, usize)> {
                let a = *chunk.get(q)? as usize;
                if a & 0x80 != 0 {
                    Some((((a & 0x7f) << 8) | *chunk.get(q + 1)? as usize, 2))
                } else {
                    Some((a, 1))
                }
            };
            let (_, a) = len8(p)?; // UTF-16 length, unused
            let (n, b) = len8(p + a)?;
            let bytes = chunk.get(p + a + b..p + a + b + n)?;
            String::from_utf8_lossy(bytes).into_owned()
        } else {
            let mut n = u16_at(chunk, p)? as usize;
            let mut q = p + 2;
            if n & 0x8000 != 0 {
                n = ((n & 0x7fff) << 16) | u16_at(chunk, q)? as usize;
                q += 2;
            }
            let units: Vec<u16> = (0..n)
                .map(|k| u16_at(chunk, q + k * 2))
                .collect::<Option<_>>()?;
            String::from_utf16_lossy(&units)
        };
        out.push(s);
    }
    Some(out)
}

fn parse_manifest(xml: &[u8]) -> Result<ApkInfo> {
    if u16_at(xml, 0) != Some(RES_XML) {
        bail!("not a binary XML file");
    }
    let mut strings: Vec<String> = Vec::new();
    let mut res_ids: Vec<u32> = Vec::new();
    let mut info = ApkInfo {
        min_sdk: 1,
        ..Default::default()
    };
    let mut saw_manifest = false;
    let mut pos = u16_at(xml, 2).unwrap_or(8) as usize;
    while pos + 8 <= xml.len() {
        let ty = u16_at(xml, pos).unwrap_or(0);
        let hsize = u16_at(xml, pos + 2).unwrap_or(0) as usize;
        let size = u32_at(xml, pos + 4).unwrap_or(0) as usize;
        if size < 8 || pos + size > xml.len() {
            bail!("corrupt chunk at offset {pos}");
        }
        let chunk = &xml[pos..pos + size];
        match ty {
            RES_STRING_POOL => {
                strings = string_pool(chunk).ok_or_else(|| anyhow!("corrupt string pool"))?;
            }
            RES_XML_RESOURCE_MAP => {
                res_ids = (hsize..size)
                    .step_by(4)
                    .filter_map(|o| u32_at(chunk, o))
                    .collect();
            }
            RES_XML_START_ELEMENT => {
                let s = |i: u32| strings.get(i as usize).map(String::as_str).unwrap_or("");
                let name = s(u32_at(chunk, hsize + 4).unwrap_or(u32::MAX));
                let attr_start = u16_at(chunk, hsize + 8).unwrap_or(20) as usize;
                let attr_size = u16_at(chunk, hsize + 10).unwrap_or(20) as usize;
                let attr_count = u16_at(chunk, hsize + 12).unwrap_or(0) as usize;
                let mut attrs: Vec<(String, Option<u32>, Value)> = Vec::new();
                for i in 0..attr_count {
                    let a = hsize + attr_start + i * attr_size.max(20);
                    let (Some(name_idx), Some(raw), Some(dtype), Some(data)) = (
                        u32_at(chunk, a + 4),
                        u32_at(chunk, a + 8),
                        chunk.get(a + 15).copied(),
                        u32_at(chunk, a + 16),
                    ) else {
                        break;
                    };
                    let value = match dtype {
                        0x03 => Value::Str(s(if raw != u32::MAX { raw } else { data }).to_string()),
                        0x12 => Value::Bool(data != 0),
                        0x10 | 0x11 => Value::Int(data),
                        _ if raw != u32::MAX => Value::Str(s(raw).to_string()),
                        _ => Value::Int(data),
                    };
                    attrs.push((
                        s(name_idx).to_string(),
                        res_ids.get(name_idx as usize).copied(),
                        value,
                    ));
                }
                let get = |n: &str, id: u32| {
                    attrs
                        .iter()
                        .find(|(an, aid, _)| an == n || *aid == Some(id))
                        .map(|(_, _, v)| v.clone())
                };
                match name {
                    "manifest" if !saw_manifest => {
                        saw_manifest = true;
                        info.package = attrs
                            .iter()
                            .find(|(n, id, _)| n == "package" && id.is_none())
                            .or_else(|| attrs.iter().find(|(n, _, _)| n == "package"))
                            .map(|(_, _, v)| v.as_string())
                            .unwrap_or_default();
                        info.version_code =
                            get("versionCode", ATTR_VERSION_CODE).and_then(|v| v.as_u64());
                        info.version_name =
                            get("versionName", ATTR_VERSION_NAME).map(|v| v.as_string());
                        info.split = attrs
                            .iter()
                            .find(|(n, id, _)| n == "split" && id.is_none())
                            .map(|(_, _, v)| v.as_string());
                    }
                    "uses-sdk" => {
                        if let Some(v) = get("minSdkVersion", ATTR_MIN_SDK) {
                            // A preview codename ("VanillaIceCream") means
                            // "only on that preview".
                            info.min_sdk = v.as_u64().map(|n| n as u32).unwrap_or(10_000);
                        }
                        info.target_sdk = get("targetSdkVersion", ATTR_TARGET_SDK)
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32);
                    }
                    "uses-feature" => {
                        let required = match get("required", ATTR_REQUIRED) {
                            Some(Value::Bool(b)) => b,
                            Some(Value::Int(i)) => i != 0,
                            Some(Value::Str(s)) => s != "false",
                            None => true,
                        };
                        if let Some(n) = get("name", ATTR_NAME).map(|v| v.as_string())
                            && required
                            && !n.is_empty()
                        {
                            info.required_features.insert(n);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        pos += size;
    }
    if info.package.is_empty() {
        bail!("manifest has no package name");
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CERT: &str = "3f1c7ffbfc802f79250bc6a7ac432361eff88ebd9bf30674e896719ac5ed1216";

    fn fixture(name: &str) -> Vec<u8> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/apk")
            .join(name);
        std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    #[test]
    fn plain_apk() {
        let i = inspect(&fixture("plain.apk")).unwrap();
        assert_eq!(i.package, "dev.droidstate.fixture.plain");
        assert_eq!(i.version_code, Some(7));
        assert_eq!(i.version_name.as_deref(), Some("1.2.3"));
        assert_eq!(i.min_sdk, 24);
        assert_eq!(i.target_sdk, Some(35));
        assert_eq!(i.split, None);
        assert!(i.abis.is_empty());
        // camera is declared with required="false"
        assert!(i.required_features.is_empty(), "{:?}", i.required_features);
        // Same digest apksigner prints (tests/fixtures/apk/cert-sha256.txt).
        assert_eq!(i.primary_signer(), Some(CERT));
    }

    #[test]
    fn native_and_features() {
        let i = inspect(&fixture("native-riscv64.apk")).unwrap();
        assert_eq!(i.package, "dev.droidstate.fixture.native");
        assert_eq!(i.min_sdk, 26);
        assert_eq!(i.abis.iter().collect::<Vec<_>>(), vec!["riscv64"]);
        assert!(i.required_features.contains("android.hardware.nfc"));
        assert_eq!(i.primary_signer(), Some(CERT));
    }

    #[test]
    fn future_sdk_and_splits() {
        assert_eq!(inspect(&fixture("future.apk")).unwrap().min_sdk, 99);
        let base = inspect(&fixture("split-base.apk")).unwrap();
        let split = inspect(&fixture("split-xxhdpi.apk")).unwrap();
        assert_eq!(base.split, None);
        assert_eq!(split.split.as_deref(), Some("config.xxhdpi"));
        assert_eq!(base.package, split.package);
        assert_eq!(split.primary_signer(), Some(CERT));
    }

    fn caps<'a>(abis: &'a [String], features: Option<&'a BTreeSet<String>>) -> DeviceCaps<'a> {
        DeviceCaps {
            sdk: 35,
            abis,
            features,
        }
    }

    #[test]
    fn compatibility_checks() {
        let emu: Vec<String> = vec!["x86_64".into(), "arm64-v8a".into()];
        let feats: BTreeSet<String> = ["android.hardware.camera".to_string()].into();
        let plain = inspect(&fixture("plain.apk")).unwrap();
        let native = inspect(&fixture("native-riscv64.apk")).unwrap();
        let future = inspect(&fixture("future.apk")).unwrap();

        let ok = check(
            std::slice::from_ref(&plain),
            "dev.droidstate.fixture.plain",
            Some(CERT),
            &caps(&emu, Some(&feats)),
        );
        assert!(ok.is_empty(), "{ok:?}");

        let wrong_name = check(
            std::slice::from_ref(&plain),
            "com.bank.app",
            None,
            &caps(&emu, None),
        );
        assert!(
            matches!(wrong_name.as_slice(), [Problem::Package(_)]),
            "{wrong_name:?}"
        );

        let n = check(
            &[native],
            "dev.droidstate.fixture.native",
            None,
            &caps(&emu, Some(&feats)),
        );
        assert!(n.iter().any(|p| matches!(p, Problem::Abi(_))), "{n:?}");
        assert!(
            n.iter()
                .any(|p| matches!(p, Problem::Feature(m) if m.contains("nfc"))),
            "{n:?}"
        );

        let f = check(
            &[future],
            "dev.droidstate.fixture.future",
            None,
            &caps(&emu, None),
        );
        assert!(matches!(f.as_slice(), [Problem::Sdk(_)]), "{f:?}");

        let pinned = check(
            &[plain],
            "dev.droidstate.fixture.plain",
            Some(&"0".repeat(64)),
            &caps(&emu, None),
        );
        assert!(
            matches!(pinned.as_slice(), [Problem::Signer(_)]),
            "{pinned:?}"
        );
        assert!(!pinned[0].overridable());
    }

    #[test]
    fn split_set_checks() {
        let base = inspect(&fixture("split-base.apk")).unwrap();
        let split = inspect(&fixture("split-xxhdpi.apk")).unwrap();
        let emu: Vec<String> = vec!["x86_64".into()];
        let pkg = "dev.droidstate.fixture.split";
        assert!(
            check(
                &[base.clone(), split.clone()],
                pkg,
                Some(CERT),
                &caps(&emu, None)
            )
            .is_empty()
        );
        let two_splits = check(
            &[split.clone(), split.clone()],
            pkg,
            None,
            &caps(&emu, None),
        );
        assert!(
            matches!(two_splits.as_slice(), [Problem::Splits(_)]),
            "{two_splits:?}"
        );
        let mut forged = split;
        forged.signers = vec!["f".repeat(64)];
        let mixed = check(&[base, forged], pkg, None, &caps(&emu, None));
        assert!(
            matches!(mixed.as_slice(), [Problem::Splits(m)] if m.contains("signers")),
            "{mixed:?}"
        );
    }

    #[test]
    fn fingerprints_normalize() {
        let colons = CERT
            .as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap().to_ascii_uppercase())
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(normalize_fingerprint(&colons).as_deref(), Some(CERT));
        assert!(normalize_fingerprint("abc").is_none());
    }

    #[test]
    fn garbage_never_panics() {
        assert!(inspect(b"").is_err());
        assert!(inspect(b"PK\x05\x06 not really a zip").is_err());
        let mut apk = fixture("plain.apk");
        // Corrupt bytes all over the file; must error or succeed, never panic.
        for i in (0..apk.len()).step_by(97) {
            apk[i] ^= 0x5a;
            let _ = inspect(&apk);
        }
        let mut truncated = fixture("plain.apk");
        while truncated.len() > 10 {
            truncated.truncate(truncated.len() * 2 / 3);
            let _ = inspect(&truncated);
        }
    }

    #[test]
    fn real_world_apk_if_present() {
        // Optional: DROIDSTATE_TEST_APK=path/to/app.apk cargo test
        if let Ok(p) = std::env::var("DROIDSTATE_TEST_APK") {
            let i = inspect(&std::fs::read(&p).unwrap()).unwrap();
            eprintln!("{p}: {i:#?}");
            assert!(!i.package.is_empty());
            assert!(!i.signers.is_empty());
        }
    }
}
