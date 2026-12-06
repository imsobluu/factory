use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Url, menu::Menu};

const CONFIG_FILE: &str = "desktop-config.json";
const DEFAULT_COORDINATOR_URL: &str = "http://127.0.0.1:8787";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopEnv {
    is_desktop: bool,
    os: &'static str,
    arch: &'static str,
    version: &'static str,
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
fn get_desktop_env() -> DesktopEnv {
    DesktopEnv {
        is_desktop: true,
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        version: env!("CARGO_PKG_VERSION"),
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

pub fn run() -> tauri::Result<()> {
    tauri::Builder::default()
        .menu(Menu::default)
        .invoke_handler(tauri::generate_handler![
            get_desktop_env,
            get_coordinator_url,
            set_coordinator_url,
        ])
        .run(tauri::generate_context!())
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
