//! Native egui views.

use eframe::egui;

use crate::app;

pub struct Dolphin;

impl eframe::App for Dolphin {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::bottom("status_bar").show(ui, |ui| {
            ui.label(app::STATUS);
        });
        egui::Panel::left("connections")
            .default_size(220.0)
            .show(ui, |ui| {
                ui.heading("Connections");
                ui.label("No saved connections");
            });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("SQL Workspace");
            ui.label("No open queries");
        });
    }
}
