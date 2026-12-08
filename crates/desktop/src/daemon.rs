use std::{
    collections::VecDeque,
    env,
    ffi::{CStr, CString, c_char, c_void},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const PORT: u16 = 3774;
const IPV4_ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PORT);
const IPV6_ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), PORT);
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);
const MAX_HEALTH_RESPONSE: usize = 8 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const MONITOR_POLL_INTERVAL: Duration = Duration::from_millis(250);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(6);
const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(16);
const DEFAULT_MAX_RESTARTS: usize = 5;
const DEFAULT_CRASH_WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RestartPolicy {
    initial_backoff: Duration,
    max_backoff: Duration,
    max_restarts: usize,
    crash_window: Duration,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            max_restarts: DEFAULT_MAX_RESTARTS,
            crash_window: DEFAULT_CRASH_WINDOW,
        }
    }
}

#[derive(Debug)]
struct RestartTracker {
    policy: RestartPolicy,
    recent_crashes: VecDeque<Instant>,
}

impl RestartTracker {
    fn new(policy: RestartPolicy) -> Self {
        Self {
            policy,
            recent_crashes: VecDeque::new(),
        }
    }

    fn record_crash(&mut self, now: Instant) -> io::Result<Duration> {
        while self
            .recent_crashes
            .front()
            .is_some_and(|&at| now.saturating_duration_since(at) >= self.policy.crash_window)
        {
            self.recent_crashes.pop_front();
        }
        if self.recent_crashes.len() >= self.policy.max_restarts {
            return Err(io::Error::other(format!(
                "t3d crashed {} times within {:?}; stopping auto-restart",
                self.recent_crashes.len(),
                self.policy.crash_window
            )));
        }
        let attempt = u32::try_from(self.recent_crashes.len())
            .unwrap_or(u32::MAX)
            .min(31);
        let multiplier = 1_u32.checked_shl(attempt).unwrap_or(u32::MAX);
        let delay = self
            .policy
            .initial_backoff
            .saturating_mul(multiplier)
            .min(self.policy.max_backoff);
        self.recent_crashes.push_back(now);
        Ok(delay)
    }
}

struct ShutdownSignal {
    requested: Mutex<bool>,
    notify: Condvar,
}

impl ShutdownSignal {
    fn new() -> Self {
        Self {
            requested: Mutex::new(false),
            notify: Condvar::new(),
        }
    }

    fn request(&self) {
        let mut guard = self
            .requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = true;
        self.notify.notify_all();
    }

    fn is_requested(&self) -> bool {
        *self
            .requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_timeout(&self, duration: Duration) -> bool {
        let guard = self
            .requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *guard {
            return true;
        }
        if duration.is_zero() {
            return false;
        }
        let (guard, _) = self
            .notify
            .wait_timeout_while(guard, duration, |requested| !*requested)
            .unwrap_or_else(PoisonError::into_inner);
        *guard
    }
}

pub(super) fn ensure_running(check_ipv6: bool) -> io::Result<Option<SpawnedDaemon>> {
    if probe_localhost(check_ipv6, Instant::now() + PROBE_TIMEOUT)? {
        return Ok(None);
    }

    let mut child = spawn()?;
    let mut check = |deadline| probe_localhost(check_ipv6, deadline);
    match wait_until_healthy(&mut child, &mut check, STARTUP_TIMEOUT, POLL_INTERVAL, None) {
        Ok(true) => Ok(Some(SpawnedDaemon::supervise(child, check_ipv6))),
        Ok(false) => {
            reap_child(&mut child);
            Ok(None)
        }
        Err(err) => {
            reap_child(&mut child);
            Err(err)
        }
    }
}

fn wait_until_healthy<F>(
    child: &mut Child,
    health_check: &mut F,
    startup_timeout: Duration,
    poll_interval: Duration,
    shutdown: Option<&ShutdownSignal>,
) -> io::Result<bool>
where
    F: FnMut(Instant) -> io::Result<bool>,
{
    let deadline = Instant::now() + startup_timeout;
    while Instant::now() < deadline {
        if shutdown.is_some_and(ShutdownSignal::is_requested) {
            return Ok(false);
        }
        if health_check(deadline.min(Instant::now() + PROBE_TIMEOUT))? {
            // Another instance may have won the bind and our child may have exited.
            if child.try_wait()?.is_some() {
                return Ok(false);
            }
            return Ok(true);
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "t3d exited during startup ({status})"
            )));
        }
        let sleep_for = deadline
            .saturating_duration_since(Instant::now())
            .min(poll_interval);
        if let Some(signal) = shutdown {
            if signal.wait_timeout(sleep_for) {
                return Ok(false);
            }
        } else {
            thread::sleep(sleep_for);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "t3d did not become healthy within 5 seconds",
    ))
}

fn spawn() -> io::Result<Child> {
    let home = env::var_os("HOME").map(PathBuf::from);
    let config = home.as_ref().map(|path| path.join(".t3-rs/config.toml"));
    let sibling = env::current_exe()
        .ok()
        .map(|path| path.with_file_name("t3d"));
    let local = home.map(|path| path.join(".local/bin/t3d"));
    for executable in sibling.into_iter().chain(local) {
        match spawn_at(&executable, config.as_deref()) {
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) => {}
            result => return result,
        }
    }
    spawn_at(Path::new("t3d"), config.as_deref())
}

fn spawn_at(executable: &Path, config: Option<&Path>) -> io::Result<Child> {
    let mut command = Command::new(executable);
    command.arg("serve");
    if let Some(path) = config.filter(|path| path.is_file()) {
        command.arg("--config").arg(path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        let mut entries: Vec<PathBuf> = env::var_os("PATH")
            .map(|p| env::split_paths(&p).collect())
            .unwrap_or_default();
        let mut extras = Vec::new();
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            extras.push(home.join(".local/bin"));
        }
        extras.push(PathBuf::from("/opt/homebrew/bin"));
        extras.push(PathBuf::from("/usr/local/bin"));
        for dir in extras.into_iter().rev() {
            if !entries.contains(&dir) {
                entries.insert(0, dir);
            }
        }
        if let Ok(joined) = env::join_paths(entries) {
            command.env("PATH", joined);
        }
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

pub(super) struct SpawnedDaemon {
    shutdown: Arc<ShutdownSignal>,
    monitor: Option<JoinHandle<io::Result<()>>>,
}

impl SpawnedDaemon {
    fn supervise(child: Child, check_ipv6: bool) -> Self {
        Self::supervise_with(
            child,
            spawn,
            move |deadline| probe_localhost(check_ipv6, deadline),
            RestartPolicy::default(),
            STARTUP_TIMEOUT,
            MONITOR_POLL_INTERVAL,
        )
    }

    fn supervise_with<S, H>(
        child: Child,
        mut spawn_fn: S,
        mut health_check: H,
        policy: RestartPolicy,
        startup_timeout: Duration,
        poll_interval: Duration,
    ) -> Self
    where
        S: FnMut() -> io::Result<Child> + Send + 'static,
        H: FnMut(Instant) -> io::Result<bool> + Send + 'static,
    {
        let shutdown = Arc::new(ShutdownSignal::new());
        let signal = Arc::clone(&shutdown);
        let monitor = thread::spawn(move || {
            supervise_loop(
                child,
                &mut spawn_fn,
                &mut health_check,
                policy,
                startup_timeout,
                poll_interval,
                &signal,
            )
        });
        Self {
            shutdown,
            monitor: Some(monitor),
        }
    }

    #[cfg(test)]
    fn join_for_test(mut self) -> io::Result<()> {
        match self.monitor.take() {
            Some(handle) => handle
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("daemon monitor thread panicked"))),
            None => Ok(()),
        }
    }
}

fn supervise_loop<S, H>(
    initial: Child,
    spawn_fn: &mut S,
    health_check: &mut H,
    policy: RestartPolicy,
    startup_timeout: Duration,
    poll_interval: Duration,
    shutdown: &ShutdownSignal,
) -> io::Result<()>
where
    S: FnMut() -> io::Result<Child>,
    H: FnMut(Instant) -> io::Result<bool>,
{
    let mut current = Some(initial);
    let mut tracker = RestartTracker::new(policy);

    let result = loop {
        if shutdown.is_requested() {
            break Ok(());
        }
        if let Some(child) = current.as_mut() {
            match child.try_wait() {
                Ok(None) => {
                    if shutdown.wait_timeout(poll_interval) {
                        break Ok(());
                    }
                    continue;
                }
                Ok(Some(status)) => {
                    current = None;
                    if shutdown.is_requested() {
                        break Ok(());
                    }
                    eprintln!("T3 Code RS: t3d exited unexpectedly ({status})");
                }
                Err(err) => break Err(err),
            }
        }

        let backoff = match tracker.record_crash(Instant::now()) {
            Ok(delay) => delay,
            Err(err) => {
                eprintln!("T3 Code RS: {err}");
                break Err(err);
            }
        };
        if shutdown.wait_timeout(backoff) {
            break Ok(());
        }
        match spawn_fn() {
            Ok(mut new_child) => {
                match wait_until_healthy(
                    &mut new_child,
                    health_check,
                    startup_timeout,
                    poll_interval,
                    Some(shutdown),
                ) {
                    Ok(true) => current = Some(new_child),
                    Ok(false) => {
                        reap_child(&mut new_child);
                        break Ok(());
                    }
                    Err(err) => {
                        reap_child(&mut new_child);
                        eprintln!("T3 Code RS: restarted t3d failed health check: {err}");
                    }
                }
            }
            Err(err) => {
                eprintln!("T3 Code RS: failed to restart t3d: {err}");
            }
        }
    };

    if let Some(mut child) = current {
        reap_child(&mut child);
    }
    result
}

fn reap_child(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    // A child PID is not reused while the child is running or has yet to be reaped.
    // Signal the entire process group first so grandchildren are cleaned up too.
    let pid = child.id() as libc::pid_t;
    #[expect(
        unsafe_code,
        reason = "signal spawned daemon process group with SIGTERM for clean shutdown"
    )]
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    while let Some(remaining) = remaining_time(deadline) {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(remaining.min(POLL_INTERVAL));
    }
    #[expect(
        unsafe_code,
        reason = "force-terminate spawned daemon process group after shutdown timeout"
    )]
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for SpawnedDaemon {
    fn drop(&mut self) {
        self.shutdown.request();
        if let Some(handle) = self.monitor.take() {
            let _ = handle.join();
        }
    }
}

fn remaining_time(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    (!remaining.is_zero()).then_some(remaining)
}

fn probe_localhost(check_ipv6: bool, deadline: Instant) -> io::Result<bool> {
    probe_localhost_addrs(IPV4_ADDRESS, check_ipv6.then_some(IPV6_ADDRESS), deadline)
}

fn probe_localhost_addrs(
    ipv4: SocketAddr,
    ipv6: Option<SocketAddr>,
    deadline: Instant,
) -> io::Result<bool> {
    if probe(ipv4, deadline.saturating_duration_since(Instant::now()))? {
        return Ok(true);
    }
    // WebKit can use either loopback address for localhost.
    if let Some(ipv6) = ipv6 {
        return probe(ipv6, deadline.saturating_duration_since(Instant::now()));
    }
    Ok(false)
}

// A refused connection allows us to start a daemon. A response from an
// unverified listener must stop startup before the WebView is created.
fn probe(address: SocketAddr, timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    let budget = || remaining_time(deadline).ok_or(io::ErrorKind::TimedOut);
    let mut stream = match TcpStream::connect_timeout(&address, budget()?) {
        Ok(stream) => stream,
        Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => return Ok(false),
        Err(err) => return Err(err),
    };
    stream.set_read_timeout(Some(budget()?))?;
    stream.set_write_timeout(Some(budget()?))?;
    stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;

    let mut response = Vec::new();
    stream
        .take((MAX_HEALTH_RESPONSE + 1) as u64)
        .read_to_end(&mut response)?;
    if response.len() > MAX_HEALTH_RESPONSE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "localhost listener returned an oversized response",
        ));
    }
    if parse_health_response(&response) {
        return Ok(true);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "another process is already listening on localhost:3774",
    ))
}

fn parse_health_response(response: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(response) else {
        return false;
    };
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let Some(status) = head.lines().next() else {
        return false;
    };
    if !(status == "HTTP/1.1 200"
        || status.starts_with("HTTP/1.1 200 ")
        || status == "HTTP/1.0 200"
        || status.starts_with("HTTP/1.0 200 "))
    {
        return false;
    }
    let body = body.trim();
    !body.is_empty() && validate_health_json(body)
}

#[link(name = "JavaScriptCore", kind = "framework")]
unsafe extern "C" {
    fn JSGlobalContextCreate(global_object_class: *const c_void) -> *mut c_void;
    fn JSGlobalContextRelease(ctx: *mut c_void);
    fn JSStringCreateWithUTF8CString(string: *const c_char) -> *mut c_void;
    fn JSStringRelease(string: *mut c_void);
    fn JSValueMakeFromJSONString(ctx: *mut c_void, string: *mut c_void) -> *const c_void;
    fn JSValueIsObject(ctx: *mut c_void, value: *const c_void) -> bool;
    fn JSValueToObject(
        ctx: *mut c_void,
        value: *const c_void,
        exception: *mut *const c_void,
    ) -> *mut c_void;
    fn JSObjectGetProperty(
        ctx: *mut c_void,
        object: *mut c_void,
        property_name: *mut c_void,
        exception: *mut *const c_void,
    ) -> *const c_void;
    fn JSValueIsBoolean(ctx: *mut c_void, value: *const c_void) -> bool;
    fn JSValueToBoolean(ctx: *mut c_void, value: *const c_void) -> bool;
    fn JSValueIsString(ctx: *mut c_void, value: *const c_void) -> bool;
    fn JSValueToStringCopy(
        ctx: *mut c_void,
        value: *const c_void,
        exception: *mut *const c_void,
    ) -> *mut c_void;
    fn JSStringGetLength(string: *mut c_void) -> usize;
    fn JSStringGetMaximumUTF8CStringSize(string: *mut c_void) -> usize;
    fn JSStringGetUTF8CString(
        string: *mut c_void,
        buffer: *mut c_char,
        buffer_size: usize,
    ) -> usize;
}

// Parse and inspect /healthz in JavaScriptCore to avoid adding a JSON crate to desktop.
fn validate_health_json(body: &str) -> bool {
    let Ok(json_cstr) = CString::new(body) else {
        return false;
    };
    #[expect(
        unsafe_code,
        reason = "JavaScriptCore C API calls validate /healthz JSON payload"
    )]
    unsafe {
        let context = JSGlobalContextCreate(std::ptr::null());
        if context.is_null() {
            return false;
        }
        let json_str = JSStringCreateWithUTF8CString(json_cstr.as_ptr());
        if json_str.is_null() {
            JSGlobalContextRelease(context);
            return false;
        }
        let value = JSValueMakeFromJSONString(context, json_str);
        JSStringRelease(json_str);

        let valid = if !value.is_null() && JSValueIsObject(context, value) {
            let object = JSValueToObject(context, value, std::ptr::null_mut());
            let mut valid = !object.is_null();
            if valid {
                let key = JSStringCreateWithUTF8CString(c"ok".as_ptr());
                let prop = JSObjectGetProperty(context, object, key, std::ptr::null_mut());
                JSStringRelease(key);
                valid = !prop.is_null()
                    && JSValueIsBoolean(context, prop)
                    && JSValueToBoolean(context, prop);
            }
            if valid {
                let key = JSStringCreateWithUTF8CString(c"version".as_ptr());
                let prop = JSObjectGetProperty(context, object, key, std::ptr::null_mut());
                JSStringRelease(key);
                if prop.is_null() || !JSValueIsString(context, prop) {
                    valid = false;
                } else {
                    let s = JSValueToStringCopy(context, prop, std::ptr::null_mut());
                    if s.is_null() || JSStringGetLength(s) == 0 {
                        valid = false;
                    } else {
                        let max = JSStringGetMaximumUTF8CStringSize(s);
                        let mut buf = vec![0u8; max];
                        JSStringGetUTF8CString(s, buf.as_mut_ptr().cast(), max);
                        valid = CStr::from_bytes_until_nul(&buf)
                            .ok()
                            .and_then(|c| c.to_str().ok())
                            .is_some_and(|v| !v.trim().is_empty());
                    }
                    if !s.is_null() {
                        JSStringRelease(s);
                    }
                }
            }
            if valid {
                let key = JSStringCreateWithUTF8CString(c"telemetry_enabled".as_ptr());
                let prop = JSObjectGetProperty(context, object, key, std::ptr::null_mut());
                JSStringRelease(key);
                valid = !prop.is_null()
                    && JSValueIsBoolean(context, prop)
                    && !JSValueToBoolean(context, prop);
            }
            valid
        } else {
            false
        };
        JSGlobalContextRelease(context);
        valid
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        os::unix::process::CommandExt,
        sync::atomic::{AtomicI32, AtomicUsize, Ordering},
    };

    use super::*;

    fn spawn_sleep_group() -> io::Result<Child> {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn()
    }

    fn spawn_crashing_child() -> io::Result<Child> {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "exit 1"])
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn()
    }

    #[test]
    fn health_probe_requires_t3d_health_json() {
        let valid = r#"{"ok":true,"version":"0.1.0","telemetry_enabled":false}"#;
        for (status_line, body, healthy) in [
            ("HTTP/1.1 200 OK", "", false),
            ("HTTP/1.1 200 OK", "Hello", false),
            (
                "HTTP/1.1 200 OK",
                r#"{"ok":true,"version":"0.1.0","telemetry_enabled":false,}"#,
                false,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"ok":true,"version":"0.1.0","telemetry_enabled":false} garbage"#,
                false,
            ),
            ("HTTP/1.1 200 OK", r#"{"ok":true}"#, false),
            (
                "HTTP/1.1 200 OK",
                r#"{"__proto__":{"ok":true,"version":"0.1.0","telemetry_enabled":false}}"#,
                false,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"ok":true,"version":1,"telemetry_enabled":false}"#,
                false,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"ok":true,"version":"0.1.0","telemetry_enabled":true}"#,
                false,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"ok":1,"version":"0.1.0","telemetry_enabled":0}"#,
                false,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"ok":false,"version":"0.1.0","telemetry_enabled":false}"#,
                false,
            ),
            ("HTTP/1.1 200 OK", valid, true),
            (
                "HTTP/1.1 200 OK",
                r#"{ "telemetry_enabled": false, "version": "0.1.\u0030", "ok": true }"#,
                true,
            ),
            ("HTTP/1.0 200 OK", valid, true),
            ("HTTP/1.1 503 Unavailable", valid, false),
            ("HTTP/1.1 2000 Invalid", valid, false),
            ("not HTTP 200", valid, false),
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = BufReader::new(&stream);
                let mut line = String::new();
                request.read_line(&mut line).unwrap();
                assert_eq!(line, "GET /healthz HTTP/1.1\r\n");
                while line != "\r\n" && !line.is_empty() {
                    line.clear();
                    request.read_line(&mut line).unwrap();
                }
                let _ = write!(
                    stream,
                    "{status_line}\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
            let result = probe(address, PROBE_TIMEOUT);
            if healthy {
                assert!(
                    matches!(result, Ok(true)),
                    "{status_line} {body}: {result:?}"
                );
            } else {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
            }
            server.join().unwrap();
        }
    }

    #[test]
    fn restart_tracker_applies_exponential_backoff_and_enforces_limit() -> io::Result<()> {
        let policy = RestartPolicy {
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(350),
            max_restarts: 3,
            crash_window: Duration::from_secs(10),
        };
        let mut tracker = RestartTracker::new(policy);
        let t0 = Instant::now();

        assert_eq!(tracker.record_crash(t0)?, Duration::from_millis(100));
        assert_eq!(
            tracker.record_crash(t0 + Duration::from_secs(1))?,
            Duration::from_millis(200)
        );
        assert_eq!(
            tracker.record_crash(t0 + Duration::from_secs(2))?,
            Duration::from_millis(350)
        );
        // Fourth crash within the 10s window exceeds max_restarts.
        assert!(tracker.record_crash(t0 + Duration::from_secs(3)).is_err());

        // Once the window has elapsed, old crashes expire and backoff resets.
        assert_eq!(
            tracker.record_crash(t0 + Duration::from_secs(20))?,
            Duration::from_millis(100)
        );
        Ok(())
    }

    #[test]
    fn supervisor_auto_recovers_after_unexpected_exit() -> io::Result<()> {
        let initial = spawn_crashing_child()?;
        let restarts = Arc::new(AtomicUsize::new(0));
        let restarted_pid = Arc::new(AtomicI32::new(0));
        let restarts_clone = Arc::clone(&restarts);
        let pid_clone = Arc::clone(&restarted_pid);

        let policy = RestartPolicy {
            initial_backoff: Duration::from_millis(20),
            max_backoff: Duration::from_millis(80),
            max_restarts: 3,
            crash_window: Duration::from_secs(10),
        };
        let daemon = SpawnedDaemon::supervise_with(
            initial,
            move || {
                restarts_clone.fetch_add(1, Ordering::SeqCst);
                let child = spawn_sleep_group()?;
                pid_clone.store(child.id() as libc::pid_t, Ordering::SeqCst);
                Ok(child)
            },
            |_| Ok(true),
            policy,
            Duration::from_secs(2),
            Duration::from_millis(15),
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while restarted_pid.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(15));
        }
        let pid = restarted_pid.load(Ordering::SeqCst);
        assert!(pid > 0, "expected daemon to restart after crash");
        assert_eq!(restarts.load(Ordering::SeqCst), 1);

        drop(daemon);
        #[expect(
            unsafe_code,
            reason = "check whether restarted daemon process was reaped after drop"
        )]
        let alive = unsafe { libc::kill(pid, 0) };
        assert_eq!(alive, -1);
        assert_eq!(restarts.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn supervisor_stops_with_error_when_crash_limit_reached() -> io::Result<()> {
        let initial = spawn_crashing_child()?;
        let restarts = Arc::new(AtomicUsize::new(0));
        let restarts_clone = Arc::clone(&restarts);

        let policy = RestartPolicy {
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(40),
            max_restarts: 2,
            crash_window: Duration::from_secs(10),
        };
        let daemon = SpawnedDaemon::supervise_with(
            initial,
            move || {
                restarts_clone.fetch_add(1, Ordering::SeqCst);
                spawn_crashing_child()
            },
            |_| Ok(true),
            policy,
            Duration::from_secs(2),
            Duration::from_millis(10),
        );

        let result = daemon.join_for_test();
        assert!(result.is_err(), "expected error once max_restarts reached");
        assert_eq!(restarts.load(Ordering::SeqCst), 2);
        Ok(())
    }

    #[test]
    fn spawned_daemon_drop_reaps_child_process_without_restarting() -> io::Result<()> {
        let child = spawn_sleep_group()?;
        let pid = child.id() as libc::pid_t;
        let restarts = Arc::new(AtomicUsize::new(0));
        let restarts_clone = Arc::clone(&restarts);

        let daemon = SpawnedDaemon::supervise_with(
            child,
            move || {
                restarts_clone.fetch_add(1, Ordering::SeqCst);
                spawn_sleep_group()
            },
            |_| Ok(true),
            RestartPolicy::default(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        );

        let started = Instant::now();
        drop(daemon);
        assert!(started.elapsed() < Duration::from_secs(3));
        #[expect(
            unsafe_code,
            reason = "verify child process no longer exists after daemon drop"
        )]
        let alive = unsafe { libc::kill(pid, 0) };
        assert_eq!(alive, -1);
        assert_eq!(
            restarts.load(Ordering::SeqCst),
            0,
            "normal drop must not trigger auto-restart"
        );
        Ok(())
    }

    #[test]
    fn probe_localhost_returns_true_without_probing_second_addr_when_first_succeeds() {
        let valid = r#"{"ok":true,"version":"0.1.0","telemetry_enabled":false}"#;
        let primary = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let primary_addr = primary.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = primary.accept().unwrap();
            let mut request = BufReader::new(&stream);
            let mut line = String::new();
            request.read_line(&mut line).unwrap();
            while line != "\r\n" && !line.is_empty() {
                line.clear();
                request.read_line(&mut line).unwrap();
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{valid}",
                valid.len()
            );
        });

        let secondary = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let secondary_addr = secondary.local_addr().unwrap();
        let secondary_probed = Arc::new(AtomicUsize::new(0));
        let secondary_probed_clone = Arc::clone(&secondary_probed);
        let _secondary_guard = thread::spawn(move || {
            if let Ok((mut stream, _)) = secondary.accept() {
                secondary_probed_clone.fetch_add(1, Ordering::SeqCst);
                let _ = write!(
                    stream,
                    "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n"
                );
            }
        });

        let result = probe_localhost_addrs(
            primary_addr,
            Some(secondary_addr),
            Instant::now() + Duration::from_secs(2),
        );
        assert!(matches!(result, Ok(true)), "got: {result:?}");
        assert_eq!(secondary_probed.load(Ordering::SeqCst), 0);
        server.join().unwrap();
    }
}
