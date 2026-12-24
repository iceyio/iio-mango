# iio-mango

A simple daemon to rotate the screen in [mango](https://github.com/mangowm/mango) when the device is turned,
using the accelerometer orientation from [iio-sensor-proxy](https://gitlab.freedesktop.org/hadess/iio-sensor-proxy).

## Installation

Install `iio-sensor-proxy` and `wlr-randr` first:

- **Arch Linux**: `sudo pacman -S iio-sensor-proxy wlr-randr`
- **Fedora**: `sudo dnf install iio-sensor-proxy wlr-randr`
- **Debian/Ubuntu**: `sudo apt install iio-sensor-proxy wlr-randr`
- **NixOS**: set `hardware.sensor.iio.enable = true;` and add `pkgs.wlr-randr` to `environment.systemPackages`
- **Other distributions**: [iio-sensor-proxy](https://gitlab.freedesktop.org/hadess/iio-sensor-proxy) and [wlr-randr](https://gitlab.freedesktop.org/emersion/wlr-randr)

Then install the daemon:

```sh
cargo install --locked iio-mango
```

Or build it from source:

```sh
git clone https://github.com/iceyio/iio-mango.git
cd iio-mango
cargo install --locked --path .
```

### Nix flake

Add the input to your `flake.nix`:

```nix
inputs.iio-mango.url = "github:iceyio/iio-mango";
```

Then enable the sensor service and add the package to your NixOS configuration with inputs passed through specialArgs:

```nix
hardware.sensor.iio.enable = true;
environment.systemPackages = [
  inputs.iio-mango.packages.${pkgs.stdenv.hostPlatform.system}.default
];
```

## Usage

Start the daemon with mango by adding this to `~/.config/mango/config.conf`:

```ini
exec_once=~/.cargo/bin/iio-mango
```

If you installed it with Nix, use `exec_once=iio-mango` instead.

It rotates the built-in panel or the first monitor. You can Pick another one with `--monitor <name>`.

If the screen turns the wrong way, set the transform for each sensor orientation with
`--transform <normal> <left-up> <bottom-up> <right-up>`. The default is `normal 90 180 270`.
Use `keep` to leave the screen as it is, for example to never use portrait:

```ini
exec_once=~/.cargo/bin/iio-mango --transform normal keep 180 keep
```

To lock the rotation, send `SIGUSR1` to the daemon. Send it again to unlock. For example, as a keybind:

```ini
bind=SUPER+CTRL,R,spawn,pkill -USR1 iio-mango
```
