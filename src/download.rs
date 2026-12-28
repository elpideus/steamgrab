//! Brings a folder in line with a set of depot manifests.
//!
//! 1. Work out which files the folder should hold and which are already right.
//! 2. Check doubtful files chunk by chunk, and reuse old chunks that only moved.
//! 3. Fetch the rest: network threads feed a queue, CPU threads decrypt, unpack, check
//!    and write.
//!
//! Every chunk is verified before it is written, so an interrupted run continues where it
//! stopped by simply checking the files again.

use crate::bail;
use crate::err::{Context, Error, Res};
use crate::http::Conn;
use crate::manifest::{Chunk, DIRECTORY, File, Manifest, SYMLINK, Sha};
use crate::ui::Bar;
use codec::Aes;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Folder with the lists of installed files.
pub const STATE_DIR: &str = ".steamgrab";

/// Requests in flight per connection: enough to hide the round trip for small chunks...
const PIPELINE: usize = 8;
/// ...without hoarding large ones.
const PIPELINE_BYTES: u64 = 1 << 20;
/// How long the network may stay silent before giving up.
const PATIENCE: Duration = Duration::from_secs(60);

/// When nothing else is left to do, chunks are requested once more elsewhere if their
/// connection has been silent for this long. Some servers need many seconds to get at
/// chunks that nobody asked for recently.
const STALL: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1000 });

/// Wait after repeated trouble with a connection; doubles up to 64 times.
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 50 });

#[derive(Clone)]
pub struct Depot {
    pub id: u32,
    pub key: [u8; 32],
    pub manifest: Manifest,
}

pub struct Config {
    pub dir: PathBuf,
    /// Check every file instead of trusting the last finished run.
    pub verify: bool,
    pub conns: usize,
    pub servers: Vec<String>,
    /// Fetch chunks over HTTPS from the start.
    pub https: bool,
    /// Treat folders whose names differ only in case as one.
    pub fold_case: bool,
    /// Glob patterns; empty means everything.
    pub only: Vec<String>,
    /// Folders with other versions of the game, to copy from instead of downloading.
    pub others: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Summary {
    pub files: usize,
    pub fetched: u64,
    pub written: u64,
    pub reused: u64,
    /// Bytes taken from other folders.
    pub copied: u64,
    pub removed: usize,
    pub time: Duration,
}

struct Entry<'a> {
    depot: usize,
    file: &'a File,
    path: PathBuf,
    /// The same file as an earlier run left it, if known.
    old: Option<&'a File>,
}

/// An installed-files list. It is only trusted when the run that wrote it finished.
struct Installed {
    list: Manifest,
    trusted: bool,
}

// Where the data of a chunk is before downloading; other values are offsets in the old file.
const MISSING: u64 = u64::MAX;
const IN_PLACE: u64 = u64::MAX - 1;

pub fn run(depots: &mut [Depot], cfg: &Config) -> Res<Summary> {
    let start = Instant::now();
    let state = cfg.dir.join(STATE_DIR);
    fs::create_dir_all(&state).context(state.display())?;
    let installed = load_installed(&state);
    if cfg.fold_case {
        fold_case(&installed, depots);
    }
    let depots = &*depots;
    let mut known: HashMap<&str, Vec<(usize, &File)>> = HashMap::new();
    for (i, inst) in installed.iter().enumerate() {
        for f in &inst.list.files {
            known.entry(&f.path).or_default().push((i, f));
        }
    }

    // When depots share a path, the last one wins, as in Steam.
    let wanted = |path: &str| cfg.only.is_empty() || cfg.only.iter().any(|p| glob(p.as_bytes(), path.as_bytes()));
    let mut owner: HashMap<String, usize> = HashMap::new();
    let mut entries = Vec::new();
    let mut dirs: HashSet<PathBuf> = HashSet::new();
    for (d, depot) in depots.iter().enumerate().rev() {
        for f in depot.manifest.files.iter().filter(|f| wanted(&f.path)) {
            if f.flags & DIRECTORY != 0 {
                dirs.insert(cfg.dir.join(&f.path));
            } else if *owner.entry(f.path.to_lowercase()).or_insert(d) == d {
                let olds = known.get(&*f.path).map_or(&[][..], |v| v);
                let same = |o: &&(usize, &File)| installed[o.0].list.depot == depot.id;
                let old = olds.iter().find(same).or(olds.first()).map(|o| o.1);
                entries.push(Entry { depot: d, file: f, path: cfg.dir.join(&f.path), old });
            }
        }
    }
    entries.reverse();

    // Find out what is already there.
    let mut places: Vec<Option<Vec<AtomicU64>>> = Vec::with_capacity(entries.len());
    let (mut checks, mut check_bytes) = (Vec::new(), 0);
    for (i, e) in entries.iter().enumerate() {
        let f = e.file;
        if f.flags & SYMLINK != 0 {
            places.push(None);
            continue;
        }
        if let Some(parent) = e.path.parent()
            && !dirs.contains(parent)
        {
            dirs.insert(parent.to_path_buf());
        }
        let len = match fs::symlink_metadata(&e.path) {
            Ok(m) if m.is_file() => Some(m.len()),
            Ok(m) if m.is_dir() => bail!("{} is a folder, but should be a file", e.path.display()),
            Ok(_) => {
                fs::remove_file(&e.path)?;
                None
            }
            Err(_) => None,
        };
        let trusted = !cfg.verify
            && len == Some(f.size)
            && known.get(&*f.path).is_some_and(|v| v.iter().all(|o| installed[o.0].trusted && o.1.sha == f.sha));
        if trusted || len == Some(0) && f.size == 0 {
            places.push(None);
            continue;
        }
        if len.is_some_and(|n| n > 0) {
            checks.extend((0..f.chunks.len()).map(|c| (i, c)));
            check_bytes += f.size;
        }
        places.push(Some(f.chunks.iter().map(|_| AtomicU64::new(MISSING)).collect()));
    }
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    check(&entries, &places, &checks, check_bytes, cpus);

    // From here on files change, so the old lists become mere hints.
    let changed = places.iter().any(|p| p.is_some());
    if changed {
        for d in depots {
            let _ = fs::rename(state.join(format!("{}.manifest", d.id)), state.join(format!("{}.old", d.id)));
        }
    }
    for d in &dirs {
        fs::create_dir_all(d).context(d.display())?;
    }
    let mut sum = Summary { files: entries.len(), ..Summary::default() };
    for (e, place) in entries.iter().zip(&places) {
        if let Some(place) = place {
            sum.reused += prepare(e, place, &state.join("moving")).context(e.path.display())?;
        }
    }
    sum.copied = cfg.others.iter().map(|dir| borrow(&entries, &places, dir, cpus)).sum();
    let mut jobs: Vec<Job> = Vec::new();
    let mut by_sha: HashMap<Sha, usize> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        let Some(place) = &places[i] else { continue };
        for (c, at) in e.file.chunks.iter().zip(place) {
            if at.load(Relaxed) != MISSING {
                continue;
            }
            let to = Target { entry: i, off: c.off };
            let job = *by_sha.entry(c.sha).or_insert(jobs.len());
            if job < jobs.len() {
                jobs[job].more.push(to);
            } else {
                jobs.push(Job { depot: e.depot, sha: c.sha, len: c.len, packed: c.packed, to, more: Vec::new() });
            }
            sum.written += c.len as u64;
        }
    }
    drop(by_sha);
    sum.fetched = jobs.iter().map(|j| j.packed as u64).sum();
    if !jobs.is_empty() {
        if cfg.servers.is_empty() {
            bail!("Steam did not offer any content server");
        }
        Engine::new(jobs, &entries, depots, cfg, cpus).run(cpus)?;
    }
    for (e, place) in entries.iter().zip(&places) {
        finish(e, place.is_some()).context(e.path.display())?;
    }

    // Remove what the new version no longer has, then remember what is installed now.
    let ids: HashSet<u32> = depots.iter().map(|d| d.id).collect();
    let mut keep: HashSet<String> = depots.iter().flat_map(|d| &d.manifest.files).map(|f| f.path.to_lowercase()).collect();
    for i in installed.iter().filter(|i| !ids.contains(&i.list.depot)) {
        keep.extend(i.list.files.iter().map(|f| f.path.to_lowercase()));
    }
    let present: HashSet<&str> = entries.iter().map(|e| &*e.file.path).collect();
    for (d, depot) in depots.iter().enumerate() {
        let m = &depot.manifest;
        let mut now = Manifest { depot: m.depot, gid: m.gid, created: m.created, files: Vec::new() };
        now.files.extend(entries.iter().filter(|e| e.depot == d).map(|e| e.file.clone()));
        for f in installed.iter().filter(|i| i.list.depot == depot.id).flat_map(|i| &i.list.files) {
            if present.contains(&*f.path) {
                continue;
            }
            if wanted(&f.path) && !keep.contains(&f.path.to_lowercase()) {
                let path = cfg.dir.join(&f.path);
                sum.removed += fs::remove_file(&path).is_ok() as usize;
                // Fails, as intended, for folders that still hold something.
                path.ancestors().skip(1).take_while(|p| *p != cfg.dir).all(|p| fs::remove_dir(p).is_ok());
            } else if !wanted(&f.path) {
                now.files.push(f.clone());
            }
        }
        let (tmp, path) = (state.join("writing"), state.join(format!("{}.manifest", depot.id)));
        fs::write(&tmp, now.serialize())?;
        fs::rename(&tmp, &path)?;
        let _ = fs::remove_file(state.join(format!("{}.old", depot.id)));
    }
    sum.time = start.elapsed();
    Ok(sum)
}

/// Windows depots spell the same folder in different ways ("audio/sfx", "audio/SFX"). On a
/// case-sensitive disk that would tear the game apart, so the first spelling wins.
fn fold_case(installed: &[Installed], depots: &mut [Depot]) {
    fn fold(seen: &mut HashMap<String, String>, dir: &str) -> String {
        let low = dir.to_lowercase();
        if let Some(d) = seen.get(&low) {
            return d.clone();
        }
        let full = match dir.rsplit_once('/') {
            Some((parent, name)) => fold(seen, parent) + "/" + name,
            None => dir.to_string(),
        };
        seen.insert(low, full.clone());
        full
    }
    let mut seen = HashMap::new();
    for f in installed.iter().flat_map(|i| &i.list.files) {
        if let Some((dir, _)) = f.path.rsplit_once('/') {
            fold(&mut seen, dir);
        }
    }
    for f in depots.iter_mut().flat_map(|d| &mut d.manifest.files) {
        if f.flags & DIRECTORY != 0 {
            f.path = fold(&mut seen, &f.path);
        } else if let Some((dir, name)) = f.path.rsplit_once('/') {
            f.path = fold(&mut seen, dir) + "/" + name;
        }
    }
}

fn load_installed(state: &Path) -> Vec<Installed> {
    let mut out = Vec::new();
    for e in fs::read_dir(state).into_iter().flatten().flatten() {
        let trusted = match e.path().extension().and_then(|x| x.to_str()) {
            Some("manifest") => true,
            Some("old") => false,
            _ => continue,
        };
        if let Ok(list) = fs::read(e.path()).map_err(Error::from).and_then(|raw| Manifest::parse(&raw, None)) {
            out.push(Installed { list, trusted });
        }
    }
    out
}

/// Looks for the data of every chunk in `checks`, first where it belongs, then where the
/// previous version had it.
fn check(entries: &[Entry], places: &[Option<Vec<AtomicU64>>], checks: &[(usize, usize)], total: u64, cpus: usize) {
    on_all_cpus("Checking   ", checks.len(), total, cpus, |next, done| {
        let mut open: Option<(usize, fs::File, HashMap<Sha, u64>)> = None;
        let mut buf = Vec::new();
        while let Some(&(i, c)) = checks.get(next.fetch_add(1, Relaxed)) {
            let e = &entries[i];
            if open.as_ref().is_none_or(|o| o.0 != i) {
                let Ok(f) = fs::File::open(&e.path) else { continue };
                let moved = e.old.filter(|o| o.sha != e.file.sha);
                let moved = moved.map(|o| o.chunks.iter().map(|c| (c.sha, c.off)).collect());
                open = Some((i, f, moved.unwrap_or_default()));
            }
            let Some((_, f, moved)) = &open else { continue };
            let chunk = &e.file.chunks[c];
            let mut holds = |off| holds(f, off, chunk, &mut buf);
            let place = if holds(chunk.off) {
                IN_PLACE
            } else {
                moved.get(&chunk.sha).copied().filter(|&o| o != chunk.off && holds(o)).unwrap_or(MISSING)
            };
            if let Some(p) = &places[i] {
                p[c].store(place, Relaxed);
            }
            done.fetch_add(chunk.len as u64, Relaxed);
        }
    });
}

/// Reads a chunk into `buf` and tells whether it is the right one.
fn holds(f: &fs::File, off: u64, chunk: &Chunk, buf: &mut Vec<u8>) -> bool {
    buf.resize(chunk.len as usize, 0);
    read_at(f, buf, off).is_ok() && codec::sha1(buf) == chunk.sha
}

/// Runs `work` on every CPU until the first counter, from which it draws its tasks, has
/// passed `tasks`. The second one is for the bytes that are done.
fn on_all_cpus(label: &'static str, tasks: usize, total: u64, cpus: usize, work: impl Fn(&AtomicUsize, &AtomicU64) + Sync) {
    if tasks == 0 {
        return;
    }
    let (next, done) = (AtomicUsize::new(0), AtomicU64::new(0));
    std::thread::scope(|s| {
        for _ in 0..cpus.min(tasks) {
            s.spawn(|| work(&next, &done));
        }
        let mut bar = Bar::new(label);
        while next.load(Relaxed) < tasks {
            bar.draw(done.load(Relaxed), total);
            std::thread::sleep(Duration::from_millis(20));
        }
        bar.clear();
    });
}

/// Takes missing chunks from another folder with the game, for example in another language,
/// and returns their size. Whatever is not intact there stays missing.
fn borrow(entries: &[Entry], places: &[Option<Vec<AtomicU64>>], dir: &Path, cpus: usize) -> u64 {
    // Where to find each missing chunk, and each file that is missing altogether.
    let mut chunks: HashMap<Sha, Option<(usize, u64)>> = HashMap::new();
    let mut files: HashMap<Sha, Option<usize>> = HashMap::new();
    let mut gaps = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let Some(place) = &places[i] else { continue };
        let before = gaps.len();
        gaps.extend((0..place.len()).filter(|&c| place[c].load(Relaxed) == MISSING).map(|c| (i, c)));
        chunks.extend(gaps[before..].iter().map(|g| (e.file.chunks[g.1].sha, None)));
        if !place.is_empty() && gaps.len() - before == place.len() {
            files.insert(e.file.sha, None);
        }
    }
    if gaps.is_empty() {
        return 0;
    }
    let mut paths = Vec::new();
    let lists = load_installed(&dir.join(STATE_DIR)).into_iter().filter(|i| i.trusted);
    for f in lists.flat_map(|i| i.list.files) {
        let path = dir.join(&f.path);
        let useful = f.chunks.iter().any(|c| chunks.get(&c.sha) == Some(&None));
        if !useful || fs::metadata(&path).map_or(0, |m| m.len()) != f.size {
            continue;
        }
        for c in &f.chunks {
            if let Some(at @ None) = chunks.get_mut(&c.sha) {
                *at = Some((paths.len(), c.off));
            }
        }
        if let Some(from @ None) = files.get_mut(&f.sha) {
            *from = Some(paths.len());
        }
        paths.push(path);
    }
    gaps.retain(|&(i, c)| chunks[&entries[i].file.chunks[c].sha].is_some());

    // Some file systems let files share their data, which takes neither time nor space.
    let mut shared = vec![false; entries.len()];
    for w in gaps.chunk_by(|a, b| a.0 == b.0) {
        let e = &entries[w[0].0];
        let Some(&Some(from)) = files.get(&e.file.sha).filter(|_| w.len() == e.file.chunks.len()) else { continue };
        let (Ok(from), Ok(to)) = (fs::File::open(&paths[from]), fs::OpenOptions::new().write(true).open(&e.path)) else {
            continue;
        };
        if !crate::sys::share_data(&from, &to) {
            break;
        }
        shared[w[0].0] = to.set_len(e.file.size).is_ok();
    }

    let copied = AtomicU64::new(0);
    let total = gaps.iter().map(|&(i, c)| entries[i].file.chunks[c].len as u64).sum();
    on_all_cpus("Copying    ", gaps.len(), total, cpus, |next, done| {
        type Open = Option<(usize, fs::File)>;
        let (mut from, mut to): (Open, Open) = (None, None);
        let mut buf = Vec::new();
        while let Some(&(i, c)) = gaps.get(next.fetch_add(1, Relaxed)) {
            let chunk = &entries[i].file.chunks[c];
            let mut copy = || {
                if to.as_ref().is_none_or(|t| t.0 != i) {
                    to = Some((i, fs::OpenOptions::new().read(true).write(true).open(&entries[i].path).ok()?));
                }
                let to = &to.as_ref()?.1;
                if shared[i] {
                    return holds(to, chunk.off, chunk, &mut buf).then_some(());
                }
                let (path, off) = chunks[&chunk.sha]?;
                if from.as_ref().is_none_or(|f| f.0 != path) {
                    from = Some((path, fs::File::open(&paths[path]).ok()?));
                }
                if !holds(&from.as_ref()?.1, off, chunk, &mut buf) {
                    return None;
                }
                write_at(to, &buf, chunk.off).ok()
            };
            if let (Some(()), Some(place)) = (copy(), &places[i]) {
                place[c].store(IN_PLACE, Relaxed);
                copied.fetch_add(chunk.len as u64, Relaxed);
            }
            done.fetch_add(chunk.len as u64, Relaxed);
        }
    });
    copied.into_inner()
}

/// Gives a file its final size and moves reusable chunks to their new offsets. Returns the
/// number of bytes that need no download.
fn prepare(e: &Entry, place: &[AtomicU64], side: &Path) -> Res<u64> {
    let f = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&e.path)?;
    let mut reused = 0;
    let mut moves = Vec::new();
    for (c, p) in e.file.chunks.iter().zip(place) {
        match p.load(Relaxed) {
            MISSING => continue,
            IN_PLACE => {}
            from => moves.push((c, from)),
        }
        reused += c.len as u64;
    }
    if moves.is_empty() {
        f.set_len(e.file.size)?;
        return Ok(reused);
    }
    // A move can overwrite the source of another one, so all of them pass through a side file.
    let tmp = fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(side)?;
    let mut buf = Vec::new();
    let mut at = 0;
    for (c, from) in &moves {
        buf.resize(c.len as usize, 0);
        read_at(&f, &mut buf, *from)?;
        write_at(&tmp, &buf, at)?;
        at += c.len as u64;
    }
    f.set_len(e.file.size)?;
    at = 0;
    for (c, _) in &moves {
        buf.resize(c.len as usize, 0);
        read_at(&tmp, &mut buf, at)?;
        write_at(&f, &buf, c.off)?;
        at += c.len as u64;
    }
    drop(tmp);
    fs::remove_file(side)?;
    Ok(reused)
}

/// Permissions and links, once all data is in place.
#[cfg(unix)]
fn finish(e: &Entry, changed: bool) -> Res {
    use crate::manifest::EXECUTABLE;
    use std::os::unix::fs::{PermissionsExt, symlink};
    if e.file.flags & SYMLINK != 0 {
        // A link may only point inside the folder.
        let mut depth = e.file.path.matches('/').count() as i32;
        for part in e.file.link.split('/') {
            depth += match part {
                "" | "." => 0,
                ".." => -1,
                _ => 1,
            };
            if depth < 0 || e.file.link.starts_with('/') {
                bail!("the link points outside of the folder: {:?}", e.file.link);
            }
        }
        if fs::read_link(&e.path).is_ok_and(|l| l == Path::new(&e.file.link)) {
            return Ok(());
        }
        if let Some(p) = e.path.parent() {
            fs::create_dir_all(p)?;
        }
        let _ = fs::remove_file(&e.path);
        return Ok(symlink(&e.file.link, &e.path)?);
    }
    // Builds that were uploaded from Windows lack the flag.
    if e.file.flags & EXECUTABLE != 0 || changed && is_program(&e.path) {
        let mode = fs::metadata(&e.path)?.permissions().mode();
        if mode & 0o111 != 0o111 {
            fs::set_permissions(&e.path, fs::Permissions::from_mode(mode | 0o111))?;
        }
    }
    Ok(())
}

/// Recognizes Linux and macOS programs and scripts by their first bytes.
#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    let mut b = [0; 4];
    let read = fs::File::open(path).and_then(|f| read_at(&f, &mut b, 0));
    read.is_ok() && matches!(b, [0x7F, b'E', b'L', b'F'] | [b'#', b'!', ..] | [0xCF, 0xFA, 0xED, 0xFE] | [0xCA, 0xFE, 0xBA, 0xBE])
}

#[cfg(not(unix))]
fn finish(_: &Entry, _: bool) -> Res {
    Ok(())
}

struct Target {
    entry: usize,
    off: u64,
}

struct Job {
    depot: usize,
    sha: Sha,
    len: u32,
    packed: u32,
    to: Target,
    /// Further places with the same content.
    more: Vec<Target>,
}

#[derive(Default)]
struct Queue {
    /// Jobs from here on were never started.
    next: usize,
    retry: Vec<usize>,
    fails: HashMap<usize, u32>,
    /// Jobs that were requested, and the network thread that did so last.
    flying: HashMap<usize, usize>,
    /// Jobs whose data is here, so that a second copy can be ignored.
    arrived: Vec<bool>,
    /// Downloaded, waiting for a CPU thread.
    ready: VecDeque<(usize, Vec<u8>)>,
    left: usize,
    error: Option<Error>,
}

impl Queue {
    fn over(&self) -> bool {
        self.left == 0 || self.error.is_some()
    }
}

/// What other threads need to know about the connection of a network thread.
#[derive(Default)]
struct Line {
    /// When it last showed signs of life, in milliseconds since `start`.
    beat: AtomicU64,
    socket: Mutex<Option<TcpStream>>,
}

struct Engine<'a> {
    jobs: Vec<Job>,
    entries: &'a [Entry<'a>],
    depots: &'a [Depot],
    aes: Vec<Aes>,
    cfg: &'a Config,
    q: Mutex<Queue>,
    /// Signals: work for the network threads, work for the CPU threads, room in `ready`, the end.
    net: Condvar,
    cpu: Condvar,
    room: Condvar,
    end: Condvar,
    max_ready: usize,
    /// Set for good once a server turns plain HTTP away.
    https: AtomicBool,
    bytes: AtomicU64,
    start: Instant,
    /// When a chunk last arrived, in milliseconds since `start`.
    beat: AtomicU64,
    lines: Vec<Line>,
}

impl<'a> Engine<'a> {
    fn new(jobs: Vec<Job>, entries: &'a [Entry<'a>], depots: &'a [Depot], cfg: &'a Config, cpus: usize) -> Self {
        Engine {
            q: Mutex::new(Queue { left: jobs.len(), arrived: vec![false; jobs.len()], ..Queue::default() }),
            lines: (0..cfg.conns.min(jobs.len())).map(|_| Line::default()).collect(),
            aes: depots.iter().map(|d| Aes::new(&d.key)).collect(),
            jobs,
            entries,
            depots,
            cfg,
            net: Condvar::new(),
            cpu: Condvar::new(),
            room: Condvar::new(),
            end: Condvar::new(),
            max_ready: cpus * 2,
            https: AtomicBool::new(cfg.https),
            bytes: AtomicU64::new(0),
            start: Instant::now(),
            beat: AtomicU64::new(0),
        }
    }

    fn run(self, cpus: usize) -> Res {
        let total = self.jobs.iter().map(|j| j.packed as u64).sum();
        std::thread::scope(|s| {
            for i in 0..self.lines.len() {
                let e = &self;
                s.spawn(move || e.net_thread(i));
            }
            for _ in 0..cpus.min(self.jobs.len()) {
                s.spawn(|| self.cpu_thread());
            }
            let mut bar = Bar::new("Downloading");
            let mut q = self.q.lock().unwrap();
            while !q.over() {
                q = self.end.wait_timeout(q, Duration::from_millis(100)).unwrap().0;
                drop(q);
                bar.draw(self.bytes.load(Relaxed), total);
                q = self.q.lock().unwrap();
            }
            drop(q);
            // Nobody has to wait for replies that are no longer needed.
            for l in &self.lines {
                if let Some(s) = &*l.socket.lock().unwrap() {
                    let _ = s.shutdown(Shutdown::Both);
                }
            }
            bar.clear();
        });
        match self.q.into_inner().unwrap().error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn over(&self) -> bool {
        self.q.lock().unwrap().over()
    }

    fn wake_all(&self) {
        for c in [&self.net, &self.cpu, &self.room, &self.end] {
            c.notify_all();
        }
    }

    fn fail(&self, e: Error) {
        self.q.lock().unwrap().error.get_or_insert(e);
        self.wake_all();
    }

    /// Next job to request; waits for one if `block` is set. `None` when there is none (left).
    fn take(&self, id: usize, block: bool) -> Option<usize> {
        let mut q = self.q.lock().unwrap();
        loop {
            if q.over() {
                return None;
            }
            let mut job = None;
            while job.is_none()
                && let Some(j) = q.retry.pop()
            {
                // It may have arrived after all, or be on its way again.
                job = (!q.arrived[j] && !q.flying.contains_key(&j)).then_some(j);
            }
            if job.is_none() && q.next < self.jobs.len() {
                q.next += 1;
                job = Some(q.next - 1);
            }
            if block {
                job = job.or_else(|| self.stalled(&q));
                self.lines[id].beat.store(self.now(), Relaxed);
            }
            if let Some(j) = job {
                q.flying.insert(j, id);
            }
            if job.is_some() || !block {
                return job;
            }
            q = self.net.wait_timeout(q, STALL / 4).unwrap().0;
        }
    }

    /// A job whose connection has gone silent.
    fn stalled(&self, q: &Queue) -> Option<usize> {
        // With data piling up here, it is this computer that is slow.
        if !q.ready.is_empty() {
            return None;
        }
        let limit = self.now().saturating_sub(STALL.as_millis() as u64);
        q.flying.iter().filter(|x| self.lines[*x.1].beat.load(Relaxed) < limit).map(|x| *x.0).min()
    }

    /// Queues jobs again after a connection problem, which is not their fault.
    fn give_back(&self, id: usize, jobs: &mut VecDeque<usize>) {
        let mut q = self.q.lock().unwrap();
        for j in jobs.drain(..) {
            if q.flying.get(&j) == Some(&id) {
                q.flying.remove(&j);
                q.retry.push(j);
            }
        }
        drop(q);
        self.net.notify_all();
    }

    /// Queues a job again after a bad reply, unless that keeps happening. `by` is the network
    /// thread that got the reply, or `None` if the data had arrived but was damaged.
    fn retry(&self, job: usize, by: Option<usize>, e: Error) {
        let mut q = self.q.lock().unwrap();
        if q.flying.get(&job).copied() != by {
            // Another thread has taken over, or was faster.
            return;
        }
        q.flying.remove(&job);
        q.arrived[job] = false;
        let n = q.fails.entry(job).or_default();
        *n += 1;
        if *n >= 10 {
            drop(q);
            return self.fail(e);
        }
        q.retry.push(job);
        drop(q);
        self.net.notify_all();
    }

    fn net_thread(&self, id: usize) {
        let mut server = id;
        let mut conn: Option<Conn> = None;
        let mut sent: VecDeque<usize> = VecDeque::new();
        let mut trouble = 0;
        loop {
            let host = &self.cfg.servers[server % self.cfg.servers.len()];
            match self.net_step(id, host, &mut conn, &mut sent) {
                Ok(true) => trouble = 0,
                Ok(false) => return,
                Err(e) => {
                    self.give_back(id, &mut sent);
                    conn = None;
                    server += 1;
                    if self.now().saturating_sub(self.beat.load(Relaxed)) > PATIENCE.as_millis() as u64 {
                        return self.fail(e);
                    }
                    // The first failure is often just a server closing an old connection.
                    if trouble > 0 {
                        let q = self.q.lock().unwrap();
                        drop(self.end.wait_timeout_while(q, PAUSE * (1 << trouble.min(6)), |q| !q.over()));
                    }
                    trouble += 1;
                }
            }
        }
    }

    /// Tops up the pipeline and handles one reply. `Ok(false)` means there is nothing left to do.
    fn net_step(&self, id: usize, host: &str, conn: &mut Option<Conn>, sent: &mut VecDeque<usize>) -> Res<bool> {
        let https = self.https.load(Relaxed);
        let c = match conn {
            Some(c) => c,
            None => {
                if self.over() {
                    return Ok(false);
                }
                let c = Conn::open(host, https)?;
                *self.lines[id].socket.lock().unwrap() = c.socket();
                // Looked up again, because the end may have come before the socket was known.
                if self.over() {
                    return Ok(false);
                }
                conn.insert(c)
            }
        };
        let mut bytes: u64 = sent.iter().map(|&j| self.jobs[j].packed as u64).sum();
        while sent.is_empty() || sent.len() < PIPELINE && bytes < PIPELINE_BYTES {
            let Some(j) = self.take(id, sent.is_empty()) else { break };
            sent.push_back(j);
            let job = &self.jobs[j];
            bytes += job.packed as u64;
            c.send(&format!("/depot/{}/chunk/{}", self.depots[job.depot].id, hex(&job.sha)))?;
        }
        let Some(&j) = sent.front() else { return Ok(false) };
        let job = &self.jobs[j];
        let mut got = 0;
        let reply = c.recv(job.packed as usize + 4096, |n| {
            got += n as u64;
            self.bytes.fetch_add(n as u64, Relaxed);
            self.lines[id].beat.store(self.now(), Relaxed);
        });
        let mut rejected = None;
        match reply {
            Ok((200, body, keep)) => {
                sent.pop_front();
                self.beat.store(self.now(), Relaxed);
                let mut q = self.q.lock().unwrap();
                if q.arrived[j] {
                    self.bytes.fetch_sub(got, Relaxed);
                } else {
                    q.arrived[j] = true;
                    q.flying.remove(&j);
                    while q.ready.len() >= self.max_ready && q.error.is_none() {
                        q = self.room.wait(q).unwrap();
                    }
                    q.ready.push_back((j, body));
                    self.cpu.notify_one();
                    self.lines[id].beat.store(self.now(), Relaxed);
                }
                drop(q);
                if keep {
                    return Ok(true);
                }
                // The server ends the connection after this reply; that is not an error.
                self.give_back(id, sent);
                *conn = None;
                return Ok(true);
            }
            Ok((300..400 | 403 | 426, ..)) if !https => {
                self.bytes.fetch_sub(got, Relaxed);
                self.https.store(true, Relaxed);
                bail!("{host} wants HTTPS");
            }
            Ok((code, ..)) => {
                sent.pop_front();
                rejected = Some(Error(match code {
                    401 | 403 => format!("{host} refuses depot {} (HTTP {code})", self.depots[job.depot].id),
                    404 => format!("depot {} no longer has chunk {} (HTTP 404)", self.depots[job.depot].id, hex(&job.sha)),
                    _ => format!("{host} answered with HTTP {code}"),
                }));
            }
            Err(_) => {}
        }
        self.bytes.fetch_sub(got, Relaxed);
        if let Some(e) = rejected {
            let text = e.0.clone();
            self.retry(j, Some(id), e);
            return Err(Error(text));
        }
        reply.map(|_| true)
    }

    fn cpu_thread(&self) {
        let mut out = Vec::new();
        loop {
            let mut q = self.q.lock().unwrap();
            let (j, body) = loop {
                if q.over() {
                    return;
                }
                if let Some(x) = q.ready.pop_front() {
                    break x;
                }
                q = self.cpu.wait(q).unwrap();
            };
            drop(q);
            self.room.notify_one();
            let packed = body.len() as u64;
            let job = &self.jobs[j];
            if !self.unpack(job, body, &mut out) {
                self.bytes.fetch_sub(packed, Relaxed);
                let depot = self.depots[job.depot].id;
                self.retry(
                    j,
                    None,
                    Error(format!("depot {depot}: chunk {} does not check out; is the depot key right?", hex(&job.sha))),
                );
                continue;
            }
            for t in std::iter::once(&job.to).chain(&job.more) {
                let path = &self.entries[t.entry].path;
                let r = fs::OpenOptions::new().write(true).open(path).and_then(|f| write_at(&f, &out, t.off));
                if let Err(e) = r {
                    return self.fail(Error(format!("{}: {e}", path.display())));
                }
            }
            let mut q = self.q.lock().unwrap();
            q.left -= 1;
            if q.left == 0 {
                drop(q);
                self.wake_all();
            }
        }
    }

    fn unpack(&self, job: &Job, mut body: Vec<u8>, out: &mut Vec<u8>) -> bool {
        let Some((_, plain)) = self.aes[job.depot].decrypt(&mut body) else { return false };
        out.resize(job.len as usize, 0);
        codec::unpack_chunk(plain, out).is_some() && codec::sha1(out) == job.sha
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().flat_map(|b| [b >> 4, b & 15]).map(|n| char::from_digit(n as u32, 16).unwrap()).collect()
}

/// `*` matches anything including `/`, `?` one character; case does not matter. A pattern
/// without a slash is also tried against the file name alone.
fn glob(pat: &[u8], path: &[u8]) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some((b'*', rest)) => (0..=s.len()).any(|i| go(rest, &s[i..])),
            Some((c, rest)) => s.split_first().is_some_and(|(d, s)| (*c == b'?' || c.eq_ignore_ascii_case(d)) && go(rest, s)),
        }
    }
    let name = path.iter().rposition(|&c| c == b'/').map_or(path, |i| &path[i + 1..]);
    go(pat, path) || !pat.contains(&b'/') && go(pat, name)
}

#[cfg(unix)]
fn read_at(f: &fs::File, buf: &mut [u8], off: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, off)
}

#[cfg(unix)]
fn write_at(f: &fs::File, buf: &[u8], off: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, off)
}

#[cfg(windows)]
fn read_at(f: &fs::File, mut buf: &mut [u8], mut off: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_read(f, buf, off)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn write_at(f: &fs::File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(f, buf, off)?;
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
