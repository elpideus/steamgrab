//! Minimal HTTP/1.1 client with keep-alive and pipelining, with or without TLS.
//!
//! Everything that decides what gets installed comes over TLS. Chunks may come over plain
//! HTTP, as in Steam's own client: they are checked against the SHA-1 in the manifest.

use crate::bail;
use crate::err::{Context, Res};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Steam's content servers expect Steam.
const STEAM: &str = "Valve/Steam HTTP Client 1.0";
const SELF: &str = concat!("steamgrab/", env!("CARGO_PKG_VERSION"));

pub enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

pub struct Conn {
    host: String,
    agent: &'static str,
    /// Where the last reply pointed to, if it was a redirection.
    location: String,
    r: BufReader<Stream>,
}

/// Connects to `host` or `host:port`.
pub fn connect(host: &str, tls: bool) -> Res<Stream> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    let s = if host.contains(':') { dial(host) } else { dial((host, if tls { 443 } else { 80 })) };
    let s = s.context(host)?;
    if !tls {
        return Ok(Stream::Plain(s));
    }
    let config = CONFIG.get_or_init(|| {
        let roots = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect::<rustls::RootCertStore>();
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(crate::tls::provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("the provider supports TLS 1.3");
        Arc::new(config.with_root_certificates(roots).with_no_client_auth())
    });
    let name = host.split(':').next().unwrap_or(host).to_string().try_into()?;
    let c = rustls::ClientConnection::new(config.clone(), name)?;
    Ok(Stream::Tls(Box::new(rustls::StreamOwned::new(c, s))))
}

/// Tries every address the name resolves to.
fn dial(addr: impl ToSocketAddrs) -> Res<TcpStream> {
    let mut last = None;
    for a in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, Duration::from_secs(5)) {
            Ok(s) => {
                s.set_nodelay(true)?;
                s.set_read_timeout(Some(Duration::from_secs(20)))?;
                s.set_write_timeout(Some(Duration::from_secs(20)))?;
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    match last {
        Some(e) => Err(e.into()),
        None => bail!("the name has no address"),
    }
}

impl Conn {
    pub fn open(host: &str, tls: bool) -> Res<Conn> {
        let r = BufReader::with_capacity(64 << 10, connect(host, tls)?);
        Ok(Conn { host: host.to_string(), agent: STEAM, location: String::new(), r })
    }

    /// A second handle to the socket, to hang up from another thread.
    pub fn socket(&self) -> Option<TcpStream> {
        match self.r.get_ref() {
            Stream::Plain(s) => s.try_clone().ok(),
            Stream::Tls(s) => s.sock.try_clone().ok(),
        }
    }

    pub fn send(&mut self, path: &str) -> Res {
        let req = format!("GET {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\n\r\n", self.host, self.agent);
        Ok(self.r.get_mut().write_all(req.as_bytes())?)
    }

    fn line(&mut self) -> Res<String> {
        let mut s = String::new();
        self.r.by_ref().take(16 << 10).read_line(&mut s)?;
        if !s.ends_with('\n') {
            bail!("{}: the server closed the connection", self.host);
        }
        s.truncate(s.trim_end().len());
        Ok(s)
    }

    /// Reads the next response. `got` hears about body bytes as they arrive. The flag tells
    /// whether the connection can be used again.
    pub fn recv(&mut self, limit: usize, mut got: impl FnMut(usize)) -> Res<(u16, Vec<u8>, bool)> {
        let status = self.line()?;
        let Some(code) = status.strip_prefix("HTTP/1.").and_then(|s| s.get(2..5)?.parse().ok()) else {
            bail!("{}: unexpected reply", self.host);
        };
        let (mut len, mut chunked, mut keep) = (None, false, status.starts_with("HTTP/1.1"));
        loop {
            let line = self.line()?;
            let Some((k, v)) = line.split_once(':') else {
                if line.is_empty() {
                    break;
                }
                continue;
            };
            let v = v.trim();
            if k.eq_ignore_ascii_case("content-length") {
                len = Some(v.parse::<usize>()?);
            } else if k.eq_ignore_ascii_case("transfer-encoding") {
                chunked = v.eq_ignore_ascii_case("chunked");
            } else if k.eq_ignore_ascii_case("location") {
                self.location = v.to_string();
            } else if k.eq_ignore_ascii_case("connection") {
                keep = !v.eq_ignore_ascii_case("close");
            }
        }
        let mut body = Vec::new();
        if chunked {
            loop {
                let line = self.line()?;
                let n = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)?;
                self.body(&mut body, n, limit, &mut got)?;
                self.line()?;
                if n == 0 {
                    break;
                }
            }
        } else if let Some(n) = len {
            self.body(&mut body, n, limit, &mut got)?;
        } else {
            keep = false;
            self.r.by_ref().take(limit as u64).read_to_end(&mut body)?;
        }
        Ok((code, body, keep))
    }

    fn body(&mut self, out: &mut Vec<u8>, mut n: usize, limit: usize, got: &mut impl FnMut(usize)) -> Res {
        if out.len().saturating_add(n) > limit {
            bail!("{}: the reply is too large", self.host);
        }
        out.reserve_exact(n);
        while n > 0 {
            let part = self.r.fill_buf()?;
            let k = part.len().min(n);
            if k == 0 {
                bail!("{}: the connection was cut", self.host);
            }
            out.extend_from_slice(&part[..k]);
            self.r.consume(k);
            n -= k;
            got(k);
        }
        Ok(())
    }
}

/// Fetches one document of at most 256 MB over TLS.
pub fn get(host: &str, path: &str) -> Res<Vec<u8>> {
    let mut c = Conn::open(host, true)?;
    c.send(path)?;
    match c.recv(256 << 20, |_| {})? {
        (200, body, _) => Ok(body),
        (code, ..) => bail!("{host} answered with HTTP {code}"),
    }
}

/// Requests a web address. The last item is where the reply points to, if anywhere.
fn request(url: &str) -> Res<(u16, Vec<u8>, String)> {
    let Some((scheme, rest)) = url.split_once("://").filter(|u| ["https", "http"].contains(&u.0)) else {
        bail!("unexpected address: {url}");
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let mut c = Conn::open(host, scheme == "https")?;
    c.agent = SELF;
    c.send(&format!("/{path}"))?;
    let (code, body, _) = c.recv(64 << 20, |_| {})?;
    Ok((code, body, c.location))
}

/// The address `url` leads to, without going there.
pub fn redirect(url: &str) -> Res<String> {
    match request(url)? {
        (301..=308, _, to) if !to.is_empty() => Ok(to),
        (code, ..) => bail!("{url} answered with HTTP {code}"),
    }
}

/// Downloads a file, wherever it was moved to.
pub fn fetch(url: &str) -> Res<Vec<u8>> {
    let mut at = url.to_string();
    for _ in 0..5 {
        match request(&at)? {
            (200, body, _) => return Ok(body),
            (301..=308, _, to) if url.starts_with("https:") && !to.starts_with("https:") => {
                bail!("{url} leads to an insecure address: {to}")
            }
            (301..=308, _, to) => at = to,
            (code, ..) => bail!("{url} answered with HTTP {code}"),
        }
    }
    bail!("{url} leads nowhere")
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    /// Needs the network and the openssl program: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn certificates_are_checked() {
        let get = |host: &str| super::get(host, "/").map_err(|e| e.0);
        super::get("api.steampowered.com", "/ISteamWebAPIUtil/GetServerInfo/v1/").map_err(|e| e.0).unwrap();

        // A genuine certificate, but the server is addressed by a name it does not cover.
        let addr = ("cache1-fra2.steamcontent.com", 443);
        let ip = std::net::ToSocketAddrs::to_socket_addrs(&addr).unwrap().find(|a| a.is_ipv4()).unwrap();
        let e = get(&ip.to_string()).expect_err("a wrong name must be refused");
        assert!(e.contains("invalid peer certificate"), "{e}");

        // The right name, but nobody vouches for it.
        let dir = std::env::temp_dir().join(format!("steamgrab-test-{}-tls", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let openssl = |args: &str| {
            let mut c = Command::new("openssl");
            c.args(args.split(' ')).current_dir(&dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            c
        };
        let make = "req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout k -out c -days 2 \
                    -subj /CN=localhost -addext subjectAltName=DNS:localhost";
        assert!(openssl(make).status().unwrap().success());
        let mut server = openssl("s_server -tls1_3 -port 18444 -cert c -key k -www").spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let r = get("localhost:18444");
        server.kill().unwrap();
        server.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let e = r.expect_err("a self-signed certificate must be refused");
        assert!(e.contains("invalid peer certificate"), "{e}");
    }
}
