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

fn activate(base: PathBuf, api: &Path, listeners: &[UnixListener], rollback: bool) -> Server {
    // exec preserves the shell PID, avoiding non-async-signal-safe setenv after fork.
    let mut cmd = isolated_command("/bin/sh", &base);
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
    let child = cmd.spawn().unwrap();
    Server { base, child }
}

fn request(api: &Path, method: &str) {
    let mut stream = UnixStream::connect(api).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    let request = serde_json::json!({"id":"activation", "method":method, "params":{}});
    writeln!(stream, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert!(response.get("result").is_some(), "{method}: {response}");
}

fn check_client(client: &Path) {
    let mut stream = UnixStream::connect(client).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    let generation = support::CURRENT_ENDPOINT_PROTOCOL_GENERATION;
    assert_eq!(
        support::client_shell_handshake(&mut stream, generation, 80, 24).unwrap(),
        (generation, None)
    );
}

fn inode(path: &Path) -> u64 {
    fs::metadata(path).unwrap().ino()
}

fn exercise_activation(inherit_client: bool, rollback: bool) {
    let base = PathBuf::from(format!(
        "/tmp/hsa-{}-{inherit_client}-{rollback}",
        std::process::id()
    ));
    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
    let runtime = base.join("runtime");
    fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
    let api = runtime.join("custom.sock");
    let client = runtime.join("custom-client.sock");
    let mut listeners = vec![UnixListener::bind(&api).unwrap()];
    let api_inode = inode(&api);
    if inherit_client {
        listeners.push(UnixListener::bind(&client).unwrap());
    }
    let inherited_inode = inherit_client.then(|| inode(&client));
    let mut server = activate(base, &api, &listeners, rollback);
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
        assert!(support::wait_until(TIMEOUT, POLL, || {
            server.child.try_wait().unwrap().is_some()
        }));
        assert!(server.child.wait().unwrap().success());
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
