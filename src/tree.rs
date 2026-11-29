use super::*;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Message {
    Ready,
    Toggle { key: String, expanded: bool },
    Select { key: String },
    Activate { key: String },
    Launch { command: String, key: String },
    Presets { key: String },
}

#[derive(Serialize)]
struct Row<'a> {
    key: &'a str,
    parent: Option<&'a str>,
    label: &'a str,
    detail: Option<&'a str>,
    expandable: bool,
    expanded: bool,
    kind: &'a str,
    icon: &'a str,
}

fn rows(workspace: &Workspace, root: &str) -> Vec<TreeItem> {
    let mut rows = Vec::new();
    let mut folders = BTreeSet::new();
    for (path, project) in &workspace.projects {
        let parent = project_parent(&mut rows, &mut folders, workspace, path);
        let project_key = key("project", path, "");
        let project_root = join(root, path);
        let preset = project
            .selected_preset
            .as_deref()
            .or(project.presets.default.as_deref())
            .unwrap_or("Default");
        let detail = project.graph.as_ref().map_or_else(
            || preset.to_owned(),
            |graph| format!("{} · {} · {}", graph.preset, graph.platform, graph.compiler),
        );
        let label = if path.is_empty() {
            display_root(root, path)
        } else {
            path.rsplit('/').next().unwrap_or(path)
        };
        let mut row = TreeItem::new(&project_key, label)
            .icon("folder")
            .detail(&detail)
            .expandable(workspace.expanded.contains(&project_key));
        if let Some(parent) = parent {
            row = row.parent(&parent);
        }
        rows.push(row);

        if !project.presets.names.is_empty() {
            let presets_key = key("presets", path, "");
            rows.push(
                TreeItem::new(&presets_key, "Presets")
                    .parent(&project_key)
                    .icon("list-selection")
                    .expandable(workspace.expanded.contains(&presets_key)),
            );
            let current = project.selected_preset.as_deref();
            let default =
                TreeItem::new(&key("preset", path, ""), "Project default").parent(&presets_key);
            rows.push(if current.is_none() {
                default.detail("Active").icon("check")
            } else {
                default
            });
            for (name, config) in &project.presets.names {
                let detail = if current == Some(name.as_str()) {
                    "Active"
                } else {
                    config
                };
                rows.push(
                    TreeItem::new(&key("preset", path, name), name)
                        .parent(&presets_key)
                        .icon(if current == Some(name.as_str()) {
                            "check"
                        } else {
                            "gear"
                        })
                        .detail(detail),
                );
            }
        }

        if let Some(status) = &project.status {
            rows.push(
                TreeItem::new(&key("status", path, ""), "Slate graph")
                    .parent(&project_key)
                    .icon("error")
                    .detail(status),
            );
        }
        let Some(graph) = &project.graph else {
            continue;
        };
        let targets_key = key("targets", path, "");
        rows.push(
            TreeItem::new(&targets_key, "Targets")
                .parent(&project_key)
                .icon("folder")
                .expandable(workspace.expanded.contains(&targets_key)),
        );
        for target in &graph.targets {
            let parent = add_folders(
                &mut rows,
                &mut folders,
                workspace,
                path,
                &targets_key,
                &slash(&target.folder),
            );
            let kind = if target.test {
                "test"
            } else if target.runnable {
                "run"
            } else {
                "target"
            };
            let target_key = key(kind, path, &target.name);
            let files: BTreeSet<_> = target
                .sources
                .iter()
                .chain(&target.headers)
                .chain(&target.manifest)
                .map(|file| slash(file))
                .filter(|file| relative(root, file).is_some())
                .collect();
            let mut row = TreeItem::new(&target_key, &target.name)
                .parent(&parent)
                .detail(&target.kind)
                .icon(if target.test {
                    "beaker"
                } else if target.runnable {
                    "file-code"
                } else {
                    "package"
                });
            if !files.is_empty() {
                row = row.expandable(workspace.expanded.contains(&target_key));
            }
            rows.push(row);
            let module_root = target
                .manifest
                .as_deref()
                .map(slash)
                .and_then(|manifest| manifest.rsplit_once('/').map(|(dir, _)| dir.to_owned()))
                .unwrap_or_else(|| join(&project_root, &target.folder));
            for file in files {
                let label = relative(&module_root, &file)
                    .or_else(|| relative(&project_root, &file))
                    .or_else(|| relative(root, &file))
                    .unwrap_or(&file);
                let (directory, basename) = label.rsplit_once('/').unwrap_or(("", label));
                let parent = add_folders(
                    &mut rows,
                    &mut folders,
                    workspace,
                    path,
                    &target_key,
                    directory,
                );
                let file_key = key(
                    "file",
                    path,
                    &serde_json::json!([target.name, file]).to_string(),
                );
                rows.push(
                    TreeItem::new(&file_key, basename)
                        .parent(&parent)
                        .icon("file"),
                );
            }
        }
    }
    rows
}

fn project_parent(
    rows: &mut Vec<TreeItem>,
    folders: &mut BTreeSet<String>,
    workspace: &Workspace,
    path: &str,
) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let mut parent = workspace
        .projects
        .contains_key("")
        .then(|| key("project", "", ""));
    let mut prefix = String::new();
    let (directory, _) = path.rsplit_once('/').unwrap_or(("", path));
    for part in directory.split('/').filter(|part| !part.is_empty()) {
        prefix = join(&prefix, part);
        if workspace.projects.contains_key(&prefix) {
            parent = Some(key("project", &prefix, ""));
            continue;
        }
        let folder = key("directory", "", &prefix);
        if folders.insert(folder.clone()) {
            let mut row = TreeItem::new(&folder, part)
                .icon("folder")
                .expandable(workspace.expanded.contains(&folder));
            if let Some(parent) = &parent {
                row = row.parent(parent);
            }
            rows.push(row);
        }
        parent = Some(folder);
    }
    parent
}

pub fn publish(workspace: &Workspace, root: &str) -> Result<(), Error> {
    let items = rows(workspace, root);
    let mut expanded = BTreeSet::new();
    let rows: Vec<_> = items
        .iter()
        .filter_map(|item| {
            let parent = item.parent.as_deref();
            if parent.is_some_and(|key| !expanded.contains(key)) {
                return None;
            }
            if item.expanded {
                expanded.insert(item.key.as_str());
            }
            let kind = item.key.split_once(':').map_or("", |(kind, _)| kind);
            Some(Row {
                key: &item.key,
                parent,
                label: &item.label,
                detail: item.detail.as_deref(),
                expandable: item.expandable,
                expanded: item.expanded,
                kind,
                icon: item.icon.as_deref().unwrap_or("gear"),
            })
        })
        .collect();
    host::post_view_message(
        VIEW,
        &serde_json::json!({
            "workspace": root,
            "rows": rows,
            "selected": workspace.selected,
        })
        .to_string(),
    )
}

pub fn render(workspace: &Workspace, root: &str) -> View {
    let mut view = if workspace.projects.is_empty() {
        View::message("No slate.json was found in this workspace.")
    } else {
        let root = serde_json::json!(root).to_string().replace('<', "\\u003c");
        View::new(Body::Html(
            include_str!("tree.html")
                .replace("/*WORKSPACE*/null", &root)
                .replace("/*ICONS*/{}", include_str!("icons.json")),
        ))
    };
    view.toolbar
        .push(Button::new("refresh", "Refresh").icon("refresh"));
    let selected = workspace.selection(None);
    if let Some((path, target)) = &selected {
        view.status = workspace.projects[path].status.clone().or_else(|| {
            workspace.projects[path]
                .graph
                .as_ref()
                .map(|graph| format!("{} · {} targets", graph.preset, graph.targets.len()))
        });
        if view.status.is_none() && target.is_none() {
            view.status = Some("Expand the project to load its targets and presets.".into());
        }
    }
    for (action, icon) in [
        (Action::Generate, "settings"),
        (Action::Build, "build"),
        (Action::Run, "run"),
        (Action::Test, "test"),
    ] {
        let label = if matches!(action, Action::Run) {
            "Run Selected Target"
        } else {
            action.label()
        };
        view.toolbar.push(
            Button::new(action.id(), label).icon(icon).enabled(
                selected
                    .as_ref()
                    .is_some_and(|(_, target)| action.enabled(*target)),
            ),
        );
    }
    view.toolbar.push(
        Button::new("export-debug", "Export Debug Configs (.openidea/run.toml)")
            .icon("debug")
            .enabled(!workspace.projects.is_empty()),
    );
    view
}

fn add_folders(
    rows: &mut Vec<TreeItem>,
    folders: &mut BTreeSet<String>,
    workspace: &Workspace,
    project: &str,
    branch: &str,
    path: &str,
) -> String {
    let mut parent = branch.to_owned();
    let mut prefix = String::new();
    for part in path.split('/').filter(|part| !matches!(*part, "" | ".")) {
        prefix.push('/');
        prefix.push_str(part);
        let folder = key("folder", project, &format!("{branch}{prefix}"));
        if folders.insert(folder.clone()) {
            rows.push(
                TreeItem::new(&folder, part)
                    .parent(&parent)
                    .icon("folder")
                    .expandable(workspace.expanded.contains(&folder)),
            );
        }
        parent = folder;
    }
    parent
}
