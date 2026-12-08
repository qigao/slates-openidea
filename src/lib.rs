mod manifests;

use std::collections::{BTreeMap, BTreeSet};

use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    Debugger, Error, Invocation, LaunchConfigurations, NotificationLevel, Plugin,
    PluginLaunchConfiguration, PluginRunConfiguration, Project, host, register_plugin,
};
use serde::{Deserialize, Serialize};

use manifests::{Presets, join, relative, slash};

const VIEW: &str = "slate";
const CONSOLE_VIEW: &str = "console";
const PROGRAM: &str = "slate";
const PRESET_STORAGE: &str = "selected-presets";
const VIEW_STATE_STORAGE: &str = "view-state";
const LAUNCH_CACHE_STORAGE: &str = "launch-targets";

#[derive(Default, Deserialize, Serialize)]
struct SavedViewState {
    #[serde(default)]
    expanded: Vec<String>,
    #[serde(default)]
    selected: Option<String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct CachedProject {
    path: String,
    preset: Option<String>,
    graph_with_tests: bool,
    platform: String,
    build_directory: Option<String>,
    targets: Vec<CachedTarget>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct CachedTarget {
    name: String,
    runnable: bool,
    test: bool,
    #[serde(default)]
    run_args: Vec<String>,
}

#[derive(Clone, Serialize)]
struct ConsoleLaunch {
    id: u64,
    workspace: String,
    action: String,
    label: String,
    target: Option<String>,
    project: String,
    program: String,
    args: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum ConsoleMessage {
    Ready,
    Poll {
        id: u64,
    },
    Input {
        id: u64,
        data: String,
    },
    Stop {
        id: u64,
    },
    Rerun,
    Open {
        path: String,
        #[serde(default)]
        line: u32,
        #[serde(default)]
        column: u32,
    },
}

struct RunningConsole {
    run: ConsoleLaunch,
    child: host::Child,
}

#[derive(Default)]
struct Slate {
    workspaces: BTreeMap<String, Workspace>,
}

#[derive(Default)]
struct Workspace {
    projects: BTreeMap<String, SlateProject>,
    expanded: BTreeSet<String>,
    selected: Option<String>,
    scanned: bool,
    next_launch: u64,
    running_console: Option<RunningConsole>,
    last_console: Option<ConsoleLaunch>,
    pending_export: Option<(String, usize)>,
}

#[derive(Default)]
struct SlateProject {
    presets: Presets,
    selected_preset: Option<String>,
    graph: Option<Graph>,
    graph_with_tests: bool,
    status: Option<String>,
}

#[derive(Deserialize)]
struct Graph {
    preset: String,
    platform: String,
    compiler: String,
    #[serde(default, rename = "buildDirectory")]
    build_directory: Option<String>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    folder: String,
    manifest: Option<String>,
    kind: String,
    runnable: bool,
    test: bool,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default)]
    headers: Vec<String>,
}

#[derive(Clone, Copy)]
enum Action {
    Generate,
    Build,
    Run,
    Test,
}

impl Action {
    const ALL: [Self; 4] = [Self::Generate, Self::Build, Self::Run, Self::Test];

    fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "gen" => Self::Generate,
            "build" => Self::Build,
            "run" => Self::Run,
            "test" => Self::Test,
            _ => return None,
        })
    }

    fn id(self) -> &'static str {
        match self {
            Self::Generate => "gen",
            Self::Build => "build",
            Self::Run => "run",
            Self::Test => "test",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Generate => "Generate",
            Self::Build => "Build",
            Self::Run => "Run",
            Self::Test => "Test",
        }
    }

    fn run_configuration(self) -> &'static str {
        match self {
            Self::Generate => "generate-project",
            Self::Build => "build-target",
            Self::Run => "run-target",
            Self::Test => "test-target",
        }
    }

    fn enabled(self, target: Option<&Target>) -> bool {
        match self {
            Self::Run => target.is_some_and(|target| target.runnable && !target.test),
            Self::Test => target.is_none_or(|target| target.test),
            Self::Build | Self::Generate => true,
        }
    }
}

fn key(kind: &str, project: &str, value: &str) -> String {
    format!("{kind}:{}", serde_json::json!([project, value]))
}

fn decode(key: &str) -> Option<(&str, String, String)> {
    let (kind, value) = key.split_once(':')?;
    let [project, item]: [String; 2] = serde_json::from_str(value).ok()?;
    Some((kind, project, item))
}

fn chosen_presets() -> BTreeMap<String, String> {
    host::storage::get(PRESET_STORAGE)
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

fn saved_view_states() -> BTreeMap<String, SavedViewState> {
    host::storage::get(VIEW_STATE_STORAGE)
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}

impl Workspace {
    fn restore_view_state(&mut self, root: &str) {
        if let Some(saved) = saved_view_states().remove(root) {
            self.expanded = saved.expanded.into_iter().collect();
            self.selected = saved.selected;
        }
    }

    fn save_view_state(&self, root: &str) {
        if !self.scanned {
            return;
        }
        let mut states = saved_view_states();
        states.insert(
            root.to_owned(),
            SavedViewState {
                expanded: self.expanded.iter().cloned().collect(),
                selected: self.selected.clone(),
            },
        );
        if let Ok(json) = serde_json::to_string(&states) {
            let _ = host::storage::set(VIEW_STATE_STORAGE, &json);
        }
    }

    fn ensure_scanned(&mut self, project: &Project, root: &str) -> Result<(), Error> {
        if !self.scanned {
            self.scan(project, root)?;
            self.restore_view_state(root);
        }
        Ok(())
    }

    fn reload_expanded(&mut self, project: &Project, root: &str) {
        let missing: Vec<_> = self
            .projects
            .iter()
            .filter(|(path, state)| {
                state.graph.is_none()
                    && state.status.is_none()
                    && self.expanded.contains(&key("project", path, ""))
            })
            .map(|(path, _)| path.clone())
            .collect();
        for path in missing {
            self.reload(project, root, &path);
        }
    }

    fn ensure_target_graph(&mut self, project: &Project, root: &str, item: Option<&str>) {
        let item = item.or(self.selected.as_deref());
        if let Some(("target" | "run" | "test", path, _)) = item.and_then(decode) {
            if self
                .projects
                .get(&path)
                .is_some_and(|state| state.graph.is_none() && state.status.is_none())
            {
                self.reload(project, root, &path);
            }
        }
    }
    fn scan(&mut self, project: &Project, root: &str) -> Result<(), Error> {
        let mut manifests = project.find_files("**/slate.json", 256)?;
        if project.read_file("slate.json").is_ok() {
            manifests.push(join(root, "slate.json"));
        }
        let mut choices = chosen_presets();
        let mut old = std::mem::take(&mut self.projects);
        for path in manifests {
            let path = slash(&path);
            if let Some(path) = relative(root, &path) {
                let directory = match path {
                    "slate.json" => "",
                    path => match path.strip_suffix("/slate.json") {
                        Some(directory) => directory,
                        None => continue,
                    },
                };
                self.projects.entry(directory.into()).or_insert_with(|| {
                    if let Some(state) = old.remove(directory) {
                        return state;
                    }
                    let mut state = SlateProject::default();
                    if let Some(preset) = choices.remove(&join(root, directory)) {
                        state.status = state
                            .load_presets(project, root, directory, Some(preset))
                            .err();
                    }
                    state
                });
            }
        }
        self.scanned = true;
        Ok(())
    }

    fn selection(&self, item: Option<&str>) -> Option<(String, Option<&Target>)> {
        let item = item.or(self.selected.as_deref());
        if let Some((kind, path, value)) = item.and_then(decode) {
            if kind == "directory" {
                return None;
            }
            let project = self.projects.get(&path)?;
            let target = match kind {
                "target" | "run" | "test" => Some(
                    project
                        .graph
                        .as_ref()?
                        .targets
                        .iter()
                        .find(|target| target.name == value)?,
                ),
                _ => None,
            };
            return Some((path, target));
        }
        (self.projects.len() == 1).then(|| (self.projects.keys().next().unwrap().clone(), None))
    }

    fn reload(&mut self, project: &Project, root: &str, path: &str) {
        self.load_graph(project, root, path);
        let cached = self.cached_projects(project);
        if !cached.is_empty() {
            store_launch_cache(root, cached);
        }
    }

    fn load_graph(&mut self, project: &Project, root: &str, path: &str) {
        let Some(state) = self.projects.get_mut(path) else {
            return;
        };
        let absolute = join(root, path);
        state.graph = None;
        state.graph_with_tests = false;
        state.status = None;
        let choice = chosen_presets().remove(&absolute);
        if let Err(error) = state.load_presets(project, root, path, choice) {
            state.status = Some(error);
            return;
        }
        let mut args = state.args("graph", &absolute);
        args.extend(["--format".into(), "json".into(), "--tests".into()]);
        match read_graph(project, &args) {
            Ok(graph) => {
                state.graph = Some(graph);
                state.graph_with_tests = true;
            }
            Err(error) => {
                args.pop();
                match read_graph(project, &args) {
                    Ok(graph) => {
                        state.graph = Some(graph);
                        state.status = Some(format!("Tests unavailable: {error}"));
                    }
                    Err(error) => state.status = Some(error),
                }
            }
        }
    }

    fn cached_projects(&self, project: &Project) -> Vec<CachedProject> {
        self.projects
            .iter()
            .filter_map(|(path, state)| {
                let graph = state.graph.as_ref()?;
                let all_args = all_run_arguments(project, path).unwrap_or_default();
                let targets = graph
                    .targets
                    .iter()
                    .filter(|t| t.runnable || t.test)
                    .map(|t| CachedTarget {
                        name: t.name.clone(),
                        runnable: t.runnable,
                        test: t.test,
                        run_args: all_args.get(&t.name).cloned().unwrap_or_default(),
                    })
                    .collect();
                Some(CachedProject {
                    path: path.clone(),
                    preset: state.selected_preset.clone(),
                    graph_with_tests: state.graph_with_tests,
                    platform: graph.platform.clone(),
                    build_directory: graph.build_directory.clone(),
                    targets,
                })
            })
            .collect()
    }

    fn export_debug_configs(&mut self, project: &Project, root: &str) -> Result<String, Error> {
        self.ensure_scanned(project, root)?;
        let paths: Vec<_> = self.projects.keys().cloned().collect();
        for path in paths {
            if self
                .projects
                .get(&path)
                .is_some_and(|p| p.graph.is_none() && p.status.is_none())
            {
                self.reload(project, root, &path);
            }
        }
        let cached = self.cached_projects(project);
        let (toml, count) = render_run_toml(root, &cached);
        if count == 0 {
            return Err(
                "No runnable or test Slate targets with a build directory were found.".into(),
            );
        }
        let _ = host::copy_to_clipboard(&toml);
        self.pending_export = Some((toml.clone(), count));
        host::reveal_view(CONSOLE_VIEW)?;
        let _ = host::post_view_message(
            CONSOLE_VIEW,
            &serde_json::json!({
                "op": "export_run_toml",
                "toml": toml,
                "count": count,
                "path": join(root, ".openidea/run.toml"),
            })
            .to_string(),
        );
        host::notify(
            NotificationLevel::Info,
            "Slate Debug Configs Exported",
            &format!(
                "Copied {count} direct lldb-dap configuration(s) to clipboard. Save into .openidea/run.toml from the Slate Build panel."
            ),
        );
        Ok(toml)
    }

    fn refresh(&mut self, project: &Project, root: &str) -> Result<(), Error> {
        let was_scanned = self.scanned;
        self.scan(project, root)?;
        if !was_scanned {
            self.restore_view_state(root);
        }
        let active = self
            .selected
            .as_deref()
            .and_then(decode)
            .map(|(_, path, _)| path)
            .filter(|path| self.projects.contains_key(path));
        let path = active.or_else(|| {
            (self.projects.len() == 1).then(|| self.projects.keys().next().unwrap().clone())
        });
        let active_key = path.as_ref().map(|path| key("project", path, ""));
        if let Some(project_key) = &active_key {
            self.expanded.insert(project_key.clone());
        }
        let expanded: Vec<_> = self
            .projects
            .keys()
            .filter(|path| self.expanded.contains(&key("project", path, "")))
            .cloned()
            .collect();
        for path in expanded {
            self.reload(project, root, &path);
        }
        if self.selection(None).is_none() || self.selected.is_none() {
            self.selected = active_key;
        }
        self.save_view_state(root);
        Ok(())
    }

    fn launch(
        &mut self,
        workspace: &Project,
        root: &str,
        item: Option<&str>,
        action: Action,
    ) -> Result<(), Error> {
        let (path, target) = self
            .selection(item)
            .ok_or("Select a Slate project or target")?;
        if !action.enabled(target) {
            return Err("This action is unavailable for the selected target".into());
        }
        let target_name = target.map(|target| target.name.clone());
        let project = &self.projects[&path];
        let project_root = join(root, &path);
        let mut args = project.args(action.id(), &project_root);
        if let Some(name) = target_name.as_deref() {
            args.extend(["--target".into(), name.to_owned()]);
            if project.graph_with_tests && !matches!(action, Action::Test) {
                args.push("--tests".into());
            }
            if matches!(action, Action::Run | Action::Test) {
                let run_args = run_arguments(workspace, &path, name)?;
                if !run_args.is_empty() {
                    args.push("--".into());
                    args.extend(run_args);
                }
            }
        }
        self.next_launch += 1;
        let launch = ConsoleLaunch {
            id: self.next_launch,
            workspace: root.to_owned(),
            action: action.id().into(),
            label: format!(
                "{} · {}",
                action.label(),
                target_name
                    .as_deref()
                    .unwrap_or_else(|| display_root(root, &path)),
            ),
            target: target_name,
            project: project_root,
            program: PROGRAM.into(),
            args,
        };
        self.start_console(workspace, launch)
    }

    fn start_console(&mut self, workspace: &Project, launch: ConsoleLaunch) -> Result<(), Error> {
        if let Some(prev) = self.running_console.take() {
            let _ = prev.child.kill();
        }
        self.last_console = Some(launch.clone());
        host::reveal_view(CONSOLE_VIEW)?;
        let with_ansi = host::Command::new(&launch.program)
            .args(&launch.args)
            .env("SLATE_CONSOLE", "1");
        let started = match host::start(&with_ansi, Some(workspace)) {
            Ok(child) => Ok(child),
            Err(Error::Invalid(_)) => {
                let plain = host::Command::new(&launch.program).args(&launch.args);
                host::start(&plain, Some(workspace))
            }
            Err(error) => Err(error),
        };
        match started {
            Ok(child) => {
                self.running_console = Some(RunningConsole {
                    run: launch.clone(),
                    child,
                });
                host::post_view_message(
                    CONSOLE_VIEW,
                    &serde_json::json!({
                        "op": "start",
                        "run": launch,
                    })
                    .to_string(),
                )
            }
            Err(error) => {
                let _ = host::post_view_message(
                    CONSOLE_VIEW,
                    &serde_json::json!({
                        "op": "error",
                        "run": launch,
                        "message": error.to_string(),
                    })
                    .to_string(),
                );
                Err(error)
            }
        }
    }

    fn handle_console(
        &mut self,
        project: &Project,
        root: &str,
        event: ViewEvent,
    ) -> Result<(), Error> {
        let ViewEvent::Message(text) = event else {
            return Ok(());
        };
        match serde_json::from_str::<ConsoleMessage>(&text)
            .map_err(|error| Error::Invalid(error.to_string()))?
        {
            ConsoleMessage::Ready => {
                if let Some((toml, count)) = self.pending_export.take() {
                    return host::post_view_message(
                        CONSOLE_VIEW,
                        &serde_json::json!({
                            "op": "export_run_toml",
                            "toml": toml,
                            "count": count,
                            "path": join(root, ".openidea/run.toml"),
                        })
                        .to_string(),
                    );
                }
                if let Some(running) = self.running_console.as_ref() {
                    host::post_view_message(
                        CONSOLE_VIEW,
                        &serde_json::json!({ "op": "start", "run": running.run }).to_string(),
                    )
                } else if let Some(run) = self.last_console.as_ref() {
                    host::post_view_message(
                        CONSOLE_VIEW,
                        &serde_json::json!({ "op": "state", "run": run }).to_string(),
                    )
                } else {
                    host::post_view_message(
                        CONSOLE_VIEW,
                        &serde_json::json!({ "op": "idle", "workspace": root }).to_string(),
                    )
                }
            }
            ConsoleMessage::Poll { id } => {
                if !self
                    .running_console
                    .as_ref()
                    .is_some_and(|running| running.run.id == id)
                {
                    return host::post_view_message(
                        CONSOLE_VIEW,
                        &serde_json::json!({
                            "op": "chunk",
                            "id": id,
                            "stdout": "",
                            "stderr": "",
                            "status": null,
                            "stale": true,
                        })
                        .to_string(),
                    );
                }
                let polled = self.running_console.as_ref().unwrap().child.poll(65_536);
                match polled {
                    Ok(chunk) => {
                        if chunk.status.is_some() {
                            self.running_console = None;
                        }
                        host::post_view_message(
                            CONSOLE_VIEW,
                            &serde_json::json!({
                                "op": "chunk",
                                "id": id,
                                "stdout": chunk.stdout,
                                "stderr": chunk.stderr,
                                "status": chunk.status,
                            })
                            .to_string(),
                        )
                    }
                    Err(error) => {
                        self.running_console = None;
                        host::post_view_message(
                            CONSOLE_VIEW,
                            &serde_json::json!({
                                "op": "error",
                                "id": id,
                                "message": error.to_string(),
                            })
                            .to_string(),
                        )
                    }
                }
            }
            ConsoleMessage::Input { id, data } => {
                if let Some(running) = self
                    .running_console
                    .as_ref()
                    .filter(|running| running.run.id == id)
                {
                    let _ = running.child.write(&data);
                }
                Ok(())
            }
            ConsoleMessage::Stop { id } => {
                if self
                    .running_console
                    .as_ref()
                    .is_some_and(|running| running.run.id == id)
                {
                    let running = self.running_console.take().unwrap();
                    let _ = running.child.kill();
                    let tail = running.child.poll(65_536).unwrap_or_default();
                    return host::post_view_message(
                        CONSOLE_VIEW,
                        &serde_json::json!({
                            "op": "stopped",
                            "id": id,
                            "stdout": tail.stdout,
                            "stderr": tail.stderr,
                        })
                        .to_string(),
                    );
                }
                Ok(())
            }
            ConsoleMessage::Rerun => {
                let Some(mut launch) = self.last_console.clone() else {
                    return Ok(());
                };
                self.next_launch += 1;
                launch.id = self.next_launch;
                self.start_console(project, launch)
            }
            ConsoleMessage::Open { path, line, column } => {
                let Some(resolved) = self.resolve_console_path(project, root, &path) else {
                    return Ok(());
                };
                host::open_location(
                    &resolved,
                    line.saturating_sub(1),
                    column.saturating_sub(1),
                )
            }
        }
    }

    fn resolve_console_path(&self, project: &Project, root: &str, raw: &str) -> Option<String> {
        let path = slash(raw.trim());
        if path.is_empty() {
            return None;
        }
        let absolute = path.starts_with('/') || path.as_bytes().get(1) == Some(&b':');
        if absolute {
            if let Some(rel) = relative(root, &path) {
                if project.exists(rel).unwrap_or(false) {
                    return Some(join(root, rel));
                }
            }
            return None;
        }
        let cleaned = path.trim_start_matches("./");
        if let Some(last) = &self.last_console {
            let candidate = join(&last.project, cleaned);
            if let Some(rel) = relative(root, &candidate) {
                if project.exists(rel).unwrap_or(false) {
                    return Some(join(root, rel));
                }
            }
        }
        if project.exists(cleaned).unwrap_or(false) {
            return Some(join(root, cleaned));
        }
        None
    }
}

fn all_run_arguments(
    project: &Project,
    path: &str,
) -> Result<BTreeMap<String, Vec<String>>, Error> {
    let file = join(path, "slate.run.json");
    let text = match project.read_file(&file) {
        Ok(text) => text,
        Err(Error::NotFound(_)) => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    jsonc_parser::parse_to_serde_value(text.trim_start_matches('\u{feff}'), &Default::default())
        .map_err(|error| Error::Invalid(format!("{file}: {error}")))
}

fn run_arguments(project: &Project, path: &str, target: &str) -> Result<Vec<String>, Error> {
    Ok(all_run_arguments(project, path)?
        .remove(target)
        .unwrap_or_default())
}

fn saved_launch_cache() -> BTreeMap<String, Vec<CachedProject>> {
    host::storage::get(LAUNCH_CACHE_STORAGE)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn store_launch_cache(root: &str, cached: Vec<CachedProject>) {
    let mut all = saved_launch_cache();
    if cached.is_empty() {
        all.remove(root);
    } else {
        all.insert(root.to_owned(), cached);
    }
    if let Ok(text) = serde_json::to_string(&all) {
        let _ = host::storage::set(LAUNCH_CACHE_STORAGE, &text);
    }
}

fn slug_id(prefix: &str, path: &str, name: &str, used: &mut BTreeSet<String>) -> String {
    let mut raw = String::new();
    for part in [prefix, path, name] {
        if part.is_empty() {
            continue;
        }
        if !raw.is_empty() && !raw.ends_with('-') {
            raw.push('-');
        }
        for ch in part.chars() {
            if ch.is_ascii_alphanumeric() {
                raw.push(ch.to_ascii_lowercase());
            } else if matches!(ch, '_' | '.') {
                raw.push(ch);
            } else if !raw.ends_with('-') {
                raw.push('-');
            }
        }
    }
    let mut base = raw.trim_matches(|c| c == '-' || c == '.' || c == '_').to_owned();
    if base.is_empty() || !base.chars().next().unwrap().is_ascii_alphanumeric() {
        base.insert_str(0, "slate-");
    }
    if base.len() > 60 {
        base.truncate(60);
        base = base.trim_end_matches('-').to_owned();
    }
    if used.insert(base.clone()) {
        return base;
    }
    for n in 2..=9999 {
        let suffix = format!("-{n}");
        let mut candidate = base.clone();
        if candidate.len() + suffix.len() > 64 {
            candidate.truncate(64 - suffix.len());
            candidate = candidate.trim_end_matches('-').to_owned();
        }
        candidate.push_str(&suffix);
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    base
}

fn target_binary_path(project: &CachedProject, target: &str) -> Option<String> {
    let build_dir = project.build_directory.as_deref().map(slash)?;
    if build_dir.is_empty() {
        return None;
    }
    let ext = if project
        .platform
        .to_ascii_lowercase()
        .starts_with("windows")
    {
        ".exe"
    } else {
        ""
    };
    Some(format!("{}/bin/{target}{ext}", build_dir.trim_end_matches('/')))
}

fn toml_str(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

fn toml_str_array(values: &[String]) -> String {
    let items: Vec<_> = values.iter().map(|v| toml_str(v)).collect();
    format!("[{}]", items.join(", "))
}

fn render_run_toml(root: &str, projects: &[CachedProject]) -> (String, usize) {
    let mut out = String::from(
        "# Generated by Slate Build for OpenIDEA.\n\
         # Save into <workspace>/.openidea/run.toml (or append [[configurations]] to an existing file)\n\
         # for direct lldb-dap breakpoint debugging of executables and fast tinytest binaries.\n\n",
    );
    let multi = projects.len() > 1;
    let mut used = BTreeSet::new();
    let mut count = 0usize;

    for project in projects {
        let project_root = join(root, &project.path);
        for target in &project.targets {
            if !target.runnable && !target.test {
                continue;
            }
            let Some(binary) = target_binary_path(project, &target.name) else {
                continue;
            };
            let label = if multi && !project.path.is_empty() {
                format!("{}: {}", project.path, target.name)
            } else {
                target.name.clone()
            };
            let build_id = slug_id("slate-build", &project.path, &target.name, &mut used);
            let debug_id = slug_id("slate-debug", &project.path, &target.name, &mut used);

            let mut build_args = vec!["build".to_owned(), "--root".into(), project_root.clone()];
            if let Some(preset) = &project.preset {
                build_args.extend(["--preset".into(), preset.clone()]);
            }
            build_args.extend(["--target".into(), target.name.clone()]);
            if project.graph_with_tests {
                build_args.push("--tests".into());
            }

            let run_args = if !target.run_args.is_empty() {
                target.run_args.clone()
            } else if target.test {
                vec!["--color".into()]
            } else {
                Vec::new()
            };

            out.push_str("[[configurations]]\n");
            out.push_str(&format!("id = {}\n", toml_str(&build_id)));
            out.push_str(&format!(
                "name = {}\n",
                toml_str(&format!("Slate Build {label}"))
            ));
            out.push_str("kind = \"shell\"\n");
            out.push_str("command = \"slate\"\n");
            out.push_str(&format!("args = {}\n", toml_str_array(&build_args)));
            out.push_str(&format!("cwd = {}\n", toml_str(&project_root)));
            out.push_str("env = { SLATE_CONSOLE = \"1\" }\n");
            out.push_str("folder = \"Slate Build\"\n\n");

            out.push_str("[[configurations]]\n");
            out.push_str(&format!("id = {}\n", toml_str(&debug_id)));
            out.push_str(&format!(
                "name = {}\n",
                toml_str(&format!("Debug {label}"))
            ));
            out.push_str("kind = \"native\"\n");
            out.push_str(&format!("command = {}\n", toml_str(&binary)));
            if !run_args.is_empty() {
                out.push_str(&format!("args = {}\n", toml_str_array(&run_args)));
            }
            out.push_str(&format!("cwd = {}\n", toml_str(&project_root)));
            if target.test {
                out.push_str("is-test = true\n");
            }
            out.push_str("debug-adapter = \"lldb-dap\"\n");
            out.push_str("folder = \"Slate Debug\"\n");
            out.push_str(&format!(
                "before-launch = [{{ kind = \"run\", target = {} }}]\n\n",
                toml_str(&build_id)
            ));
            count += 1;
        }
    }

    (out, count)
}

fn build_launch_configs(root: &str, projects: &[CachedProject]) -> Vec<PluginLaunchConfiguration> {
    let mut configs = Vec::new();
    let mut used = BTreeSet::new();
    let multi = projects.len() > 1;

    for project in projects {
        let project_root = join(root, &project.path);
        let project_tag = if multi && !project.path.is_empty() {
            format!(" ({})", project.path)
        } else {
            String::new()
        };

        for (action, is_test) in [(Action::Build, false), (Action::Test, true)] {
            let mut args = vec![action.id().to_owned(), "--root".into(), project_root.clone()];
            if let Some(preset) = &project.preset {
                args.extend(["--preset".into(), preset.clone()]);
            }
            configs.push(PluginLaunchConfiguration {
                config: PluginRunConfiguration {
                    id: slug_id(action.id(), &project.path, "all", &mut used),
                    name: format!("Slate {}{project_tag}", action.label()),
                    program: PROGRAM.into(),
                    args,
                    test: is_test,
                    ..Default::default()
                },
                env: vec![("SLATE_CONSOLE".into(), "1".into())],
                debugger: None,
            });
        }

        for target in &project.targets {
            if configs.len() >= 1000 {
                break;
            }
            let target_label = if multi && !project.path.is_empty() {
                format!("{}: {}", project.path, target.name)
            } else {
                target.name.clone()
            };
            if target.test {
                let mut args = vec!["test".to_owned(), "--root".into(), project_root.clone()];
                if let Some(preset) = &project.preset {
                    args.extend(["--preset".into(), preset.clone()]);
                }
                args.extend(["--target".into(), target.name.clone()]);
                if !target.run_args.is_empty() {
                    args.push("--".into());
                    args.extend(target.run_args.clone());
                }
                configs.push(PluginLaunchConfiguration {
                    config: PluginRunConfiguration {
                        id: slug_id("test", &project.path, &target.name, &mut used),
                        name: format!("Test {target_label}"),
                        program: PROGRAM.into(),
                        args,
                        test: true,
                        ..Default::default()
                    },
                    env: vec![("SLATE_CONSOLE".into(), "1".into())],
                    debugger: Some(Debugger::AttachChild {
                        kind: "native".into(),
                        command_contains: Some(target.name.clone()),
                    }),
                });
            } else if target.runnable {
                let mut args = vec!["run".to_owned(), "--root".into(), project_root.clone()];
                if let Some(preset) = &project.preset {
                    args.extend(["--preset".into(), preset.clone()]);
                }
                args.extend(["--target".into(), target.name.clone()]);
                if project.graph_with_tests {
                    args.push("--tests".into());
                }
                if !target.run_args.is_empty() {
                    args.push("--".into());
                    args.extend(target.run_args.clone());
                }
                configs.push(PluginLaunchConfiguration {
                    config: PluginRunConfiguration {
                        id: slug_id("run", &project.path, &target.name, &mut used),
                        name: format!("Run {target_label}"),
                        program: PROGRAM.into(),
                        args,
                        ..Default::default()
                    },
                    env: vec![("SLATE_CONSOLE".into(), "1".into())],
                    debugger: Some(Debugger::AttachChild {
                        kind: "native".into(),
                        command_contains: Some(target.name.clone()),
                    }),
                });
            }
        }
    }

    configs
}

fn read_project_presets(project: &Project, path: &str) -> Result<Presets, String> {
    manifests::read(&join(path, "slate.json"), |file| {
        project.read_file(file).map_err(|error| error.to_string())
    })
}

impl SlateProject {
    fn load_presets(
        &mut self,
        project: &Project,
        root: &str,
        path: &str,
        choice: Option<String>,
    ) -> Result<(), String> {
        match read_project_presets(project, path) {
            Ok(presets) => {
                if let Some(name) = choice.as_ref()
                    && presets.hidden.contains(name)
                {
                    let absolute = join(root, path);
                    let mut choices = chosen_presets();
                    if choices.get(&absolute) == Some(name) {
                        choices.remove(&absolute);
                        let _ = host::storage::set(
                            PRESET_STORAGE,
                            &serde_json::json!(choices).to_string(),
                        );
                    }
                }
                self.selected_preset = choice.filter(|name| presets.names.contains_key(name));
                self.presets = presets;
                Ok(())
            }
            Err(error) => {
                self.selected_preset = None;
                self.presets = Presets::default();
                Err(error)
            }
        }
    }

    fn args(&self, command: &str, root: &str) -> Vec<String> {
        let mut args = vec![command.into(), "--root".into(), root.into()];
        if let Some(preset) = self.selected_preset.as_ref() {
            args.extend(["--preset".into(), preset.clone()]);
        }
        args
    }
}

fn read_graph(project: &Project, args: &[String]) -> Result<Graph, String> {
    let result = project
        .run_process(PROGRAM, args, None)
        .map_err(|error| format!("Slate executable: {error}"))?;
    if result.status != Some(0) {
        let message = if result.stderr.trim().is_empty() {
            &result.stdout
        } else {
            &result.stderr
        };
        return Err(if message.trim().is_empty() {
            result.status.map_or_else(
                || "Slate process was interrupted".into(),
                |code| format!("Slate exited with {code}"),
            )
        } else {
            message.trim().chars().take(1500).collect()
        });
    }
    serde_json::from_str(&result.stdout).map_err(|error| format!("Slate graph JSON: {error}"))
}

fn display_root<'a>(root: &'a str, path: &'a str) -> &'a str {
    if path.is_empty() {
        root.rsplit('/')
            .next()
            .filter(|part| !part.is_empty())
            .unwrap_or(root)
    } else {
        path
    }
}

impl Plugin for Slate {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let project = ctx.project().ok_or("Open a project first")?;
        let root = slash(&project.root()?);
        let state = self.workspaces.entry(root.clone()).or_default();
        if id == "refresh" {
            state.refresh(&project, &root)?;
            host::refresh_view(VIEW);
            tree::publish(state, &root)?;
            host::reveal_view(VIEW)?;
        } else if id == "export-debug" {
            let toml = state.export_debug_configs(&project, &root)?;
            return Ok(Some(toml));
        } else if let Some(action) = Action::from_id(id) {
            state.ensure_scanned(&project, &root)?;
            state.ensure_target_graph(&project, &root, arg);
            state.launch(&project, &root, arg, action)?;
        }
        Ok(None)
    }
}

impl LaunchConfigurations for Slate {
    fn launch_configurations(&mut self, root: &str) -> Vec<PluginLaunchConfiguration> {
        let root = slash(root);
        let project = host::project_of(&root);
        let live_cache = self
            .workspaces
            .get(&root)
            .and_then(|workspace| {
                project
                    .as_ref()
                    .map(|project| workspace.cached_projects(project))
            })
            .filter(|items| !items.is_empty());
        let from_workspace = live_cache.is_some();
        let mut cached = live_cache
            .or_else(|| saved_launch_cache().remove(&root))
            .unwrap_or_default();

        let mut stale = BTreeSet::new();
        cached.retain(|entry| {
            let Some(preset) = entry.preset.as_ref() else {
                return true;
            };
            let selectable = project
                .as_ref()
                .and_then(|project| read_project_presets(project, &entry.path).ok())
                .is_some_and(|presets| presets.names.contains_key(preset));
            if !selectable {
                stale.insert(entry.path.clone());
            }
            selectable
        });

        if let Some(project) = project.as_ref()
            && (cached.is_empty() || !stale.is_empty())
        {
            // Keep a cold cache repair local so later requests can use the complete persisted cache.
            let mut temporary = Workspace::default();
            let state = if !from_workspace && !stale.is_empty() {
                &mut temporary
            } else {
                self.workspaces.entry(root.clone()).or_default()
            };
            if state.ensure_scanned(project, &root).is_ok() {
                if stale.is_empty() {
                    let first_paths: Vec<_> = state.projects.keys().take(4).cloned().collect();
                    for path in first_paths {
                        if state
                            .projects
                            .get(&path)
                            .is_some_and(|p| p.graph.is_none() && p.status.is_none())
                        {
                            state.reload(project, &root, &path);
                        }
                    }
                    cached = state.cached_projects(project);
                } else {
                    for path in &stale {
                        state.load_graph(project, &root, path);
                    }
                    cached.extend(
                        state
                            .cached_projects(project)
                            .into_iter()
                            .filter(|entry| stale.contains(&entry.path)),
                    );
                    cached.sort_by(|left, right| left.path.cmp(&right.path));
                    store_launch_cache(&root, cached.clone());
                }
            }
        }

        if !cached.is_empty() {
            return build_launch_configs(&root, &cached);
        }

        Action::ALL
            .into_iter()
            .map(|action| PluginLaunchConfiguration {
                config: PluginRunConfiguration {
                    id: action.run_configuration().into(),
                    name: format!("Slate {}", action.label()),
                    program: PROGRAM.into(),
                    args: vec![action.id().into()],
                    test: matches!(action, Action::Test),
                    ..Default::default()
                },
                env: vec![("SLATE_CONSOLE".into(), "1".into())],
                debugger: matches!(action, Action::Run | Action::Test).then(|| {
                    Debugger::AttachChild {
                        kind: "native".into(),
                        command_contains: None,
                    }
                }),
            })
            .collect()
    }
}

impl Views for Slate {
    fn render(&mut self, view: &str, _: Option<Viewport>, ctx: &Invocation) -> Result<View, Error> {
        if view == CONSOLE_VIEW {
            return Ok(View::message("Slate Build output panel."));
        }
        let Some(project) = ctx.project() else {
            return Ok(View::message("Open a workspace containing slate.json."));
        };
        let root = slash(&project.root()?);
        let state = self.workspaces.entry(root.clone()).or_default();
        state.ensure_scanned(&project, &root)?;
        Ok(tree::render(state, &root))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        let project = ctx.project().ok_or("Open a project first")?;
        let root = slash(&project.root()?);
        let state = self.workspaces.entry(root.clone()).or_default();
        if view == CONSOLE_VIEW {
            return state.handle_console(&project, &root, event);
        }
        state.ensure_scanned(&project, &root)?;
        let event = match event {
            ViewEvent::Message(text) => match serde_json::from_str::<tree::Message>(&text)
                .map_err(|error| Error::Invalid(error.to_string()))?
            {
                tree::Message::Ready => {
                    state.reload_expanded(&project, &root);
                    return tree::publish(state, &root);
                }
                tree::Message::Toggle {
                    key,
                    expanded: true,
                } => ViewEvent::Expand(key),
                tree::Message::Toggle {
                    key,
                    expanded: false,
                } => ViewEvent::Collapse(key),
                tree::Message::Select { key } => ViewEvent::Select(key),
                tree::Message::Activate { key } => ViewEvent::Activate(key),
                tree::Message::Presets { key: row } => {
                    let Some(("project", path, _)) = decode(&row) else {
                        return Err("Select a Slate project".into());
                    };
                    let state_project = state.projects.get(&path).ok_or("Unknown Slate project")?;
                    if state_project.graph.is_none() {
                        state.reload(&project, &root, &path);
                    }
                    state.selected = Some(row.clone());
                    state.expanded.insert(row);
                    ViewEvent::Expand(key("presets", &path, ""))
                }
                tree::Message::Launch { command, key } => {
                    let action = Action::from_id(&command).ok_or("Unknown Slate action")?;
                    state.ensure_target_graph(&project, &root, Some(&key));
                    return state.launch(&project, &root, Some(&key), action);
                }
            },
            event => event,
        };
        match event {
            ViewEvent::Button(id) if id == "refresh" => state.refresh(&project, &root)?,
            ViewEvent::Button(id) if id == "export-debug" => {
                state.export_debug_configs(&project, &root)?;
                return Ok(());
            }
            ViewEvent::Button(id) => {
                if let Some(action) = Action::from_id(&id) {
                    state.ensure_target_graph(&project, &root, None);
                    state.launch(&project, &root, None, action)?;
                }
                return Ok(());
            }
            ViewEvent::Select(row) => {
                state.reload_expanded(&project, &root);
                state.selected = Some(row);
                state.save_view_state(&root);
            }
            ViewEvent::Expand(row) => {
                state.reload_expanded(&project, &root);
                if let Some(("project", path, _)) = decode(&row) {
                    state.selected = Some(row.clone());
                    if state.projects.get(&path).is_some_and(|p| p.graph.is_none()) {
                        state.reload(&project, &root, &path);
                    }
                }
                state.expanded.insert(row);
                state.save_view_state(&root);
            }
            ViewEvent::Collapse(row) => {
                state.reload_expanded(&project, &root);
                state.expanded.remove(&row);
                state.save_view_state(&root);
            }
            ViewEvent::Activate(row) => match decode(&row) {
                Some(("preset", path, name)) => {
                    state.reload_expanded(&project, &root);
                    if state
                        .projects
                        .get(&path)
                        .is_some_and(|p| name.is_empty() || p.presets.names.contains_key(&name))
                    {
                        let absolute = join(&root, &path);
                        let mut choices = chosen_presets();
                        if name.is_empty() {
                            choices.remove(&absolute);
                        } else {
                            choices.insert(absolute, name);
                        }
                        host::storage::set(
                            PRESET_STORAGE,
                            &serde_json::json!(choices).to_string(),
                        )?;
                        state.selected = Some(key("project", &path, ""));
                        state.reload(&project, &root, &path);
                        state.save_view_state(&root);
                    }
                }
                Some(("file", _, item)) => {
                    if let Ok([_, file]) = serde_json::from_str::<[String; 2]>(&item) {
                        host::open_location(&file, 0, 0)?;
                    }
                    return Ok(());
                }
                _ => return Ok(()),
            },
            _ => return Ok(()),
        }
        host::refresh_view(VIEW);
        tree::publish(state, &root)
    }
}

mod tree;
register_plugin!(Slate, views, launch_configurations);

#[cfg(test)]
mod tests;
