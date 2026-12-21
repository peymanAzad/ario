use super::ManagedServerTarget;
#[cfg(target_os = "macos")]
use super::{Result, managed_file};
#[cfg(target_os = "macos")]
use anyhow::Context;

#[cfg(target_os = "macos")]
pub(super) fn sync(binary: Option<&str>, target: ManagedServerTarget) -> Result<&'static str> {
    let dirs = directories::BaseDirs::new().context("Missing home directory")?;
    let path = dirs
        .home_dir()
        .join("Library/LaunchAgents/com.github.peymanAzad.ario.plist");
    let entry = binary.map(|path| plist(path, target));
    managed_file(&path, entry.as_deref())?;
    Ok("macOS LaunchAgent")
}

pub(super) fn plist(path: &str, target: ManagedServerTarget) -> String {
    let escaped = path
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- Managed by Ario -->
<plist version="1.0">
<dict>
  <key>Label</key><string>com.github.peymanAzad.ario</string>
  <key>ProgramArguments</key>
  <array>
    <string>{escaped}</string>
    <string>--on-login</string>
    <string>--host</string><string>{}</string>
    <string>--port</string><string>{}</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#,
        target.host, target.port
    )
}
