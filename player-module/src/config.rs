use std::{ffi::OsString, path::PathBuf};

use clap::ValueEnum;
use serde::Deserializer;

use crate::{AudioQuality, expand_tilde};

/// User preferences read from the configuration file; keys missing from the file take the defaults below.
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
    pub shared_playback: SharedPlayback,
}

/// The `[shared_playback]` section: which shared playback mode to run and how to reach it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct SharedPlayback {
    pub mode: SharedPlaybackMode,
    pub device_name: String,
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

/// The configuration file path, using the real `XDG_CONFIG_HOME` and home directory; `None` when neither is available.
#[must_use]
pub fn config_path() -> Option<PathBuf> {
    resolve_config_path(std::env::var_os("XDG_CONFIG_HOME"), dirs::home_dir())
}

/// The CLI spelling of an audio quality (`mp3`, `cd`, `hifi96`, `hifi192`), which is also how the configuration file writes it.
#[must_use]
pub fn audio_quality_name(quality: AudioQuality) -> String {
    quality.to_possible_value().map_or_else(
        || quality.to_label_str().to_string(),
        |value| value.get_name().to_string(),
    )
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

#[allow(clippy::unwrap_used)]
#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(input)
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
        assert_eq!(parse("").unwrap(), Config::default());
    }

    #[test]
    fn missing_keys_take_the_defaults() {
        let config = parse("auto_play = true\n[shared_playback]\nmode = \"connect\"").unwrap();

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
            let config = parse(&format!("max_audio_quality = \"{spelling}\"")).unwrap();

            assert_eq!(config.max_audio_quality, expected);
        }
    }

    #[test]
    fn quality_spellings_are_case_insensitive() {
        let config = parse("max_audio_quality = \"HIFI96\"").unwrap();

        assert_eq!(config.max_audio_quality, AudioQuality::HIFI96);
    }

    #[test]
    fn an_unknown_quality_spelling_is_an_error() {
        assert!(parse("max_audio_quality = \"lossless\"").is_err());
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
            let config = parse(&format!("max_audio_quality = \"{name}\"")).unwrap();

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
            let config = parse(&format!("[shared_playback]\nmode = \"{spelling}\"")).unwrap();

            assert_eq!(config.shared_playback.mode, expected);
        }
    }

    #[test]
    fn an_unknown_shared_playback_mode_is_an_error() {
        assert!(parse("[shared_playback]\nmode = \"both\"").is_err());
    }

    #[test]
    fn a_tilde_in_the_cache_directory_is_expanded() {
        let config = parse("cache_directory = \"~/music-cache\"").unwrap();

        if let Some(home) = dirs::home_dir() {
            assert_eq!(config.cache_directory, home.join("music-cache"));
        } else {
            assert_eq!(config.cache_directory, PathBuf::from("~/music-cache"));
        }
    }

    #[test]
    fn a_cache_directory_without_a_tilde_is_kept() {
        let config = parse("cache_directory = \"/var/cache/qobine\"").unwrap();

        assert_eq!(config.cache_directory, PathBuf::from("/var/cache/qobine"));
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
}
