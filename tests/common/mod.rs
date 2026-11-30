//! Private instances for tests: a runtime directory, a D-Bus daemon on its
//! own address, PipeWire and WirePlumber in that directory, and child
//! processes that are always stopped.
//!
//! Nothing here touches the user's session: every service listens inside
//! the test's directory and every child gets `XDG_RUNTIME_DIR`,
//! `PIPEWIRE_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS` pointing there. The
//! D-Bus daemon has no service directories, so it activates nothing.

#![allow(dead_code)]

pub mod animate;
pub mod frontend;
pub mod limen;
pub mod lock;
pub mod logind;
pub mod portal;

use std::{
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

/// A directory removed when dropped.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(name: &str) -> Self {
        let path = PathBuf::from(format!(
            "/tmp/victi-portal-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// `run/`, the private `XDG_RUNTIME_DIR`, made if it is not there.
    pub fn run(&self) -> PathBuf {
        let run = self.0.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        run
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A child process stopped (SIGTERM, then SIGKILL) when dropped.
pub struct Process {
    pub name: String,
    child: Child,
}

impl Process {
    pub fn spawn(name: &str, command: &mut Command) -> Self {
        let child = command
            .spawn()
            .unwrap_or_else(|e| panic!("starting {name}: {e}"));
        Self {
            name: name.to_string(),
            child,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Ends it at once (SIGKILL), as a crash or the soak does.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn stop(&mut self) {
        if !self.running() {
            return;
        }
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if !self.running() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A private session bus.
pub struct Bus {
    pub address: String,
    _process: Process,
}

impl Bus {
    pub fn start(dir: &Path) -> Self {
        let socket = dir.join("bus");
        let config = dir.join("bus.conf");
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                socket.display()
            ),
        )
        .unwrap();
        let mut process = Process::spawn(
            "dbus-daemon",
            Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--nopidfile", "--print-address=1"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped()),
        );
        let stdout = process.child.stdout.take().unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let address = line.trim().to_string();
        assert!(address.starts_with("unix:"), "dbus-daemon said {line:?}");
        Self {
            address,
            _process: process,
        }
    }
}

/// The environment every child of a test gets.
pub fn private_env(command: &mut Command, dir: &Path, bus: &str) {
    command
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("PIPEWIRE_RUNTIME_DIR", dir.join("run"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        // logind's LockedHint is looked for on the private bus, never on
        // the system's.
        .env("VICTI_PORTAL_LOGIND_BUS", bus)
        // The session is the one the fake logind's `auto` names, whatever
        // session the test runs in.
        .env_remove("XDG_SESSION_ID")
        // No indicator command unless a test asks for one.
        .env("VICTI_PORTAL_INDICATOR", "")
        .env("GIO_USE_VFS", "local")
        .env("GVFS_DISABLE_FUSE", "1")
        .env("GVFS_REMOTE_VOLUME_MONITOR_IGNORE", "1")
        .env("GSETTINGS_BACKEND", "memory")
        .env_remove("PIPEWIRE_REMOTE")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY");
}

/// Waits until `done` holds or `timeout` passes.
pub fn wait_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A private PipeWire daemon and WirePlumber with every device monitor
/// off, so that neither opens hardware.
pub struct PipeWireDaemons {
    pub pipewire: Process,
    pub wireplumber: Process,
}

impl PipeWireDaemons {
    pub fn start(dir: &Path, bus: &str) -> Self {
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        let wp_conf = dir.join("config/wireplumber/wireplumber.conf.d");
        std::fs::create_dir_all(&wp_conf).unwrap();
        std::fs::write(
            wp_conf.join("90-private.conf"),
            "wireplumber.profiles = {
  main = {
    monitor.alsa = disabled
    monitor.alsa-midi = disabled
    monitor.bluez = disabled
    monitor.bluez-midi = disabled
    monitor.v4l2 = disabled
    monitor.libcamera = disabled
    support.logind = disabled
    support.reserve-device = disabled
  }
}
",
        )
        .unwrap();
        let log = |name: &str| std::fs::File::create(dir.join(format!("{name}.log"))).unwrap();
        let mut command = Command::new("pipewire");
        private_env(&mut command, dir, bus);
        command
            .stdin(Stdio::null())
            .stdout(log("pipewire"))
            .stderr(log("pipewire-err"));
        let pipewire = Process::spawn("pipewire", &mut command);
        let socket = run.join("pipewire-0");
        wait_for("the PipeWire socket", Duration::from_secs(10), || {
            socket.exists()
        });
        let mut command = Command::new("wireplumber");
        private_env(&mut command, dir, bus);
        command
            .stdin(Stdio::null())
            .stdout(log("wireplumber"))
            .stderr(log("wireplumber-err"));
        let wireplumber = Process::spawn("wireplumber", &mut command);
        wait_for("WirePlumber to connect", Duration::from_secs(15), || {
            let mut dump = Command::new("pw-dump");
            private_env(&mut dump, dir, bus);
            dump.stderr(Stdio::null())
                .output()
                .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("\"WirePlumber\""))
        });
        // Its policy scripts load after it connects.
        std::thread::sleep(Duration::from_millis(500));
        Self {
            pipewire,
            wireplumber,
        }
    }
}

/// Points this process's own PipeWire and Wayland clients at the private
/// instances. Tests that use it run in their own test binary.
pub fn use_private_env_in_process(dir: &Path, bus: &str) {
    // SAFETY: called before any thread that reads the environment starts.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", dir.join("run"));
        std::env::set_var("PIPEWIRE_RUNTIME_DIR", dir.join("run"));
        std::env::remove_var("PIPEWIRE_REMOTE");
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", bus);
        std::env::set_var("GIO_USE_VFS", "local");
        std::env::set_var("GVFS_DISABLE_FUSE", "1");
    }
}
