## Fixes
- Parses malformed copy-write symbols from qobuz api

## Core player
- Settings are moved from the database to a config file, `~/.config/qobine/config.toml`
- Command line flags override the config file for that run
- Fixed file based streaming and cache settings being ignored at startup
- Added setting to only play the selected track
- Added `QOBINE_DISCONNECT_PASSWORD` environment variable
- Removed the `set-max-audio-quality` command. Use the config file instead
