//! Pokretanje vanjskih alata (ffprobe/ffmpeg) sa rokom.
//!
//! Bez roka jedan pokvaren fajl ili zaglavljen GPU driver drzi `spawn_blocking`
//! thread zauvek. Pipes se citaju u zasebnim threadovima da pun buffer ne
//! blokira proces prije nego istekne rok.

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Pokreni `Command` i cekaj najvise `rok`; prekoracenje ubija proces.
pub fn izvrsi(cmd: &mut Command, rok: Duration) -> Option<Output> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let citac_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let citac_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let pocetak = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if pocetak.elapsed() > rok {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => break None,
        }
    };

    let stdout = citac_out.join().unwrap_or_default();
    let stderr = citac_err.join().unwrap_or_default();
    let status = status?;
    Some(Output { status, stdout, stderr })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn kills_a_process_that_exceeds_the_deadline() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 5"]);
        let pocetak = Instant::now();
        assert!(izvrsi(&mut cmd, Duration::from_millis(300)).is_none());
        assert!(pocetak.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn returns_output_for_fast_command() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "echo hello"]);
        let out = izvrsi(&mut cmd, Duration::from_secs(5)).expect("izlaz");
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("hello"));
    }
}
