#![cfg(target_os = "linux")]

pub mod support;

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

const TIMEOUT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(25);
const HERDR: &str = env!("CARGO_BIN_EXE_herdr");

struct Server {
    base: PathBuf,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        support::cleanup_test_base(&self.base);
    }
}

fn isolated_command(program: &str, base: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .current_dir(base)
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("HOME", base)
        .env("XDG_CONFIG_HOME", base.join("config"))
        .env("XDG_DATA_HOME", base.join("data"))
        .env("XDG_STATE_HOME", base.join("state"))
        .env("XDG_CACHE_HOME", base.join("cache"))
        .env("XDG_RUNTIME_DIR", base.join("runtime"))
        .stdin(Stdio::null());
    cmd
}

fn activate(base: &Path, api: &Path, listeners: &[UnixListener], rollback: bool) -> Child {
    // exec preserves the shell PID, avoiding non-async-signal-safe setenv after fork.
    let mut cmd = isolated_command("/bin/sh", base);
    cmd.args(["-c", "export LISTEN_PID=$$; exec \"$@\"", "activate", HERDR])
        .args(["server", "--systemd-socket"])
        .arg(api)
        .env("LISTEN_FDS", listeners.len().to_string());
    if rollback {
        cmd.env("HERDR_TEST_HANDOFF_IMPORT_FAIL", "after_restored");
    }
    let fds: Vec<_> = listeners.iter().map(AsRawFd::as_raw_fd).collect();
    // SAFETY: only async-signal-safe fd operations in the child. Stage both fds
    // above 3/4 before dup2 so overlapping source and destination slots are safe.
    unsafe {
        cmd.pre_exec(move || {
            let mut staged = [-1; 2];
            for (slot, &fd) in staged.iter_mut().zip(&fds) {
                *slot = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 5);
                if *slot < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            for (index, &fd) in staged.iter().take(fds.len()).enumerate() {
                if libc::dup2(fd, 3 + index as i32) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    cmd.spawn().unwrap()
}

fn request(api: &Path, method: &str) -> Value {
    request_with_params(api, method, json!({}))
}

fn request_with_params(api: &Path, method: &str, params: Value) -> Value {
    let mut stream = UnixStream::connect(api).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    let request = json!({"id":"activation", "method":method, "params":params});
    writeln!(stream, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert!(response.get("result").is_some(), "{method}: {response}");
    response["result"].clone()
}

fn check_client(client: &Path) -> UnixStream {
    let mut stream = UnixStream::connect(client).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    let generation = support::CURRENT_ENDPOINT_PROTOCOL_GENERATION;
    assert_eq!(
        support::client_shell_handshake(&mut stream, generation, 80, 24).unwrap(),
        (generation, None)
    );
    stream
}

fn inode(path: &Path) -> u64 {
    fs::metadata(path).unwrap().ino()
}

fn bind_sockets(
    case: &str,
    inherit_client: bool,
) -> (PathBuf, PathBuf, PathBuf, Vec<UnixListener>) {
    let base = PathBuf::from(format!(
        "/tmp/hsa-{}-{case}-{inherit_client}",
        std::process::id()
    ));
    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
    let runtime = base.join("runtime");
    fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
    let api = runtime.join("custom.sock");
    let client = runtime.join("custom-client.sock");
    let mut listeners = vec![UnixListener::bind(&api).unwrap()];
    if inherit_client {
        listeners.push(UnixListener::bind(&client).unwrap());
    }
    (base, api, client, listeners)
}

fn wait_for_clean_exit(child: &mut Child) {
    assert!(support::wait_until(TIMEOUT, POLL, || {
        child.try_wait().unwrap().is_some()
    }));
    assert!(child.wait().unwrap().success());
}

fn exercise_activation(inherit_client: bool, rollback: bool) {
    let case = if rollback { "rollback" } else { "handoff" };
    let (base, api, client, listeners) = bind_sockets(case, inherit_client);
    let api_inode = inode(&api);
    let inherited_inode = inherit_client.then(|| inode(&client));
    let child = activate(&base, &api, &listeners, rollback);
    let mut server = Server { base, child };
    // A connect alone can succeed with nobody accepting the inherited socket.
    request(&api, "ping");
    check_client(&client);
    let client_inode = inode(&client);
    if let Some(original) = inherited_inode {
        assert_eq!(client_inode, original);
    }

    let output = isolated_command(HERDR, &server.base)
        .env("HERDR_SOCKET_PATH", &api)
        .env("HERDR_CLIENT_SOCKET_PATH", &client)
        .args(["server", "live-handoff"])
        .output()
        .unwrap();
    assert_eq!(output.status.success(), !rollback, "{output:?}");
    if rollback {
        assert!(String::from_utf8_lossy(&output.stderr).contains("\"error\""));
        assert!(server.child.try_wait().unwrap().is_none());
    } else {
        wait_for_clean_exit(&mut server.child);
    }
    request(&api, "ping");
    check_client(&client);
    assert_eq!(inode(&api), api_inode);
    assert_eq!(inode(&client), client_inode);

    // Release the fake manager's copies so a connection refusal proves that
    // the replacement has closed its descriptors, not merely acknowledged stop.
    drop(listeners);
    request(&api, "server.stop");
    assert!(support::wait_until(TIMEOUT, POLL, || {
        UnixStream::connect(&api).is_err() && UnixStream::connect(&client).is_err()
    }));
    assert_eq!(inode(&api), api_inode);
    if inherit_client {
        assert_eq!(inode(&client), client_inode);
    } else {
        assert!(support::wait_until(TIMEOUT, POLL, || !client.exists()));
    }
}

#[test]
fn handoff_preserves_activated_api_and_cleans_up_owned_client() {
    exercise_activation(false, false);
}

#[test]
fn handoff_preserves_both_activated_sockets() {
    exercise_activation(true, false);
}

#[test]
fn failed_import_resumes_activated_api_and_owned_client() {
    exercise_activation(false, true);
}

fn exercise_last_workspace_close(inherit_client: bool) {
    let (base, api, client, listeners) = bind_sockets("close", inherit_client);
    let api_inode = inode(&api);
    let client_inode = inherit_client.then(|| inode(&client));
    let child = activate(&base, &api, &listeners, false);
    let mut server = Server { base, child };
    let create = || {
        let result = request_with_params(
            &api,
            "workspace.create",
            json!({"cwd": server.base, "focus": true}),
        );
        result["workspace"]["workspace_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let close = |id: &str| {
        let result = request_with_params(&api, "workspace.close", json!({"workspace_id": id}));
        assert_eq!(result["type"], "ok");
    };
    let first = create();
    let second = create();
    close(&first);
    let listed = request(&api, "workspace.list");
    let remaining = listed["workspaces"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["workspace_id"], second);
    let mut shell = inherit_client.then(|| check_client(&client));
    if let Some(stream) = &mut shell {
        support::wait_for_client_shell_bootstrap(stream, TIMEOUT).unwrap();
    }

    close(&second);
    if let Some(mut stream) = shell {
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        loop {
            let (variant, payload) = support::read_server_message(&mut stream).unwrap();
            if variant == support::SERVER_MESSAGE_SERVER_SHUTDOWN {
                let (reason, _) = bincode::decode_from_slice::<Option<String>, _>(
                    &payload,
                    bincode::config::standard(),
                )
                .unwrap();
                assert_eq!(reason.as_deref(), Some("detached"));
                break;
            }
        }
    }
    wait_for_clean_exit(&mut server.child);
    assert_eq!(inode(&api), api_inode);
    if let Some(original) = client_inode {
        assert_eq!(inode(&client), original);
    } else {
        assert!(!client.exists());
    }

    // Reuse both the manager's descriptors and the previous session's state.
    server.child = activate(&server.base, &api, &listeners, false);
    assert_eq!(request(&api, "workspace.list")["workspaces"], json!([]));
    check_client(&client);
    request(&api, "server.stop");
    wait_for_clean_exit(&mut server.child);
}

#[test]
fn last_workspace_close_reactivates_empty_with_owned_client() {
    exercise_last_workspace_close(false);
}

#[test]
fn last_workspace_close_reactivates_empty_with_inherited_client() {
    exercise_last_workspace_close(true);
}

struct UserUnit {
    base: PathBuf,
    name: String,
}

impl UserUnit {
    fn property(&self, property: &str) -> String {
        let output = Command::new("systemctl")
            .args(["--user", "show", "--value", "-p", property])
            .arg(format!("{}.service", self.name))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn wait_for_main(&self, previous: u32) -> u32 {
        let mut pid = 0;
        assert!(support::wait_until(TIMEOUT, POLL, || {
            pid = self.property("MainPID").parse().unwrap();
            pid != 0 && pid != previous && self.property("ActiveState") == "active"
        }));
        assert_eq!(
            fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
            fs::canonicalize(HERDR).unwrap()
        );
        pid
    }
}

impl Drop for UserUnit {
    fn drop(&mut self) {
        let _ = Command::new("systemctl")
            .args(["--user", "stop"])
            .arg(format!("{}.socket", self.name))
            .arg(format!("{}.service", self.name))
            .status();
        support::cleanup_test_base(&self.base);
    }
}

#[test]
#[ignore = "requires a running systemd user manager; creates transient socket and service units"]
fn user_systemd_tracks_two_handoffs_and_reactivates_after_last_workspace_close() {
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid").unwrap();
    let name = format!("herdr-test-{}", uuid.trim());
    let base = PathBuf::from("/tmp").join(&name);
    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
    let unit = UserUnit { base, name };
    let runtime = unit.base.join("runtime");
    fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
    let api = runtime.join("custom.sock");
    let client = runtime.join("custom-client.sock");

    // Leave a helper in the service cgroup without retaining either listener.
    // Exec in place so LISTEN_PID and the manager's initial MainPID remain valid.
    let wrapper = unit.base.join("activate.sh");
    fs::write(
        &wrapper,
        r#"set -eu
cd "$1"
/bin/sleep 300 3>&- 4>&- &
echo "$!" > helper.pid
exec /usr/bin/env -i PATH=/usr/bin:/bin SHELL=/bin/sh HOME="$1" \
    XDG_CONFIG_HOME="$1/config" XDG_DATA_HOME="$1/data" XDG_STATE_HOME="$1/state" \
    XDG_CACHE_HOME="$1/cache" XDG_RUNTIME_DIR="$1/runtime" \
    HERDR_SOCKET_PATH="$3" HERDR_CLIENT_SOCKET_PATH="$4" \
    LISTEN_PID="$LISTEN_PID" LISTEN_FDS="$LISTEN_FDS" NOTIFY_SOCKET="$NOTIFY_SOCKET" \
    "$2" server --systemd-socket "$3"
"#,
    )
    .unwrap();
    let output = Command::new("systemd-run")
        .args(["--user", "--unit", &unit.name])
        .arg(format!("--socket-property=ListenStream={}", api.display()))
        .arg(format!(
            "--socket-property=ListenStream={}",
            client.display()
        ))
        .args([
            "--socket-property=SocketMode=0600",
            "--property=Type=notify",
            "--property=NotifyAccess=main",
            "--property=ExitType=main",
            "--property=Restart=no",
            "--property=KillMode=control-group",
            "--property=TimeoutStopSec=5s",
            "/bin/sh",
        ])
        .arg(wrapper)
        .arg(&unit.base)
        .arg(HERDR)
        .arg(&api)
        .arg(&client)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let sockets = (inode(&api), inode(&client));
    let created = request_with_params(&api, "workspace.create", json!({"cwd": unit.base}));
    let id = created["workspace"]["workspace_id"].as_str().unwrap();
    check_client(&client);
    let mut pid = unit.wait_for_main(0);
    let invocation = unit.property("InvocationID");
    assert!(!invocation.is_empty());
    let helper = fs::read_to_string(unit.base.join("helper.pid")).unwrap();
    let helper = PathBuf::from(format!("/proc/{}", helper.trim()));
    let handoff = |exe: &Path| {
        isolated_command(HERDR, &unit.base)
            .env("HERDR_SOCKET_PATH", &api)
            .env("HERDR_CLIENT_SOCKET_PATH", &client)
            .args(["server", "live-handoff", "--import-exe"])
            .arg(exe)
            .output()
            .unwrap()
    };
    let failed = handoff(&unit.base.join("missing-binary"));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("handoff_failed"));
    assert_eq!(unit.property("MainPID"), pid.to_string());
    check_client(&client);
    for _ in 0..2 {
        let output = handoff(Path::new(HERDR));
        assert!(output.status.success(), "{output:?}");
        pid = unit.wait_for_main(pid);
        assert_eq!(unit.property("InvocationID"), invocation);
        assert_eq!(
            request(&api, "workspace.list")["workspaces"][0]["workspace_id"],
            id
        );
        check_client(&client);
        assert_eq!((inode(&api), inode(&client)), sockets);
    }

    assert!(helper.exists());
    let closed = request_with_params(&api, "workspace.close", json!({"workspace_id": id}));
    assert_eq!(closed["type"], "ok");
    assert!(support::wait_until(TIMEOUT, POLL, || {
        !helper.exists() && unit.property("ActiveState") == "inactive"
    }));
    assert_eq!(request(&api, "workspace.list")["workspaces"], json!([]));
    unit.wait_for_main(pid);
    assert_ne!(unit.property("InvocationID"), invocation);
    check_client(&client);
    assert_eq!((inode(&api), inode(&client)), sockets);
}
