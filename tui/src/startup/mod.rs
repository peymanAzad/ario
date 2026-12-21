//! Registration is per desktop user. The supervisor handles the current session;
//! never start a second daemon just to install a login entry.
use crate::{
    config::{self, StopManagedDaemon, TuiConfig},
    daemon::{ManagedServerTarget, managed_server_target, resolve_binary_path},
};
use anyhow::{Context, Result, ensure};
use common::server_config;
use std::{fs, io::Write, path::Path};

#[cfg(any(target_os = "linux", all(unix, test)))]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
use windows as platform;

pub fn exit_policy(policy: StopManagedDaemon, login_enabled: bool) -> StopManagedDaemon {
    match policy {
        StopManagedDaemon::WhenIdle if login_enabled => StopManagedDaemon::Never,
        other => other,
    }
}

pub fn sync(tui: &TuiConfig, target: ManagedServerTarget) -> Result<bool> {
    let enabled = server_config::load_or_create()?
        .settings
        .start_daemon_on_login;
    register(tui, target, enabled)?;
    Ok(enabled)
}

pub fn enable() -> Result<&'static str> {
    let tui = config::load_or_create()?;
    let target = managed_server_target(tui.auto_start_server, &tui.server_url)
        .context("Ario is no longer managing a local daemon")?;
    let method = register(&tui, target, true)?;
    if let Err(error) = set_true(
        &server_config::config_file_path()?,
        "settings",
        "start_daemon_on_login",
    ) {
        // An entry left behind by failed cleanup also checks the setting at login.
        let _ = register(&tui, target, false);
        return Err(error);
    }
    Ok(method)
}

fn register(tui: &TuiConfig, target: ManagedServerTarget, enabled: bool) -> Result<&'static str> {
    let path = enabled
        .then(|| daemon_path(&tui.server_binary))
        .transpose()?;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    return platform::sync(path.as_deref(), target);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (path, target);
        anyhow::bail!("Login startup is unavailable on this platform")
    }
}

fn daemon_path(configured: &str) -> Result<String> {
    let binary = resolve_binary_path(configured);
    let path = Path::new(&binary);
    // Keep symlinks intact so a package manager can upgrade the executable.
    let absolute = if path.components().count() == 1 {
        let path_var = std::env::var_os("PATH").context("Missing PATH")?;
        std::env::split_paths(&path_var)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(path))
            .find(|candidate| candidate.is_file())
            .context("Cannot find ario_daemon in PATH")?
    } else {
        std::path::absolute(path)?
    };
    ensure!(
        absolute.is_file(),
        "Missing daemon at {}",
        absolute.display()
    );
    let value = absolute.to_str().context("Invalid daemon path")?;
    ensure!(!value.contains(char::is_control), "Invalid daemon path");
    Ok(value.to_owned())
}

pub fn mark_announced() -> Result<()> {
    set_true(
        &config::config_file_path()?,
        "onboarding",
        "browser_extension_announced",
    )
}

// Replace only the parsed boolean span. Re-serializing the whole config would
// discard user comments, formatting, and settings from newer versions.
fn set_true(path: &Path, section: &str, key: &str) -> Result<()> {
    type Table = std::collections::HashMap<String, toml::Spanned<toml::Value>>;
    let path = path.canonicalize()?;
    let mut text = fs::read_to_string(&path)?;
    #[derive(serde::Deserialize)]
    struct Sections {
        settings: Option<Table>,
        onboarding: Option<Table>,
    }
    let parsed: Sections = toml::from_str(&text)?;
    let table = match section {
        "settings" => parsed.settings,
        "onboarding" => parsed.onboarding,
        _ => anyhow::bail!("Unknown section {section}"),
    };
    if let Some(table) = table {
        if let Some(value) = table.get(key) {
            ensure!(value.get_ref().is_bool(), "Expected a boolean for {key}");
            if value.get_ref().as_bool() == Some(true) {
                return Ok(());
            }
            text.replace_range(value.span(), "true");
        } else {
            // Insert only at a real table header. Validate the result below.
            let header = format!("[{section}]");
            let mut offset = 0;
            for line in text.split_inclusive('\n') {
                offset += line.len();
                if line.split('#').next().unwrap_or_default().trim() == header {
                    break;
                }
            }
            text.insert_str(offset, &format!("\n{key} = true\n"));
        }
    } else {
        text.push_str(&format!("\n[{section}]\n{key} = true\n"));
    }
    let check: toml::Table = toml::from_str(&text)?;
    ensure!(
        check
            .get(section)
            .and_then(|section| section.get(key))
            .and_then(toml::Value::as_bool)
            == Some(true),
        "Set {section}.{key} manually in {}",
        path.display()
    );
    replace(&path, &text)
}

fn replace(path: &Path, text: &str) -> Result<()> {
    let parent = path.parent().context("Missing parent directory")?;
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".ario-{:016x}.tmp", rand::random::<u64>()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = (|| -> Result<()> {
        if let Ok(metadata) = path.metadata() {
            file.set_permissions(metadata.permissions())?;
        }
        file.write_all(text.as_bytes())?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(any(unix, test))]
fn managed_file(path: &Path, contents: Option<&str>) -> Result<bool> {
    if path.try_exists()? || path.is_symlink() {
        ensure!(!path.is_symlink(), "Refusing to replace {}", path.display());
        let current = fs::read_to_string(path)?;
        ensure!(
            current.contains("Managed by Ario"),
            "Existing custom file at {}",
            path.display()
        );
        if Some(current.as_str()) == contents {
            return Ok(false);
        }
        if contents.is_none() {
            fs::remove_file(path)?;
            return Ok(true);
        }
    }
    if let Some(contents) = contents {
        replace(path, contents)?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
