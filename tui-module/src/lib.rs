use std::{path::PathBuf, sync::Arc};

use app::{App, create_now_playing_state};
use cli_module::{SharedPlaybackConfig, SharedPlaybackDevice, SharedPlaybackDeviceId};
use controls_module::{
    ExitSender, PositionReceiver, StatusReceiver, TracklistReceiver, controls::Controls,
};
use favorites::FavoritesState;
use player_module::{
    AppResult,
    client::StreamClient,
    config::Config,
    database::Database,
    error::PlayerError,
    notification::{Notification, NotificationBroadcast},
};
use queue::QueueState;
use ratatui::{prelude::*, widgets::Paragraph};
use ratatui_image::picker::Picker;
use tokio::sync::{mpsc, watch};
use ui::center;

use crate::{
    app::{AppState, NotificationList, Tab, build_favorite_ids},
    image_cache::{ImageLoaded, ImageManager},
    search::SearchState,
};

mod app;
mod detail_pages;
mod discover;
mod favorites;
mod genres;
mod image_cache;
mod now_playing;
mod preferences;
mod queue;
mod search;
mod sub_tab;
mod ui;
mod widgets;

pub async fn init(
    client: Arc<StreamClient>,
    broadcast: Arc<NotificationBroadcast>,
    controls: Controls,
    position_receiver: PositionReceiver,
    tracklist_receiver: TracklistReceiver,
    status_receiver: StatusReceiver,
    exit_sender: ExitSender,
    audio_cache_ttl_sender: mpsc::UnboundedSender<u32>,
    database: Arc<Database>,
    connect_available_devices: watch::Receiver<Vec<SharedPlaybackDevice>>,
    activate_connect_device: mpsc::UnboundedSender<SharedPlaybackDeviceId>,
    shared_playback_config_sender: watch::Sender<SharedPlaybackConfig>,
    config: Config,
    config_path: Option<PathBuf>,
    disconnect_password: Option<String>,
    startup_warnings: Vec<String>,
) -> AppResult<()> {
    let mut terminal = ratatui::init();

    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());

    draw_loading_screen(&mut terminal)?;

    let tracklist_value = tracklist_receiver.borrow().clone();
    let status_value = *status_receiver.borrow();
    let queue_tracks = tracklist_value
        .queue()
        .into_iter()
        .map(|x| x.track.clone())
        .collect();
    let now_playing = create_now_playing_state(&tracklist_value, status_value);

    let favorites = FavoritesState::new(&client).await?;
    let favorite_ids = build_favorite_ids(&favorites);

    let (image_tx, image_rx) = mpsc::unbounded_channel::<ImageLoaded>();
    let image_cache = ImageManager::new(picker, image_tx);

    let mut app = App {
        broadcast,
        notifications: NotificationList::default(),
        controls,
        database,
        now_playing,
        position: position_receiver,
        tracklist: tracklist_receiver,
        status: status_receiver,
        current_screen: Tab::default(),
        exit: bool::default(),
        should_draw: true,
        should_clear: false,
        state: AppState::default(),
        favorites,
        favorite_ids,
        search: SearchState::default(),
        queue: QueueState::new(queue_tracks),
        discover: discover::DiscoverState::new(&client).await?,
        genres: genres::GenresState::new(&client).await?,
        preferences: preferences::PreferencesState::new(
            exit_sender.clone(),
            audio_cache_ttl_sender,
            config,
            config_path,
            disconnect_password,
        ),
        client,
        image_cache,
        image_rx,
        connect_available_devices,
        activate_connect_device,
        shared_playback_config_sender,
    };

    // The broadcast drops messages nobody has subscribed to yet, so startup warnings go straight
    // into the list.
    for warning in startup_warnings {
        app.notifications.push(Notification::Warning(warning));
    }

    app.update_favorites().await;

    let result = app.run(&mut terminal).await;
    ratatui::restore();
    let _ = exit_sender.send(true);

    Ok(result?)
}

fn draw_loading_screen<B: Backend>(terminal: &mut Terminal<B>) -> AppResult<()> {
    let ascii_art = r"
              _     _            
   __ _  ___ | |__ (_)_ __   ___ 
  / _` |/ _ \| '_ \| | '_ \ / _ \
 | (_| | (_) | |_) | | | | |  __/
  \__, |\___/|_.__/|_|_| |_|\___|
     |_|                         
";

    let width = 33;
    let height = 7;

    terminal
        .draw(|f| {
            let area = center(
                f.area(),
                Constraint::Length(width),
                Constraint::Length(height),
            );
            let paragraph = Paragraph::new(ascii_art).alignment(Alignment::Left);
            f.render_widget(paragraph, area);
        })
        .map_err(|_| PlayerError::Terminal {
            message: "Error rendering".to_string(),
        })?;

    Ok(())
}
