//! Prozor + ožičenje: server se diže u pozadini, prozor pokazuje na njega.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Dnevnik: razina iz `RUSTIIO_LOG` (default `info`).
///
/// Desktop aplikacija inače ne bi ostavljala nikakav trag — kad je digne
/// `launchd`/`systemd`, ovaj izlaz ide u dnevnik te usluge.
fn init_logging() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let level = std::env::var("RUSTIIO_LOG").unwrap_or_else(|_| "info".to_string());
    let default = format!(
        "warn,rustiio={level},rustiio_core={level},rustiio_ssdp={level},rustiio_upnp={level},\
         rustiio_library={level},rustiio_cds={level},rustiio_http={level},rustiio_server={level}"
    );
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let fmt_layer = tracing_subscriber::fmt::layer().with_target(false);
    // Isti `BufferLayer` kao u CLI-ju — bez njega su /api/logs i /ws/logs u
    // desktop aplikaciji prazni (stranica Zapisnik ne pokazuje nista).
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(fmt_layer)
        .with(rustiio_server::api::logs::BufferLayer)
        .try_init();
}

mod paths;
mod server;

use tauri::Manager;

/// Boja prozora prije nego što webview iscrta sučelje — ista kao `--bg` u app.css.
/// Bez toga se pri otvaranju vidi bijeli blijesak pa tamno sučelje.
const PROZOR_BG: tauri::window::Color = tauri::window::Color(5, 7, 10, 255);

/// Standardni macOS meni. Bez njega nema About/Hide/Quit (⌘Q), ni Cut/Copy/Paste
/// prečica u webview-u — aplikacija se ponaša kao stranica, ne kao aplikacija.
#[cfg(target_os = "macos")]
fn postavi_meni(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, PredefinedMenuItem, Submenu};

    let aplikacija = Submenu::with_items(
        app,
        "Rustiio",
        true,
        &[
            &PredefinedMenuItem::about(app, None, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, None)?,
        ],
    )?;
    let uredjivanje = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    let prozor = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::close_window(app, None)?,
            &PredefinedMenuItem::fullscreen(app, None)?,
        ],
    )?;

    app.set_menu(Menu::with_items(
        app,
        &[&aplikacija, &uredjivanje, &prozor],
    )?)?;
    Ok(())
}

fn main() {
    init_logging();
    // Server prvo: prozor ima što pokazati čim se otvori.
    let config_path = match paths::config_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Rustiio: ne mogu odrediti mapu s configom: {error}");
            std::process::exit(1);
        }
    };
    let url = match server::spawn(config_path) {
        Ok(url) => url,
        Err(error) => {
            eprintln!("Rustiio: {error}");
            std::process::exit(1);
        }
    };

    tauri::Builder::default()
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            if let Err(error) = postavi_meni(app.handle()) {
                // Meni nije razlog da se aplikacija ne otvori.
                eprintln!("Rustiio: meni nije postavljen: {error}");
            }

            let address = url.parse()?;
            tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::External(address))
                .title("Rustiio")
                .inner_size(1280.0, 840.0)
                // Ispod 1000 px sučelje prelazi na mobilne tabove — u prozoru to
                // izgleda kao telefon u prozoru, pa je minimum na granici rasporeda.
                .min_inner_size(1000.0, 640.0)
                // Tamni naslovni pojas i ista boja prozora kao sučelje, bez blijeska.
                .theme(Some(tauri::Theme::Dark))
                .background_color(PROZOR_BG)
                .center()
                .build()?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Zatvaranje prozora gasi i server (SSDP byebye, praćenje mapa) i samu
            // aplikaciju — inače Tauri ostane živ bez prozora, a server drži port.
            if matches!(event, tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed) {
                server::stop();
                window.app_handle().exit(0);
            }
        })
        .build(tauri::generate_context!())
        .expect("Rustiio: prozor se nije pokrenuo")
        // Cmd+Q (predefined Quit) ne prolazi kroz CloseRequested — zato i ovde
        // gasimo server da SSDP posalje byebye i da se baza uredno zatvori.
        .run(|_app, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                server::stop();
            }
        });
}
