use controls_module::{
    AutoPlayReceiver, ExitReceiver, PositionReceiver, Status, StatusReceiver, TracklistReceiver,
    VolumeReceiver,
    controls::{ControlCommand, Controls, NewQueueItem, StreamingConfiguration},
    models::{Album, Track, TrackStatus},
    tracklist::{
        AlbumTracklist, PlaylistTracklist, QueueItem, TopTracklist, Tracklist, TracklistType,
    },
};
use rand::seq::SliceRandom;
use tokio::{
    select,
    sync::{
        broadcast,
        watch::{self, Receiver, Sender},
    },
    time::sleep,
};

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use crate::{
    AppResult,
    client::StreamClient,
    config::{self, Setting},
    database::Database,
    downloader::{DownloadResult, Downloader},
    error::PlayerError,
    expand_tilde,
    notification::{Notification, NotificationBroadcast},
    report::StreamReporter,
    sink::{QueryTrackResult, Sink},
};

const INTERVAL_MS: u64 = 500;

pub struct PlayerBindings {
    pub controls: Controls,

    pub position_receiver: PositionReceiver,
    pub tracklist_receiver: TracklistReceiver,
    pub status_receiver: StatusReceiver,
    pub volume_receiver: VolumeReceiver,
    pub auto_play_receiver: AutoPlayReceiver,

    pub tracklist_sender: watch::Sender<Tracklist>,
    pub position_sender: watch::Sender<Duration>,
    pub volume_sender: watch::Sender<f32>,
    pub auto_play_sender: watch::Sender<bool>,
    pub status_sender: watch::Sender<controls_module::Status>,
    pub active_sender: watch::Sender<bool>,
}

enum QueueStart {
    Always,
    IfPlaying,
    Paused,
}

pub struct Player {
    broadcast: Arc<NotificationBroadcast>,
    tracklist_tx: Sender<Tracklist>,
    tracklist_rx: Receiver<Tracklist>,
    target_status: Sender<Status>,
    client: Arc<StreamClient>,
    sink: Sink,
    volume: Sender<f32>,
    position: Sender<Duration>,
    track_finished: Receiver<()>,
    controls_rx: broadcast::Receiver<ControlCommand>,
    controls: Controls,
    database: Arc<Database>,
    next_track_is_queried: bool,
    pending_seek: Option<(u32, Duration)>,
    next_track_in_sink_queue: bool,
    downloader: Downloader,
    state_change_delay: Option<Duration>,
    sample_rate_change_delay: Option<Duration>,
    active: Sender<bool>,
    active_rx: Receiver<bool>,
    auto_play: Sender<bool>,
    auto_play_rx: Receiver<bool>,
    play_only_selected_track: bool,
    reports: StreamReporter,
}

impl Player {
    pub fn new(
        tracklist: Tracklist,
        client: Arc<StreamClient>,
        volume: f32,
        enable_auto_play: bool,
        play_only_selected_track: bool,
        broadcast: Arc<NotificationBroadcast>,
        audio_cache_directory: &Path,
        database: Arc<Database>,
        state_change_delay: Option<Duration>,
        sample_rate_change_delay: Option<Duration>,
        preferred_device_id: Option<String>,
    ) -> AppResult<Self> {
        let (volume, volume_receiver) = watch::channel(volume);
        let (auto_play, auto_play_rx) = watch::channel(enable_auto_play);

        let sink = Sink::new(volume_receiver, preferred_device_id);

        let downloader = Downloader::new(audio_cache_directory, database.clone(), client.clone());

        let track_finished = sink.track_finished();

        let (position, _) = watch::channel(Duration::default());
        let (target_status, _) = watch::channel(Status::default());
        let (tracklist_tx, tracklist_rx) = watch::channel(tracklist);

        let controls = Controls::new();
        let controls_rx = controls.subscribe();

        let (active, active_rx) = watch::channel(true);

        let reports = StreamReporter::new(client.clone(), active_rx.clone());

        Ok(Self {
            broadcast,
            tracklist_tx,
            tracklist_rx,
            controls_rx,
            controls,
            target_status,
            client,
            sink,
            volume,
            position,
            track_finished,
            database,
            next_track_in_sink_queue: false,
            next_track_is_queried: false,
            pending_seek: None,
            downloader,
            state_change_delay,
            sample_rate_change_delay,
            active,
            active_rx,
            auto_play,
            auto_play_rx,
            play_only_selected_track,
            reports,
        })
    }

    pub fn bindings(&self) -> PlayerBindings {
        PlayerBindings {
            controls: self.controls(),

            position_receiver: self.position(),
            tracklist_receiver: self.tracklist(),
            status_receiver: self.status(),
            volume_receiver: self.volume(),
            auto_play_receiver: self.auto_play(),

            tracklist_sender: self.tracklist_sender(),
            position_sender: self.position_sender(),
            volume_sender: self.volume_sender(),
            auto_play_sender: self.auto_play_sender(),
            status_sender: self.status_sender(),
            active_sender: self.active_sender(),
        }
    }

    pub fn controls(&self) -> Controls {
        self.controls.clone()
    }

    pub fn status(&self) -> StatusReceiver {
        self.target_status.subscribe()
    }

    pub fn volume(&self) -> VolumeReceiver {
        self.volume.subscribe()
    }

    pub fn auto_play(&self) -> AutoPlayReceiver {
        self.auto_play_rx.clone()
    }

    pub fn position(&self) -> PositionReceiver {
        self.position.subscribe()
    }

    pub fn tracklist(&self) -> TracklistReceiver {
        self.tracklist_tx.subscribe()
    }

    pub fn status_sender(&self) -> watch::Sender<Status> {
        self.target_status.clone()
    }

    pub fn volume_sender(&self) -> watch::Sender<f32> {
        self.volume.clone()
    }

    pub fn auto_play_sender(&self) -> watch::Sender<bool> {
        self.auto_play.clone()
    }

    pub fn position_sender(&self) -> watch::Sender<Duration> {
        self.position.clone()
    }

    pub fn tracklist_sender(&self) -> watch::Sender<Tracklist> {
        self.tracklist_tx.clone()
    }

    pub fn active(&self) -> watch::Receiver<bool> {
        self.active.subscribe()
    }

    pub fn active_sender(&self) -> watch::Sender<bool> {
        self.active.clone()
    }

    async fn play_pause(&mut self) -> AppResult<()> {
        let target_status = *self.target_status.borrow();

        match target_status {
            Status::Playing | Status::Buffering => self.pause(),
            Status::Paused => self.play().await?,
        }

        Ok(())
    }

    async fn wait_for_state_change_delay(&self) {
        if let Some(delay) = self.state_change_delay
            && *self.target_status.borrow() == Status::Paused
        {
            self.set_target_status(Status::Buffering);
            tracing::info!("Waiting for state change delay");
            sleep(delay).await;
        }
    }

    async fn play(&mut self) -> AppResult<()> {
        self.wait_for_state_change_delay().await;

        let track = self.tracklist_rx.borrow().current_track().cloned();

        if self.sink.is_empty()
            && let Some(current_track) = track
        {
            tracing::info!("Sink is empty. Query track from play");
            self.set_target_status(Status::Buffering);
            self.query_track(&current_track, false).await?;
        } else {
            self.sink.play();
            self.set_target_status(Status::Playing);
            self.reports.resumed(self.sink.position());
        }

        Ok(())
    }

    fn pause(&mut self) {
        let position = self.sink.position();

        self.reports.paused(position);
        self.set_target_status(Status::Paused);
        self.sink.pause();
    }

    fn set_target_status(&self, status: Status) {
        self.target_status.send_replace(status);
    }

    async fn query_track(&mut self, track: &Track, next_track: bool) -> AppResult<()> {
        tracing::info!(
            "Querying {} track: {}",
            if next_track { "next" } else { "current" },
            &track.title
        );

        if next_track {
            self.next_track_is_queried = true;
        }

        let download_result = self.downloader.ensure_track_is_downloaded(track).await?;

        self.wait_for_state_change_delay().await;

        let (query_result, local) = match download_result {
            DownloadResult::Cached(track_path) => (self.sink.query_track(&track_path)?, true),
            DownloadResult::Streaming(reader) => (self.sink.query_track_stream(reader)?, false),
        };

        if next_track {
            self.next_track_in_sink_queue = match query_result {
                QueryTrackResult::Queued => {
                    tracing::info!("In queue");
                    true
                }
                QueryTrackResult::RecreateStreamRequired => {
                    tracing::info!("Not in queue");
                    false
                }
            };
        }

        self.sink.play();
        self.set_target_status(Status::Playing);

        if !next_track
            && let Some((id, position)) = self.pending_seek.take()
            && id == track.id
        {
            self.seek_once_started(position).await?;
        }

        if next_track {
            self.reports.prepare_track(
                track.id,
                Duration::from_secs(track.duration_seconds.into()),
                local,
            );
        } else {
            self.reports
                .track_started(
                    track.id,
                    Duration::from_secs(track.duration_seconds.into()),
                    self.sink.position(),
                    local,
                )
                .await;
        }

        Ok(())
    }

    async fn seek_once_started(&mut self, position: Duration) -> AppResult<()> {
        for _ in 0..20 {
            if !self.sink.position().is_zero() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        self.seek(position)
    }

    async fn set_volume(&self, volume: f32) -> AppResult<()> {
        self.volume.send(volume)?;
        self.sink.sync_volume();
        self.database.set_volume(volume).await?;
        Ok(())
    }

    fn set_auto_play(&self, enable: bool) -> AppResult<()> {
        let changed = *self.auto_play.borrow() != enable;
        self.auto_play.send(enable)?;

        if changed {
            save_to_config(Setting::AutoPlay(enable));
        }

        Ok(())
    }

    const fn set_play_only_selected_track(&mut self, enable: bool) {
        self.play_only_selected_track = enable;
    }

    async fn broadcast_tracklist(&self, mut tracklist: Tracklist) -> AppResult<()> {
        if *self.auto_play.borrow() && *self.active.borrow() {
            let queue = tracklist.queue();
            let tracks_remaining = queue.len().saturating_sub(tracklist.current_position());

            if tracks_remaining == 1 {
                let suggestion = self
                    .client
                    .suggest_track(queue.iter().map(|x| x.track.id).collect())
                    .await;

                if let Ok(suggestion) = suggestion {
                    tracklist.set_list_type(TracklistType::Tracks);
                    tracklist.push_track(suggestion);
                }
            }
        }

        self.database.set_tracklist(&tracklist).await?;
        self.tracklist_tx.send(tracklist)?;
        Ok(())
    }

    fn seek(&mut self, duration: Duration) -> AppResult<()> {
        if self.sink.is_empty() {
            let current = self
                .tracklist_rx
                .borrow()
                .current_track()
                .map(|track| track.id);

            self.pending_seek = current.map(|id| (id, duration));
            self.position.send(duration)?;
            return Ok(());
        }

        let previous_position = self.sink.position();

        match self.sink.seek(duration) {
            Ok(()) => {
                let new_position = self.sink.position();

                self.reports.seeked(previous_position, new_position);

                self.position.send(new_position)?;
            }
            Err(error) => {
                tracing::warn!("Seek to {:?} failed: {error:?}", duration);
            }
        }

        Ok(())
    }

    fn jump_forward(&mut self) -> AppResult<()> {
        let duration = self
            .tracklist_rx
            .borrow()
            .current_track()
            .map(|x| Duration::from_secs(u64::from(x.duration_seconds)));

        if let Some(duration) = duration {
            let ten_seconds = Duration::from_secs(10);
            let next_position = self.sink.position().saturating_add(ten_seconds);

            if next_position < duration {
                self.seek(next_position)?;
            } else {
                self.seek(duration)?;
            }
        }

        Ok(())
    }

    fn jump_backward(&mut self) -> AppResult<()> {
        let current_position = self.sink.position();

        if current_position.as_millis() < 10000 {
            self.seek(Duration::default())?;
        } else {
            let ten_seconds = Duration::from_secs(10);
            let seek_position = current_position
                .checked_sub(ten_seconds)
                .ok_or(PlayerError::Seek)?;

            self.seek(seek_position)?;
        }
        Ok(())
    }

    async fn skip_to_position(&mut self, new_position: usize, force: bool) -> AppResult<()> {
        let mut tracklist = self.tracklist_rx.borrow().clone();
        let current_position = tracklist.current_position();

        // Typical previous skip functionality where if,
        // the track is greater than 1 second into playing,
        // then it goes to the beginning. If triggered again
        // within a second after playing, it will skip to the previous track.
        if !force && new_position < current_position && self.position.borrow().as_millis() > 1000 {
            self.seek(Duration::default())?;
            return Ok(());
        }

        if tracklist.skip_to_track(new_position).is_some() {
            self.restart_queue(tracklist, QueueStart::IfPlaying).await?;
        } else {
            tracklist.reset();
            self.restart_queue(tracklist, QueueStart::Paused).await?;
        }

        Ok(())
    }

    async fn next(&mut self) -> AppResult<()> {
        let current_position = self.tracklist_rx.borrow().current_position();
        self.skip_to_position(current_position.saturating_add(1), true)
            .await
    }

    async fn previous(&mut self) -> AppResult<()> {
        let current_position = self.tracklist_rx.borrow().current_position();
        self.skip_to_position(current_position.saturating_sub(1), false)
            .await
    }

    fn clear_sink_state(&mut self) {
        self.sink.clear();
        self.next_track_is_queried = false;
        self.next_track_in_sink_queue = false;
    }

    async fn restart_queue(&mut self, tracklist: Tracklist, start: QueueStart) -> AppResult<()> {
        let should_play = match start {
            QueueStart::Always => true,
            QueueStart::IfPlaying => matches!(
                *self.target_status.borrow(),
                Status::Playing | Status::Buffering
            ),
            QueueStart::Paused => false,
        };

        self.reports.stopped(self.sink.position());

        self.pending_seek = None;
        self.position.send_replace(Duration::default());

        if should_play && let Some(track) = tracklist.current_track() {
            self.clear_sink_state();
            tracing::info!("Restarting queue with: {}", track.title);
            self.query_track(track, false).await?;
        } else {
            self.stop();
        }

        self.broadcast_tracklist(tracklist).await
    }

    async fn new_track_queue(
        &mut self,
        items: Vec<NewQueueItem>,
        play: bool,
        start_index: Option<usize>,
    ) -> AppResult<()> {
        let start_connect_id = start_index
            .and_then(|index| items.get(index))
            .map(|item| item.connect_id);

        let tracks = self
            .fetch_tracks(items.iter().map(|item| item.track_id).collect())
            .await?;

        let mut queue_items = Vec::with_capacity(items.len());

        for item in &items {
            let Some(track) = tracks.get(&item.track_id) else {
                continue;
            };

            let index = queue_items.len();

            queue_items.push(QueueItem {
                track: track.clone(),
                queue_id: u64::try_from(index).unwrap_or_default(),
                index,
                connect_id: Some(item.connect_id),
            });
        }

        let mut tracklist = Tracklist::new_with_id(TracklistType::Tracks, queue_items);

        let start_index = start_connect_id
            .and_then(|connect_id| tracklist.position_of_connect_id(connect_id))
            .unwrap_or(0);

        tracklist.skip_to_track(start_index);

        let start = if play {
            QueueStart::Always
        } else {
            QueueStart::Paused
        };

        self.restart_queue(tracklist, start).await
    }

    async fn replace_queue(
        &mut self,
        items: Vec<NewQueueItem>,
        keep_unknown: bool,
    ) -> AppResult<()> {
        let mut tracklist = self.tracklist_rx.borrow().clone();
        let mut unknown: Vec<QueueItem> = tracklist
            .queue()
            .into_iter()
            .filter(|item| item.connect_id.is_none())
            .cloned()
            .collect();
        let mut matched = Vec::with_capacity(items.len());
        let mut missing = Vec::new();
        for item in &items {
            let known = known_item(&tracklist, *item).or_else(|| {
                let index = unknown
                    .iter()
                    .position(|local| local.track.id == item.track_id)?;
                let mut local = unknown.remove(index);
                local.connect_id = Some(item.connect_id);
                Some(local)
            });
            if known.is_none() {
                missing.push(item.track_id);
            }
            matched.push(known);
        }
        let tracks = self.fetch_tracks(missing).await?;
        let queue: Vec<QueueItem> = items
            .iter()
            .zip(matched)
            .filter_map(|(item, known)| {
                known.or_else(|| {
                    let track = tracks.get(&item.track_id)?;
                    Some(tracklist.queue_item(track.clone(), Some(item.connect_id)))
                })
            })
            .collect();

        let before = fingerprint(&tracklist);
        let mut adopted = tracklist.clone();
        let current_survives = adopted.replace(queue, keep_unknown);
        if fingerprint(&adopted) == before {
            return Ok(());
        }

        let same_items = adopted
            .queue()
            .iter()
            .map(|item| item.queue_id)
            .eq(tracklist.queue().iter().map(|item| item.queue_id));
        if !same_items {
            adopted.set_list_type(TracklistType::Tracks);
        }

        if current_survives {
            self.update_queue(adopted).await
        } else {
            self.restart_queue(adopted, QueueStart::Paused).await
        }
    }

    fn stop(&mut self) {
        let position = self.sink.position();

        self.reports.stopped(position);
        self.set_target_status(Status::Paused);
        self.sink.pause();
        self.clear_sink_state();
        self.pending_seek = None;
        self.position.send_replace(Duration::default());
    }

    /// The tracks of a Qobuz Connect queue by id; tracks the catalog no longer serves are left out and logged.
    async fn fetch_tracks(&self, track_ids: Vec<u32>) -> AppResult<HashMap<u32, Track>> {
        let tracks: HashMap<u32, Track> = self
            .client
            .tracks(&track_ids)
            .await?
            .into_iter()
            .map(|track| (track.id, track))
            .collect();
        for track_id in track_ids.iter().filter(|id| !tracks.contains_key(id)) {
            tracing::warn!(
                "Skipping track {track_id} of the Qobuz Connect queue, the catalog does not serve it"
            );
        }
        Ok(tracks)
    }

    async fn clear_queue(&mut self) -> AppResult<()> {
        let mut tracklist = self.tracklist_rx.borrow().clone();

        tracklist.clear_queue();

        self.broadcast_tracklist(tracklist).await?;
        Ok(())
    }

    async fn update_queue(&mut self, tracklist: Tracklist) -> AppResult<()> {
        self.next_track_is_queried = false;
        self.sink.clear_queue();
        self.broadcast_tracklist(tracklist).await?;
        Ok(())
    }

    async fn play_track(&mut self, track_id: u32) -> AppResult<()> {
        let mut track: Track = self.client.track(track_id).await?;
        track.status = TrackStatus::Playing;

        let tracklist = Tracklist::new(TracklistType::Tracks, tracks_to_queue_items(vec![track]));

        self.restart_queue(tracklist, QueueStart::Always).await
    }

    async fn play_album(
        &mut self,
        album_id: &str,
        index: usize,
        from_selection: bool,
    ) -> AppResult<()> {
        let album: Album = self.client.album(album_id).await?;

        let only_selected = from_selection && self.play_only_selected_track;
        let (tracks, start_index) = tracks_to_queue(album.tracks, index, only_selected);

        let mut tracklist = Tracklist::new(
            TracklistType::Album(AlbumTracklist {
                title: album.title,
                id: album.id,
                image: Some(album.image),
            }),
            tracks_to_queue_items(tracks),
        );

        tracklist.skip_to_track(start_index);
        self.restart_queue(tracklist, QueueStart::Always).await
    }

    async fn play_top_tracks(
        &mut self,
        artist_id: u32,
        index: usize,
        from_selection: bool,
    ) -> AppResult<()> {
        let artist = self.client.artist_page(artist_id).await?;

        let only_selected = from_selection && self.play_only_selected_track;
        let (tracks, start_index) = tracks_to_queue(artist.top_tracks, index, only_selected);

        let mut tracklist = Tracklist::new(
            TracklistType::TopTracks(TopTracklist {
                artist_name: artist.name,
                id: artist_id,
                image: artist.image,
            }),
            tracks_to_queue_items(tracks),
        );

        tracklist.skip_to_track(start_index);
        self.restart_queue(tracklist, QueueStart::Always).await
    }

    async fn play_tracks(
        &mut self,
        tracks: Vec<Track>,
        shuffle: bool,
        index: usize,
        from_selection: bool,
    ) -> AppResult<()> {
        let only_selected = from_selection && self.play_only_selected_track && !shuffle;
        let (mut tracks, mut start_index) = tracks_to_queue(tracks, index, only_selected);

        if shuffle {
            tracks.shuffle(&mut rand::rng());
            start_index = index;
        }

        let mut tracklist = Tracklist::new(TracklistType::Tracks, tracks_to_queue_items(tracks));
        tracklist.skip_to_track(start_index);
        self.restart_queue(tracklist, QueueStart::Always).await
    }

    async fn play_playlist(
        &mut self,
        playlist_id: u32,
        index: usize,
        shuffle: bool,
        from_selection: bool,
    ) -> AppResult<()> {
        let playlist = self.client.playlist(playlist_id).await?;

        let only_selected = from_selection && self.play_only_selected_track && !shuffle;
        let (tracks, mut start_index) = tracks_to_queue(playlist.tracks, index, only_selected);

        let mut queue: Vec<QueueItem> = tracks_to_queue_items(tracks);

        if shuffle {
            queue.shuffle(&mut rand::rng());
            start_index = index;
        }

        let mut tracklist = Tracklist::new(
            TracklistType::Playlist(PlaylistTracklist {
                title: playlist.title,
                id: playlist.id,
                image: playlist.image,
            }),
            queue,
        );

        tracklist.skip_to_track(start_index);

        self.restart_queue(tracklist, QueueStart::Always).await
    }

    async fn remove_index_from_queue(&mut self, index: usize) -> AppResult<()> {
        let mut tracklist = self.tracklist_rx.borrow().clone();

        tracklist.remove_track(index);
        self.update_queue(tracklist).await?;
        Ok(())
    }

    async fn add_tracks_to_queue(&mut self, tracks: Vec<Track>) -> AppResult<()> {
        let mut tracklist = self.tracklist_rx.borrow().clone();
        tracklist.set_list_type(TracklistType::Tracks);

        let track_titles: Vec<_> = tracks.iter().map(|x| x.title.clone()).collect();
        let track_titles = track_titles.join(", ");

        let notification = Notification::Info(format!("{track_titles} added to queue"));

        for track in tracks {
            tracklist.push_track(track);
        }

        self.update_queue(tracklist).await?;
        self.broadcast.send(notification);
        Ok(())
    }

    async fn play_tracks_next(&mut self, mut tracks: Vec<Track>) -> AppResult<()> {
        let mut tracklist = self.tracklist_rx.borrow().clone();
        tracklist.set_list_type(TracklistType::Tracks);

        let track_titles: Vec<_> = tracks.iter().map(|x| x.title.clone()).collect();
        let track_titles = track_titles.join(", ");

        let notification = Notification::Info(format!("{track_titles} playing next"));

        let current_index = tracklist.current_position();

        tracks.reverse();
        for track in tracks {
            tracklist.insert_track(current_index.saturating_add(1), track);
        }

        self.update_queue(tracklist).await?;
        self.broadcast.send(notification);
        Ok(())
    }

    async fn reorder_queue(&mut self, new_order: &[usize]) -> AppResult<()> {
        let mut tracklist = self.tracklist_rx.borrow().clone();

        tracklist.reorder_queue(new_order);

        self.update_queue(tracklist).await?;
        Ok(())
    }

    async fn tick(&mut self) -> AppResult<()> {
        if *self.target_status.borrow() != Status::Playing {
            return Ok(());
        }

        if !*self.active_rx.borrow() {
            return Ok(());
        }

        let position = self.sink.position();
        self.position.send(position)?;

        let duration = self
            .tracklist_rx
            .borrow()
            .current_track()
            .map(|x| x.duration_seconds);

        if let Some(duration) = duration {
            let position = position.as_secs();
            let duration = u64::from(duration);

            let track_about_to_finish = duration.saturating_sub(position) < 60;

            if track_about_to_finish && !self.next_track_is_queried {
                tracing::info!("Track about to finish");

                let tracklist = self.tracklist_rx.borrow().clone();

                if let Some(next_track) = tracklist.next_track() {
                    tracing::info!("Query next track: {} from tick", &next_track.title);
                    self.query_track(next_track, true).await?;
                }
            }
        }

        Ok(())
    }

    async fn handle_message(&mut self, notification: ControlCommand) -> AppResult<()> {
        if !*self.active.borrow() {
            tracing::info!("Skipping command due to not being active device");
            return Ok(());
        }

        match notification {
            ControlCommand::Album {
                id,
                index,
                from_selection,
            } => {
                self.play_album(&id, index, from_selection).await?;
            }
            ControlCommand::Playlist {
                id,
                index,
                shuffle,
                from_selection,
            } => {
                self.play_playlist(id, index, shuffle, from_selection)
                    .await?;
            }
            ControlCommand::ArtistTopTracks {
                artist_id,
                index,
                from_selection,
            } => {
                self.play_top_tracks(artist_id, index, from_selection)
                    .await?;
            }
            ControlCommand::Track { id } => {
                self.play_track(id).await?;
            }
            ControlCommand::Tracks {
                tracks,
                shuffle,
                index,
                from_selection,
            } => {
                self.play_tracks(tracks, shuffle, index, from_selection)
                    .await?;
            }
            ControlCommand::Next => {
                self.next().await?;
            }
            ControlCommand::Previous => {
                self.previous().await?;
            }
            ControlCommand::PlayPause => {
                self.play_pause().await?;
            }
            ControlCommand::Play => {
                self.play().await?;
            }
            ControlCommand::Pause => {
                self.pause();
            }
            ControlCommand::SkipToPosition {
                new_position,
                force,
            } => {
                self.skip_to_position(new_position, force).await?;
            }
            ControlCommand::JumpForward => {
                self.jump_forward()?;
            }
            ControlCommand::JumpBackward => {
                self.jump_backward()?;
            }
            ControlCommand::Seek { time } => {
                self.seek(time)?;
            }
            ControlCommand::SetVolume { volume } => {
                self.set_volume(volume).await?;
            }
            ControlCommand::SetAutoPlay { enable } => {
                self.set_auto_play(enable)?;
            }
            ControlCommand::SetPlayOnlySelectedTrack { enable } => {
                self.set_play_only_selected_track(enable);
            }
            ControlCommand::RemoveIndexFromQueue { index } => {
                self.remove_index_from_queue(index).await?;
            }
            ControlCommand::AddTracksToQueue { tracks } => self.add_tracks_to_queue(tracks).await?,
            ControlCommand::PlayTracksNext { tracks } => self.play_tracks_next(tracks).await?,
            ControlCommand::ReorderQueue { new_order } => self.reorder_queue(&new_order).await?,
            ControlCommand::NewQueue {
                items,
                play,
                start_index,
            } => self.new_track_queue(items, play, start_index).await?,
            ControlCommand::ReplaceQueue {
                items,
                keep_unknown,
            } => self.replace_queue(items, keep_unknown).await?,
            ControlCommand::ClearQueue => self.clear_queue().await?,
            ControlCommand::Stop => {
                self.stop();
            }
            ControlCommand::StreamingConfiguration { configuration } => match configuration {
                StreamingConfiguration::SetMaxAudioQuality { new_quality } => {
                    let changed = self.client.max_audio_quality().await != new_quality;
                    self.client.set_max_audio_quality(new_quality).await;

                    if changed {
                        save_to_config(Setting::MaxAudioQuality(new_quality));
                    }
                }
                StreamingConfiguration::SetAudioCacheDirectory { new_directory } => {
                    let new_directory = expand_tilde(&new_directory);
                    self.downloader.set_audio_cache_dir(new_directory);
                }
                StreamingConfiguration::UseFileBasedStreaming {
                    use_file_based_streaming,
                } => {
                    tracing::info!("Using file based streaming: {use_file_based_streaming}");
                    self.client
                        .use_file_based_streaming(use_file_based_streaming)
                        .await?;
                }
            },
        }
        Ok(())
    }

    async fn track_finished(&mut self) -> AppResult<()> {
        self.reports.track_finished();

        let mut tracklist = self.tracklist_rx.borrow().clone();

        let current_position = tracklist.current_position();
        let new_position = current_position.saturating_add(1);

        let next_track = tracklist.skip_to_track(new_position).cloned();

        if let Some(next_track) = next_track {
            if self.next_track_in_sink_queue {
                // The sink has transitioned to the previously prepared track.
                self.reports
                    .prepared_track_started(self.sink.position())
                    .await;
            } else {
                tracing::info!(
                    "Track finished and next track is not in queue. Resetting queue and querying track."
                );

                self.clear_sink_state();

                if let Some(delay) = self.sample_rate_change_delay {
                    tracing::info!("Waiting for sample rate change delay");
                    sleep(delay).await;
                }

                self.query_track(&next_track, false).await?;
            }
        } else {
            tracklist.reset();
            self.stop();
        }

        self.next_track_is_queried = false;
        self.next_track_in_sink_queue = false;

        self.broadcast_tracklist(tracklist).await?;

        Ok(())
    }

    pub async fn handle_active_change(&mut self, active: bool) -> AppResult<()> {
        if active {
            let tracklist = self.tracklist_rx.borrow().clone();

            self.clear_sink_state();

            if matches!(
                *self.target_status.borrow(),
                Status::Playing | Status::Buffering
            ) && let Some(track) = tracklist.current_track()
            {
                self.query_track(track, false).await?;
            }
        } else {
            self.reports.deactivated(self.sink.position());
            self.sink.clear();
        }

        Ok(())
    }

    pub async fn player_loop(&mut self, mut exit_receiver: ExitReceiver) -> AppResult<()> {
        let mut interval = tokio::time::interval(Duration::from_millis(INTERVAL_MS));

        loop {
            select! {
                _ = interval.tick() => {
                    if let Err(err) = self.tick().await {
                        self.broadcast.send_error(err.to_string());
                    }
                }

                Ok(notification) = self.controls_rx.recv() => {
                    if let Err(err) = self.handle_message(notification).await {
                        self.broadcast.send_error(err.to_string());
                    }
                }

                Ok(()) = self.track_finished.changed() => {
                    if let Err(err) = self.track_finished().await {
                        self.broadcast.send_error(err.to_string());
                    }
                }

                Ok(()) = self.active_rx.changed() => {
                    let active = {
                        let active = self.active_rx.borrow_and_update();
                        *active
                    };

                    if let Err(err) =  self.handle_active_change(active).await {
                        self.broadcast.send_error(err.to_string());
                    }
                }

                Ok(exit) = exit_receiver.recv() => {
                    if exit {
                        self.reports.stopped(self.sink.position());
                        break;
                    }
                }
            }
        }

        Ok(())
    }
}

fn fingerprint(tracklist: &Tracklist) -> Vec<(u64, Option<i32>, TrackStatus)> {
    tracklist
        .queue()
        .iter()
        .map(|item| (item.queue_id, item.connect_id, item.track.status.clone()))
        .collect()
}

fn known_item(tracklist: &Tracklist, item: NewQueueItem) -> Option<QueueItem> {
    tracklist
        .queue()
        .into_iter()
        .find(|queued| {
            queued.connect_id == Some(item.connect_id) && queued.track.id == item.track_id
        })
        .cloned()
}

/// The available tracks to queue and the position to start at, given the full list and the index
/// of the track the user picked in it. With `only_selected` the queue is just that track; if the
/// picked track is unavailable (or the index is out of range) the whole available list is queued
/// instead, so a different track is never played in its place.
fn tracks_to_queue(tracks: Vec<Track>, index: usize, only_selected: bool) -> (Vec<Track>, usize) {
    if only_selected && let Some(selected) = tracks.get(index).filter(|track| track.available) {
        return (vec![selected.clone()], 0);
    }

    let unstreamable_tracks_to_index = tracks.iter().take(index).filter(|t| !t.available).count();
    let tracks = tracks.into_iter().filter(|t| t.available).collect();

    (tracks, index.saturating_sub(unstreamable_tracks_to_index))
}

fn tracks_to_queue_items(tracks: Vec<Track>) -> Vec<QueueItem> {
    tracks
        .into_iter()
        .zip(0_u64..)
        .enumerate()
        .map(|(index, (track, queue_id))| QueueItem {
            track,
            queue_id,
            index,
            connect_id: None,
        })
        .collect()
}

#[allow(clippy::unwrap_used)]
/// Saves a change made while playing, from any source, so it is the value on the next start. A
/// failed save is logged and the change still applies.
fn save_to_config(setting: Setting) {
    let Some(path) = config::config_path() else {
        return;
    };

    if let Err(error) = config::save(&path, &[setting]) {
        tracing::warn!("{error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: u32, available: bool) -> Track {
        Track {
            id,
            available,
            ..Default::default()
        }
    }

    fn ids(tracks: &[Track]) -> Vec<u32> {
        tracks.iter().map(|t| t.id).collect()
    }

    #[test]
    fn only_the_selected_track_is_queued_when_asked() {
        let tracks = vec![track(1, true), track(2, true), track(3, true)];

        let (queued, start) = tracks_to_queue(tracks, 1, true);

        assert_eq!(ids(&queued), vec![2]);
        assert_eq!(start, 0);
    }

    #[test]
    fn the_selected_index_counts_unavailable_tracks_before_it() {
        let tracks = vec![
            track(1, false),
            track(2, true),
            track(3, false),
            track(4, true),
        ];

        let (queued, start) = tracks_to_queue(tracks, 3, true);

        assert_eq!(ids(&queued), vec![4]);
        assert_eq!(start, 0);
    }

    #[test]
    fn an_unavailable_selected_track_falls_back_to_queueing_everything() {
        let tracks = vec![track(1, true), track(2, false), track(3, true)];

        let (queued, start) = tracks_to_queue(tracks, 1, true);

        assert_eq!(ids(&queued), vec![1, 3]);
        assert_eq!(start, 1);
    }

    #[test]
    fn an_out_of_range_selection_falls_back_to_queueing_everything() {
        let tracks = vec![track(1, true), track(2, true)];

        let (queued, _) = tracks_to_queue(tracks, 5, true);

        assert_eq!(ids(&queued), vec![1, 2]);
    }

    #[test]
    fn without_only_selected_everything_available_is_queued_from_the_index() {
        let tracks = vec![track(1, false), track(2, true), track(3, true)];

        let (queued, start) = tracks_to_queue(tracks, 2, false);

        assert_eq!(ids(&queued), vec![2, 3]);
        assert_eq!(start, 1);
    }
}
