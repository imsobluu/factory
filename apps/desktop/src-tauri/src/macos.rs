use std::{
    io::Write,
    process::{Command, Stdio},
};

const KEYCHAIN_SERVICE: &str = "dev.factory.desktop";
const KEYCHAIN_ACCOUNT: &str = "coordinator-token";
// security returns errSecItemNotFound (-25300) as an eight-bit exit status.
const ITEM_NOT_FOUND: i32 = 44;

fn notification_command(run_id: &str, repo: &str, status: &str, summary: &str) -> Command {
    let display_text = |text: &str, limit| {
        text.chars()
            .filter(|&ch| ch != '\0')
            .take(limit)
            .collect::<String>()
    };
    let title = format!("Factory run {}", display_text(status, 40).replace('_', " "));
    let subtitle = display_text(repo, 120);
    let body = format!(
        "Run {}\n{}",
        display_text(run_id, 80),
        display_text(summary, 200)
    );

    let mut command = Command::new("/usr/bin/osascript");
    command.args([
        "-e",
        "on run argv\n display notification (item 3 of argv) with title (item 1 of argv) subtitle (item 2 of argv)\nend run",
        "--",
        &title,
        &subtitle,
        body.trim_end(),
    ]);
    command
}

pub(super) fn notify(run_id: &str, repo: &str, status: &str, summary: &str) -> Result<(), String> {
    let output = notification_command(run_id, repo, status, summary)
        .output()
        .map_err(|_| "Could not launch macOS notification".to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err("Could not deliver macOS notification".into())
    }
}

fn keychain_command(operation: &str) -> Command {
    let mut command = Command::new("/usr/bin/security");
    command.args([operation, "-s", KEYCHAIN_SERVICE, "-a", KEYCHAIN_ACCOUNT]);
    command
}

pub(super) fn get_token() -> Result<Option<String>, String> {
    let output = keychain_command("find-generic-password")
        .arg("-w")
        .output()
        .map_err(|_| "Could not read the coordinator token from Keychain".to_string())?;
    match output.status.code() {
        Some(0) => String::from_utf8(output.stdout)
            .map(|token| Some(token.trim_end_matches('\n').to_owned()))
            .map_err(|_| "Keychain returned an invalid coordinator token".into()),
        Some(ITEM_NOT_FOUND) => Ok(None),
        _ => Err("Could not read the coordinator token from Keychain".into()),
    }
}

fn keychain_write_input(token: &str) -> Result<String, String> {
    let token = token.trim();
    if token.is_empty() || !token.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
        return Err("Enter a coordinator token containing printable ASCII characters".into());
    }
    // shortcut: security -i reads one line of at most 4096 bytes, use Keychain APIs for larger tokens.
    if token.len() > 2000 {
        return Err("Keychain storage supports coordinator tokens up to 2000 bytes".into());
    }
    let hex: String = token.bytes().map(|byte| format!("{byte:02x}")).collect();
    // Keep the shared security executable off the item's trusted application list.
    Ok(format!(
        "add-generic-password -s {KEYCHAIN_SERVICE} -a {KEYCHAIN_ACCOUNT} -T \"\" -U -X {hex}\n"
    ))
}

pub(super) fn set_token(token: &str) -> Result<bool, String> {
    let input = keychain_write_input(token)?;
    let failed = || "Could not save the coordinator token to Keychain".to_string();
    // Hex is a single security CLI argument, supplied through stdin to keep the token off process argv.
    let mut child = Command::new("/usr/bin/security")
        .args(["-q", "-i"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failed())?;
    let written = child
        .stdin
        .take()
        .ok_or_else(failed)
        .and_then(|mut stdin| stdin.write_all(input.as_bytes()).map_err(|_| failed()));
    let status = child.wait().map_err(|_| failed())?;
    written?;
    if status.success() {
        Ok(true)
    } else {
        Err(failed())
    }
}

pub(super) fn clear_token() -> Result<bool, String> {
    let output = keychain_command("delete-generic-password")
        .output()
        .map_err(|_| "Could not clear the coordinator token from Keychain".to_string())?;
    match output.status.code() {
        Some(0 | ITEM_NOT_FOUND) => Ok(true),
        _ => Err("Could not clear the coordinator token from Keychain".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_passes_text_as_arguments_after_the_script() {
        let command = notification_command("run-1", "-sample \"repo\"", "pass", "first\nsecond");
        let args: Vec<_> = command.get_args().collect();

        assert_eq!(command.get_program(), "/usr/bin/osascript");
        assert_eq!(args[0], "-e");
        assert_eq!(args[2], "--");
        assert_eq!(args[3], "Factory run pass");
        assert_eq!(args[4], "-sample \"repo\"");
        assert_eq!(args[5], "Run run-1\nfirst\nsecond");
    }

    #[test]
    fn keychain_write_encodes_one_password_argument() -> Result<(), String> {
        assert_eq!(
            keychain_write_input(" -sample 'token' ")?,
            "add-generic-password -s dev.factory.desktop -a coordinator-token -T \"\" -U -X 2d73616d706c652027746f6b656e27\n"
        );
        assert!(keychain_write_input("sample\ntoken").is_err());
        assert!(keychain_write_input("").is_err());
        assert!(keychain_write_input(&"a".repeat(2000))?.len() < 4096);
        assert!(keychain_write_input(&"a".repeat(2001)).is_err());
        Ok(())
    }
}
