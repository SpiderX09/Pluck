//! Runs other programs: apt, snap, flatpak and dpkg.
//!
//! Two kinds, on purpose:
//! - Questions (`ask`) have a time limit, so a stuck package manager can't freeze Pluck.
//! - Changes (`change`) have none. Killing apt halfway could leave the system broken, so
//!   Pluck waits and reports what the command prints.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(30);

/// Runs a command that only looks something up. Fails if it takes too long.
pub fn ask(cmd: &mut Command) -> io::Result<Output> {
    ask_within(cmd, "", LIMIT)
}

/// The same, answering the command's questions with `input`.
pub fn ask_with_input(cmd: &mut Command, input: &str) -> io::Result<Output> {
    ask_within(cmd, input, LIMIT)
}

fn ask_within(cmd: &mut Command, input: &str, limit: Duration) -> io::Result<Output> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .env("LC_ALL", "C")
        .stdin(if input.is_empty() { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        // The command may finish without reading its input; that's fine.
        let _ = stdin.write_all(input.as_bytes());
    }
    let stdout = read_all(child.stdout.take());
    let stderr = read_all(child.stderr.take());

    let start = Instant::now();
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Output {
                status,
                stdout: stdout.join().unwrap_or_default(),
                stderr: stderr.join().unwrap_or_default(),
            });
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            // The readers aren't joined: a child of the command may still hold the pipes.
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{name} didn't answer within {} seconds", limit.as_secs()),
            ));
        }
        thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}

fn read_all(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// Runs a command that changes something, for as long as it takes. `say` gets each line it
/// prints. Returns how it ended and everything it printed.
pub fn change(cmd: &mut Command, say: &dyn Fn(&str)) -> io::Result<(ExitStatus, String)> {
    let mut child = cmd
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = read_all(child.stderr.take());
    let mut text = String::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            say(line.trim_end());
            text.push_str(&line);
            text.push('\n');
        }
    }
    let status = child.wait()?;
    text.push_str(&String::from_utf8_lossy(&stderr.join().unwrap_or_default()));
    Ok((status, text))
}

/// What to show for a line a package manager printed, if it says anything useful.
/// apt: "Removing foo (1.0) ..." → "Removing foo". snap: "foo removed".
pub fn progress_line(line: &str) -> Option<String> {
    let first_words = |n: usize| line.split_whitespace().take(n).collect::<Vec<_>>().join(" ");
    if line.starts_with("Purging configuration files for ") {
        return line
            .split_whitespace()
            .nth(4)
            .map(|pkg| format!("Removing the settings of {pkg}"));
    }
    if ["Removing ", "Unpacking ", "Setting up "].iter().any(|p| line.starts_with(p)) {
        return Some(first_words(if line.starts_with("Setting") { 3 } else { 2 }));
    }
    (line.ends_with(" removed") && line.split_whitespace().count() == 2).then(|| line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_up_on_a_stuck_command() {
        let start = Instant::now();
        let error = ask_within(Command::new("sleep").arg("20"), "", Duration::from_millis(200))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn returns_long_output_and_answers() {
        // More than a pipe holds, so reading has to happen while it runs.
        let out = ask(Command::new("head").args(["-c", "300000", "/dev/zero"])).unwrap();
        assert_eq!(out.stdout.len(), 300_000);
        let out = ask_with_input(&mut Command::new("cat"), "n\n").unwrap();
        assert_eq!(out.stdout, b"n\n");
    }

    #[test]
    fn reports_lines_while_changing() {
        let lines = std::cell::RefCell::new(Vec::new());
        let (status, text) = change(
            Command::new("sh").args(["-c", "echo one; echo two; echo bad >&2; exit 3"]),
            &|line| lines.borrow_mut().push(line.to_string()),
        )
        .unwrap();
        assert_eq!(status.code(), Some(3));
        assert_eq!(*lines.borrow(), ["one", "two"]);
        assert!(text.contains("two\nbad"));
    }

    #[test]
    fn picks_useful_progress() {
        let p = |s| progress_line(s);
        assert_eq!(p("Removing gnome-calculator (1:49.1) ...").as_deref(), Some("Removing gnome-calculator"));
        assert_eq!(p("Setting up foo (1.0) ...").as_deref(), Some("Setting up foo"));
        assert_eq!(
            p("Purging configuration files for foo (1.0) ...").as_deref(),
            Some("Removing the settings of foo")
        );
        assert_eq!(p("firefox removed").as_deref(), Some("firefox removed"));
        assert_eq!(p("Reading package lists..."), None);
    }
}
