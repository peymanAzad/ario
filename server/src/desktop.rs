use crate::error::AppError;
use std::{
    ffi::OsStr,
    path::{self, Path, PathBuf},
};

pub const DESKTOP_OPEN_SUPPORTED: bool =
    cfg!(any(target_os = "linux", target_os = "macos", windows));

pub async fn open_folder(
    destination: String,
    filename: Option<String>,
    payloads: Vec<PathBuf>,
) -> Result<(), AppError> {
    let (folder, file) = tokio::task::spawn_blocking(move || {
        folder_target(Path::new(&destination), filename.as_deref(), &payloads)
    })
    .await
    .map_err(|_| AppError::Internal("Could not check the download folder.".into()))??;

    open_in_file_manager(folder, file).await
}

pub async fn open_file(
    destination: String,
    filename: Option<String>,
    payloads: Vec<PathBuf>,
) -> Result<(), AppError> {
    let file = tokio::task::spawn_blocking(move || {
        file_target(Path::new(&destination), filename.as_deref(), &payloads)
    })
    .await
    .map_err(|_| AppError::Internal("Could not check the downloaded file.".into()))??;

    open_in_default_app(file).await
}

fn file_target(
    destination: &Path,
    filename: Option<&str>,
    payloads: &[PathBuf],
) -> Result<PathBuf, AppError> {
    let payloads = if payloads.len() > 1 {
        let mut matches = payloads
            .iter()
            .filter(|path| filename.is_some_and(|name| path.file_name() == Some(OsStr::new(name))));
        match (matches.next(), matches.next()) {
            (Some(file), None) => std::slice::from_ref(file),
            _ => {
                return Err(AppError::Conflict(
                    "This download contains multiple files. Open its containing folder to choose a file.".into(),
                ));
            }
        }
    } else {
        payloads
    };
    folder_target(destination, filename, payloads)?
        .1
        .ok_or_else(|| AppError::Conflict("The downloaded file is missing or inaccessible.".into()))
}

fn folder_target(
    destination: &Path,
    filename: Option<&str>,
    payloads: &[PathBuf],
) -> Result<(PathBuf, Option<PathBuf>), AppError> {
    let folder = path::absolute(destination)
        .ok()
        .filter(|folder| folder.is_dir())
        .ok_or_else(|| {
            AppError::Conflict("The download folder is missing or inaccessible.".into())
        })?;
    let Ok(canonical_folder) = folder.canonicalize() else {
        return Ok((folder, None));
    };

    let existing_file = |path: &Path| {
        let resolved = path.canonicalize().ok()?;
        let relative = resolved.strip_prefix(&canonical_folder).ok()?;
        // Keep the usable path spelling when Windows canonicalization adds a verbatim prefix.
        resolved.is_file().then(|| folder.join(relative))
    };
    let filename = filename.map(OsStr::new);
    let file = if payloads.is_empty() {
        filename
            .filter(|name| Path::new(name).file_name() == Some(*name))
            .and_then(|name| existing_file(&folder.join(name)))
    } else {
        // Torrent entries can have nested payloads. Prefer the filename shown on the row.
        let matches_name = |path: &&PathBuf| path.file_name() == filename;
        payloads
            .iter()
            .filter(matches_name)
            .chain(payloads.iter().filter(|path| !matches_name(path)))
            .find_map(|path| existing_file(path))
    };
    Ok((folder, file))
}

fn file_manager_unavailable() -> AppError {
    AppError::Unavailable("Could not open the download folder in the system file manager.".into())
}

fn file_open_unavailable() -> AppError {
    AppError::Unavailable("Could not open the downloaded file in the default application.".into())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn quiet_command(program: &str) -> tokio::process::Command {
    use std::process::Stdio;
    let mut command = tokio::process::Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn open_in_default_app(file: PathBuf) -> Result<(), AppError> {
    use std::time::Duration;

    #[cfg(target_os = "linux")]
    let mut launcher = quiet_command("xdg-open");
    #[cfg(target_os = "macos")]
    let mut launcher = quiet_command("/usr/bin/open");

    let mut child = launcher
        .arg(file)
        .spawn()
        .map_err(|_| file_open_unavailable())?;

    match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Err(_) => Ok(()),
        _ => Err(file_open_unavailable()),
    }
}

#[cfg(windows)]
async fn open_in_default_app(file: PathBuf) -> Result<(), AppError> {
    use std::{os::windows::ffi::OsStrExt, ptr::null, ptr::null_mut};
    use windows_sys::Win32::{
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        },
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };

    tokio::task::spawn_blocking(move || {
        let file = file
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<u16>>();
        // SAFETY: The path is NUL-terminated, remains live during the call, and COM
        // is balanced on this thread. A null verb selects the default action.
        unsafe {
            let com = CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            if com < 0 {
                return Err(file_open_unavailable());
            }
            let opened = ShellExecuteW(
                null_mut(),
                null(),
                file.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            ) as isize
                > 32;
            CoUninitialize();
            if opened {
                Ok(())
            } else {
                Err(file_open_unavailable())
            }
        }
    })
    .await
    .map_err(|_| file_open_unavailable())?
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
async fn open_in_default_app(_file: PathBuf) -> Result<(), AppError> {
    Err(file_open_unavailable())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn reveal_file(file: &Path) -> bool {
    use std::time::Duration;

    #[cfg(target_os = "linux")]
    let mut command = {
        let Ok(uri) = reqwest::Url::from_file_path(file) else {
            return false;
        };
        let mut command = quiet_command("gdbus");
        command
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
            ])
            .arg(serde_json::json!([uri.as_str()]).to_string())
            .arg("''");
        command
    };

    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = quiet_command("/usr/bin/open");
        command.arg("-R").arg(file);
        command
    };

    tokio::time::timeout(Duration::from_secs(2), command.kill_on_drop(true).status())
        .await
        .is_ok_and(|status| status.is_ok_and(|status| status.success()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn open_in_file_manager(folder: PathBuf, file: Option<PathBuf>) -> Result<(), AppError> {
    use std::time::Duration;

    if let Some(file) = file.as_deref()
        && reveal_file(file).await
    {
        return Ok(());
    }
    let folder = file.as_deref().and_then(Path::parent).unwrap_or(&folder);

    #[cfg(target_os = "linux")]
    let mut launcher = quiet_command("xdg-open");
    #[cfg(target_os = "macos")]
    let mut launcher = {
        let mut command = quiet_command("/usr/bin/open");
        command.args(["-b", "com.apple.finder"]);
        command
    };

    // The trailing separator keeps the argument directory-only.
    let mut child = launcher
        .arg(folder.join(""))
        .spawn()
        .map_err(|_| file_manager_unavailable())?;

    // Some Linux desktop openers run until the file manager closes.
    match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Err(_) => Ok(()),
        _ => Err(file_manager_unavailable()),
    }
}

#[cfg(windows)]
async fn open_in_file_manager(folder: PathBuf, file: Option<PathBuf>) -> Result<(), AppError> {
    use std::{os::windows::ffi::OsStrExt, ptr::null, ptr::null_mut};
    use windows_sys::Win32::{
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
            CoUninitialize,
        },
        UI::{
            Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };

    tokio::task::spawn_blocking(move || {
        let folder = file.as_deref().and_then(Path::parent).unwrap_or(&folder);
        let wide = |value: &OsStr| value.encode_wide().chain([0]).collect::<Vec<u16>>();
        // SAFETY: The strings are NUL-terminated and live through each call.
        // The shell item ID is freed here and COM is balanced on this thread.
        unsafe {
            let com = CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            if com < 0 {
                return Err(file_manager_unavailable());
            }
            let selected = file.as_deref().is_some_and(|file| {
                let file = wide(file.as_os_str());
                let mut item = null_mut();
                let result =
                    SHParseDisplayName(file.as_ptr(), null_mut(), &mut item, 0, null_mut());
                let selected = result >= 0
                    && !item.is_null()
                    && SHOpenFolderAndSelectItems(item, 0, null(), 0) >= 0;
                CoTaskMemFree(item.cast());
                selected
            });
            let opened = selected || {
                let folder = wide(folder.join("").as_os_str());
                let verb = wide(OsStr::new("explore"));
                ShellExecuteW(
                    null_mut(),
                    verb.as_ptr(),
                    folder.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                ) as isize
                    > 32
            };
            CoUninitialize();
            if opened {
                Ok(())
            } else {
                Err(file_manager_unavailable())
            }
        }
    })
    .await
    .map_err(|_| file_manager_unavailable())?
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
async fn open_in_file_manager(_folder: PathBuf, _file: Option<PathBuf>) -> Result<(), AppError> {
    Err(file_manager_unavailable())
}

#[cfg(test)]
mod tests {
    use super::{file_target, folder_target};
    use std::{fs, time::SystemTime};

    #[test]
    fn selects_the_recorded_file_and_uses_the_destination_as_a_fallback() {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ario-reveal-{}-{nonce}", std::process::id()));
        let folder = root.join("downloads");
        let nested = folder.join("Album #1");
        fs::create_dir_all(&nested).unwrap();
        let display = nested.join("It's a song.flac");
        let other = nested.join("cover.jpg");
        let legacy = folder.join("legacy.txt");
        let outside = root.join("outside.txt");
        for file in [&display, &other, &legacy, &outside] {
            fs::write(file, b"payload").unwrap();
        }

        assert_eq!(
            file_target(&folder, Some("legacy.txt"), &[]).unwrap(),
            legacy
        );
        assert_eq!(
            file_target(
                &folder,
                Some("It's a song.flac"),
                &[other.clone(), display.clone()]
            )
            .unwrap(),
            display
        );
        assert!(file_target(&folder, None, &[other.clone(), display.clone()]).is_err());
        assert!(file_target(&folder, Some("../outside.txt"), &[]).is_err());
        assert!(file_target(&folder, None, std::slice::from_ref(&outside)).is_err());

        assert_eq!(
            folder_target(
                &folder,
                Some("It's a song.flac"),
                &[other.clone(), display.clone()]
            )
            .unwrap(),
            (folder.clone(), Some(display.clone()))
        );
        assert_eq!(
            folder_target(&folder, Some("legacy.txt"), &[]).unwrap(),
            (folder.clone(), Some(legacy))
        );
        assert_eq!(
            folder_target(&folder, Some("../outside.txt"), &[]).unwrap(),
            (folder.clone(), None)
        );
        assert_eq!(
            folder_target(&folder, Some("outside.txt"), &[outside]).unwrap(),
            (folder.clone(), None)
        );
        fs::remove_file(&display).unwrap();
        assert!(
            file_target(
                &folder,
                Some("It's a song.flac"),
                &[display.clone(), other.clone()]
            )
            .is_err()
        );
        assert_eq!(
            folder_target(
                &folder,
                Some("It's a song.flac"),
                &[display.clone(), other.clone()]
            )
            .unwrap(),
            (folder.clone(), Some(other))
        );
        assert_eq!(
            folder_target(&folder, Some("It's a song.flac"), &[display]).unwrap(),
            (folder, None)
        );
        fs::remove_dir_all(root).unwrap();
    }
}
