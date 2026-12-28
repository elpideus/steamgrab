//! Replaces the program with the newest release.

use crate::bail;
use crate::err::{Context, Error, Res};
use crate::{http, ui};
use std::path::Path;
use std::{fs, io};

/// Where the releases are. A fork can name its own when it builds.
const RELEASES: &str = match option_env!("STEAMGRAB_RELEASES") {
    Some(url) => url,
    None => "https://github.com/elpideus/steamgrab/releases",
};

/// The file of a release that is this program, on systems that have one.
const FILE: &str = if cfg!(all(windows, target_arch = "x86_64")) {
    "steamgrab.exe"
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "steamgrab-linux-x86_64"
} else {
    ""
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn run(only_check: bool) -> Res {
    // This address leads to the page of the newest release, ".../tag/v1.2.3".
    let page = http::redirect(&format!("{RELEASES}/latest")).context("cannot check for updates")?;
    let Some(new) = page.rsplit_once("/tag/v").map(|x| x.1).filter(|v| number(v).is_some()) else {
        bail!("there is no release yet, see {RELEASES}");
    };
    if number(new) <= number(VERSION) {
        ui::out(&format!("SteamGrab {VERSION} is up to date."));
        return Ok(());
    }
    if only_check {
        ui::out(&format!("SteamGrab {new} is available, you have {VERSION}. Get it with: steamgrab update"));
        ui::out(&format!("What's new: {page}"));
        return Ok(());
    }
    if FILE.is_empty() {
        bail!("SteamGrab {new} is available, but not ready-made for this system. Build it from the source: {page}");
    }
    eprintln!("Downloading SteamGrab {new}...");
    let get = |file: &str| {
        http::fetch(&format!("{RELEASES}/download/v{new}/{file}")).map_err(|e| match e.0.ends_with("HTTP 404") {
            // A release can be published a few minutes before its files are built.
            true => Error(format!("SteamGrab {new} was just released and is not ready yet, try again in a few minutes")),
            false => e,
        })
    };
    let sums = get("SHA256SUMS")?;
    let program = get(FILE)?;
    let Some(sum) = sum_of(&String::from_utf8_lossy(&sums), FILE) else { bail!("the release has no checksum for {FILE}") };
    if ring::digest::digest(&ring::digest::SHA256, &program).as_ref() != sum {
        bail!("the download is damaged, try again");
    }
    install(&program, new)?;
    ui::out(&format!("Updated SteamGrab {VERSION} to {new}."));
    ui::out(&format!("What's new: {page}"));
    Ok(())
}

/// Splits "1.2.3" or "1.2.3-beta.1" into something that compares in the right order.
fn number(v: &str) -> Option<([u32; 3], bool)> {
    let (v, stable) = v.split_once('-').map_or((v, true), |x| (x.0, false));
    let mut n = v.split('.').map(|p| p.parse().ok());
    let n3 = [n.next()??, n.next()??, n.next()??];
    n.next().is_none().then_some((n3, stable))
}

/// Finds a file in the output of `sha256sum`.
fn sum_of(sums: &str, file: &str) -> Option<[u8; 32]> {
    let line = sums.lines().find(|l| l.split_whitespace().nth(1).is_some_and(|n| n.trim_start_matches('*') == file))?;
    crate::bundle::unhex(line.split_whitespace().next()?)
}

fn install(program: &[u8], version: &str) -> Res {
    let exe = std::env::current_exe().context("cannot find this program")?;
    // In the same folder, so that the last step is a mere renaming.
    let new = exe.with_file_name(format!(".steamgrab-{}{}", std::process::id(), std::env::consts::EXE_SUFFIX));
    let done = write(&exe, &new, program).map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => Error(format!(
            "no permission to change {}. Run the update with more rights, or download it from {RELEASES}/latest",
            exe.display()
        )),
        _ => Error(format!("{}: {e}", new.display())),
    });
    let done = done.and_then(|_| {
        // Nothing is lost if the new version cannot run here, as with an old system library.
        let said = std::process::Command::new(&new).arg("--version").output();
        if !said.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == format!("steamgrab {version}")) {
            bail!("SteamGrab {version} does not start on this system, so {VERSION} stays");
        }
        swap(&exe, &new).context(exe.display())
    });
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
}

fn write(exe: &Path, new: &Path, program: &[u8]) -> io::Result<()> {
    let mut f = fs::File::create(new)?;
    io::Write::write_all(&mut f, program)?;
    if cfg!(unix) {
        f.set_permissions(fs::metadata(exe)?.permissions())?;
    }
    f.sync_all()
}

#[cfg(not(windows))]
fn swap(exe: &Path, new: &Path) -> io::Result<()> {
    fs::rename(new, exe)
}

/// Windows does not let go of the file of a running program, but it can be renamed.
#[cfg(windows)]
fn swap(exe: &Path, new: &Path) -> io::Result<()> {
    let old = exe.with_extension("exe.old");
    let _ = fs::remove_file(&old);
    fs::rename(exe, &old)?;
    fs::rename(new, exe).inspect_err(|_| {
        let _ = fs::rename(&old, exe);
    })
}

/// Removes what `swap` had to leave behind the last time.
pub fn clean_up() {
    if cfg!(windows)
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = fs::remove_file(exe.with_extension("exe.old"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        let newer = |a: &str, b: &str| number(a).unwrap() > number(b).unwrap();
        assert!(newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.0") && newer("0.2.1", "0.2.0") && newer("1.0.0", "1.0.0-rc.1"));
        assert!(!newer("0.2.0", "0.2.0") && !newer("0.1.9", "0.2.0") && !newer("1.0.0-rc.1", "1.0.0"));
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1.2.3/../x", "v1.2.3"] {
            assert!(number(bad).is_none(), "{bad}");
        }
        assert!(number(VERSION).is_some());
    }

    #[test]
    fn checksums_are_found() {
        let (a, b) = ("a1".repeat(32), "b2".repeat(32));
        let sums = format!("{a}  steamgrab.exe\n{b} *steamgrab-linux-x86_64\nshort  other\n");
        assert_eq!(sum_of(&sums, "steamgrab.exe"), Some([0xA1; 32]));
        assert_eq!(sum_of(&sums, "steamgrab-linux-x86_64"), Some([0xB2; 32]));
        assert_eq!((sum_of(&sums, "steamgrab"), sum_of(&sums, "other")), (None, None));
    }
}
