use crate::{
    AppResult, AudioQuality, PlayerError,
    config::{Config, ConfigWriteError, SharedPlaybackMode, config_path, write_default},
};
use controls_module::tracklist::Tracklist;
use num_traits::ToPrimitive;
use qobuz_client::client::{OAuthResult, Secrets, delegated_user_id};
use serde_json::to_string;
use sqlx::types::Json;
use sqlx::{Pool, Row, Sqlite, SqlitePool, migrate::Migrator, sqlite::SqliteConnectOptions};
use std::path::{Path, PathBuf};

/// The version of the migration that moves the settings out of the `configuration` table; it
/// must match the file name of `20261201225517_move_settings_to_config_file.up.sql`.
const MOVE_SETTINGS_VERSION: i64 = 20_261_201_225_517;

pub struct Database {
    pool: Pool<Sqlite>,
}

impl Database {
    pub async fn new() -> AppResult<Self> {
        let database_url = if let Ok(url) = std::env::var("DATABASE_URL") {
            PathBuf::from(url.replace("sqlite://", ""))
        } else {
            let Some(mut url) = dirs::data_local_dir() else {
                return Err(PlayerError::DatabaseLocationError);
            };
            url.push("qobine");

            if !url.exists() {
                let Ok(()) = std::fs::create_dir_all(&url) else {
                    return Err(PlayerError::DatabaseLocationError);
                };
            }

            url.push("data.db");

            url
        };

        let options = SqliteConnectOptions::new()
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .filename(database_url)
            .create_if_missing(true);

        let pool = SqlitePool::connect_with(options).await?;

        Self::init(pool, config_path().as_deref()).await
    }

    /// Moves the settings of a pre-config-file database into `config_path`, then migrates.
    ///
    /// When the settings cannot be written the migration that drops them has not run and the
    /// error is returned, so nothing is lost and the next start tries again.
    async fn init(pool: sqlx::Pool<sqlx::Sqlite>, config_path: Option<&Path>) -> AppResult<Self> {
        move_settings_to_config_file(&pool, config_path).await?;

        sqlx::migrate!("./migrations").run(&pool).await?;

        create_credentials_row(&pool).await?;
        create_configuration(&pool).await?;

        Ok(Self { pool })
    }

    pub async fn set_credentials(&self, credentials: Option<Credentials>) -> AppResult<()> {
        let token = credentials.as_ref().map(|c| c.user_auth_token.as_str());
        let user_id = credentials.as_ref().map(|c| c.user_id);

        sqlx::query!(
            "UPDATE credentials SET user_auth_token = ?, user_id = ? WHERE rowid = 1",
            token,
            user_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn clear_user_auth_token(&self) -> AppResult<()> {
        sqlx::query!("update credentials set user_auth_token = null where rowid = 1")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_tracklist(&self, tracklist: &Tracklist) -> AppResult<()> {
        let serialized = to_string(&tracklist)?;

        sqlx::query!("delete from tracklist")
            .execute(&self.pool)
            .await?;

        sqlx::query!("insert into tracklist (tracklist) values (?1)", serialized)
            .execute(&self.pool)
            .await?;

        Ok(())
    }

    pub async fn get_tracklist(&self) -> Option<Tracklist> {
        let row = sqlx::query_as!(
            TracklistDb,
            r#"SELECT tracklist as "tracklist: Json<Tracklist>" FROM tracklist"#
        )
        .fetch_one(&self.pool)
        .await;

        row.ok().map(|x| x.tracklist.0)
    }

    pub async fn set_volume(&self, volume: f32) -> AppResult<()> {
        sqlx::query!(
            "UPDATE configuration SET volume = ?1 WHERE rowid = 1",
            volume
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// The saved volume, full volume when none was saved yet.
    pub async fn get_volume(&self) -> AppResult<f32> {
        let row = sqlx::query!("select volume from configuration where rowid = 1")
            .fetch_optional(&self.pool)
            .await?;

        Ok(row
            .and_then(|row| row.volume)
            .and_then(|volume| volume.to_f32())
            .unwrap_or(1.0))
    }

    /// The Disconnect group key; the only setting kept in the database besides the volume,
    /// since it is a secret and the config file must stay safe to paste into a bug report.
    pub async fn get_disconnect_password(&self) -> AppResult<Option<String>> {
        let row = sqlx::query!("select disconnect_password from credentials where rowid = 1")
            .fetch_optional(&self.pool)
            .await?;

        Ok(row.and_then(|row| row.disconnect_password))
    }

    /// Stores the Disconnect group key, or clears it with `None`.
    pub async fn set_disconnect_password(&self, password: Option<&str>) -> AppResult<()> {
        sqlx::query!(
            "update credentials set disconnect_password = ?1 where rowid = 1",
            password
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn get_credentials(&self) -> AppResult<Option<Credentials>> {
        let credentials = sqlx::query_as!(
            DatabaseCredentials,
            "select user_auth_token, user_id from credentials where rowid = 1"
        )
        .fetch_one(&self.pool)
        .await?;

        let credentials = match (credentials.user_auth_token, credentials.user_id) {
            (Some(token), Some(user_id)) => Some(Credentials {
                user_auth_token: token,
                user_id,
            }),
            _ => None,
        };

        Ok(credentials)
    }

    /// The app id and secrets read from the web player bundle last time, with the bundle path.
    pub async fn get_secrets(&self) -> AppResult<Option<Secrets>> {
        let row = sqlx::query!(
            "select bundle, app_id, timezone_secrets from credentials where rowid = 1"
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(match (row.bundle, row.app_id, row.timezone_secrets) {
            (Some(bundle), Some(app_id), Some(secrets)) => {
                serde_json::from_str(&secrets)
                    .ok()
                    .map(|timezone_secrets| Secrets {
                        bundle,
                        app_id,
                        timezone_secrets,
                    })
            }
            _ => None,
        })
    }

    pub async fn set_secrets(&self, secrets: &Secrets) -> AppResult<()> {
        let timezone_secrets = to_string(&secrets.timezone_secrets)?;
        sqlx::query!(
            "update credentials set bundle = ?, app_id = ?, timezone_secrets = ? where rowid = 1",
            secrets.bundle,
            secrets.app_id,
            timezone_secrets
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn add_rfid_reference(
        &self,
        rfid_id: String,
        reference: ReferenceType,
    ) -> AppResult<()> {
        match reference {
            ReferenceType::Album(id) => {
                let id = Some(id);

                sqlx::query!(
                     "insert into rfid_references (id, reference_type, album_id, playlist_id) values ($1, $2, $3, $4) on conflict(id) do update set reference_type = excluded.reference_type, album_id = excluded.album_id, playlist_id = excluded.playlist_id returning *",
                     rfid_id,
                     1,
                     id,
                     None::<u32>,
                 ).fetch_one(&self.pool).await?;
            }
            ReferenceType::Playlist(id) => {
                let id = Some(id);

                sqlx::query!(
                     "insert into rfid_references (id, reference_type, album_id, playlist_id) values ($1, $2, $3, $4) on conflict(id) do update set reference_type = excluded.reference_type, album_id = excluded.album_id, playlist_id = excluded.playlist_id returning *",
                     rfid_id,
                     2,
                     None::<String>,
                     id,
                 ).fetch_one(&self.pool).await?;
            }
        }
        Ok(())
    }

    pub async fn get_reference(&self, id: &str) -> Option<ReferenceType> {
        let Ok(db_reference) = sqlx::query_as!(
            RFIDReference,
            "select * from rfid_references where id = $1",
            id
        )
        .fetch_one(&self.pool)
        .await
        else {
            return None;
        };

        match db_reference.reference_type {
            ReferenceTypeDatabase::Album => Some(ReferenceType::Album(db_reference.album_id?)),
            ReferenceTypeDatabase::Playlist => Some(ReferenceType::Playlist(
                db_reference.playlist_id.and_then(|x| x.to_u32())?,
            )),
        }
    }

    pub async fn clean_up_cache_entries(
        &self,
        older_than: time::Duration,
    ) -> AppResult<Vec<PathBuf>> {
        let cutoff = time::OffsetDateTime::now_utc().saturating_sub(older_than);
        let cutoff_str = cutoff
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| PlayerError::DatabaseSerializationError {
                message: "Error deserializing date".to_string(),
            })?;

        let rows = sqlx::query!(
            "SELECT path FROM cache_entries WHERE last_opened < ?",
            cutoff_str
        )
        .fetch_all(&self.pool)
        .await?;

        sqlx::query!(
            "DELETE FROM cache_entries WHERE last_opened < ?",
            cutoff_str
        )
        .execute(&self.pool)
        .await?;

        let paths: Vec<PathBuf> = rows
            .into_iter()
            .map(|row| PathBuf::from(row.path))
            .collect();

        Ok(paths)
    }

    pub async fn set_cache_entry(&self, path: &Path) -> AppResult<()> {
        let now = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| PlayerError::DatabaseSerializationError {
                message: "Error deserializing date".to_string(),
            })?;

        let path_str: String = path.to_string_lossy().into_owned();

        sqlx::query!(
            r#"
                 insert into cache_entries (path, last_opened)
                 values (?, ?)
                 on conflict(path) do update set
                     path = excluded.path,
                     last_opened = excluded.last_opened
             "#,
            path_str,
            now
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub enum ReferenceType {
    Album(String),
    Playlist(u32),
}

#[derive(sqlx::FromRow)]
struct RFIDReference {
    #[allow(dead_code)]
    id: String,
    reference_type: ReferenceTypeDatabase,
    album_id: Option<String>,
    playlist_id: Option<i64>,
}

enum ReferenceTypeDatabase {
    Album = 1,
    Playlist = 2,
}

impl From<i64> for ReferenceTypeDatabase {
    fn from(value: i64) -> Self {
        match value {
            1 => Self::Album,
            _ => Self::Playlist,
        }
    }
}

struct DatabaseCredentials {
    user_auth_token: Option<String>,
    user_id: Option<i64>,
}

#[derive(Clone)]
pub struct Credentials {
    pub user_auth_token: String,
    pub user_id: i64,
}

impl From<OAuthResult> for Credentials {
    fn from(value: OAuthResult) -> Self {
        Self {
            user_auth_token: value.user_auth_token,
            user_id: value.user_id,
        }
    }
}

impl Credentials {
    /// The account of the Qobuz app that handed a Connect session over on the LAN.
    #[must_use]
    pub fn delegated(token: String) -> Self {
        Self {
            user_id: delegated_user_id(&token).unwrap_or_default(),
            user_auth_token: token,
        }
    }
}

#[derive(Debug, sqlx::FromRow, serde::Deserialize)]
struct TracklistDb {
    tracklist: Json<Tracklist>,
}

/// The migrations older than `version`, so a database can be brought up to the schema the
/// settings are read from without running the migration that drops them.
fn migrator_before(version: i64) -> Migrator {
    let mut migrator = sqlx::migrate!("./migrations");
    let older: Vec<_> = migrator
        .migrations
        .iter()
        .filter(|migration| migration.version < version)
        .cloned()
        .collect();
    migrator.migrations = older.into();

    migrator
}

/// Writes the settings the old schema kept in the `configuration` table to the config file,
/// before the migration that drops them runs.
///
/// The older migrations only add columns, so they run first to make sure every column that is
/// read exists, whichever version the database comes from. An existing file wins and is not
/// touched, and without a path there is nowhere to write to.
async fn move_settings_to_config_file(
    pool: &Pool<Sqlite>,
    config_path: Option<&Path>,
) -> AppResult<()> {
    let legacy_columns: i64 = sqlx::query_scalar(
        "select count(*) from pragma_table_info('configuration') where name = 'max_audio_quality'",
    )
    .fetch_one(pool)
    .await?;

    // A fresh database has no table yet and a migrated one no longer has the column.
    if legacy_columns == 0 {
        return Ok(());
    }

    migrator_before(MOVE_SETTINGS_VERSION).run(pool).await?;

    let Some(config_path) = config_path else {
        return Ok(());
    };

    if config_path.exists() {
        return Ok(());
    }

    let legacy = read_legacy_configuration(pool).await?;

    write_default(config_path, &config_from_legacy(legacy)).map_err(|error| {
        let (ConfigWriteError::Broken { reason, .. } | ConfigWriteError::Io { reason, .. }) = error;

        PlayerError::ConfigMigrationError {
            path: config_path.display().to_string(),
            reason,
        }
    })
}

async fn read_legacy_configuration(pool: &Pool<Sqlite>) -> AppResult<LegacyConfiguration> {
    // A runtime query on purpose: the `query!` macros are checked against the schema after the
    // migrations, where these columns no longer exist.
    let row = sqlx::query(
        r"
        select
            max_audio_quality,
            cache_directory,
            cache_ttl_hours,
            use_file_based_streaming,
            disconnect_server_url,
            device_name,
            enable_disconnect,
            enable_connect,
            auto_play
        from configuration where rowid = 1
        ",
    )
    .fetch_optional(pool)
    .await?;

    let Some(row) = row else {
        return Ok(LegacyConfiguration::default());
    };

    Ok(LegacyConfiguration {
        max_audio_quality: row.try_get("max_audio_quality")?,
        cache_directory: row.try_get("cache_directory")?,
        cache_ttl_hours: row.try_get("cache_ttl_hours")?,
        use_file_based_streaming: row.try_get("use_file_based_streaming")?,
        disconnect_server_url: row.try_get("disconnect_server_url")?,
        device_name: row.try_get("device_name")?,
        enable_disconnect: row.try_get("enable_disconnect")?,
        enable_connect: row.try_get("enable_connect")?,
        auto_play: row.try_get("auto_play")?,
    })
}

/// The settings of the old schema as a config; connect wins when both modes were enabled, and
/// anything unset or invalid gets the default.
fn config_from_legacy(legacy: LegacyConfiguration) -> Config {
    let mode = if legacy.enable_connect {
        SharedPlaybackMode::Connect
    } else if legacy.enable_disconnect {
        SharedPlaybackMode::Disconnect
    } else {
        SharedPlaybackMode::None
    };

    let mut config = Config {
        max_audio_quality: AudioQuality::from(legacy.max_audio_quality),
        use_file_based_streaming: legacy.use_file_based_streaming.unwrap_or(false),
        auto_play: legacy.auto_play.unwrap_or(false),
        ..Config::default()
    };

    if let Some(cache_directory) = legacy.cache_directory {
        config.cache_directory = PathBuf::from(cache_directory);
    }

    if let Some(hours) = legacy.cache_ttl_hours
        && let Ok(hours) = u32::try_from(hours)
    {
        config.cache_ttl_hours = hours;
    }

    config.shared_playback.mode = mode;

    if let Some(device_name) = legacy.device_name {
        config.shared_playback.device_name = device_name;
    }

    config.shared_playback.disconnect_server_url =
        legacy.disconnect_server_url.filter(|url| !url.is_empty());

    config
}

async fn create_credentials_row(pool: &Pool<Sqlite>) -> AppResult<()> {
    let rowid = 1;
    sqlx::query!(
        "insert or ignore into credentials (rowid) values (?1)",
        rowid
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn create_configuration(pool: &Pool<Sqlite>) -> AppResult<()> {
    let rowid = 1;
    sqlx::query!(
        "insert or ignore into configuration (rowid) values (?1)",
        rowid
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The columns of the `configuration` table before the config file existed.
#[derive(Default)]
struct LegacyConfiguration {
    max_audio_quality: Option<i64>,
    cache_directory: Option<String>,
    cache_ttl_hours: Option<i64>,
    use_file_based_streaming: Option<bool>,
    disconnect_server_url: Option<String>,
    device_name: Option<String>,
    enable_disconnect: bool,
    enable_connect: bool,
    auto_play: Option<bool>,
}

#[allow(clippy::unwrap_used)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LoadedConfig;
    use time::{Duration, OffsetDateTime};

    fn unique_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("qobine-database-{name}-{}", std::process::id()))
    }

    /// Brings an empty database to the schema as it was before `version`.
    async fn migrate_before(pool: &Pool<Sqlite>, version: i64) {
        migrator_before(version).run(pool).await.unwrap();
    }

    /// A legacy database holding settings that differ from every default.
    async fn seed_legacy_settings(pool: &Pool<Sqlite>) {
        migrate_before(pool, MOVE_SETTINGS_VERSION).await;

        sqlx::query("insert into credentials (rowid) values (1)")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            r"
            insert into configuration (
                rowid, max_audio_quality, cache_directory, cache_ttl_hours, volume,
                use_file_based_streaming, disconnect_server_url, disconnect_password,
                device_name, enable_disconnect, auto_play, enable_connect
            )
            values (1, 6, '/music/cache', 5, 0.5, 1, 'https://example.org', 'secret',
                'kitchen', 0, 1, 1)
            ",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    fn migrated_config() -> Config {
        let mut config = Config {
            max_audio_quality: AudioQuality::CD,
            use_file_based_streaming: true,
            cache_directory: PathBuf::from("/music/cache"),
            cache_ttl_hours: 5,
            auto_play: true,
            ..Config::default()
        };
        config.shared_playback.mode = SharedPlaybackMode::Connect;
        config.shared_playback.device_name = "kitchen".to_string();
        config.shared_playback.disconnect_server_url = Some("https://example.org".to_string());

        config
    }

    async fn configuration_columns(pool: &Pool<Sqlite>) -> Vec<String> {
        sqlx::query_scalar("select name from pragma_table_info('configuration')")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    #[sqlx::test(migrations = false)]
    async fn legacy_settings_move_to_the_config_file(pool: Pool<Sqlite>) {
        seed_legacy_settings(&pool).await;
        let directory = unique_dir("moved");
        let path = directory.join("config.toml");

        let db = Database::init(pool.clone(), Some(&path)).await.unwrap();

        let loaded = LoadedConfig::load(&path);
        assert_eq!(loaded.config, migrated_config());
        assert_eq!(loaded.warnings, Vec::new());
        assert_eq!(
            db.get_disconnect_password().await.unwrap().as_deref(),
            Some("secret")
        );
        assert_eq!(db.get_volume().await.unwrap(), 0.5);
        assert_eq!(configuration_columns(&pool).await, vec!["volume"]);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[sqlx::test(migrations = false)]
    async fn settings_of_an_older_schema_are_moved_too(pool: Pool<Sqlite>) {
        // Before `enable_connect` was added.
        migrate_before(&pool, 20_261_014_084_823).await;
        sqlx::query("insert into credentials (rowid) values (1)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            r"
            insert into configuration (
                rowid, max_audio_quality, cache_directory, cache_ttl_hours, volume,
                disconnect_server_url, disconnect_password, device_name, enable_disconnect
            )
            values (1, 7, '/old/cache', 3, 0.5, 'https://example.org', 'secret', 'den', 1)
            ",
        )
        .execute(&pool)
        .await
        .unwrap();
        let directory = unique_dir("older");
        let path = directory.join("config.toml");

        let db = Database::init(pool.clone(), Some(&path)).await.unwrap();

        let mut expected = Config {
            max_audio_quality: AudioQuality::HIFI96,
            cache_directory: PathBuf::from("/old/cache"),
            cache_ttl_hours: 3,
            ..Config::default()
        };
        expected.shared_playback.mode = SharedPlaybackMode::Disconnect;
        expected.shared_playback.device_name = "den".to_string();
        expected.shared_playback.disconnect_server_url = Some("https://example.org".to_string());
        let loaded = LoadedConfig::load(&path);
        assert_eq!(loaded.config, expected);
        assert_eq!(loaded.warnings, Vec::new());
        assert_eq!(
            db.get_disconnect_password().await.unwrap().as_deref(),
            Some("secret")
        );
        assert_eq!(db.get_volume().await.unwrap(), 0.5);
        assert_eq!(configuration_columns(&pool).await, vec!["volume"]);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[sqlx::test(migrations = false)]
    async fn an_existing_config_file_is_left_alone(pool: Pool<Sqlite>) {
        seed_legacy_settings(&pool).await;
        let directory = unique_dir("existing");
        let path = directory.join("config.toml");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(&path, "cache_ttl_hours = 9\n").unwrap();

        let db = Database::init(pool.clone(), Some(&path)).await.unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"cache_ttl_hours = 9\n");
        assert_eq!(
            db.get_disconnect_password().await.unwrap().as_deref(),
            Some("secret")
        );
        assert_eq!(configuration_columns(&pool).await, vec!["volume"]);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[sqlx::test(migrations = false)]
    async fn a_failed_config_write_leaves_the_database_untouched(pool: Pool<Sqlite>) {
        seed_legacy_settings(&pool).await;
        let directory = unique_dir("blocked");
        std::fs::create_dir_all(&directory).unwrap();
        let blocker = directory.join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let path = blocker.join("config.toml");

        let result = Database::init(pool.clone(), Some(&path)).await;

        let message = result.err().unwrap().to_string();
        assert!(message.contains(&path.display().to_string()));
        assert!(message.contains("nothing was changed"));
        assert!(
            configuration_columns(&pool)
                .await
                .contains(&"max_audio_quality".to_string())
        );
        let migrated: i64 =
            sqlx::query_scalar("select count(*) from _sqlx_migrations where version = ?")
                .bind(MOVE_SETTINGS_VERSION)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(migrated, 0);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[sqlx::test(migrations = false)]
    async fn legacy_settings_without_a_config_path_are_still_migrated(pool: Pool<Sqlite>) {
        seed_legacy_settings(&pool).await;

        let db = Database::init(pool.clone(), None).await.unwrap();

        assert_eq!(configuration_columns(&pool).await, vec!["volume"]);
        assert_eq!(db.get_volume().await.unwrap(), 0.5);
    }

    #[sqlx::test(migrations = false)]
    async fn a_fresh_database_does_not_create_the_config_file(pool: Pool<Sqlite>) {
        let directory = unique_dir("fresh");
        let path = directory.join("config.toml");

        Database::init(pool, Some(&path)).await.unwrap();

        assert!(!directory.exists());
    }

    #[sqlx::test]
    async fn disconnect_password_round_trip(pool: Pool<Sqlite>) {
        let db = Database::init(pool, None).await.unwrap();
        assert_eq!(db.get_disconnect_password().await.unwrap(), None);

        db.set_disconnect_password(Some("secret")).await.unwrap();
        assert_eq!(
            db.get_disconnect_password().await.unwrap().as_deref(),
            Some("secret")
        );

        db.set_disconnect_password(None).await.unwrap();
        assert_eq!(db.get_disconnect_password().await.unwrap(), None);
    }

    #[sqlx::test]
    async fn volume_defaults_to_full_and_round_trips(pool: Pool<Sqlite>) {
        let db = Database::init(pool, None).await.unwrap();
        assert_eq!(db.get_volume().await.unwrap(), 1.0);

        db.set_volume(0.25).await.unwrap();
        assert_eq!(db.get_volume().await.unwrap(), 0.25);
    }

    #[test]
    fn legacy_values_become_live_config_values() {
        let legacy = LegacyConfiguration {
            max_audio_quality: Some(6),
            use_file_based_streaming: Some(true),
            cache_directory: Some("/cache".to_string()),
            cache_ttl_hours: Some(5),
            auto_play: Some(true),
            ..LegacyConfiguration::default()
        };

        let config = config_from_legacy(legacy);

        assert_eq!(config.max_audio_quality, AudioQuality::CD);
        assert!(config.use_file_based_streaming);
        assert_eq!(config.cache_directory, PathBuf::from("/cache"));
        assert_eq!(config.cache_ttl_hours, 5);
        assert!(config.auto_play);
        assert!(!config.play_only_selected_track);
    }

    #[test]
    fn unset_legacy_values_get_the_defaults() {
        let config = config_from_legacy(LegacyConfiguration::default());

        assert_eq!(config, Config::default());
    }

    #[test]
    fn legacy_connect_wins_over_disconnect() {
        let legacy = LegacyConfiguration {
            enable_connect: true,
            enable_disconnect: true,
            ..LegacyConfiguration::default()
        };

        let config = config_from_legacy(legacy);

        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::Connect);
    }

    #[test]
    fn legacy_disconnect_maps_to_disconnect_mode() {
        let legacy = LegacyConfiguration {
            enable_disconnect: true,
            disconnect_server_url: Some("https://example.org".to_string()),
            device_name: Some("kitchen".to_string()),
            ..LegacyConfiguration::default()
        };

        let config = config_from_legacy(legacy);

        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::Disconnect);
        assert_eq!(config.shared_playback.device_name, "kitchen");
        assert_eq!(
            config.shared_playback.disconnect_server_url.as_deref(),
            Some("https://example.org")
        );
    }

    #[test]
    fn legacy_empty_server_url_maps_to_none() {
        let legacy = LegacyConfiguration {
            disconnect_server_url: Some(String::new()),
            ..LegacyConfiguration::default()
        };

        let config = config_from_legacy(legacy);

        assert_eq!(config.shared_playback.mode, SharedPlaybackMode::None);
        assert_eq!(config.shared_playback.device_name, "qobine");
        assert_eq!(config.shared_playback.disconnect_server_url, None);
    }

    #[sqlx::test]
    async fn secrets_round_trip(pool: sqlx::Pool<sqlx::Sqlite>) {
        let db = Database::init(pool, None).await.unwrap();
        assert_eq!(db.get_secrets().await.unwrap(), None);

        let secrets = qobuz_client::client::Secrets {
            bundle: "/resources/1.0.0-a001/bundle.js".to_owned(),
            app_id: "123".to_owned(),
            timezone_secrets: std::collections::HashMap::from([(
                "Berlin".to_owned(),
                "s".to_owned(),
            )]),
        };
        db.set_secrets(&secrets).await.unwrap();
        assert_eq!(db.get_secrets().await.unwrap(), Some(secrets));
    }

    #[sqlx::test]
    async fn clean_up_cache_entries(pool: sqlx::Pool<sqlx::Sqlite>) {
        let db = Database::init(pool, None).await.unwrap();

        let old_path_str = "path/old";
        let old_path = Path::new(old_path_str);
        let new_path_str = "path/new";
        let new_path = Path::new(new_path_str);
        db.set_cache_entry(old_path).await.unwrap();
        db.set_cache_entry(new_path).await.unwrap();

        let old_time = OffsetDateTime::now_utc().saturating_sub(Duration::days(10));
        let old_time = old_time
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();

        sqlx::query("update cache_entries set last_opened = ? where path = ?")
            .bind(&old_time)
            .bind(old_path_str)
            .execute(&db.pool)
            .await
            .unwrap();

        let deleted = db.clean_up_cache_entries(Duration::days(5)).await.unwrap();

        let remaining: Vec<_> = sqlx::query_scalar::<_, String>("select path from cache_entries")
            .fetch_all(&db.pool)
            .await
            .unwrap();

        assert_eq!(remaining, vec![new_path_str]);
        assert_eq!(deleted, vec![old_path]);
    }
}
