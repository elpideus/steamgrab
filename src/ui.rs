use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

pub fn size(n: u64) -> String {
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 999.5 && unit < 4 {
        v /= 1000.0;
        unit += 1;
    }
    let digits = if unit == 0 || v >= 99.95 { 0 } else { 1 };
    format!("{v:.digits$} {}", ["B", "kB", "MB", "GB", "TB"][unit])
}

fn clock(s: u64) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Prints a line of results. A reader that has seen enough (`| head`) ends the program.
pub fn out(line: &str) {
    if writeln!(std::io::stdout(), "{line}").is_err() {
        std::process::exit(0);
    }
}

/// Styles `s` when the output understands it.
pub fn style(code: &str, s: &str) -> String {
    if std::io::stderr().is_terminal() && std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// A progress line that redraws itself, or stays silent when nobody can see it.
pub struct Bar {
    tty: bool,
    label: &'static str,
    drawn: Option<Instant>,
    /// Smoothed speed in bytes per second and the sample it is based on.
    speed: f64,
    last: (Instant, u64),
}

impl Bar {
    pub fn new(label: &'static str) -> Bar {
        Bar { tty: std::io::stderr().is_terminal(), label, drawn: None, speed: 0.0, last: (Instant::now(), 0) }
    }

    pub fn draw(&mut self, done: u64, total: u64) {
        if !self.tty || self.drawn.is_some_and(|t| t.elapsed() < Duration::from_millis(100)) {
            return;
        }
        self.drawn = Some(Instant::now());
        let dt = self.last.0.elapsed().as_secs_f64();
        if dt >= 0.5 {
            let now = done.saturating_sub(self.last.1) as f64 / dt;
            self.speed = if self.speed == 0.0 { now } else { self.speed * 0.7 + now * 0.3 };
            self.last = (Instant::now(), done);
        }
        let part = (done as f64 / total.max(1) as f64).min(1.0);
        let fill = (part * 24.0) as usize;
        let eta = if self.speed > 1.0 { clock((total.saturating_sub(done) as f64 / self.speed) as u64) } else { "-:--".into() };
        eprint!(
            "\r\x1b[K{} {}{} {:5.1}%  {} / {}  {}/s  {eta}",
            self.label,
            style("32", &"█".repeat(fill)),
            style("90", &"░".repeat(24 - fill)),
            part * 100.0,
            size(done),
            size(total),
            size(self.speed as u64),
        );
        let _ = std::io::stderr().flush();
    }

    pub fn clear(&mut self) {
        if self.drawn.take().is_some() {
            eprint!("\r\x1b[K");
        }
    }
}
