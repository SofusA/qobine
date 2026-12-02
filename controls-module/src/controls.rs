use std::{path::PathBuf, time::Duration};

use qobuz_client::client::AudioQuality;
use tokio::sync::broadcast;

use crate::models::Track;

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub enum ControlCommand {
    Album {
        id: String,
        index: usize,
        #[serde(default)]
        from_selection: bool,
    },
    Playlist {
        id: u32,
        index: usize,
        shuffle: bool,
        #[serde(default)]
        from_selection: bool,
    },
    ArtistTopTracks {
        artist_id: u32,
        index: usize,
        #[serde(default)]
        from_selection: bool,
    },
    Tracks {
        tracks: Vec<Track>,
        shuffle: bool,
        index: usize,
        #[serde(default)]
        from_selection: bool,
    },
    Track {
        id: u32,
    },
    SkipToPosition {
        new_position: usize,
        force: bool,
    },
    Next,
    Previous,
    PlayPause,
    Play,
    Pause,
    Stop,
    JumpForward,
    JumpBackward,
    Seek {
        time: Duration,
    },
    SetVolume {
        volume: f32,
    },
    SetAutoPlay {
        enable: bool,
    },
    SetPlayOnlySelectedTrack {
        enable: bool,
    },
    AddTracksToQueue {
        tracks: Vec<Track>,
    },
    RemoveIndexFromQueue {
        index: usize,
    },
    PlayTracksNext {
        tracks: Vec<Track>,
    },
    ReorderQueue {
        new_order: Vec<usize>,
    },
    NewQueue {
        items: Vec<NewQueueItem>,
        play: bool,
        start_index: Option<usize>,
    },
    ReplaceQueue {
        items: Vec<NewQueueItem>,
        keep_unknown: bool,
    },
    ClearQueue,
    StreamingConfiguration {
        configuration: StreamingConfiguration,
    },
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub enum StreamingConfiguration {
    SetMaxAudioQuality { new_quality: AudioQuality },
    SetAudioCacheDirectory { new_directory: PathBuf },
    UseFileBasedStreaming { use_file_based_streaming: bool },
}

#[derive(Debug, Clone)]
pub struct Controls {
    tx: broadcast::Sender<ControlCommand>,
}

impl Default for Controls {
    fn default() -> Self {
        Self::new()
    }
}

impl Controls {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(20);
        Self { tx }
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ControlCommand> {
        self.tx.subscribe()
    }

    pub fn send(&self, command: ControlCommand) {
        _ = self.tx.send(command);
    }

    pub fn next(&self) {
        self.send(ControlCommand::Next);
    }

    pub fn previous(&self) {
        self.send(ControlCommand::Previous);
    }

    pub fn play_pause(&self) {
        self.send(ControlCommand::PlayPause);
    }

    pub fn play(&self) {
        self.send(ControlCommand::Play);
    }

    pub fn pause(&self) {
        self.send(ControlCommand::Pause);
    }

    /// Plays the album from the track at `index`, queueing all of it.
    pub fn play_album(&self, id: &str, index: usize) {
        self.send(ControlCommand::Album {
            id: id.to_string(),
            index,
            from_selection: false,
        });
    }

    /// Plays the album track the user picked from the list; with "play only the selected track"
    /// on, only that track is queued.
    pub fn play_album_track(&self, id: &str, index: usize) {
        self.send(ControlCommand::Album {
            id: id.to_string(),
            index,
            from_selection: true,
        });
    }

    /// Plays the playlist from the track at `index`, queueing all of it.
    pub fn play_playlist(&self, id: u32, index: usize, shuffle: bool) {
        self.send(ControlCommand::Playlist {
            id,
            index,
            shuffle,
            from_selection: false,
        });
    }

    /// Plays the playlist track the user picked from the list; with "play only the selected
    /// track" on, only that track is queued.
    pub fn play_playlist_track(&self, id: u32, index: usize) {
        self.send(ControlCommand::Playlist {
            id,
            index,
            shuffle: false,
            from_selection: true,
        });
    }

    pub fn play_track(&self, id: u32) {
        self.send(ControlCommand::Track { id });
    }

    /// Plays the tracks from `index`, queueing all of them.
    pub fn play_tracks(&self, tracks: &[Track], shuffle: bool, index: usize) {
        self.send(ControlCommand::Tracks {
            tracks: tracks.to_vec(),
            shuffle,
            index,
            from_selection: false,
        });
    }

    /// Plays the track the user picked from a list of tracks; with "play only the selected
    /// track" on, only that track is queued.
    pub fn play_selected_track(&self, tracks: &[Track], index: usize) {
        self.send(ControlCommand::Tracks {
            tracks: tracks.to_vec(),
            shuffle: false,
            index,
            from_selection: true,
        });
    }

    pub fn add_tracks_to_queue(&self, tracks: Vec<Track>) {
        self.send(ControlCommand::AddTracksToQueue { tracks });
    }

    pub fn play_tracks_next(&self, tracks: Vec<Track>) {
        self.send(ControlCommand::PlayTracksNext { tracks });
    }

    pub fn remove_index_from_queue(&self, index: usize) {
        self.send(ControlCommand::RemoveIndexFromQueue { index });
    }

    /// Plays the artist's top tracks from the track at `index`, queueing all of them.
    pub fn play_top_tracks(&self, artist_id: u32, index: usize) {
        self.send(ControlCommand::ArtistTopTracks {
            artist_id,
            index,
            from_selection: false,
        });
    }

    /// Plays the top track the user picked from the list; with "play only the selected track"
    /// on, only that track is queued.
    pub fn play_top_track(&self, artist_id: u32, index: usize) {
        self.send(ControlCommand::ArtistTopTracks {
            artist_id,
            index,
            from_selection: true,
        });
    }

    pub fn skip_to_position(&self, index: usize, force: bool) {
        self.send(ControlCommand::SkipToPosition {
            new_position: index,
            force,
        });
    }

    pub fn set_volume(&self, volume: f32) {
        self.send(ControlCommand::SetVolume { volume });
    }

    pub fn set_auto_play(&self, enable: bool) {
        self.send(ControlCommand::SetAutoPlay { enable });
    }

    /// Turns "play only the selected track" on or off for this session; nothing is saved.
    pub fn set_play_only_selected_track(&self, enable: bool) {
        self.send(ControlCommand::SetPlayOnlySelectedTrack { enable });
    }

    /// Set absolute current position
    pub fn seek(&self, time: Duration) {
        self.send(ControlCommand::Seek { time });
    }

    pub fn jump_forward(&self) {
        self.send(ControlCommand::JumpForward);
    }

    pub fn jump_backward(&self) {
        self.send(ControlCommand::JumpBackward);
    }

    pub fn reorder_queue(&self, new_order: Vec<usize>) {
        self.send(ControlCommand::ReorderQueue { new_order });
    }

    pub fn new_queue(&self, items: Vec<NewQueueItem>, play: bool, start_index: Option<usize>) {
        self.send(ControlCommand::NewQueue {
            items,
            play,
            start_index,
        });
    }

    /// Adopts the queue of the Qobuz Connect session without interrupting the current track; with `keep_unknown` the tracks queued here that the session does not know yet stay in place.
    pub fn replace_queue(&self, items: Vec<NewQueueItem>, keep_unknown: bool) {
        self.send(ControlCommand::ReplaceQueue {
            items,
            keep_unknown,
        });
    }

    pub fn clear_queue(&self) {
        self.send(ControlCommand::ClearQueue);
    }

    /// Pauses, drops the loaded audio and releases the output device; the queue and the current track stay.
    pub fn stop(&self) {
        self.send(ControlCommand::Stop);
    }

    pub fn set_audio_max_quality(&self, new_quality: AudioQuality) {
        self.send(ControlCommand::StreamingConfiguration {
            configuration: StreamingConfiguration::SetMaxAudioQuality { new_quality },
        });
    }

    pub fn set_use_file_based_streaming(&self, use_file_based_streaming: bool) {
        self.send(ControlCommand::StreamingConfiguration {
            configuration: StreamingConfiguration::UseFileBasedStreaming {
                use_file_based_streaming,
            },
        });
    }

    pub fn set_audio_cache_directory(&self, new_directory: PathBuf) {
        self.send(ControlCommand::StreamingConfiguration {
            configuration: StreamingConfiguration::SetAudioCacheDirectory { new_directory },
        });
    }
}

#[derive(Debug, Copy, Clone, serde::Deserialize, serde::Serialize)]
/// A track as the Qobuz Connect session lists it, by its id in that session.
pub struct NewQueueItem {
    pub track_id: u32,
    pub connect_id: i32,
}

#[allow(clippy::unwrap_used)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_album_command_from_an_older_peer_is_not_from_selection() {
        let json = r#"{"Album":{"id":"abc","index":2}}"#;

        let command: ControlCommand = serde_json::from_str(json).unwrap();

        assert!(matches!(
            command,
            ControlCommand::Album {
                index: 2,
                from_selection: false,
                ..
            }
        ));
    }
}
