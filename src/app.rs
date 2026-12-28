//! What Steam says about an app's depots, and the choice of the ones to install.

use crate::cm::Cm;
use crate::err::Res;
use crate::kv::Kv;

#[derive(Default)]
pub struct AppInfo {
    pub name: String,
    /// Folder name the developer chose.
    pub dir: String,
    pub depots: Vec<DepotInfo>,
    pub branches: Vec<String>,
}

#[derive(Default, Clone)]
pub struct DepotInfo {
    pub id: u32,
    pub name: String,
    /// Comma-separated systems; empty means all.
    os: String,
    arch: String,
    lang: String,
    low_violence: bool,
    /// Not part of a normal installation, often because it replaces files of one.
    optional: bool,
    /// The app that owns a shared depot.
    pub from: u32,
    pub dlc: u32,
    /// Branch, manifest and size on disk.
    pub manifests: Vec<(String, u64, u64)>,
}

#[derive(Clone)]
pub struct Choice {
    pub os: Option<String>,
    pub arch: Option<String>,
    pub lang: String,
    pub low_violence: bool,
    pub all: bool,
    pub depots: Vec<u32>,
}

impl AppInfo {
    pub fn fetch(cm: &mut Cm, app: u32) -> Res<AppInfo> {
        let kv = cm.app_info(app)?;
        let mut info = AppInfo {
            name: kv.at(&["common", "name"]).text.clone(),
            dir: kv.at(&["config", "installdir"]).text.clone(),
            branches: kv.at(&["depots", "branches"]).kids.iter().map(|b| b.key.clone()).collect(),
            depots: kv.at(&["depots"]).kids.iter().filter_map(DepotInfo::parse).collect(),
        };
        // Shared depots only name their owner, which has the rest.
        let owners: Vec<u32> = info.depots.iter().filter(|d| d.from != 0 && d.manifests.is_empty()).map(|d| d.from).collect();
        for (i, &owner) in owners.iter().enumerate() {
            if owner == app || owners[..i].contains(&owner) {
                continue;
            }
            let Ok(kv) = cm.app_info(owner) else { continue };
            for d in info.depots.iter_mut().filter(|d| d.from == owner) {
                if let Some(o) = DepotInfo::parse(kv.at(&["depots", &d.id.to_string()])) {
                    d.manifests = o.manifests;
                    if d.os.is_empty() {
                        d.os = o.os;
                    }
                }
            }
        }
        Ok(info)
    }
}

impl DepotInfo {
    fn parse(kv: &Kv) -> Option<DepotInfo> {
        let conf = |k: &str| kv.at(&["config", k]).text.to_lowercase();
        let num = |s: &str| s.parse().unwrap_or(0);
        let manifests = kv.at(&["manifests"]).kids.iter().filter_map(|m| {
            // Older entries hold the bare manifest id.
            let gid = if m.kids.is_empty() { &m.text } else { &m.at(&["gid"]).text };
            Some((m.key.clone(), gid.parse().ok()?, m.at(&["size"]).text.parse().unwrap_or(0)))
        });
        Some(DepotInfo {
            id: kv.key.parse().ok()?,
            name: kv.at(&["name"]).text.clone(),
            os: conf("oslist"),
            arch: conf("osarch"),
            lang: conf("language"),
            low_violence: conf("lowviolence") == "1",
            optional: kv.at(&["optional"]).text == "1",
            from: num(&kv.at(&["depotfromapp"]).text) as u32,
            dlc: num(&kv.at(&["dlcappid"]).text) as u32,
            manifests: manifests.collect(),
        })
    }

    /// A stand-in for a depot Steam says nothing about.
    pub fn unknown(id: u32) -> DepotInfo {
        DepotInfo { id, ..DepotInfo::default() }
    }

    /// Takes the name from a lua script. It can reveal a low violence version that Steam
    /// does not mark as such.
    pub fn set_name(&mut self, name: String) {
        let low = name.to_lowercase();
        self.low_violence |=
            low.contains("low violence") || low.contains("lowviolence") || low.split([' ', '_', '-']).any(|w| w == "lv");
        self.name = name;
    }

    pub fn is_low_violence(&self) -> bool {
        self.low_violence
    }

    pub fn is_for(&self, lang: &str) -> bool {
        self.lang == lang
    }

    fn runs_on(&self, os: &str) -> bool {
        self.os.is_empty() || self.os.split(',').any(|o| o.trim() == os)
    }

    /// Short summary of what the depot is for.
    pub fn tags(&self) -> String {
        let mut t: Vec<String> = [&self.os, &self.arch, &self.lang].into_iter().filter(|s| !s.is_empty()).cloned().collect();
        if self.arch.len() == 2 {
            let at = !self.os.is_empty() as usize;
            t[at] += "-bit";
        }
        if self.low_violence {
            t.push("low violence".into());
        }
        if self.dlc != 0 {
            t.push(format!("DLC {}", self.dlc));
        }
        if self.from != 0 {
            t.push("shared".into());
        }
        t.join(", ")
    }
}

/// The outcome of `choose`.
pub struct Chosen {
    /// For each depot, why it is left out.
    pub skip: Vec<Option<String>>,
    /// Whether names that differ only in case mean the same folder. True unless this is
    /// known to be a Linux build, because a script alone does not tell the system.
    pub fold_case: bool,
}

/// Decides which depots belong to one working installation.
pub fn choose(depots: &[DepotInfo], c: &Choice) -> Chosen {
    let host = if cfg!(windows) {
        "windows"
    } else if cfg!(target_vendor = "apple") {
        "macos"
    } else {
        "linux"
    };
    // Without a native version, the Windows one is what Wine and Proton need.
    let native = depots.iter().any(|d| !d.os.is_empty() && d.runs_on(host));
    let bound = depots.iter().any(|d| !d.os.is_empty());
    let os = c.os.clone().unwrap_or_else(|| if native || !bound { host } else { "windows" }.to_string());

    let fits: Vec<&DepotInfo> = depots.iter().filter(|d| d.runs_on(&os)).collect();
    let arch = c.arch.clone().unwrap_or_else(|| if fits.iter().any(|d| d.arch == "64") { "64" } else { "32" }.to_string());
    let has_lang = fits.iter().any(|d| d.lang == c.lang);
    let lang = if has_lang { &c.lang } else { "english" };

    let skip = depots.iter().map(|d| {
        if !c.depots.is_empty() {
            return (!c.depots.contains(&d.id)).then(|| "not selected".into());
        }
        if c.all {
            return None;
        }
        if !d.runs_on(&os) {
            return Some(format!("for {}", d.os));
        }
        if !d.arch.is_empty() && d.arch != arch {
            return Some(format!("for {}-bit systems", d.arch));
        }
        if !d.lang.is_empty() && d.lang != lang {
            return Some(format!("{} language", d.lang));
        }
        if d.low_violence {
            return (!c.low_violence).then(|| "low violence version".into());
        }
        d.optional.then(|| "optional".into())
    });
    let skip = skip.collect();
    Chosen { skip, fold_case: os != "linux" || c.os.is_none() && !native }
}

/// The languages there is a separate version for, on the chosen system.
pub fn languages(depots: &[DepotInfo], c: &Choice) -> Vec<String> {
    let has = |lang: &str, part: fn(&DepotInfo, &str) -> bool| {
        let r = choose(depots, &Choice { lang: lang.into(), ..c.clone() });
        depots.iter().zip(r.skip).any(|(d, skip)| skip.is_none() && part(d, lang))
    };
    let mut all: Vec<String> = Vec::new();
    for d in depots {
        // They become folder names.
        let plain = !d.lang.is_empty() && d.lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if plain && !all.contains(&d.lang) && has(&d.lang, |d, lang| d.lang == lang) {
            all.push(d.lang.clone());
        }
    }
    // Some games only keep their translations apart. What is left is what a normal download gives.
    if !all.is_empty() && !all.iter().any(|l| l == "english") && has("english", |d, _| d.lang.is_empty() && d.from == 0) {
        all.insert(0, "english".into());
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#""10" { "common" { "name" "Game" } "depots" {
        "11" { "config" { "oslist" "windows" "osarch" "64" } "manifests" { "public" { "gid" "5" "size" "9" } } }
        "12" { "config" { "oslist" "windows" "osarch" "32" } "manifests" { "public" "6" } }
        "13" { "config" { "oslist" "linux" } }
        "14" { "config" { "language" "italian" } }
        "15" { "config" { "language" "english" } }
        "16" { "config" { "lowviolence" "1" } }
        "17" { }
        "18" { "optional" "1" } "branches" { "public" { } "beta" { } } } }"#;

    fn depots(doc: &str) -> Vec<DepotInfo> {
        Kv::parse(doc).kids.remove(0).at(&["depots"]).kids.iter().filter_map(DepotInfo::parse).collect()
    }

    #[test]
    fn languages_on_offer() {
        let on = |doc: &str, os: &str, low: bool| {
            let os = Some(os.to_string());
            languages(&depots(doc), &Choice { os, arch: None, lang: "x".into(), low_violence: low, all: false, depots: vec![] })
        };
        assert_eq!(on(DOC, "windows", false), ["italian", "english"]);
        // A plain version without a language of its own, translations for one system only,
        // one that is low violence, and a name that is no folder.
        let doc = r#""1" { "depots" { "2" { } "3" { "config" { "language" "french" "oslist" "windows" } }
            "4" { "config" { "language" "german" "lowviolence" "1" } } "5" { "config" { "language" "../x" } } } }"#;
        assert_eq!(on(doc, "windows", false), ["english", "french"]);
        assert_eq!(on(doc, "windows", true), ["english", "french", "german"]);
        assert!(on(doc, "linux", false).is_empty());
        // Redistributables are not a version of the game.
        let doc = r#""1" { "depots" { "2" { "depotfromapp" "7" } "3" { "config" { "language" "french" } } } }"#;
        assert_eq!(on(doc, "windows", false), ["french"]);
    }

    fn picked(f: impl Fn(&mut Choice)) -> Vec<u32> {
        let d = depots(DOC);
        assert_eq!((d.len(), d[0].manifests[0].1, d[1].manifests[0].1), (8, 5, 6));
        let mut c = Choice {
            os: Some("windows".into()),
            arch: None,
            lang: "english".into(),
            low_violence: false,
            all: false,
            depots: vec![],
        };
        f(&mut c);
        let r = choose(&d, &c);
        d.iter().zip(r.skip).filter(|x| x.1.is_none()).map(|x| x.0.id).collect()
    }

    #[test]
    fn choices() {
        assert_eq!(picked(|_| {}), [11, 15, 17]);
        assert_eq!(picked(|c| c.arch = Some("32".into())), [12, 15, 17]);
        assert_eq!(picked(|c| c.lang = "italian".into()), [11, 14, 17]);
        assert_eq!(picked(|c| c.lang = "french".into()), [11, 15, 17]);
        assert_eq!(picked(|c| c.os = Some("linux".into())), [13, 15, 17]);
        assert_eq!(picked(|c| c.low_violence = true), [11, 15, 16, 17]);
        assert_eq!(picked(|c| c.depots = vec![13]), [13]);
        let choice = |os: Option<&str>| Choice {
            os: os.map(str::to_string),
            arch: None,
            lang: "english".into(),
            low_violence: false,
            all: false,
            depots: vec![],
        };
        assert!(choose(&[DepotInfo::unknown(1)], &choice(None)).fold_case);
        assert!(!choose(&[DepotInfo::unknown(1)], &choice(Some("linux"))).fold_case);
        let low = |name: &str| {
            let mut d = DepotInfo::unknown(1);
            d.set_name(name.into());
            d.low_violence
        };
        assert!(low("gtasa_lv_content") && !low("level data"));
    }
}
