//! Connection to a Steam connection manager (CM) over a TLS WebSocket.
//!
//! The older TCP protocol still answers, but refuses every log-on.

use crate::bail;
use crate::err::{Context, Error, Res};
use crate::http;
use crate::kv::Kv;
use crate::pb::{self, Fields, Pb};
use crate::sys::random_array;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};

const PROTO: u32 = 0x8000_0000;
const PROTOCOL_VERSION: u64 = 65581;

const MULTI: u32 = 1;
const SERVICE_RESPONSE: u32 = 147;
const SERVICE_CALL: u32 = 151;
const LOGON_RESPONSE: u32 = 751;
const LOGGED_OFF: u32 = 757;
const DEPOT_KEY: u32 = 5438;
const LOGON: u32 = 5514;
const PICS_INFO: u32 = 8903;
const PICS_TOKEN: u32 = 8905;
const SERVICE_CALL_ANON: u32 = 9804;
const HELLO: u32 = 9805;

pub const OK: u64 = 1;

pub struct Cm {
    s: http::Stream,
    pub steamid: u64,
    session: u64,
    job: u64,
    logged_on: bool,
    queue: VecDeque<Msg>,
}

struct Msg {
    kind: u32,
    header: Vec<u8>,
    body: Vec<u8>,
}

/// Explains Steam's result codes.
pub fn result_text(code: u64) -> String {
    let s = match code {
        5 => "wrong user name or password",
        15 => "access denied",
        16 => "Steam took too long to answer",
        20 | 48 | 10 => "Steam is busy right now, try again in a moment",
        26 | 27 => "the saved login has expired",
        65 | 88 => "wrong Steam Guard code",
        84 | 87 => "too many attempts, Steam wants you to wait a while",
        43 => "the account is disabled",
        _ => return format!("Steam error {code}"),
    };
    s.to_string()
}

pub struct Game {
    pub id: u32,
    pub name: String,
    /// Shared by someone else in the Steam Family.
    pub family: bool,
}

/// A manifest the account should fetch.
pub struct Ask {
    pub app: u32,
    pub depot: u32,
    pub gid: u64,
}

#[derive(Default)]
pub struct Permit {
    /// `None` when the account may not have this depot.
    pub key: Option<[u8; 32]>,
    /// Good for a few minutes; 0 when it is denied.
    pub code: u64,
}

impl Cm {
    pub fn connect() -> Res<Cm> {
        let list = http::get("api.steampowered.com", "/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&format=vdf");
        let list = Kv::parse(&String::from_utf8_lossy(&list.context("cannot reach Steam")?));
        let servers = list.at(&["response", "serverlist"]).kids.iter().filter(|s| s.at(&["type"]).text == "websockets");
        let mut last = Error("Steam offers no server to connect to".into());
        for server in servers.take(6) {
            match Self::connect_to(&server.at(&["endpoint"]).text) {
                Ok(cm) => return Ok(cm),
                Err(e) => last = e,
            }
        }
        Err(last).context("cannot connect to Steam")
    }

    fn connect_to(host: &str) -> Res<Cm> {
        let mut s = http::connect(host, true)?;
        let key = crate::auth::base64(&random_array::<16>());
        let hello = format!(
            "GET /cmsocket/ HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        s.write_all(hello.as_bytes())?;
        // Byte by byte, so that no message behind the header is swallowed. TLS buffers anyway.
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            s.read_exact(&mut b).context(host)?;
            head.push(b[0]);
            if head.len() > 16 << 10 {
                break;
            }
        }
        if !head.starts_with(b"HTTP/1.1 101") {
            bail!("{host} refused the connection");
        }
        let mut cm = Cm { s, steamid: 0, session: 0, job: 0, logged_on: false, queue: VecDeque::new() };
        cm.send(HELLO, Pb::default(), Pb::default().num(1, PROTOCOL_VERSION))?;
        Ok(cm)
    }

    /// Writes one WebSocket frame.
    fn write(&mut self, opcode: u8, data: &[u8]) -> Res {
        let mut out = vec![0x80 | opcode];
        match data.len() {
            n @ 0..126 => out.push(0x80 | n as u8),
            n @ 126..65536 => {
                out.push(0x80 | 126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                out.push(0x80 | 127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        let mask: [u8; 4] = random_array();
        out.extend_from_slice(&mask);
        out.extend(data.iter().zip(mask.iter().cycle()).map(|(b, m)| b ^ m));
        self.s.write_all(&out)?;
        Ok(self.s.flush()?)
    }

    /// Reads one WebSocket message, answering pings on the way.
    fn read(&mut self) -> Res<Vec<u8>> {
        const LOST: &str = "Steam closed the connection";
        let mut msg = Vec::new();
        loop {
            let mut head = [0; 2];
            self.s.read_exact(&mut head).context(LOST)?;
            let mut len = (head[1] & 127) as u64;
            if len >= 126 {
                let mut b = [0; 8];
                self.s.read_exact(&mut b[if len == 126 { 6 } else { 0 }..]).context(LOST)?;
                len = u64::from_be_bytes(b);
            }
            if len + msg.len() as u64 > 64 << 20 || head[1] & 128 != 0 {
                bail!("unexpected data from Steam");
            }
            let at = msg.len();
            msg.resize(at + len as usize, 0);
            self.s.read_exact(&mut msg[at..]).context(LOST)?;
            match head[0] & 15 {
                0..=2 if head[0] & 128 != 0 => return Ok(msg),
                0..=2 => {}
                8 => bail!("{LOST}"),
                op => {
                    let control = msg.split_off(at);
                    if op == 9 {
                        self.write(10, &control)?;
                    }
                }
            }
        }
    }

    fn enqueue(&mut self, data: &[u8]) -> Res {
        let word = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
        let Some(kind) = word(0) else { return Ok(()) };
        if kind & PROTO == 0 {
            return Ok(()); // an old format nothing here needs
        }
        let kind = kind & !PROTO;
        let cut = || data.get(8..)?.split_at_checked(word(4)? as usize);
        let Some((header, body)) = cut() else { bail!("damaged data from Steam") };
        if kind != MULTI {
            self.queue.push_back(Msg { kind, header: header.to_vec(), body: body.to_vec() });
            return Ok(());
        }
        let mut inner = pb::bytes(body, 2);
        let unzipped;
        if pb::num(body, 1) > 0 {
            unzipped = codec::gunzip(inner, 256 << 20).ok_or("damaged data from Steam")?;
            inner = &unzipped;
        }
        while let Some((len, rest)) = inner.split_first_chunk::<4>() {
            let Some((one, rest)) = rest.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
            self.enqueue(one)?;
            inner = rest;
        }
        Ok(())
    }

    /// Next message that passes `want`; others are dropped.
    fn wait(&mut self, want: impl Fn(&Msg) -> bool) -> Res<Msg> {
        loop {
            while let Some(m) = self.queue.pop_front() {
                if want(&m) {
                    return Ok(m);
                }
                if m.kind == LOGGED_OFF {
                    bail!("Steam ended the session: {}", result_text(pb::num(&m.body, 1)));
                }
            }
            let data = self.read()?;
            self.enqueue(&data)?;
        }
    }

    fn send(&mut self, kind: u32, mut header: Pb, body: Pb) -> Res {
        if self.steamid != 0 {
            header = header.fixed64(1, self.steamid).num(2, self.session);
        }
        let mut m = (kind | PROTO).to_le_bytes().to_vec();
        m.extend_from_slice(&(header.0.len() as u32).to_le_bytes());
        m.extend_from_slice(&header.0);
        m.extend_from_slice(&body.0);
        self.write(2, &m)
    }

    fn reply(&mut self, kind: u32) -> Res<Msg> {
        let job = self.job;
        self.wait(|m| m.kind == kind && pb::num(&m.header, 11) == job)
    }

    /// Sends a request and waits for the reply, whose number is always one higher.
    fn request(&mut self, kind: u32, body: Pb) -> Res<Vec<u8>> {
        self.job += 1;
        self.send(kind, Pb::default().fixed64(10, self.job), body)?;
        Ok(self.reply(kind + 1)?.body)
    }

    /// Calls a service method and returns Steam's result code with the reply.
    pub fn call(&mut self, method: &str, body: Pb) -> Res<(u64, Vec<u8>)> {
        self.job += 1;
        let kind = if self.logged_on { SERVICE_CALL } else { SERVICE_CALL_ANON };
        self.send(kind, Pb::default().fixed64(10, self.job).bytes(12, method), body)?;
        let m = self.reply(SERVICE_RESPONSE)?;
        Ok((pb::num(&m.header, 13), m.body))
    }

    pub fn call_ok(&mut self, method: &str, body: Pb) -> Res<Vec<u8>> {
        match self.call(method, body)? {
            (OK, body) => Ok(body),
            (code, _) => Err(Error(result_text(code))),
        }
    }

    /// Logs on with an account name and refresh token, or anonymously.
    pub fn log_on(&mut self, account: Option<(&str, &str)>) -> Res {
        let mut body = Pb::default().num(1, PROTOCOL_VERSION).num(7, crate::auth::OS_TYPE).bytes(6, "english");
        self.session = 0;
        self.steamid = 1 << 56 | 10 << 52; // public universe, anonymous user
        if let Some((name, token)) = account {
            self.steamid = 1 << 56 | 1 << 52 | 1 << 32; // public universe, individual, desktop
            // A login id of its own keeps a running Steam client logged on.
            let id = u32::from_le_bytes(random_array());
            // The machine id, a binary KeyValues object, made from the account name only.
            let mut machine = b"\0MessageObject\0".to_vec();
            for part in ["BB3", "FF2", "3B3"] {
                let h = crate::download::hex(&codec::sha1_parts(&[b"steamgrab", part.as_bytes(), name.as_bytes()]));
                machine.extend_from_slice(format!("\x01{part}\0{h}\0").as_bytes());
            }
            machine.extend_from_slice(&[8, 8]);
            body = body
                .num(2, id as u64)
                .num(8, 1)
                .bytes(11, Pb::default().fixed32(1, id).0)
                .bytes(30, machine)
                .bytes(50, name)
                .bytes(96, crate::auth::DEVICE)
                .num(102, 1)
                .bytes(108, token);
        }
        self.send(LOGON, Pb::default(), body)?;
        let m = self.wait(|m| m.kind == LOGON_RESPONSE)?;
        let code = pb::num(&m.body, 1);
        if code != OK {
            return Err(Error(result_text(code)));
        }
        self.steamid = pb::num(&m.header, 1);
        self.session = pb::num(&m.header, 2);
        self.logged_on = true;
        Ok(())
    }

    /// The app's public configuration.
    pub fn app_info(&mut self, app: u32) -> Res<Kv> {
        let r = self.request(PICS_TOKEN, Pb::default().num(2, app as u64))?;
        let token = Fields(&r).filter(|f| f.id == 3).find(|f| pb::num(f.bytes, 1) == app as u64);
        let token = token.map_or(0, |f| pb::num(f.bytes, 2));
        self.job += 1;
        let ask = Pb::default().num(1, app as u64).num(2, token);
        self.send(PICS_INFO, Pb::default().fixed64(10, self.job), Pb::default().bytes(2, ask.0))?;
        loop {
            let r = self.reply(PICS_INFO + 1)?.body;
            if let Some(f) = Fields(&r).find(|f| f.id == 1 && pb::num(f.bytes, 1) == app as u64) {
                let text = pb::bytes(f.bytes, 5);
                if !text.is_empty() {
                    let mut kv = Kv::parse(&String::from_utf8_lossy(text));
                    if !kv.kids.is_empty() {
                        return Ok(kv.kids.swap_remove(0));
                    }
                }
                bail!("Steam keeps the details of app {app} private");
            }
            if pb::num(&r, 6) == 0 {
                bail!("Steam does not know app {app}");
            }
        }
    }

    /// Asks for the keys of depots and for permission to fetch their manifests. Every answer
    /// takes a while, so all questions go out together.
    pub fn permits(&mut self, asks: &[Ask], branch: &str) -> Res<Vec<Permit>> {
        let mut out: Vec<Permit> = asks.iter().map(|_| Permit::default()).collect();
        let mut open = HashMap::new();
        for (i, a) in asks.iter().enumerate() {
            let (app, depot) = (a.app as u64, a.depot as u64);
            self.job += 1;
            open.insert(self.job, i);
            self.send(DEPOT_KEY, Pb::default().fixed64(10, self.job), Pb::default().num(1, depot).num(2, app))?;
            self.job += 1;
            open.insert(self.job, i);
            let header = Pb::default().fixed64(10, self.job).bytes(12, "ContentServerDirectory.GetManifestRequestCode#1");
            self.send(SERVICE_CALL, header, Pb::default().num(1, app).num(2, depot).num(3, a.gid).bytes(4, branch))?;
        }
        while !open.is_empty() {
            let m = self.wait(|m| open.contains_key(&pb::num(&m.header, 11)))?;
            let Some(i) = open.remove(&pb::num(&m.header, 11)) else { continue };
            if m.kind == DEPOT_KEY + 1 {
                if pb::num(&m.body, 1) == OK {
                    out[i].key = pb::bytes(&m.body, 3).try_into().ok();
                }
            } else if pb::num(&m.header, 13) == OK {
                out[i].code = pb::num(&m.body, 1);
            }
        }
        Ok(out)
    }

    /// The games of the account and of its Steam Family, by name.
    pub fn library(&mut self) -> Res<Vec<Game>> {
        let mut games = self.owned()?;
        match self.shared() {
            Ok(more) => {
                let own: HashSet<u32> = games.iter().map(|g| g.id).collect();
                games.extend(more.into_iter().filter(|g| !own.contains(&g.id)));
            }
            Err(e) => eprintln!("Steam did not list the games of your family: {}", e.0),
        }
        games.sort_by_cached_key(|g| g.name.to_lowercase());
        Ok(games)
    }

    fn owned(&mut self) -> Res<Vec<Game>> {
        // Names (2), free games that were played (3) and free licences (5), and
        // not only the games Steam has vetted for profiles (6, on by default).
        let ask = Pb::default().num(1, self.steamid).num(2, 1).num(3, 1).num(5, 1).num(6, 0);
        let r = self.call_ok("Player.GetOwnedGames#1", ask)?;
        let games = Fields(&r).filter(|f| f.id == 2);
        Ok(games.map(|f| Game { id: pb::num(f.bytes, 1) as u32, name: pb::text(f.bytes, 2), family: false }).collect())
    }

    /// What the others in the Steam Family share. Nothing when there is no family.
    fn shared(&mut self) -> Res<Vec<Game>> {
        let r = self.call_ok("FamilyGroups.GetFamilyGroupForUser#1", Pb::default().num(1, self.steamid))?;
        let family = pb::num(&r, 1);
        if family == 0 {
            return Ok(Vec::new());
        }
        let ask = Pb::default().fixed64(1, family).bytes(5, "english").fixed64(8, self.steamid);
        let r = self.call_ok("FamilyGroups.GetSharedLibraryApps#1", ask)?;
        // Some games are listed although they cannot be shared (10).
        let games = Fields(&r).filter(|f| f.id == 1 && pb::num(f.bytes, 10) == 0);
        Ok(games.map(|f| Game { id: pb::num(f.bytes, 1) as u32, name: pb::text(f.bytes, 6), family: true }).collect())
    }
}
