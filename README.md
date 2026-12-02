# qobine

## High resolution audio player backed by Qobuz

Powered by [Qobuz](https://www.qobuz.com). Requires a paid subscription. This
does not allow you to listen for free.

This application uses the Qobuz API but
is not certified by Qobuz, and is not affiliated with Qobuz in any way.

The core player, regardless of UI, implements streaming reporting using Qobuz
API to ensure compliance and fair artist compensation.

This is a mono repo for multiple third party apps for Qobuz.

This includes a terminal app, a web server and web-ui, a RFID player, and a
minimal Qobuz Connect player.

The web interface is ideal for a setup with a single board computer,
e.g. Raspberry Pi, connected to the speaker system and controlled with a
smartphone or tablet.

### Terminal UI

![TUI screenshot](/assets/qobine-tui.png)

[More info](/tui-module)

### GNOME player

![GTK screenshot](/assets/qobine-gtk.png)

[More info](/gtk-module)

### Web UI

[More info](/web-module)

### RFID player

![RFID player](/assets/rfid-player.gif?raw=true)

[More info](/rfid-module)

## Connect

### Qobuz Connect

Qobuz Connect is supported in the web, tui and rfid players, and in a standalone
minimal connect player: qobine shows up as a playback device in the Qobuz apps,
and the tui can switch playback between devices.

This can be enabled with the `--connect` flag and the `connect` cargo
feature. It is still experimental; the module README lists what works and the
limitations.

[More info on Connect player](/connect-module)

### Qobine Disconnect

The web player and the rfid player has support for custom self-hostable connect
service, `Disconnect`, which allows activating and deactivating multiple running
players.

This does **not** work with the official qobuz smartphone app or web
player.

This can be used if you are running multiple players in your home, but would
like to control all players centrally on your smartphone through one web player
instance.

[More info on Disconnect](/disconnect-module)

### Raspberry pi

Web, rfid and connect connect players, support setting `GPIO 23` high when music
is playing.

This is hidden behind a feature `GPIO`. Prebuild binaries for
aarm64 linux has this enable.

Enable with `--gpio`.

This can be used to control power to amplifier when music is playing.

### Build from source

Linux dependencies: `alsa-sys-devel`.

```sh
cargo build
```

## Development

Linux dependencies: `alsa-sys-devel`, `just`, `sqlx-cli`, `npm`.

1. Setup sqlx: `just create-env-file`. Only needed once.
2. Init sqlite database: `init-database`.
3. Additional for webui development: In `web-module`:
   - `npm i`. Install npm dependencies.
   - `npm run watch`. Watch for style changes.

## Get started

Install your favorites app.

Run `--help` or `<subcommand> --help` to see all available options.

## Configuration

Settings live in a TOML file:

- `~/.config/qobine/config.toml` on every OS, including macOS and Windows
  (`C:\Users\<name>\.config\qobine\config.toml`).
- `$XDG_CONFIG_HOME/qobine/config.toml` when `XDG_CONFIG_HOME` is set. The
  Flatpak build uses its own, `~/.var/app/io.github.sofusa.qobine/config`.

The file is generated on first start with every option documented and commented
out at its default value, so a future change of a default still reaches you
unless you set the option yourself. Deleting the file generates it again.
Settings from an older version, which were kept in the database, are moved to
the file automatically once.

```toml
# Highest quality to stream: mp3 | cd | hifi96 | hifi192
max_audio_quality = "cd"

# Hours before cached audio is deleted. 0 disables cleanup.
cache_ttl_hours = 6

[shared_playback]
mode = "connect"                 # none | connect | disconnect
device_name = "livingroom"
```

- Command line flags override the file for that run only, and are never written
  to it.
- The terminal and GNOME preferences save the options you change to the file,
  and keep your comments. Options marked "(this session)", `auto_play` and
  `play_only_selected_track`, are only starting values: toggling them lasts
  until qobine is closed.
- Changes made by hand need a restart. If the file cannot be read, qobine warns
  and uses the defaults without overwriting the file. If only one section has a
  bad value, only that section uses its defaults.
- The disconnect password is not in the file, as the file is meant to be safe
  to share. Set it in preferences, with `--disconnect-password`, or with the
  `QOBINE_DISCONNECT_PASSWORD` environment variable.

## Contribution

Feature requests, issues and contributions are very welcome.

## Credits

Qobine started as a fork of [hifi.rs](https://github.com/iamdb/hifi.rs) but has since diverged.
