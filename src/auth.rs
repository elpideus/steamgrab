//! Logging in with a QR code or a password, and remembering the result.

use crate::bail;
use crate::cm::{self, Cm};
use crate::err::{Context, Error, Res};
use crate::pb::{self, Fields, Pb};
use crate::qr::Qr;
use crate::sys;
use crate::ui::style;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const DEVICE: &str = "SteamGrab";
/// Windows 10 or Linux, in Steam's numbering.
pub const OS_TYPE: u64 = if cfg!(windows) { 16 } else { -203i64 as u64 };

const EMAIL_CODE: u64 = 2;
const DEVICE_CODE: u64 = 3;
const DEVICE_CONFIRM: u64 = 4;
const EMAIL_CONFIRM: u64 = 5;

pub struct Session {
    pub account: String,
    pub token: String,
    /// Proof of an earlier Steam Guard check, which spares the next one.
    guard: String,
}

impl Session {
    pub fn load() -> Option<Session> {
        let text = std::fs::read_to_string(sys::config_dir()?.join("session")).ok()?;
        let mut it = text.lines().map(str::to_string);
        let s = Session { account: it.next()?, token: it.next()?, guard: it.next().unwrap_or_default() };
        (!s.account.is_empty()).then_some(s)
    }

    fn save(&self) -> Res {
        let Some(dir) = sys::config_dir() else { bail!("there is no home folder to save the login in") };
        std::fs::create_dir_all(&dir).context(dir.display())?;
        let text = format!("{}\n{}\n{}\n", self.account, self.token, self.guard);
        sys::write_private(&dir.join("session"), text.as_bytes()).context("cannot save the login")
    }

    /// Forgets the login. Steam is told as well, so that the token stops working.
    pub fn forget() -> Res {
        let Some(s) = Self::load() else { bail!("you are not logged in") };
        let revoke = || {
            let mut cm = Cm::connect()?;
            cm.log_on(Some((&s.account, &s.token)))?;
            cm.call_ok("Authentication.RevokeToken#1", Pb::default().bytes(1, &s.token).num(2, 1))
        };
        let told = revoke().is_ok();
        if let Some(dir) = sys::config_dir() {
            std::fs::remove_file(dir.join("session"))?;
        }
        eprintln!("Logged out {}.", s.account);
        if !told {
            eprintln!("Steam could not be told; you can also remove \"{DEVICE}\" under Steam Guard > Authorized devices.");
        }
        Ok(())
    }
}

fn device() -> Vec<u8> {
    Pb::default().bytes(1, DEVICE).num(2, 1).num(3, OS_TYPE).0
}

fn show_qr(url: &str, again: bool) {
    let Some(qr) = Qr::new(url) else { return eprintln!("Open this link on your phone: {url}") };
    if again {
        // Draw over the previous code: its rows plus the line below it.
        eprint!("\x1b[{}A\r\x1b[J", (qr.size + 6).div_ceil(2) + 1);
    }
    eprint!("{}", qr.render());
    eprintln!("Waiting for you to approve the login in the app...");
}

pub fn with_qr() -> Res {
    let mut cm = Cm::connect()?;
    let ask = Pb::default().bytes(3, device()).bytes(4, "Client");
    let r = cm.call_ok("Authentication.BeginAuthSessionViaQR#1", ask).context("Steam gave no QR code")?;
    eprintln!("Open the Steam app on your phone, tap the Steam Guard shield and scan this code:\n");
    show_qr(&pb::text(&r, 2), false);
    let start = Login { client: pb::num(&r, 1), request: pb::bytes(&r, 3).to_vec(), interval: seconds(&r, 4) };
    start.finish(cm, None)
}

pub fn with_password(name: &str) -> Res {
    let mut cm = Cm::connect()?;
    let Some(password) = sys::ask(&format!("Password for {name}: "), true).filter(|p| !p.is_empty()) else {
        bail!("no password given");
    };
    let r = cm.call_ok("Authentication.GetPasswordRSAPublicKey#1", Pb::default().bytes(1, name))?;
    let secret = encrypt_password(&pb::text(&r, 1), &pb::text(&r, 2), &password);
    drop(password);
    let secret = secret.ok_or("Steam sent an unusable key")?;
    let guard = Session::load().filter(|s| s.account.eq_ignore_ascii_case(name)).map_or(String::new(), |s| s.guard);
    let ask = Pb::default()
        .bytes(2, name)
        .bytes(3, secret)
        .num(4, pb::num(&r, 3))
        .num(5, 1)
        .num(7, 1)
        .bytes(8, "Client")
        .bytes(9, device())
        .bytes(10, guard);
    let r = cm.call_ok("Authentication.BeginAuthSessionViaCredentials#1", ask).context("login failed")?;
    let steamid = pb::num(&r, 5);
    let login = Login { client: pb::num(&r, 1), request: pb::bytes(&r, 2).to_vec(), interval: seconds(&r, 3) };

    let ways: Vec<_> = Fields(&r).filter(|f| f.id == 4).map(|f| (pb::num(f.bytes, 1), pb::text(f.bytes, 2))).collect();
    let has = |kind| ways.iter().find(|w| w.0 == kind);
    if has(DEVICE_CONFIRM).is_some() || has(EMAIL_CONFIRM).is_some() {
        let place = if has(DEVICE_CONFIRM).is_some() { "Steam app on your phone" } else { "email from Steam" };
        eprintln!("Approve the login in the {place}.");
    }
    let (kind, prompt) = if has(DEVICE_CODE).is_some() {
        (DEVICE_CODE, "Or type the code from the app: ".to_string())
    } else if let Some((_, domain)) = has(EMAIL_CODE) {
        (EMAIL_CODE, format!("Code from the email Steam sent to your {domain} address: "))
    } else {
        return login.finish(cm, None);
    };
    login.finish(cm, Some(Code { kind, prompt, steamid }))
}

/// Hex modulus and exponent in, base64 out, as the login service wants it.
fn encrypt_password(modulus: &str, exponent: &str, password: &str) -> Option<String> {
    let n: Option<Vec<u8>> =
        (0..modulus.len() / 2).map(|i| u8::from_str_radix(modulus.get(i * 2..i * 2 + 2)?, 16).ok()).collect();
    let e = u32::from_str_radix(exponent, 16).ok()?;
    Some(base64(&codec::encrypt_pkcs1(&n?, e, password.as_bytes(), sys::random)?))
}

pub fn base64(data: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let v = c.iter().fold(0u32, |v, &b| v << 8 | b as u32) << (8 * (3 - c.len()));
        for i in 0..4 {
            s.push(if i <= c.len() { SET[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// A `float` number of seconds between polls.
fn seconds(msg: &[u8], field: u32) -> Duration {
    let v = f32::from_bits(pb::num(msg, field) as u32);
    Duration::from_secs_f32(if (1.0..=30.0).contains(&v) { v } else { 5.0 })
}

struct Login {
    client: u64,
    request: Vec<u8>,
    interval: Duration,
}

struct Code {
    kind: u64,
    prompt: String,
    steamid: u64,
}

impl Login {
    /// Polls until the login is approved, taking a typed Steam Guard code along the way.
    fn finish(mut self, mut cm: Cm, code: Option<Code>) -> Res {
        let (tx, typed) = mpsc::channel();
        let (again, wanted) = mpsc::channel::<()>();
        if let Some(c) = &code {
            let prompt = c.prompt.clone();
            // Reading blocks, and the approval may come from the phone instead.
            std::thread::spawn(move || {
                while let Some(line) = sys::ask(&prompt, false) {
                    if tx.send(line).is_err() || wanted.recv().is_err() {
                        break;
                    }
                }
            });
        }
        let start = Instant::now();
        let mut next = Instant::now() + self.interval;
        loop {
            let pause = next.saturating_duration_since(Instant::now());
            let line = match &code {
                Some(_) => typed.recv_timeout(pause).ok(),
                None => None,
            };
            if let (Some(c), Some(line)) = (&code, line) {
                let ask =
                    Pb::default().num(1, self.client).fixed64(2, c.steamid).bytes(3, line.trim().to_uppercase()).num(4, c.kind);
                let (result, _) = cm.call("Authentication.UpdateAuthSessionWithSteamGuardCode#1", ask)?;
                // 29: the same code was sent twice, which means that the first one worked.
                if result != cm::OK && result != 29 {
                    eprintln!("{}", style("31", &cm::result_text(result)));
                    if result == 84 || result == 87 {
                        bail!("login failed");
                    }
                    let _ = again.send(());
                    continue;
                }
            } else {
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
            next = Instant::now() + self.interval;
            let ask = || Pb::default().num(1, self.client).bytes(2, &self.request);
            const POLL: &str = "Authentication.PollAuthSessionStatus#1";
            let (result, r) = match cm.call(POLL, ask()) {
                Ok(x) => x,
                // Steam drops connections that idle before the login; the attempt itself lives on.
                Err(_) => {
                    cm = Cm::connect()?;
                    cm.call(POLL, ask())?
                }
            };
            if result != cm::OK {
                let why =
                    if matches!(result, 9 | 27) { "it was declined or took too long".into() } else { cm::result_text(result) };
                return Err(Error(why)).context("login failed");
            }
            if pb::num(&r, 1) != 0 {
                self.client = pb::num(&r, 1);
            }
            let url = pb::text(&r, 2);
            if !url.is_empty() {
                show_qr(&url, true);
            }
            let token = pb::text(&r, 3);
            if !token.is_empty() {
                let s = Session { account: pb::text(&r, 6), token, guard: pb::text(&r, 7) };
                s.save()?;
                eprintln!("\nLogged in as {}. The login is remembered on this computer.", style("1", &s.account));
                return Ok(());
            }
            if start.elapsed() > Duration::from_secs(300) {
                bail!("login failed: nobody approved it in time");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Needs the network: `cargo test -- --ignored`. Asks for a public key only.
    #[test]
    #[ignore]
    fn steam_key_encrypts_a_password() {
        let mut cm = super::Cm::connect().map_err(|e| e.0).unwrap();
        let ask = super::Pb::default().bytes(1, "steamgrab_nobody");
        let r = cm.call_ok("Authentication.GetPasswordRSAPublicKey#1", ask).map_err(|e| e.0).unwrap();
        let (n, e) = (super::pb::text(&r, 1), super::pb::text(&r, 2));
        assert_eq!((n.len(), &*e), (512, "010001"));
        assert_eq!(super::encrypt_password(&n, &e, "not a password").unwrap().len(), 344);
    }

    #[test]
    fn base64_padding() {
        let b = |s: &str| super::base64(s.as_bytes());
        assert_eq!((b(""), b("f"), b("fo"), b("foo")), ("".into(), "Zg==".into(), "Zm8=".into(), "Zm9v".into()));
    }
}
