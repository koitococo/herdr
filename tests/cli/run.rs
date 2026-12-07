use super::harness::*;

#[test]
fn workspace_run_launches_literal_argv_in_a_background_workspace() {
    let base = unique_test_dir();
    let runtime = base.join("runtime");
    let socket = runtime.join("herdr.sock");
    let cwd = base.join("directory with spaces");
    fs::create_dir_all(&cwd).unwrap();
    let server = spawn_herdr(&base.join("config"), &runtime, &socket);
    wait_for_socket(&socket, Duration::from_secs(5));
    let original = run_cli_json(&socket, &["workspace", "create", "--focus"]);
    let created = run_cli_json_in_dir(
        &socket,
        &[
            "run",
            "--cwd",
            "directory with spaces",
            "--title",
            "监视 tests",
            "--",
            "/bin/sh",
            "-c",
            "printf '%s\\n' \"$PWD\" \"$@\" > argv; read -r line",
            "sh",
            "literal ; $HOME *.txt",
            "",
            "--help",
            "--session",
            "--no-create",
            "--title",
            "--pin",
        ],
        &base,
    );
    assert_ne!(
        created["result"]["workspace"]["workspace_id"],
        original["result"]["workspace"]["workspace_id"]
    );
    assert_eq!(created["result"]["workspace"]["focused"], false);
    assert_eq!(created["result"]["workspace"]["label"], "监视 tests");
    let expected = format!(
        "{}\nliteral ; $HOME *.txt\n\n--help\n--session\n--no-create\n--title\n--pin\n",
        cwd.canonicalize().unwrap().display()
    );
    assert!(wait_until(
        Duration::from_secs(3),
        Duration::from_millis(20),
        || { fs::read_to_string(cwd.join("argv")).is_ok_and(|actual| actual == expected) }
    ));
    let pane_id = created["result"]["root_pane"]["pane_id"].as_str().unwrap();
    assert!(run_cli(&socket, &["pane", "send-keys", pane_id, "enter"])
        .status
        .success());
    let workspace_id = created["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap();
    assert!(wait_until(
        Duration::from_secs(3),
        Duration::from_millis(20),
        || {
            !run_cli(&socket, &["workspace", "get", workspace_id])
                .status
                .success()
        }
    ));
    cleanup_spawned_herdr(server, base);
}

#[test]
fn workspace_run_waits_for_the_focused_command_and_returns_its_status() {
    let base = unique_test_dir();
    let runtime = base.join("runtime");
    let socket = runtime.join("herdr.sock");
    let server = spawn_herdr(&base.join("config"), &runtime, &socket);
    wait_for_socket(&socket, Duration::from_secs(5));
    let original = run_cli_json(&socket, &["workspace", "create", "--focus"]);
    let mut waiter = Command::new(env!("CARGO_BIN_EXE_herdr"))
        .env("HERDR_SOCKET_PATH", &socket)
        .current_dir(&base)
        .args([
            "run",
            "--wait",
            "--focus",
            "--title",
            "Focused script",
            "--shell",
            "--",
            "printf ready > ready && read -r line; exit 42",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(wait_until(
        Duration::from_secs(3),
        Duration::from_millis(20),
        || base.join("ready").exists()
    ));
    assert!(waiter.try_wait().unwrap().is_none());
    let listed = run_cli_json(&socket, &["workspace", "list"]);
    let focused = listed["result"]["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|workspace| workspace["focused"] == true)
        .unwrap();
    assert_ne!(
        focused["workspace_id"],
        original["result"]["workspace"]["workspace_id"]
    );
    assert_eq!(focused["label"], "Focused script");
    let panes = run_cli_json(
        &socket,
        &[
            "pane",
            "list",
            "--workspace",
            focused["workspace_id"].as_str().unwrap(),
        ],
    );
    let pane_id = panes["result"]["panes"][0]["pane_id"].as_str().unwrap();
    assert!(run_cli(&socket, &["pane", "send-keys", pane_id, "enter"])
        .status
        .success());
    assert!(wait_until(
        Duration::from_secs(3),
        Duration::from_millis(20),
        || waiter.try_wait().unwrap().is_some()
    ));
    let waited = waiter.wait_with_output().unwrap();
    assert_eq!(
        waited.status.code(),
        Some(42),
        "{}",
        String::from_utf8_lossy(&waited.stderr)
    );
    assert!(waited.stdout.is_empty());

    // The process may be reaped before its workspace creation response can be built.
    let fast = run_cli(
        &socket,
        &["run", "--wait", "--", "/bin/sh", "-c", "exit 17"],
    );
    assert_eq!(
        fast.status.code(),
        Some(17),
        "{}",
        String::from_utf8_lossy(&fast.stderr)
    );
    let missing = run_cli(
        &socket,
        &["run", "--wait", "--", "/herdr-nonexistent-program"],
    );
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("workspace_run_failed"));
    cleanup_spawned_herdr(server, base);
}

#[test]
fn workspace_run_rejects_invalid_invocations_before_connecting() {
    let socket = unique_test_dir().join("missing.sock");
    for args in [
        &["run", "/bin/sh"][..],
        &["run", "--wait", "--"][..],
        &["run", "--title", "--", "/bin/sh"][..],
        &["run", "--shell", "--", "echo", "hello"][..],
        &[
            "run",
            "--cwd",
            "/herdr-nonexistent-directory",
            "--",
            "/bin/sh",
        ][..],
    ] {
        let result = run_cli(&socket, args);
        assert_eq!(
            result.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn workspace_run_pin_does_not_fall_back_to_an_unpinned_launch() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket = base.join("herdr.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let cli = std::thread::spawn(move || run_cli(&socket, &["run", "--pin", "--", "/bin/sh"]));
    let (mut stream, line) = accept_fake_cli_operation(&listener);
    listener.set_nonblocking(true).unwrap();
    let request: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["method"], "workspace.run_pinned");
    let rejection = serde_json::json!({
        "id": request["id"],
        "error": {"code": "invalid_request", "message": "unknown variant `workspace.run_pinned`"}
    });
    writeln!(stream, "{rejection}").unwrap();
    drop(stream);
    assert!(wait_until(
        Duration::from_secs(3),
        Duration::from_millis(20),
        || {
            assert!(listener
                .accept()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock));
            cli.is_finished()
        }
    ));
    let output = cli.join().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid_request"));
    cleanup_test_base(&base);
}
