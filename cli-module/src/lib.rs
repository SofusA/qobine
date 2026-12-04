use clap::{Args, Subcommand};
use player_module::{
    AppResult, AudioQuality,
    client::StreamClient,
    config::{
        Config, ConfigFileState, LoadedConfig, Setting, SharedPlaybackMode, config_path, save,
        write_default,
    },
    database::Database,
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

    /// Disconnect password; on its own it only replaces the stored password
    #[clap(long, env = "QOBINE_DISCONNECT_PASSWORD")]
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

/// What the disconnect flags and the `QOBINE_DISCONNECT_PASSWORD` variable asked for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DisconnectOverrides {
    /// Set when all three flags were given; it replaces the config file for this run.
    pub parsed: Option<ParsedDisconnect>,
    /// The password given by flag or variable, used instead of the stored one when the config
    /// file selects Disconnect.
    pub password: Option<String>,
}

impl TryFrom<DisconnectArgs> for DisconnectOverrides {
    type Error = &'static str;

    fn try_from(args: DisconnectArgs) -> Result<Self, Self::Error> {
        match (
            args.disconnect_device_name,
            args.disconnect_password,
            args.disconnect_server_url,
        ) {
            (None, None, None) => Ok(Self::default()),

            (None, Some(password), None) => Ok(Self {
                parsed: None,
                password: Some(password),
            }),

            (Some(device_name), Some(password), Some(server_url)) => Ok(Self {
                parsed: Some(ParsedDisconnect {
                    device_name,
                    password: password.clone(),
                    server_url,
                }),
                password: Some(password),
            }),

            _ => Err(
                "disconnect-device-name, disconnect-password and disconnect-server-url must all be provided",
            ),
        }
    }
}

#[must_use]
pub fn parse_disconnect_args(args: DisconnectArgs) -> DisconnectOverrides {
    DisconnectOverrides::try_from(args).unwrap_or_else(|msg| {
        eprintln!("{msg}");
        DisconnectOverrides::default()
    })
}

#[derive(Subcommand, Debug)]
pub enum SharedCommands {
    /// Authenticate with Qobuz via browser
    Login,

    /// Logout from Qobuz
    Logout,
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
    let volume = database.get_volume().await?;

    let state_change_delay = state_change_delay_ms.map(Duration::from_millis);
    let sample_rate_change_delay = sample_rate_change_delay_ms.map(Duration::from_millis);

    let player = Player::new(
        tracklist,
        client,
        volume,
        config.auto_play,
        config.play_only_selected_track,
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

/// Loads the configuration file; when it does not exist the defaults are written to it
/// (settings of an older database were already moved there when the database was opened).
///
/// Every warning is logged here once, so headless binaries need nothing more.
pub fn load_config() -> StartupConfig {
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
    let mut warnings = loaded.warnings;
    let mut state = loaded.state;

    if state == ConfigFileState::Missing {
        match write_default(&path, &loaded.config) {
            Ok(()) => state = ConfigFileState::Loaded,
            Err(err) => warnings.push(err.to_string()),
        }
    }

    for warning in &warnings {
        tracing::warn!("{warning}");
    }

    StartupConfig {
        config: loaded.config,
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

    fn disconnect_args(
        device_name: Option<&str>,
        password: Option<&str>,
        server_url: Option<&str>,
    ) -> DisconnectArgs {
        DisconnectArgs {
            disconnect_device_name: device_name.map(str::to_string),
            disconnect_password: password.map(str::to_string),
            disconnect_server_url: server_url.map(str::to_string),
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
    fn flags_override_the_file_for_the_run_and_no_flags_change_nothing() {
        let file = Config {
            use_file_based_streaming: true,
            ..Config::default()
        };

        let mut config = file.clone();
        apply_cli_overrides(&mut config, &shared_args());
        assert_eq!(config, file);

        let mut config = Config::default();
        apply_cli_overrides(
            &mut config,
            &SharedArgs {
                audio_cache: Some(PathBuf::from("/somewhere/else")),
                audio_cache_time_to_live: Some(0),
                max_audio_quality: Some(AudioQuality::Mp3),
                file_based_streaming: true,
                ..shared_args()
            },
        );
        assert_eq!(
            config,
            Config {
                max_audio_quality: AudioQuality::Mp3,
                use_file_based_streaming: true,
                cache_directory: PathBuf::from("/somewhere/else"),
                cache_ttl_hours: 0,
                ..Config::default()
            }
        );
    }

    #[test]
    fn none_and_connect_modes_need_nothing_else() {
        let mut config = Config::default();

        assert_eq!(
            shared_playback_from_config(&config, None),
            (SharedPlaybackConfig::None, None)
        );

        config.shared_playback.mode = SharedPlaybackMode::Connect;

        assert_eq!(
            shared_playback_from_config(&config, None),
            (SharedPlaybackConfig::Connect("qobine".to_string()), None)
        );
    }

    #[test]
    fn disconnect_mode_with_url_and_password_is_complete() {
        let config = disconnect_config(Some("https://example.org"));

        assert_eq!(
            shared_playback_from_config(&config, Some("secret".to_string())),
            (
                SharedPlaybackConfig::Disconnect(ParsedDisconnect {
                    device_name: "kitchen".to_string(),
                    password: "secret".to_string(),
                    server_url: "https://example.org".to_string(),
                }),
                None
            )
        );
    }

    #[test]
    fn disconnect_mode_names_what_is_missing_and_turns_off() {
        let config = disconnect_config(Some(""));

        let (shared_playback, warning) = shared_playback_from_config(&config, Some(String::new()));

        assert_eq!(shared_playback, SharedPlaybackConfig::None);
        assert_eq!(
            warning.as_deref(),
            Some(
                "Disconnect mode needs disconnect_server_url and the disconnect password, \
                 shared playback is off"
            )
        );
    }

    #[test]
    fn all_disconnect_flags_or_a_lone_password_are_accepted() {
        let all = disconnect_args(Some("kitchen"), Some("secret"), Some("https://example.org"));
        let overrides = DisconnectOverrides::try_from(all).unwrap();

        assert_eq!(
            overrides.parsed,
            Some(ParsedDisconnect {
                device_name: "kitchen".to_string(),
                password: "secret".to_string(),
                server_url: "https://example.org".to_string(),
            })
        );
        assert_eq!(overrides.password.as_deref(), Some("secret"));

        let lone =
            DisconnectOverrides::try_from(disconnect_args(None, Some("secret"), None)).unwrap();

        assert_eq!(lone.parsed, None);
        assert_eq!(lone.password.as_deref(), Some("secret"));
    }

    #[test]
    fn other_partial_disconnect_flags_are_rejected() {
        let partial = [
            disconnect_args(Some("kitchen"), None, None),
            disconnect_args(None, None, Some("https://example.org")),
            disconnect_args(Some("kitchen"), Some("secret"), None),
            disconnect_args(None, Some("secret"), Some("https://example.org")),
            disconnect_args(Some("kitchen"), None, Some("https://example.org")),
        ];

        for args in partial {
            assert!(DisconnectOverrides::try_from(args).is_err());
        }
    }

    #[test]
    fn saving_without_a_path_warns_that_the_change_is_session_only() {
        assert_eq!(save_settings(None, &[]), None);

        let warning = save_settings(None, &[Setting::CacheTtlHours(3)]).unwrap();

        assert!(warning.starts_with("Settings apply for this session"));
    }
}
