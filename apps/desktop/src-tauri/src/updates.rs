use std::time::Duration;

use tauri::{AppHandle, Config};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::{Update, UpdaterExt};

pub(crate) fn enabled(config: &Config) -> bool {
    !cfg!(debug_assertions)
        && config
            .plugins
            .0
            .get("updater")
            .and_then(|config| config.get("pubkey"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|key| !key.trim().is_empty())
}

pub(crate) fn check_on_startup(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match check(&app).await {
            Ok(Some(update)) => offer_update(app, update),
            Ok(None) => {}
            Err(error) => eprintln!("Could not check for a Factory desktop update: {error}"),
        }
    });
}

async fn check(app: &AppHandle) -> tauri_plugin_updater::Result<Option<Update>> {
    app.updater_builder()
        .timeout(Duration::from_secs(10))
        .build()?
        .check()
        .await
}

fn offer_update(app: AppHandle, update: Update) {
    let message = format!(
        "Factory {} is available. Install it and restart Factory?",
        update.version
    );
    app.dialog()
        .message(message)
        .title("Factory update")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Install and restart".into(),
            "Later".into(),
        ))
        .show(move |confirmed| {
            if confirmed {
                tauri::async_runtime::spawn(install(app, update));
            }
        });
}

async fn install(app: AppHandle, mut update: Update) {
    update.timeout = Some(Duration::from_secs(300));
    if let Err(error) = update.download_and_install(|_, _| {}, || {}).await {
        eprintln!("Could not install the Factory desktop update: {error}");
        app.dialog()
            .message("Factory could not install the update. You can try again the next time you open Factory.")
            .title("Factory update")
            .kind(MessageDialogKind::Error)
            .show(|_| {});
        return;
    }
    // The Windows installer handles exit and relaunch.
    #[cfg(not(target_os = "windows"))]
    app.restart();
}
