use clap::{Args, Subcommand};
use player_module::{
    AppResult, AudioQuality,
    client::StreamClient,
    config::{
        Config, ConfigFileState, LoadedConfig, Setting, SharedPlayback, SharedPlaybackMode,
        config_path, save, write_default,
    },
    database::{Configuration, Database},
    notification::NotificationBroadcast,
    player::Player,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_schedule::{Job, every};

#[derive(Args, Debug)]
pub struct SharedArgs {
    #[clap(long)]
    /// Directory where cached audio is stored, overriding the config file for this run
    pub audio_cache: Option<PathBuf>,

    #[clap(long)]
    /// Time-to-live for cached audio, in hours, overriding the config file for this run
    pub audio_cache_time_to_live: Option<u32>,

    #[clap(short, long)]
    /// Provide max audio quality, overriding the config file for this run
    pub max_audio_quality: Option<AudioQuality>,

    #[clap(long)]
    /// Use provided device for audio output, instead of default.
    /// Use list-devices for output device list
    pub output_device_id: Option<String>,

    /// Use the file based streaming endpoint instead endpoint from web player, less CPU intense.
    /// Forces it on for this run; leave it out to use the config file
    #[clap(long, default_value_t = false)]
    pub file_based_streaming: bool,
}

#[derive(Args, Debug)]
pub struct ConnectArgs {
    /// Enable Qobuz connect
    #[clap(long, conflicts_with = "disconnect_device_name")]
    pub connect: bool,

    #[clap(flatten)]
    pub name_args: ConnectNameArgs,
}

#[derive(Args, Debug)]
pub struct RfidArgs {
    #[clap(long)]
    /// Use other qobine-web for rfid database
    pub rfid_server_base_address: Option<String>,

    #[clap(long)]
    /// Secret for optional qobine rfid server
    pub rfid_server_secret: Option<String>,
}

#[derive(Args, Debug)]
pub struct ConnectNameArgs {
    #[clap(long, default_value = "qobine")]
    pub connect_name: String,

    #[clap(long, default_value_t = 39621)]
    /// Port the Qobuz apps reach qobine on over the LAN
    pub connect_port: u16,
}

#[derive(Args, Debug)]
pub struct GpioArgs {
    #[clap(long, default_value_t = false)]
    /// Enable gpio interface for raspberry pi. Pin 16 (gpio-23) will be high when playing
    pub gpio: bool,
}

#[derive(Args, Debug)]
pub struct DelayArgs {
    #[clap(long)]
    /// Delay playback when changing state from paused to playing in milliseconds
    pub state_change_delay_ms: Option<u64>,

    #[clap(long)]
    /// Delay playback when changing sample rate in milliseconds
    pub sample_rate_change_delay_ms: Option<u64>,
}

#[derive(Args, Debug)]
#[allow(clippy::struct_field_names)]
pub struct DisconnectArgs {
    /// Disconnect device name
    #[clap(long)]
    disconnect_device_name: Option<String>,

    /// Disconnect password
    #[clap(long)]
    disconnect_password: Option<String>,

    /// Disconnect server url
    #[clap(long)]
    disconnect_server_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ParsedDisconnect {
    pub device_name: String,
    pub password: String,
    pub server_url: String,
}

impl TryFrom<DisconnectArgs> for Option<ParsedDisconnect> {
    type Error = &'static str;

    fn try_from(args: DisconnectArgs) -> Result<Self, Self::Error> {
        match (
            args.disconnect_device_name,
            args.disconnect_password,
            args.disconnect_server_url,
        ) {
            (None, None, None) => Ok(None),

            (Some(device_name), Some(password), Some(server_url)) => Ok(Some(ParsedDisconnect {
                device_name,
                password,
                server_url,
            })),

            _ => Err(
                "disconnect-device-name, disconnect-password and disconnect-server-url must all be provided",
            ),
        }
    }
}

#[must_use]
pub fn parse_disconnect_args(args: DisconnectArgs) -> Option<ParsedDisconnect> {
    Option::<ParsedDisconnect>::try_from(args).unwrap_or_else(|msg| {
        eprintln!("{msg}");
        None
    })
}

#[derive(Subcommand, Debug)]
pub enum SharedCommands {
    /// Authenticate with Qobuz via browser
    Login,

    /// Logout from Qobuz
    Logout,

    /// Persistently set the maximum audio quality
    SetMaxAudioQuality {
        #[clap(value_enum)]
        quality: AudioQuality,
    },
}

pub async fn handle_shared_commands(
    command: SharedCommands,
    database: &Arc<Database>,
) -> AppResult<()> {
    match command {
        SharedCommands::Login => {
            let (_client, oauth_result) = StreamClient::new_with_oauth_login(
                AudioQuality::Mp3,
                false,
                true,
                database.clone(),
            )
            .await?;

            database.set_credentials(Some(oauth_result.into())).await?;
            println!("Login successful!");
            Ok(())
        }
        SharedCommands::Logout => {
            database.clear_user_auth_token().await?;
            println!("Logout successful!");
            Ok(())
        }
        SharedCommands::SetMaxAudioQuality { quality } => {
            database.set_max_audio_quality(quality).await?;

            println!("Max audio quality saved.");
            Ok(())
        }
    }
}

pub async fn get_client(
    database: &Arc<Database>,
    max_audio_quality: AudioQuality,
    file_based_streaming: bool,
    headless: bool,
) -> AppResult<StreamClient> {
    let database_credentials = database.get_credentials().await?;

    let client = if let Some(credentials) = database_credentials {
        StreamClient::new(
            Some(credentials),
            max_audio_quality,
            file_based_streaming,
            database.clone(),
        )
    } else {
        let (client, oauth_result) = StreamClient::new_with_oauth_login(
            max_audio_quality,
            file_based_streaming,
            headless,
            database.clone(),
        )
        .await?;

        database.set_credentials(Some(oauth_result.into())).await?;

        client
    };

    Ok(client)
}

pub fn spawn_clean_up(database: Arc<Database>, audio_cache_time_to_live: u32) {
    if audio_cache_time_to_live != 0 {
        let clean_up_schedule = every(1).hour().perform(move || {
            let database = database.clone();
            async move {
                if let Ok(deleted_paths) = database
                    .clean_up_cache_entries(time::Duration::hours(audio_cache_time_to_live.into()))
                    .await
                {
                    for path in deleted_paths {
                        _ = tokio::fs::remove_file(path.as_path()).await;
                    }
                }
            }
        });

        tokio::spawn(clean_up_schedule);
    }
}

pub fn spawn_clean_up_mut(
    database: Arc<Database>,
    initial_ttl: Option<u32>,
    mut ttl_rx: mpsc::UnboundedReceiver<u32>,
) {
    tokio::spawn(async move {
        let mut ttl = initial_ttl.unwrap_or(0);
        let mut ttl_rx_closed = false;

        let mut interval = tokio::time::interval(Duration::from_hours(1));

        loop {
            tokio::select! {
                new_ttl = ttl_rx.recv(), if !ttl_rx_closed => {
                    match new_ttl {
                        Some(new_ttl) => {
                            ttl = new_ttl;
                        }

                        None => {
                            ttl_rx_closed = true;
                        }
                    }
                }

                _ = interval.tick() => {
                    if ttl == 0 {
                        continue;
                    }

                    match database
                        .clean_up_cache_entries(time::Duration::hours(ttl.into()))
                        .await
                    {
                        Ok(deleted_paths) => {
                            for path in deleted_paths {
                                let _ = tokio::fs::remove_file(&path).await;
                            }
                        }

                        Err(err) => {
                            tracing::error!("Failed to clean up cache entries: {err:?}");
                        }
                    }
                }
            }
        }
    });
}

pub async fn create_player(
    config: &Config,
    database: Arc<Database>,
    client: Arc<StreamClient>,
    broadcast: Arc<NotificationBroadcast>,
    state_change_delay_ms: Option<u64>,
    sample_rate_change_delay_ms: Option<u64>,
    output_device_id: Option<String>,
) -> AppResult<Player> {
    let tracklist = database.get_tracklist().await.unwrap_or_default();
    let configuration = database.get_configuration().await?;

    let state_change_delay = state_change_delay_ms.map(Duration::from_millis);
    let sample_rate_change_delay = sample_rate_change_delay_ms.map(Duration::from_millis);

    let player = Player::new(
        tracklist,
        client,
        configuration.volume,
        config.auto_play,
        broadcast,
        &config.cache_directory,
        database,
        state_change_delay,
        sample_rate_change_delay,
        output_device_id,
    )?;

    Ok(player)
}

/// The configuration in effect at startup, together with the problems found while loading it.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupConfig {
    /// The values from the file; command line overrides are not applied yet.
    pub config: Config,
    /// Where the file lives; `None` when the home directory is unknown.
    pub path: Option<PathBuf>,
    /// `Missing` when the file was absent and could not be generated, `Loaded` after it was
    /// generated or parsed, and `Broken` when it must not be written.
    pub state: ConfigFileState,
    /// User-facing problems, already formatted and already logged.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SharedPlaybackConfig {
    Connect(String),
    Disconnect(ParsedDisconnect),
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SharedPlaybackDeviceId {
    Connect(i32),
    Disconnect(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedPlaybackDevice {
    pub id: SharedPlaybackDeviceId,
    pub name: String,
    pub active: bool,
    pub is_self: bool,
}

/// Loads the configuration file; when it does not exist it is generated from the values still
/// stored in the database, which is the temporary export half of the migration.
///
/// Every warning is logged here once, so headless binaries need nothing more.
pub async fn load_config(database: &Database) -> StartupConfig {
    let Some(path) = config_path() else {
        let warning = "Unable to find the home directory, using default settings".to_string();

        tracing::warn!("{warning}");

        return StartupConfig {
            config: Config::default(),
            path: None,
            state: ConfigFileState::Broken,
            warnings: vec![warning],
        };
    };

    let loaded = LoadedConfig::load(&path);
    let mut warnings: Vec<String> = loaded.warnings.iter().map(ToString::to_string).collect();
    let mut config = loaded.config;
    let mut state = loaded.state;

    if state == ConfigFileState::Missing {
        config = match database.get_configuration().await {
            Ok(configuration) => config_from_database(&configuration),
            Err(err) => {
                warnings.push(format!("Unable to read the stored settings: {err}"));

                Config::default()
            }
        };

        match write_default(&path, &config) {
            Ok(()) => state = ConfigFileState::Loaded,
            Err(err) => warnings.push(err.to_string()),
        }
    }

    for warning in &warnings {
        tracing::warn!("{warning}");
    }

    StartupConfig {
        config,
        path: Some(path),
        state,
        warnings,
    }
}

/// Applies the command line flags on top of the file values for this run; nothing is written
/// back, and `--file-based-streaming` can only turn the setting on.
pub fn apply_cli_overrides(config: &mut Config, args: &SharedArgs) {
    if let Some(max_audio_quality) = args.max_audio_quality {
        config.max_audio_quality = max_audio_quality;
    }

    if let Some(audio_cache) = &args.audio_cache {
        config.cache_directory.clone_from(audio_cache);
    }

    if let Some(cache_ttl_hours) = args.audio_cache_time_to_live {
        config.cache_ttl_hours = cache_ttl_hours;
    }

    if args.file_based_streaming {
        config.use_file_based_streaming = true;
    }
}

/// The shared playback setup described by the config file, plus a warning when the chosen mode
/// is missing something it needs and shared playback is therefore left off.
///
/// The disconnect password is not a file setting, so the caller passes the stored one.
#[must_use]
pub fn shared_playback_from_config(
    config: &Config,
    disconnect_password: Option<String>,
) -> (SharedPlaybackConfig, Option<String>) {
    let shared_playback = &config.shared_playback;

    match shared_playback.mode {
        SharedPlaybackMode::None => (SharedPlaybackConfig::None, None),
        SharedPlaybackMode::Connect => (
            SharedPlaybackConfig::Connect(shared_playback.device_name.clone()),
            None,
        ),
        SharedPlaybackMode::Disconnect => {
            let server_url = shared_playback
                .disconnect_server_url
                .clone()
                .filter(|url| !url.is_empty());
            let password = disconnect_password.filter(|password| !password.is_empty());

            match (server_url, password) {
                (Some(server_url), Some(password)) => (
                    SharedPlaybackConfig::Disconnect(ParsedDisconnect {
                        device_name: shared_playback.device_name.clone(),
                        password,
                        server_url,
                    }),
                    None,
                ),
                (server_url, password) => {
                    let mut missing = Vec::new();

                    if server_url.is_none() {
                        missing.push("disconnect_server_url");
                    }

                    if password.is_none() {
                        missing.push("the disconnect password");
                    }

                    (
                        SharedPlaybackConfig::None,
                        Some(format!(
                            "Disconnect mode needs {}, shared playback is off",
                            missing.join(" and ")
                        )),
                    )
                }
            }
        }
    }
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

/// Writes the settings to the config file, returning the warning to show when that is not
/// possible; the caller applies the change for the session either way.
///
/// Nothing is touched when there are no settings, so an unchanged save never creates the file.
#[must_use]
pub fn save_settings(path: Option<&Path>, settings: &[Setting]) -> Option<String> {
    if settings.is_empty() {
        return None;
    }

    let reason = match path {
        Some(path) => save(path, settings).err()?.to_string(),
        None => "unable to find the home directory".to_string(),
    };

    let warning = format!("Settings apply for this session but could not be saved: {reason}");

    tracing::warn!("{warning}");

    Some(warning)
}

/// The settings the database still holds, as a config; the temporary source for the first
/// generated file.
fn config_from_database(configuration: &Configuration) -> Config {
    let defaults = Config::default();

    let mode = if configuration.enable_connect {
        SharedPlaybackMode::Connect
    } else if configuration.enable_disconnect {
        SharedPlaybackMode::Disconnect
    } else {
        SharedPlaybackMode::None
    };

    Config {
        max_audio_quality: configuration.max_audio_quality,
        use_file_based_streaming: configuration.use_file_based_streaming,
        cache_directory: configuration.cache_directory.clone(),
        cache_ttl_hours: configuration.cache_ttl_hours,
        auto_play: configuration.auto_play,
        shared_playback: SharedPlayback {
            mode,
            device_name: configuration
                .device_name
                .clone()
                .unwrap_or(defaults.shared_playback.device_name),
            disconnect_server_url: configuration
                .disconnect_server_url
                .clone()
                .filter(|url| !url.is_empty()),
        },
        ..defaults
    }
}

#[allow(clippy::unwrap_used)]
#[cfg(test)]
mod tests {
    use super::*;

    fn shared_args() -> SharedArgs {
        SharedArgs {
            audio_cache: None,
            audio_cache_time_to_live: None,
            max_audio_quality: None,
            output_device_id: None,
            file_based_streaming: false,
        }
    }

    fn disconnect_config(url: Option<&str>) -> Config {
        let mut config = Config::default();
        config.shared_playback.mode = SharedPlaybackMode::Disconnect;
        config.shared_playback.device_name = "kitchen".to_string();
        config.shared_playback.disconnect_server_url = url.map(str::to_string);
        config
    }

    #[test]
    fn no_flags_leave_the_config_alone() {
        let mut config = Config {
            use_file_based_streaming: true,
            ..Config::default()
        };
        let expected = config.clone();

        apply_cli_overrides(&mut config, &shared_args());

        assert_eq!(config, expected);
    }

    #[test]
    fn max_audio_quality_flag_overrides_the_file() {
        let mut config = Config::default();
        let args = SharedArgs {
            max_audio_quality: Some(AudioQuality::Mp3),
            ..shared_args()
        };

        apply_cli_overrides(&mut config, &args);

        assert_eq!(config.max_audio_quality, AudioQuality::Mp3);
    }

    #[test]
    fn audio_cache_flag_overrides_the_cache_directory() {
        let mut config = Config::default();
        let args = SharedArgs {
            audio_cache: Some(PathBuf::from("/somewhere/else")),
            ..shared_args()
        };

        apply_cli_overrides(&mut config, &args);

        assert_eq!(config.cache_directory, PathBuf::from("/somewhere/else"));
    }

    #[test]
    fn time_to_live_flag_overrides_the_ttl_even_when_zero() {
        let mut config = Config::default();
        let args = SharedArgs {
            audio_cache_time_to_live: Some(0),
            ..shared_args()
        };

        apply_cli_overrides(&mut config, &args);

        assert_eq!(config.cache_ttl_hours, 0);
    }

    #[test]
    fn file_based_streaming_flag_forces_it_on() {
        let mut config = Config::default();
        let args = SharedArgs {
            file_based_streaming: true,
            ..shared_args()
        };

        apply_cli_overrides(&mut config, &args);

        assert!(config.use_file_based_streaming);
    }

    #[test]
    fn missing_file_based_streaming_flag_keeps_the_file_value() {
        let mut config = Config {
            use_file_based_streaming: true,
            ..Config::default()
        };

        apply_cli_overrides(&mut config, &shared_args());

        assert!(config.use_file_based_streaming);
    }

    #[test]
    fn none_mode_gives_no_shared_playback() {
        let (shared_playback, warning) =
            shared_playback_from_config(&Config::default(), Some("secret".to_string()));

        assert_eq!(shared_playback, SharedPlaybackConfig::None);
        assert_eq!(warning, None);
    }

    #[test]
    fn connect_mode_uses_the_device_name() {
        let mut config = Config::default();
        config.shared_playback.mode = SharedPlaybackMode::Connect;
        config.shared_playback.device_name = "living room".to_string();

        let (shared_playback, warning) = shared_playback_from_config(&config, None);

        assert_eq!(
            shared_playback,
            SharedPlaybackConfig::Connect("living room".to_string())
        );
        assert_eq!(warning, None);
    }

    #[test]
    fn disconnect_mode_with_url_and_password_is_complete() {
        let config = disconnect_config(Some("https://example.org"));

        let (shared_playback, warning) =
            shared_playback_from_config(&config, Some("secret".to_string()));

        assert_eq!(
            shared_playback,
            SharedPlaybackConfig::Disconnect(ParsedDisconnect {
                device_name: "kitchen".to_string(),
                password: "secret".to_string(),
                server_url: "https://example.org".to_string(),
            })
        );
        assert_eq!(warning, None);
    }

    #[test]
    fn disconnect_mode_without_url_warns_and_turns_off() {
        let config = disconnect_config(None);

        let (shared_playback, warning) =
            shared_playback_from_config(&config, Some("secret".to_string()));

        assert_eq!(shared_playback, SharedPlaybackConfig::None);
        assert!(warning.unwrap().contains("disconnect_server_url"));
    }

    #[test]
    fn disconnect_mode_with_empty_password_warns_and_turns_off() {
        let config = disconnect_config(Some("https://example.org"));

        let (shared_playback, warning) = shared_playback_from_config(&config, Some(String::new()));

        assert_eq!(shared_playback, SharedPlaybackConfig::None);
        assert!(warning.unwrap().contains("password"));
    }

    #[test]
    fn disconnect_mode_names_everything_that_is_missing() {
        let config = disconnect_config(Some(""));

        let (_, warning) = shared_playback_from_config(&config, None);

        let warning = warning.unwrap();
        assert!(warning.contains("disconnect_server_url"));
        assert!(warning.contains("password"));
    }

    #[test]
    fn database_values_become_live_config_values() {
        let configuration = Configuration {
            max_audio_quality: AudioQuality::CD,
            use_file_based_streaming: true,
            cache_directory: PathBuf::from("/cache"),
            cache_ttl_hours: 5,
            auto_play: true,
            ..Configuration::default()
        };

        let config = config_from_database(&configuration);

        assert_eq!(config.max_audio_quality, AudioQuality::CD);
        assert!(config.use_file_based_streaming);
        assert_eq!(config.cache_directory, PathBuf::from("/cache"));
        assert_eq!(config.cache_ttl_hours, 5);
        assert!(config.auto_play);
        assert!(!config.play_only_selected_track);
    }

    #[test]
    fn database_connect_wins_over_disconnect() {
        let configuration = Configuration {
            enable_connect: true,
            enable_disconnect: true,
            ..Configuration::default()
        };

        let config = config_from_database(&configuration);

        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::Connect);
    }

    #[test]
    fn database_disconnect_maps_to_disconnect_mode() {
        let configuration = Configuration {
            enable_disconnect: true,
            disconnect_server_url: Some("https://example.org".to_string()),
            device_name: Some("kitchen".to_string()),
            ..Configuration::default()
        };

        let config = config_from_database(&configuration);

        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::Disconnect);
        assert_eq!(config.shared_playback.device_name, "kitchen");
        assert_eq!(
            config.shared_playback.disconnect_server_url.as_deref(),
            Some("https://example.org")
        );
    }

    #[test]
    fn database_without_shared_playback_maps_to_defaults() {
        let configuration = Configuration {
            disconnect_server_url: Some(String::new()),
            ..Configuration::default()
        };

        let config = config_from_database(&configuration);

        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::None);
        assert_eq!(config.shared_playback.device_name, "qobine");
        assert_eq!(config.shared_playback.disconnect_server_url, None);
    }

    #[test]
    fn unchanged_settings_give_nothing_to_save() {
        let config = Config::default();

        assert_eq!(changed_settings(&config, &config.clone()), Vec::new());
    }

    #[test]
    fn a_changed_quality_gives_only_that_setting() {
        let saved = Config::default();
        let edited = Config {
            max_audio_quality: AudioQuality::Mp3,
            ..saved.clone()
        };

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![Setting::MaxAudioQuality(AudioQuality::Mp3)]
        );
    }

    #[test]
    fn a_changed_file_based_streaming_gives_only_that_setting() {
        let saved = Config::default();
        let edited = Config {
            use_file_based_streaming: !saved.use_file_based_streaming,
            ..saved.clone()
        };

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![Setting::UseFileBasedStreaming(
                edited.use_file_based_streaming
            )]
        );
    }

    #[test]
    fn a_changed_cache_directory_gives_only_that_setting() {
        let saved = Config::default();
        let edited = Config {
            cache_directory: PathBuf::from("~/music-cache"),
            ..saved.clone()
        };

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![Setting::CacheDirectory(PathBuf::from("~/music-cache"))]
        );
    }

    #[test]
    fn a_changed_ttl_gives_only_that_setting() {
        let saved = Config::default();
        let edited = Config {
            cache_ttl_hours: saved.cache_ttl_hours.saturating_add(1),
            ..saved.clone()
        };

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![Setting::CacheTtlHours(edited.cache_ttl_hours)]
        );
    }

    #[test]
    fn a_changed_mode_gives_only_that_setting() {
        let saved = Config::default();
        let mut edited = saved.clone();
        edited.shared_playback.mode = SharedPlaybackMode::Connect;

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![Setting::SharedPlaybackMode(SharedPlaybackMode::Connect)]
        );
    }

    #[test]
    fn a_changed_device_name_gives_only_that_setting() {
        let saved = Config::default();
        let mut edited = saved.clone();
        edited.shared_playback.device_name = "kitchen".to_string();

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![Setting::DeviceName("kitchen".to_string())]
        );
    }

    #[test]
    fn a_new_server_url_gives_only_that_setting() {
        let saved = Config::default();
        let mut edited = saved.clone();
        edited.shared_playback.disconnect_server_url = Some("https://example.org".to_string());

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![Setting::DisconnectServerUrl(Some(
                "https://example.org".to_string()
            ))]
        );
    }

    #[test]
    fn an_emptied_server_url_removes_the_key() {
        let saved = disconnect_config(Some("https://example.org"));
        let mut edited = saved.clone();
        edited.shared_playback.disconnect_server_url = Some(String::new());

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![Setting::DisconnectServerUrl(None)]
        );
    }

    #[test]
    fn an_empty_server_url_equals_no_server_url() {
        let saved = Config::default();
        let mut edited = saved.clone();
        edited.shared_playback.disconnect_server_url = Some(String::new());

        assert_eq!(changed_settings(&saved, &edited), Vec::new());
    }

    #[test]
    fn session_only_changes_are_never_saved() {
        let saved = Config::default();
        let edited = Config {
            auto_play: !saved.auto_play,
            play_only_selected_track: !saved.play_only_selected_track,
            ..saved.clone()
        };

        assert_eq!(changed_settings(&saved, &edited), Vec::new());
    }

    #[test]
    fn several_changes_are_all_saved() {
        let saved = Config::default();
        let mut edited = Config {
            max_audio_quality: AudioQuality::Mp3,
            cache_ttl_hours: saved.cache_ttl_hours.saturating_add(1),
            auto_play: !saved.auto_play,
            ..saved.clone()
        };
        edited.shared_playback.mode = SharedPlaybackMode::Connect;

        assert_eq!(
            changed_settings(&saved, &edited),
            vec![
                Setting::MaxAudioQuality(AudioQuality::Mp3),
                Setting::CacheTtlHours(edited.cache_ttl_hours),
                Setting::SharedPlaybackMode(SharedPlaybackMode::Connect),
            ]
        );
    }

    #[test]
    fn saving_nothing_needs_no_path() {
        assert_eq!(save_settings(None, &[]), None);
    }

    #[test]
    fn saving_without_a_path_warns_that_the_change_is_session_only() {
        let warning = save_settings(None, &[Setting::CacheTtlHours(3)]).unwrap();

        assert!(warning.starts_with("Settings apply for this session"));
    }
}
