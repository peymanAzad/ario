use super::{ManagedServerTarget, Result};
use anyhow::ensure;
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    },
    w,
};

pub(super) fn sync(binary: Option<&str>, target: ManagedServerTarget) -> Result<&'static str> {
    const METHOD: &str = "Windows sign-in";
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = w!("ArioDaemon");
    let mut current = [0u16; 261];
    let mut bytes = std::mem::size_of_val(&current) as u32;
    // SAFETY: constant key and value names are NUL-terminated. Both buffers
    // live through the registry calls and lengths are expressed in bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            current.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status == ERROR_SUCCESS {
        let existing = String::from_utf16_lossy(&current[..bytes as usize / 2]);
        ensure!(
            existing.contains("\" --on-login --host "),
            "ArioDaemon is already in use"
        );
    } else if status != ERROR_FILE_NOT_FOUND {
        return Err(std::io::Error::from_raw_os_error(status as i32).into());
    }
    let result = if let Some(path) = binary {
        let command = format!(
            "\"{path}\" --on-login --host {} --port {}\0",
            target.host, target.port
        );
        let value: Vec<_> = command.encode_utf16().collect();
        ensure!(
            value.len() <= 261,
            "Daemon path too long for Windows sign-in"
        );
        if current[..bytes as usize / 2] == value {
            return Ok(METHOD);
        }
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                name,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        }
    } else if status == ERROR_FILE_NOT_FOUND {
        return Ok(METHOD);
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) }
    };
    if result != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(result as i32).into());
    }
    Ok(METHOD)
}
