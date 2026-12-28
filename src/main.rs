mod app;
mod auth;
mod bundle;
mod cm;
mod download;
mod err;
mod http;
mod kv;
mod manifest;
mod pb;
mod qr;
mod sys;
mod tls;
mod ui;
mod update;
mod zip;

use app::{AppInfo, Choice, Chosen, DepotInfo, choose, languages};
use auth::Session;
use cm::{Ask, Cm, Game};
use download::{Config, Depot, Summary};
use err::{Context, Error, Res};
use manifest::Manifest;
use pb::Fields;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, mpsc};
use std::time::Duration;
use ui::{size, style};

const HELP: &str = "\
SteamGrab downloads your Steam games.

  steamgrab <game.zip | game.lua | folder>   from depot keys and manifests, no login needed
  steamgrab <app id | store link | name>     from your account

  steamgrab login          log in with a QR code
  steamgrab login <user>   log in with a password
  steamgrab logout         forget the login
  steamgrab list [text]    show your games and those of your Steam Family
  steamgrab info <game>    show the depots of a game without downloading
  steamgrab update         get the newest SteamGrab (with --check: only look for it)
  steamgrab config [dir]   show the folder with your login, or move it

Running a download again continues, repairs or updates it.

Options
  -o, --out <folder>     where to put the game (default: a folder with its name)
      --os <name>        windows, linux or macos (default: this system, else windows)
      --arch <32|64>     default: 64 if the game has it
      --lang <name,...>  default: english; several, or all, get a folder each
      --branch <name>    default: public
      --depot <id,...>   exactly these depots
      --manifest <id>    an older version; needs a single --depot
      --all              every depot, for all systems and languages
      --low-violence     include the low violence version
      --only <pattern>   only matching files, such as '*.exe' or 'data/*'; repeatable
      --verify           check every file, even if the last run finished
  -j, --jobs <n>         connections (default: 24)
      --cdn <host>       use this content server, for example a LAN cache
      --https            fetch chunks over HTTPS as well (they are verified either way)
      --offline          do not ask Steam which depots of a lua script fit together
      --config <folder>  keep the settings here for this run, instead of the usual folder
  -h, --help / -V, --version
";

struct Args {
    words: Vec<String>,
    out: Option<PathBuf>,
    choice: Choice,
    /// Lowercase names, or only "all".
    langs: Vec<String>,
    branch: String,
    manifest: u64,
    only: Vec<String>,
    verify: bool,
    jobs: usize,
    cdn: Option<String>,
    offline: bool,
    https: bool,
    check: bool,
}

impl Args {
    fn several_langs(&self) -> bool {
        self.langs.len() > 1 || self.langs[0] == "all"
    }
}

fn parse_args() -> Res<Args> {
    let choice = Choice { os: None, arch: None, lang: "english".into(), low_violence: false, all: false, depots: Vec::new() };
    let mut a = Args {
        words: Vec::new(),
        out: None,
        choice,
        langs: vec!["english".into()],
        branch: "public".into(),
        manifest: 0,
        only: Vec::new(),
        verify: false,
        jobs: 24,
        cdn: None,
        offline: false,
        https: false,
        check: false,
    };
    let mut it = std::env::args_os().skip(1).map(|s| s.to_string_lossy().into_owned());
    while let Some(arg) = it.next() {
        let (name, mut inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = || inline.take().or_else(|| it.next()).ok_or_else(|| Error(format!("{name} needs a value")));
        match name.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("steamgrab {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-o" | "--out" => a.out = Some(value()?.into()),
            "--os" => {
                let v = value()?.to_lowercase();
                a.choice.os = Some(
                    match v.as_str() {
                        "windows" | "win" => "windows",
                        "linux" => "linux",
                        "macos" | "mac" | "osx" => "macos",
                        _ => bail!("--os takes windows, linux or macos, not {v:?}"),
                    }
                    .into(),
                );
            }
            "--arch" => {
                let v = value()?;
                if v != "32" && v != "64" {
                    bail!("--arch takes 32 or 64, not {v:?}");
                }
                a.choice.arch = Some(v);
            }
            "--lang" => {
                a.langs.clear();
                for l in value()?.to_lowercase().split(',').map(str::trim) {
                    if !l.is_empty() && !a.langs.iter().any(|x| x == l) {
                        a.langs.push(l.into());
                    }
                }
                if a.langs.is_empty() {
                    bail!("--lang takes a language such as french, several (french,german), or all");
                }
                if a.langs.iter().any(|l| l == "all") {
                    a.langs = vec!["all".into()];
                }
            }
            "--config" => sys::use_config(&value()?)?,
            "--branch" => a.branch = value()?,
            "--depot" => {
                for id in value()?.split(',') {
                    a.choice.depots.push(id.trim().parse().context(format!("--depot {id:?}"))?);
                }
            }
            "--manifest" => a.manifest = value()?.parse().context("--manifest")?,
            "--all" => a.choice.all = true,
            "--low-violence" => a.choice.low_violence = true,
            "--only" => a.only.push(value()?.replace('\\', "/")),
            "--verify" => a.verify = true,
            "-j" | "--jobs" => a.jobs = value()?.parse::<usize>().context("--jobs")?.clamp(1, 256),
            "--cdn" => a.cdn = Some(value()?.trim_start_matches("http://").trim_end_matches('/').to_string()),
            "--offline" => a.offline = true,
            "--https" => a.https = true,
            "--check" => a.check = true,
            _ if arg.starts_with('-') && arg.len() > 1 => bail!("unknown option {arg}, see steamgrab --help"),
            _ => a.words.push(arg),
        }
    }
    if a.manifest != 0 && a.choice.depots.len() != 1 {
        bail!("--manifest needs exactly one --depot");
    }
    if !a.several_langs() {
        a.choice.lang = a.langs[0].clone();
    } else if a.choice.all || !a.choice.depots.is_empty() {
        bail!("--lang with several languages does not go with --all or --depot, which pick the depots themselves");
    }
    Ok(a)
}

fn main() {
    sys::prepare_terminal();
    update::clean_up();
    if let Err(e) = real_main() {
        eprintln!("{} {}", style("1;31", "Error:"), e.0);
        std::process::exit(1);
    }
}

fn real_main() -> Res {
    let args = parse_args()?;
    let words: Vec<&str> = args.words.iter().map(|s| s.as_str()).collect();
    if args.check && !matches!(words[..], ["update" | "upgrade"]) {
        bail!("--check only goes with steamgrab update");
    }
    if let Some(dir) = sys::lost_config()
        && !matches!(words[..], [] | ["config", ..] | ["update" | "upgrade"])
    {
        let lost = format!(
            "the folder with your settings is not there: {}\nPlug in its drive, or choose another one with steamgrab config",
            dir.display()
        );
        if words[0] == "login" {
            bail!("{lost}");
        }
        eprintln!("{} {lost}", style("33", "Note:"));
    }
    match words[..] {
        [] => {
            print!("{HELP}");
            Ok(())
        }
        ["login"] => auth::with_qr(),
        ["login", user] => auth::with_password(user),
        ["logout"] => Session::forget(),
        ["update" | "upgrade"] => update::run(args.check),
        ["config"] => {
            let Some(dir) = sys::config_dir() else { bail!("there is no home folder to keep settings in") };
            ui::out(&dir.display().to_string());
            Ok(())
        }
        ["config", dir] => {
            eprintln!("{} Your settings are now in {}", style("1;32", "Done."), sys::move_config(dir)?.display());
            Ok(())
        }
        ["config", ..] => bail!("steamgrab config takes one folder; put quotes around a name with spaces"),
        ["list", ..] => list(&words[1..].join(" ")),
        ["info", _, ..] => grab(&words[1..].join(" "), &args, true),
        _ => grab(&words.join(" "), &args, false),
    }
}

/// Connects with the saved login, or anonymously. The flag tells which one it was.
fn online() -> Res<(Cm, bool)> {
    let mut cm = Cm::connect()?;
    let session = Session::load();
    let account = session.as_ref().map(|s| (&*s.account, &*s.token));
    cm.log_on(account).context(if account.is_some() { "cannot log in (try: steamgrab login)" } else { "cannot connect" })?;
    Ok((cm, account.is_some()))
}

fn library() -> Res<Vec<Game>> {
    match online()? {
        (mut cm, true) => cm.library(),
        _ => bail!("you are not logged in, run: steamgrab login"),
    }
}

fn list(filter: &str) -> Res {
    let low = filter.to_lowercase();
    let mut games = library()?;
    games.retain(|g| g.name.to_lowercase().contains(&low));
    if games.is_empty() {
        bail!("no game in your library matches {filter:?}");
    }
    for g in games {
        let from = if g.family { style("90", "  (family)") } else { String::new() };
        ui::out(&format!("{:>8}  {}{from}", g.id, g.name));
    }
    Ok(())
}

/// Turns an app id, a store link or part of a name into an app id.
fn find_app(what: &str) -> Res<u32> {
    let id = what.split_once("/app/").map_or(what, |x| x.1.split('/').next().unwrap_or(""));
    if let Ok(id) = id.parse() {
        return Ok(id);
    }
    let low = what.to_lowercase();
    let mut hits: Vec<_> = library()?.into_iter().filter(|g| g.name.to_lowercase().contains(&low)).collect();
    if let Some(i) = hits.iter().position(|g| g.name.to_lowercase() == low) {
        hits.swap(0, i);
        hits.truncate(1);
    }
    match &hits[..] {
        [] => bail!("{what:?} is neither a file nor a game in your library"),
        [one] => Ok(one.id),
        _ => {
            let names: Vec<_> = hits.iter().take(20).map(|g| format!("\n{:>8}  {}", g.id, g.name)).collect();
            bail!("several games match {what:?}, pass the id of the one you want:{}", names.concat())
        }
    }
}

/// Content servers, best first.
fn servers(app: u32) -> Res<Vec<String>> {
    let path = "/IContentServerDirectoryService/GetServersForSteamPipe/v1/?cell_id=0&max_servers=20&format=protobuf_raw";
    let r = http::get("api.steampowered.com", path).context("cannot get the list of content servers")?;
    let usable = Fields(&r).filter(|f| f.id == 1).filter(|f| {
        let mut apps = Fields(f.bytes).filter(|x| x.id == 13).peekable();
        matches!(pb::bytes(f.bytes, 1), b"SteamCache" | b"CDN")
            && pb::num(f.bytes, 7) == 0
            && (apps.peek().is_none() || apps.any(|x| x.num == app as u64))
    });
    Ok(usable.map(|f| pb::text(f.bytes, 8)).filter(|h| !h.is_empty()).collect())
}

/// Makes a string usable as a folder name on every system.
fn folder_name(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c)).collect();
    s.trim().trim_end_matches('.').to_string()
}

/// A depot on offer, before the choice.
struct Offer {
    info: DepotInfo,
    key: Option<[u8; 32]>,
    manifest: Option<Manifest>,
    gid: u64,
    size: u64,
}

fn grab(what: &str, args: &Args, only_info: bool) -> Res {
    let path = Path::new(what);
    let mut offers: Vec<Offer> = Vec::new();
    let (app, mut name);
    let mut info = AppInfo::default();
    let mut cm = None;
    let local = path.exists();
    if local {
        let b = bundle::load(path)?;
        (app, name) = (b.app, b.name);
        if !args.offline && app != 0 {
            // Steam knows which depots fit together. Useful, but not worth failing for.
            let ask = || -> Res<(Cm, AppInfo)> {
                let mut cm = Cm::connect()?;
                cm.log_on(None)?;
                let info = AppInfo::fetch(&mut cm, app)?;
                Ok((cm, info))
            };
            match ask() {
                Ok((_, i)) => info = i,
                Err(e) => eprintln!("{} {}. Going by the script alone.", style("33", "Note:"), e.0),
            }
        }
        for d in b.depots {
            let known = info.depots.iter().find(|i| i.id == d.id).cloned();
            let (mut gid, mut size) = (d.gid, 0);
            if let Some(m) = &d.manifest {
                size = m.files.iter().map(|f| f.size).sum();
            } else if let Some(k) = &known {
                // A script that names no version means the current one.
                let on = |b: &str| k.manifests.iter().find(|m| if gid == 0 { m.0 == b } else { m.1 == gid });
                if let Some(m) = on(&args.branch).or(on("public")) {
                    (gid, size) = (m.1, m.2);
                }
            }
            // The app itself often has a key too, but nothing to download.
            if gid == 0 && d.manifest.is_none() {
                continue;
            }
            let mut di = known.unwrap_or_else(|| DepotInfo::unknown(d.id));
            di.set_name(d.name);
            offers.push(Offer { info: di, key: Some(d.key), manifest: d.manifest, gid, size });
        }
    } else {
        if what.contains(['/', '\\']) && !what.contains("/app/")
            || [".zip", ".lua"].iter().any(|e| what.to_lowercase().ends_with(e))
        {
            bail!("{what}: no such file");
        }
        app = find_app(what)?;
        let (mut c, logged_in) = online()?;
        if !logged_in {
            eprintln!("{} not logged in, only free dedicated servers and tools are available.", style("33", "Note:"));
        }
        info = AppInfo::fetch(&mut c, app)?;
        cm = Some(c);
        name = info.name.clone();
        if args.branch != "public" && !info.branches.contains(&args.branch) {
            bail!("there is no branch {:?}, only: {}", args.branch, info.branches.join(", "));
        }
        for d in &info.depots {
            let on = |b: &str| d.manifests.iter().find(|m| m.0 == b);
            let Some((gid, size)) = on(&args.branch).or(on("public")).map(|m| (m.1, m.2)) else { continue };
            offers.push(Offer { info: d.clone(), key: None, manifest: None, gid, size });
        }
        if args.manifest != 0 {
            let id = args.choice.depots[0];
            let info = info.depots.iter().find(|d| d.id == id).cloned().unwrap_or_else(|| DepotInfo::unknown(id));
            offers = vec![Offer { info, key: None, manifest: None, gid: args.manifest, size: 0 }];
        }
        if offers.is_empty() {
            bail!("app {app} has nothing to download");
        }
    }
    if !info.name.is_empty() {
        name = info.name.clone();
    }
    if name.is_empty() {
        name = format!("App {app}");
    }
    for id in &args.choice.depots {
        if !offers.iter().any(|o| o.info.id == *id) {
            bail!("there is no depot {id} here, see: steamgrab info {what}");
        }
    }

    // Later depots win when files overlap, and a low violence version exists to replace files.
    offers.sort_by_key(|o| o.info.is_low_violence());
    let infos: Vec<DepotInfo> = offers.iter().map(|o| o.info.clone()).collect();
    let mut notes = Vec::new();
    let mut choice = args.choice.clone();
    let offered = languages(&infos, &choice);
    // One complete game per language: their depots often have different files of the same name.
    let mut copies = Vec::new();
    if args.several_langs() {
        if info.depots.is_empty() {
            bail!("only Steam knows which depot is for which language, and it was not asked or did not say");
        }
        match &offered[..] {
            [] => notes.push(format!("{name} has no separate files for its languages, so this is a normal download.")),
            [one] if args.langs[0] == "all" => {
                notes.push(format!("{name} only has separate files for one language, {one}."));
                choice.lang = one.clone();
            }
            all if args.langs[0] == "all" => copies = all.to_vec(),
            all => {
                if let Some(l) = args.langs.iter().find(|l| !all.contains(l)) {
                    bail!("{name} has no separate files for {l:?}, only for: {}", all.join(", "));
                }
                copies = args.langs.clone();
            }
        }
    }
    let picks: Vec<Chosen> = match &copies[..] {
        [] => vec![choose(&infos, &choice)],
        all => all.iter().map(|l| choose(&infos, &Choice { lang: l.clone(), ..choice.clone() })).collect(),
    };
    let wanted = |i: usize| picks.iter().any(|p| p.skip[i].is_none());
    if !(0..infos.len()).any(wanted) {
        notes.clear();
    }
    let skip: Vec<Option<String>> = (0..infos.len()).map(|i| picks[0].skip[i].clone().filter(|_| !wanted(i))).collect();
    let say = |s: String| if only_info { ui::out(&s) } else { eprintln!("{s}") };
    say(format!("{} ({app})", style("1", &name)));
    for (o, why) in offers.iter().zip(&skip) {
        let mut line = format!("  {} {:<8} {:>8}", if why.is_none() { "+" } else { "-" }, o.info.id, size(o.size));
        for s in [&o.info.name, &o.info.tags()] {
            if !s.is_empty() {
                line = format!("{line}  {s}");
            }
        }
        match why {
            Some(w) => say(style("90", &format!("{line}  (skipped: {w})"))),
            None => say(line),
        }
    }
    if !copies.is_empty() {
        let picked = picks.iter().flat_map(|p| offers.iter().zip(&p.skip)).filter(|x| x.1.is_none());
        let disk = size(picked.map(|x| x.0.size).sum());
        notes.push(format!("{} languages, each a complete game in a folder of its own, up to {disk} together.", copies.len()));
    }
    if only_info {
        if offered.len() > 1 {
            say(format!("Languages: {}", offered.join(", ")));
        }
        if info.branches.len() > 1 {
            say(format!("Branches: {}", info.branches.join(", ")));
        }
    }
    notes.into_iter().for_each(&say);
    if only_info {
        return Ok(());
    }

    // A server of the user's own only gets the chunks; manifests always come from Steam.
    let local_cdn = args.cdn.is_some() && offers.iter().zip(&skip).all(|(o, s)| s.is_some() || o.manifest.is_some());
    let steam = if local_cdn { Vec::new() } else { servers(app)? };
    let mut missing = 0;
    let mut depots: Vec<Option<Depot>> = Vec::new();
    // Steam offers every DLC of a game. Without those the account lacks, it is still complete.
    let mut extras = vec![false; infos.len()];
    for (got, i) in complete(&mut cm, app, offers, &skip, &args.branch, &steam)?.into_iter().zip(&infos) {
        depots.push(match got {
            Some(Ok(d)) => Some(d),
            Some(Err(e)) if e.0 == NOT_OWNED && i.dlc != 0 && args.choice.depots.is_empty() => {
                eprintln!("{} DLC {}: it is not in your library", style("33", "Skipped"), i.dlc);
                extras[depots.len()] = true;
                None
            }
            Some(Err(e)) => {
                eprintln!("{} depot {}: {}", style("33", "Skipped"), i.id, e.0);
                missing += 1;
                None
            }
            None => None,
        });
    }
    let fallback = [&info.dir, &name].map(|s| folder_name(s)).into_iter().find(|s| !s.is_empty()).unwrap_or(app.to_string());
    let dir = args.out.clone().unwrap_or_else(|| fallback.into());
    let places: Vec<PathBuf> = if copies.is_empty() { vec![dir.clone()] } else { copies.iter().map(|l| dir.join(l)).collect() };
    let mut cfg = Config {
        dir: PathBuf::new(),
        verify: args.verify,
        conns: args.jobs,
        servers: args.cdn.clone().map_or(steam, |h| vec![h]),
        https: args.https,
        fold_case: picks[0].fold_case,
        only: args.only.clone(),
        others: Vec::new(),
    };
    let (mut files, mut made) = (0, 0);
    for (n, (place, pick)) in places.iter().zip(&picks).enumerate() {
        let mine = || (0..infos.len()).filter(|&i| pick.skip[i].is_none() && !extras[i]);
        let lacks = mine().any(|i| depots[i].is_none());
        // Redistributables alone are no use without the game, and a language not without its files.
        let usable = mine().any(|i| depots[i].is_some() && (!lacks || infos[i].from == 0));
        let own = |i: usize| copies.get(n).is_some_and(|l| infos[i].is_for(l));
        if !usable || mine().any(|i| depots[i].is_none() && own(i)) {
            continue;
        }
        if let Some(l) = copies.get(n) {
            eprintln!("\n{} ({} of {})", style("1", l), n + 1, copies.len());
        }
        let last = n + 1 == places.len();
        let mut set: Vec<Depot> = mine().filter_map(|i| if last { depots[i].take() } else { depots[i].clone() }).collect();
        cfg.dir = place.clone();
        cfg.others = offered.iter().map(|l| dir.join(l)).chain([dir.clone()]).filter(|d| d != place).collect();
        let s = download::run(&mut set, &cfg).map_err(|e| Error(format!("{}\nRun the same command again to continue.", e.0)))?;
        (files, made) = (files + s.files, made + 1);
        if s.files > 0 {
            report(&s, place);
        }
    }
    if made == 0 {
        bail!("there is nothing left to download");
    }
    if files == 0 && !args.only.is_empty() {
        bail!("no file matches --only");
    }
    if made < places.len() {
        bail!("{} of the {} languages could not be downloaded", places.len() - made, places.len());
    }
    if missing > 0 {
        bail!("{missing} of the depots above could not be downloaded");
    }
    Ok(())
}

fn report(s: &Summary, dir: &Path) {
    let dir = std::path::absolute(dir).unwrap_or(dir.into());
    if s.written + s.reused + s.copied == 0 && s.removed == 0 {
        return eprintln!("{} {} files are up to date in {}", style("1;32", "Done."), s.files, dir.display());
    }
    let secs = s.time.as_secs_f64();
    let mut line = format!("{} files in {secs:.1} s", s.files);
    if s.fetched > 0 {
        line += &format!(", downloaded {} ({}/s)", size(s.fetched), size((s.fetched as f64 / secs.max(0.001)) as u64));
    }
    if s.copied > 0 {
        line += &format!(", copied {} from the other folders", size(s.copied));
    }
    if s.reused > 0 {
        line += &format!(", kept {}", size(s.reused));
    }
    if s.removed > 0 {
        line += &format!(", removed {} old files", s.removed);
    }
    eprintln!("{} {line}\n{}", style("1;32", "Done."), dir.display());
}

const NOT_OWNED: &str = "your account does not own it";

/// Gets whatever the chosen depots still lack (key, manifest) with the account.
fn complete(
    cm: &mut Option<Cm>,
    app: u32,
    offers: Vec<Offer>,
    skip: &[Option<String>],
    branch: &str,
    servers: &[String],
) -> Res<Vec<Option<Res<Depot>>>> {
    let mut out = Vec::new();
    let (mut lacking, mut asks) = (Vec::new(), Vec::new());
    for (i, (o, skip)) in offers.into_iter().zip(skip).enumerate() {
        let depot = o.info.id;
        out.push(match (o.key, o.manifest) {
            _ if skip.is_some() => None,
            (Some(key), Some(manifest)) => Some(Ok(Depot { id: depot, key, manifest })),
            (key, _) => {
                lacking.push((i, key));
                asks.push(Ask { app: if o.info.from != 0 { o.info.from } else { app }, depot, gid: o.gid });
                None
            }
        });
    }
    if asks.is_empty() {
        return Ok(out);
    }
    if cm.is_none() {
        // A lua script without its manifests: only the account can help.
        let e = if Session::load().is_none() {
            "fetching it needs a login (steamgrab login)".to_string()
        } else {
            match online() {
                Ok((c, _)) => {
                    *cm = Some(c);
                    String::new()
                }
                Err(e) => e.0,
            }
        };
        if !e.is_empty() {
            for ((i, _), a) in lacking.iter().zip(&asks) {
                out[*i] = Some(Err(Error(format!("manifest {}_{}.manifest is missing, and {e}", a.depot, a.gid))));
            }
        }
    }
    let Some(cm) = cm else { return Ok(out) };
    let permits = cm.permits(&asks, branch)?;
    let fetch = |n: usize| {
        let (a, p) = (&asks[n], &permits[n]);
        let key = lacking[n].1.or(p.key).ok_or(NOT_OWNED)?;
        if p.code == 0 {
            bail!("Steam does not hand out manifest {}", a.gid);
        }
        let raw = first_answer(servers, &format!("/depot/{}/manifest/{}/5/{}", a.depot, a.gid, p.code))?;
        let manifest = Manifest::parse(&raw, Some(&key))?;
        if manifest.depot != a.depot || manifest.gid != a.gid {
            bail!("the server sent a different manifest than requested");
        }
        Ok(Depot { id: a.depot, key, manifest })
    };
    let next = AtomicUsize::new(0);
    let out = Mutex::new(out);
    std::thread::scope(|s| {
        for _ in 0..asks.len().min(8) {
            s.spawn(|| {
                while let n = next.fetch_add(1, Relaxed)
                    && n < asks.len()
                {
                    let got = fetch(n);
                    out.lock().unwrap()[lacking[n].0] = Some(got);
                }
            });
        }
    });
    Ok(out.into_inner().unwrap())
}

/// Requests a file from one server after the other. Some need many seconds to get at a file
/// that nobody asked for recently, so the next one is asked after a second, too.
fn first_answer(servers: &[String], path: &str) -> Res<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let mut last = Error("there is no content server".into());
    let mut servers = servers.iter().take(4);
    let mut open = 0;
    loop {
        let mut patience = Duration::from_secs(60);
        if let Some(host) = servers.next() {
            let (tx, host, path) = (tx.clone(), host.clone(), path.to_string());
            std::thread::spawn(move || tx.send(http::get(&host, &path)));
            open += 1;
            patience = Duration::from_secs(1);
        }
        if open == 0 {
            return Err(last);
        }
        match rx.recv_timeout(patience) {
            Ok(Ok(file)) => return Ok(file),
            Ok(Err(e)) => {
                last = e;
                open -= 1;
            }
            Err(_) => {}
        }
    }
}
