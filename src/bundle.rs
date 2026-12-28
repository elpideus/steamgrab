//! A lua script with depot keys plus the manifests it refers to, as a zip, a folder or loose files.

use crate::bail;
use crate::err::{Context, Res};
use crate::manifest::Manifest;
use std::path::Path;

pub struct Bundle {
    pub app: u32,
    /// Game name, taken from the script's comments.
    pub name: String,
    pub depots: Vec<BundleDepot>,
}

pub struct BundleDepot {
    pub id: u32,
    pub name: String,
    pub key: [u8; 32],
    /// The manifest the script asks for, 0 when it does not say.
    pub gid: u64,
    pub manifest: Option<Manifest>,
}

/// One `function(args) -- comment` call of the script.
struct Call<'a> {
    name: String,
    args: Vec<&'a str>,
    comment: &'a str,
}

fn calls(lua: &str) -> impl Iterator<Item = Call<'_>> {
    lua.lines().flat_map(|line| {
        let (mut code, comment) = line.split_once("--").unwrap_or((line, ""));
        let mut out = Vec::new();
        while let Some((name, rest)) = code.split_once('(') {
            let Some((args, rest)) = rest.split_once(')') else { break };
            let name = name.trim().trim_start_matches(';').trim().to_ascii_lowercase();
            let args = args.split(',').map(|a| a.trim().trim_matches(['"', '\''])).collect();
            out.push(Call { name, args, comment: comment.trim() });
            code = rest;
        }
        out
    })
}

pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let mut out = [0; N];
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn has_ext(name: &str, ext: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

pub fn load(path: &Path) -> Res<Bundle> {
    let shown = path.display();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    if has_ext(&path.to_string_lossy(), "zip") {
        let zip = std::fs::read(path).context(&shown)?;
        files = crate::zip::unzip(&zip, |n| has_ext(n, "lua") || has_ext(n, "manifest")).context(&shown)?;
    } else {
        let single = !path.is_dir();
        let dir = if single { path.parent().unwrap_or(path) } else { path };
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        if single {
            files.push((shown.to_string(), std::fs::read(path).context(&shown)?));
        }
        for e in std::fs::read_dir(dir).context(dir.display())? {
            let p = e?.path();
            let name = p.to_string_lossy();
            if has_ext(&name, "manifest") || !single && has_ext(&name, "lua") {
                files.push((name.to_string(), std::fs::read(&p).context(&name)?));
            }
        }
    }
    let mut scripts = files.iter().filter(|f| has_ext(&f.0, "lua"));
    let Some(lua) = scripts.next() else { bail!("{shown}: there is no .lua file in it") };
    if scripts.next().is_some() {
        bail!("{shown}: there are several .lua files in it, pass the one you want");
    }
    let mut b = parse(&String::from_utf8_lossy(&lua.1));
    if b.app == 0 {
        // Without a main application line, the file name is the next best hint.
        let stem = Path::new(&lua.0).file_stem().unwrap_or_default().to_string_lossy();
        b.app = stem.parse().unwrap_or(0);
    }
    if b.depots.is_empty() {
        bail!("{shown}: the script has no depot keys");
    }
    for d in &mut b.depots {
        // Named `<depot>_<manifest>.manifest`.
        let mut best: Option<(u64, &Vec<u8>)> = None;
        for (name, data) in files.iter().filter(|f| has_ext(&f.0, "manifest")) {
            let stem = Path::new(name).file_stem().unwrap_or_default().to_string_lossy();
            let Some((id, gid)) = stem.split_once('_') else { continue };
            let (Ok(id), Ok(gid)) = (id.parse::<u32>(), gid.parse::<u64>()) else { continue };
            if id == d.id && (d.gid == 0 || d.gid == gid) {
                if best.is_some() {
                    bail!("{shown}: depot {id} has several manifests and the script does not say which one to use");
                }
                best = Some((gid, data));
            }
        }
        if let Some((gid, data)) = best {
            let m = Manifest::parse(data, Some(&d.key)).context(format!("manifest of depot {}", d.id))?;
            if m.depot != d.id || m.gid != gid {
                bail!("manifest {}_{gid} really belongs to depot {}, manifest {}", d.id, m.depot, m.gid);
            }
            d.gid = gid;
            d.manifest = Some(m);
        }
    }
    Ok(b)
}

fn parse(lua: &str) -> Bundle {
    let mut b = Bundle { app: 0, name: String::new(), depots: Vec::new() };
    let mut gids = Vec::new();
    for c in calls(lua) {
        let id = c.args[0].parse().unwrap_or(0);
        match c.name.as_str() {
            "addappid" if id != 0 => {
                if b.app == 0 {
                    b.app = id;
                    b.name = c.comment.to_string();
                }
                if let Some(key) = c.args.get(2).and_then(|k| unhex(k)) {
                    b.depots.retain(|d| d.id != id);
                    b.depots.push(BundleDepot { id, name: c.comment.to_string(), key, gid: 0, manifest: None });
                }
            }
            "setmanifestid" => gids.push((id, c.args.get(1).and_then(|g| g.parse().ok()).unwrap_or(0))),
            _ => {}
        }
    }
    for (id, gid) in gids {
        if let Some(d) = b.depots.iter_mut().find(|d| d.id == id) {
            d.gid = gid;
        }
    }
    b
}

#[cfg(test)]
mod tests {
    #[test]
    fn script_variants() {
        let k = "ab".repeat(32);
        let lua = format!(
            "-- addappid(1, 1, \"{k}\")\naddappid(10) -- Some: Game\nAddAppId( 11 ,0,'{k}'); setManifestid(11,\"77\",5)\n\
             addappid(12)\naddappid(13,1,\"{k}\") -- extra"
        );
        let b = super::parse(&lua);
        assert_eq!((b.app, b.name.as_str()), (10, "Some: Game"));
        let got: Vec<_> = b.depots.iter().map(|d| (d.id, d.gid, d.key[0])).collect();
        assert_eq!(got, [(11, 77, 0xAB), (13, 0, 0xAB)]);
        assert_eq!(b.depots[1].name, "extra");
    }
}
