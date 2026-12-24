use std::env;
use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{self, Command};
use std::sync::mpsc;
use std::thread;

use serde_json::Value;
use signal_hook::{consts::SIGUSR1, iterator::Signals};
use zbus::blocking::{Connection, MessageIterator, fdo::DBusProxy};

const USAGE: &str = "\
Rotate the screen in mango from the accelerometer orientation

Usage: iio-mango [--monitor <name>] [--transform <normal> <left-up> <bottom-up> <right-up>]

  --monitor    Monitor to rotate, by default the built-in panel
  --transform  Transform for each sensor orientation, by default: normal 90 180 270
               One of normal, 90, 180, 270, flipped, flipped-90, flipped-180, flipped-270,
               or keep to leave the screen as it is

Send SIGUSR1 to lock or unlock the rotation: pkill -USR1 iio-mango";

const TRANSFORMS: [&str; 9] = [
    "normal",
    "90",
    "180",
    "270",
    "flipped",
    "flipped-90",
    "flipped-180",
    "flipped-270",
    "keep",
];

#[zbus::proxy(
    default_service = "net.hadess.SensorProxy",
    interface = "net.hadess.SensorProxy",
    default_path = "/net/hadess/SensorProxy",
    gen_async = false
)]
trait SensorProxy {
    fn claim_accelerometer(&self) -> zbus::Result<()>;

    #[zbus(property(emits_changed_signal = "false"))]
    fn has_accelerometer(&self) -> zbus::Result<bool>;

    #[zbus(property(emits_changed_signal = "false"))]
    fn accelerometer_orientation(&self) -> zbus::Result<String>;
}

#[derive(Debug, PartialEq)]
struct Args {
    monitor: Option<String>,
    transform: [String; 4],
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        monitor: None,
        transform: ["normal", "90", "180", "270"].map(String::from),
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--monitor" => {
                parsed.monitor = Some(args.next().ok_or("--monitor needs a name")?);
            }
            "--transform" => {
                for transform in &mut parsed.transform {
                    *transform = args.next().ok_or("--transform needs 4 values")?;
                    if !TRANSFORMS.contains(&transform.as_str()) {
                        return Err(format!("unknown transform: {transform}"));
                    }
                }
            }
            _ => return Err(format!("unknown argument: {arg}")),
        }
    }
    Ok(parsed)
}

/// built in panel or the first monitor if there is none
fn default_monitor(event: &Value) -> Option<String> {
    let names = || {
        event["monitors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|monitor| monitor["name"].as_str())
    };
    names()
        .find(|name| {
            ["eDP", "DSI", "LVDS"]
                .iter()
                .any(|kind| name.starts_with(kind))
        })
        .or_else(|| names().next())
        .map(String::from)
}

enum Event {
    SensorStarted,
    SensorChanged,
    ToggleLock,
}

/// accelerometer orientation
fn claim(sensor: &SensorProxyProxy) -> zbus::Result<String> {
    sensor.claim_accelerometer()?;
    sensor.accelerometer_orientation()
}

fn rotate(monitor: &str, transform: &str) -> Result<(), Box<dyn Error>> {
    let status = Command::new("wlr-randr")
        .args(["--output", monitor, "--transform", transform])
        .status()
        .map_err(|why| format!("could not run wlr-randr: {why}"))?;
    if !status.success() {
        return Err(format!("wlr-randr failed: {status}").into());
    }
    Ok(())
}

fn notify(message: &'static str) {
    thread::spawn(move || {
        let status = Command::new("notify-send")
            .args(["-t", "1200", "-a", "iio-mango"])
            .args(["-h", "string:x-canonical-private-synchronous:rotation"])
            .arg(message)
            .status();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => eprintln!("notify-send failed: {status}"),
            Err(why) => eprintln!("Could not run notify-send: {why}"),
        }
    });
}

fn main() -> Result<(), Box<dyn Error>> {
    if env::args()
        .skip(1)
        .any(|arg| arg == "--help" || arg == "-h")
    {
        println!("{USAGE}");
        return Ok(());
    }
    let args = parse_args(env::args().skip(1)).unwrap_or_else(|why| {
        eprintln!("{why}\n\n{USAGE}");
        process::exit(2);
    });

    // registered first, since an unhandled SIGUSR1 would stop the daemon
    let mut signals = Signals::new([SIGUSR1])?;

    let path = env::var_os("MANGO_INSTANCE_SIGNATURE")
        .ok_or("MANGO_INSTANCE_SIGNATURE is not set, is mango running?")?;
    let mut socket = UnixStream::connect(path)?;
    socket.write_all(b"watch all-monitors\n")?;
    let mut events = BufReader::new(socket).split(b'\n');
    let event = events.next().ok_or("mango closed the connection")??;
    let monitor = match args.monitor {
        Some(monitor) => monitor,
        None => default_monitor(&serde_json::from_slice(&event)?).ok_or("mango has no monitors")?,
    };

    thread::spawn(move || {
        events.take_while(Result::is_ok).for_each(drop);
        process::exit(0);
    });

    let conn = Connection::system()?;
    let messages = MessageIterator::from(&conn);
    let bus = DBusProxy::new(&conn)?;
    for rule in [
        "type='signal',path='/net/hadess/SensorProxy',member='PropertiesChanged'",
        "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='net.hadess.SensorProxy'",
    ] {
        bus.add_match_rule(rule.try_into()?)?;
    }

    let sensor = SensorProxyProxy::new(&conn)?;
    if !sensor
        .has_accelerometer()
        .map_err(|why| format!("could not reach iio-sensor-proxy, is it running? {why}"))?
    {
        return Err("no accelerometer found".into());
    }

    let (sender, events) = mpsc::channel();
    sender.send(Event::SensorStarted)?;
    let toggles = sender.clone();
    thread::spawn(move || {
        for _ in signals.forever() {
            let _ = toggles.send(Event::ToggleLock);
        }
    });
    thread::spawn(move || {
        for message in messages.map_while(Result::ok) {
            let event = match message.header().member().map(|member| member.as_str()) {
                Some("PropertiesChanged") => Event::SensorChanged,
                // the claim is lost when iio-sensor-proxy restarts
                Some("NameOwnerChanged") => {
                    match message.body().deserialize::<(String, String, String)>() {
                        Ok((_, _, owner)) if !owner.is_empty() => Event::SensorStarted,
                        _ => continue,
                    }
                }
                _ => continue,
            };
            let _ = sender.send(event);
        }
        eprintln!("The system bus closed the connection");
        process::exit(1);
    });

    let mut locked = false;
    let mut last = None;
    for event in events {
        let orientation = match event {
            Event::SensorStarted => claim(&sensor),
            Event::SensorChanged => sensor.accelerometer_orientation(),
            Event::ToggleLock => {
                locked = !locked;
                let message = if locked {
                    "Rotation locked"
                } else {
                    "Rotation unlocked"
                };
                println!("{message}");
                notify(message);
                // the screen may have been rotated by hand while locked
                last = None;
                sensor.accelerometer_orientation()
            }
        };
        if locked {
            continue;
        }
        let orientation = match orientation {
            Ok(orientation) => orientation,
            Err(why) => {
                eprintln!("Failed to read the orientation: {why}");
                continue;
            }
        };
        let transform = match orientation.as_str() {
            "normal" => &args.transform[0],
            "left-up" => &args.transform[1],
            "bottom-up" => &args.transform[2],
            "right-up" => &args.transform[3],
            // undefined, there is no reading yet
            _ => continue,
        };
        // the sensor also signals tilt changes
        if transform == "keep" || last == Some(transform) {
            continue;
        }
        match rotate(&monitor, transform) {
            Ok(()) => {
                println!("Rotated {monitor} to {transform}");
                last = Some(transform);
            }
            Err(why) => eprintln!("Failed to rotate {monitor} to {transform}: {why}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(args: &str) -> Result<Args, String> {
        parse_args(args.split_whitespace().map(String::from))
    }

    #[test]
    fn defaults_match_the_sensor_orientation() {
        let args = parse("").unwrap();
        assert_eq!(args.monitor, None);
        assert_eq!(args.transform, ["normal", "90", "180", "270"]);
    }

    #[test]
    fn reads_monitor_and_transform() {
        let args = parse("--transform normal keep flipped-90 keep --monitor DSI-1").unwrap();
        assert_eq!(args.monitor.as_deref(), Some("DSI-1"));
        assert_eq!(args.transform, ["normal", "keep", "flipped-90", "keep"]);
    }

    #[test]
    fn rejects_bad_arguments() {
        for args in [
            "--monitor",
            "--transform 90 180",
            "--transform 90 180 270 45",
            "--unknown",
        ] {
            let error = parse(args).unwrap_err();
            assert_ne!(error, "unimplemented", "{args}");
        }
    }

    #[test]
    fn prefers_the_built_in_panel() {
        let monitors = |names: &[&str]| {
            let monitors: Vec<_> = names.iter().map(|name| json!({ "name": name })).collect();
            json!({ "monitors": monitors })
        };

        let pick = |names| default_monitor(&monitors(names));
        assert_eq!(pick(&["HDMI-A-1", "eDP-1"]).as_deref(), Some("eDP-1"));
        assert_eq!(pick(&["DP-1", "DSI-1"]).as_deref(), Some("DSI-1"));
        assert_eq!(pick(&["DP-1", "DP-2"]).as_deref(), Some("DP-1"));
        assert_eq!(pick(&[]), None);
    }
}
