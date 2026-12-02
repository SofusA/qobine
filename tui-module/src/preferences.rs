use std::path::PathBuf;

use cli_module::{ParsedDisconnect, SharedPlaybackConfig, save_settings};
use controls_module::{ExitSender, controls::Controls};
use crossterm::event::KeyModifiers;
use player_module::{
    AudioQuality,
    config::{
        Config, SharedPlayback, SharedPlaybackMode as ConfigSharedPlaybackMode, changed_settings,
    },
    database::Database,
    notification::Notification,
};
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEventKind},
    prelude::*,
    widgets::{Block, Borders, ListState, Paragraph},
};
use tokio::sync::{mpsc, watch};
use tui_input::{Input, backend::crossterm::EventHandler};

use crate::{
    app::{NotificationList, Output},
    ui::{HIGHLIGHT_TEXT_STYLE, block, sidebar},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PreferencesTab {
    #[default]
    Cache,
    Audio,
    SharedPlayback,
    Logout,
}

impl PreferencesTab {
    fn next(self) -> Self {
        match self {
            Self::Cache => Self::Audio,
            Self::Audio => Self::SharedPlayback,
            Self::SharedPlayback => Self::Logout,
            Self::Logout => Self::Cache,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Cache => Self::Logout,
            Self::Audio => Self::Cache,
            Self::SharedPlayback => Self::Audio,
            Self::Logout => Self::SharedPlayback,
        }
    }

    const fn labels() -> [&'static str; 4] {
        ["Cache", "Audio", "Shared playback", "Logout"]
    }

    const fn index(self) -> usize {
        match self {
            Self::Cache => 0,
            Self::Audio => 1,
            Self::SharedPlayback => 2,
            Self::Logout => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum SharedPlaybackMode {
    #[default]
    None,
    Connect,
    Disconnect,
}

impl From<ConfigSharedPlaybackMode> for SharedPlaybackMode {
    fn from(mode: ConfigSharedPlaybackMode) -> Self {
        match mode {
            ConfigSharedPlaybackMode::None => Self::None,
            ConfigSharedPlaybackMode::Connect => Self::Connect,
            ConfigSharedPlaybackMode::Disconnect => Self::Disconnect,
        }
    }
}

impl SharedPlaybackMode {
    const fn next(self) -> Self {
        match self {
            Self::None => Self::Connect,
            Self::Connect => Self::Disconnect,
            Self::Disconnect => Self::None,
        }
    }

    const fn previous(self) -> Self {
        match self {
            Self::None => Self::Disconnect,
            Self::Connect => Self::None,
            Self::Disconnect => Self::Connect,
        }
    }

    const fn incomplete_warning(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Connect => Some("Connect mode needs a device name, shared playback is off"),
            Self::Disconnect => Some(
                "Disconnect mode needs a server URL, password and device name, shared playback is off",
            ),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::None => "disabled",
            Self::Connect => "connect",
            Self::Disconnect => "disconnect",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PreferencesPane {
    #[default]
    Sidebar,
    Content,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PreferenceFocus {
    #[default]
    CacheDirectory,
    CacheTimeToLive,
    AudioQuality,
    FileBasedStreaming,
    AutoPlay,
    PlayOnlySelectedTrack,
    SharedPlaybackMode,
    ConnectDeviceName,
    DisconnectServerUrl,
    DisconnectPassword,
    DisconnectDeviceName,
    Logout,
}

pub struct PreferencesState {
    exit_sender: ExitSender,
    audio_cache_ttl_sender: mpsc::UnboundedSender<u32>,
    config_path: Option<PathBuf>,
    /// The values last loaded from or written to the config file, the baseline for what changed.
    saved: Config,
    saved_disconnect_password: Option<String>,

    tab: PreferencesTab,
    pane: PreferencesPane,
    field: PreferenceFocus,
    editing: bool,

    cache_path_input: Input,
    cache_ttl_input: Input,
    audio_quality: AudioQuality,
    use_file_based_streaming: bool,
    auto_play: bool,
    play_only_selected_track: bool,

    shared_playback_mode: SharedPlaybackMode,
    connect_device_name: Input,
    disconnect_server_url: Input,
    disconnect_password: Input,
    disconnect_device_name: Input,
}

impl PreferencesState {
    pub fn new(
        exit_sender: ExitSender,
        audio_cache_ttl_sender: mpsc::UnboundedSender<u32>,
        config: Config,
        config_path: Option<PathBuf>,
        disconnect_password: Option<String>,
    ) -> Self {
        let cache_path_value = config.cache_directory.to_string_lossy().to_string();
        let cache_ttl_value = config.cache_ttl_hours.to_string();
        let audio_quality = config.max_audio_quality;
        let use_file_based_streaming = config.use_file_based_streaming;
        let auto_play = config.auto_play;
        let play_only_selected_track = config.play_only_selected_track;

        let shared_playback_mode = SharedPlaybackMode::from(config.shared_playback.mode);
        let device_name_value = config.shared_playback.device_name.clone();

        let disconnect_server_url_value = config
            .shared_playback
            .disconnect_server_url
            .clone()
            .unwrap_or_default();

        let disconnect_password_value = disconnect_password.clone().unwrap_or_default();

        Self {
            exit_sender,
            audio_cache_ttl_sender,
            config_path,
            saved: config,
            saved_disconnect_password: disconnect_password,
            cache_path_input: Input::default().with_value(cache_path_value),
            cache_ttl_input: Input::default().with_value(cache_ttl_value),
            audio_quality,
            use_file_based_streaming,
            auto_play,
            play_only_selected_track,
            shared_playback_mode,
            connect_device_name: Input::default().with_value(device_name_value.clone()),
            disconnect_server_url: Input::default().with_value(disconnect_server_url_value),
            disconnect_password: Input::default().with_value(disconnect_password_value),
            disconnect_device_name: Input::default().with_value(device_name_value),
            tab: PreferencesTab::default(),
            pane: PreferencesPane::default(),
            field: PreferenceFocus::default(),
            editing: false,
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let outer = block(Some("Preferences"));
        let inner = outer.inner(area);
        frame.render_widget(outer, area);

        let [content_area, footer_area] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);

        let (sidebar, width) = sidebar(
            PreferencesTab::labels().to_vec(),
            self.pane == PreferencesPane::Sidebar,
        );

        let [sidebar_area, content_area] =
            Layout::horizontal([Constraint::Length(width), Constraint::Min(1)]).areas(content_area);

        let mut state = ListState::default();
        state.select(Some(self.tab.index()));
        frame.render_stateful_widget(sidebar, sidebar_area, &mut state);

        match self.tab {
            PreferencesTab::Cache => self.render_cache(frame, content_area),
            PreferencesTab::Audio => self.render_audio(frame, content_area),
            PreferencesTab::SharedPlayback => {
                self.render_shared_playback(frame, content_area);
            }
            PreferencesTab::Logout => {
                frame.render_widget(
                    Paragraph::new("Enter to logout").alignment(Alignment::Center),
                    content_area,
                );
            }
        }

        if self.has_unsaved_changes() {
            frame.render_widget(
                Paragraph::new("Ctrl+S to save")
                    .alignment(Alignment::Right)
                    .style(Style::default().add_modifier(Modifier::BOLD)),
                footer_area,
            );
        }
    }

    fn render_cache(&mut self, frame: &mut Frame, area: Rect) {
        let [directory_area, ttl_area, _excess] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(0),
        ])
        .areas(area);

        self.render_cache_directory(frame, directory_area);
        self.render_cache_ttl(frame, ttl_area);
    }

    fn render_audio(&self, frame: &mut Frame, area: Rect) {
        let [
            quality_area,
            file_based_area,
            auto_play_area,
            play_only_area,
            _excess,
        ] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(0),
        ])
        .areas(area);

        self.render_audio_quality(frame, quality_area);
        self.render_file_based_streaming(frame, file_based_area);
        self.render_auto_play(frame, auto_play_area);
        self.render_play_only_selected_track(frame, play_only_area);
    }

    fn render_cache_directory(&mut self, frame: &mut Frame, area: Rect) {
        let focused =
            self.pane == PreferencesPane::Content && self.field == PreferenceFocus::CacheDirectory;

        let style = if focused {
            HIGHLIGHT_TEXT_STYLE
        } else {
            Style::default()
        };

        let paragraph = Paragraph::new(self.cache_path_input.value())
            .style(style)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Cache directory"),
            );

        frame.render_widget(paragraph, area);

        if focused && self.editing {
            let cursor_y = area.y.saturating_add(1);

            if let Ok(cursor_offset) = u16::try_from(self.cache_path_input.visual_cursor())
                && let Some(cursor_x) = area
                    .x
                    .checked_add(1)
                    .and_then(|x| x.checked_add(cursor_offset))
            {
                frame.set_cursor_position(Position::new(cursor_x, cursor_y));
            }
        }
    }

    fn render_cache_ttl(&mut self, frame: &mut Frame, area: Rect) {
        let focused =
            self.pane == PreferencesPane::Content && self.field == PreferenceFocus::CacheTimeToLive;

        let style = if focused {
            HIGHLIGHT_TEXT_STYLE
        } else {
            Style::default()
        };

        let paragraph = Paragraph::new(format!("{} hours", self.cache_ttl_input.value()))
            .style(style)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Cache time to live"),
            );

        frame.render_widget(paragraph, area);

        if focused && self.editing {
            let cursor_y = area.y.saturating_add(1);

            if let Ok(cursor_offset) = u16::try_from(self.cache_path_input.visual_cursor())
                && let Some(cursor_x) = area
                    .x
                    .checked_add(1)
                    .and_then(|x| x.checked_add(cursor_offset))
            {
                frame.set_cursor_position(Position::new(cursor_x, cursor_y));
            }
        }
    }

    fn render_audio_quality(&self, frame: &mut Frame, area: Rect) {
        let focused =
            self.pane == PreferencesPane::Content && self.field == PreferenceFocus::AudioQuality;

        let style = if focused {
            HIGHLIGHT_TEXT_STYLE
        } else {
            Style::default()
        };

        let paragraph = Paragraph::new(format!("< {} >", self.audio_quality.to_label_str()))
            .style(style)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Audio quality"),
            );

        frame.render_widget(paragraph, area);
    }

    fn render_file_based_streaming(&self, frame: &mut Frame, area: Rect) {
        let focused = self.pane == PreferencesPane::Content
            && self.field == PreferenceFocus::FileBasedStreaming;

        let style = if focused {
            HIGHLIGHT_TEXT_STYLE
        } else {
            Style::default()
        };

        let value = if self.use_file_based_streaming {
            "enabled"
        } else {
            "disabled"
        };

        let paragraph = Paragraph::new(format!("[ {value} ]")).style(style).block(
            Block::default()
                .borders(Borders::ALL)
                .title("File based streaming"),
        );

        frame.render_widget(paragraph, area);
    }

    fn render_auto_play(&self, frame: &mut Frame, area: Rect) {
        let focused =
            self.pane == PreferencesPane::Content && self.field == PreferenceFocus::AutoPlay;

        let style = if focused {
            HIGHLIGHT_TEXT_STYLE
        } else {
            Style::default()
        };

        let value = if self.auto_play {
            "enabled"
        } else {
            "disabled"
        };

        let paragraph = Paragraph::new(format!("[ {value} ]")).style(style).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Add similar tracks to empty queue (this session)"),
        );

        frame.render_widget(paragraph, area);
    }

    fn render_play_only_selected_track(&self, frame: &mut Frame, area: Rect) {
        let focused = self.pane == PreferencesPane::Content
            && self.field == PreferenceFocus::PlayOnlySelectedTrack;

        let style = if focused {
            HIGHLIGHT_TEXT_STYLE
        } else {
            Style::default()
        };

        let value = if self.play_only_selected_track {
            "enabled"
        } else {
            "disabled"
        };

        let paragraph = Paragraph::new(format!("[ {value} ]")).style(style).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Play only the selected track (this session)"),
        );

        frame.render_widget(paragraph, area);
    }

    fn render_shared_playback_input(
        &self,
        frame: &mut Frame,
        area: Rect,
        title: &str,
        input: &Input,
        field: PreferenceFocus,
    ) {
        let focused = self.pane == PreferencesPane::Content && self.field == field;

        let mut block = Block::default().borders(Borders::ALL).title(title);

        if Self::shared_playback_field_error(input) && !focused {
            block = block.border_style(Style::default().fg(Color::Red));
        }

        frame.render_widget(
            Paragraph::new(input.value())
                .style(if focused {
                    HIGHLIGHT_TEXT_STYLE
                } else {
                    Style::default()
                })
                .block(block),
            area,
        );

        if focused && self.editing {
            let cursor_y = area.y.saturating_add(1);

            if let Ok(cursor_offset) = u16::try_from(input.visual_cursor())
                && let Some(cursor_x) = area
                    .x
                    .checked_add(1)
                    .and_then(|x| x.checked_add(cursor_offset))
            {
                frame.set_cursor_position(Position::new(cursor_x, cursor_y));
            }
        }
    }

    fn render_shared_playback(&mut self, frame: &mut Frame, area: Rect) {
        let focused = self.pane == PreferencesPane::Content
            && self.field == PreferenceFocus::SharedPlaybackMode;

        let [mode_area, remaining_area] =
            Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(area);

        frame.render_widget(
            Paragraph::new(format!("< {} >", self.shared_playback_mode.label()))
                .style(if focused {
                    HIGHLIGHT_TEXT_STYLE
                } else {
                    Style::default()
                })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title("Shared playback"),
                ),
            mode_area,
        );

        match self.shared_playback_mode {
            SharedPlaybackMode::None => {}

            SharedPlaybackMode::Connect => {
                let [name_area, _] = Layout::vertical([Constraint::Length(3), Constraint::Min(0)])
                    .areas(remaining_area);

                self.render_shared_playback_input(
                    frame,
                    name_area,
                    "Connect name",
                    &self.connect_device_name,
                    PreferenceFocus::ConnectDeviceName,
                );
            }

            SharedPlaybackMode::Disconnect => {
                let [server_url_area, password_area, name_area, _] = Layout::vertical([
                    Constraint::Length(3),
                    Constraint::Length(3),
                    Constraint::Length(3),
                    Constraint::Min(0),
                ])
                .areas(remaining_area);

                self.render_shared_playback_input(
                    frame,
                    server_url_area,
                    "Server URL",
                    &self.disconnect_server_url,
                    PreferenceFocus::DisconnectServerUrl,
                );

                self.render_shared_playback_input(
                    frame,
                    password_area,
                    "Password",
                    &self.disconnect_password,
                    PreferenceFocus::DisconnectPassword,
                );

                self.render_shared_playback_input(
                    frame,
                    name_area,
                    "Device name",
                    &self.disconnect_device_name,
                    PreferenceFocus::DisconnectDeviceName,
                );
            }
        }
    }

    const fn field_is_input(&self) -> bool {
        match self.field {
            PreferenceFocus::CacheDirectory | PreferenceFocus::CacheTimeToLive => true,

            PreferenceFocus::ConnectDeviceName => {
                matches!(self.shared_playback_mode, SharedPlaybackMode::Connect)
            }

            PreferenceFocus::DisconnectServerUrl
            | PreferenceFocus::DisconnectPassword
            | PreferenceFocus::DisconnectDeviceName => {
                matches!(self.shared_playback_mode, SharedPlaybackMode::Disconnect)
            }

            _ => false,
        }
    }

    pub async fn handle_events(
        &mut self,
        event: Event,
        controls: &Controls,
        database: &Database,
        shared_playback_config_sender: &watch::Sender<SharedPlaybackConfig>,
        notifications: &mut NotificationList,
    ) -> Output {
        match event {
            Event::Key(key_event) if key_event.kind == KeyEventKind::Press => {
                if key_event.code == KeyCode::Char('s')
                    && key_event.modifiers.contains(KeyModifiers::CONTROL)
                {
                    self.save_all_settings(
                        controls,
                        database,
                        shared_playback_config_sender,
                        notifications,
                    )
                    .await;

                    return Output::Consumed;
                }

                match self.pane {
                    PreferencesPane::Sidebar => match key_event.code {
                        KeyCode::Up | KeyCode::Char('k') => self.tab = self.tab.previous(),
                        KeyCode::Down | KeyCode::Char('j') => self.tab = self.tab.next(),
                        KeyCode::Enter if self.tab == PreferencesTab::Logout => {
                            if database.set_credentials(None).await.is_ok() {
                                let _ = self.exit_sender.send(true);
                            }
                        }
                        KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                            self.select_first_field();
                            self.pane = PreferencesPane::Content;
                        }
                        _ => return Output::NotConsumed,
                    },

                    PreferencesPane::Content => match key_event.code {
                        KeyCode::Esc => {
                            if self.editing {
                                self.editing = false;
                            } else {
                                self.pane = PreferencesPane::Sidebar;
                            }
                        }
                        KeyCode::Enter if self.field_is_input() => {
                            self.editing = !self.editing;
                        }
                        _ if self.editing => {
                            self.handle_input_event(&event);
                        }

                        KeyCode::Up | KeyCode::Char('k') => self.previous_field(),
                        KeyCode::Down | KeyCode::Char('j') => self.next_field(),
                        KeyCode::Left | KeyCode::Char('h') => self.handle_left(),
                        KeyCode::Right | KeyCode::Char('l') => self.handle_right(),

                        _ => return Output::NotConsumed,
                    },
                }

                Output::Consumed
            }

            _ => Output::NotConsumed,
        }
    }

    fn handle_left(&mut self) {
        match self.field {
            PreferenceFocus::CacheTimeToLive => {
                let hours = self.parse_cache_ttl().saturating_sub(1);
                self.cache_ttl_input = Input::default().with_value(hours.to_string());
            }

            PreferenceFocus::AudioQuality => {
                self.audio_quality = previous_audio_quality(self.audio_quality);
            }

            PreferenceFocus::FileBasedStreaming => {
                self.use_file_based_streaming = !self.use_file_based_streaming;
            }

            PreferenceFocus::AutoPlay => {
                self.auto_play = !self.auto_play;
            }

            PreferenceFocus::PlayOnlySelectedTrack => {
                self.play_only_selected_track = !self.play_only_selected_track;
            }

            PreferenceFocus::SharedPlaybackMode => {
                self.shared_playback_mode = self.shared_playback_mode.previous();
                self.editing = false;
            }

            _ => {}
        }
    }

    fn handle_right(&mut self) {
        match self.field {
            PreferenceFocus::CacheTimeToLive => {
                let hours = self.parse_cache_ttl().saturating_add(1);
                self.cache_ttl_input = Input::default().with_value(hours.to_string());
            }

            PreferenceFocus::AudioQuality => {
                self.audio_quality = next_audio_quality(self.audio_quality);
            }

            PreferenceFocus::FileBasedStreaming => {
                self.use_file_based_streaming = !self.use_file_based_streaming;
            }

            PreferenceFocus::AutoPlay => {
                self.auto_play = !self.auto_play;
            }

            PreferenceFocus::PlayOnlySelectedTrack => {
                self.play_only_selected_track = !self.play_only_selected_track;
            }

            PreferenceFocus::SharedPlaybackMode => {
                self.shared_playback_mode = self.shared_playback_mode.next();
                self.editing = false;
            }

            _ => {}
        }
    }

    const fn select_first_field(&mut self) {
        self.editing = false;

        self.field = match self.tab {
            PreferencesTab::Cache => PreferenceFocus::CacheDirectory,
            PreferencesTab::Audio => PreferenceFocus::AudioQuality,
            PreferencesTab::SharedPlayback => PreferenceFocus::SharedPlaybackMode,
            PreferencesTab::Logout => PreferenceFocus::Logout,
        };
    }

    const fn next_field(&mut self) {
        self.editing = false;

        self.field = match self.tab {
            PreferencesTab::Cache => match self.field {
                PreferenceFocus::CacheDirectory => PreferenceFocus::CacheTimeToLive,
                _ => PreferenceFocus::CacheDirectory,
            },

            PreferencesTab::Audio => match self.field {
                PreferenceFocus::AudioQuality => PreferenceFocus::FileBasedStreaming,
                PreferenceFocus::FileBasedStreaming => PreferenceFocus::AutoPlay,
                PreferenceFocus::AutoPlay => PreferenceFocus::PlayOnlySelectedTrack,
                _ => PreferenceFocus::AudioQuality,
            },

            PreferencesTab::SharedPlayback => match self.shared_playback_mode {
                SharedPlaybackMode::None => PreferenceFocus::SharedPlaybackMode,

                SharedPlaybackMode::Connect => match self.field {
                    PreferenceFocus::SharedPlaybackMode => PreferenceFocus::ConnectDeviceName,
                    _ => PreferenceFocus::SharedPlaybackMode,
                },

                SharedPlaybackMode::Disconnect => match self.field {
                    PreferenceFocus::SharedPlaybackMode => PreferenceFocus::DisconnectServerUrl,
                    PreferenceFocus::DisconnectServerUrl => PreferenceFocus::DisconnectPassword,
                    PreferenceFocus::DisconnectPassword => PreferenceFocus::DisconnectDeviceName,
                    _ => PreferenceFocus::SharedPlaybackMode,
                },
            },

            PreferencesTab::Logout => PreferenceFocus::Logout,
        };
    }

    const fn previous_field(&mut self) {
        self.editing = false;

        self.field = match self.tab {
            PreferencesTab::Cache => match self.field {
                PreferenceFocus::CacheDirectory => PreferenceFocus::CacheTimeToLive,
                _ => PreferenceFocus::CacheDirectory,
            },

            PreferencesTab::Audio => match self.field {
                PreferenceFocus::AudioQuality => PreferenceFocus::PlayOnlySelectedTrack,
                PreferenceFocus::FileBasedStreaming => PreferenceFocus::AudioQuality,
                PreferenceFocus::PlayOnlySelectedTrack => PreferenceFocus::AutoPlay,
                _ => PreferenceFocus::FileBasedStreaming,
            },

            PreferencesTab::SharedPlayback => match self.shared_playback_mode {
                SharedPlaybackMode::None => PreferenceFocus::SharedPlaybackMode,

                SharedPlaybackMode::Connect => match self.field {
                    PreferenceFocus::SharedPlaybackMode => PreferenceFocus::ConnectDeviceName,
                    _ => PreferenceFocus::SharedPlaybackMode,
                },

                SharedPlaybackMode::Disconnect => match self.field {
                    PreferenceFocus::SharedPlaybackMode => PreferenceFocus::DisconnectDeviceName,
                    PreferenceFocus::DisconnectServerUrl => PreferenceFocus::SharedPlaybackMode,
                    PreferenceFocus::DisconnectPassword => PreferenceFocus::DisconnectServerUrl,
                    _ => PreferenceFocus::DisconnectPassword,
                },
            },

            PreferencesTab::Logout => PreferenceFocus::Logout,
        };
    }

    fn handle_input_event(&mut self, event: &Event) -> Output {
        if !self.editing {
            return Output::NotConsumed;
        }

        match self.field {
            PreferenceFocus::CacheDirectory => {
                self.cache_path_input.handle_event(event);
            }

            PreferenceFocus::CacheTimeToLive => {
                let allowed = matches!(
                    &event,
                    Event::Key(key_event)
                        if matches!(
                            key_event.code,
                            KeyCode::Char(c) if c.is_ascii_digit()
                        ) || matches!(
                            key_event.code,
                            KeyCode::Backspace
                                | KeyCode::Delete
                                | KeyCode::Home
                                | KeyCode::End
                                | KeyCode::Left
                                | KeyCode::Right
                        )
                );

                if allowed {
                    self.cache_ttl_input.handle_event(event);
                }
            }

            PreferenceFocus::ConnectDeviceName
                if self.shared_playback_mode == SharedPlaybackMode::Connect =>
            {
                self.connect_device_name.handle_event(event);
            }

            PreferenceFocus::DisconnectServerUrl
                if self.shared_playback_mode == SharedPlaybackMode::Disconnect =>
            {
                self.disconnect_server_url.handle_event(event);
            }

            PreferenceFocus::DisconnectPassword
                if self.shared_playback_mode == SharedPlaybackMode::Disconnect =>
            {
                self.disconnect_password.handle_event(event);
            }

            PreferenceFocus::DisconnectDeviceName
                if self.shared_playback_mode == SharedPlaybackMode::Disconnect =>
            {
                self.disconnect_device_name.handle_event(event);
            }

            _ => return Output::NotConsumed,
        }

        Output::Consumed
    }

    async fn save_all_settings(
        &mut self,
        controls: &Controls,
        database: &Database,
        shared_playback_config_sender: &watch::Sender<SharedPlaybackConfig>,
        notifications: &mut NotificationList,
    ) {
        let edited = self.edited_config();
        let settings = changed_settings(&self.saved, &edited);

        controls.set_audio_cache_directory(edited.cache_directory.clone());
        _ = self.audio_cache_ttl_sender.send(edited.cache_ttl_hours);
        controls.set_audio_max_quality(edited.max_audio_quality);
        controls.set_use_file_based_streaming(edited.use_file_based_streaming);
        controls.set_auto_play(edited.auto_play);
        controls.set_play_only_selected_track(edited.play_only_selected_track);

        let shared_playback_config = self.shared_playback_config();

        if shared_playback_config == SharedPlaybackConfig::None
            && let Some(warning) = self.shared_playback_mode.incomplete_warning()
        {
            notifications.push(Notification::Warning(warning.to_string()));
        }

        _ = shared_playback_config_sender.send(shared_playback_config);

        if let Some(warning) = save_settings(self.config_path.as_deref(), &settings) {
            notifications.push(Notification::Warning(warning));

            // Session-only, so there is nothing to retry for it.
            self.saved.auto_play = edited.auto_play;
            self.saved.play_only_selected_track = edited.play_only_selected_track;
        } else {
            self.saved = edited;
        }

        self.save_disconnect_password(database, notifications).await;
    }

    /// Stores the password in the database, the only preference that is not kept in the config
    /// file, and only when it changed.
    async fn save_disconnect_password(
        &mut self,
        database: &Database,
        notifications: &mut NotificationList,
    ) {
        let password = trimmed_optional_value(&self.disconnect_password);

        if password == self.saved_disconnect_password {
            return;
        }

        match database.set_disconnect_password(password.as_deref()).await {
            Ok(()) => self.saved_disconnect_password = password,
            Err(err) => {
                notifications.push(Notification::Warning(format!(
                    "Unable to save the disconnect password: {err}"
                )));
            }
        }
    }

    fn parse_cache_ttl(&self) -> u32 {
        let value = self.cache_ttl_input.value().trim();

        if value.is_empty() {
            return 0;
        }

        value.parse::<u32>().unwrap_or(self.saved.cache_ttl_hours)
    }

    /// The values as currently entered; the selected shared playback mode is kept even when its
    /// inputs are too incomplete to run.
    fn edited_config(&self) -> Config {
        let cache_directory = self.cache_path_input.value().trim();

        let (mode, device_name) = selected_mode_and_device_name(
            self.shared_playback_mode,
            self.connect_device_name.value(),
            self.disconnect_device_name.value(),
            &self.saved.shared_playback.device_name,
        );

        Config {
            max_audio_quality: self.audio_quality,
            use_file_based_streaming: self.use_file_based_streaming,
            cache_directory: if cache_directory.is_empty() {
                self.saved.cache_directory.clone()
            } else {
                PathBuf::from(cache_directory)
            },
            cache_ttl_hours: self.parse_cache_ttl(),
            auto_play: self.auto_play,
            play_only_selected_track: self.play_only_selected_track,
            shared_playback: SharedPlayback {
                mode,
                device_name,
                disconnect_server_url: trimmed_optional_value(&self.disconnect_server_url),
            },
        }
    }

    fn has_unsaved_changes(&self) -> bool {
        let edited = self.edited_config();

        !changed_settings(&self.saved, &edited).is_empty()
            || edited.auto_play != self.saved.auto_play
            || edited.play_only_selected_track != self.saved.play_only_selected_track
            || trimmed_optional_value(&self.disconnect_password) != self.saved_disconnect_password
    }

    fn shared_playback_config(&self) -> SharedPlaybackConfig {
        match self.shared_playback_mode {
            SharedPlaybackMode::None => SharedPlaybackConfig::None,

            SharedPlaybackMode::Connect => {
                let name = self.connect_device_name.value().trim();

                if name.is_empty() {
                    SharedPlaybackConfig::None
                } else {
                    SharedPlaybackConfig::Connect(name.to_string())
                }
            }

            SharedPlaybackMode::Disconnect => {
                let server_url = self.disconnect_server_url.value().trim();
                let password = self.disconnect_password.value().trim();
                let device_name = self.disconnect_device_name.value().trim();

                if server_url.is_empty() || password.is_empty() || device_name.is_empty() {
                    return SharedPlaybackConfig::None;
                }

                SharedPlaybackConfig::Disconnect(ParsedDisconnect {
                    server_url: server_url.to_string(),
                    password: password.to_string(),
                    device_name: device_name.to_string(),
                })
            }
        }
    }

    fn shared_playback_field_error(value: &Input) -> bool {
        value.value().trim().is_empty()
    }
}

fn trimmed_optional_value(value: &Input) -> Option<String> {
    let value = value.value().trim();

    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// The mode to save and the device name that goes with it; an empty device name input keeps the
/// saved one, and with shared playback off the saved name is left alone.
fn selected_mode_and_device_name(
    mode: SharedPlaybackMode,
    connect_device_name: &str,
    disconnect_device_name: &str,
    saved_device_name: &str,
) -> (ConfigSharedPlaybackMode, String) {
    let entered = match mode {
        SharedPlaybackMode::None => "",
        SharedPlaybackMode::Connect => connect_device_name.trim(),
        SharedPlaybackMode::Disconnect => disconnect_device_name.trim(),
    };

    let device_name = if entered.is_empty() {
        saved_device_name.to_string()
    } else {
        entered.to_string()
    };

    let mode = match mode {
        SharedPlaybackMode::None => ConfigSharedPlaybackMode::None,
        SharedPlaybackMode::Connect => ConfigSharedPlaybackMode::Connect,
        SharedPlaybackMode::Disconnect => ConfigSharedPlaybackMode::Disconnect,
    };

    (mode, device_name)
}

const fn next_audio_quality(current: AudioQuality) -> AudioQuality {
    match current {
        AudioQuality::Mp3 => AudioQuality::CD,
        AudioQuality::CD => AudioQuality::HIFI96,
        AudioQuality::HIFI96 => AudioQuality::HIFI192,
        AudioQuality::HIFI192 => AudioQuality::Mp3,
    }
}

const fn previous_audio_quality(current: AudioQuality) -> AudioQuality {
    match current {
        AudioQuality::Mp3 => AudioQuality::HIFI192,
        AudioQuality::CD => AudioQuality::Mp3,
        AudioQuality::HIFI96 => AudioQuality::CD,
        AudioQuality::HIFI192 => AudioQuality::HIFI96,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(config: Config, password: Option<String>) -> PreferencesState {
        let (exit_sender, _) = tokio::sync::broadcast::channel(1);
        let (ttl_sender, _) = mpsc::unbounded_channel();

        PreferencesState::new(exit_sender, ttl_sender, config, None, password)
    }

    #[test]
    fn incomplete_disconnect_keeps_disconnect_as_the_saved_mode() {
        let (mode, _) =
            selected_mode_and_device_name(SharedPlaybackMode::Disconnect, "", "kitchen", "qobine");

        assert_eq!(mode, ConfigSharedPlaybackMode::Disconnect);
    }

    #[test]
    fn an_empty_device_name_keeps_the_saved_one() {
        let (_, device_name) =
            selected_mode_and_device_name(SharedPlaybackMode::Disconnect, "x", "  ", "qobine");

        assert_eq!(device_name, "qobine");
    }

    #[test]
    fn connect_uses_the_connect_device_name() {
        let (mode, device_name) = selected_mode_and_device_name(
            SharedPlaybackMode::Connect,
            " living room ",
            "kitchen",
            "qobine",
        );

        assert_eq!(mode, ConfigSharedPlaybackMode::Connect);
        assert_eq!(device_name, "living room");
    }

    #[test]
    fn disabled_keeps_the_saved_device_name() {
        let (mode, device_name) = selected_mode_and_device_name(
            SharedPlaybackMode::None,
            "living room",
            "kitchen",
            "qobine",
        );

        assert_eq!(mode, ConfigSharedPlaybackMode::None);
        assert_eq!(device_name, "qobine");
    }

    #[test]
    fn an_incomplete_disconnect_config_is_not_an_unsaved_change() {
        let mut config = Config::default();
        config.shared_playback.mode = ConfigSharedPlaybackMode::Disconnect;

        let state = state_with(config, None);

        assert!(!state.has_unsaved_changes());
    }

    #[test]
    fn toggling_play_only_selected_track_is_unsaved_but_never_a_setting() {
        let mut state = state_with(Config::default(), None);
        state.pane = PreferencesPane::Content;
        state.field = PreferenceFocus::PlayOnlySelectedTrack;

        state.handle_right();

        let edited = state.edited_config();

        assert!(edited.play_only_selected_track);
        assert!(state.has_unsaved_changes());
        assert_eq!(changed_settings(&state.saved, &edited).len(), 0);
    }
}
