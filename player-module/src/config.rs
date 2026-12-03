use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use clap::ValueEnum;
use serde::Deserializer;
use toml_edit::{DocumentMut, Item, Table, TableLike};

use crate::{AppResult, AudioQuality, error::PlayerError, expand_tilde};

/// The file written on first start: every option documented and commented out at its default.
/// `{default_cache_directory}` stands for the default cache directory, which depends on the OS.
const DEFAULT_FILE: &str = include_str!("default_config.toml");

/// The placeholder in [`DEFAULT_FILE`] for the default cache directory.
const CACHE_DIRECTORY_PLACEHOLDER: &str = "{default_cache_directory}";

/// The table holding the shared playback keys.
const SHARED_PLAYBACK_SECTION: &str = "shared_playback";

/// User preferences read from the configuration file; keys missing from the file take the
/// defaults below.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    /// Starting audio quality, written in the CLI spellings `mp3`, `cd`, `hifi96` and `hifi192`.
    #[serde(deserialize_with = "deserialize_audio_quality")]
    pub max_audio_quality: AudioQuality,
    pub use_file_based_streaming: bool,
    /// Where audio is cached; a leading `~` is expanded to the home directory.
    #[serde(deserialize_with = "deserialize_expanded_path")]
    pub cache_directory: PathBuf,
    /// Hours before cached audio is cleaned up; `0` disables cleanup.
    pub cache_ttl_hours: u32,
    pub auto_play: bool,
    pub play_only_selected_track: bool,
    /// Read from the `[shared_playback]` table separately, so a bad value there leaves the rest
    /// intact.
    #[serde(skip)]
    pub shared_playback: SharedPlayback,
}

/// The `[shared_playback]` section: which shared playback mode to run and how to reach it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct SharedPlayback {
    pub mode: SharedPlaybackMode,
    pub device_name: String,
    /// The Disconnect server address; an empty value counts as not set.
    pub disconnect_server_url: Option<String>,
}

/// Which kind of shared playback is enabled; exactly one mode can be active at a time.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SharedPlaybackMode {
    #[default]
    None,
    Connect,
    Disconnect,
}

/// Whether the configuration file could be used, which decides if it may be generated or written
/// to later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFileState {
    /// The file does not exist, so defaults are used and a later step may generate it.
    Missing,
    /// The file parsed as TOML; individual sections may still have fallen back to their defaults.
    Loaded,
    /// The file is unreadable or has invalid TOML syntax; defaults are used and it must never be
    /// written.
    Broken,
}

/// The outcome of loading the configuration file: the settings, the file state and a message for
/// every problem found.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedConfig {
    pub config: Config,
    pub state: ConfigFileState,
    pub warnings: Vec<String>,
}

/// A value to write to the file. Preferences never save the session-only `AutoPlay` and
/// `PlayOnlySelectedTrack`, see [`changed_settings`]; they are only written when a new file is
/// generated with starting values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    MaxAudioQuality(AudioQuality),
    UseFileBasedStreaming(bool),
    CacheDirectory(PathBuf),
    CacheTtlHours(u32),
    AutoPlay(bool),
    PlayOnlySelectedTrack(bool),
    SharedPlaybackMode(SharedPlaybackMode),
    DeviceName(String),
    /// `None` removes the key, since a blank or absent URL means it is not set.
    DisconnectServerUrl(Option<String>),
}

impl Setting {
    /// The table the key lives in: `None` for the top level of the file.
    const fn section(&self) -> Option<&'static str> {
        match self {
            Self::MaxAudioQuality(_)
            | Self::UseFileBasedStreaming(_)
            | Self::CacheDirectory(_)
            | Self::CacheTtlHours(_)
            | Self::AutoPlay(_)
            | Self::PlayOnlySelectedTrack(_) => None,
            Self::SharedPlaybackMode(_) | Self::DeviceName(_) | Self::DisconnectServerUrl(_) => {
                Some(SHARED_PLAYBACK_SECTION)
            }
        }
    }

    const fn key(&self) -> &'static str {
        match self {
            Self::MaxAudioQuality(_) => "max_audio_quality",
            Self::UseFileBasedStreaming(_) => "use_file_based_streaming",
            Self::CacheDirectory(_) => "cache_directory",
            Self::CacheTtlHours(_) => "cache_ttl_hours",
            Self::AutoPlay(_) => "auto_play",
            Self::PlayOnlySelectedTrack(_) => "play_only_selected_track",
            Self::SharedPlaybackMode(_) => "mode",
            Self::DeviceName(_) => "device_name",
            Self::DisconnectServerUrl(_) => "disconnect_server_url",
        }
    }

    /// The value to write, or `None` when the key is to be removed.
    fn value(&self) -> Option<toml_edit::Value> {
        match self {
            Self::MaxAudioQuality(quality) => Some(audio_quality_name(*quality).into()),
            Self::UseFileBasedStreaming(enabled)
            | Self::AutoPlay(enabled)
            | Self::PlayOnlySelectedTrack(enabled) => Some((*enabled).into()),
            Self::CacheDirectory(path) => Some(path.to_string_lossy().into_owned().into()),
            Self::CacheTtlHours(hours) => Some(i64::from(*hours).into()),
            Self::SharedPlaybackMode(mode) => Some(mode_name(*mode).into()),
            Self::DeviceName(name) => Some(name.as_str().into()),
            Self::DisconnectServerUrl(url) => url.as_deref().map(Into::into),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_audio_quality: AudioQuality::default(),
            use_file_based_streaming: false,
            cache_directory: std::env::temp_dir().join("qobine-cache"),
            cache_ttl_hours: 1,
            auto_play: false,
            play_only_selected_track: false,
            shared_playback: SharedPlayback::default(),
        }
    }
}

impl Default for SharedPlayback {
    fn default() -> Self {
        Self {
            mode: SharedPlaybackMode::default(),
            device_name: "qobine".to_string(),
            disconnect_server_url: None,
        }
    }
}

impl LoadedConfig {
    /// Reads and parses the file at `path`; a missing file gives the defaults without a warning,
    /// and an unreadable one gives the defaults with a warning.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(contents) => Self::parse(&contents, path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Self::defaults(ConfigFileState::Missing, Vec::new())
            }
            Err(error) => Self::defaults(
                ConfigFileState::Broken,
                vec![format!(
                    "Unable to read config file {}, using defaults: {error}",
                    path.display()
                )],
            ),
        }
    }

    /// Parses already-read file contents, falling back to defaults one section at a time;
    /// `path` is only used in warning text.
    #[must_use]
    pub fn parse(contents: &str, path: &Path) -> Self {
        if let Err(error) = contents.parse::<toml::Table>() {
            return Self::defaults(
                ConfigFileState::Broken,
                vec![format!(
                    "Config file {} is not valid TOML, using defaults: {}",
                    path.display(),
                    describe(&error, contents)
                )],
            );
        }

        let mut warnings = Vec::new();

        let mut config = toml::from_str::<Config>(contents).unwrap_or_else(|error| {
            warnings.push(invalid_section("general settings", &error, contents));

            Config::default()
        });

        config.shared_playback = match toml::from_str::<SharedPlaybackSection>(contents) {
            Ok(section) => section.shared_playback,
            Err(error) => {
                warnings.push(invalid_section("[shared_playback]", &error, contents));

                SharedPlayback::default()
            }
        };

        Self {
            config,
            state: ConfigFileState::Loaded,
            warnings,
        }
    }

    fn defaults(state: ConfigFileState, warnings: Vec<String>) -> Self {
        Self {
            config: Config::default(),
            state,
            warnings,
        }
    }
}

/// The configuration file path, using the real `XDG_CONFIG_HOME` and home directory; `None`
/// when neither is available.
#[must_use]
pub fn config_path() -> Option<PathBuf> {
    resolve_config_path(std::env::var_os("XDG_CONFIG_HOME"), dirs::home_dir())
}

/// The CLI spelling of an audio quality (`mp3`, `cd`, `hifi96`, `hifi192`), which is also how
/// the configuration file writes it.
#[must_use]
pub fn audio_quality_name(quality: AudioQuality) -> String {
    quality.to_possible_value().map_or_else(
        || quality.to_label_str().to_string(),
        |value| value.get_name().to_string(),
    )
}

/// The settings that differ between what was last saved and what the user has edited, ready to
/// be written to the config file.
///
/// Session-only settings (`auto_play`, `play_only_selected_track`) are never included, and an
/// empty Disconnect server URL becomes `DisconnectServerUrl(None)` so the key is removed.
#[must_use]
pub fn changed_settings(saved: &Config, edited: &Config) -> Vec<Setting> {
    let mut settings = Vec::new();

    if edited.max_audio_quality != saved.max_audio_quality {
        settings.push(Setting::MaxAudioQuality(edited.max_audio_quality));
    }

    if edited.use_file_based_streaming != saved.use_file_based_streaming {
        settings.push(Setting::UseFileBasedStreaming(
            edited.use_file_based_streaming,
        ));
    }

    if edited.cache_directory != saved.cache_directory {
        settings.push(Setting::CacheDirectory(edited.cache_directory.clone()));
    }

    if edited.cache_ttl_hours != saved.cache_ttl_hours {
        settings.push(Setting::CacheTtlHours(edited.cache_ttl_hours));
    }

    if edited.shared_playback.mode != saved.shared_playback.mode {
        settings.push(Setting::SharedPlaybackMode(edited.shared_playback.mode));
    }

    if edited.shared_playback.device_name != saved.shared_playback.device_name {
        settings.push(Setting::DeviceName(
            edited.shared_playback.device_name.clone(),
        ));
    }

    let saved_url = saved
        .shared_playback
        .disconnect_server_url
        .as_deref()
        .filter(|url| !url.is_empty());
    let edited_url = edited
        .shared_playback
        .disconnect_server_url
        .as_deref()
        .filter(|url| !url.is_empty());

    if edited_url != saved_url {
        settings.push(Setting::DisconnectServerUrl(edited_url.map(str::to_string)));
    }

    settings
}

/// Applies `settings` to the file at `path`, keeping its comments and formatting; the file is read
/// again right before writing so hand edits are kept, and a missing file starts from the default
/// file. A file that is unreadable or not valid TOML is refused and left untouched.
pub fn save(path: &Path, settings: &[Setting]) -> AppResult<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => default_file(),
        Err(error) => return Err(broken(path, error.to_string())),
    };

    let updated = apply_settings(&text, settings).map_err(|reason| broken(path, reason))?;

    write_atomic(path, &updated)
}

/// Writes a new file for `config` to `path`, creating missing parent directories: the default
/// file with every value that differs from the defaults made live. An existing file is
/// overwritten without being checked, so callers only use it for a missing one.
pub fn write_default(path: &Path, config: &Config) -> AppResult<()> {
    let defaults = Config::default();
    let mut settings = changed_settings(&defaults, config);

    if config.auto_play != defaults.auto_play {
        settings.push(Setting::AutoPlay(config.auto_play));
    }

    if config.play_only_selected_track != defaults.play_only_selected_track {
        settings.push(Setting::PlayOnlySelectedTrack(
            config.play_only_selected_track,
        ));
    }

    let text = apply_settings(&default_file(), &settings).map_err(|reason| broken(path, reason))?;

    write_atomic(path, &text)
}

/// The default file with the default cache directory of this OS filled in. Line endings are
/// normalized to `\n`, since a Windows checkout can embed the template with `\r\n`.
fn default_file() -> String {
    let cache_directory = Config::default().cache_directory;
    let quoted = toml::Value::from(cache_directory.to_string_lossy().into_owned()).to_string();

    DEFAULT_FILE
        .replace("\r\n", "\n")
        .replace(CACHE_DIRECTORY_PLACEHOLDER, &quoted)
}

/// The file text with `settings` applied. A commented-out default such as `# mode = "none"`
/// becomes the live line in place, so the key stays under its description and keeps any
/// trailing comment, and a key found nowhere is added to its section. The error is why the text
/// cannot be updated.
fn apply_settings(text: &str, settings: &[Setting]) -> Result<String, String> {
    let mut text = text.to_string();
    let mut document = text
        .parse::<DocumentMut>()
        .map_err(|error| error.to_string())?;

    for setting in settings {
        let (section, key) = (setting.section(), setting.key());

        if setting.value().is_none() || has_key(&document, section, key) {
            continue;
        }

        // A commented line that no longer parses once live is left alone, and the key is inserted.
        if let Some(uncommented) = uncomment_default(&text, section, key)
            && let Ok(parsed) = uncommented.parse::<DocumentMut>()
        {
            text = uncommented;
            document = parsed;
        }
    }

    for setting in settings {
        apply(&mut document, setting)?;
    }

    Ok(document.to_string())
}

fn broken(path: &Path, reason: String) -> PlayerError {
    PlayerError::ConfigFileBroken {
        path: path.display().to_string(),
        reason,
    }
}

const fn mode_name(mode: SharedPlaybackMode) -> &'static str {
    match mode {
        SharedPlaybackMode::None => "none",
        SharedPlaybackMode::Connect => "connect",
        SharedPlaybackMode::Disconnect => "disconnect",
    }
}

/// `$XDG_CONFIG_HOME/qobine/config.toml` when that variable is set, non-empty and absolute;
/// otherwise `<home>/.config/qobine/config.toml` on every OS, not the platform config directory.
fn resolve_config_path(
    xdg_config_home: Option<OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    let base = xdg_config_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home.map(|home| home.join(".config")))?;

    Some(base.join("qobine").join("config.toml"))
}

/// The warning for a section that fell back to its defaults.
fn invalid_section(section: &str, error: &toml::de::Error, contents: &str) -> String {
    format!(
        "Invalid {section} in config file, using its defaults: {}",
        describe(error, contents)
    )
}

/// The error message prefixed with the 1-based line it points at, when the error knows where it is.
fn describe(error: &toml::de::Error, contents: &str) -> String {
    let Some(span) = error.span() else {
        return error.message().to_string();
    };

    let newlines = contents
        .get(..span.start)
        .map_or(0, |before| before.matches('\n').count());

    format!("line {}: {}", newlines.saturating_add(1), error.message())
}

fn deserialize_audio_quality<'de, D>(deserializer: D) -> Result<AudioQuality, D::Error>
where
    D: Deserializer<'de>,
{
    let value = <String as serde::Deserialize>::deserialize(deserializer)?;

    AudioQuality::from_str(&value, true).map_err(serde::de::Error::custom)
}

fn deserialize_expanded_path<'de, D>(deserializer: D) -> Result<PathBuf, D::Error>
where
    D: Deserializer<'de>,
{
    let path = <PathBuf as serde::Deserialize>::deserialize(deserializer)?;

    Ok(expand_tilde(&path))
}

/// Whether `key` is a live (not commented out) key in `section`, or at the top level for `None`.
fn has_key(document: &DocumentMut, section: Option<&str>, key: &str) -> bool {
    match section {
        None => document.as_table().contains_key(key),
        Some(name) => document
            .get(name)
            .and_then(Item::as_table_like)
            .is_some_and(|table| table.contains_key(key)),
    }
}

/// The text with the first `# key = …` line of `section` made live by dropping its `# `; `None`
/// when there is no such line. Other sections and description comments are never touched.
fn uncomment_default(text: &str, section: Option<&str>, key: &str) -> Option<String> {
    let mut current = None;
    let mut found = false;
    let mut result = String::with_capacity(text.len());

    for line in text.split_inclusive('\n') {
        if let Some(name) = header_name(line) {
            current = Some(name);
        } else if !found
            && current == section
            && let Some(live) = commented_value(line, key)
        {
            result.push_str(live);
            found = true;

            continue;
        }

        result.push_str(line);
    }

    found.then_some(result)
}

/// The table name of a `[name]` or `[[name]]` header line.
fn header_name(line: &str) -> Option<&str> {
    let inner = line.trim().strip_prefix('[')?;
    let inner = inner.strip_prefix('[').unwrap_or(inner);
    let (name, _) = inner.split_once(']')?;

    Some(name.trim())
}

/// The line without its leading `# ` when it is a commented-out `key = …` line.
fn commented_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix("# ")?;
    let after_key = rest.strip_prefix(key)?;

    after_key.trim_start().starts_with('=').then_some(rest)
}

/// Sets one value, or removes it for a `None` URL. An existing value keeps its spacing and
/// trailing comment. The error is why the document cannot hold the setting.
fn apply(document: &mut DocumentMut, setting: &Setting) -> Result<(), String> {
    let key = setting.key();
    let value = setting.value();

    let Some(table) = section_mut(document, setting.section(), value.is_some())? else {
        return Ok(());
    };

    match value {
        Some(mut value) => {
            // Replacing the item in place, not re-inserting the key, keeps the comment lines
            // above it, which belong to the key.
            if let Some(item) = table.get_mut(key) {
                if let Some(old) = item.as_value() {
                    *value.decor_mut() = old.decor().clone();
                }

                *item = Item::Value(value);
            } else {
                table.insert(key, Item::Value(value));
            }
        }
        None => {
            table.remove(key);
        }
    }

    Ok(())
}

/// The table for `section`, or the top level for `None`. A missing `[shared_playback]` table is
/// created when `create` is set, and otherwise gives `None`.
fn section_mut<'a>(
    document: &'a mut DocumentMut,
    section: Option<&str>,
    create: bool,
) -> Result<Option<&'a mut dyn TableLike>, String> {
    let Some(name) = section else {
        return Ok(Some(document.as_table_mut()));
    };

    if create {
        document
            .entry(name)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_like_mut()
            .map(Some)
            .ok_or_else(|| format!("{name} is not a table"))
    } else {
        Ok(document.get_mut(name).and_then(Item::as_table_like_mut))
    }
}

/// Writes `contents` to a sibling `.tmp` file and renames it over `path`, so a crash never leaves
/// a half-written config; missing parent directories are created.
fn write_atomic(path: &Path, contents: &str) -> AppResult<()> {
    let io_error = |error: io::Error| PlayerError::ConfigFileWrite {
        path: path.display().to_string(),
        reason: error.to_string(),
    };

    let Some(file_name) = path.file_name() else {
        return Err(io_error(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path has no file name",
        )));
    };

    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(io_error)?;
    }

    let mut temporary_name = file_name.to_os_string();

    temporary_name.push(".tmp");

    let temporary_path = path.with_file_name(temporary_name);

    let result = std::fs::write(&temporary_path, contents)
        .and_then(|()| std::fs::rename(&temporary_path, path));

    if let Err(error) = result {
        _ = std::fs::remove_file(&temporary_path);

        return Err(io_error(error));
    }

    Ok(())
}

/// Only the `[shared_playback]` table, so it can be read from the file text on its own and keep
/// line numbers in its errors.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct SharedPlaybackSection {
    shared_playback: SharedPlayback,
}

#[allow(clippy::unwrap_used)]
#[cfg(test)]
mod tests {
    use super::*;

    fn parse_loaded(input: &str) -> LoadedConfig {
        LoadedConfig::parse(input, Path::new("config.toml"))
    }

    fn parse(input: &str) -> Config {
        let loaded = parse_loaded(input);

        assert_eq!(loaded.warnings, Vec::<String>::new());

        loaded.config
    }

    fn unique_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("qobine-config-{name}-{}", std::process::id()))
    }

    /// Saves `settings` into a new file holding `contents` and returns its text afterwards.
    fn saved(name: &str, contents: &str, settings: &[Setting]) -> String {
        let directory = unique_dir(name);
        let path = directory.join("config.toml");

        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(&path, contents).unwrap();

        save(&path, settings).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();

        std::fs::remove_dir_all(&directory).unwrap();

        text
    }

    fn is_value_line(line: &str) -> bool {
        line.split_once(" = ").is_some_and(|(key, _)| {
            !key.is_empty() && key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        })
    }

    fn non_default_config() -> Config {
        Config {
            max_audio_quality: AudioQuality::CD,
            use_file_based_streaming: true,
            cache_directory: PathBuf::from("C:\\music\\cache"),
            cache_ttl_hours: 5,
            auto_play: true,
            play_only_selected_track: true,
            shared_playback: SharedPlayback {
                mode: SharedPlaybackMode::Disconnect,
                device_name: "kit\"chen".to_string(),
                disconnect_server_url: Some("http://localhost:1".to_string()),
            },
        }
    }

    #[test]
    fn an_empty_file_and_missing_keys_take_the_defaults() {
        assert_eq!(parse(""), Config::default());

        let config = parse("auto_play = true\n[shared_playback]\nmode = \"connect\"");

        assert!(config.auto_play);
        assert_eq!(config.cache_ttl_hours, 1);
        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::Connect);
        assert_eq!(config.shared_playback.device_name, "qobine");
    }

    #[test]
    fn a_full_file_loads_every_value() {
        let config = parse(
            r#"
max_audio_quality = "cd"
use_file_based_streaming = true
cache_directory = "/var/cache/qobine"
cache_ttl_hours = 5
auto_play = true
play_only_selected_track = true

[shared_playback]
mode = "disconnect"
device_name = "kitchen"
disconnect_server_url = "http://localhost:1"
"#,
        );

        assert_eq!(
            config,
            Config {
                cache_directory: PathBuf::from("/var/cache/qobine"),
                shared_playback: SharedPlayback {
                    device_name: "kitchen".to_string(),
                    ..non_default_config().shared_playback
                },
                ..non_default_config()
            }
        );
    }

    #[test]
    fn audio_quality_names_round_trip_through_parsing() {
        for quality in [
            AudioQuality::Mp3,
            AudioQuality::CD,
            AudioQuality::HIFI96,
            AudioQuality::HIFI192,
        ] {
            let name = audio_quality_name(quality);

            assert_eq!(
                parse(&format!("max_audio_quality = \"{name}\"")).max_audio_quality,
                quality
            );
        }
    }

    #[test]
    fn a_tilde_in_the_cache_directory_is_expanded() {
        let config = parse("cache_directory = \"~/music-cache\"");

        if let Some(home) = dirs::home_dir() {
            assert_eq!(config.cache_directory, home.join("music-cache"));
        }
    }

    #[test]
    fn xdg_config_home_wins_when_set_and_absolute() {
        let xdg = std::env::temp_dir().join("xdg-config");
        let home = std::env::temp_dir().join("home");
        let home_based = home.join(".config").join("qobine").join("config.toml");

        assert_eq!(
            resolve_config_path(Some(xdg.clone().into_os_string()), Some(home.clone())),
            Some(xdg.join("qobine").join("config.toml"))
        );

        for ignored in ["", "relative/config"] {
            assert_eq!(
                resolve_config_path(Some(OsString::from(ignored)), Some(home.clone())),
                Some(home_based.clone())
            );
        }

        assert_eq!(resolve_config_path(None, None), None);
    }

    #[test]
    fn a_missing_file_gives_defaults_without_warnings() {
        let loaded = LoadedConfig::load(&unique_dir("missing").join("config.toml"));

        assert_eq!(loaded.config, Config::default());
        assert_eq!(loaded.state, ConfigFileState::Missing);
        assert_eq!(loaded.warnings, Vec::<String>::new());
    }

    #[test]
    fn invalid_syntax_gives_defaults_a_broken_state_and_the_line() {
        let loaded = parse_loaded("auto_play = true\ncache_ttl_hours == 1\n");

        assert_eq!(loaded.config, Config::default());
        assert_eq!(loaded.state, ConfigFileState::Broken);
        assert_eq!(loaded.warnings.len(), 1);
        assert!(
            loaded
                .warnings
                .iter()
                .all(|warning| { warning.contains("is not valid TOML, using defaults: line 2: ") })
        );
    }

    #[test]
    fn a_bad_general_value_only_resets_the_general_settings() {
        let loaded = parse_loaded(
            "auto_play = true\ncache_ttl_hours = \"abc\"\n[shared_playback]\nmode = \"connect\"",
        );

        assert_eq!(loaded.state, ConfigFileState::Loaded);
        assert!(!loaded.config.auto_play);
        assert_eq!(
            loaded.config.shared_playback.mode,
            SharedPlaybackMode::Connect
        );
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings.iter().all(|warning| {
            warning.starts_with(
                "Invalid general settings in config file, using its defaults: line 2: ",
            )
        }));
    }

    #[test]
    fn a_bad_shared_playback_value_only_resets_that_section() {
        let loaded = parse_loaded("auto_play = true\n\n[shared_playback]\nmode = \"both\"\n");

        assert!(loaded.config.auto_play);
        assert_eq!(loaded.config.shared_playback, SharedPlayback::default());
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings.iter().all(|warning| {
            warning.starts_with(
                "Invalid [shared_playback] in config file, using its defaults: line 4: ",
            )
        }));
    }

    #[test]
    fn unknown_keys_and_tables_are_ignored() {
        let config = parse(
            "auto_play = true\nsomething = 1\n[other]\nkey = 1\n[shared_playback]\nextra = 1",
        );

        assert!(config.auto_play);
    }

    #[test]
    fn the_default_file_has_no_live_values_and_parses_to_the_defaults() {
        let text = default_file();

        assert!(!text.contains(CACHE_DIRECTORY_PLACEHOLDER));
        assert_eq!(text.lines().filter(|line| is_value_line(line)).count(), 0);
        assert_eq!(parse(&text), Config::default());
    }

    #[test]
    fn uncommenting_every_value_line_gives_the_defaults() {
        let uncommented = default_file()
            .lines()
            .map(|line| match line.strip_prefix("# ") {
                Some(rest) if is_value_line(rest) => rest,
                _ => line,
            })
            .collect::<Vec<_>>()
            .join("\n");

        // The empty `disconnect_server_url` loads as written; an empty URL counts as not set.
        let mut expected = Config::default();
        expected.shared_playback.disconnect_server_url = Some(String::new());

        assert_eq!(parse(&uncommented), expected);
    }

    #[test]
    fn a_written_default_file_loads_back_the_same_config() {
        let directory = unique_dir("write-default");
        let path = directory.join("sub").join("config.toml");

        write_default(&path, &non_default_config()).unwrap();

        let loaded = LoadedConfig::load(&path);

        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(loaded.warnings, Vec::<String>::new());
        assert_eq!(loaded.config, non_default_config());
    }

    #[test]
    fn saving_keeps_comments_and_spacing_except_the_changed_lines() {
        let original = r#"# my own notes

max_audio_quality   =   "cd"    # my favourite


cache_ttl_hours = 3
# a stray comment

[shared_playback]
  device_name = "den"   # the living room
"#;

        let text = saved(
            "keeps",
            original,
            &[
                Setting::MaxAudioQuality(AudioQuality::Mp3),
                Setting::CacheTtlHours(7),
                Setting::DeviceName("kitchen".to_string()),
            ],
        );

        let expected = original
            .replace("\"cd\"    # my", "\"mp3\"    # my")
            .replace("cache_ttl_hours = 3", "cache_ttl_hours = 7")
            .replace("\"den\"   # the", "\"kitchen\"   # the");

        assert_eq!(text, expected);
    }

    #[test]
    fn saving_a_commented_default_makes_that_line_live_in_place() {
        let before = default_file();

        let after = saved("in-place", &before, &[Setting::CacheTtlHours(5)]);

        assert_eq!(
            after,
            before.replace("# cache_ttl_hours = 1", "cache_ttl_hours = 5")
        );
    }

    #[test]
    fn a_general_key_is_not_uncommented_inside_another_section() {
        let before = "auto_play = true\n\n[shared_playback]\n# cache_ttl_hours = 1\n";

        let after = saved("other-section", before, &[Setting::CacheTtlHours(5)]);

        assert!(after.ends_with("[shared_playback]\n# cache_ttl_hours = 1\n"));
        assert_eq!(parse(&after).cache_ttl_hours, 5);
    }

    #[test]
    fn saving_no_disconnect_server_url_removes_the_key() {
        let before = "[shared_playback]\ndisconnect_server_url = \"http://localhost:1\"\n";

        let after = saved("url-none", before, &[Setting::DisconnectServerUrl(None)]);

        assert_eq!(after, "[shared_playback]\n");
    }

    #[test]
    fn saving_to_a_missing_file_creates_it_from_the_default_file() {
        let directory = unique_dir("create");
        let path = directory.join("nested").join("config.toml");

        save(&path, &[Setting::CacheTtlHours(2)]).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();

        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(
            text,
            default_file().replace("# cache_ttl_hours = 1", "cache_ttl_hours = 2")
        );
    }

    #[test]
    fn saving_to_a_file_with_invalid_toml_is_refused_and_leaves_it_untouched() {
        let directory = unique_dir("invalid");
        let path = directory.join("config.toml");
        let before = "auto_play = [oops\n# cache_ttl_hours = 1\n";

        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(&path, before).unwrap();

        let result = save(&path, &[Setting::CacheTtlHours(5)]);
        let after = std::fs::read_to_string(&path).unwrap();

        std::fs::remove_dir_all(&directory).unwrap();

        assert!(matches!(result, Err(PlayerError::ConfigFileBroken { .. })));
        assert_eq!(after, before);
    }

    #[test]
    fn unchanged_and_session_only_settings_give_nothing_to_save() {
        let saved = Config::default();
        let edited = Config {
            auto_play: true,
            play_only_selected_track: true,
            ..Config::default()
        };

        assert_eq!(changed_settings(&saved, &saved), Vec::new());
        assert_eq!(changed_settings(&saved, &edited), Vec::new());
    }

    #[test]
    fn every_changed_setting_is_saved_and_an_empty_url_removes_the_key() {
        let mut saved = non_default_config();
        let edited = Config {
            shared_playback: SharedPlayback {
                disconnect_server_url: Some(String::new()),
                ..Config::default().shared_playback
            },
            ..Config::default()
        };

        assert_eq!(
            changed_settings(&saved, &edited),
            [
                Setting::MaxAudioQuality(AudioQuality::HIFI192),
                Setting::UseFileBasedStreaming(false),
                Setting::CacheDirectory(Config::default().cache_directory),
                Setting::CacheTtlHours(1),
                Setting::SharedPlaybackMode(SharedPlaybackMode::None),
                Setting::DeviceName("qobine".to_string()),
                Setting::DisconnectServerUrl(None),
            ]
        );

        saved.shared_playback.disconnect_server_url = None;

        assert!(!changed_settings(&saved, &edited).contains(&Setting::DisconnectServerUrl(None)));
    }
}
