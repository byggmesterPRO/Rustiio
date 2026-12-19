//! Windows: pravi servis preko `sc.exe` (traži povišene ovlasti).
//!
//! # TODO (Windows build, nije probano na Windowsu)
//!
//! `sc create` upisuje obican konzolni binarij kao servis; Windows SCM zahteva
//! pravi servisni ulaz (`StartServiceCtrlDispatcherW` -> `ServiceMain`), inace
//! `sc start` padne sa greskom 1053 ("servis nije odgovorio na zahtjev").
//! Ovde se to ne moze kompajlirati ni isprobati (macOS/Linux razvoj), pa je
//! ostavljeno da se odradi kad se radi Windows build:
//!
//! 1. Dodati `[target.'cfg(windows)'.dependencies] windows-sys = { version = "0.61",
//!    features = ["Win32_System_Services", "Win32_Foundation", "Win32_System_Threading"] }`
//!    u `apps/rustiio/Cargo.toml`.
//! 2. U `windows.rs`: `pub fn pokreni_kao_servis(args: Vec<String>) -> bool` koji zove
//!    `StartServiceCtrlDispatcherW` sa tabelom od jednog unosa (`ServiceMain`); ako
//!    vrati gresku 1063 (`ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`), vracamo `false`
//!    i `main()` nastavlja normalno kao CLI (konzola).
//! 3. `ServiceMain`: `RegisterServiceCtrlHandlerExW` za STOP kontrolu, `SetServiceStatus`
//!    (START_PENDING pa RUNNING, ACCEPT_STOP); u threadu dignuti tokio runtime i
//!    `rustiio_server::boot(...)` + `serve(...)`, a STOP kontrola preko oneshot kanala
//!    zaustavi server kao u desktop aplikaciji (`Booted::serve`).
//! 4. U `apps/rustiio/src/main.rs`, na Windowsu pre `Cli::parse()`, probati
//!    `cmd::service::windows::pokreni_kao_servis(...)` (SCM salje iste argumente
//!    `run --config ...`); ako vrati `true`, izaci sa 0.
//! 5. Provera na Windowsu: `sc create`, `sc start`, `sc query` (RUNNING),
//!    `sc stop`, `sc delete`.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, bail};

use super::{Action, report, server_args};

pub const NAME: &str = "Rustiio";

/// `binPath=` za `sc create` (jedan string, kako `sc` ocekuje).
pub fn bin_path(exe: &Path, config_path: &Path) -> String {
    let args = server_args(exe, config_path);
    // `sc` prima cijelu naredbu kao jedan argument; citira se SVAKI put koji ima
    // razmak (program i config), a ne cela naredba u jednom paru navodnika.
    args.iter()
        .enumerate()
        .map(|(index, arg)| if index == 0 || index == 3 { format!("\"{arg}\"") } else { arg.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

fn sc(args: &[String]) -> anyhow::Result<bool> {
    let mut full: Vec<String> = vec!["sc.exe".to_string()];
    full.extend(args.iter().cloned());
    let status = Command::new(&full[0])
        .args(&full[1..])
        .status()
        .with_context(|| format!("pokretanje {}", full.join(" ")))?;
    Ok(status.success())
}

fn is_installed() -> bool {
    Command::new("sc.exe").arg("query").arg(NAME).output().map(|out| out.status.success()).unwrap_or(false)
}

pub fn run(action: Action, exe: &Path, config_path: &Path) -> anyhow::Result<()> {
    let file = Path::new("(Windows servis — registar)");
    match action {
        Action::Install => {
            if !is_installed() {
                let created = sc(&[
                    "create".to_string(),
                    NAME.to_string(),
                    format!("binPath= {}", bin_path(exe, config_path)),
                    "start= auto".to_string(),
                    "DisplayName= Rustiio media server".to_string(),
                ])?;
                if !created {
                    bail!("`sc create` nije prosao — otvori PowerShell kao administrator i ponovi");
                }
            }
            let started = sc(&["start".to_string(), NAME.to_string()])?;
            report(
                "Windows servis",
                file,
                is_installed(),
                if started { "servis je pokrenut" } else { "servis je upisan; pokreni ga: sc start Rustiio" },
            );
        }
        Action::Uninstall => {
            let _ = sc(&["stop".to_string(), NAME.to_string()]);
            let deleted = sc(&["delete".to_string(), NAME.to_string()])?;
            report(
                "Windows servis",
                file,
                false,
                if deleted { "servis je obrisan" } else { "servis nije bio upisan" },
            );
        }
        Action::Status => {
            report("Windows servis", file, is_installed(), "provjera: sc query Rustiio");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_path_quotes_program_and_config_separately() {
        let value = bin_path(
            Path::new("C:\\Program Files\\Rustiio\\rustiio.exe"),
            Path::new("C:\\Rustiio\\config.toml"),
        );
        // Exe i config idu u svoje navodnike; `sc` bi `"exe run --config cfg"`
        // proslijedio kao jednu stvar i program se ne bi pokrenuo.
        assert_eq!(
            value,
            "\"C:\\Program Files\\Rustiio\\rustiio.exe\" run --config \"C:\\Rustiio\\config.toml\""
        );
    }
}
