//! Native egui views.

mod connections;

use eframe::egui;
use tokio::runtime::Handle;

use crate::app::{Activity, App, Profile};

use connections::{Dialog, show_notice};

pub struct Dolphin {
    app: App,
    dialog: Option<Dialog>,
}

impl Dolphin {
    pub fn new(cc: &eframe::CreationContext<'_>, runtime: &Handle) -> Self {
        Self {
            app: App::new(cc.egui_ctx.clone(), runtime),
            dialog: None,
        }
    }
}

impl eframe::App for Dolphin {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.app.update() {
            self.dialog = None;
        }

        egui::Panel::bottom("status_bar").show(ui, |ui| {
            ui.label("Disconnected");
        });
        egui::Panel::left("connections")
            .default_size(220.0)
            .min_size(154.0)
            .show(ui, |ui| {
                ui.heading("Connections");
                if ui
                    .add_enabled(self.app.ready, egui::Button::new("New connection"))
                    .clicked()
                {
                    self.app.notice = None;
                    self.dialog = Some(Dialog::edit("New connection", Profile::default()));
                }
            });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Saved connections");
            if matches!(self.app.activity, Some(Activity::Loading)) {
                ui.spinner();
            } else if self.app.ready && self.app.profiles.is_empty() {
                ui.label("No saved connections");
            }
            if self.dialog.is_none() {
                show_notice(ui, self.app.notice.as_ref());
            }

            if let Some(dialog) = connections::list(ui, &self.app.profiles) {
                self.app.notice = None;
                self.dialog = Some(dialog);
            }
        });

        if let Some(dialog) = &mut self.dialog
            && dialog.show(ui.ctx(), &mut self.app)
        {
            self.dialog = None;
            self.app.notice = None;
        }
    }
}
