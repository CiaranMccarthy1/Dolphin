//! Native egui views.

mod browser;
mod connections;
mod diagram;
mod editor;
mod edits;
mod inspector;
mod library;
mod results;
mod session;
mod settings;
mod status;

use std::time::{Duration, Instant};

use eframe::egui;
use tokio::runtime::Handle;

use crate::app::{Activity, App, Command, PasswordStore, Profile, SessionStatus};

use connections::{Action, Dialog, show_notice};

pub struct Dolphin {
    app: App,
    dialog: Option<Dialog>,
    frames: FrameTimes,
    grid_times: FrameTimes,
    grid_frame: results::GridFrame,
    grid_scroll: Option<(usize, Instant)>,
    browser: browser::BrowserView,
    diagram: Option<diagram::View>,
    editor_view: editor::EditorView,
    ddl_layout: editor::layout::Layout,
    edit_dialog: Option<edits::Dialog>,
    library_view: library::LibraryView,
    settings: settings::SettingsView,
    welcome: bool,
}

impl Dolphin {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        runtime: &Handle,
        done: tokio::sync::oneshot::Sender<()>,
    ) -> Self {
        Self {
            app: App::new(cc.egui_ctx.clone(), runtime, done),
            dialog: None,
            frames: FrameTimes::default(),
            grid_times: FrameTimes::default(),
            grid_frame: results::GridFrame::default(),
            grid_scroll: None,
            browser: browser::BrowserView::default(),
            diagram: None,
            editor_view: editor::EditorView::default(),
            ddl_layout: editor::layout::Layout::default(),
            edit_dialog: None,
            library_view: library::LibraryView::default(),
            settings: settings::SettingsView::default(),
            welcome: false,
        }
    }

    fn connect(&mut self, profile: Profile) {
        self.open_workspace(profile.id);
        self.connect_profile(profile);
    }

    fn connect_profile(&mut self, profile: Profile) {
        if let Some(session) = self
            .app
            .sessions
            .iter()
            .find(|session| session.profile.id == profile.id)
            && !matches!(session.status, SessionStatus::Lost(_))
        {
            self.app.selected = Some(profile.id);
        } else if profile.engine != crate::storage::Engine::Sqlite
            && profile
                .credential
                .is_some_and(|credential| credential.store == PasswordStore::EncryptedFile)
        {
            self.dialog = Some(Dialog::Unlock(profile, Default::default()));
        } else {
            self.app.open(profile, Default::default());
        }
    }
}

impl eframe::App for Dolphin {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let frame_start =
            tracing::enabled!(target: "dolphin::frames", tracing::Level::DEBUG).then(Instant::now);
        let grid_start = tracing::enabled!(target: "dolphin::grid_frames", tracing::Level::DEBUG)
            .then(Instant::now);
        self.grid_frame = results::GridFrame::default();
        if self.app.update(ui.ctx()) {
            self.dialog = None;
        }

        self.settings
            .apply_style(ui.ctx(), self.app.editor.preferences);
        if self.app.editor_loaded
            && self.dialog.is_none()
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::Comma))
        {
            self.settings.open = !self.settings.open;
        }
        egui::Panel::bottom("status_bar").show(ui, |ui| status::bar(ui, &self.app));
        egui::Panel::left("connections")
            .default_size(240.0)
            .min_size(220.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Connections");
                    if ui
                        .add_enabled(self.app.editor_loaded, egui::Button::new("Settings"))
                        .clicked()
                    {
                        self.settings.open = true;
                    }
                });
                if ui
                    .selectable_label(
                        self.welcome || self.app.editor.active.is_none(),
                        "Saved connections",
                    )
                    .clicked()
                {
                    self.diagram = None;
                    self.welcome = true;
                    self.app.selected = None;
                }
                if ui
                    .add_enabled(self.app.ready, egui::Button::new("New connection"))
                    .clicked()
                {
                    self.app.notice = None;
                    self.dialog = Some(Dialog::edit("New connection", Profile::default()));
                }
                if ui.button("SQL editor").clicked() {
                    self.diagram = None;
                    self.welcome = false;
                    self.app.active_inspector = None;
                    if let Some(id) = self.app.editor.active {
                        self.app.select_tab(id);
                    }
                }
                if ui.button("Query history").clicked() {
                    self.library_view.open(library::Page::History);
                }
                if ui.button("Saved snippets").clicked() {
                    self.library_view.open(library::Page::Snippets);
                }
                if !self.app.sessions.is_empty() {
                    ui.separator();
                }
                let selected = self.app.selected;
                let count = self.app.sessions.len();
                let mut load = None;
                let mut open = None;
                for (index, session) in self.app.sessions.iter_mut().enumerate() {
                    let id = session.profile.id;
                    if session::sidebar(ui, session, selected == Some(id)) {
                        open = Some(id);
                    }
                    if selected == Some(id) {
                        let row_height = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
                        let reserve = (count - index - 1) as f32 * row_height;
                        if let Some(request) = self.browser.show(ui, session, reserve) {
                            load = Some((id, request));
                        }
                    }
                }
                if let Some(id) = open {
                    self.open_workspace(id);
                }
                if let Some((id, request)) = load {
                    match request {
                        browser::Action::Load(request) => self.app.load_metadata(id, request),
                        browser::Action::Diagram(schema) => {
                            self.welcome = false;
                            self.app.active_inspector = None;
                            self.diagram = Some(diagram::View::new(id, schema));
                        }
                        browser::Action::Inspect(table, rows) => {
                            self.diagram = None;
                            self.welcome = false;
                            self.app.open_inspector(id, table, rows);
                        }
                    }
                }
            });
        egui::CentralPanel::default().show(ui, |ui| {
            if self.dialog.is_none() {
                show_notice(ui, self.app.notice.as_ref());
            }
            if self.diagram.is_some() {
                self.diagram_panel(ui);
                return;
            }
            if !self.welcome {
                self.inspector_tabs(ui);
                if let Some(id) = self.app.active_inspector {
                    self.inspector_panel(ui, id);
                    return;
                }
                self.editor_panel(ui, frame);
                if self.app.editor.active.is_some() {
                    return;
                }
            }

            ui.heading("Saved connections");
            if matches!(self.app.activity, Some(Activity::Loading)) {
                ui.spinner();
            } else if self.app.ready && self.app.profiles.is_empty() {
                ui.label("No saved connections");
            }
            if let Some(action) = connections::list(ui, &self.app.profiles) {
                self.app.notice = None;
                match action {
                    Action::Manage(dialog) => self.dialog = Some(dialog),
                    Action::Connect(profile) => self.connect(profile),
                }
            }
        });

        if let Some(dialog) = &mut self.dialog
            && dialog.show(ui.ctx(), &mut self.app)
        {
            self.dialog = None;
            self.app.notice = None;
        }

        if self.library_view.show(ui.ctx(), &mut self.app) {
            self.welcome = false;
            self.app.active_inspector = None;
        }

        self.settings.show(ui.ctx(), &mut self.app);
        self.query_review(ui.ctx());

        let running = self
            .app
            .sessions
            .iter()
            .any(|session| session.started.is_some());
        if let Some(started) = frame_start {
            if running {
                ui.ctx().request_repaint();
            }
            self.frames.record(started, running, None, &mut self.app);
        }
        if let Some(started) = grid_start {
            if self.grid_frame.scrolled && self.grid_frame.rows > 0 {
                self.grid_scroll = Some((self.grid_frame.rows, started));
            }
            if let Some((rows, last)) = self.grid_scroll {
                let active = rows == self.grid_frame.rows
                    && started.duration_since(last) < Duration::from_millis(250);
                if active {
                    ui.ctx().request_repaint();
                } else {
                    self.grid_scroll = None;
                }
                self.grid_times
                    .record(started, active, Some(rows), &mut self.app);
            }
        }
    }
}

fn connection_tag(ui: &mut egui::Ui, profile: &Profile) {
    let [red, green, blue] = profile.color;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(
        rect.center(),
        3.5,
        egui::Color32::from_rgb(red, green, blue),
    );
    response.on_hover_text(&profile.name);
}

#[derive(Default)]
struct FrameTimes {
    last: Option<Instant>,
    frames: u64,
    total: Duration,
    max: Duration,
    ui_max: Duration,
}

impl FrameTimes {
    fn record(&mut self, start: Instant, running: bool, grid_rows: Option<usize>, app: &mut App) {
        if running {
            if let Some(last) = self.last.replace(start) {
                let delta = start - last;
                self.frames += 1;
                self.total += delta;
                self.max = self.max.max(delta);
                self.ui_max = self.ui_max.max(start.elapsed());
            }
        } else if self.last.is_some() {
            let frames = std::mem::take(self);
            if frames.frames != 0 {
                app.dispatch(Command::FrameTimes {
                    grid_rows,
                    frames: frames.frames,
                    mean_ms: frames.total.as_secs_f64() * 1_000.0 / frames.frames as f64,
                    max_ms: frames.max.as_secs_f64() * 1_000.0,
                    ui_max_ms: frames.ui_max.as_secs_f64() * 1_000.0,
                });
            }
        }
    }
}
