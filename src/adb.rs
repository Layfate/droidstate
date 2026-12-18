//! A small client for the ADB *server* protocol (the "smart socket" protocol
//! spoken on tcp:5037). The server owns USB, wireless transports and RSA
//! auth, so talking to it directly gives us everything `adb` can do without
//! shelling out to the `adb` binary or parsing its output.
//!
//! Protocol reference: `packages/modules/adb/{SERVICES,PROTOCOL,SYNC}.TXT`
//! and `shell_protocol.h` in AOSP.

use anyhow::{Context, Result, anyhow, bail};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Where the adb server listens. Honors the same environment variables as
/// the official client: `ADB_SERVER_SOCKET=tcp:host:port`, or
/// `ANDROID_ADB_SERVER_ADDRESS` + `ANDROID_ADB_SERVER_PORT`.
#[derive(Debug, Clone)]
pub struct AdbServer {
    host: String,
    port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    pub serial: String,
    /// "device", "unauthorized", "offline", "recovery", ...
    pub state: String,
    pub model: Option<String>,
    pub product: Option<String>,
    pub transport_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ShellOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

impl ShellOutput {
    /// stdout and stderr together, trimmed; handy for error messages.
    pub fn combined(&self) -> String {
        let mut s = self.stdout.trim().to_string();
        let e = self.stderr.trim();
        if !e.is_empty() {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(e);
        }
        s
    }
}

/// `DROIDSTATE_TRACE=1` prints every adb request with its timing to stderr.
pub fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DROIDSTATE_TRACE").is_some_and(|v| v != "0"))
}

/// Print one trace line (for callers outside this module).
pub fn trace_line(msg: &str) {
    if tracing() {
        eprintln!("[adb] {msg}");
    }
}

macro_rules! trace {
    ($($t:tt)*) => {
        if tracing() {
            eprintln!("[adb] {}", format!($($t)*));
        }
    };
}

/// How long to wait for a device that went offline mid-run.
pub const RECONNECT_WAIT: Duration = Duration::from_secs(45);

/// How a device stopped answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost {
    /// Still unreachable after [`RECONNECT_WAIT`]: the command was never sent.
    Gone,
    /// The stream broke after the command was sent (cable pulled, Wi-Fi
    /// dropped, adbd restarted), so it may or may not have run.
    Dropped,
}

/// The error for a device that stopped answering. Look for it with
/// [`connection_lost`]; it survives any `.context()` added on top.
#[derive(Debug)]
pub struct ConnectionLost {
    pub kind: Lost,
    pub detail: String,
}

impl ConnectionLost {
    pub fn gone(detail: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            kind: Lost::Gone,
            detail: detail.into(),
        })
    }

    pub fn dropped(detail: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            kind: Lost::Dropped,
            detail: detail.into(),
        })
    }
}

impl std::fmt::Display for ConnectionLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            Lost::Gone => write!(f, "device disconnected: {}", self.detail),
            Lost::Dropped => write!(
                f,
                "connection dropped before the command finished: {}",
                self.detail
            ),
        }
    }
}

impl std::error::Error for ConnectionLost {}

/// Did this error come from a device that stopped answering, and how?
pub fn connection_lost(e: &anyhow::Error) -> Option<Lost> {
    e.chain()
        .find_map(|c| c.downcast_ref::<ConnectionLost>())
        .map(|c| c.kind)
}

const SHELL_ID_STDIN: u8 = 0;
const SHELL_ID_STDOUT: u8 = 1;
const SHELL_ID_STDERR: u8 = 2;
const SHELL_ID_EXIT: u8 = 3;
const SHELL_ID_CLOSE_STDIN: u8 = 4;

impl Default for AdbServer {
    fn default() -> Self {
        Self::from_env()
    }
}

impl AdbServer {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
        }
    }

    pub fn from_env() -> Self {
        if let Ok(sock) = std::env::var("ADB_SERVER_SOCKET")
            && let Some(rest) = sock.strip_prefix("tcp:")
        {
            let (host, port) = match rest.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), p.parse().unwrap_or(5037)),
                None => ("127.0.0.1".to_string(), rest.parse().unwrap_or(5037)),
            };
            return Self::new(host, port);
        }
        let host =
            std::env::var("ANDROID_ADB_SERVER_ADDRESS").unwrap_or_else(|_| "127.0.0.1".into());
        let port = std::env::var("ANDROID_ADB_SERVER_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(5037);
        Self::new(host, port)
    }

    fn dial(&self) -> std::io::Result<TcpStream> {
        let addr = (self.host.as_str(), self.port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| std::io::Error::other("cannot resolve adb server address"))?;
        let s = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
        s.set_nodelay(true).ok();
        s.set_read_timeout(Some(Duration::from_secs(300))).ok();
        Ok(s)
    }

    /// Connect to the server, starting it with `adb start-server` if nothing
    /// is listening (the only time we ever run the adb binary).
    fn connect(&self) -> Result<TcpStream> {
        match self.dial() {
            Ok(s) => Ok(s),
            Err(first) => {
                let local = self.host == "127.0.0.1" || self.host == "localhost";
                if !local {
                    return Err(first).with_context(|| {
                        format!("cannot reach adb server at {}:{}", self.host, self.port)
                    });
                }
                let adb = find_adb_binary().ok_or_else(|| {
                    anyhow!(
                        "no adb server is running on port {} and the `adb` binary was not found.\n\
                         Install Android platform-tools (https://developer.android.com/tools/releases/platform-tools) \
                         or set ANDROID_HOME, then try again.",
                        self.port
                    )
                })?;
                let status = Command::new(&adb)
                    .arg("start-server")
                    .env("ANDROID_ADB_SERVER_PORT", self.port.to_string())
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .with_context(|| format!("failed to run {}", adb.display()))?;
                if !status.success() {
                    bail!("`adb start-server` failed ({status})");
                }
                self.dial().context("adb server did not come up")
            }
        }
    }

    /// A one-shot host query whose reply is a length-prefixed string
    /// (e.g. `host:version`, `host:devices-l`).
    pub fn query(&self, req: &str) -> Result<String> {
        let mut s = self.connect()?;
        send_request(&mut s, req)?;
        read_status(&mut s).with_context(|| format!("adb server rejected `{req}`"))?;
        read_length_prefixed(&mut s)
    }

    pub fn version(&self) -> Result<u32> {
        let v = self.query("host:version")?;
        u32::from_str_radix(v.trim(), 16).context("bad version reply from adb server")
    }

    pub fn devices(&self) -> Result<Vec<DeviceEntry>> {
        Ok(parse_devices_l(&self.query("host:devices-l")?))
    }

    /// `adb connect host:port`
    pub fn connect_device(&self, addr: &str) -> Result<String> {
        self.query(&format!("host:connect:{addr}"))
    }

    /// `adb disconnect host:port`
    pub fn disconnect_device(&self, addr: &str) -> Result<String> {
        self.query(&format!("host:disconnect:{addr}"))
    }

    /// `adb pair host:port code` (Android 11+ wireless debugging).
    pub fn pair(&self, addr: &str, code: &str) -> Result<String> {
        self.query(&format!("host:pair:{code}:{addr}"))
    }

    /// Services discovered over mDNS (wireless debugging), raw text.
    pub fn mdns_services(&self) -> Result<String> {
        self.query("host:mdns:services")
    }

    pub fn features(&self, serial: &str) -> Result<Vec<String>> {
        let f = self.query(&format!("host-serial:{serial}:features"))?;
        Ok(f.split(',').map(|s| s.trim().to_string()).collect())
    }

    /// Open a stream to `service` on the device with this serial.
    ///
    /// If the device has briefly dropped off (adbd restart, Wi-Fi blip, a
    /// loose cable), wait up to [`RECONNECT_WAIT`] for it to come back
    /// instead of failing every remaining step.
    pub fn open(&self, serial: &str, service: &str) -> Result<TcpStream> {
        let started = std::time::Instant::now();
        let mut s = loop {
            let mut s = self.connect()?;
            send_request(&mut s, &format!("host:transport:{serial}"))?;
            match read_status(&mut s) {
                Ok(()) => break s,
                Err(e) => {
                    let msg = e.to_string();
                    let transient = msg.contains("offline")
                        || msg.contains("not found")
                        || msg.contains("no devices")
                        || msg.contains("connecting")
                        || msg.contains("authorizing");
                    if !transient {
                        return Err(e)
                            .with_context(|| format!("device `{serial}` is not available"));
                    }
                    if started.elapsed() >= RECONNECT_WAIT {
                        return Err(ConnectionLost::gone(format!(
                            "`{serial}` did not come back within {}s ({msg})",
                            RECONNECT_WAIT.as_secs()
                        )));
                    }
                    trace!("device {serial}: {msg}; waiting for it to come back");
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        };
        send_request(&mut s, service)?;
        read_status(&mut s).with_context(|| format!("device refused service `{service}`"))?;
        Ok(s)
    }

    /// Run a command with the v2 shell protocol, which keeps stdout and
    /// stderr apart and reports the real exit code.
    pub fn shell(&self, serial: &str, cmd: &str) -> Result<ShellOutput> {
        let t = std::time::Instant::now();
        let mut s = self.open(serial, &format!("shell,v2,raw:{cmd}"))?;
        // The command is running from here on: a broken stream no longer
        // means it didn't happen.
        // We never send stdin; tell the remote side so commands that read it
        // don't hang.
        let out = write_shell_packet(&mut s, SHELL_ID_CLOSE_STDIN, &[])
            .and_then(|()| read_shell_v2(&mut s))
            .map_err(|e| ConnectionLost::dropped(format!("{e:#}")));
        trace!(
            "{:>6}ms  {cmd}  -> {:?}",
            t.elapsed().as_millis(),
            out.as_ref().map(|o| o.exit_code)
        );
        out
    }

    /// Run a command, streaming `input` to its stdin.
    ///
    /// stdin is written from a second thread while this one reads output:
    /// if the command stops reading early (e.g. an install that fails
    /// halfway), a single-threaded writer would block forever on a full
    /// socket buffer.
    pub fn shell_with_stdin(&self, serial: &str, cmd: &str, input: &[u8]) -> Result<ShellOutput> {
        let t = std::time::Instant::now();
        let mut s = self.open(serial, &format!("shell,v2,raw:{cmd}"))?;
        let mut w = s.try_clone().context("cloning adb socket")?;
        w.set_write_timeout(Some(Duration::from_secs(120))).ok();
        let out = std::thread::scope(|scope| {
            let writer = scope.spawn(move || -> Result<()> {
                for chunk in input.chunks(SHELL_CHUNK) {
                    write_shell_packet(&mut w, SHELL_ID_STDIN, chunk)?;
                }
                write_shell_packet(&mut w, SHELL_ID_CLOSE_STDIN, &[])?;
                Ok(())
            });
            let out = read_shell_v2(&mut s);
            let wrote = writer
                .join()
                .unwrap_or_else(|_| Err(anyhow!("stdin writer panicked")));
            trace!(
                "{:>6}ms  sent {} bytes of stdin ({:?})",
                t.elapsed().as_millis(),
                input.len(),
                wrote.as_ref().err()
            );
            // The command's own result is more useful than a broken pipe.
            match (out, wrote) {
                (Ok(o), _) => Ok(o),
                (Err(e), Err(w)) => Err(ConnectionLost::dropped(format!(
                    "{e:#} (while sending stdin: {w:#})"
                ))),
                (Err(e), Ok(())) => Err(ConnectionLost::dropped(format!("{e:#}"))),
            }
        });
        trace!(
            "{:>6}ms  {cmd}  -> {:?}",
            t.elapsed().as_millis(),
            out.as_ref()
                .map(|o| (o.exit_code, o.stdout.trim().to_string()))
        );
        out
    }
}

/// Shell-protocol packets the device accepts are bounded by adbd's buffer
/// (MAX_PAYLOAD); stay well under the smallest value in use.
const SHELL_CHUNK: usize = 32 * 1024;

fn send_request(s: &mut TcpStream, req: &str) -> Result<()> {
    let len = req.len();
    if len > 0xffff {
        bail!("adb request too long ({len} bytes)");
    }
    s.write_all(format!("{len:04x}{req}").as_bytes())?;
    Ok(())
}

fn read_status(s: &mut TcpStream) -> Result<()> {
    let mut st = [0u8; 4];
    s.read_exact(&mut st)
        .context("adb server closed the connection")?;
    match &st {
        b"OKAY" => Ok(()),
        b"FAIL" => {
            let msg = read_length_prefixed(s).unwrap_or_default();
            Err(anyhow!("{}", msg.trim()))
        }
        other => bail!("unexpected adb reply {:?}", String::from_utf8_lossy(other)),
    }
}

fn read_length_prefixed(s: &mut TcpStream) -> Result<String> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let len = usize::from_str_radix(std::str::from_utf8(&len)?, 16)?;
    let mut buf = vec![0u8; len];
    s.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn write_shell_packet(s: &mut TcpStream, id: u8, data: &[u8]) -> Result<()> {
    let mut hdr = [0u8; 5];
    hdr[0] = id;
    hdr[1..].copy_from_slice(&(data.len() as u32).to_le_bytes());
    s.write_all(&hdr)?;
    s.write_all(data)?;
    Ok(())
}

fn read_shell_v2(s: &mut impl Read) -> Result<ShellOutput> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut code: Option<i32> = None;
    loop {
        let mut hdr = [0u8; 5];
        match s.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e).context("reading shell output"),
        }
        let len = u32::from_le_bytes(hdr[1..].try_into().unwrap()) as usize;
        let mut data = vec![0u8; len];
        s.read_exact(&mut data)?;
        match hdr[0] {
            SHELL_ID_STDOUT => out.extend_from_slice(&data),
            SHELL_ID_STDERR => err.extend_from_slice(&data),
            SHELL_ID_EXIT => {
                code = Some(data.first().copied().unwrap_or(0) as i32);
                break;
            }
            _ => {}
        }
    }
    let exit_code = code.ok_or_else(|| anyhow!("device closed the shell without an exit code"))?;
    Ok(ShellOutput {
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
        exit_code,
    })
}

/// Parse the reply of `host:devices-l`:
/// `emulator-5554  device product:sdk_gphone64 model:sdk_gphone64 device:emu64 transport_id:1`
pub fn parse_devices_l(text: &str) -> Vec<DeviceEntry> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?.to_string();
            let mut state = parts.next()?.to_string();
            // "no permissions (...)" spans several words on Linux.
            let mut rest: Vec<&str> = parts.collect();
            if state == "no" && rest.first() == Some(&"permissions") {
                state = "no permissions".into();
                rest.retain(|p| p.contains(':'));
            }
            let field = |k: &str| {
                rest.iter()
                    .find_map(|p| p.strip_prefix(k).map(|v| v.to_string()))
            };
            Some(DeviceEntry {
                serial,
                state,
                model: field("model:"),
                product: field("product:"),
                transport_id: field("transport_id:"),
            })
        })
        .collect()
}

/// Locate `adb` the way developers usually have it: PATH, then the SDK.
pub fn find_adb_binary() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "adb.exe" } else { "adb" };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join(exe);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let mut roots: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .collect();
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join("Android").join("Sdk"));
        roots.push(home.join("Library").join("Android").join("sdk"));
    }
    if let Some(local) = dirs::data_local_dir() {
        roots.push(local.join("Android").join("Sdk"));
    }
    roots
        .into_iter()
        .map(|r| r.join("platform-tools").join(exe))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_devices() {
        let txt = "emulator-5554          device product:sdk_gphone64_x86_64 model:sdk_gphone64_x86_64 device:emu64xa transport_id:1\n\
                   192.168.1.20:37099     unauthorized transport_id:3\n\
                   ABC123                 no permissions (missing udev rules?); see [http://developer.android.com/tools/device.html] usb:1-1 transport_id:4\n";
        let d = parse_devices_l(txt);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].serial, "emulator-5554");
        assert_eq!(d[0].state, "device");
        assert_eq!(d[0].model.as_deref(), Some("sdk_gphone64_x86_64"));
        assert_eq!(d[1].state, "unauthorized");
        assert_eq!(d[1].transport_id.as_deref(), Some("3"));
        assert_eq!(d[2].state, "no permissions");
        assert_eq!(d[2].transport_id.as_deref(), Some("4"));
    }

    #[test]
    fn decodes_shell_v2_stream() {
        let mut buf = Vec::new();
        let mut pkt = |id: u8, data: &[u8]| {
            buf.push(id);
            buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            buf.extend_from_slice(data);
        };
        pkt(SHELL_ID_STDOUT, b"hello ");
        pkt(SHELL_ID_STDERR, b"oops");
        pkt(SHELL_ID_STDOUT, b"world");
        pkt(SHELL_ID_EXIT, &[3]);
        let out = read_shell_v2(&mut buf.as_slice()).unwrap();
        assert_eq!(out.stdout, "hello world");
        assert_eq!(out.stderr, "oops");
        assert_eq!(out.exit_code, 3);
    }

    #[test]
    fn missing_exit_code_is_an_error() {
        let mut buf = vec![SHELL_ID_STDOUT, 2, 0, 0, 0, b'h', b'i'];
        assert!(read_shell_v2(&mut buf.as_slice()).is_err());
        buf.clear();
    }

    #[test]
    fn connection_lost_survives_context() {
        let e = ConnectionLost::dropped("device closed the shell without an exit code")
            .context("Android refused to make x the browser app")
            .context("one more layer");
        assert_eq!(connection_lost(&e), Some(Lost::Dropped));
        assert!(format!("{e:#}").contains("connection dropped"));
        let e = ConnectionLost::gone("`ABC` did not come back").context("reading settings");
        assert_eq!(connection_lost(&e), Some(Lost::Gone));
        assert_eq!(connection_lost(&anyhow!("Failure [not installed]")), None);
    }
}
