use std::{
    env, io,
    os::{
        fd::{FromRawFd, RawFd},
        unix::net::UnixListener,
    },
    path::Path,
};

use crate::ipc::LocalListener;

const SD_LISTEN_FDS_START: RawFd = 3;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// Called once during single-threaded startup, before opening other listeners or spawning children.
pub(crate) fn take_systemd_listeners(
    api: &Path,
    client: &Path,
) -> io::Result<(LocalListener, Option<LocalListener>)> {
    let pid = env::var("LISTEN_PID");
    let count = env::var("LISTEN_FDS");
    for name in ["LISTEN_PID", "LISTEN_FDS", "LISTEN_FDNAMES"] {
        // SAFETY: no other threads are accessing the environment during startup.
        unsafe { env::remove_var(name) };
    }
    if pid.ok() != Some(std::process::id().to_string()) {
        return Err(invalid("LISTEN_PID must match the server process ID"));
    }
    let count = match count.as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => return Err(invalid("LISTEN_FDS must be 1 or 2")),
    };
    if !api.is_absolute() || !client.is_absolute() || api == client {
        return Err(invalid("expected distinct absolute systemd socket paths"));
    }

    let mut api_listener = None;
    let mut client_listener = None;
    for fd in SD_LISTEN_FDS_START..SD_LISTEN_FDS_START + count {
        let listener = take_listener(fd)?;
        let address = listener.local_addr()?;
        let path = address
            .as_pathname()
            .ok_or_else(|| invalid(format!("systemd fd {fd} has no filesystem path")))?;
        let slot = if path == api && api_listener.is_none() {
            &mut api_listener
        } else if path == client && client_listener.is_none() {
            &mut client_listener
        } else {
            return Err(invalid(format!(
                "unexpected or duplicate systemd socket {} (expected {} or {})",
                path.display(),
                api.display(),
                client.display()
            )));
        };
        // Conversion from UnixListener leaves name reclamation disabled: systemd owns the path.
        *slot = Some(LocalListener::UdSocket(listener.into()));
    }
    let api_listener = api_listener
        .ok_or_else(|| invalid(format!("missing systemd API listener at {}", api.display())))?;
    Ok((api_listener, client_listener))
}

fn take_listener(fd: RawFd) -> io::Result<UnixListener> {
    if socket_option(fd, libc::SO_DOMAIN)? != libc::AF_UNIX
        || socket_option(fd, libc::SO_TYPE)? != libc::SOCK_STREAM
        || socket_option(fd, libc::SO_ACCEPTCONN)? != 1
    {
        return Err(invalid(format!(
            "systemd fd {fd} must be a listening Unix stream socket"
        )));
    }
    // SAFETY: the activation protocol transfers these open descriptors to us exactly once.
    // The checks above verified that this fd is a Unix stream listener.
    let listener = unsafe { UnixListener::from_raw_fd(fd) };
    // SAFETY: fd belongs to listener and F_SETFD takes an integer flag argument.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(listener)
}

fn socket_option(fd: RawFd, option: libc::c_int) -> io::Result<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of_val(&value) as libc::socklen_t;
    // SAFETY: both output pointers are writable and len describes the integer buffer.
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            std::ptr::from_mut(&mut value).cast(),
            &mut len,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}
