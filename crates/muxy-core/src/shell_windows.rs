use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub fn user_shell() -> PathBuf {
    windows_shell(
        std::env::var_os("SHELL"),
        std::env::var_os("PATH"),
        std::env::var_os("SystemRoot"),
    )
}

pub fn is_powershell(program: &Path) -> bool {
    program
        .file_stem()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("pwsh") || name.eq_ignore_ascii_case("powershell")
        })
}

pub fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.is_dir())
}

fn windows_shell(
    inherited: Option<OsString>,
    path: Option<OsString>,
    system_root: Option<OsString>,
) -> PathBuf {
    inherited
        .map(PathBuf::from)
        .filter(|shell| {
            shell.is_absolute()
                && shell
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
                && exists(shell)
        })
        .or_else(|| {
            std::env::split_paths(&path.unwrap_or_default())
                .filter(|folder| folder.is_absolute())
                .map(|folder| folder.join("pwsh.exe"))
                .find(|shell| exists(shell))
        })
        .unwrap_or_else(|| {
            PathBuf::from(system_root.unwrap_or_else(|| r"C:\Windows".into()))
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
        })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "Tests fail immediately on fixture errors"
    )]
    use super::*;

    #[test]
    fn windows_shell_prefers_an_exe_shell_then_pwsh_on_path() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let folder = root.join("bin");
        std::fs::create_dir_all(&folder).unwrap();
        let system = OsString::from(r"C:\Windows");
        let fallback = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        assert_eq!(
            windows_shell(None, Some(folder.clone().into()), Some(system.clone())),
            fallback
        );
        std::fs::write(folder.join("pwsh.exe"), "").unwrap();
        assert_eq!(
            windows_shell(None, Some(folder.clone().into()), Some(system.clone())),
            folder.join("pwsh.exe")
        );
        let script = root.join("shell.cmd");
        std::fs::write(&script, "").unwrap();
        assert_eq!(
            windows_shell(Some(script.into()), None, Some(system.clone())),
            fallback,
            "SHELL is ignored unless it names an existing .exe"
        );
        let shell = root.join("nu.exe");
        std::fs::write(&shell, "").unwrap();
        assert_eq!(
            windows_shell(Some(shell.clone().into()), None, Some(system)),
            shell
        );
    }
}
