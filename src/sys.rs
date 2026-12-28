//! The few things the standard library leaves to the operating system.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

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

/// Folder for the saved login.
pub fn config_dir() -> Option<PathBuf> {
    let var = |v: &str| std::env::var_os(v).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(d) = var("STEAMGRAB_HOME") {
        return Some(d);
    }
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
