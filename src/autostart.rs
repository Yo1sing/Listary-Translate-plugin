// SPDX-License-Identifier: MIT

use std::env;
use std::io;
use std::mem::size_of_val;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::core::PCWSTR;
use windows_sys::w;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: PCWSTR = w!("ListaryTranslatePlugin");

pub fn is_enabled() -> io::Result<bool> {
    registration_exists(RUN_KEY)
}

fn registration_exists(key: PCWSTR) -> io::Result<bool> {
    let mut size = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            VALUE_NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

pub fn set_enabled(enabled: bool, port: u16) -> io::Result<()> {
    let command = if enabled {
        Some(command_line(&env::current_exe()?, port)?)
    } else {
        None
    };
    set_registration(RUN_KEY, command.as_deref())
}

fn set_registration(key: PCWSTR, command: Option<&[u16]>) -> io::Result<()> {
    let status = if let Some(command) = command {
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                VALUE_NAME,
                REG_SZ,
                command.as_ptr().cast(),
                size_of_val(command) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, VALUE_NAME) }
    };
    if status == ERROR_SUCCESS || (command.is_none() && status == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

fn command_line(executable: &Path, port: u16) -> io::Result<Vec<u16>> {
    // A Windows filename cannot contain a double quote.
    let mut command = vec![u16::from(b'"')];
    command.extend(executable.as_os_str().encode_wide());
    command.extend(format!("\" --port {port}").encode_utf16());
    if command.len() > 260 {
        return Err(io::Error::other("程序路径过长，无法配置开机自启"));
    }
    command.push(0);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use windows_sys::Win32::System::Registry::RegDeleteKeyW;

    #[test]
    fn registry_status_tracks_creating_and_removing_the_value() {
        struct TestKey(Vec<u16>);
        impl Drop for TestKey {
            fn drop(&mut self) {
                unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, self.0.as_ptr()) };
            }
        }

        let nonce = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let key = TestKey(
            format!(
                r"Software\ListaryTranslatePlugin-test-{}-{nonce}",
                std::process::id()
            )
            .encode_utf16()
            .chain([0])
            .collect(),
        );
        let path = key.0.as_ptr();
        assert!(!registration_exists(path).unwrap());
        let command =
            command_line(Path::new(r"C:\Listary\listary-translate-plugin.exe"), 8765).unwrap();
        set_registration(path, Some(&command)).unwrap();
        assert!(registration_exists(path).unwrap());
        set_registration(path, None).unwrap();
        assert!(!registration_exists(path).unwrap());
    }

    #[test]
    fn startup_command_quotes_the_path_and_keeps_the_port() {
        let executable = Path::new(r"C:\Program Files\Listary 翻译\listary-translate-plugin.exe");
        let command = command_line(executable, 8766).unwrap();
        assert_eq!(command.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&command[..command.len() - 1]).unwrap(),
            r#""C:\Program Files\Listary 翻译\listary-translate-plugin.exe" --port 8766"#,
        );
    }
}
