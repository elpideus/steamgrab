//! Runs whole downloads against a fake content server inside the test process.

use super::*;
use crate::manifest::EXECUTABLE;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;

#[test]
fn globs() {
    let g = |p: &str, s: &str| glob(p.as_bytes(), s.as_bytes());
    assert!(g("*.EXE", "bin/game.exe") && g("bin/*", "bin/a/b") && g("game.???", "x/game.exe"));
    assert!(!g("*.dll", "bin/game.exe") && !g("bin/*.dll", "game.dll") && !g("", "a"));
}

const KEY: [u8; 32] = [42; 32];

#[derive(Clone, Copy, PartialEq)]
enum Mood {
    Healthy,
    /// Drops connections, answers with errors and damages data, in turns.
    Flaky,
    /// Always sends damaged data.
    Broken,
    /// Reads requests, but never answers.
    Silent,
    /// Stops delivering after this many chunks.
    DiesAfter(u64),
}

struct Cdn {
    host: String,
    chunks: Mutex<HashMap<String, Vec<u8>>>,
    served: AtomicU64,
    asked: AtomicU64,
    mood: Mutex<Mood>,
}

impl Cdn {
    fn start() -> Arc<Cdn> {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let cdn = Arc::new(Cdn {
            host: l.local_addr().unwrap().to_string(),
            chunks: Mutex::default(),
            served: AtomicU64::new(0),
            asked: AtomicU64::new(0),
            mood: Mutex::new(Mood::Healthy),
        });
        let c = cdn.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let c = c.clone();
                std::thread::spawn(move || c.serve(s));
            }
        });
        cdn
    }

    fn serve(&self, s: TcpStream) -> Option<()> {
        let mut r = BufReader::new(s.try_clone().ok()?);
        let mut w = s;
        loop {
            let mut path = String::new();
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some(p) = line.strip_prefix("GET ") {
                    path = p.split(' ').next()?.to_string();
                }
            }
            let n = self.asked.fetch_add(1, Relaxed);
            let body = self.chunks.lock().unwrap().get(&path).cloned();
            let mut body = body.unwrap_or_default();
            let mut status = if body.is_empty() { 404 } else { 200 };
            match *self.mood.lock().unwrap() {
                Mood::Healthy => {}
                Mood::Flaky => match n % 7 {
                    0 => return None,
                    1 => status = 503,
                    2 => body[20] ^= 1,
                    3 => {
                        // Promise more than is sent.
                        write!(w, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).ok()?;
                        w.write_all(&body[..body.len() / 2]).ok()?;
                        return None;
                    }
                    4 => {
                        write!(w, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n", body.len()).ok()?;
                        w.write_all(&body).ok()?;
                        w.write_all(b"\r\n0\r\n\r\n").ok()?;
                        continue;
                    }
                    5 => {
                        write!(w, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).ok()?;
                        w.write_all(&body).ok()?;
                        return None;
                    }
                    _ => {}
                },
                Mood::Silent => continue,
                Mood::Broken => body[40] ^= 1,
                Mood::DiesAfter(k) if n >= k => status = 500,
                Mood::DiesAfter(_) => {}
            }
            if status == 200 {
                self.served.fetch_add(1, Relaxed);
            } else {
                body.clear();
            }
            write!(w, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n", body.len()).ok()?;
            w.write_all(&body).ok()?;
        }
    }

    /// Adds a depot whose files consist of the given chunks.
    fn depot(&self, id: u32, files: &[(&str, u32, &[Vec<u8>])]) -> Depot {
        let mut m = Manifest { depot: id, gid: 1, ..Manifest::default() };
        for (path, flags, parts) in files {
            let mut f = File { path: path.to_string(), flags: *flags, sha: codec::sha1(&parts.concat()), ..File::default() };
            for p in *parts {
                // An uncompressed zip member is the simplest container Steam uses.
                let mut raw = b"PK\x03\x04".to_vec();
                raw.extend_from_slice(&[0; 26]);
                raw.extend_from_slice(p);
                let sha = codec::sha1(p);
                let packed = Aes::new(&KEY).encrypt(&[5; 16], &raw);
                f.chunks.push(Chunk { sha, off: f.size, len: p.len() as u32, packed: packed.len() as u32 });
                f.size += p.len() as u64;
                self.chunks.lock().unwrap().insert(format!("/depot/{id}/chunk/{}", hex(&sha)), packed);
            }
            m.files.push(f);
        }
        Depot { id, key: KEY, manifest: m }
    }
}

/// A folder that disappears with the test.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let p = std::env::temp_dir().join(format!("steamgrab-test-{}-{name}", std::process::id()));
        fs::create_dir_all(&p).unwrap();
        Temp(p)
    }

    fn read(&self, p: &str) -> Vec<u8> {
        fs::read(self.0.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Pseudo-random data, so that every chunk differs.
fn blob(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

fn config(t: &Temp, c: &Cdn) -> Config {
    Config {
        dir: t.0.clone(),
        verify: false,
        conns: 4,
        servers: vec![c.host.clone()],
        https: false,
        fold_case: true,
        only: Vec::new(),
        others: Vec::new(),
    }
}

#[test]
fn install_then_nothing_to_do() {
    let (t, c) = (Temp::new("install"), Cdn::start());
    let (a, b) = (blob(1, 70_000), blob(2, 500));
    let shared = blob(3, 900);
    let base = c.depot(
        1,
        &[
            ("Data", DIRECTORY, &[]),
            ("Data/big.bin", 0, &[a.clone(), b.clone(), a.clone()]),
            ("run.sh", EXECUTABLE, std::slice::from_ref(&b)),
            ("empty", 0, &[]),
            ("Data/both.txt", 0, &[blob(9, 300)]),
        ],
    );
    let extra =
        c.depot(2, &[("data/BOTH.txt", 0, std::slice::from_ref(&shared)), ("DATA/more.bin", 0, std::slice::from_ref(&shared))]);
    let mut depots = [base, extra];
    let s = run(&mut depots, &config(&t, &c)).map_err(|e| e.0).unwrap();
    assert_eq!(t.read("Data/big.bin"), [&a[..], &b, &a].concat());
    assert_eq!((t.read("run.sh"), t.read("empty")), (b, vec![]));
    // The later depot wins, and all spellings of the folder end up in one.
    assert_eq!((t.read("Data/BOTH.txt"), t.read("Data/more.bin")), (shared.clone(), shared));
    // Names are compared as listed, because Windows also finds them in another case.
    let list = |p: &str| {
        let mut v: Vec<_> = fs::read_dir(t.0.join(p)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    };
    assert_eq!(list(""), [STATE_DIR, "Data", "empty", "run.sh"]);
    assert_eq!(list("Data"), ["BOTH.txt", "big.bin", "more.bin"]);
    // a, b and the shared chunk: equal content is fetched once.
    assert_eq!((c.served.load(Relaxed), s.files), (3, 5));
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(t.0.join("run.sh")).unwrap().permissions()) & 0o111, 0o111);

    let s = run(&mut depots, &config(&t, &c)).map_err(|e| e.0).unwrap();
    assert_eq!((s.fetched, s.reused, c.served.load(Relaxed)), (0, 0, 3));
}

#[test]
fn repairs_only_what_is_damaged() {
    let (t, c) = (Temp::new("repair"), Cdn::start());
    let parts: Vec<_> = (0..20).map(|i| blob(i + 10, 5000)).collect();
    let mut d = [c.depot(1, &[("f", 0, &parts), ("g", 0, &parts[..3])])];
    run(&mut d, &config(&t, &c)).map_err(|e| e.0).unwrap();
    let mut f = t.read("f");
    f[5000 * 7 + 3] ^= 1;
    fs::write(t.0.join("f"), &f).unwrap();
    // Same size, so only --verify notices.
    assert_eq!(run(&mut d, &config(&t, &c)).map_err(|e| e.0).unwrap().fetched, 0);
    let before = c.served.load(Relaxed);
    run(&mut d, &Config { verify: true, ..config(&t, &c) }).map_err(|e| e.0).unwrap();
    assert_eq!((t.read("f"), c.served.load(Relaxed) - before), (parts.concat(), 1));
    // A file that is cut short or gone is noticed right away.
    fs::write(t.0.join("f"), &parts.concat()[..5000 * 18 + 1]).unwrap();
    fs::remove_file(t.0.join("g")).unwrap();
    run(&mut d, &config(&t, &c)).map_err(|e| e.0).unwrap();
    assert_eq!((t.read("f"), t.read("g")), (parts.concat(), parts[..3].concat()));
    assert_eq!(c.served.load(Relaxed) - before, 1 + 2 + 3);
}

#[test]
fn update_reuses_moved_chunks_and_removes_old_files() {
    let (t, c) = (Temp::new("update"), Cdn::start());
    let p: Vec<_> = (0..12).map(|i| blob(i + 50, 4000 + i as usize * 100)).collect();
    let mut old = [c.depot(1, &[("pak", 0, &p), ("gone/x", 0, &p[..1]), ("same", 0, &p[2..3])])];
    run(&mut old, &config(&t, &c)).map_err(|e| e.0).unwrap();
    fs::write(t.0.join("save.dat"), "mine").unwrap();
    // Insert one chunk in front, drop one, and swap two: everything else only moves.
    let new = blob(99, 3000);
    let mut q = vec![new.clone()];
    q.extend(p.iter().enumerate().filter(|x| x.0 != 5).map(|x| x.1.clone()));
    q.swap(2, 9);
    let mut now = [c.depot(1, &[("pak", 0, &q), ("same", 0, &p[2..3])])];
    let before = c.served.load(Relaxed);
    let s = run(&mut now, &config(&t, &c)).map_err(|e| e.0).unwrap();
    assert_eq!(t.read("pak"), q.concat());
    assert_eq!((c.served.load(Relaxed) - before, s.removed), (1, 1));
    assert!(!t.0.join("gone").exists() && t.0.join("save.dat").exists());
    let left: Vec<_> = fs::read_dir(t.0.join(STATE_DIR)).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["1.manifest"]);
    // Going back shrinks and shuffles the file again.
    run(&mut old, &config(&t, &c)).map_err(|e| e.0).unwrap();
    assert_eq!((t.read("pak"), t.read("gone/x")), (p.concat(), p[0].clone()));
}

#[test]
fn survives_a_flaky_server() {
    let (t, c) = (Temp::new("flaky"), Cdn::start());
    *c.mood.lock().unwrap() = Mood::Flaky;
    let p: Vec<_> = (0..60).map(|i| blob(i + 200, 3000)).collect();
    run(&mut [c.depot(1, &[("f", 0, &p)])], &config(&t, &c)).map_err(|e| e.0).unwrap();
    assert_eq!(t.read("f"), p.concat());
}

#[test]
fn does_not_wait_for_a_silent_server() {
    let (t, c, dead) = (Temp::new("silent"), Cdn::start(), Cdn::start());
    *dead.mood.lock().unwrap() = Mood::Silent;
    let p: Vec<_> = (0..60).map(|i| blob(i + 400, 3000)).collect();
    let cfg = Config { servers: vec![dead.host.clone(), c.host.clone()], ..config(&t, &c) };
    let s = run(&mut [c.depot(1, &[("f", 0, &p)])], &cfg).map_err(|e| e.0).unwrap();
    assert_eq!(t.read("f"), p.concat());
    assert!(dead.asked.load(Relaxed) > 0, "the silent server was not even asked");
    // The time limit of a connection is 20 seconds.
    assert!(s.time < Duration::from_secs(5), "took {:?}", s.time);
}

#[test]
#[cfg(unix)]
fn programs_without_the_flag_can_be_started() {
    use std::os::unix::fs::PermissionsExt;
    let (t, c) = (Temp::new("programs"), Cdn::start());
    let elf = [b"\x7FELF".to_vec(), blob(1, 100)];
    let files: [(&str, u32, &[Vec<u8>]); 4] =
        [("game", 0, &elf), ("go.sh", 0, &[b"#!/bin/sh\n".to_vec()]), ("data", 0, &[blob(2, 90)]), ("tiny", 0, &[b"#".to_vec()])];
    run(&mut [c.depot(1, &files)], &config(&t, &c)).map_err(|e| e.0).unwrap();
    let on = |p: &str| fs::metadata(t.0.join(p)).unwrap().permissions().mode() & 0o111 == 0o111;
    assert_eq!([on("game"), on("go.sh"), on("data"), on("tiny")], [true, true, false, false]);
}

#[test]
fn gives_up_on_bad_data_and_continues_later() {
    let (t, c) = (Temp::new("broken"), Cdn::start());
    let p: Vec<_> = (0..40).map(|i| blob(i + 300, 3000)).collect();
    let mut d = [c.depot(1, &[("f", 0, &p)])];
    *c.mood.lock().unwrap() = Mood::Broken;
    let e = run(&mut d, &config(&t, &c)).err().expect("damaged data must not be accepted");
    assert!(e.0.contains("does not check out"), "{}", e.0);
    assert!(t.read("f").iter().all(|&b| b == 0), "unverified data reached the disk");

    c.asked.store(0, Relaxed);
    *c.mood.lock().unwrap() = Mood::DiesAfter(15);
    assert!(run(&mut d, &config(&t, &c)).is_err());
    *c.mood.lock().unwrap() = Mood::Healthy;
    let before = c.served.load(Relaxed);
    let s = run(&mut d, &config(&t, &c)).map_err(|e| e.0).unwrap();
    assert_eq!(t.read("f"), p.concat());
    let again = c.served.load(Relaxed) - before;
    assert!(again < 40 && s.reused > 0, "{again} chunks were fetched again");
}

#[test]
fn partial_installs_grow() {
    let (t, c) = (Temp::new("only"), Cdn::start());
    let (a, b) = (blob(1, 100), blob(2, 200));
    let mut d = [c.depot(1, &[("a.txt", 0, std::slice::from_ref(&a)), ("b.bin", 0, std::slice::from_ref(&b))])];
    run(&mut d, &Config { only: vec!["*.TXT".into()], ..config(&t, &c) }).map_err(|e| e.0).unwrap();
    assert!(t.read("a.txt") == a && !t.0.join("b.bin").exists());
    run(&mut d, &Config { only: vec!["*.bin".into()], ..config(&t, &c) }).map_err(|e| e.0).unwrap();
    assert!(t.read("a.txt") == a && t.read("b.bin") == b);
    let s = run(&mut d, &config(&t, &c)).map_err(|e| e.0).unwrap();
    assert_eq!((s.fetched, c.served.load(Relaxed)), (0, 2));
}

#[test]
#[cfg(unix)]
fn links_stay_inside() {
    let (t, c) = (Temp::new("links"), Cdn::start());
    let link = |path: &str, to: &str| {
        let mut d = c.depot(1, &[("lib/real", 0, &[blob(1, 10)]), (path, SYMLINK, &[])]);
        d.manifest.files[1].link = to.into();
        run(&mut [d], &config(&t, &c))
    };
    link("lib/l.so", "real").map_err(|e| e.0).unwrap();
    assert_eq!(t.read("lib/l.so"), blob(1, 10));
    link("a/b/l", "../../lib/real").map_err(|e| e.0).unwrap();
    for bad in ["/etc/passwd", "../../x", "a/../../../x"] {
        assert!(link("lib/bad", bad).is_err(), "{bad}");
    }
}

#[test]
fn languages_share_what_they_have_in_common() {
    let (t, c) = (Temp::new("languages"), Cdn::start());
    let p: Vec<_> = (0..12).map(|i| blob(i + 500, 4000 + i as usize)).collect();
    // The same names in every language, with a voice of its own in the middle of a pak.
    let version = |id: u32, voice: u32, base: &[Vec<u8>]| {
        let mut pak = base.to_vec();
        pak.insert(3, blob(voice, 5000));
        let names = [("Pak", 0, &pak[..]), ("Engine/run", EXECUTABLE, &base[4..6]), ("text", 0, &pak[3..4])];
        [c.depot(id, &names)]
    };
    let (mut en, mut fr, mut de) = (version(1, 901, &p), version(2, 902, &p), version(3, 903, &p));
    let dirs = ["english", "french", "german"].map(|l| t.0.join(l));
    let cfg = |n: usize| Config {
        dir: dirs[n].clone(),
        others: dirs.iter().filter(|d| **d != dirs[n]).cloned().chain([t.0.clone()]).collect(),
        ..config(&t, &c)
    };
    let go = |d: &mut [Depot], n: usize, verify: bool| {
        let before = c.served.load(Relaxed);
        let s = run(d, &Config { verify, ..cfg(n) }).map_err(|e| e.0).unwrap();
        for f in &d[0].manifest.files {
            let got = fs::read(dirs[n].join(&f.path)).unwrap();
            assert!(got.len() as u64 == f.size && codec::sha1(&got) == f.sha, "{n}: {}", f.path);
        }
        (c.served.load(Relaxed) - before, s)
    };
    assert_eq!(go(&mut en, 0, false).0, 13);
    let (served, s) = go(&mut fr, 1, false);
    let common: usize = p.iter().chain(&p[4..6]).map(|p| p.len()).sum();
    assert_eq!((served, s.copied, s.fetched > 5000), (1, common as u64, true));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(fs::metadata(dirs[1].join("Engine/run")).unwrap().permissions().mode() & 0o111 == 0o111);
    }

    // Damage in the other folders does not spread, and they stay as they are.
    for d in &dirs[..2] {
        let mut pak = fs::read(d.join("Pak")).unwrap();
        pak[100] ^= 1;
        fs::write(d.join("Pak"), pak).unwrap();
    }
    fs::remove_file(dirs[0].join("Engine/run")).unwrap();
    fs::remove_file(dirs[1].join("Engine/run")).unwrap();
    // The voice, the damaged chunk, and nothing twice: Pak still has what Engine/run lacks.
    assert_eq!(go(&mut de, 2, false).0, 2);

    // A repair takes the good copy next door.
    let (served, s) = go(&mut en, 0, true);
    assert_eq!((served, s.copied), (0, (p[0].len() + p[4].len() + p[5].len()) as u64));
    assert_eq!(go(&mut fr, 1, true).0, 0);

    // An update is only downloaded once.
    let mut q = p.clone();
    q[7] = blob(777, 6000);
    q[4] = blob(778, 100);
    let (mut en, mut fr) = (version(1, 901, &q), version(2, 902, &q));
    assert_eq!(go(&mut en, 0, false).0, 2);
    let (served, s) = go(&mut fr, 1, false);
    assert_eq!((served, s.copied), (0, 6000 + 100 + 100));
    let (served, s) = go(&mut fr, 1, false);
    assert_eq!((served, s.copied + s.reused + s.written), (0, 0));

    // Lists of unfinished downloads are not trusted, and an interrupted copy continues.
    fs::rename(dirs[0].join(".steamgrab/1.manifest"), dirs[0].join(".steamgrab/1.old")).unwrap();
    fs::remove_dir_all(&dirs[1]).unwrap();
    fs::remove_dir_all(&dirs[2]).unwrap();
    *c.mood.lock().unwrap() = Mood::Broken;
    assert!(run(&mut fr, &cfg(1)).is_err());
    *c.mood.lock().unwrap() = Mood::Healthy;
    go(&mut en, 0, false);
    assert_eq!(go(&mut fr, 1, false).0, 1);
}
