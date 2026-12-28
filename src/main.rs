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

use app::{AppInfo, Choice, Chosen, DepotInfo, choose};
use auth::Session;
use cm::Cm;
use download::{Config, Depot};
use err::{Context, Error, Res};
use manifest::Manifest;
use pb::Fields;
use std::path::{Path, PathBuf};
use ui::{size, style};

const HELP: &str = "\
SteamGrab downloads your Steam games.

  steamgrab <game.zip | game.lua | folder>   from depot keys and manifests, no login needed
  steamgrab <app id | store link | name>     from your account

  steamgrab login          log in with a QR code
  steamgrab login <user>   log in with a password
  steamgrab logout         forget the login
  steamgrab list [text]    show the games you own
  steamgrab info <game>    show the depots of a game without downloading
  steamgrab update         get the newest SteamGrab (with --check: only look for it)

Running a download again continues, repairs or updates it.

Options
  -o, --out <folder>     where to put the game (default: a folder with its name)
      --os <name>        windows, linux or macos (default: this system, else windows)
      --arch <32|64>     default: 64 if the game has it
      --lang <name>      default: english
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
  -h, --help / -V, --version
";

struct Args {
    words: Vec<String>,
    out: Option<PathBuf>,
    choice: Choice,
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

fn parse_args() -> Res<Args> {
    let choice = Choice { os: None, arch: None, lang: "english".into(), low_violence: false, all: false, depots: Vec::new() };
    let mut a = Args {
        words: Vec::new(),
        out: None,
        choice,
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
            "--lang" => a.choice.lang = value()?.to_lowercase(),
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
    match words[..] {
        [] => {
            print!("{HELP}");
            Ok(())
        }
        ["login"] => auth::with_qr(),
        ["login", user] => auth::with_password(user),
        ["logout"] => Session::forget(),
        ["update" | "upgrade"] => update::run(args.check),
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

fn library() -> Res<Vec<(u32, String)>> {
    match online()? {
        (mut cm, true) => cm.library(),
        _ => bail!("you are not logged in, run: steamgrab login"),
    }
}

fn list(filter: &str) -> Res {
    let low = filter.to_lowercase();
    let mut games = library()?;
    games.retain(|g| g.1.to_lowercase().contains(&low));
    if games.is_empty() {
        bail!("no game in your library matches {filter:?}");
    }
    for (id, name) in games {
        ui::out(&format!("{id:>8}  {name}"));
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
    let mut hits: Vec<_> = library()?.into_iter().filter(|g| g.1.to_lowercase().contains(&low)).collect();
    if let Some(i) = hits.iter().position(|g| g.1.to_lowercase() == low) {
        hits.swap(0, i);
        hits.truncate(1);
    }
    match &hits[..] {
        [] => bail!("{what:?} is neither a file nor a game in your library"),
        [one] => Ok(one.0),
        _ => {
            let names: Vec<_> = hits.iter().take(20).map(|g| format!("\n{:>8}  {}", g.0, g.1)).collect();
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
    let Chosen { skip, fold_case } = choose(&infos, &args.choice);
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
    if only_info {
        if info.branches.len() > 1 {
            say(format!("Branches: {}", info.branches.join(", ")));
        }
        return Ok(());
    }

    // A server of the user's own only gets the chunks; manifests always come from Steam.
    let local_cdn = args.cdn.is_some() && offers.iter().zip(&skip).all(|(o, s)| s.is_some() || o.manifest.is_some());
    let steam = if local_cdn { Vec::new() } else { servers(app)? };
    let mut depots = Vec::new();
    let (mut missing, mut only_shared) = (0, true);
    for (o, _) in offers.into_iter().zip(skip).filter(|x| x.1.is_none()) {
        let id = o.info.id;
        let made = match (o.key, o.manifest) {
            (Some(key), Some(manifest)) => Ok(Depot { id, key, manifest }),
            (key, _) => fetch_manifest(&mut cm, app, &o.info, key, o.gid, args, &steam),
        };
        match made {
            Ok(d) => {
                only_shared &= o.info.from != 0;
                depots.push(d);
            }
            Err(e) => {
                eprintln!("{} depot {id}: {}", style("33", "Skipped"), e.0);
                missing += 1;
            }
        }
    }
    // Redistributables alone are no use without the game.
    if depots.is_empty() || missing > 0 && only_shared {
        bail!("there is nothing left to download");
    }
    let fallback = [&info.dir, &name].map(|s| folder_name(s)).into_iter().find(|s| !s.is_empty()).unwrap_or(app.to_string());
    let dir = args.out.clone().unwrap_or_else(|| fallback.into());
    let cfg = Config {
        dir,
        verify: args.verify,
        conns: args.jobs,
        servers: args.cdn.clone().map_or(steam, |h| vec![h]),
        https: args.https,
        fold_case,
        only: args.only.clone(),
    };
    let s = download::run(&mut depots, &cfg).map_err(|e| Error(format!("{}\nRun the same command again to continue.", e.0)))?;
    if s.files == 0 && !args.only.is_empty() {
        bail!("no file matches --only");
    }
    let secs = s.time.as_secs_f64();
    let shown = std::path::absolute(&cfg.dir).unwrap_or(cfg.dir);
    if s.written + s.reused == 0 && s.removed == 0 {
        eprintln!("{} {} files are up to date in {}", style("1;32", "Done."), s.files, shown.display());
    } else {
        let mut line = format!("{} files in {secs:.1} s", s.files);
        if s.fetched > 0 {
            line += &format!(", downloaded {} ({}/s)", size(s.fetched), size((s.fetched as f64 / secs.max(0.001)) as u64));
        }
        if s.reused > 0 {
            line += &format!(", kept {}", size(s.reused));
        }
        if s.removed > 0 {
            line += &format!(", removed {} old files", s.removed);
        }
        eprintln!("{} {line}\n{}", style("1;32", "Done."), shown.display());
    }
    if missing > 0 {
        bail!("{missing} of the depots above could not be downloaded");
    }
    Ok(())
}

/// Gets whatever a depot still lacks (key, manifest) with the account.
fn fetch_manifest(
    cm: &mut Option<Cm>,
    app: u32,
    d: &DepotInfo,
    key: Option<[u8; 32]>,
    gid: u64,
    args: &Args,
    servers: &[String],
) -> Res<Depot> {
    if cm.is_none() {
        // A lua script without its manifest: only the account can help.
        if Session::load().is_none() {
            bail!("manifest {}_{gid}.manifest is missing, and fetching it needs a login (steamgrab login)", d.id);
        }
        *cm = Some(online()?.0);
    }
    let Some(cm) = cm else { bail!("not connected") };
    let owner = if d.from != 0 { d.from } else { app };
    let key = match key {
        Some(k) => k,
        None => cm.depot_key(d.id, owner)?.ok_or("your account does not own it")?,
    };
    let code = cm.manifest_code(owner, d.id, gid, &args.branch)?;
    if code == 0 {
        bail!("Steam does not hand out manifest {gid}");
    }
    let mut last = Error("there is no content server".into());
    for host in servers.iter().take(4) {
        match http::get(host, &format!("/depot/{}/manifest/{gid}/5/{code}", d.id)) {
            Ok(raw) => {
                let manifest = Manifest::parse(&raw, Some(&key))?;
                if manifest.depot != d.id || manifest.gid != gid {
                    bail!("the server sent a different manifest than requested");
                }
                return Ok(Depot { id: d.id, key, manifest });
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}
