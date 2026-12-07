# climed

A climate-sensor daemon for Linux single-board computers. climed reads a BME280 (temperature,
humidity, pressure) or BMP280 (temperature, pressure) over I2C and publishes telemetry, online/offline status and threshold alerts
to MQTT.

It can join your [Tailscale](https://tailscale.com) network **in-process** via
[tailscale-rs](https://github.com/tailscale/tailscale-rs), so the device needs no `tailscaled`,
no SSH and no open ports, and can run as a sealed, read-only appliance configured from one file
on the SD card.

**New to this? [HOWTO.md](HOWTO.md) walks through a complete Raspberry Pi setup step by step.**

> [!WARNING]
> tailscale-rs is pre-1.0 and unaudited. climed pins it to a specific commit, and can be built
> without it (see [Network modes](#network-modes)).

## Features

- A single static binary for `aarch64` Linux: Raspberry Pi Zero 2 W/3/4/5, or any 64-bit board
  with I2C.
- Alerts with hysteresis and repeat suppression: one alert, periodic reminders while the problem
  lasts, and a "cleared" message when it's over.
- A retained online/offline status, with "offline" as the MQTT last will.
- Warnings and errors published over MQTT for remote troubleshooting, buffered while the broker is
  unreachable.
- Structured payloads only. Notification wording lives server-side; an
  [mqttwarn](https://github.com/mqtt-tools/mqttwarn) config for Telegram is included.

## Installation

Download `climed-linux-arm64` from the [latest release](https://github.com/jharmn/climed/releases/latest),
or build from source:

```sh
cargo install --git https://github.com/jharmn/climed
```

To cross-compile a static Raspberry Pi binary on any machine with Docker, run
`./scripts/build-pi.sh` (output: `dist/climed`).

## Usage

```text
climed [--config PATH] [COMMAND]

Commands:
  run    Run the daemon (default)
  read   Take one reading and print it as JSON; no network. Flags: --bus, --address, --mock
  check  Validate the config and print the effective settings, secrets redacted
```

climed is designed to run continuously under a supervisor; see
[`deploy/climed.service`](deploy/climed.service) for a hardened systemd unit. Alert state, the MQTT
session and the tailnet connection are all kept between readings.

## Configuration

Without `--config` (or `$CLIMED_CONFIG`), climed reads `/boot/app_config.toml`, then
`/boot/firmware/app_config.toml`, so the config can be edited by putting the SD card in any
computer.

```toml
[device]
name = "greenhouse"            # tailnet hostname, MQTT client ID, and topic prefix climed/greenhouse

[tailscale]                    # omit to use the OS network instead
auth_key = "tskey-auth-..."

[mqtt]
broker_address = "100.64.0.1"

[thresholds]
temp_max_c = 30.0
temp_min_c = 5.0
humidity_min_pct = 40.0
```

All options are listed in [HOWTO.md](HOWTO.md#configuration-reference) and
[`deploy/app_config.example.toml`](deploy/app_config.example.toml).

## MQTT topics

`<prefix>` defaults to `climed/<device.name>`, so a broker ACL granting write access to `climed/#`
covers every device. climed only publishes; it never subscribes. Every payload includes `device`
and `ts` (Unix seconds).

| Topic | Retained | Payload |
|---|---|---|
| `<prefix>/telemetry` | no | `{"temperature_c":21.47,"humidity_pct":48.3,"pressure_hpa":1012.6}` (no `humidity_pct` with a BMP280) |
| `<prefix>/status` | yes | `{"state":"online"\|"offline","version":"…","tailnet_ip":"…"}` (`tailnet_ip` is `null` when offline or using the OS network) |
| `<prefix>/status/log` | no | `{"lines":[…]}` |
| `<prefix>/alert/<condition>/<raised\|cleared>` | no | `{"condition","state","reminder","value","limit"}` |

Conditions: `temp_high`, `temp_low`, `humidity_low`, `humidity_high`, `sensor_offline` (which
carries `failures` and `error` instead of `value`/`limit`). The humidity conditions are never raised
with a BMP280; climed detects the chip at startup, so no setting changes when you swap boards.

## Network modes

| | `[tailscale]` present | No `[tailscale]` section |
|---|---|---|
| Path to the broker | Embedded tailnet node | OS network |
| `broker_address` | Tailnet IP (`100.x.y.z`); tailscale-rs has no MagicDNS yet | Any hostname or IP |
| Use for | Sealed appliances without `tailscaled` | Hosts already on the tailnet, trusted LANs |

With a restrictive tailnet policy, tailscale-rs (which doesn't track connections yet) also
needs a grant from the broker back to the device on `tcp:49152-65535`; see
[HOWTO.md](HOWTO.md#tailnet-access-rules).

Building with `--no-default-features` leaves out tailscale-rs entirely (a ~1 MB binary instead of
~8 MB).

## Building

Requires Rust 1.92 or newer.

```sh
cargo test
cargo build --release                         # with embedded Tailscale
cargo build --release --no-default-features   # OS network only
./scripts/build-pi.sh                         # static aarch64-unknown-linux-musl, via Docker
```

## License

[MIT](LICENSE)
