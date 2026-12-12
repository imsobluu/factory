//! One isolated profile per operation. Only the coordinator's locked renewal
//! path can give the native OAuth client a refresh token.
use super::{
    AgentCli, AppState, OAuthExchangeError, TokenEndpointResponse, now_epoch,
    read_antigravity_cli_credentials,
};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

const MISSING_CLIENT: &str = "Antigravity requires agy 1.5.22 or later on the coordinator.";
const UNAVAILABLE: &str = "Antigravity usage is temporarily unavailable.";
const RENEWAL_FAILED: &str =
    "Antigravity could not renew this connection. Check it in Settings → Providers.";
const TOKEN_DIR: &str = ".gemini/antigravity-cli";
const MAX_OUTPUT: u64 = 256 * 1024;

fn client_binary(s: &AppState) -> Option<PathBuf> {
    // The fleet bundles a private copy outside PATH. Keep delegated sign-in
    // independent of where the coordinator obtains the quota client.
    #[cfg(not(test))]
    if let Some(path) = std::env::var_os("FACTORY_ANTIGRAVITY_CLIENT_BIN") {
        return Some(PathBuf::from(path));
    }
    if let Some(configured) = s
        .oauth_configs
        .get(AgentCli::Antigravity)
        .and_then(|cfg| cfg.cli_login_bin.clone())
    {
        return Some(configured);
    }
    #[cfg(not(test))]
    if let Some(path) = std::env::var_os("PATH") {
        return std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(format!("agy{}", std::env::consts::EXE_SUFFIX)))
            .find(|file| file.is_file());
    }
    None
}

fn profile(
    access: &str,
    expiry: Option<i64>,
    refresh: Option<&str>,
) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("factory-quota-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let home = builder.tempdir()?;
    let dir = home.path().join(TOKEN_DIR);
    fs::create_dir_all(&dir)?;
    let mut token = json!({"access_token": access, "token_type": "Bearer"});
    if let Some(at) = expiry.and_then(|ts| chrono::DateTime::from_timestamp(ts, 0)) {
        token["expiry"] = Value::String(at.to_rfc3339());
    }
    if let Some(refresh) = refresh {
        token["refresh_token"] = Value::String(refresh.to_owned());
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(dir.join("antigravity-oauth-token"))?;
    serde_json::to_writer(file, &json!({"auth_method": "consumer", "token": token}))?;
    Ok(home)
}

pub(super) async fn renew(
    s: &AppState,
    access: &str,
    expiry: Option<i64>,
    refresh: &str,
) -> Result<TokenEndpointResponse, OAuthExchangeError> {
    let failed = || OAuthExchangeError::Temporary(RENEWAL_FAILED.to_owned());
    let home = profile(access, expiry, Some(refresh)).map_err(|_| failed())?;
    // The client rotates before it queries quota. Even if the subsequent
    // request fails, persist a valid replacement before deleting the profile.
    if matches!(run(s, home.path()).await, Err(MISSING_CLIENT)) {
        return Err(OAuthExchangeError::Failed(MISSING_CLIENT.to_owned()));
    }
    let dir = home.path().join(TOKEN_DIR);
    for path in [home.path().join(".gemini"), dir.clone()] {
        if !fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
            return Err(failed());
        }
    }
    let updated = read_antigravity_cli_credentials(&dir, None).map_err(|_| failed())?;
    if updated.expires_at.is_none_or(|at| at <= now_epoch())
        || (updated.access_token == access && updated.expires_at == expiry)
    {
        return Err(failed());
    }
    Ok(updated)
}

pub(crate) async fn usage(
    s: &AppState,
    access: &str,
    expiry: Option<i64>,
) -> Result<Value, &'static str> {
    let home = profile(access, expiry, None).map_err(|_| UNAVAILABLE)?;
    run(s, home.path()).await
}

async fn run(s: &AppState, home: &Path) -> Result<Value, &'static str> {
    let binary = client_binary(s)
        .filter(|p| p.is_absolute())
        .ok_or(MISSING_CLIENT)?;
    tokio::time::timeout(Duration::from_secs(30), invoke(&binary, home))
        .await
        .map_err(|_| UNAVAILABLE)?
}

async fn invoke(binary: &Path, home: &Path) -> Result<Value, &'static str> {
    let mut cmd = Command::new(binary);
    factory_core::isolate_provider_login(cmd.as_std_mut(), home);
    let mut child = cmd
        .current_dir(home)
        .args(["usage", "--json"])
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
        .env("SSH_CONNECTION", "127.0.0.1 1 127.0.0.1 22")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => MISSING_CLIENT,
            _ => UNAVAILABLE,
        })?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .ok_or(UNAVAILABLE)?
        .take(MAX_OUTPUT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| UNAVAILABLE)?;
    if bytes.len() as u64 > MAX_OUTPUT || !child.wait().await.map_err(|_| UNAVAILABLE)?.success() {
        return Err(UNAVAILABLE);
    }
    serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
}
