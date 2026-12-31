#![allow(
    unsafe_code,
    reason = "The user's PATH is only reachable through Win32"
)]

use std::io;
use std::path::{Path, PathBuf};

use muxy_core::tr;
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, LPARAM, WIN32_ERROR, WPARAM,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::{HSTRING, w};

use super::{changed, check_build, problem};

const ENVIRONMENT: &str = "Environment";

pub fn install() -> io::Result<PathBuf> {
    let executable = muxy_core::executable::current_path()?;
    let tool = installed_tool(&executable)?;
    if !tool.is_file() {
        return Err(problem(tr!("Bundled muxy executable is missing")));
    }
    check_build(&tool)?;
    let folder = tool.parent().and_then(Path::to_str).ok_or_else(changed)?;
    if put_first(ENVIRONMENT, folder)? {
        announce();
    }
    Ok(tool)
}

pub fn installed_tool(executable: &Path) -> io::Result<PathBuf> {
    let temporary = muxy_core::files::canonicalize(&std::env::temp_dir())
        .unwrap_or_else(|_| std::env::temp_dir());
    let inside_temporary = Path::new(&executable.to_string_lossy().to_lowercase())
        .starts_with(temporary.to_string_lossy().to_lowercase());
    let app = executable
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("muxy-app.exe"));
    if inside_temporary || !app {
        return Err(problem(tr!(
            "Install %@ and open it from there before installing its command line tool.",
            muxy_core::release::Channel::current().app_name()
        )));
    }
    Ok(muxy_core::executable::sibling(executable, "muxy"))
}

pub fn on_user_path(tool: &Path) -> Option<PathBuf> {
    let folder = tool.parent()?.to_str()?;
    let (path, _) = read(ENVIRONMENT).ok()??;
    path.split(';')
        .any(|entry| same_folder(entry, folder))
        .then(|| tool.to_owned())
}

fn same_folder(entry: &str, folder: &str) -> bool {
    let plain = |text: &str| {
        text.trim()
            .trim_matches('"')
            .trim_end_matches('\\')
            .to_lowercase()
    };
    plain(entry) == plain(folder)
}

fn with_first(path: &str, folder: &str) -> Option<String> {
    if path
        .split(';')
        .next()
        .is_some_and(|entry| same_folder(entry, folder))
    {
        return None;
    }
    let mut entries = vec![folder];
    if !path.is_empty() {
        entries.extend(path.split(';').filter(|entry| !same_folder(entry, folder)));
    }
    Some(entries.join(";"))
}

fn put_first(key: &str, folder: &str) -> io::Result<bool> {
    if folder.contains(';') {
        return Err(problem(tr!(
            "A folder with a semicolon in its name cannot be added to PATH."
        )));
    }
    let (path, kind) = read(key)?.unwrap_or((String::new(), REG_EXPAND_SZ));
    let Some(path) = with_first(&path, folder) else {
        return Ok(false);
    };
    let data: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let bytes = u32::try_from(data.len() * 2).map_err(io::Error::other)?;
    check(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            w!("Path"),
            kind.0,
            Some(data.as_ptr().cast()),
            bytes,
        )
    })?;
    Ok(true)
}

fn read(key: &str) -> io::Result<Option<(String, REG_VALUE_TYPE)>> {
    let key = HSTRING::from(key);
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut bytes = 0;
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            w!("Path"),
            flags,
            None,
            None,
            Some(&raw mut bytes),
        )
    };
    if found == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(found)?;
    let mut data = vec![0_u16; (bytes as usize).div_ceil(2)];
    let mut kind = REG_VALUE_TYPE::default();
    check(unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            w!("Path"),
            flags,
            Some(&raw mut kind),
            Some(data.as_mut_ptr().cast()),
            Some(&raw mut bytes),
        )
    })?;
    data.truncate(bytes as usize / 2);
    while data.last() == Some(&0) {
        data.pop();
    }
    let path = String::from_utf16(&data).map_err(|_| {
        problem(tr!(
            "Your PATH could not be read as text, so it was left unchanged."
        ))
    })?;
    Ok(Some((path, kind)))
}

fn check(result: WIN32_ERROR) -> io::Result<()> {
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result.0.cast_signed()))
    }
}

fn announce() {
    let setting = w!("Environment");
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(setting.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1000,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Registry::{REG_DWORD, REG_SZ, RegDeleteTreeW};

    use super::*;

    struct Key(String);

    impl Key {
        fn new(name: &str) -> Self {
            Self(format!(r"Software\MuxyTests\{name}-{}", std::process::id()))
        }

        fn set(&self, kind: REG_VALUE_TYPE, data: &[u16]) -> io::Result<()> {
            check(unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(&self.0),
                    w!("Path"),
                    kind.0,
                    Some(data.as_ptr().cast()),
                    u32::try_from(data.len() * 2).map_err(io::Error::other)?,
                )
            })
        }
    }

    impl Drop for Key {
        fn drop(&mut self) {
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&self.0)) };
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn installing_keeps_every_other_path_entry_and_the_value_type() -> io::Result<()> {
        for (name, kind) in [("expand", REG_EXPAND_SZ), ("plain", REG_SZ)] {
            let key = Key::new(name);
            key.set(kind, &wide(r"%USERPROFILE%\bin;;C:\Tools;c:\muxy\;"))?;
            assert!(put_first(&key.0, r"C:\Muxy")?);
            let expected = r"C:\Muxy;%USERPROFILE%\bin;;C:\Tools;".to_owned();
            assert_eq!(read(&key.0)?, Some((expected.clone(), kind)));
            assert!(!put_first(&key.0, r"C:\MUXY")?);
            assert_eq!(read(&key.0)?, Some((expected, kind)));
        }
        Ok(())
    }

    #[test]
    fn a_path_that_cannot_be_understood_is_left_alone() -> io::Result<()> {
        let number = Key::new("number");
        number.set(REG_DWORD, &[7, 0])?;
        assert!(put_first(&number.0, r"C:\Muxy").is_err());
        assert!(read(&number.0).is_err());

        let broken = Key::new("broken");
        broken.set(REG_SZ, &[0xD800, 0])?;
        assert!(put_first(&broken.0, r"C:\Muxy").is_err());
        assert!(read(&broken.0).is_err());
        Ok(())
    }

    #[test]
    fn a_missing_path_is_created() -> io::Result<()> {
        let key = Key::new("missing");
        assert!(put_first(&key.0, r"C:\Muxy")?);
        assert_eq!(read(&key.0)?, Some((r"C:\Muxy".to_owned(), REG_EXPAND_SZ)));
        Ok(())
    }
}
