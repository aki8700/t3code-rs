use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use super::PANEL_FOOTER;

const MAX_CAPTURE: usize = 256 * 1024;

pub(super) fn capture(bin: &Path) -> io::Result<Vec<u8>> {
    let bin = bin.canonicalize()?;
    let workspace = tempfile::tempdir()?;
    let workspace_path = workspace.path().canonicalize()?;
    let settings = serde_json::json!({ "trustedWorkspaces": [&workspace_path] }).to_string();
    let (mut terminal, slave) = pty()?;
    let mut child = Command::new(bin)
        .current_dir(workspace_path)
        .args([
            "--mode",
            "plan",
            "--log-file",
            "/dev/null",
            "--settings",
            &settings,
        ])
        .envs([
            ("TERM", "xterm-256color"),
            ("DO_NOT_TRACK", "1"),
            ("AGY_DISABLE_TELEMETRY", "1"),
        ])
        .env_remove("T3_BEARER_TOKEN")
        .env_remove("T3_MCP_TOKEN")
        .env_remove("T3_INTERNAL_MCP_URL")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let outcome = read_panel(&mut terminal);
    #[expect(unsafe_code, reason = "terminate the invocation's process group")]
    // SAFETY: The child owns the new group and has not been reaped, so its ID cannot be reused.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL)
    };
    child.wait()?;
    outcome
}

fn read_panel(terminal: &mut File) -> io::Result<Vec<u8>> {
    let mut screen = Vec::new();
    read_until(terminal, &mut screen, b"shift+tab", Duration::from_secs(5))?;
    screen.clear();
    terminal.write_all(b"/usage")?;
    read_until(terminal, &mut screen, b"/usage", Duration::from_secs(2))?;
    terminal.write_all(b"\r")?;
    read_until(
        terminal,
        &mut screen,
        PANEL_FOOTER.as_bytes(),
        Duration::from_secs(7),
    )?;
    Ok(screen)
}

fn read_until(
    terminal: &mut File,
    screen: &mut Vec<u8>,
    marker: &[u8],
    budget: Duration,
) -> io::Result<()> {
    let deadline = Instant::now() + budget;
    let mut buf = [0; 8192];
    while screen.len() < MAX_CAPTURE {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut fd = libc::pollfd {
            fd: terminal.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        #[expect(unsafe_code, reason = "wait for the PTY with a bounded timeout")]
        // SAFETY: poll borrows exactly one initialized pollfd for the duration of the call.
        let ready = unsafe { libc::poll(&mut fd, 1, remaining.as_millis() as libc::c_int + 1) };
        if ready == -1 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if ready == 0 {
            break;
        }
        let limit = buf.len().min(MAX_CAPTURE - screen.len());
        let len = terminal.read(&mut buf[..limit])?;
        if len == 0 {
            break;
        }
        let start = screen.len().saturating_sub(marker.len() - 1);
        screen.extend_from_slice(&buf[..len]);
        if screen[start..]
            .windows(marker.len())
            .any(|item| item == marker)
        {
            return Ok(());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "Antigravity terminal panel did not finish",
    ))
}

fn pty() -> io::Result<(File, File)> {
    let mut master = -1;
    let mut slave = -1;
    let mut size = libc::winsize {
        ws_row: 60,
        ws_col: 140,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    #[expect(unsafe_code, reason = "open a PTY for the CLI usage panel")]
    // SAFETY: The out-pointers and size are valid. Null name and termios request defaults.
    let result = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    #[expect(unsafe_code, reason = "transfer the PTY descriptors to RAII owners")]
    // SAFETY: Both descriptors are fresh and have one owner each.
    let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    for file in [&master, &slave] {
        #[expect(
            unsafe_code,
            reason = "keep the PTY descriptors out of other subprocesses"
        )]
        // SAFETY: fcntl only changes inheritance on the descriptor borrowed from File.
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((master, slave))
}
