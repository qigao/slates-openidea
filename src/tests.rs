use super::*;
use openidea_plugin::{ProcessOutput, mock::MockHost};

const GRAPH: &str = r#"{
  "preset": "debug", "platform": "windows-x64", "compiler": "msvc",
  "buildDirectory": "/project/app/out/debug/windows-x64/msvc",
  "targets": [
    {"name": "hello", "folder": "examples/hello", "kind": "executable", "runnable": true, "test": false,
     "sources": ["/project/app/examples/hello/src/main.c"], "headers": ["/project/app/examples/hello/include/hello.h"]},
    {"name": "math", "folder": "core", "kind": "static", "runnable": false, "test": false},
    {"name": "suite", "folder": "core/test", "kind": "header_only", "runnable": false, "test": true}
  ]
}"#;

fn configured_host() -> MockHost {
    let host = MockHost::install().with_capabilities(&["project.read", "storage", "process:slate"]);
    host.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput {
            status: Some(0),
            ..Default::default()
        })
    });
    host.set_run_configurations(
        Slate::default()
            .launch_configurations("/project")
            .into_iter()
            .map(|launch| launch.config)
            .collect(),
    );
    host
}

fn workspace() -> MockHost {
    let host = configured_host();
    host.add_file(
        "app/slate.json",
        r#"{"include":["presets.json"],"defaultPreset":"debug"}"#,
    );
    host.add_file(
        "app/presets.json",
        r#"{"presets":{"debug":{"config":"debug"},"release":{"config":"release"}}}"#,
    );
    host.add_file(
        "other/slate.json",
        r#"{"presets":{"debug":{"config":"debug"}}}"#,
    );
    host
}

fn send(slate: &mut Slate, ctx: &Invocation, message: serde_json::Value) {
    slate
        .handle(VIEW, ViewEvent::Message(message.to_string()), ctx)
        .unwrap();
}

fn visible_rows(host: &MockHost) -> Vec<serde_json::Value> {
    let messages = host.view_messages();
    let (_, text) = messages.iter().rev().find(|(view, _)| view == VIEW).unwrap();
    let message: serde_json::Value = serde_json::from_str(text).unwrap();
    message["rows"].as_array().unwrap().clone()
}

fn console_messages(host: &MockHost) -> Vec<serde_json::Value> {
    host.view_messages()
        .into_iter()
        .filter(|(view, _)| view == CONSOLE_VIEW)
        .map(|(_, text)| serde_json::from_str(&text).unwrap())
        .collect()
}

fn console_launches(host: &MockHost) -> Vec<serde_json::Value> {
    console_messages(host)
        .into_iter()
        .filter(|m| m["op"] == "start")
        .map(|m| m["run"].clone())
        .collect()
}

fn launch_args(run: &serde_json::Value) -> Vec<String> {
    run["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn nests_projects_under_directories_and_keeps_root_targets_separate() {
    let host = configured_host();
    for path in [
        "",
        "apps/client",
        "apps/client/examples/demo",
        "apps/server",
    ] {
        host.add_file(&join(path, "slate.json"), "{}");
    }
    host.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput {
            status: Some(0),
            stdout: GRAPH.into(),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let mut slate = Slate::default();
    slate.render(VIEW, None, &ctx).unwrap();
    send(&mut slate, &ctx, serde_json::json!({"action": "ready"}));
    let root_key = key("project", "", "");
    let rows = visible_rows(&host);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], root_key);
    assert!(host.process_runs().is_empty());

    slate
        .handle(VIEW, ViewEvent::Expand(root_key.clone()), &ctx)
        .unwrap();
    let apps_key = key("directory", "", "apps");
    let rows = visible_rows(&host);
    let apps = rows.iter().find(|row| row["key"] == apps_key).unwrap();
    assert_eq!(apps["parent"], root_key);
    assert!(rows.iter().any(|row| row["key"] == key("targets", "", "")));
    slate
        .handle(VIEW, ViewEvent::Expand(apps_key.clone()), &ctx)
        .unwrap();
    let rows = visible_rows(&host);
    let client_key = key("project", "apps/client", "");
    let client = rows.iter().find(|row| row["key"] == client_key).unwrap();
    assert_eq!(client["label"], "client");
    assert_eq!(client["parent"], apps_key);
    assert_eq!(rows.iter().filter(|row| row["key"] == apps_key).count(), 1);
    assert_eq!(host.process_runs().len(), 1);

    slate
        .handle(VIEW, ViewEvent::Select(apps_key.clone()), &ctx)
        .unwrap();
    assert!(slate.workspaces["/project"].selection(None).is_none());
    let view = slate.render(VIEW, None, &ctx).unwrap();
    assert!(
        view.toolbar
            .iter()
            .filter(|button| !matches!(button.id.as_str(), "refresh" | "export-debug"))
            .all(|button| !button.enabled)
    );

    slate
        .handle(VIEW, ViewEvent::Expand(client_key.clone()), &ctx)
        .unwrap();
    let examples_key = key("directory", "", "apps/client/examples");
    let rows = visible_rows(&host);
    let examples = rows.iter().find(|row| row["key"] == examples_key).unwrap();
    assert_eq!(examples["parent"], client_key);
    slate
        .handle(VIEW, ViewEvent::Expand(examples_key.clone()), &ctx)
        .unwrap();
    let rows = visible_rows(&host);
    let demo_key = key("project", "apps/client/examples/demo", "");
    let demo = rows.iter().find(|row| row["key"] == demo_key).unwrap();
    assert_eq!(demo["label"], "demo");
    assert_eq!(demo["parent"], examples_key);
    slate.run_command("build", &ctx, Some(&demo_key)).unwrap();
    assert_eq!(
        launch_args(console_launches(&host).last().unwrap()),
        ["build", "--root", "/project/apps/client/examples/demo"]
    );

    slate
        .handle(VIEW, ViewEvent::Button("refresh".into()), &ctx)
        .unwrap();
    let rows = visible_rows(&host);
    assert!(rows.iter().any(|row| row["key"] == demo_key));
    assert_eq!(rows.iter().filter(|row| row["key"] == apps_key).count(), 1);
    slate
        .handle(VIEW, ViewEvent::Collapse(apps_key), &ctx)
        .unwrap();
    assert!(
        !visible_rows(&host)
            .iter()
            .any(|row| row["key"] == client_key)
    );
}

#[test]
fn shares_library_manifests_and_runs_nested_projects_with_arguments() {
    let host = MockHost::install().with_capabilities(&["project.read", "storage", "process:slate"]);
    for path in ["apps/fetch", "apps/health-check"] {
        host.add_file(
            &join(path, "slate.json"),
            r#"{"libraries":["../../libs/http.json"],"presets":{"debug":{"config":"debug"}}}"#,
        );
    }
    host.add_file("libs/http.json", "{}");
    host.add_file(
        "apps/fetch/slate.run.json",
        r#"{"hello":["tcp://127.0.0.1:8000","127.0.0.1:8000","/hello.c",]}"#,
    );
    host.on_process(PROGRAM, |args, _| {
        assert!(matches!(args[2].as_str(), "/project/apps/fetch" | "/project/apps/health-check"));
        Ok(ProcessOutput {
            status: Some(0),
            stdout: r#"{
              "preset":"debug", "platform":"windows-x64", "compiler":"clang",
              "targets":[
                {"name":"hello","folder":"","kind":"exec","runnable":true,"test":false},
                {"name":"chttp_client","folder":"external","kind":"prebuilt","runnable":false,"test":false,
                 "manifest":"/project/libs/http.json"}
              ]
            }"#.into(),
            stderr: String::new(),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let mut slate = Slate::default();
    slate.render(VIEW, None, &ctx).unwrap();
    slate
        .handle(VIEW, ViewEvent::Expand(key("directory", "", "apps")), &ctx)
        .unwrap();
    for path in ["apps/fetch", "apps/health-check"] {
        slate
            .handle(VIEW, ViewEvent::Expand(key("project", path, "")), &ctx)
            .unwrap();
    }
    let before = host.process_runs().len();
    slate
        .handle(VIEW, ViewEvent::Button("refresh".into()), &ctx)
        .unwrap();
    assert_eq!(host.process_runs().len() - before, 2);

    let path = "apps/fetch";
    slate
        .handle(VIEW, ViewEvent::Expand(key("targets", path, "")), &ctx)
        .unwrap();
    let rows = visible_rows(&host);
    let external = rows.iter().find(|row| row["label"] == "external").unwrap();
    send(
        &mut slate,
        &ctx,
        serde_json::json!({"action":"toggle","key":external["key"],"expanded":true}),
    );
    slate
        .handle(
            VIEW,
            ViewEvent::Expand(key("target", path, "chttp_client")),
            &ctx,
        )
        .unwrap();
    let rows = visible_rows(&host);
    let manifest = rows.iter().find(|row| row["label"] == "http.json").unwrap();
    send(
        &mut slate,
        &ctx,
        serde_json::json!({"action":"activate","key":manifest["key"]}),
    );
    assert_eq!(host.opened_locations()[0].0, "/project/libs/http.json");

    slate
        .run_command("run", &ctx, Some(&key("run", path, "hello")))
        .unwrap();
    slate
        .run_command("run", &ctx, Some(&key("run", "apps/health-check", "hello")))
        .unwrap();
    let launches = console_launches(&host);
    assert_eq!(launches.len(), 2);
    assert_eq!(
        launch_args(&launches[0]),
        [
            "run",
            "--root",
            "/project/apps/fetch",
            "--target",
            "hello",
            "--tests",
            "--",
            "tcp://127.0.0.1:8000",
            "127.0.0.1:8000",
            "/hello.c",
        ]
    );
    assert_eq!(
        launch_args(&launches[1]),
        [
            "run",
            "--root",
            "/project/apps/health-check",
            "--target",
            "hello",
            "--tests"
        ]
    );
}

#[test]
fn groups_targets_keeps_project_presets_and_opens_source_files() {
    let host = workspace();
    host.on_process(PROGRAM, |args, _| {
        assert_eq!(args[0], "graph");
        assert_eq!(args[1..3], ["--root", "/project/app"]);
        assert_eq!(args[args.len() - 3..], ["--format", "json", "--tests"]);
        Ok(ProcessOutput {
            status: Some(0),
            stdout: GRAPH.into(),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let mut slate = Slate::default();
    let initial = slate.render(VIEW, None, &ctx).unwrap();
    assert!(matches!(initial.body, Body::Html(_)));
    send(&mut slate, &ctx, serde_json::json!({"action": "ready"}));
    assert_eq!(
        visible_rows(&host)
            .iter()
            .map(|item| item["label"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["app", "other"]
    );
    assert!(host.process_runs().is_empty());

    send(
        &mut slate,
        &ctx,
        serde_json::json!({"action": "presets", "key": key("project", "app", "")}),
    );
    let rows = visible_rows(&host);
    let default = rows
        .iter()
        .find(|row| row["label"] == "Project default")
        .unwrap();
    assert_eq!(default["icon"], "check");
    let presets = rows.iter().find(|row| row["label"] == "Presets").unwrap();
    assert_eq!(presets["expanded"], true);
    assert_eq!(presets["icon"], "list-selection");
    slate
        .handle(
            VIEW,
            ViewEvent::Activate(key("preset", "app", "release")),
            &ctx,
        )
        .unwrap();
    assert_eq!(chosen_presets()["/project/app"], "release");
    let rows = visible_rows(&host);
    let release = rows.iter().find(|row| row["label"] == "release").unwrap();
    assert_eq!(release["detail"], "Active");
    assert_eq!(release["icon"], "check");
    for label in ["Targets", "examples", "hello", "hello", "src"] {
        let rows = visible_rows(&host);
        let item = rows
            .iter()
            .find(|item| item["label"] == label && item["expanded"] == false)
            .unwrap();
        send(
            &mut slate,
            &ctx,
            serde_json::json!({"action": "toggle", "key": item["key"], "expanded": true}),
        );
    }
    let rows = visible_rows(&host);
    assert!(rows.iter().any(|item| item["label"] == "include"));
    let source = rows.iter().find(|item| item["label"] == "main.c").unwrap();
    assert_eq!(source["icon"], "file");
    let executable = rows
        .iter()
        .find(|item| item["key"] == key("run", "app", "hello"))
        .unwrap();
    assert_eq!(executable["icon"], "file-code");
    send(
        &mut slate,
        &ctx,
        serde_json::json!({"action": "activate", "key": source["key"]}),
    );
    assert_eq!(
        host.opened_locations()[0].0,
        "/project/app/examples/hello/src/main.c"
    );

    slate
        .handle(VIEW, ViewEvent::Select(key("run", "app", "hello")), &ctx)
        .unwrap();
    let view = slate.render(VIEW, None, &ctx).unwrap();
    let run = view
        .toolbar
        .iter()
        .find(|button| button.id == "run")
        .unwrap();
    assert!(run.enabled);
    send(
        &mut slate,
        &ctx,
        serde_json::json!({
            "action": "launch", "command": "run", "key": key("run", "app", "hello")
        }),
    );
    let launches = console_launches(&host);
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0]["action"], "run");
    assert_eq!(launches[0]["program"], PROGRAM);
    assert_eq!(
        launch_args(&launches[0]),
        [
            "run",
            "--root",
            "/project/app",
            "--preset",
            "release",
            "--target",
            "hello",
            "--tests"
        ]
    );
    slate
        .run_command("build", &ctx, Some(&key("test", "app", "suite")))
        .unwrap();
    send(
        &mut slate,
        &ctx,
        serde_json::json!({
            "action": "launch", "command": "test", "key": key("test", "app", "suite")
        }),
    );
    slate
        .handle(VIEW, ViewEvent::Button("gen".into()), &ctx)
        .unwrap();
    assert!(
        slate
            .run_command("run", &ctx, Some(&key("target", "app", "math")))
            .is_err()
    );
    send(
        &mut slate,
        &ctx,
        serde_json::json!({
            "action": "launch", "command": "build", "key": key("run", "app", "hello")
        }),
    );
    let launches = console_launches(&host);
    assert_eq!(launches.len(), 5);
    for (run, action, args) in [
        (
            &launches[1],
            Action::Build,
            ["--target", "suite", "--tests"].as_slice(),
        ),
        (&launches[2], Action::Test, ["--target", "suite"].as_slice()),
        (
            &launches[3],
            Action::Generate,
            ["--target", "hello", "--tests"].as_slice(),
        ),
        (
            &launches[4],
            Action::Build,
            ["--target", "hello", "--tests"].as_slice(),
        ),
    ] {
        assert_eq!(run["action"], action.id());
        assert_eq!(run["program"], PROGRAM);
        let actual = launch_args(run);
        assert_eq!(
            &actual[..5],
            [action.id(), "--root", "/project/app", "--preset", "release"]
        );
        assert_eq!(&actual[5..], args);
    }
    assert!(host.terminals().is_empty());
}

#[test]
fn graph_without_test_dependencies_remains_browsable() {
    let host = workspace();
    host.on_process(PROGRAM, |args, _| {
        if args.last().is_some_and(|arg| arg == "--tests") {
            Ok(ProcessOutput {
                status: Some(1),
                stderr: "missing test SDK".into(),
                ..Default::default()
            })
        } else {
            Ok(ProcessOutput {
                status: Some(0),
                stdout: GRAPH.into(),
                ..Default::default()
            })
        }
    });
    let ctx = host.invocation();
    let mut slate = Slate::default();
    slate.render(VIEW, None, &ctx).unwrap();
    slate
        .handle(VIEW, ViewEvent::Expand(key("project", "app", "")), &ctx)
        .unwrap();
    let view = slate.render(VIEW, None, &ctx).unwrap();
    assert_eq!(
        view.status.as_deref(),
        Some("Tests unavailable: missing test SDK")
    );
    assert!(matches!(view.body, Body::Html(_)));
    assert!(slate.workspaces["/project"].projects["app"].graph.is_some());
    slate
        .run_command("build", &ctx, Some(&key("run", "app", "hello")))
        .unwrap();
    let launches = console_launches(&host);
    assert_eq!(launches.len(), 1);
    assert!(
        !launch_args(&launches[0])
            .iter()
            .any(|arg| arg == "--tests")
    );
}

#[test]
fn enables_slate_ansi_without_replacing_color_preferences() {
    let _host = MockHost::install();
    let configs = Slate::default().launch_configurations("/project");
    assert_eq!(configs.len(), Action::ALL.len());
    for (launch, action) in configs.iter().zip(Action::ALL) {
        assert_eq!(launch.config.id, action.run_configuration());
        assert_eq!(launch.config.args, [action.id()]);
        assert_eq!(launch.env, [("SLATE_CONSOLE".into(), "1".into())]);
        let expected_debugger = matches!(action, Action::Run | Action::Test).then(|| {
            Debugger::AttachChild {
                kind: "native".into(),
                command_contains: None,
            }
        });
        assert_eq!(launch.debugger, expected_debugger);
    }
}

#[test]
fn passes_run_arguments_to_test_targets() {
    let host = workspace();
    host.add_file("app/slate.run.json", r#"{"suite":["--color"]}"#);
    host.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput {
            status: Some(0),
            stdout: GRAPH.into(),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let mut slate = Slate::default();
    slate.render(VIEW, None, &ctx).unwrap();
    slate
        .handle(VIEW, ViewEvent::Expand(key("project", "app", "")), &ctx)
        .unwrap();
    send(
        &mut slate,
        &ctx,
        serde_json::json!({
            "action": "launch", "command": "test", "key": key("test", "app", "suite")
        }),
    );
    let launches = console_launches(&host);
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0]["action"], "test");
    assert_eq!(launches[0]["program"], PROGRAM);
    assert_eq!(
        launch_args(&launches[0]),
        [
            "test",
            "--root",
            "/project/app",
            "--target",
            "suite",
            "--",
            "--color"
        ]
    );
}

#[test]
fn restores_expanded_tree_and_launches_targets_after_idle_reclaim() {
    let host = workspace();
    host.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput {
            status: Some(0),
            stdout: GRAPH.into(),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let project_key = key("project", "app", "");
    let targets_key = key("targets", "app", "");
    let target_key = key("run", "app", "hello");
    let mut slate = Slate::default();
    slate.render(VIEW, None, &ctx).unwrap();
    send(&mut slate, &ctx, serde_json::json!({"action": "ready"}));
    slate
        .handle(VIEW, ViewEvent::Expand(project_key.clone()), &ctx)
        .unwrap();
    for label in ["Targets", "examples", "hello"] {
        let rows = visible_rows(&host);
        let item = rows
            .iter()
            .find(|item| item["label"] == label && item["expanded"] == false)
            .unwrap();
        send(
            &mut slate,
            &ctx,
            serde_json::json!({"action": "toggle", "key": item["key"], "expanded": true}),
        );
    }
    send(
        &mut slate,
        &ctx,
        serde_json::json!({"action": "select", "key": target_key}),
    );

    // Simulate idle reclaim: brand-new plugin instance receives Select without render() first.
    let mut reclaimed = Slate::default();
    send(
        &mut reclaimed,
        &ctx,
        serde_json::json!({"action": "select", "key": target_key}),
    );
    let rows = visible_rows(&host);
    assert!(rows.iter().any(|row| row["key"] == project_key && row["expanded"] == true));
    assert!(rows.iter().any(|row| row["key"] == targets_key && row["expanded"] == true));
    assert!(rows.iter().any(|row| row["key"] == target_key));

    // Simulate reopening the view after idle reclaim (Ready message).
    let mut reopened = Slate::default();
    reopened.render(VIEW, None, &ctx).unwrap();
    send(&mut reopened, &ctx, serde_json::json!({"action": "ready"}));
    let rows = visible_rows(&host);
    assert!(rows.iter().any(|row| row["key"] == target_key));

    // Simulate clicking inline Run on a visible target right after idle reclaim.
    let mut launch_after_reclaim = Slate::default();
    send(
        &mut launch_after_reclaim,
        &ctx,
        serde_json::json!({"action": "launch", "command": "run", "key": target_key}),
    );
    let launches = console_launches(&host);
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0]["action"], "run");
    assert_eq!(
        launch_args(&launches[0]),
        ["run", "--root", "/project/app", "--target", "hello", "--tests"]
    );

    // Simulate clicking Refresh right after idle reclaim: expanded branches stay open.
    let mut refreshed = Slate::default();
    refreshed
        .handle(VIEW, ViewEvent::Button("refresh".into()), &ctx)
        .unwrap();
    let rows = visible_rows(&host);
    assert!(rows.iter().any(|row| row["key"] == target_key));
}

#[test]
fn console_panel_streams_piped_output_supports_rerun_and_opens_locations() {
    let host = workspace();
    host.add_file("app/src/main.c", "int main(void) { return 0; }\n");
    let ctx = host.invocation();
    let mut slate = Slate::default();

    // Ready before any launch sends idle state.
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(serde_json::json!({"action": "ready"}).to_string()),
            &ctx,
        )
        .unwrap();
    let messages = console_messages(&host);
    assert_eq!(messages.last().unwrap()["op"], "idle");

    // Launching spawns a piped child and posts start immediately.
    slate
        .run_command("test", &ctx, Some(&key("project", "app", "")))
        .unwrap();
    let first_id = console_launches(&host)[0]["id"].as_u64().unwrap();

    // If the console mounts after launch, Ready replays start while the child is active.
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(serde_json::json!({"action": "ready"}).to_string()),
            &ctx,
        )
        .unwrap();
    assert_eq!(console_launches(&host).len(), 2);

    // Polling streams piped stdout from the running child.
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(serde_json::json!({"action": "poll", "id": first_id}).to_string()),
            &ctx,
        )
        .unwrap();
    let chunk = console_messages(&host).pop().unwrap();
    assert_eq!(chunk["op"], "chunk");
    assert_eq!(chunk["id"], first_id);
    assert_eq!(chunk["stdout"], "started: slate\n");
    assert!(chunk["status"].is_null());

    // Interactive stdin writes to the running child and subsequent poll reads output.
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(
                serde_json::json!({"action": "input", "id": first_id, "data": "hello\n"})
                    .to_string(),
            ),
            &ctx,
        )
        .unwrap();
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(serde_json::json!({"action": "poll", "id": first_id}).to_string()),
            &ctx,
        )
        .unwrap();
    let chunk = console_messages(&host).pop().unwrap();
    assert_eq!(chunk["stdout"], "echo: hello\n");

    // Stop terminates the active run and clears running_console.
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(serde_json::json!({"action": "stop", "id": first_id}).to_string()),
            &ctx,
        )
        .unwrap();
    assert_eq!(console_messages(&host).last().unwrap()["op"], "stopped");

    // A subsequent Ready sends state instead of re-running.
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(serde_json::json!({"action": "ready"}).to_string()),
            &ctx,
        )
        .unwrap();
    let messages = console_messages(&host);
    assert_eq!(messages.last().unwrap()["op"], "state");
    assert_eq!(messages.last().unwrap()["run"]["id"], first_id);

    // Rerun starts a fresh run with an incremented id and same args.
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(serde_json::json!({"action": "rerun"}).to_string()),
            &ctx,
        )
        .unwrap();
    let second_run = console_launches(&host).pop().unwrap();
    let second_id = second_run["id"].as_u64().unwrap();
    assert!(second_id > first_id);
    assert_eq!(launch_args(&second_run), ["test", "--root", "/project/app"]);

    // Clicking file:line:column in console opens valid workspace files (1-based -> 0-based)
    // and ignores paths outside the workspace.
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(
                serde_json::json!({"action": "open", "path": "app/src/main.c", "line": 12, "column": 4})
                    .to_string(),
            ),
            &ctx,
        )
        .unwrap();
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(
                serde_json::json!({"action": "open", "path": "/project/app/src/main.c", "line": 3, "column": 1})
                    .to_string(),
            ),
            &ctx,
        )
        .unwrap();
    slate
        .handle(
            CONSOLE_VIEW,
            ViewEvent::Message(
                serde_json::json!({"action": "open", "path": "/outside/secret.c", "line": 1, "column": 1})
                    .to_string(),
            ),
            &ctx,
        )
        .unwrap();
    let opened = host.opened_locations();
    assert_eq!(opened.len(), 2);
    assert_eq!(opened[0], ("/project/app/src/main.c".into(), 11, 3));
    assert_eq!(opened[1], ("/project/app/src/main.c".into(), 2, 0));
}

#[test]
fn restores_a_saved_preset_for_collapsed_projects_and_fresh_commands() {
    check_preset_reopen(&workspace(), "app", "/project/app");
}

#[test]
fn loads_the_workspace_root_manifest_and_restores_its_saved_preset() {
    let host = configured_host();
    host.add_file(
        "slate.json",
        r#"{"include":["presets/build.json"],"defaultPreset":"debug"}"#,
    );
    host.add_file(
        "presets/build.json",
        r#"{"presets":{"debug":{"config":"debug"},"release":{"config":"release"}}}"#,
    );
    check_preset_reopen(&host, "", "/project");
}

fn check_preset_reopen(host: &MockHost, path: &str, root: &'static str) {
    host.on_process(PROGRAM, move |args, _| {
        if args.first().map(String::as_str) == Some("graph") {
            assert_eq!(args[..3], ["graph", "--root", root]);
            return Ok(ProcessOutput {
                status: Some(0),
                stdout: GRAPH.into(),
                ..Default::default()
            });
        }
        Ok(ProcessOutput {
            status: Some(0),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let project = key("project", path, "");
    let mut slate = Slate::default();
    slate.render(VIEW, None, &ctx).unwrap();
    send(&mut slate, &ctx, serde_json::json!({"action": "ready"}));
    assert!(visible_rows(host).iter().any(|row| row["key"] == project));
    slate
        .handle(VIEW, ViewEvent::Expand(project.clone()), &ctx)
        .unwrap();
    let rows = visible_rows(host);
    assert!(rows.iter().any(|row| row["label"] == "Presets"));
    assert!(rows.iter().any(|row| row["label"] == "Targets"));
    slate
        .handle(
            VIEW,
            ViewEvent::Activate(key("preset", path, "release")),
            &ctx,
        )
        .unwrap();
    slate
        .handle(VIEW, ViewEvent::Collapse(project.clone()), &ctx)
        .unwrap();
    let graph_reads = host.process_runs().len();
    assert_eq!(graph_reads, 2);

    let mut reopened = Slate::default();
    reopened.render(VIEW, None, &ctx).unwrap();
    send(
        &mut reopened,
        &ctx,
        serde_json::json!({"action": "launch", "command": "build", "key": project}),
    );
    for action in [Action::Generate, Action::Test] {
        let mut reopened = Slate::default();
        reopened.render(VIEW, None, &ctx).unwrap();
        reopened
            .handle(VIEW, ViewEvent::Select(project.clone()), &ctx)
            .unwrap();
        reopened
            .handle(VIEW, ViewEvent::Button(action.id().into()), &ctx)
            .unwrap();
    }
    Slate::default()
        .run_command("build", &ctx, Some(&project))
        .unwrap();

    let launches = console_launches(host);
    assert_eq!(launches.len(), 4);
    let actions = [Action::Build, Action::Generate, Action::Test, Action::Build];
    for (run, action) in launches.iter().zip(actions) {
        assert_eq!(run["action"], action.id());
        assert_eq!(
            launch_args(run),
            [action.id(), "--root", root, "--preset", "release"]
        );
    }
    let graph_calls = host
        .process_runs()
        .iter()
        .filter(|run| run.args.first().map(String::as_str) == Some("graph"))
        .count();
    assert_eq!(graph_calls, graph_reads);
}

#[test]
fn validates_saved_presets_against_each_projects_manifest() {
    let host = workspace();
    host::storage::set(
        PRESET_STORAGE,
        r#"{"/project/app":"release","/project/other":"release"}"#,
    )
    .unwrap();
    let ctx = host.invocation();
    let mut slate = Slate::default();
    for path in ["app", "other"] {
        slate
            .run_command("build", &ctx, Some(&key("project", path, "")))
            .unwrap();
    }
    let launches = console_launches(&host);
    assert_eq!(
        launch_args(&launches[0]),
        ["build", "--root", "/project/app", "--preset", "release"]
    );
    assert_eq!(
        launch_args(&launches[1]),
        ["build", "--root", "/project/other"]
    );
}

#[test]
fn clears_saved_override_when_its_preset_becomes_hidden() {
    let host = workspace();
    host::storage::set(
        PRESET_STORAGE,
        r#"{"/project/app":"release","/project/other":"debug"}"#,
    )
    .unwrap();
    let ctx = host.invocation();
    let row = key("project", "app", "");
    host.add_file(
        "app/presets.json",
        r#"{"presets":{"debug":{"config":"debug"},"release":{"config":"release","hidden":true}}}"#,
    );
    Slate::default()
        .run_command("build", &ctx, Some(&row))
        .unwrap();
    assert_eq!(
        chosen_presets(),
        BTreeMap::from([("/project/other".into(), "debug".into())])
    );

    host.add_file(
        "app/presets.json",
        r#"{"presets":{"debug":{"config":"debug"},"release":{"config":"release"}}}"#,
    );
    Slate::default()
        .run_command("build", &ctx, Some(&row))
        .unwrap();
    let launches = console_launches(&host);
    assert_eq!(launches.len(), 2);
    for launch in &launches {
        assert_eq!(launch_args(launch), ["build", "--root", "/project/app"]);
    }
}

#[test]
fn rebuilds_cached_launches_for_a_hidden_preset() {
    let host = workspace();
    host::storage::set(
        PRESET_STORAGE,
        r#"{"/project/app":"release","/project/other":"debug"}"#,
    )
    .unwrap();
    host.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput {
            status: Some(0),
            stdout: GRAPH.into(),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let mut slate = Slate::default();
    for path in ["app", "other"] {
        slate
            .handle(VIEW, ViewEvent::Expand(key("project", path, "")), &ctx)
            .unwrap();
    }
    host.add_file(
        "app/presets.json",
        r#"{"presets":{"debug":{"config":"debug"},"release":{"config":"release","hidden":true}}}"#,
    );
    host.on_process(PROGRAM, |args, _| {
        assert_eq!(args[0], "graph");
        assert!(args.windows(2).any(|pair| pair == ["--root", "/project/app"]));
        assert!(!args.iter().any(|arg| arg == "--preset"));
        Ok(ProcessOutput {
            status: Some(0),
            stdout: GRAPH.replace("hello", "fallback_hello"),
            ..Default::default()
        })
    });

    let mut reopened = Slate::default();
    for instance in [&mut reopened, &mut slate] {
        let before = host.process_runs().len();
        let configurations = instance.launch_configurations("/project");
        assert_eq!(host.process_runs().len(), before + 1);
        assert!(configurations.iter().all(|entry| {
            !entry.config.args.windows(2).any(|pair| pair == ["--preset", "release"])
        }));
        assert!(configurations.iter().any(|entry| entry.config.name == "Run app: fallback_hello"));
        assert!(configurations.iter().any(|entry| entry.config.name == "Run other: hello"));

        let configurations = instance.launch_configurations("/project");
        assert_eq!(host.process_runs().len(), before + 1);
        assert!(configurations.iter().any(|entry| entry.config.name == "Run other: hello"));
    }
}

#[test]
fn generates_per_target_launch_configurations_and_restores_from_cache() {
    let host = workspace();
    host.add_file("app/slate.run.json", r#"{"hello":["--port","8080"],"suite":["--color"]}"#);
    host.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput {
            status: Some(0),
            stdout: GRAPH.into(),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let mut slate = Slate::default();
    slate.render(VIEW, None, &ctx).unwrap();
    slate
        .handle(VIEW, ViewEvent::Expand(key("project", "app", "")), &ctx)
        .unwrap();

    // Fresh plugin instance (e.g. after idle reclaim) reads cached targets without re-running slate graph.
    let before_graph = host.process_runs().len();
    let configs = Slate::default().launch_configurations("/project");
    assert_eq!(host.process_runs().len(), before_graph);

    let run_hello = configs
        .iter()
        .find(|c| c.config.name == "Run hello")
        .expect("Run hello config");
    assert_eq!(
        run_hello.config.args,
        [
            "run",
            "--root",
            "/project/app",
            "--target",
            "hello",
            "--tests",
            "--",
            "--port",
            "8080"
        ]
    );
    assert_eq!(
        run_hello.debugger,
        Some(Debugger::AttachChild {
            kind: "native".into(),
            command_contains: Some("hello".into()),
        })
    );

    let test_suite = configs
        .iter()
        .find(|c| c.config.name == "Test suite")
        .expect("Test suite config");
    assert!(test_suite.config.test);
    assert_eq!(
        test_suite.config.args,
        [
            "test",
            "--root",
            "/project/app",
            "--target",
            "suite",
            "--",
            "--color"
        ]
    );
    assert_eq!(
        test_suite.debugger,
        Some(Debugger::AttachChild {
            kind: "native".into(),
            command_contains: Some("suite".into()),
        })
    );

    // Every generated config id obeys OpenIDEA validate_item_id: [a-z0-9][a-z0-9._-]* <= 64 chars.
    let mut ids = BTreeSet::new();
    for item in &configs {
        let id = &item.config.id;
        assert!(!id.is_empty() && id.len() <= 64, "invalid len: {id}");
        assert!(
            id.chars().next().unwrap().is_ascii_lowercase()
                || id.chars().next().unwrap().is_ascii_digit(),
            "invalid first char: {id}"
        );
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')),
            "invalid chars: {id}"
        );
        assert!(ids.insert(id.clone()), "duplicate id: {id}");
    }
}

#[test]
fn exports_direct_lldb_dap_run_toml_for_executables_and_tests() {
    let host = workspace();
    host.add_file("app/slate.run.json", r#"{"hello":["--verbose"]}"#);
    host.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput {
            status: Some(0),
            stdout: GRAPH.into(),
            ..Default::default()
        })
    });
    let ctx = host.invocation();
    let mut slate = Slate::default();
    let toml = slate
        .run_command("export-debug", &ctx, None)
        .unwrap()
        .expect("run.toml content");

    assert!(toml.contains("kind = \"native\""));
    assert!(toml.contains("debug-adapter = \"lldb-dap\""));
    assert!(toml.contains("command = \"/project/app/out/debug/windows-x64/msvc/bin/hello.exe\""));
    assert!(toml.contains("command = \"/project/app/out/debug/windows-x64/msvc/bin/suite.exe\""));
    assert!(toml.contains("args = [\"--verbose\"]"));
    assert!(toml.contains("args = [\"--color\"]"));
    assert!(toml.contains("is-test = true"));
    assert!(toml.contains("before-launch = [{ kind = \"run\", target = \"slate-build-app-hello\" }]"));
    assert!(toml.contains("before-launch = [{ kind = \"run\", target = \"slate-build-app-suite\" }]"));

    let exported = console_messages(&host)
        .into_iter()
        .find(|m| m["op"] == "export_run_toml")
        .expect("export_run_toml message");
    assert_eq!(exported["count"], 4);
    assert_eq!(exported["path"], "/project/.openidea/run.toml");
}
