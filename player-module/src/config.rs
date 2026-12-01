use std::{
    ffi::OsString,
    fmt, io,
    path::{Path, PathBuf},
};

use clap::ValueEnum;
use serde::Deserializer;
use toml::Value;

use crate::{AudioQuality, expand_tilde};

/// The top of a generated configuration file, before the first setting.
const HEADER: &str = "\
# qobine configuration
# Lines starting with '#' show the default value. Remove the '#' to change a setting.
# Command line flags override these values for a single run.
# Changes made here need a restart.";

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
}
