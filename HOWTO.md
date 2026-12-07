# Setting up climed on a Raspberry Pi

This guide takes you from a bare Raspberry Pi to a sealed climate-monitoring appliance. No
programming is needed: every command can be copied and pasted. Allow about 45 minutes.

- [Before you start](#before-you-start)
- [1. Wire up the sensor](#1-wire-up-the-sensor)
- [2. Install Raspberry Pi OS](#2-install-raspberry-pi-os)
- [3. Enable I2C](#3-enable-i2c)
- [4. Install climed](#4-install-climed)
- [5. Check the sensor](#5-check-the-sensor)
- [6. Create the settings file](#6-create-the-settings-file)
  - [Tailnet access rules](#tailnet-access-rules)
- [7. Start the service](#7-start-the-service)
- [8. Lock it down (optional)](#8-lock-it-down-optional)
- [Telegram alerts with mqttwarn](#telegram-alerts-with-mqttwarn)
- [Changing settings later](#changing-settings-later)
- [Configuration reference](#configuration-reference)
- [Troubleshooting](#troubleshooting)

## Before you start

You'll need:

- **A Raspberry Pi Zero 2 W, 3, 4, 5 or 400**, with a microSD card (8 GB or more) and power
  supply. The original Pi Zero / Zero W and Pi 1 can't run 64-bit software and aren't supported.
- **A BME280 sensor board.** A BMP280 also works, but it has no humidity sensor, so you only get
  temperature and pressure and no humidity alerts. Boards sold as "BME280" are sometimes BMP280s;
  climed logs which one it found (`BME280 detected` or `BMP280 detected`).
- **4 female-to-female jumper wires.**
- **A [Tailscale](https://tailscale.com) account.**
- **An MQTT broker on your tailnet**, such as [Mosquitto](https://mosquitto.org/) or Home
  Assistant's Mosquitto add-on. Note the broker machine's Tailscale IP address (`100.x.y.z`) from
  the [Machines page](https://login.tailscale.com/admin/machines).

## 1. Wire up the sensor

With the Pi unplugged, connect the sensor to the Pi's 40-pin header
([pinout diagram](https://pinout.xyz)):

| BME280 pin | Pi pin |
|---|---|
| VIN (or VCC, 3V3) | **1** (3.3 V) |
| GND | **6** (ground) |
| SCL | **5** (GPIO 3) |
| SDA | **3** (GPIO 2) |

> [!CAUTION]
> Use 3.3 V (pin 1), not 5 V. Some boards are damaged by 5 V.

Keep the sensor away from the Pi itself and out of direct sun, or its readings will run warm.

## 2. Install Raspberry Pi OS

Use [Raspberry Pi Imager](https://www.raspberrypi.com/software/) to write **Raspberry Pi OS Lite
(64-bit)** to the SD card. In its OS customisation settings:

- set a hostname (e.g. `climed`), a username (e.g. `pi`) and a password. Note the password:
  `sudo` asks for it during setup,
- enter your Wi-Fi details,
- enable SSH, with a password or your SSH public key. You'll use it for setup and can turn it off
  at the end.

Boot the Pi, wait a few minutes, then [connect over SSH](https://www.raspberrypi.com/documentation/computers/remote-access.html#ssh)
with your username and hostname:

```sh
ssh pi@climed.local
```

If `climed.local` isn't found, use the Pi's IP address from your router's device list instead.
Run the commands in the rest of this guide in that SSH session.

## 3. Enable I2C

```sh
sudo raspi-config nonint do_i2c 0
```

## 4. Install climed

```sh
curl -fL -o climed https://github.com/jharmn/climed/releases/latest/download/climed-linux-arm64
sudo install -m 755 climed /usr/local/bin/climed && rm climed
climed --version
```

## 5. Check the sensor

```sh
climed read
```

You should see a reading such as:

```json
{"humidity_pct":48.3,"pressure_hpa":1012.6,"temperature_c":21.47}
```

A BMP280 gives the same without `humidity_pct`, plus a `BMP280 detected` warning.

If it fails, try the sensor's other address with `climed read --address 0x77`. If that works,
use `i2c_address = 0x77` in the next step. Otherwise see [Troubleshooting](#troubleshooting).

## 6. Create the settings file

Generate a Tailscale [auth key](https://tailscale.com/kb/1085/auth-keys) (it starts with
`tskey-auth-`):

- Leave **Ephemeral** off, or Tailscale removes the device some time after it goes offline, e.g.
  during a long power cut.
- Turn **Pre-approved** on if your tailnet requires device approval.
- Add a tag such as `tag:sensor` (recommended). Tagged devices don't need to log in again every few
  months, and you can limit what they reach (see [Tailnet access rules](#tailnet-access-rules)).

Then create the settings file on the boot partition:

```sh
sudo nano /boot/firmware/app_config.toml
```

Paste this in and change the values marked `←`:

```toml
[device]
name = "greenhouse"          # ← a short name: lowercase letters, digits and -

[tailscale]
auth_key = "tskey-auth-..."  # ← your auth key

[mqtt]
broker_address = "100.x.y.z" # ← your broker's Tailscale IP
# username = "climed"        # uncomment if your broker needs a login
# password = "..."

[sensor]
i2c_address = 0x76           # 0x77 if step 5 needed it

[thresholds]
temp_max_c = 30.0            # ← alert above this (°C)
temp_min_c = 5.0             # ← alert below this (°C)
humidity_min_pct = 40.0      # ← alert below this (%)
```

Save with <kbd>Ctrl</kbd>+<kbd>O</kbd>, <kbd>Enter</kbd>, then exit with <kbd>Ctrl</kbd>+<kbd>X</kbd>.
Then check it:

```sh
climed check
```

It either names the setting that's wrong, or prints your settings back with secrets hidden.

> [!NOTE]
> Anyone holding the SD card can read this file, so treat the card like a key. The auth key is
> only used the first time the device joins your tailnet.

### Tailnet access rules

If your [tailnet policy](https://tailscale.com/kb/1018/acls) still has the default "allow
everything" rule, skip this. Otherwise climed needs two grants:

```json
"tagOwners": { "tag:sensor": ["autogroup:admin"] },
"grants": [
  // climed → broker
  { "src": ["tag:sensor"], "dst": ["100.x.y.z"], "ip": ["tcp:1883"] },
  // broker → climed: replies to climed's connection (see below)
  { "src": ["100.x.y.z"], "dst": ["tag:sensor"], "ip": ["tcp:49152-65535"] }
]
```

Replace `100.x.y.z` with your broker's Tailscale IP (or its tag). The second grant is needed
because tailscale-rs doesn't yet track connections, so without it the broker's replies are
dropped and climed logs `timed out opening tailnet TCP connection`. climed listens on no ports,
so the grant gives the broker nothing to connect to.

## 7. Start the service

```sh
sudo curl -fL -o /etc/systemd/system/climed.service \
  https://raw.githubusercontent.com/jharmn/climed/main/deploy/climed.service
sudo systemctl daemon-reload
sudo systemctl enable --now climed
journalctl -u climed -f
```

Within a minute the log should show `joined tailnet`, `mqtt connected`, and then a `reading`
line every minute. Press <kbd>Ctrl</kbd>+<kbd>C</kbd> to stop watching; climed keeps running. The
device also appears on your Tailscale Machines page, named after `[device] name` (not the Pi's
hostname).

An `ERROR ... netmon error ... Resource busy` line at startup is harmless; it comes from
tailscale-rs and doesn't affect anything.

## 8. Lock it down (optional)

Once everything works, you can turn the Pi into a sealed appliance:

```sh
sudo systemctl disable ssh
sudo raspi-config
```

In `raspi-config`, go to **Performance Options → Overlay File System** and enable it. When asked
whether to write-protect the **boot partition**, choose **No**: climed stores its Tailscale
identity there, and that's where you'll change settings. Reboot when prompted.

The root filesystem is now read-only, so power cuts can't corrupt it, and nobody can log in over
the network. Some consequences:

- Logs are no longer kept across reboots. The `climed/<name>/status/log` MQTT topic still carries
  warnings and errors.
- To get SSH back, create an empty file named `ssh` on the SD card's boot partition. SSH is then
  on until the next reboot.
- To update climed or the OS, first turn the overlay off again in `raspi-config` and reboot, make
  the change, then turn it back on.

## Telegram alerts with mqttwarn

climed publishes alerts as data. [mqttwarn](https://github.com/mqtt-tools/mqttwarn) turns them
into notifications; [`server/mqttwarn.ini`](server/mqttwarn.ini) is a ready-made config for
Telegram.

1. Create a bot with [@BotFather](https://core.telegram.org/bots/tutorial#obtain-your-bot-token)
   and note its token. Send the bot a message so it's allowed to message you.
2. Find your chat ID: open `https://api.telegram.org/bot<TOKEN>/getUpdates` and copy the number
   after `"chat":{"id":`.
3. In `mqttwarn.ini`:
   - fill in the token and chat ID,
   - set `hostname` to your broker's address, plus `username` and `password` if it needs a login
     (with a broker ACL, this user needs read access to `climed/#`).

   The sections match every climed device (`climed/+/...`), so one config covers them all.

   The message texts are yours to change; `{value}`, `{limit}` and `{device}` are filled in from
   the alert.
4. Run mqttwarn somewhere that can reach the broker, e.g. with
   [`server/docker-compose.yml`](server/docker-compose.yml) (`docker compose up -d`).

To test, temporarily set `temp_max_c` below the current temperature.

## Changing settings later

Settings live in `app_config.toml` on the SD card's boot partition, which any computer can read:

1. Power off the Pi and put the SD card in your computer.
2. Edit `app_config.toml` on the **bootfs** drive with a plain-text editor.
3. Put the card back and power on.

With SSH still enabled, you can instead edit `/boot/firmware/app_config.toml` and run
`sudo systemctl restart climed`.

> [!IMPORTANT]
> Don't delete `tailscale_state.json` from the boot partition. It's the device's Tailscale
> identity; without it the device needs a new auth key and appears as a new machine.

## Configuration reference

Required: `[device] name`, `[mqtt] broker_address`, and `temp_max_c`, `temp_min_c` and
`humidity_min_pct` under `[thresholds]`. A commented example is in
[`deploy/app_config.example.toml`](deploy/app_config.example.toml).

| Setting | Default | Meaning |
|---|---|---|
| `[device] name` | required | Lowercase letters, digits and `-`. Used for the tailnet hostname, MQTT client ID and topic prefix. |
| `[device] interval_secs` | `60` | Seconds between readings |
| `[tailscale] auth_key` | none | Used to join the tailnet the first time |
| `[tailscale] hostname` | device name | Name on the tailnet |
| `[tailscale] tags` | none | ACL tags to request, e.g. `["tag:sensor"]` |
| `[tailscale] ephemeral` | `false` | Register as an [ephemeral node](https://tailscale.com/kb/1111/ephemeral-nodes) |
| `[tailscale] state_file` | next to the settings file | Where the tailnet identity is saved |
| `[tailscale] control_url` | Tailscale's | Use a self-hosted [Headscale](https://headscale.net) server |
| `[mqtt] broker_address` | required | Broker host. Must be a `100.x.y.z` IP when using `[tailscale]`. |
| `[mqtt] port` | `1883` | Broker port |
| `[mqtt] topic_prefix` | `climed/<name>` | Start of every topic |
| `[mqtt] client_id` | device name | MQTT client ID |
| `[mqtt] username`, `password` | none | Broker login |
| `[sensor] i2c_bus` | `1` | `/dev/i2c-N`; `1` is the Pi's header pins |
| `[sensor] i2c_address` | `0x76` | `0x76` or `0x77`, depending on the board |
| `[sensor] mock` | `false` | Simulated readings, for testing without hardware |
| `[thresholds] temp_max_c` | required | Alert above this temperature (°C) |
| `[thresholds] temp_min_c` | required | Alert below this temperature (°C) |
| `[thresholds] humidity_min_pct` | required | Alert below this humidity (%). Ignored with a BMP280. |
| `[thresholds] humidity_max_pct` | none | Alert above this humidity (%) |
| `[alerts] repeat_after_secs` | `3600` | Repeat an alert this often while it persists |
| `[alerts] sensor_failure_alert_after` | `3` | Failed reads in a row before `sensor_offline` |

Leaving out the `[tailscale]` section makes climed use the Pi's normal network instead, e.g. if
the Pi already runs the Tailscale app or you only need it on a trusted LAN. `broker_address` can
then be any hostname.

## Troubleshooting

Check the logs first: `journalctl -u climed -n 50` over SSH, or subscribe to the
`climed/<name>/status/log` MQTT topic if SSH is off.

| File | Location |
|---|---|
| Program | `/usr/local/bin/climed` |
| Service | `/etc/systemd/system/climed.service` |
| Settings | `/boot/firmware/app_config.toml` |
| Tailnet identity | `/boot/firmware/tailscale_state.json` |
| Logs | systemd journal (`journalctl -u climed`) |

| Symptom | Fix |
|---|---|
| `/dev/i2c-1` … `No such file or directory` | I2C is off. Repeat [step 3](#3-enable-i2c) and reboot. |
| `Remote I/O error` or another I2C error | Try `--address 0x77`. Check the wiring; swapped SDA/SCL is the usual mistake. Make sure the wires are fully seated. |
| `BMP280 detected` | The board is a BMP280, which can't measure humidity. Temperature and pressure still work; for humidity, fit a BME280 and restart climed. |
| `unexpected chip id 0x..` | Something other than a BME280 or BMP280 is at that address. Check `i2c_address` and the board. |
| `ERROR ... netmon error ... Resource busy` | Harmless; logged by tailscale-rs at startup. |
| `node is not authorized` / `auth key rejected` | The auth key is missing, mistyped, expired or used up. Generate a new one and restart. |
| `timed out opening tailnet TCP connection` | The tailnet policy blocks the broker or its replies. Add both grants from [Tailnet access rules](#tailnet-access-rules). |
| `mqtt connect failed` | With `[tailscale]`, `broker_address` must be the broker's `100.x.y.z` IP. Check the broker is running and that your [tailnet policy](https://tailscale.com/kb/1018/acls) lets the Pi reach port 1883. `BadUserNamePassword` means the MQTT login is wrong. If the broker has an ACL, the user needs write access to `climed/#`. |
| Readings a few degrees too high | The sensor is picking up heat from the Pi. Move it further away. |
| No Telegram messages | Check mqttwarn's logs. Make sure you messaged the bot first. If you set a custom `topic_prefix`, the section names in `mqttwarn.ini` must match it. |
