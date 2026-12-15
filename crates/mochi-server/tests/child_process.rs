//! The binary as a launcher's child: ready line with the bound port, stop by closing stdin, and
//! a distinct exit code when the port is taken.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use mochi_server::{EXIT_PORT_IN_USE, READY_PREFIX};

fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn backend_command(port: u16, data: &std::path::Path, parent_mode: bool) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mochi-server"));
    command
        .env("MOCHIPREP_OFFLINE", "1")
        .env("MOCHIPREP_PORT", port.to_string())
        .env("MOCHIPREP_DATA_DIR", data)
        .env_remove("MOCHIPREP_PARENT_STDIN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if parent_mode {
        command.env("MOCHIPREP_PARENT_STDIN", "1");
    }
    command
}

fn spawn(port: u16, data: &std::path::Path, parent_mode: bool) -> Child {
    backend_command(port, data, parent_mode).spawn().unwrap()
}

/// How long a backend gets to print its first line before the test fails instead of hanging.
const FIRST_LINE_WITHIN: Duration = Duration::from_secs(30);

/// Returns the reader too: dropping it would close the pipe, and the server's next println
/// (the offline notice) would then panic. A backend that prints nothing in time is killed.
fn first_line(child: &mut Child) -> (String, BufReader<ChildStdout>) {
    let stdout = child.stdout.take().unwrap();
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let read = reader.read_line(&mut line).map(|_| (line, reader));
        let _ = sent.send(read);
    });
    match received.recv_timeout(FIRST_LINE_WITHIN) {
        Ok(read) => read.unwrap(),
        Err(_) => {
            let _ = child.kill();
            panic!("the backend printed nothing within {FIRST_LINE_WITHIN:?}");
        }
    }
}

fn wait_for_exit(child: &mut Child, within: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

#[test]
fn failed_runtime_start_leaves_previous_logs_and_archive_slots_intact() {
    for retention in [0, 2] {
        assert_logs_survive_failed_start(retention);
    }
}

fn assert_logs_survive_failed_start(retention: i32) {
    let data = tempfile::tempdir().unwrap();
    let logs = data.path().join("logs");
    std::fs::create_dir(&logs).unwrap();
    let prior = logs.join("session-2026-01-01T00-00-00.000Z-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.log");
    let latest = logs.join("latest.log");
    std::fs::write(&latest, "previous session\n").unwrap();
    if retention != 0 {
        std::fs::copy(&latest, &prior).unwrap();
    }
    let db_path = data.path().join("mochiprep.db");
    let db = mochi_store::open_database(&db_path).unwrap();
    mochi_store::set_setting(&db, mochi_server::operation_log::SETTING, &retention).unwrap();
    mochi_store::set_setting(&db, "replay.cursor", &"bad cursor").unwrap();
    drop(db);

    let mut child = backend_command(free_port(), data.path(), false)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(10));
    if status.is_none() {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(!status
        .expect("invalid replay cursor prevents startup")
        .success());
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.contains("Cannot start:") && stderr.contains("invalid type: string"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&latest).unwrap(),
        "previous session\n"
    );
    let archives = || {
        std::fs::read_dir(&logs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with("session-"))
            .count()
    };
    assert_eq!(archives(), usize::from(retention != 0));
    if retention != 0 {
        let db = mochi_store::open_database(&db_path).unwrap();
        mochi_store::set_setting(&db, "replay.cursor", &0_i64).unwrap();
        drop(db);
        let mut next = spawn(free_port(), data.path(), true);
        let (line, _stdout) = first_line(&mut next);
        drop(next.stdin.take());
        let status = wait_for_exit(&mut next, Duration::from_secs(10));
        if status.is_none() {
            next.kill().unwrap();
            next.wait().unwrap();
        }
        assert!(line.starts_with(READY_PREFIX), "{line}");
        assert!(status.expect("successful startup shuts down").success());
        assert_eq!(archives(), 2);
        assert_eq!(
            std::fs::read_to_string(prior).unwrap(),
            "previous session\n"
        );
    }
}

#[test]
fn prints_the_ready_line_with_the_bound_port() {
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut child = spawn(port, data.path(), false);
    let (line, _stdout) = first_line(&mut child);
    child.kill().unwrap();
    child.wait().unwrap();
    let rest = line
        .strip_prefix(READY_PREFIX)
        .unwrap_or_else(|| panic!("unexpected first line {line:?}"));
    assert!(
        rest.starts_with(&format!("{port} (data: ")),
        "line was {line:?}"
    );
}

#[test]
fn exits_cleanly_when_stdin_closes_in_parent_mode() {
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut child = spawn(port, data.path(), true);
    let (line, _stdout) = first_line(&mut child);
    assert!(line.starts_with(READY_PREFIX), "line was {line:?}");
    drop(child.stdin.take());
    let status = wait_for_exit(&mut child, Duration::from_secs(10));
    if status.is_none() {
        child.kill().unwrap();
    }
    assert!(status.expect("exits within 10 s").success());
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("port is free again");
}

#[test]
fn browser_shutdown_exits_and_finishes_the_operation_log() {
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut child = spawn(port, data.path(), true);
    let (line, _stdout) = first_line(&mut child);
    assert!(line.starts_with(READY_PREFIX), "{line}");
    let request = |method: &str, path: &str, headers: &str| {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(stream, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{headers}\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    };
    let session = request("GET", "/api/session", "");
    assert!(session.starts_with("HTTP/1.1 200"), "{session}");
    let body: serde_json::Value =
        serde_json::from_str(session.split_once("\r\n\r\n").unwrap().1).unwrap();
    let token = body["token"].as_str().unwrap();
    let headers = format!("Authorization: Bearer {token}\r\nContent-Length: 0\r\n");
    let result = request("POST", "/api/shutdown", &headers);
    assert!(result.starts_with("HTTP/1.1 202"), "{result}");
    let status = wait_for_exit(&mut child, Duration::from_secs(10));
    if status.is_none() {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(status
        .expect("browser shutdown exits with stdin still open")
        .success());
    let log = std::fs::read_to_string(data.path().join("logs/latest.log")).unwrap();
    assert!(log.contains("backend started") && log.contains("backend stopped"));
}

#[test]
fn ignores_stdin_without_parent_mode() {
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut child = spawn(port, data.path(), false);
    let (line, _stdout) = first_line(&mut child);
    assert!(line.starts_with(READY_PREFIX), "line was {line:?}");
    drop(child.stdin.take());
    std::thread::sleep(Duration::from_secs(1));
    let still_running = child.try_wait().unwrap().is_none();
    let mut body = String::new();
    if still_running {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        // A hung server must fail the test, not hang it.
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let read = stream.read_to_string(&mut body);
        if read.is_err() {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("no health response within 5 s: {read:?}");
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(still_running, "backend stopped when stdin closed");
    // Health needs the session token, so 401 is the answer of a live server that accepted the
    // Host header; a host rejection or no answer would be something else.
    assert!(body.starts_with("HTTP/1.1 401"), "response was {body:?}");
}

/// A port the system refuses outright (on Windows, one inside a range Hyper-V or WinNAT
/// reserved; here, a privileged port for a user who may not bind it) exits with its own code,
/// so the launcher can say what to do instead of showing the raw socket error.
#[cfg(unix)]
#[test]
fn forbidden_port_exits_with_code_4() {
    // Only a refusal for permission is the case under test: root may bind the port, and
    // another program may hold it.
    match TcpListener::bind((Ipv4Addr::LOCALHOST, 1)) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
        _ => return,
    }
    let data = tempfile::tempdir().unwrap();
    let mut child = spawn(1, data.path(), false);
    let status = wait_for_exit(&mut child, Duration::from_secs(10));
    if status.is_none() {
        child.kill().unwrap();
    }
    assert_eq!(
        status.expect("exits on its own").code(),
        Some(i32::from(mochi_server::EXIT_PORT_FORBIDDEN))
    );
}

#[test]
fn port_in_use_exits_with_code_3() {
    let data = tempfile::tempdir().unwrap();
    let holder = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = holder.local_addr().unwrap().port();
    let mut child = spawn(port, data.path(), false);
    let status = wait_for_exit(&mut child, Duration::from_secs(10));
    if status.is_none() {
        child.kill().unwrap();
    }
    assert_eq!(
        status.expect("exits on its own").code(),
        Some(i32::from(EXIT_PORT_IN_USE))
    );
}
