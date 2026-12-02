use crate::notification::Notification;
use snafu::prelude::*;

#[derive(Snafu, Debug)]
pub enum PlayerError {
    #[snafu(display("{message}"))]
    FailedToPlay {
        message: String,
    },
    #[snafu(display("Failed to login: {message}"))]
    Login {
        message: String,
    },
    #[snafu(display("Failed to seek"))]
    Seek,
    #[snafu(display("{message}"))]
    Client {
        message: String,
    },
    #[snafu(display("Unable to broadcast notification"))]
    Notification,
    #[snafu(display("Unable to start stream: {message}"))]
    StreamError {
        message: String,
    },
    #[snafu(display("{message}"))]
    SinkDeviceError {
        message: String,
    },
    PoisonError,
    #[snafu(display("{message}"))]
    SendError {
        message: String,
    },
    #[snafu(display("Unable to init mpris. Is address already taken? Zbus error:: {message}"))]
    MprisInitError {
        message: String,
    },
    #[snafu(display("Unable to set mpris property: {property}"))]
    MprisPropertyError {
        property: String,
    },
    #[snafu(display("Unable to connect to database"))]
    DatabaseConnectError,
    #[snafu(display("Unable to migrate database to latest version"))]
    DatabaseMigrationError,
    #[snafu(display(
        "Unable to move settings to the config file {path}, nothing was changed: {reason}"
    ))]
    ConfigMigrationError {
        path: String,
        reason: String,
    },
    #[snafu(display(
        "Config file {path} could not be read or is not valid TOML, settings were not saved: {reason}"
    ))]
    ConfigFileBroken {
        path: String,
        reason: String,
    },
    #[snafu(display("Unable to save config file {path}: {reason}"))]
    ConfigFileWrite {
        path: String,
        reason: String,
    },
    #[snafu(display("Unable to find database location"))]
    DatabaseLocationError,
    #[snafu(display("Database error: {source}"))]
    DatabaseError {
        #[snafu(source)]
        source: sqlx::Error,
    },
    #[snafu(display("{message}"))]
    DatabaseSerializationError {
        message: String,
    },
    #[snafu(display("Serialization error: {source}"))]
    SerializationError {
        #[snafu(source)]
        source: serde_json::Error,
    },
    #[snafu(display("Gpio pin {pin} is unavailable"))]
    GpioUnavailable {
        pin: u8,
    },
    #[snafu(display("Rfid prompt input error"))]
    RfidInputPanic,
    #[snafu(display("Port already in use: {port}"))]
    PortInUse {
        port: u16,
    },
    #[snafu(display("Unable to reorder playlist"))]
    PlaylistReorderError,
    #[snafu(display("{error}"))]
    ConnectError {
        error: String,
    },
    #[snafu(display("{error}"))]
    StorageError {
        error: String,
    },
    #[snafu(display("{message}"))]
    IoError {
        message: String,
    },
    #[snafu(display("{message}"))]
    Terminal {
        message: String,
    },
    #[snafu(display("{message}"))]
    Gtk {
        message: String,
    },
}

impl From<std::io::Error> for PlayerError {
    fn from(error: std::io::Error) -> Self {
        Self::IoError {
            message: error.to_string(),
        }
    }
}

impl From<sqlx::migrate::MigrateError> for PlayerError {
    fn from(_value: sqlx::migrate::MigrateError) -> Self {
        Self::DatabaseMigrationError
    }
}

impl From<serde_json::Error> for PlayerError {
    fn from(source: serde_json::Error) -> Self {
        Self::SerializationError { source }
    }
}

impl From<sqlx::Error> for PlayerError {
    fn from(source: sqlx::Error) -> Self {
        Self::DatabaseError { source }
    }
}

impl<T> From<tokio::sync::watch::error::SendError<T>> for PlayerError {
    fn from(source: tokio::sync::watch::error::SendError<T>) -> Self {
        Self::SendError {
            message: source.to_string(),
        }
    }
}

impl<T> From<std::sync::PoisonError<T>> for PlayerError {
    fn from(_: std::sync::PoisonError<T>) -> Self {
        Self::PoisonError
    }
}

impl From<rodio::source::SeekError> for PlayerError {
    fn from(_: rodio::source::SeekError) -> Self {
        Self::Seek
    }
}

impl From<rodio::DeviceSinkError> for PlayerError {
    fn from(value: rodio::DeviceSinkError) -> Self {
        Self::StreamError {
            message: value.to_string(),
        }
    }
}

impl From<rodio::DevicesError> for PlayerError {
    fn from(value: rodio::DevicesError) -> Self {
        Self::StreamError {
            message: value.to_string(),
        }
    }
}

impl From<rodio::decoder::DecoderError> for PlayerError {
    fn from(value: rodio::decoder::DecoderError) -> Self {
        Self::StreamError {
            message: value.to_string(),
        }
    }
}

impl From<reqwest::Error> for PlayerError {
    fn from(value: reqwest::Error) -> Self {
        Self::StreamError {
            message: value.to_string(),
        }
    }
}

impl From<qobuz_client::Error> for PlayerError {
    fn from(value: qobuz_client::Error) -> Self {
        Self::Client {
            message: value.to_string(),
        }
    }
}

impl From<tokio::sync::broadcast::error::SendError<Notification>> for PlayerError {
    fn from(_value: tokio::sync::broadcast::error::SendError<Notification>) -> Self {
        Self::Notification
    }
}
