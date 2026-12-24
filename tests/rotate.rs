//! Runs the daemon against a private D-Bus with a fake iio-sensor-proxy, a fake mango socket and
//! `wlr-randr` and `notify-send` scripts that only log their arguments.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, connection};

const PATH: &str = "/net/hadess/SensorProxy";

struct FakeSensor {
    present: bool,
    claimed: bool,
    orientation: String,
}

#[zbus::interface(name = "net.hadess.SensorProxy")]
impl FakeSensor {
    fn claim_accelerometer(&mut self) {
        self.claimed = true;
    }

    #[zbus(property)]
    fn has_accelerometer(&self) -> bool {
        self.present
    }

    #[zbus(property)]
    fn accelerometer_orientation(&self) -> String {
        self.orientation.clone()
    }
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if let Some(value) = check() {
            return value;
        }
        sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

struct Setup {
    dir: PathBuf,
    address: String,
    bus: Child,
    mango: UnixListener,
    daemon: Option<Child>,
}

impl Setup {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("iio-mango-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        for (name, log) in [("wlr-randr", "log"), ("notify-send", "notifications")] {
            let script = dir.join(name);
            let log = dir.join(log);
            fs::write(&log, "").unwrap();
            fs::write(
                &script,
                format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()),
            )
            .unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let address = format!("unix:path={}", dir.join("bus").display());
        // not --session, its config file is missing in the Nix sandbox
        let config = dir.join("bus.conf");
        fs::write(
            &config,
            format!(
                r#"<busconfig>
  <listen>{address}</listen>
  <policy context="default">
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow own="*"/>
  </policy>
</busconfig>"#
            ),
        )
        .unwrap();
        let mut bus = Command::new("dbus-daemon")
            .args(["--nofork", "--print-address", "--config-file"])
            .arg(&config)
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is needed for this test");
        // the address is printed once the bus is listening
        let mut line = String::new();
        BufReader::new(bus.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();

        let mango = UnixListener::bind(dir.join("mango.sock")).unwrap();
        Self {
            dir,
            address,
            bus,
            mango,
            daemon: None,
        }
    }

    fn sensor(&self, present: bool, orientation: &str) -> Connection {
        let sensor = FakeSensor {
            present,
            claimed: false,
            orientation: orientation.into(),
        };
        connection::Builder::address(self.address.as_str())
            .unwrap()
            .serve_at(PATH, sensor)
            .unwrap()
            .name("net.hadess.SensorProxy")
            .unwrap()
            .build()
            .unwrap()
    }

    fn start(&mut self, args: &[&str]) {
        let path = format!("{}:{}", self.dir.display(), std::env::var("PATH").unwrap());
        let daemon = Command::new(env!("CARGO_BIN_EXE_iio-mango"))
            .args(args)
            .env("PATH", path)
            .env("DBUS_SYSTEM_BUS_ADDRESS", &self.address)
            .env("MANGO_INSTANCE_SIGNATURE", self.dir.join("mango.sock"))
            .stdout(fs::File::create(self.dir.join("stdout")).unwrap())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        self.daemon = Some(daemon);
    }

    /// Answer the daemon's monitor query like mango does. Dropping the stream means mango exited.
    fn accept_mango(&self) -> UnixStream {
        self.mango.set_nonblocking(true).unwrap();
        let (mut stream, _) = wait_for("the daemon to connect to mango", || {
            self.mango.accept().ok()
        });
        stream.set_nonblocking(false).unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        assert_eq!(request, "watch all-monitors\n");
        stream
            .write_all(b"{\"monitors\":[{\"name\":\"HDMI-A-1\"},{\"name\":\"eDP-1\"}]}\n")
            .unwrap();
        stream
    }

    fn wait_for_log(&self, expected: &[&str]) {
        let mut log = String::new();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            log = fs::read_to_string(self.dir.join("log")).unwrap();
            if log.lines().count() >= expected.len() {
                break;
            }
            sleep(Duration::from_millis(10));
        }
        assert_eq!(log.lines().collect::<Vec<_>>(), expected);
    }

    /// Toggle the rotation lock and wait until the daemon reports it
    fn toggle_lock(&self, expected: &str) {
        let count = || {
            let stdout = fs::read_to_string(self.dir.join("stdout")).unwrap();
            stdout.lines().filter(|line| *line == expected).count()
        };
        let before = count();
        let pid = self.daemon.as_ref().unwrap().id().to_string();
        let status = Command::new("kill").args(["-USR1", &pid]).status().unwrap();
        assert!(status.success());
        wait_for(expected, || (count() > before).then_some(()));
    }

    fn wait_for_exit(&mut self) -> (ExitStatus, String) {
        let daemon = self.daemon.as_mut().unwrap();
        let status = wait_for("the daemon to exit", || daemon.try_wait().unwrap());
        let mut stderr = String::new();
        daemon
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (status, stderr)
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        for child in self.daemon.iter_mut().chain([&mut self.bus]) {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Turn the device. Like the real service, only a client that claimed the sensor hears about it.
fn turn(sensor: &Connection, orientation: &str) {
    let iface = sensor
        .object_server()
        .interface::<_, FakeSensor>(PATH)
        .unwrap();
    wait_for("the sensor to be claimed", || {
        iface.get().claimed.then_some(())
    });
    iface.get_mut().orientation = orientation.into();
    zbus::block_on(
        iface
            .get()
            .accelerometer_orientation_changed(iface.signal_emitter()),
    )
    .unwrap();
}

#[test]
fn rotates_the_built_in_panel_with_the_sensor() {
    let mut setup = Setup::new("rotates");
    let sensor = setup.sensor(true, "normal");
    setup.start(&[]);
    let _mango = setup.accept_mango();

    setup.wait_for_log(&["--output eDP-1 --transform normal"]);
    turn(&sensor, "left-up");
    setup.wait_for_log(&[
        "--output eDP-1 --transform normal",
        "--output eDP-1 --transform 90",
    ]);
}

#[test]
fn leaves_the_screen_alone_when_undefined_or_kept() {
    let mut setup = Setup::new("keeps");
    let sensor = setup.sensor(true, "undefined");
    setup.start(&[
        "--monitor",
        "DSI-1",
        "--transform",
        "normal",
        "keep",
        "180",
        "keep",
    ]);
    let _mango = setup.accept_mango();

    turn(&sensor, "left-up");
    turn(&sensor, "undefined");
    turn(&sensor, "bottom-up");
    setup.wait_for_log(&["--output DSI-1 --transform 180"]);
}

#[test]
fn claims_the_sensor_again_after_the_service_restarts() {
    let mut setup = Setup::new("restart");
    let sensor = setup.sensor(true, "normal");
    setup.start(&[]);
    let _mango = setup.accept_mango();
    setup.wait_for_log(&["--output eDP-1 --transform normal"]);

    sensor.close().unwrap();
    let sensor = setup.sensor(true, "normal");
    turn(&sensor, "right-up");
    setup.wait_for_log(&[
        "--output eDP-1 --transform normal",
        "--output eDP-1 --transform 270",
    ]);
}

#[test]
fn holds_the_rotation_while_locked() {
    let mut setup = Setup::new("lock");
    let sensor = setup.sensor(true, "normal");
    setup.start(&[]);
    let _mango = setup.accept_mango();
    setup.wait_for_log(&["--output eDP-1 --transform normal"]);

    setup.toggle_lock("Rotation locked");
    turn(&sensor, "left-up");
    // leave time for a wrong rotation to show up
    sleep(Duration::from_millis(200));
    setup.wait_for_log(&["--output eDP-1 --transform normal"]);

    // unlocking catches up with the sensor
    setup.toggle_lock("Rotation unlocked");
    setup.wait_for_log(&[
        "--output eDP-1 --transform normal",
        "--output eDP-1 --transform 90",
    ]);
}

#[test]
fn shows_a_notification_when_toggling_the_lock() {
    let mut setup = Setup::new("notify");
    let _sensor = setup.sensor(true, "normal");
    setup.start(&[]);
    let _mango = setup.accept_mango();
    setup.wait_for_log(&["--output eDP-1 --transform normal"]);

    for state in ["Rotation locked", "Rotation unlocked"] {
        setup.toggle_lock(state);
        wait_for("the notification", || {
            let log = fs::read_to_string(setup.dir.join("notifications")).unwrap();
            log.lines().last()?.ends_with(state).then_some(())
        });
    }
}

#[test]
fn unlocking_undoes_a_manual_rotation() {
    let mut setup = Setup::new("manual");
    let _sensor = setup.sensor(true, "normal");
    setup.start(&[]);
    let _mango = setup.accept_mango();
    setup.wait_for_log(&["--output eDP-1 --transform normal"]);

    setup.toggle_lock("Rotation locked");
    setup.toggle_lock("Rotation unlocked");
    setup.wait_for_log(&["--output eDP-1 --transform normal"; 2]);
}

#[test]
fn exits_with_mango() {
    let mut setup = Setup::new("exits");
    let _sensor = setup.sensor(true, "normal");
    setup.start(&[]);
    let mango = setup.accept_mango();
    setup.wait_for_log(&["--output eDP-1 --transform normal"]);

    drop(mango);
    let (status, _) = setup.wait_for_exit();
    assert!(status.success());
}

#[test]
fn fails_without_an_accelerometer() {
    let mut setup = Setup::new("missing");
    let _sensor = setup.sensor(false, "undefined");
    setup.start(&[]);
    let _mango = setup.accept_mango();

    let (status, stderr) = setup.wait_for_exit();
    assert!(!status.success());
    assert!(stderr.contains("no accelerometer"), "{stderr}");
}
