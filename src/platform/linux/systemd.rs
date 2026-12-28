use std::{
    env,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            net::{SocketAddr, UnixDatagram, UnixListener, UnixStream},
        },
    },
    path::Path,
    time::Duration,
};

use crate::ipc::LocalListener;

const SD_LISTEN_FDS_START: RawFd = 3;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(2);

fn notify_socket() -> io::Result<Option<UnixDatagram>> {
    let Some(name) = env::var_os("NOTIFY_SOCKET") else {
        return Ok(None);
    };
    let address = match name.as_bytes() {
        [b'@', abstract_name @ ..] => SocketAddr::from_abstract_name(abstract_name)?,
        [b'/', ..] => SocketAddr::from_pathname(&name)?,
        _ => return Err(invalid("invalid systemd NOTIFY_SOCKET address")),
    };
    let socket = UnixDatagram::unbound()?;
    socket.set_write_timeout(Some(NOTIFY_TIMEOUT))?;
    socket.connect_addr(&address)?;
    Ok(Some(socket))
}

pub(crate) fn systemd_ready() -> io::Result<()> {
    if let Some(socket) = notify_socket()? {
        socket.send(b"READY=1")?;
    }
    Ok(())
}

pub(crate) fn systemd_main_pid(pid: u32) -> io::Result<()> {
    let Some(socket) = notify_socket()? else {
        return Ok(());
    };
    let (mut reader, writer) = UnixStream::pair()?;
    reader.set_read_timeout(Some(NOTIFY_TIMEOUT))?;
    socket.send(format!("MAINPID={pid}").as_bytes())?;

    // BARRIER must be a separate datagram. The manager closes the passed fd
    // after processing earlier notifications, so the old main process can exit.
    // EOF confirms processing, not whether the manager accepted the new PID.
    send_barrier(&socket, &writer)?;
    drop(writer);
    match reader.read(&mut [0]) {
        Ok(0) => Ok(()),
        Ok(_) => Err(io::Error::other("unexpected systemd barrier data")),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "systemd notification barrier timed out",
        )),
        Err(err) => Err(err),
    }
}

fn send_barrier(socket: &UnixDatagram, writer: &UnixStream) -> io::Result<()> {
    let mut payload = *b"BARRIER=1";
    let mut iov = libc::iovec {
        iov_base: payload.as_mut_ptr().cast(),
        iov_len: payload.len(),
    };
    let fd_size = std::mem::size_of::<RawFd>() as u32;
    // SAFETY: zero initializes unused msghdr fields. The cmsghdr array provides
    // aligned storage for one header and a padded fd, checked before writing.
    // All buffers and both descriptors live through the synchronous sendmsg.
    unsafe {
        let mut control = [std::mem::zeroed::<libc::cmsghdr>(); 2];
        let space = libc::CMSG_SPACE(fd_size) as usize;
        assert!(space <= std::mem::size_of_val(&control));
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let header = libc::CMSG_FIRSTHDR(&msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(fd_size) as _;
        libc::CMSG_DATA(header)
            .cast::<RawFd>()
            .write(writer.as_raw_fd());
        if libc::sendmsg(socket.as_raw_fd(), &msg, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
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
