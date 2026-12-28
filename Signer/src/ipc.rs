use crate::config::Config;
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 16;

/// Authorize an operation from kernel-provided Unix peer credentials.
pub fn authorize(
    uid: u32,
    worker_uid: u32,
    admin_uid: u32,
    operation: &str,
) -> Result<(), &'static str> {
    let read_only = matches!(operation, "identity" | "receive_address" | "balances");
    let oracle = operation == "submit_oracle";
    let admin = matches!(
        operation,
        "send_kas"
            | "send_token"
            | "stake_deposit"
            | "stake_topup"
            | "stake_withdraw_partial"
            | "stake_withdraw"
            | "stake_reclaim"
            | "receipt_quote"
            | "receipt_return"
            | "stake_descriptor"
    );
    if uid == worker_uid && (read_only || oracle) {
        return Ok(());
    }
    if uid == admin_uid && (read_only || admin) {
        return Ok(());
    }
    Err("operation is not permitted for this caller")
}

fn error(code: &'static str, message: &'static str) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message}})
}

fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt receives a live socket FD and a properly sized ucred buffer.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    if length as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid peer credentials",
        ));
    }
    Ok(credentials.uid)
}

/// Handle exactly one newline-delimited JSON request on a local socket.
pub fn process_stream(
    stream: &mut UnixStream,
    config: &Config,
    uid: u32,
    handler: &(dyn Fn(u32, Value) -> Value + Send + Sync),
) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(config.request_timeout_ms);
    set_nonblocking(stream)?;
    let mut line = Vec::new();
    let mut chunk = [0u8; 8192];
    while line.last() != Some(&b'\n') && line.len() <= config.max_request_bytes {
        ensure_time(deadline)?;
        let remaining = (config.max_request_bytes + 1 - line.len()).min(chunk.len());
        match stream.read(&mut chunk[..remaining]) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(position) = chunk[..n].iter().position(|byte| *byte == b'\n') {
                    line.extend_from_slice(&chunk[..=position]);
                    break;
                }
                line.extend_from_slice(&chunk[..n]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => wait_briefly(deadline)?,
            Err(error) => return Err(error),
        }
    }
    let reply = process_line(&line, config, uid, handler);
    let mut encoded = serde_json::to_vec(&reply)?;
    if encoded.len() > config.max_request_bytes {
        encoded = serde_json::to_vec(&error("response_too_large", "response size limit exceeded"))?;
    }
    encoded.push(b'\n');
    let write_deadline = Instant::now() + Duration::from_secs(5);
    let mut written = 0;
    while written < encoded.len() {
        ensure_time(write_deadline)?;
        match stream.write(&encoded[written..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "socket closed")),
            Ok(n) => written += n,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_briefly(write_deadline)?
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Parse and authorize a complete frame before the wallet handler sees it.
pub fn process_line(
    line: &[u8],
    config: &Config,
    uid: u32,
    handler: &(dyn Fn(u32, Value) -> Value + Send + Sync),
) -> Value {
    if line.len() > config.max_request_bytes {
        error("request_too_large", "request size limit exceeded")
    } else if line.last() != Some(&b'\n') {
        error("invalid_frame", "request must end with newline")
    } else {
        match serde_json::from_slice::<Value>(line) {
            Ok(request) => match request.get("operation").and_then(Value::as_str) {
                Some(operation) => {
                    match authorize(uid, config.worker_uid, config.admin_uid, operation) {
                        Ok(()) => handler(uid, request),
                        Err(_) => error("forbidden", "operation is not permitted for this caller"),
                    }
                }
                None => error("invalid_request", "operation must be a string"),
            },
            Err(_) => error("invalid_json", "request is not valid JSON"),
        }
    }
}

fn ensure_time(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "request deadline elapsed",
        ))
    } else {
        Ok(())
    }
}

fn set_nonblocking(stream: &UnixStream) -> io::Result<()> {
    let fd = stream.as_raw_fd();
    // SAFETY: fd belongs to the live UnixStream and fcntl changes only its flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the same live descriptor is used with a valid flag bitset.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn wait_briefly(deadline: Instant) -> io::Result<()> {
    ensure_time(deadline)?;
    std::thread::sleep(
        deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(10)),
    );
    Ok(())
}

/// Serve local requests. Caller commands are restricted by SO_PEERCRED before dispatch.
pub fn serve(
    config: &Config,
    handler: impl Fn(u32, Value) -> Value + Send + Sync + 'static,
) -> io::Result<()> {
    config
        .validate()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    if config.socket_path.exists() {
        let metadata = fs::symlink_metadata(&config.socket_path).map_err(|error| {
            io::Error::new(error.kind(), format!("inspect signer socket: {error}"))
        })?;
        if !metadata.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "socket path is occupied",
            ));
        }
        if UnixStream::connect(&config.socket_path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "signer socket is already active",
            ));
        }
        fs::remove_file(&config.socket_path).map_err(|error| {
            io::Error::new(error.kind(), format!("remove stale signer socket: {error}"))
        })?;
    }
    let listener = UnixListener::bind(&config.socket_path)
        .map_err(|error| io::Error::new(error.kind(), format!("bind signer socket: {error}")))?;
    fs::set_permissions(&config.socket_path, fs::Permissions::from_mode(0o660)).map_err(
        |error| {
            io::Error::new(
                error.kind(),
                format!("set signer socket permissions: {error}"),
            )
        },
    )?;
    let config = config.clone();
    let handler = Arc::new(handler);
    let active = Arc::new(AtomicUsize::new(0));
    for accepted in listener.incoming() {
        let mut stream = accepted?;
        let uid = peer_uid(&stream)?;
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::AcqRel);
            let _ = stream.write_all(
                b"{\"ok\":false,\"error\":{\"code\":\"busy\",\"message\":\"signer is busy\"}}\n",
            );
            continue;
        }
        let config = config.clone();
        let handler = Arc::clone(&handler);
        let active = Arc::clone(&active);
        std::thread::spawn(move || {
            let _ = process_stream(&mut stream, &config, uid, &*handler);
            active.fetch_sub(1, Ordering::AcqRel);
        });
    }
    Ok(())
}
