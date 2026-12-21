use super::{ManagedServerTarget, Result, managed_file};
#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::ensure;
use std::{fs, path::Path};

const UNIT: &str = "ario-daemon.service";

#[cfg(target_os = "linux")]
pub(super) fn sync(binary: Option<&str>, target: ManagedServerTarget) -> Result<&'static str> {
    let dirs = directories::BaseDirs::new().context("Missing config directory")?;
    reconcile(dirs.config_dir(), binary, target, |args| {
        std::process::Command::new("systemctl")
            .arg("--user")
            .args(args)
            .output()
            .is_ok_and(|out| out.status.success())
    })
}

pub(super) fn reconcile(
    root: &Path,
    binary: Option<&str>,
    target: ManagedServerTarget,
    systemctl: impl Fn(&[&str]) -> bool,
) -> Result<&'static str> {
    let units = root.join("systemd/user");
    let unit = units.join(UNIT);
    let wants = units.join("graphical-session.target.wants");
    let link = wants.join(UNIT);
    let desktop = root.join("autostart/ario-daemon.desktop");
    let args = format!("--on-login --host {} --port {}", target.host, target.port);

    // A user manager can exist even on desktops that never activate this target.
    // Enabling a unit there would silently skip startup on every login.
    if let Some(path) = binary
        && systemctl(&["is-active", "--quiet", "graphical-session.target"])
    {
        let escaped = path
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%");
        let service = format!(
            "# Managed by Ario
[Unit]
Description=Ario download daemon
PartOf=graphical-session.target

[Service]
ExecStart=\":{escaped}\" {args}

[Install]
WantedBy=graphical-session.target
"
        );
        // The .wants symlink is the enable operation. Managing only our own
        // link also lets us disable the service when the user bus is offline.
        let linked = link.is_symlink();
        if linked {
            ensure!(
                fs::read_link(&link)? == unit,
                "Unexpected link at {}",
                link.display()
            );
        }
        // A read-only or unsupported .wants directory should still allow XDG.
        let install = || -> Result<bool> {
            let changed = managed_file(&unit, Some(&service))?;
            if !linked {
                fs::create_dir_all(&wants)?;
                std::os::unix::fs::symlink(&unit, &link)?;
            }
            Ok((!changed && linked) || systemctl(&["daemon-reload"]))
        };
        if install().unwrap_or(false) {
            managed_file(&desktop, None)?;
            return Ok("systemd user service");
        }
    }

    // Verify ownership before removing either half of an enabled service.
    if managed_file(&unit, None)? {
        if link.is_symlink() && fs::read_link(&link)? == unit {
            fs::remove_file(&link)?;
        }
        systemctl(&["daemon-reload"]);
    }
    let entry = binary.map(|path| {
        // Desktop Entry escaping is applied twice: string parsing, then Exec.
        let escaped = path
            .replace('\\', "\\\\\\\\")
            .replace('"', "\\\\\"")
            .replace('$', "\\\\$")
            .replace('`', "\\\\`")
            .replace('%', "%%");
        format!(
            "[Desktop Entry]
# Managed by Ario
Type=Application
Name=Ario download daemon
Exec=\"{escaped}\" {args}
Terminal=false
"
        )
    });
    managed_file(&desktop, entry.as_deref())?;
    Ok("XDG Autostart")
}
