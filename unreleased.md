## Fixes
- Parses malformed copy-write symbols from qobuz api
- Fixes issues with loading images in gtk app

## Core player
- Settings are moved from the database to a config file, `~/.config/qobine/config.toml`
- Command line flags override the config file for that run
- Fixed file based streaming and cache settings being ignored at startup
- Added `QOBINE_DISCONNECT_PASSWORD` environment variable
- Removed the `set-max-audio-quality` command. Use the config file instead
