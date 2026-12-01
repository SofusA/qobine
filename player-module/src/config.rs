use std::{
    ffi::OsString,
    fmt, io,
    path::{Path, PathBuf},
};

use clap::ValueEnum;
use serde::Deserializer;
use toml::Value;
use toml_edit::{DocumentMut, Item, Table, TableLike};

use crate::{AudioQuality, expand_tilde};

/// The top of a generated configuration file, before the first setting.
const HEADER: &str = "\
# qobine configuration
# Lines starting with '#' show the default value. Remove the '#' to change a setting.
# Command line flags override these values for a single run.
# Changes made here need a restart.";

/// The table holding the shared playback keys.
const SHARED_PLAYBACK_SECTION: &str = "shared_playback";

/// The column where the trailing comment of a `[shared_playback]` value line starts.
const TRAILING_COMMENT_COLUMN: usize = 33;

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
    /// The Disconnect server address; an empty or whitespace-only value counts as not set.
    #[serde(deserialize_with = "deserialize_optional_url")]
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

/// A problem found while loading the configuration file; loading continues with defaults for the
/// affected part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigWarning {
    /// The file exists but could not be read.
    Unreadable { path: PathBuf, reason: String },
    /// The file is not valid TOML.
    InvalidSyntax { path: PathBuf, reason: String },
    /// One section holds a bad value, so only that section uses its defaults; the reason carries
    /// the line number when it is known.
    InvalidSection { section: String, reason: String },
}

/// The outcome of loading the configuration file: the settings, the file state and any warnings.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedConfig {
    pub config: Config,
    pub state: ConfigFileState,
    pub warnings: Vec<ConfigWarning>,
}

/// A saved preference. Session-only settings (`auto_play`, `play_only_selected_track`) are
/// deliberately absent so they can never be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    MaxAudioQuality(AudioQuality),
    UseFileBasedStreaming(bool),
    CacheDirectory(PathBuf),
    CacheTtlHours(u32),
    SharedPlaybackMode(SharedPlaybackMode),
    DeviceName(String),
    /// `None` removes the key, since a blank or absent URL means it is not set.
    DisconnectServerUrl(Option<String>),
}

/// Why the configuration file could not be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigWriteError {
    /// The existing file is unreadable or not valid TOML; it is left untouched.
    Broken { path: PathBuf, reason: String },
    /// Writing failed, for example because of permissions or a full disk.
    Io { path: PathBuf, reason: String },
}

impl Setting {
    /// The table the key lives in: `None` for the top level of the file.
    const fn section(&self) -> Option<&'static str> {
        match self {
            Self::MaxAudioQuality(_)
            | Self::UseFileBasedStreaming(_)
            | Self::CacheDirectory(_)
            | Self::CacheTtlHours(_) => None,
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
            Self::SharedPlaybackMode(_) => "mode",
            Self::DeviceName(_) => "device_name",
            Self::DisconnectServerUrl(_) => "disconnect_server_url",
        }
    }

    /// The value to write, or `None` when the key is to be removed.
    fn value(&self) -> Option<toml_edit::Value> {
        match self {
            Self::MaxAudioQuality(quality) => Some(audio_quality_name(*quality).into()),
            Self::UseFileBasedStreaming(enabled) => Some((*enabled).into()),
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

impl fmt::Display for ConfigWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { path, reason } => write!(
                f,
                "Unable to read config file {}, using defaults: {reason}",
                path.display()
            ),
            Self::InvalidSyntax { path, reason } => write!(
                f,
                "Config file {} is not valid TOML, using defaults: {reason}",
                path.display()
            ),
            Self::InvalidSection { section, reason } => write!(
                f,
                "Invalid {section} in config file, using its defaults: {reason}"
            ),
        }
    }
}

impl fmt::Display for ConfigWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Broken { path, reason } => write!(
                f,
                "Config file {} could not be read or is not valid TOML, settings were not saved: \
                 {reason}",
                path.display()
            ),
            Self::Io { path, reason } => {
                write!(f, "Unable to save config file {}: {reason}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigWriteError {}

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
                vec![ConfigWarning::Unreadable {
                    path: path.to_path_buf(),
                    reason: error.to_string(),
                }],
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
                vec![ConfigWarning::InvalidSyntax {
                    path: path.to_path_buf(),
                    reason: describe(&error, contents),
                }],
            );
        }

        let mut warnings = Vec::new();

        let mut config = toml::from_str::<Config>(contents).unwrap_or_else(|error| {
            warnings.push(ConfigWarning::InvalidSection {
                section: "general settings".to_string(),
                reason: describe(&error, contents),
            });

            Config::default()
        });

        config.shared_playback = match toml::from_str::<SharedPlaybackSection>(contents) {
            Ok(section) => section.shared_playback,
            Err(error) => {
                warnings.push(ConfigWarning::InvalidSection {
                    section: "[shared_playback]".to_string(),
                    reason: describe(&error, contents),
                });

                SharedPlayback::default()
            }
        };

        Self {
            config,
            state: ConfigFileState::Loaded,
            warnings,
        }
    }

    fn defaults(state: ConfigFileState, warnings: Vec<ConfigWarning>) -> Self {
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

/// The full text of a freshly generated configuration file for `config`: every option documented,
/// options at their default commented out as `# key = value` and changed ones written live as
/// `key = value`.
#[must_use]
pub fn render_default(config: &Config) -> String {
    let defaults = Config::default();
    let shared = &config.shared_playback;
    let shared_defaults = &defaults.shared_playback;

    let url = shared
        .disconnect_server_url
        .as_deref()
        .map_or_else(|| toml_string(""), toml_string);

    let mode_line = value_line(
        "mode",
        &toml_string(mode_name(shared.mode)),
        shared.mode == shared_defaults.mode,
    );
    let mode_line = format!(
        "{mode_line}{}# none | connect | disconnect",
        " ".repeat(
            TRAILING_COMMENT_COLUMN
                .saturating_sub(mode_line.chars().count())
                .max(2)
        )
    );

    let sections = [
        HEADER.to_string(),
        setting(
            "# Highest quality to stream: mp3 | cd | hifi96 | hifi192\n\
             # Connect controllers can change this while running; that change is not saved.",
            &value_line(
                "max_audio_quality",
                &toml_string(&audio_quality_name(config.max_audio_quality)),
                config.max_audio_quality == defaults.max_audio_quality,
            ),
        ),
        setting(
            "# Use the file based streaming endpoint (less CPU intensive)",
            &value_line(
                "use_file_based_streaming",
                &Value::from(config.use_file_based_streaming).to_string(),
                config.use_file_based_streaming == defaults.use_file_based_streaming,
            ),
        ),
        setting(
            "# Where cached audio is stored",
            &value_line(
                "cache_directory",
                &toml_string(&config.cache_directory.to_string_lossy()),
                config.cache_directory == defaults.cache_directory,
            ),
        ),
        setting(
            "# Hours before cached audio is deleted. 0 disables cleanup.",
            &value_line(
                "cache_ttl_hours",
                &Value::from(i64::from(config.cache_ttl_hours)).to_string(),
                config.cache_ttl_hours == defaults.cache_ttl_hours,
            ),
        ),
        setting(
            "# Add similar tracks when the queue runs out \
             (starting value; toggles last for the session)",
            &value_line(
                "auto_play",
                &Value::from(config.auto_play).to_string(),
                config.auto_play == defaults.auto_play,
            ),
        ),
        setting(
            "# Pressing Enter on a track plays only that track instead of the rest of the list\n\
             # (starting value; toggles last for the session)",
            &value_line(
                "play_only_selected_track",
                &Value::from(config.play_only_selected_track).to_string(),
                config.play_only_selected_track == defaults.play_only_selected_track,
            ),
        ),
        format!(
            "[shared_playback]\n{mode_line}\n{}\n{}\n\
             # The disconnect password is stored in the app database, set it from preferences\n\
             # or with --disconnect-password / QOBINE_DISCONNECT_PASSWORD.",
            value_line(
                "device_name",
                &toml_string(&shared.device_name),
                shared.device_name == shared_defaults.device_name,
            ),
            value_line(
                "disconnect_server_url",
                &url,
                shared.disconnect_server_url == shared_defaults.disconnect_server_url,
            )
        ),
    ];

    let mut text = sections.join("\n\n");

    text.push('\n');

    text
}

/// Applies `settings` to the file at `path`, keeping its comments and formatting; the file is read
/// again right before writing so hand edits are kept, and a missing file starts from the generated
/// default. A commented-out default such as `# mode = "none"` becomes the live line in place, and
/// a key found nowhere is added to its section. A file that is unreadable or not valid TOML is
/// refused and left untouched.
pub fn save(path: &Path, settings: &[Setting]) -> Result<(), ConfigWriteError> {
    let broken = |reason: String| ConfigWriteError::Broken {
        path: path.to_path_buf(),
        reason,
    };

    let mut text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => render_default(&Config::default()),
        Err(error) => return Err(broken(error.to_string())),
    };

    let mut document = text
        .parse::<DocumentMut>()
        .map_err(|error| broken(error.to_string()))?;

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
        apply(&mut document, setting).map_err(&broken)?;
    }

    write_atomic(path, &document.to_string())
}

/// Writes a freshly generated file for `config` to `path`, creating missing parent directories.
/// An existing file is overwritten without being checked, so callers only use it for a missing one.
pub fn write_default(path: &Path, config: &Config) -> Result<(), ConfigWriteError> {
    write_atomic(path, &render_default(config))
}

/// A setting block: its description comment lines directly above its value line.
fn setting(description: &str, line: &str) -> String {
    format!("{description}\n{line}")
}

/// A value line: `# key = value` when it is the default, so it can be uncommented, else live.
fn value_line(key: &str, value: &str, is_default: bool) -> String {
    if is_default {
        format!("# {key} = {value}")
    } else {
        format!("{key} = {value}")
    }
}

/// A string as a TOML basic or literal string, quoted and escaped by the `toml` crate.
fn toml_string(value: &str) -> String {
    Value::from(value).to_string()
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

fn deserialize_optional_url<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let url = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;

    Ok(url.filter(|url| !url.trim().is_empty()))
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

/// The text with the first `# key = …` line of `section` made live by dropping its `# `, so the
/// key stays under its description and keeps any trailing comment; `None` when there is no such
/// line. Other sections and description comments are never touched.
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
fn write_atomic(path: &Path, contents: &str) -> Result<(), ConfigWriteError> {
    let io_error = |error: io::Error| ConfigWriteError::Io {
        path: path.to_path_buf(),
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

    fn parse(input: &str) -> Config {
        let loaded = LoadedConfig::parse(input, Path::new("config.toml"));

        assert_eq!(loaded.warnings, []);

        loaded.config
    }

    fn absolute_dir() -> PathBuf {
        std::env::temp_dir().join("xdg-config")
    }

    fn home_dir() -> PathBuf {
        std::env::temp_dir().join("home")
    }

    fn home_based_path() -> PathBuf {
        home_dir()
            .join(".config")
            .join("qobine")
            .join("config.toml")
    }

    fn parse_loaded(input: &str) -> LoadedConfig {
        LoadedConfig::parse(input, Path::new("config.toml"))
    }

    fn section_warning(section: &str, warnings: &[ConfigWarning]) -> bool {
        warnings.iter().any(
            |warning| matches!(warning, ConfigWarning::InvalidSection { section: name, .. } if name == section),
        )
    }

    fn unique_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("qobine-config-{name}-{}", std::process::id()))
    }

    fn reason_of(warning: &ConfigWarning) -> &str {
        match warning {
            ConfigWarning::Unreadable { reason, .. }
            | ConfigWarning::InvalidSyntax { reason, .. }
            | ConfigWarning::InvalidSection { reason, .. } => reason,
        }
    }

    fn is_value_line(line: &str) -> bool {
        let Some((key, _)) = line.split_once(" = ") else {
            return false;
        };

        !key.is_empty() && key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
    }

    fn uncomment(text: &str) -> String {
        let mut lines: Vec<&str> = text
            .lines()
            .map(|line| match line.strip_prefix("# ") {
                Some(rest) if is_value_line(rest) => rest,
                _ => line,
            })
            .collect();

        lines.push("");

        lines.join("\n")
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

    fn temp_config(name: &str, contents: &str) -> PathBuf {
        let directory = unique_dir(name);

        std::fs::create_dir_all(&directory).unwrap();

        let path = directory.join("config.toml");

        std::fs::write(&path, contents).unwrap();

        path
    }

    fn remove_dir_of(path: &Path) {
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Saves `settings` into a new file holding `contents` and returns its text afterwards.
    fn saved(name: &str, contents: &str, settings: &[Setting]) -> String {
        let path = temp_config(name, contents);

        save(&path, settings).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();

        remove_dir_of(&path);

        text
    }

    fn default_text() -> String {
        render_default(&Config::default())
    }

    #[test]
    fn defaults_match_the_database_defaults() {
        let config = Config::default();

        assert_eq!(config.max_audio_quality, AudioQuality::HIFI192);
        assert!(!config.use_file_based_streaming);
        assert_eq!(
            config.cache_directory,
            std::env::temp_dir().join("qobine-cache")
        );
        assert_eq!(config.cache_ttl_hours, 1);
        assert!(!config.auto_play);
        assert!(!config.play_only_selected_track);
        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::None);
        assert_eq!(config.shared_playback.device_name, "qobine");
        assert_eq!(config.shared_playback.disconnect_server_url, None);
    }

    #[test]
    fn an_empty_file_deserializes_to_the_defaults() {
        assert_eq!(parse(""), Config::default());
    }

    #[test]
    fn missing_keys_take_the_defaults() {
        let config = parse("auto_play = true\n[shared_playback]\nmode = \"connect\"");

        assert!(config.auto_play);
        assert_eq!(config.cache_ttl_hours, 1);
        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::Connect);
        assert_eq!(config.shared_playback.device_name, "qobine");
    }

    #[test]
    fn every_quality_spelling_parses() {
        let cases = [
            ("mp3", AudioQuality::Mp3),
            ("cd", AudioQuality::CD),
            ("hifi96", AudioQuality::HIFI96),
            ("hifi192", AudioQuality::HIFI192),
        ];

        for (spelling, expected) in cases {
            let config = parse(&format!("max_audio_quality = \"{spelling}\""));

            assert_eq!(config.max_audio_quality, expected);
        }
    }

    #[test]
    fn quality_spellings_are_case_insensitive() {
        let config = parse("max_audio_quality = \"HIFI96\"");

        assert_eq!(config.max_audio_quality, AudioQuality::HIFI96);
    }

    #[test]
    fn an_unknown_quality_spelling_is_a_warning() {
        let loaded = parse_loaded("max_audio_quality = \"lossless\"");

        assert!(section_warning("general settings", &loaded.warnings));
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
            let config = parse(&format!("max_audio_quality = \"{name}\""));

            assert_eq!(config.max_audio_quality, quality);
        }
    }

    #[test]
    fn shared_playback_modes_parse() {
        let cases = [
            ("none", SharedPlaybackMode::None),
            ("connect", SharedPlaybackMode::Connect),
            ("disconnect", SharedPlaybackMode::Disconnect),
        ];

        for (spelling, expected) in cases {
            let config = parse(&format!("[shared_playback]\nmode = \"{spelling}\""));

            assert_eq!(config.shared_playback.mode, expected);
        }
    }

    #[test]
    fn an_unknown_shared_playback_mode_is_a_warning() {
        let loaded = parse_loaded("[shared_playback]\nmode = \"both\"");

        assert!(section_warning("[shared_playback]", &loaded.warnings));
    }

    #[test]
    fn an_empty_or_blank_disconnect_server_url_loads_as_none() {
        for url in ["", "   "] {
            let config = parse(&format!(
                "[shared_playback]\ndisconnect_server_url = \"{url}\""
            ));

            assert_eq!(config.shared_playback.disconnect_server_url, None);
        }
    }

    #[test]
    fn a_tilde_in_the_cache_directory_is_expanded() {
        let config = parse("cache_directory = \"~/music-cache\"");

        if let Some(home) = dirs::home_dir() {
            assert_eq!(config.cache_directory, home.join("music-cache"));
        } else {
            assert_eq!(config.cache_directory, PathBuf::from("~/music-cache"));
        }
    }

    #[test]
    fn a_cache_directory_without_a_tilde_is_kept() {
        let config = parse("cache_directory = \"/var/cache/qobine\"");

        assert_eq!(config.cache_directory, PathBuf::from("/var/cache/qobine"));
    }

    #[test]
    fn xdg_config_home_wins_when_set() {
        let path = resolve_config_path(Some(absolute_dir().into_os_string()), Some(home_dir()));

        assert_eq!(
            path,
            Some(absolute_dir().join("qobine").join("config.toml"))
        );
    }

    #[test]
    fn an_empty_xdg_config_home_falls_back_to_home() {
        let path = resolve_config_path(Some(OsString::new()), Some(home_dir()));

        assert_eq!(path, Some(home_based_path()));
    }

    #[test]
    fn a_relative_xdg_config_home_falls_back_to_home() {
        let path = resolve_config_path(Some(OsString::from("relative/config")), Some(home_dir()));

        assert_eq!(path, Some(home_based_path()));
    }

    #[test]
    fn no_xdg_config_home_uses_home() {
        assert_eq!(
            resolve_config_path(None, Some(home_dir())),
            Some(home_based_path())
        );
    }

    #[test]
    fn no_xdg_config_home_and_no_home_gives_no_path() {
        assert_eq!(resolve_config_path(None, None), None);
    }

    #[test]
    fn xdg_config_home_is_used_even_without_a_home_directory() {
        let path = resolve_config_path(Some(absolute_dir().into_os_string()), None);

        assert_eq!(
            path,
            Some(absolute_dir().join("qobine").join("config.toml"))
        );
    }

    #[test]
    fn a_missing_file_gives_defaults_without_warnings() {
        let path = unique_dir("missing").join("config.toml");

        let loaded = LoadedConfig::load(&path);

        assert_eq!(loaded.config, Config::default());
        assert_eq!(loaded.state, ConfigFileState::Missing);
        assert_eq!(loaded.warnings, []);
    }

    #[test]
    fn an_unreadable_path_gives_defaults_and_a_broken_state() {
        let loaded = LoadedConfig::load(&std::env::temp_dir());

        assert_eq!(loaded.config, Config::default());
        assert_eq!(loaded.state, ConfigFileState::Broken);
        assert!(matches!(
            loaded.warnings.as_slice(),
            [ConfigWarning::Unreadable { .. }]
        ));
    }

    #[test]
    fn invalid_syntax_gives_defaults_and_a_broken_state() {
        let loaded = parse_loaded("auto_play = [oops");

        assert_eq!(loaded.config, Config::default());
        assert_eq!(loaded.state, ConfigFileState::Broken);
        assert!(matches!(
            loaded.warnings.as_slice(),
            [ConfigWarning::InvalidSyntax { .. }]
        ));
    }

    #[test]
    fn a_bad_general_value_only_resets_the_general_settings() {
        let loaded = parse_loaded(
            "cache_ttl_hours = \"abc\"\nauto_play = true\n[shared_playback]\nmode = \"connect\"",
        );

        assert_eq!(loaded.state, ConfigFileState::Loaded);
        assert_eq!(loaded.config.cache_ttl_hours, 1);
        assert!(!loaded.config.auto_play);
        assert_eq!(
            loaded.config.shared_playback.mode,
            SharedPlaybackMode::Connect
        );
        assert_eq!(loaded.warnings.len(), 1);
        assert!(section_warning("general settings", &loaded.warnings));
    }

    #[test]
    fn a_bad_shared_playback_only_resets_that_section() {
        let loaded = parse_loaded("auto_play = true\n[shared_playback]\nmode = \"both\"");

        assert_eq!(loaded.state, ConfigFileState::Loaded);
        assert!(loaded.config.auto_play);
        assert_eq!(loaded.config.shared_playback, SharedPlayback::default());
        assert_eq!(loaded.warnings.len(), 1);
        assert!(section_warning("[shared_playback]", &loaded.warnings));
    }

    #[test]
    fn a_shared_playback_that_is_not_a_table_falls_back() {
        let loaded = parse_loaded("shared_playback = 5");

        assert_eq!(loaded.config.shared_playback, SharedPlayback::default());
        assert!(section_warning("[shared_playback]", &loaded.warnings));
    }

    #[test]
    fn unknown_keys_and_tables_are_ignored() {
        let loaded = parse_loaded(
            r#"
auto_play = true
something = 1

[something_else]
key = "value"

[shared_playback]
extra = true
"#,
        );

        assert_eq!(loaded.state, ConfigFileState::Loaded);
        assert!(loaded.config.auto_play);
        assert_eq!(loaded.warnings, []);
    }

    #[test]
    fn a_valid_full_file_loads_without_warnings() {
        let loaded = parse_loaded(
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

        assert_eq!(loaded.state, ConfigFileState::Loaded);
        assert_eq!(loaded.warnings, []);
        assert_eq!(
            loaded.config,
            Config {
                max_audio_quality: AudioQuality::CD,
                use_file_based_streaming: true,
                cache_directory: PathBuf::from("/var/cache/qobine"),
                cache_ttl_hours: 5,
                auto_play: true,
                play_only_selected_track: true,
                shared_playback: SharedPlayback {
                    mode: SharedPlaybackMode::Disconnect,
                    device_name: "kitchen".to_string(),
                    disconnect_server_url: Some("http://localhost:1".to_string()),
                },
            }
        );
    }

    #[test]
    fn loading_a_real_file_matches_parsing_its_contents() {
        let directory = unique_dir("roundtrip");
        let path = directory.join("config.toml");
        let contents = "auto_play = true\ncache_ttl_hours = \"abc\"";

        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(&path, contents).unwrap();

        let loaded = LoadedConfig::load(&path);

        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(loaded, LoadedConfig::parse(contents, &path));
        assert_eq!(loaded.state, ConfigFileState::Loaded);
    }

    #[test]
    fn warnings_describe_the_problem_and_where_it_is() {
        let path = PathBuf::from("some").join("config.toml");
        let shown = path.display().to_string();

        let unreadable = ConfigWarning::Unreadable {
            path: path.clone(),
            reason: "denied".to_string(),
        };
        let syntax = ConfigWarning::InvalidSyntax {
            path,
            reason: "bad".to_string(),
        };
        let section = ConfigWarning::InvalidSection {
            section: "[shared_playback]".to_string(),
            reason: "expected a table".to_string(),
        };

        assert_eq!(
            unreadable.to_string(),
            format!("Unable to read config file {shown}, using defaults: denied")
        );
        assert_eq!(
            syntax.to_string(),
            format!("Config file {shown} is not valid TOML, using defaults: bad")
        );
        assert_eq!(
            section.to_string(),
            "Invalid [shared_playback] in config file, using its defaults: expected a table"
        );
    }

    #[test]
    fn a_syntax_error_reports_its_line() {
        let loaded = parse_loaded("auto_play = true\ncache_ttl_hours == 1\n");

        assert_eq!(loaded.warnings.len(), 1);

        let warning = loaded.warnings.first().unwrap();

        assert!(reason_of(warning).starts_with("line 2: "));
        assert!(
            warning
                .to_string()
                .contains("is not valid TOML, using defaults: line 2: ")
        );
    }

    #[test]
    fn a_bad_general_value_reports_its_line() {
        let loaded = parse_loaded("auto_play = true\ncache_ttl_hours = \"abc\"\n");

        assert_eq!(loaded.warnings.len(), 1);

        let warning = loaded.warnings.first().unwrap();

        assert!(reason_of(warning).starts_with("line 2: "));
    }

    #[test]
    fn a_bad_shared_playback_value_reports_its_line() {
        let loaded = parse_loaded("auto_play = true\n\n[shared_playback]\nmode = \"both\"\n");

        assert_eq!(loaded.warnings.len(), 1);

        let warning = loaded.warnings.first().unwrap();

        assert!(section_warning("[shared_playback]", &loaded.warnings));
        assert!(reason_of(warning).starts_with("line 4: "));
    }

    #[test]
    fn two_bad_sections_give_two_warnings() {
        let loaded = parse_loaded(
            r#"
cache_ttl_hours = "abc"

[shared_playback]
mode = "both"
"#,
        );

        assert_eq!(loaded.state, ConfigFileState::Loaded);
        assert_eq!(loaded.warnings.len(), 2);
        assert!(section_warning("general settings", &loaded.warnings));
        assert!(section_warning("[shared_playback]", &loaded.warnings));
        assert_eq!(loaded.config, Config::default());
    }

    #[test]
    fn the_default_render_parses_to_the_defaults() {
        let loaded = parse_loaded(&render_default(&Config::default()));

        assert_eq!(loaded.warnings, []);
        assert_eq!(loaded.state, ConfigFileState::Loaded);
        assert_eq!(loaded.config, Config::default());
    }

    #[test]
    fn the_default_render_has_no_live_values() {
        let text = render_default(&Config::default());

        assert_eq!(text.lines().filter(|line| is_value_line(line)).count(), 0);
        assert!(text.lines().any(|line| line == "[shared_playback]"));
    }

    #[test]
    fn a_non_default_config_renders_live_and_round_trips() {
        let config = non_default_config();

        let text = render_default(&config);
        let loaded = parse_loaded(&text);

        assert_eq!(loaded.warnings, []);
        assert_eq!(loaded.config, config);
        assert_eq!(text.lines().filter(|line| is_value_line(line)).count(), 9);
    }

    #[test]
    fn uncommenting_every_value_line_gives_the_defaults() {
        let loaded = parse_loaded(&uncomment(&render_default(&Config::default())));

        assert_eq!(loaded.warnings, []);
        assert_eq!(loaded.state, ConfigFileState::Loaded);

        assert_eq!(loaded.config, Config::default());
    }

    #[test]
    fn a_single_changed_field_renders_exactly_one_live_line() {
        let config = Config {
            cache_ttl_hours: 5,
            ..Config::default()
        };

        let text = render_default(&config);
        let live: Vec<&str> = text.lines().filter(|line| is_value_line(line)).collect();

        assert_eq!(live, ["cache_ttl_hours = 5"]);
        assert_eq!(parse_loaded(&text).config, config);
    }

    #[test]
    fn the_render_ends_with_one_newline_and_has_no_trailing_whitespace() {
        for config in [Config::default(), non_default_config()] {
            let text = render_default(&config);

            assert!(text.ends_with('\n'));
            assert!(!text.ends_with("\n\n"));
            assert!(text.lines().all(|line| line == line.trim_end()));
        }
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
        let before = default_text();

        let after = saved("in-place", &before, &[Setting::CacheTtlHours(5)]);

        assert_eq!(
            after,
            before.replace("# cache_ttl_hours = 1", "cache_ttl_hours = 5")
        );
        assert_eq!(after.lines().count(), before.lines().count());
        assert!(after.contains(
            "# Hours before cached audio is deleted. 0 disables cleanup.\ncache_ttl_hours = 5\n"
        ));

        let loaded = parse_loaded(&after);

        assert_eq!(loaded.warnings, []);
        assert_eq!(loaded.config.cache_ttl_hours, 5);
    }

    #[test]
    fn saving_the_mode_keeps_its_trailing_comment() {
        let after = saved(
            "mode",
            &default_text(),
            &[Setting::SharedPlaybackMode(SharedPlaybackMode::Connect)],
        );

        let line = after
            .lines()
            .find(|line| line.starts_with("mode = "))
            .unwrap();

        assert!(line.starts_with("mode = \"connect\""));
        assert!(line.ends_with("# none | connect | disconnect"));
        assert!(!after.contains("# mode = "));
        assert_eq!(
            parse_loaded(&after).config.shared_playback.mode,
            SharedPlaybackMode::Connect
        );
    }

    #[test]
    fn a_general_key_is_not_uncommented_inside_another_section() {
        for header in ["[other]", "[shared_playback]"] {
            let before = format!("auto_play = true\n\n{header}\n# cache_ttl_hours = 1\n");

            let after = saved("other-section", &before, &[Setting::CacheTtlHours(5)]);

            let live = after.find("\ncache_ttl_hours = 5").unwrap();

            assert!(live < after.find(header).unwrap());
            assert!(after.ends_with(&format!("{header}\n# cache_ttl_hours = 1\n")));
            assert_eq!(parse_loaded(&after).config.cache_ttl_hours, 5);
        }
    }

    #[test]
    fn a_missing_shared_playback_section_is_created() {
        let after = saved(
            "no-section",
            "auto_play = true\n",
            &[Setting::DeviceName("den".to_string())],
        );

        assert!(after.contains("[shared_playback]\ndevice_name = \"den\"\n"));

        let loaded = parse_loaded(&after);

        assert!(loaded.config.auto_play);
        assert_eq!(loaded.config.shared_playback.device_name, "den");
    }

    #[test]
    fn a_missing_key_is_inserted_into_an_existing_section() {
        let after = saved(
            "insert",
            "[shared_playback]\nmode = \"connect\"\n",
            &[Setting::DeviceName("den".to_string())],
        );

        let shared = parse_loaded(&after).config.shared_playback;

        assert_eq!(shared.mode, SharedPlaybackMode::Connect);
        assert_eq!(shared.device_name, "den");
    }

    #[test]
    fn saving_no_disconnect_server_url_removes_the_live_key() {
        let before = "[shared_playback]\ndisconnect_server_url = \"http://localhost:1\"\n";

        let after = saved("url-none", before, &[Setting::DisconnectServerUrl(None)]);

        assert_eq!(after, "[shared_playback]\n");
        assert_eq!(
            parse_loaded(&after)
                .config
                .shared_playback
                .disconnect_server_url,
            None
        );
    }

    #[test]
    fn saving_no_disconnect_server_url_leaves_a_file_without_it_alone() {
        let before = default_text();

        let after = saved(
            "url-none-default",
            &before,
            &[Setting::DisconnectServerUrl(None)],
        );

        assert_eq!(after, before);
    }

    #[test]
    fn saving_a_disconnect_server_url_writes_it() {
        let after = saved(
            "url-some",
            &default_text(),
            &[Setting::DisconnectServerUrl(Some(
                "http://localhost:1".to_string(),
            ))],
        );

        assert_eq!(
            parse_loaded(&after)
                .config
                .shared_playback
                .disconnect_server_url,
            Some("http://localhost:1".to_string())
        );
    }

    #[test]
    fn saving_to_a_missing_file_creates_it_and_its_parent_directories() {
        let directory = unique_dir("create");
        let path = directory.join("nested").join("config.toml");

        save(&path, &[Setting::CacheTtlHours(2)]).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();

        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(
            text,
            default_text().replace("# cache_ttl_hours = 1", "cache_ttl_hours = 2")
        );
    }

    #[test]
    fn saving_to_a_file_with_invalid_toml_is_refused_and_leaves_it_untouched() {
        let before = "auto_play = [oops\n# cache_ttl_hours = 1\n";
        let path = temp_config("invalid", before);

        let result = save(&path, &[Setting::CacheTtlHours(5)]);

        let after = std::fs::read_to_string(&path).unwrap();

        remove_dir_of(&path);

        assert!(matches!(result, Err(ConfigWriteError::Broken { .. })));
        assert_eq!(after, before);
    }

    #[test]
    fn saving_to_an_unreadable_path_is_refused() {
        let result = save(&std::env::temp_dir(), &[Setting::CacheTtlHours(5)]);

        assert!(matches!(result, Err(ConfigWriteError::Broken { .. })));
    }

    #[test]
    fn saving_a_shared_playback_that_is_not_a_table_is_refused() {
        let before = "shared_playback = 5\n";
        let path = temp_config("not-a-table", before);

        let result = save(&path, &[Setting::DeviceName("den".to_string())]);

        let after = std::fs::read_to_string(&path).unwrap();

        remove_dir_of(&path);

        assert!(matches!(result, Err(ConfigWriteError::Broken { .. })));
        assert_eq!(after, before);
    }

    #[test]
    fn a_default_file_loads_back_the_same_config_without_warnings() {
        let directory = unique_dir("write-default");
        let path = directory.join("sub").join("config.toml");
        let config = non_default_config();

        write_default(&path, &config).unwrap();

        let loaded = LoadedConfig::load(&path);

        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(loaded.warnings, []);
        assert_eq!(loaded.state, ConfigFileState::Loaded);
        assert_eq!(loaded.config, config);
    }

    #[test]
    fn values_needing_escapes_round_trip() {
        let after = saved(
            "escapes",
            &default_text(),
            &[
                Setting::CacheDirectory(PathBuf::from("C:\\music\\cache")),
                Setting::DeviceName("kit\"chen".to_string()),
            ],
        );

        let loaded = parse_loaded(&after);

        assert_eq!(loaded.warnings, []);
        assert_eq!(
            loaded.config.cache_directory,
            PathBuf::from("C:\\music\\cache")
        );
        assert_eq!(loaded.config.shared_playback.device_name, "kit\"chen");
    }

    #[test]
    fn several_settings_in_one_save_all_apply() {
        let after = saved(
            "several",
            &default_text(),
            &[
                Setting::MaxAudioQuality(AudioQuality::HIFI96),
                Setting::UseFileBasedStreaming(true),
                Setting::CacheDirectory(PathBuf::from("/var/cache/qobine")),
                Setting::CacheTtlHours(0),
                Setting::SharedPlaybackMode(SharedPlaybackMode::Disconnect),
                Setting::DeviceName("den".to_string()),
                Setting::DisconnectServerUrl(Some("http://localhost:1".to_string())),
            ],
        );

        let loaded = parse_loaded(&after);

        assert_eq!(loaded.warnings, []);
        assert_eq!(
            loaded.config,
            Config {
                max_audio_quality: AudioQuality::HIFI96,
                use_file_based_streaming: true,
                cache_directory: PathBuf::from("/var/cache/qobine"),
                cache_ttl_hours: 0,
                shared_playback: SharedPlayback {
                    mode: SharedPlaybackMode::Disconnect,
                    device_name: "den".to_string(),
                    disconnect_server_url: Some("http://localhost:1".to_string()),
                },
                ..Config::default()
            }
        );
        assert_eq!(after.lines().filter(|line| is_value_line(line)).count(), 7);
    }

    #[test]
    fn no_temporary_file_is_left_after_saving() {
        let path = temp_config("no-tmp", &default_text());

        save(&path, &[Setting::CacheTtlHours(5)]).unwrap();
        write_default(&path, &Config::default()).unwrap();

        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();

        remove_dir_of(&path);

        assert_eq!(names, [OsString::from("config.toml")]);
    }

    #[test]
    fn write_errors_describe_the_problem_and_the_file() {
        let path = PathBuf::from("some").join("config.toml");
        let shown = path.display().to_string();

        let broken = ConfigWriteError::Broken {
            path: path.clone(),
            reason: "bad".to_string(),
        };
        let io = ConfigWriteError::Io {
            path,
            reason: "denied".to_string(),
        };

        assert_eq!(
            broken.to_string(),
            format!(
                "Config file {shown} could not be read or is not valid TOML, \
                 settings were not saved: bad"
            )
        );
        assert_eq!(
            io.to_string(),
            format!("Unable to save config file {shown}: denied")
        );
    }
}
