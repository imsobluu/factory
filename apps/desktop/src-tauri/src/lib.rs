use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Url, menu::Menu};

const CONFIG_FILE: &str = "desktop-config.json";
const DEFAULT_COORDINATOR_URL: &str = "http://127.0.0.1:8787";
const TRAY_ID: &str = "factory";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopEnv {
    is_desktop: bool,
    os: &'static str,
    arch: &'static str,
    version: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopConfig {
    coordinator_url: String,
}

impl DesktopConfig {
    fn read(dir: &Path) -> io::Result<Self> {
        match fs::read(dir.join(CONFIG_FILE)) {
            Ok(json) => Ok(serde_json::from_slice(&json)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self {
                coordinator_url: DEFAULT_COORDINATOR_URL.into(),
            }),
            Err(error) => Err(error),
        }
    }

    fn write(dir: &Path, url: &str) -> io::Result<()> {
        let url = url.trim();
        let invalid_url = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Coordinator URL must be an absolute HTTP(S) URL without credentials, a query, or a fragment",
            )
        };
        let parsed = Url::parse(url).map_err(|_| invalid_url())?;
        let scheme = url.split_once("://").map(|(scheme, _)| scheme);
        if !matches!(parsed.scheme(), "http" | "https")
            || !scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case(parsed.scheme()))
            || !parsed.has_host()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(invalid_url());
        }

        fs::create_dir_all(dir)?;
        let temp = tempfile::NamedTempFile::new_in(dir)?;
        let config = Self {
            coordinator_url: url.into(),
        };
        serde_json::to_writer(temp.as_file(), &config)?;
        temp.persist(dir.join(CONFIG_FILE))?;
        Ok(())
    }
}

#[tauri::command]
fn get_desktop_env(app: AppHandle) -> DesktopEnv {
    DesktopEnv {
        is_desktop: true,
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        version: app.package_info().version.to_string(),
    }
}

#[tauri::command]
fn get_coordinator_url(app: AppHandle) -> Result<String, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|error| error.to_string())?;
    DesktopConfig::read(&dir)
        .map(|config| config.coordinator_url)
        .map_err(|error| format!("Could not read desktop settings: {error}"))
}

#[tauri::command]
fn set_coordinator_url(app: AppHandle, url: String) -> Result<(), String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|error| error.to_string())?;
    DesktopConfig::write(&dir, &url)
        .map_err(|error| format!("Could not save desktop settings: {error}"))
}

#[tauri::command]
fn update_tray_status(
    app: AppHandle,
    active: u32,
    queued: u32,
    online_workers: u32,
) -> Result<(), String> {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        tray.set_title(Some(format!("{active} active · {queued} queued")))
            .and_then(|()| {
                tray.set_tooltip(Some(format!(
                    "Factory · {active} active · {queued} queued · {online_workers} online workers"
                )))
            })
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tauri::command]
async fn notify_run_complete(
    run_id: String,
    repo: String,
    status: String,
    summary: String,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return tauri::async_runtime::spawn_blocking(move || {
        macos::notify(&run_id, &repo, &status, &summary)
    })
    .await
    .map_err(|_| "Notification task failed".to_string())?;

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (run_id, repo, status, summary);
        Ok(())
    }
}

#[tauri::command]
async fn get_saved_token() -> Result<Option<String>, String> {
    #[cfg(target_os = "macos")]
    return tauri::async_runtime::spawn_blocking(macos::get_token)
        .await
        .map_err(|_| "Keychain read task failed".to_string())?;

    #[cfg(not(target_os = "macos"))]
    Ok(None)
}

#[tauri::command]
async fn set_saved_token(token: String) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    return tauri::async_runtime::spawn_blocking(move || macos::set_token(&token))
        .await
        .map_err(|_| "Keychain write task failed".to_string())?;

    #[cfg(not(target_os = "macos"))]
    {
        let _ = token;
        Ok(false)
    }
}

#[tauri::command]
async fn clear_saved_token() -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    return tauri::async_runtime::spawn_blocking(macos::clear_token)
        .await
        .map_err(|_| "Keychain clear task failed".to_string())?;

    #[cfg(not(target_os = "macos"))]
    Ok(false)
}

#[cfg(target_os = "macos")]
mod macos;
mod updates;

pub fn run() -> tauri::Result<()> {
    let builder = tauri::Builder::default()
        .menu(Menu::default)
        .invoke_handler(tauri::generate_handler![
            get_desktop_env,
            get_coordinator_url,
            set_coordinator_url,
            update_tray_status,
            notify_run_complete,
            get_saved_token,
            set_saved_token,
            clear_saved_token,
        ]);
    let context = tauri::generate_context!();
    let updates_enabled = updates::enabled(context.config());
    let builder = if updates_enabled {
        builder
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(tauri_plugin_dialog::init())
    } else {
        builder
    };
    let builder = builder.setup(move |app| {
        if updates_enabled {
            updates::check_on_startup(app.handle());
        }
        #[cfg(target_os = "macos")]
        {
            use tauri::{image::Image, menu::MenuItem, tray::TrayIconBuilder};

            let show = MenuItem::with_id(app, "tray-show", "Show", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "tray-quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            TrayIconBuilder::with_id(TRAY_ID)
                .icon(Image::from_bytes(include_bytes!("../icons/32x32.png"))?)
                .tooltip("Factory")
                .menu(&menu)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "tray-show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.unminimize();
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "tray-quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
        }
        Ok(())
    });
    #[cfg(target_os = "macos")]
    let builder = builder.on_window_event(|window, event| {
        if window.label() == "main"
            && let tauri::WindowEvent::CloseRequested { api, .. } = event
            && window.hide().is_ok()
        {
            api.prevent_close();
        }
    });
    builder.run(context)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinator_url_defaults_and_persists() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("settings");
        assert_eq!(
            DesktopConfig::read(&dir)?.coordinator_url,
            DEFAULT_COORDINATOR_URL
        );

        DesktopConfig::write(&dir, "http://localhost:8787")?;
        let url = "https://coordinator.example.test/factory";
        DesktopConfig::write(&dir, url)?;
        assert!(DesktopConfig::write(&dir, "http:/relative/path://segment").is_err());
        assert_eq!(DesktopConfig::read(&dir)?.coordinator_url, url);
        Ok(())
    }
}
