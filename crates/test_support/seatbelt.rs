pub const SEATBELT_REJECTION: &str = "sandbox-exec: sandbox_apply: Operation not permitted";

pub fn seatbelt_blocked() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    static BLOCKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BLOCKED.get_or_init(|| {
        let probe = std::process::Command::new("/usr/bin/sandbox-exec")
            .args([
                "-p",
                "(version 1)(allow default)(deny file-write*)(deny network*)",
                "/usr/bin/true",
            ])
            .env_clear()
            .output()
            .expect("launch Seatbelt probe");
        if probe.status.success() {
            return false;
        }
        let stderr = String::from_utf8_lossy(&probe.stderr);
        assert_eq!(stderr.trim(), SEATBELT_REJECTION);
        eprintln!("Seatbelt launch denied by the host: {stderr}");
        true
    })
}
