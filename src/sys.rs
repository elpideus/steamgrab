//! The few things the standard library leaves to the operating system.

use crate::bail;
use crate::err::{Context, Res};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[cfg(unix)]
pub fn random(buf: &mut [u8]) {
    unsafe extern "C" {
        fn getentropy(buf: *mut u8, len: usize) -> i32;
    }
    for part in buf.chunks_mut(256) {
        // SAFETY: the pointer and length describe `part`, which is at most 256 bytes long.
        let r = unsafe { getentropy(part.as_mut_ptr(), part.len()) };
        assert!(r == 0, "the system has no random numbers");
    }
}

#[cfg(windows)]
pub fn random(buf: &mut [u8]) {
    #[link(name = "bcryptprimitives", kind = "raw-dylib")]
    unsafe extern "system" {
        fn ProcessPrng(buf: *mut u8, len: usize) -> i32;
    }
    // SAFETY: the pointer and length describe `buf`.
    unsafe { ProcessPrng(buf.as_mut_ptr(), buf.len()) };
}

pub fn random_array<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    random(&mut b);
    b
}

/// Switches the terminal's echo of typed characters.
#[cfg(unix)]
fn echo(on: bool) {
    unsafe extern "C" {
        fn tcgetattr(fd: i32, t: *mut u64) -> i32;
        fn tcsetattr(fd: i32, when: i32, t: *const u64) -> i32;
    }
    // Larger than `struct termios` everywhere. The local flags are its fourth member:
    // 4-byte members on Linux, 8-byte ones on macOS. ECHO is 8 on both.
    let mut t = [0u64; 32];
    // SAFETY: `t` has room for the structure, and only bits it was filled with are changed.
    unsafe {
        if tcgetattr(0, t.as_mut_ptr()) != 0 {
            return;
        }
        let bytes = t.as_mut_ptr() as *mut u8;
        let flags = bytes.add(if cfg!(target_vendor = "apple") { 24 } else { 12 }) as *mut u32;
        *flags = if on { *flags | 8 } else { *flags & !8 };
        tcsetattr(0, 0, t.as_ptr());
    }
}

#[cfg(windows)]
unsafe extern "system" {
    fn GetStdHandle(n: u32) -> isize;
    fn GetConsoleMode(h: isize, mode: *mut u32) -> i32;
    fn SetConsoleMode(h: isize, mode: u32) -> i32;
    fn CancelIoEx(h: isize, operation: *mut std::ffi::c_void) -> i32;
}

#[cfg(windows)]
fn echo(on: bool) {
    // SAFETY: plain console calls on this process' standard input (-10). ENABLE_ECHO_INPUT is 4.
    unsafe {
        let (h, mut mode) = (GetStdHandle(-10i32 as u32), 0);
        if GetConsoleMode(h, &mut mode) != 0 {
            SetConsoleMode(h, if on { mode | 4 } else { mode & !4 });
        }
    }
}

/// The classic Windows console only understands colors and cursor movement on request.
#[cfg(windows)]
pub fn prepare_terminal() {
    // SAFETY: plain console calls on this process' own output (-11) and error output (-12).
    // ENABLE_VIRTUAL_TERMINAL_PROCESSING is 4.
    for n in [-11i32, -12] {
        unsafe {
            let (h, mut mode) = (GetStdHandle(n as u32), 0);
            if GetConsoleMode(h, &mut mode) != 0 {
                SetConsoleMode(h, mode | 4);
            }
        }
    }
}

#[cfg(not(windows))]
pub fn prepare_terminal() {}

/// Asks for a line of text. `None` when the input has ended.
pub fn ask(prompt: &str, secret: bool) -> Option<String> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let hide = secret && std::io::stdin().is_terminal();
    if hide {
        echo(false);
    }
    let mut s = String::new();
    let n = std::io::stdin().lock().read_line(&mut s);
    if hide {
        echo(true);
        eprintln!();
    }
    n.ok().filter(|&n| n > 0)?;
    s.truncate(s.trim_end_matches(['\r', '\n']).len());
    Some(s)
}

/// Closes a connection that another thread may be waiting on, and wakes that thread.
pub fn hang_up(s: &std::net::TcpStream) {
    let _ = s.shutdown(std::net::Shutdown::Both);
    // Elsewhere that is enough. Windows only refuses to wait from now on, and leaves alone
    // whoever is waiting already.
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        // SAFETY: the socket is open, and a null pointer means all of its operations.
        unsafe { CancelIoEx(s.as_raw_socket() as isize, std::ptr::null_mut()) };
    }
}

/// Lets a file share the data of another one, without copying it. Only some file systems
/// can do that, such as Btrfs and XFS.
#[cfg(target_os = "linux")]
pub fn share_data(from: &std::fs::File, to: &std::fs::File) -> bool {
    use std::ffi::c_ulong;
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn ioctl(fd: i32, request: c_ulong, ...) -> i32;
    }
    const FICLONE: c_ulong = 0x4004_9409;
    // SAFETY: this request takes another open file as its argument, and no memory.
    unsafe { ioctl(to.as_raw_fd(), FICLONE, from.as_raw_fd()) == 0 }
}

#[cfg(not(target_os = "linux"))]
pub fn share_data(_: &std::fs::File, _: &std::fs::File) -> bool {
    false
}

fn var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The folder for this run only, if there is one (`--config`).
static CONFIG: OnceLock<PathBuf> = OnceLock::new();

/// In the usual settings folder: the path of the one that is used instead.
const ELSEWHERE: &str = "location";

/// Folder for the saved login.
pub fn config_dir() -> Option<PathBuf> {
    CONFIG.get().cloned().or_else(|| var("STEAMGRAB_HOME")).or_else(moved_config).or_else(usual_config)
}

/// The folder the user chose with `steamgrab config`.
fn moved_config() -> Option<PathBuf> {
    let to = std::fs::read_to_string(usual_config()?.join(ELSEWHERE)).ok()?;
    Some(to.trim_end_matches(['\r', '\n']).into()).filter(|p: &PathBuf| p.is_absolute())
}

/// The chosen folder, if it is not there, for example because its drive is not plugged in.
pub fn lost_config() -> Option<PathBuf> {
    config_dir().filter(|d| moved_config().as_ref() == Some(d) && !d.is_dir())
}

/// Uses another folder for this run, and creates it.
pub fn use_config(dir: &str) -> Res {
    let dir = std::path::absolute(dir).context(dir)?;
    std::fs::create_dir_all(&dir).context(dir.display())?;
    let _ = CONFIG.set(dir);
    Ok(())
}

/// Moves the settings to another folder for good, and creates it. The usual folder keeps a
/// note that says where they are.
pub fn move_config(dir: &str) -> Res<PathBuf> {
    if CONFIG.get().is_some() {
        bail!("--config is for a single run, so it does not go with steamgrab config");
    }
    if let Some(d) = var("STEAMGRAB_HOME") {
        bail!("STEAMGRAB_HOME is set to {}, which takes precedence", d.display());
    }
    let (Some(usual), Some(old)) = (usual_config(), config_dir()) else { bail!("there is no home folder to keep a note in") };
    let new = std::path::absolute(dir).context(dir)?;
    std::fs::create_dir_all(&new).context(new.display())?;
    std::fs::create_dir_all(&usual).context(usual.display())?;
    let same = |a: &Path, b: &Path| a == b || a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b));
    if same(&new, &old) {
        return Ok(old);
    }
    let (from, to) = (old.join("session"), new.join("session"));
    let login = std::fs::read(&from).ok();
    if let Some(login) = &login {
        if to.exists() {
            bail!("{} already has a login. To use that one, run steamgrab logout first", new.display());
        }
        write_private(&to, login).context(to.display())?;
    }
    let note = usual.join(ELSEWHERE);
    if same(&new, &usual) {
        std::fs::remove_file(&note).context(note.display())?;
    } else {
        std::fs::write(&note, format!("{}\n", new.display())).context(note.display())?;
    }
    if login.is_some() {
        std::fs::remove_file(&from).context(from.display())?;
    }
    // Only goes away when nothing else is in it.
    let _ = std::fs::remove_dir(&old);
    Ok(new)
}

/// Where the settings are unless the user wants them elsewhere.
pub fn usual_config() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        var("APPDATA")?
    } else if cfg!(target_vendor = "apple") {
        var("HOME")?.join("Library/Application Support")
    } else {
        var("XDG_CONFIG_HOME").or_else(|| Some(var("HOME")?.join(".config")))?
    };
    Some(base.join("steamgrab"))
}

/// Writes a file that only the current user can read.
pub fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(data)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    #[test]
    fn hanging_up_wakes_whoever_waits() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        for already_waiting in [true, false] {
            let mut reader = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            let _silent = server.accept().unwrap();
            reader.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let handle = reader.try_clone().unwrap();
            let start = Instant::now();
            let waiting = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(if already_waiting { 0 } else { 300 }));
                let _ = reader.read(&mut [0; 9]);
            });
            std::thread::sleep(Duration::from_millis(if already_waiting { 300 } else { 0 }));
            super::hang_up(&handle);
            waiting.join().unwrap();
            assert!(start.elapsed() < Duration::from_secs(5), "{already_waiting}: took {:?}", start.elapsed());
        }
    }
}
