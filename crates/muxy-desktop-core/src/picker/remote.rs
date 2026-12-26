use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use muxy_core::tr;
use muxy_protocol::{ProjectId, ServerPath};

use super::path_service::{DirectoryItem, PathStyle, TypedPathState, standardize};

type List = dyn Fn(&str) -> Result<Vec<DirectoryItem>, String> + Send + Sync;
type Check = dyn Fn(&str, u64) -> Result<TypedPathState, String> + Send + Sync;
type Create = dyn Fn(&str, u64) -> Result<(), String> + Send + Sync;

const WINDOWS_FOLDER: &str = "MUXY_FOLDER";
const WINDOWS_CHECK: &str = "$ErrorActionPreference = 'Stop'; if ([IO.Directory]::Exists($env:MUXY_FOLDER)) { [Console]::Write('directory') } elseif ([IO.File]::Exists($env:MUXY_FOLDER)) { [Console]::Write('file') } else { [Console]::Write('missing') }";
const WINDOWS_CREATE: &str =
    "$ErrorActionPreference = 'Stop'; [void][IO.Directory]::CreateDirectory($env:MUXY_FOLDER)";

struct FolderCommand {
    argv: Vec<String>,
    env: BTreeMap<String, String>,
}

impl FolderCommand {
    fn check(style: PathStyle, path: &str) -> Self {
        match style {
            PathStyle::Windows => Self::powershell(WINDOWS_CHECK, path),
            PathStyle::Posix => Self::posix(vec![
                "/bin/sh".into(),
                "-c".into(),
                "if [ -d \"$1\" ]; then printf directory; elif [ -e \"$1\" ] || [ -L \"$1\" ]; then printf file; else printf missing; fi".into(),
                "muxy-check-folder".into(),
                path.into(),
            ]),
        }
    }

    fn create(style: PathStyle, path: &str) -> Self {
        match style {
            PathStyle::Windows => Self::powershell(WINDOWS_CREATE, path),
            PathStyle::Posix => Self::posix(vec!["/bin/mkdir".into(), "-p".into(), path.into()]),
        }
    }

    fn posix(argv: Vec<String>) -> Self {
        Self {
            argv,
            env: BTreeMap::new(),
        }
    }

    fn powershell(script: &str, path: &str) -> Self {
        Self {
            argv: [
                "powershell.exe",
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ]
            .map(str::to_owned)
            .to_vec(),
            env: BTreeMap::from([(WINDOWS_FOLDER.to_owned(), path.to_owned())]),
        }
    }
}

#[derive(Clone)]
pub struct RemoteFolders {
    pub name: String,
    pub home: String,
    style: PathStyle,
    list: Arc<List>,
    check: Arc<Check>,
    create: Arc<Create>,
}

impl std::fmt::Debug for RemoteFolders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteFolders")
            .field("name", &self.name)
            .field("home", &self.home)
            .finish_non_exhaustive()
    }
}

impl RemoteFolders {
    pub fn new(
        name: String,
        home: &str,
        list: impl Fn(&str) -> Result<Vec<DirectoryItem>, String> + Send + Sync + 'static,
        check: impl Fn(&str, u64) -> Result<TypedPathState, String> + Send + Sync + 'static,
        create: impl Fn(&str, u64) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        let style = PathStyle::of(home);
        Self {
            name,
            home: style.to_native(&standardize(&style.from_native(home))),
            style,
            list: Arc::new(list),
            check: Arc::new(check),
            create: Arc::new(create),
        }
    }

    pub fn through(
        client: muxy_client::Client,
        name: String,
        project: Option<ProjectId>,
        home: &str,
    ) -> Self {
        let style = PathStyle::of(home);
        let root = standardize(&style.from_native(home));
        let older = AtomicBool::new(false);
        let name_for_errors = name.clone();
        let checking = client.clone();
        let creating = client.clone();
        Self::new(
            name,
            home,
            move |path| {
                if !older.load(Ordering::Relaxed) {
                    match client.list_folders(ServerPath::from(path)) {
                        Ok(names) => {
                            return Ok(names
                                .into_iter()
                                .map(|name| {
                                    DirectoryItem::Directory(
                                        String::from_utf8_lossy(&name.0).into_owned(),
                                    )
                                })
                                .collect());
                        }
                        Err(muxy_client::ClientError::Server(error))
                            if error.code == muxy_protocol::ErrorCode::Unsupported =>
                        {
                            older.store(true, Ordering::Relaxed);
                        }
                        Err(muxy_client::ClientError::Server(error)) => return Err(error.message),
                        Err(error) => return Err(error.to_string()),
                    }
                }
                home_folders(
                    &client,
                    home_id(&client, project)?,
                    &root,
                    &name_for_errors,
                    &style.from_native(path),
                )
            },
            move |path, job| {
                let result = run(
                    &checking,
                    home_id(&checking, project)?,
                    job,
                    FolderCommand::check(style, path),
                )?;
                match result.as_str() {
                    "directory" => Ok(TypedPathState::Directory),
                    "file" => Ok(TypedPathState::NotDirectory),
                    "missing" => Ok(TypedPathState::Missing),
                    _ => Err(tr!("The server sent an unexpected folder status").to_string()),
                }
            },
            move |path, job| {
                run(
                    &creating,
                    home_id(&creating, project)?,
                    job,
                    FolderCommand::create(style, path),
                )
                .map(drop)
            },
        )
    }

    pub fn list(&self, path: &str) -> Result<Vec<DirectoryItem>, String> {
        if self.style == PathStyle::Windows && path == "/" {
            return Ok(self.home_drive().into_iter().collect());
        }
        (self.list)(&self.native(path))
    }

    pub fn check(&self, path: &str, job: u64) -> Result<TypedPathState, String> {
        let path = self.native(path);
        validate(&path)?;
        (self.check)(&path, job)
    }

    pub fn create(&self, path: &str, job: u64) -> Result<(), String> {
        let path = self.native(path);
        validate(&path)?;
        (self.create)(&path, job)
    }

    pub fn native(&self, path: &str) -> String {
        self.style.to_native(path)
    }

    fn home_drive(&self) -> Option<DirectoryItem> {
        let home = self.style.from_native(&self.home);
        home.split('/')
            .nth(1)
            .filter(|folder| folder.ends_with(':'))
            .map(|drive| DirectoryItem::Directory(drive.to_owned()))
    }
}

fn validate(path: &str) -> Result<(), String> {
    muxy_protocol::validate_absolute_path(&ServerPath::from(path)).map_err(|_| {
        tr!("Use an absolute folder path of at most 4096 bytes, without NUL characters.")
            .to_string()
    })
}

fn home_id(client: &muxy_client::Client, project: Option<ProjectId>) -> Result<ProjectId, String> {
    if let Some(id) = project {
        return Ok(id);
    }
    client
        .catalog_page(None, None)
        .map(|page| page.home)
        .map_err(|error| error.to_string())
}

fn run(
    client: &muxy_client::Client,
    project: ProjectId,
    job: u64,
    command: FolderCommand,
) -> Result<String, String> {
    let result = client
        .exec(muxy_protocol::ExecRequest {
            job,
            project,
            argv: command.argv,
            shell: None,
            cwd: None,
            env: command.env,
            stdin: Vec::new(),
            timeout_ms: 10_000,
        })
        .map_err(|error| error.to_string())?;
    if result.timed_out {
        return Err(tr!("The server took too long to check or create the folder.").to_string());
    }
    if result.cancelled {
        return Err(tr!("The folder operation was cancelled.").to_string());
    }
    if result.exit_code != 0 || result.truncated {
        let message = result.stderr.trim();
        return Err(if message.is_empty() {
            tr!("The server could not check or create the folder.").to_string()
        } else {
            message.into()
        });
    }
    Ok(result.stdout)
}

fn home_folders(
    client: &muxy_client::Client,
    project: ProjectId,
    root: &str,
    name: &str,
    path: &str,
) -> Result<Vec<DirectoryItem>, String> {
    let relative = inside(root, path).ok_or_else(|| {
        tr!(
            "%@ runs an older Muxy that lists only folders inside %@. Update it there to browse others, or type a full path.",
            name,
            root
        )
        .to_string()
    })?;
    let entries = client
        .list_directory(project, ServerPath::from(relative))
        .map_err(|error| error.to_string())?;
    Ok(entries
        .into_iter()
        .filter(|entry| entry.is_directory)
        .map(|entry| DirectoryItem::Directory(String::from_utf8_lossy(&entry.name.0).into_owned()))
        .collect())
}

fn inside<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    if path == root {
        return Some("");
    }
    if root == "/" {
        return path.strip_prefix('/');
    }
    path.strip_prefix(root)?.strip_prefix('/')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn recording(home: &str) -> (RemoteFolders, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = |asked: &Arc<Mutex<Vec<String>>>| {
            let asked = asked.clone();
            move |path: &str| asked.lock().expect("asked").push(path.to_owned())
        };
        let (list, check, create) = (record(&asked), record(&asked), record(&asked));
        let folders = RemoteFolders::new(
            "devbox".into(),
            home,
            move |path| {
                list(path);
                Ok(Vec::new())
            },
            move |path, _| {
                check(path);
                Ok(TypedPathState::Directory)
            },
            move |path, _| {
                create(path);
                Ok(())
            },
        );
        (folders, asked)
    }

    #[test]
    fn a_windows_server_is_asked_for_windows_paths() {
        let (folders, asked) = recording(r"C:\Users\dev");
        folders.list("/C:/Users/dev").expect("list");
        folders.check("/D:/work/app", 1).expect("check");
        folders.create("/UNC/nas/code/app", 1).expect("create");
        assert_eq!(
            *asked.lock().expect("asked"),
            [r"C:\Users\dev", r"D:\work\app", r"\\nas\code\app"]
        );
        assert_eq!(
            folders.list("/"),
            Ok(vec![DirectoryItem::Directory("C:".into())])
        );
    }

    #[test]
    fn a_windows_server_is_never_asked_about_paths_it_cannot_hold() {
        let (folders, asked) = recording(r"C:\Users\dev");
        for path in ["/", "/Users/me/app", "/C:app", "/UNC/nas", "/C:/a\0b"] {
            assert!(folders.check(path, 1).is_err(), "{path:?}");
            assert!(folders.create(path, 1).is_err(), "{path:?}");
        }
        assert!(asked.lock().expect("asked").is_empty());
    }

    #[test]
    fn a_posix_server_is_asked_for_the_path_as_typed() {
        let (folders, asked) = recording("/home/dev");
        folders.check(r"/srv/odd\name", 1).expect("check");
        assert_eq!(*asked.lock().expect("asked"), [r"/srv/odd\name"]);
    }

    #[test]
    fn a_windows_path_never_becomes_part_of_the_script() {
        let path = r"C:\a'; Remove-Item x; '$(calc)";
        for command in [
            FolderCommand::check(PathStyle::Windows, path),
            FolderCommand::create(PathStyle::Windows, path),
        ] {
            assert!(command.argv.iter().all(|argument| !argument.contains(path)));
            assert_eq!(command.env[WINDOWS_FOLDER], path);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_folders_are_checked_and_created() {
        let output = |command: FolderCommand| {
            let output = std::process::Command::new(&command.argv[0])
                .args(&command.argv[1..])
                .envs(&command.env)
                .output()
                .expect("powershell");
            assert!(output.status.success());
            String::from_utf8(output.stdout).expect("text")
        };
        let root = tempfile::tempdir().expect("root");
        let folder = root.path().join("it's [new] $(x) \u{e9}").join("app");
        let folder = folder.to_str().expect("folder");
        let file = root.path().join("notes.txt");
        std::fs::write(&file, "").expect("file");
        let check = |path: &str| output(FolderCommand::check(PathStyle::Windows, path));
        assert_eq!(check(folder), "missing");
        assert_eq!(
            output(FolderCommand::create(PathStyle::Windows, folder)),
            ""
        );
        assert!(std::path::Path::new(folder).is_dir());
        assert_eq!(check(folder), "directory");
        assert_eq!(check(file.to_str().expect("file")), "file");
    }
}
