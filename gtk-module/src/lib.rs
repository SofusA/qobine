use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use adw::{Application, prelude::*};
use cli_module::{SharedPlaybackConfig, SharedPlaybackDevice, SharedPlaybackDeviceId};
use controls_module::{
    ExitSender, PositionReceiver, Status, StatusReceiver, TracklistReceiver, VolumeReceiver,
    controls::Controls, tracklist::Tracklist,
};
use libadwaita::{self as adw, ApplicationWindow};
use player_module::{
    AppResult,
    client::{StreamClient, exchange_oauth_code},
    config::Config,
    database::{Credentials, Database},
    error::PlayerError,
    notification::{Notification, NotificationBroadcast},
};
use tokio::sync::{
    mpsc::{self, UnboundedSender},
    watch,
};
use webkit6::{WebView, prelude::*};

use crate::{
    callbacks::{CallbackHandles, build_callbacks},
    ui::{
        DetailPage, app_shell::AppShell, now_playing_bar::NowPlayingBar,
        preferences::PreferencesSettings,
    },
};

mod callbacks;
mod ui;

pub fn init(
    client: Arc<StreamClient>,
    app_id: String,
    tracklist_receiver: TracklistReceiver,
    status_receiver: StatusReceiver,
    position_receiver: PositionReceiver,
    volume_receiver: VolumeReceiver,
    controls: Controls,
    database: Arc<Database>,
    exit_sender: &ExitSender,
    audio_cache_ttl_sender: mpsc::UnboundedSender<u32>,
    broadcast: Arc<NotificationBroadcast>,
    shared_devices_rx: watch::Receiver<Vec<SharedPlaybackDevice>>,
    set_active_device_tx: mpsc::UnboundedSender<SharedPlaybackDeviceId>,
    shared_playback_config_sender: watch::Sender<SharedPlaybackConfig>,
    config: Config,
    config_path: Option<PathBuf>,
    disconnect_password: Option<String>,
    startup_warnings: Vec<String>,
) -> AppResult<()> {
    libadwaita::init().map_err(|err| PlayerError::Gtk {
        message: err.to_string(),
    })?;

    let application = libadwaita::Application::builder()
        .application_id("io.github.sofusa.qobine")
        .build();

    let is_logged_in = client.credentials_is_set()?;

    let (login_sender, mut login_receiver) = mpsc::unbounded_channel::<String>();
    let (ui_sender, ui_receiver) = mpsc::unbounded_channel::<UiEvent>();
    let ui_receiver = RefCell::new(Some(ui_receiver));

    // The channel holds these until the window exists and starts reading it.
    for warning in startup_warnings {
        if let Err(err) = ui_sender.send(UiEvent::Toast(warning)) {
            tracing::error!("{err}");
        }
    }

    let app_id_for_window = app_id.clone();

    application.connect_activate({
        let client = client.clone();
        let database = database.clone();
        let tracklist_receiver = tracklist_receiver;
        let status_receiver = status_receiver;
        let position_receiver = position_receiver;
        let controls = controls;
        let exit_sender = exit_sender.clone();
        let login_sender = login_sender;
        let ui_sender = ui_sender.clone();
        let preferences_settings = (config, config_path, disconnect_password);

        move |app| {
            if let Some(window) = app.active_window() {
                window.present();
                return;
            }

            if !is_logged_in {
                let oauth_url = format!(
                    "https://www.qobuz.com/signin/oauth?ext_app_id={app_id_for_window}&redirect_url=http://localhost"
                );

                oauth_login_window(app, &oauth_url, login_sender.clone());
            }

            let Some(ui_receiver) = ui_receiver
                .borrow_mut()
                .take() else {
                    tracing::error!("activate called more than once");
                    return ;
                };

            build_ui(
                app,
                tracklist_receiver.clone(),
                status_receiver.clone(),
                position_receiver.clone(),
                volume_receiver.clone(),
                controls.clone(),
                client.clone(),
                database.clone(),
                &exit_sender,
                &audio_cache_ttl_sender,
                ui_sender.clone(),
                ui_receiver,
                &broadcast,
                shared_devices_rx.clone(),
                &set_active_device_tx,
                shared_playback_config_sender.clone(),
                PreferencesSettings {
                    config: preferences_settings.0.clone(),
                    config_path: preferences_settings.1.clone(),
                    disconnect_password: preferences_settings.2.clone(),
                },
            );
        }
    });

    let client_clone = client;
    let database_clone = database;
    let app_id_for_exchange = app_id;
    let ui_sender = ui_sender;

    glib::MainContext::default().spawn_local(async move {
        if is_logged_in {
            if let Err(err) = ui_sender.send(UiEvent::FavoritesChanged) {
                tracing::error!("{err}");
            }

            return;
        }

        let result: AppResult<()> = async {
            let Some(code) = login_receiver.recv().await else {
                return Err(PlayerError::Login {
                    message: "Error receiving login token".to_string(),
                });
            };

            let oauth = exchange_oauth_code(&code, &app_id_for_exchange).await?;
            let credentials: Credentials = oauth.into();
            client_clone.set_credentials(credentials.clone()).await?;
            database_clone.set_credentials(Some(credentials)).await?;

            if let Err(err) = ui_sender.send(UiEvent::FavoritesChanged) {
                tracing::error!("{err}");
            }

            Ok(())
        }
        .await;

        if let Err(err) = result {
            tracing::error!("login flow failed: {:?}", err);
        }
    });

    application.run();

    _ = exit_sender.send(true);
    Ok(())
}

fn build_ui(
    app: &Application,
    tracklist_receiver: TracklistReceiver,
    status_receiver: StatusReceiver,
    position_receiver: PositionReceiver,
    volume_receiver: VolumeReceiver,
    controls: Controls,
    client: Arc<StreamClient>,
    database: Arc<Database>,
    exit_sender: &ExitSender,
    audio_cache_ttl_sender: &mpsc::UnboundedSender<u32>,
    ui_sender: mpsc::UnboundedSender<UiEvent>,
    ui_receiver: mpsc::UnboundedReceiver<UiEvent>,
    broadcast: &NotificationBroadcast,
    shared_devices_rx: watch::Receiver<Vec<SharedPlaybackDevice>>,
    set_active_device_tx: &mpsc::UnboundedSender<SharedPlaybackDeviceId>,
    shared_playback_config_sender: watch::Sender<SharedPlaybackConfig>,
    preferences_settings: PreferencesSettings,
) {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Qobine")
        .default_width(800)
        .default_height(1000)
        .hide_on_close(true)
        .build();

    let app_nav = adw::NavigationView::new();

    let detail_pages: Rc<RefCell<Vec<Rc<dyn DetailPage>>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let detail_pages = detail_pages.clone();
        app_nav.connect_popped(move |_nav, popped_page| {
            detail_pages
                .borrow_mut()
                .retain(|detail_page| detail_page.page() != popped_page);
        });
    }

    let callback_handles = Rc::new(build_callbacks(
        &app_nav,
        &controls,
        client.clone(),
        detail_pages.clone(),
        &tracklist_receiver,
        &ui_sender,
    ));

    let on_open_album = callback_handles.album.clone();
    let on_open_artist = callback_handles.artist.clone();
    let on_open_playlist = callback_handles.playlist.clone();

    let shell = AppShell::new(
        app,
        client,
        &controls,
        database,
        exit_sender,
        audio_cache_ttl_sender,
        &on_open_album,
        &on_open_artist,
        &on_open_playlist,
        &ui_sender,
        preferences_settings,
    );

    let root_page = adw::NavigationPage::builder()
        .title("Qobine")
        .child(shell.widget())
        .build();
    app_nav.add(&root_page);

    let now_playing = NowPlayingBar::new(
        controls,
        set_active_device_tx.clone(),
        on_open_album,
        on_open_artist,
        on_open_playlist,
        *volume_receiver.borrow(),
    );

    let toast_overlay = adw::ToastOverlay::new();

    let vbox = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .build();
    vbox.append(&app_nav);
    vbox.append(&now_playing.revealer);

    toast_overlay.set_child(Some(&vbox));

    window.set_content(Some(&toast_overlay));

    window.present();

    let tracklist_value = tracklist_receiver.borrow().clone();
    now_playing.update(&tracklist_value);
    shell.tracklist_updated(&tracklist_value);

    setup_listener(
        ui_sender,
        ui_receiver,
        tracklist_receiver,
        status_receiver,
        position_receiver,
        volume_receiver,
        shared_playback_config_sender,
        shared_devices_rx,
        broadcast,
        now_playing,
        shell,
        detail_pages,
        toast_overlay,
        callback_handles,
        exit_sender,
        window,
    );
}

fn setup_listener(
    sender: mpsc::UnboundedSender<UiEvent>,
    mut receiver: mpsc::UnboundedReceiver<UiEvent>,
    mut tracklist_receiver: TracklistReceiver,
    mut status_receiver: StatusReceiver,
    mut position_receiver: PositionReceiver,
    mut volume_receiver: VolumeReceiver,
    shared_playback_config_sender: watch::Sender<SharedPlaybackConfig>,
    mut shared_devices_rx: watch::Receiver<Vec<SharedPlaybackDevice>>,
    broadcast: &NotificationBroadcast,
    now_playing_bar: NowPlayingBar,
    shell: AppShell,
    detail_pages: Rc<RefCell<Vec<Rc<dyn DetailPage>>>>,
    toast_overlay: adw::ToastOverlay,
    callback_handles: Rc<CallbackHandles>,
    exit_sender: &ExitSender,
    window: ApplicationWindow,
) {
    let mut exit_receiver = exit_sender.subscribe();
    let mut notification_receiver = broadcast.subscribe();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                Ok(()) = tracklist_receiver.changed() => {
                    let tracklist = tracklist_receiver.borrow_and_update().clone();
                    if let Err(err) = sender.send(UiEvent::Tracklist(tracklist)) {
                        tracing::error!("{err}");
                    }
                }

                Ok(()) = status_receiver.changed() => {
                    let status = *status_receiver.borrow_and_update();
                    if let Err(err) =sender.send(UiEvent::Status(status))
                    {
                        tracing::error!("{err}");
                    }
                }

                Ok(()) = position_receiver.changed() => {
                    let position = *position_receiver.borrow_and_update();
                    if let Err(err) =sender.send(UiEvent::Position(position))
                    {
                        tracing::error!("{err}");
                    }
                }

                Ok(()) = volume_receiver.changed() => {
                    let volume = *volume_receiver.borrow_and_update();
                    if let Err(err) =sender.send(UiEvent::Volume(volume))
                    {
                        tracing::error!("{err}");
                    }
                }

                Ok(()) = shared_devices_rx.changed() => {
                    let connect_available_devices = shared_devices_rx.borrow_and_update().to_vec();

                    if let Err(err) =sender.send(UiEvent::Connect(connect_available_devices))
                    {
                        tracing::error!("{err}");
                    }
                }


                Ok(exit) = exit_receiver.recv() => {
                    if exit {
                        _ = sender.send(UiEvent::Exit);
                        break;
                    }
                }

                notification = notification_receiver.recv() => {
                    if let Ok(notification) = notification {
                        let text = match notification {
                            Notification::Error(text) => format!("Error: {text}"),
                            Notification::Warning(text) | Notification::Success(text) | Notification::Info(text) => text,
                            };
                        if let Err(err) = sender.send(UiEvent::Toast(text))
                        {
                            tracing::error!("{err}");
                        }
                    }
                }
            }
        }
    });

    glib::MainContext::default().spawn_local(async move {
        let _keepalive = callback_handles;

        while let Some(update) = receiver.recv().await {
            match update {
                UiEvent::Tracklist(tracklist) => {
                    now_playing_bar.update(&tracklist);
                    shell.tracklist_updated(&tracklist);

                    if let Some(entity) = tracklist.current_playing_entity() {
                        for page in detail_pages.borrow().iter() {
                            page.update_current_playing(entity.clone());
                        }
                    }
                }
                UiEvent::Status(status) => {
                    now_playing_bar.update_now_playing_button_icon(status);
                }
                UiEvent::Position(duration) => {
                    now_playing_bar.update_progress(&duration);
                }
                UiEvent::Volume(volume) => {
                    now_playing_bar.set_volume(volume);
                }
                UiEvent::FavoritesChanged => {
                    shell.reload();
                }
                UiEvent::Toast(message) => {
                    let toast = adw::Toast::builder().title(&message).timeout(3).build();
                    toast_overlay.add_toast(toast);
                }
                UiEvent::Exit => {
                    if let Some(app) = window.application() {
                        app.quit();
                    }

                    window.close();
                    break;
                }
                UiEvent::SharedPlaybackConfig(shared_playback_config) => {
                    _ = shared_playback_config_sender.send(shared_playback_config);
                }
                UiEvent::Connect(devices) => {
                    now_playing_bar.set_output_devices(devices);
                }
            }
        }
    });
}

type UiEventSender = UnboundedSender<UiEvent>;
enum UiEvent {
    Tracklist(Tracklist),
    Status(Status),
    Position(Duration),
    Volume(f32),
    FavoritesChanged,
    Exit,
    Toast(String),
    SharedPlaybackConfig(SharedPlaybackConfig),
    Connect(Vec<SharedPlaybackDevice>),
}

fn oauth_login_window(
    app: &Application,
    oauth_url: &str,
    sender: tokio::sync::mpsc::UnboundedSender<String>,
) {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Sign in to Qobuz")
        .default_width(480)
        .default_height(720)
        .build();

    let webview = WebView::new();
    webview.load_uri(oauth_url);

    let window_weak = window.downgrade();

    webview.connect_load_changed(move |webview, event| {
        if event == webkit6::LoadEvent::Committed
            && let Some(uri) = webview.uri()
            && uri.starts_with("http://localhost/")
            && let Some(code) = extract_code_from_uri(&uri)
        {
            if let Err(err) = sender.send(code) {
                tracing::error!("{err}");
            }

            if let Some(window) = window_weak.upgrade() {
                window.close();
            }
        }
    });

    window.set_content(Some(&webview));
    window.present();
}

fn extract_code_from_uri(uri: &str) -> Option<String> {
    let url = url::Url::parse(uri).ok()?;
    url.query_pairs()
        .find(|(k, _)| k == "code_autorisation")
        .map(|(_, v)| v.to_string())
}
