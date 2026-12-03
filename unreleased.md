## Fixes
- Parses malformed copy-write symbols from qobuz api

# Changes
- Added a configuration file, `~/.config/qobine/config.toml`, generated on first start. Settings stored in the database are moved to it automatically
- Added a setting to play only the selected track when pressing enter on a track
- Added `QOBINE_DISCONNECT_PASSWORD` environment variable as alternative to `--disconnect-password`
- Preferences in the terminal and GNOME apps are saved to the configuration file
- Command line flags now override the configuration file for that run
- The saved file based streaming and cache time to live settings are now used at startup; before, some players ignored them in favor of the command line defaults
- Removed the `set-max-audio-quality` command. Set `max_audio_quality` in the configuration file, or use `--max-audio-quality`
- Auto play toggles and quality changes from a Qobuz Connect controller no longer persist across restarts; the configuration file sets the starting value
- Shared playback is set in the configuration file, except the Disconnect password, which stays in the database
- On Windows the configuration file is in `%USERPROFILE%\.config\qobine`

## Core player
- Settings are moved from the database to a config file, `~/.config/qobine/config.toml`
- Command line flags override the config file for that run
- Fixed file based streaming and cache settings being ignored at startup
- Auto play and quality changes from Qobuz Connect are no longer saved. Set the default in the config file
- Added setting to only play the selected track
- Added `QOBINE_DISCONNECT_PASSWORD` environment variable
- Removed the `set-max-audio-quality` command. Use the config file instead
