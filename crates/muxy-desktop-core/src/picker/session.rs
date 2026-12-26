use muxy_core::tr_key;

use super::navigator::Navigator;
use super::path_service::{DirectoryItem, PathService, PathState, PathStyle, TypedPathState};
use crate::picker::search::{SearchResult, Snapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    FolderSearch,
    Path,
}

impl InputMode {
    pub(crate) fn resolve(input: &str) -> Self {
        let value = super::path_service::from_native(input.trim());
        let value = value.as_str();
        let explicit = value.starts_with('/')
            || value == "~"
            || value.starts_with("~/")
            || value == "."
            || value.starts_with("./")
            || value == ".."
            || value.starts_with("../");
        if explicit {
            Self::Path
        } else {
            Self::FolderSearch
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadState {
    Loading { shows_message: bool },
    Loaded,
    Failed,
}

impl LoadState {
    pub(crate) fn is_loading(self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    pub(crate) fn read_failed(self) -> bool {
        matches!(self, Self::Failed)
    }
}

#[derive(Debug)]
pub struct Session {
    pub input: String,
    pub rows: Vec<DirectoryItem>,
    pub search_results: Vec<SearchResult>,
    pub(crate) folder_search_is_truncated: bool,
    pub(crate) folder_search_has_more_results: bool,
    pub highlighted_index: Option<usize>,
    pub load_state: LoadState,
    pub project_paths: Vec<String>,
    pub search_root_path: String,
    pub path_service: PathService,
    pub(crate) remote: bool,
}

impl Session {
    pub fn new(default_display_path: &str, project_paths: Vec<String>) -> Self {
        let path_service = PathService::default();
        let search_root_path =
            super::path_service::standardize(&path_service.expanded_path(default_display_path));
        Self {
            input: String::new(),
            rows: Vec::new(),
            search_results: Vec::new(),
            folder_search_is_truncated: false,
            folder_search_has_more_results: false,
            highlighted_index: None,
            load_state: LoadState::Loading {
                shows_message: false,
            },
            project_paths,
            search_root_path,
            path_service,
            remote: false,
        }
    }

    pub fn remote(home: &str, project_paths: Vec<String>) -> Self {
        let style = PathStyle::of(home);
        let home = super::path_service::standardize(&style.from_native(home));
        let mut session = Self::new(&home, project_paths);
        session.path_service.home_directory.clone_from(&home);
        session.path_service.style = style;
        session.search_root_path = home;
        session.remote = true;
        session
    }

    pub fn input_mode(&self) -> InputMode {
        if self.remote {
            return InputMode::Path;
        }
        InputMode::resolve(&self.input)
    }

    pub fn search_query(&self) -> &str {
        self.input.trim()
    }

    pub fn path_state(&self) -> PathState {
        if !self.remote {
            return self.path_service.state(&self.input);
        }
        let style = self.path_service.style;
        let input = style.from_native(self.input.trim());
        let input = input.as_str();
        let mut display = if input.starts_with('/') || input == "~" || input.starts_with("~/") {
            input.to_owned()
        } else {
            format!("~/{input}")
        };
        if matches!(input, "." | "..") {
            display.push('/');
        }
        let mut state = self.path_service.state(&display);
        state.input = style.shown(&style.from_native(&self.input));
        state
    }

    pub(crate) fn highlighted_item(&self) -> Option<&DirectoryItem> {
        if self.input_mode() != InputMode::Path || self.load_state.is_loading() {
            return None;
        }
        self.rows.get(self.highlighted_index?)
    }

    pub(crate) fn highlighted_search_result(&self) -> Option<&SearchResult> {
        if self.input_mode() != InputMode::FolderSearch || self.load_state != LoadState::Loaded {
            return None;
        }
        self.search_results.get(self.highlighted_index?)
    }

    pub fn confirmation_path(&self) -> Option<String> {
        match self.input_mode() {
            InputMode::FolderSearch => self
                .highlighted_search_result()
                .map(|result| result.path.clone()),
            InputMode::Path => Some(self.path_state().standardized_confirm_path),
        }
    }

    pub fn typed_path_state(&self) -> TypedPathState {
        if self.remote {
            return TypedPathState::Directory;
        }
        PathService::typed_path_state(&self.path_state().standardized_confirm_path)
    }

    pub fn is_existing_project(&self) -> bool {
        let Some(path) = self.confirmation_path() else {
            return false;
        };
        self.project_paths
            .iter()
            .any(|project| super::path_service::standardize(project) == path)
    }

    pub fn top_right_action_title(&self) -> &'static str {
        if self.is_existing_project() {
            return tr_key!("Open Project");
        }
        if self.input_mode() == InputMode::FolderSearch {
            return tr_key!("Add Project");
        }
        if self.typed_path_state() == TypedPathState::Missing {
            tr_key!("Create & Add Project")
        } else {
            tr_key!("Add Project")
        }
    }

    pub fn ghost_text(&self) -> String {
        if self.input_mode() != InputMode::Path {
            return String::new();
        }
        let path_state = self.path_state();
        Navigator::new(&path_state).ghost_text(self.highlighted_item().map(DirectoryItem::name))
    }

    pub(crate) fn project_rows(&self) -> impl Iterator<Item = &DirectoryItem> {
        self.rows.iter().filter(|row| !row.is_parent())
    }

    pub fn shows_unavailable_state(&self) -> bool {
        match self.input_mode() {
            InputMode::FolderSearch => self.search_results.is_empty(),
            InputMode::Path => {
                self.load_state.read_failed() || self.project_rows().next().is_none()
            }
        }
    }

    pub fn set_input(&mut self, input: impl Into<String>) {
        self.input = input.into();
        self.rows.clear();
        self.search_results.clear();
        self.highlighted_index = None;
        self.load_state = LoadState::Loading {
            shows_message: false,
        };
    }

    pub fn show_loading_message(&mut self) {
        if self.load_state.is_loading() {
            self.load_state = LoadState::Loading {
                shows_message: true,
            };
        }
    }

    pub fn select_row(&mut self, index: usize) {
        if index < self.active_row_count() {
            self.highlighted_index = Some(index);
        }
    }

    pub fn apply_search_snapshot(&mut self, snapshot: Snapshot) {
        self.load_state = if snapshot.read_failed {
            LoadState::Failed
        } else {
            LoadState::Loaded
        };
        self.search_results = snapshot.results;
        self.folder_search_is_truncated = snapshot.is_truncated;
        self.folder_search_has_more_results = snapshot.has_more_results;
        self.highlighted_index = (!self.search_results.is_empty()).then_some(0);
    }

    pub fn apply_directory_snapshot(&mut self, rows: Vec<DirectoryItem>, read_failed: bool) {
        self.load_state = if read_failed {
            LoadState::Failed
        } else {
            LoadState::Loaded
        };
        self.highlighted_index = initial_highlight(&rows);
        self.rows = rows;
    }

    pub fn go_back(&mut self) {
        if self.input_mode() != InputMode::Path {
            return;
        }
        self.go_up();
    }

    pub fn complete_highlighted(&mut self) {
        if let Some(result) = self.highlighted_search_result() {
            let path = self.path_service.abbreviated_display_path(&result.path);
            self.set_input(path);
            return;
        }
        let Some(row) = self.highlighted_item().map(|item| item.name().to_owned()) else {
            return;
        };
        let path_state = self.path_state();
        let completed = Navigator::new(&path_state).completed_path(&row);
        self.set_input(completed);
    }

    pub fn activate(&mut self, item: &DirectoryItem) {
        self.descend(item);
    }

    fn descend(&mut self, item: &DirectoryItem) {
        if item.is_parent() {
            self.go_up();
            return;
        }
        let path_state = self.path_state();
        let completed = Navigator::new(&path_state).completed_path(item.name());
        self.set_input(completed);
    }

    fn go_up(&mut self) {
        let path_state = self.path_state();
        let parent = path_state.parent_display_path.clone();
        if parent == self.input {
            return;
        }
        self.set_input(parent);
    }

    fn active_row_count(&self) -> usize {
        match self.input_mode() {
            InputMode::FolderSearch => self.search_results.len(),
            InputMode::Path => self.rows.len(),
        }
    }
}

fn initial_highlight(rows: &[DirectoryItem]) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    if rows.first().is_some_and(DirectoryItem::is_parent) && rows.len() > 1 {
        Some(1)
    } else {
        Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(home: &str, input: &str) -> Session {
        let mut session = Session::remote(home, Vec::new());
        session.set_input(input);
        session
    }

    fn confirmed(home: &str, input: &str) -> Option<String> {
        session(home, input).confirmation_path()
    }

    #[test]
    fn remote_paths_follow_the_servers_style_and_not_this_computers() {
        let windows = r"C:\Users\dev";
        for (input, path) in [
            ("", "/C:/Users/dev"),
            ("src", "/C:/Users/dev/src"),
            (r"src\app", "/C:/Users/dev/src/app"),
            (r"~\src", "/C:/Users/dev/src"),
            (r"d:\work\app", "/D:/work/app"),
            ("D:/work/app/", "/D:/work/app"),
            (r"C:\work\..\app", "/C:/app"),
            (r"\\nas\code\app", "/UNC/nas/code/app"),
        ] {
            assert_eq!(confirmed(windows, input).as_deref(), Some(path), "{input}");
        }
        for (input, path) in [
            ("src", "/home/dev/src"),
            ("/srv/app", "/srv/app"),
            (r"odd\name", r"/home/dev/odd\name"),
        ] {
            assert_eq!(
                confirmed("/home/dev", input).as_deref(),
                Some(path),
                "{input}"
            );
        }
    }

    #[test]
    fn browsing_a_windows_server_shows_windows_paths() {
        let mut session = session(r"C:\Users\dev", "");
        assert_eq!(session.path_state().directory_path, "/C:/Users/dev");
        session.activate(&DirectoryItem::Directory("src".into()));
        assert_eq!(session.input, "~/src/");
        session.go_back();
        assert_eq!(session.input, "~/");
        session.go_back();
        assert_eq!(session.input, "C:/Users/");
        assert_eq!(session.path_state().directory_path, "/C:/Users");
        session.set_input(r"D:\wo");
        session.apply_directory_snapshot(vec![DirectoryItem::Directory("work".into())], false);
        assert_eq!(session.ghost_text(), "rk/");
    }

    #[test]
    fn a_windows_servers_projects_are_recognized() {
        let mut session = Session::remote(
            r"C:\Users\dev",
            vec![PathStyle::Windows.from_native(r"D:\work\app")],
        );
        session.set_input(r"D:\work\app");
        assert!(session.is_existing_project());
    }
}
