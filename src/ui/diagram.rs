use eframe::egui::{
    self, Align2, Button, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2, pos2, vec2,
};
use uuid::Uuid;

use crate::app::SessionStatus;
use crate::app::browser::{Diagram, Load, Relationship, Table};

use super::Dolphin;

const CARD: Vec2 = vec2(200.0, 40.0);
const PITCH: Vec2 = vec2(300.0, 112.0);

pub(super) struct View {
    profile: Uuid,
    schema: String,
    zoom: f32,
    pan: Vec2,
    fit: bool,
}

impl View {
    pub fn new(profile: Uuid, schema: String) -> Self {
        Self {
            profile,
            schema,
            zoom: 1.0,
            pan: Vec2::ZERO,
            fit: true,
        }
    }
}

impl Dolphin {
    pub(super) fn diagram_panel(&mut self, ui: &mut Ui) {
        let Some(view) = &mut self.diagram else {
            return;
        };
        let profile = view.profile;
        let mut close = false;
        let mut reload = false;
        let mut zoom_step = 1.0;
        let Some(session) = self
            .app
            .sessions
            .iter_mut()
            .find(|session| session.profile.id == profile)
        else {
            self.diagram = None;
            return;
        };

        ui.horizontal_wrapped(|ui| {
            ui.heading(format!("ER diagram · {}", view.schema));
            close = ui.button("Close").clicked();
            reload = ui
                .add_enabled(session.idle(), Button::new("Reload"))
                .clicked();
            if ui.button("Fit").clicked() {
                view.fit = true;
            }
            if ui.button("−").on_hover_text("Zoom out").clicked() {
                zoom_step = 1.0 / 1.2;
            }
            if ui.button("+").on_hover_text("Zoom in").clicked() {
                zoom_step = 1.2;
            }
        });
        if close {
            self.diagram = None;
            return;
        }
        if session.status != SessionStatus::Connected {
            ui.label("The connection is closed.");
            return;
        }

        let browser = &session.browser;
        let diagram = browser
            .diagram
            .as_ref()
            .filter(|(schema, _)| schema == &view.schema);
        let mut inspect = None;
        let request = if reload {
            view.fit = true;
            Some(Load::Catalog)
        } else if browser.loading() {
            ui.spinner();
            None
        } else if let Some(error) = &browser.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
            None
        } else if let Some((_, result)) = diagram {
            match result {
                Ok(diagram) => inspect = view.canvas(ui, diagram, zoom_step),
                Err(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            }
            None
        } else if session.idle() {
            if browser.catalog.is_none() {
                Some(Load::Catalog)
            } else if let Some(request) = browser.diagram_request(&view.schema) {
                Some(request)
            } else {
                ui.label("The schema is no longer in the catalog.");
                None
            }
        } else {
            ui.label("Waiting for the connection.");
            None
        };
        if let Some(table) = inspect {
            self.diagram = None;
            self.app.open_inspector(profile, table, false);
        } else if let Some(request) = request {
            self.app.load_metadata(profile, request);
        }
    }
}

impl View {
    fn canvas(&mut self, ui: &mut Ui, diagram: &Diagram, zoom_step: f32) -> Option<Table> {
        if diagram.tables.is_empty() {
            ui.label("This schema has no visible tables.");
            return None;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} tables · {} foreign keys",
                diagram.tables.len(),
                diagram.relationships.len()
            ));
            ui.weak("Drag to pan · Scroll to zoom");
        });
        if diagram.limited {
            ui.weak("The catalog reached its entry limit. Some tables may be missing.");
        }
        if !diagram.relationships.is_empty() {
            ui.collapsing("Foreign keys", |ui| {
                let row_height = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical().max_height(136.0).show_rows(
                    ui,
                    row_height,
                    diagram.relationships.len(),
                    |ui, range| {
                        for edge in &diagram.relationships[range] {
                            let source = &diagram.tables[edge.from];
                            let target = &diagram.tables[edge.to];
                            let label = format!(
                                "{} · {} → {}.{}",
                                edge.name, source.name, target.schema, target.name
                            );
                            ui.add(egui::Label::new(label).truncate())
                                .on_hover_ui(|ui| key_details(ui, edge));
                        }
                    },
                );
            });
        }
        let size = ui.available_size().max(vec2(1.0, 1.0));
        let (response, painter) = ui.allocate_painter(size, Sense::drag());
        let viewport = response.rect;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(viewport));
        child.set_clip_rect(viewport);
        let width = (diagram.tables.len() as f32).sqrt().ceil() as usize;
        let height = diagram.tables.len().div_ceil(width);
        let bounds = vec2(width as f32 * PITCH.x, height as f32 * PITCH.y);
        if self.fit {
            self.zoom = ((size.x - 24.0) / bounds.x)
                .min((size.y - 24.0) / bounds.y)
                .clamp(0.06, 1.0);
            self.pan = (size - bounds * self.zoom) * 0.5;
            self.fit = false;
        }
        self.pan += response.drag_delta();
        let pointer = ui
            .input(|input| input.pointer.hover_pos())
            .filter(|position| viewport.contains(*position));
        let scroll = pointer.map_or(0.0, |_| ui.input(|input| input.smooth_scroll_delta.y));
        let zoom = (self.zoom * zoom_step * (scroll * 0.002).exp()).clamp(0.06, 2.5);
        let anchor = pointer.unwrap_or(viewport.center()) - viewport.min;
        self.pan = anchor - (anchor - self.pan) * (zoom / self.zoom);
        self.zoom = zoom;
        child.spacing_mut().interact_size = Vec2::ZERO;
        child.spacing_mut().button_padding = vec2(5.0, 2.0) * zoom;
        let position = |index: usize| {
            viewport.min
                + self.pan
                + vec2(
                    (index % width) as f32 * PITCH.x + 35.0,
                    (index / width) as f32 * PITCH.y + 32.0,
                ) * self.zoom
        };
        let canvas_id = response.id;
        let colors = ui.visuals();
        painter.rect_filled(viewport, 4, colors.extreme_bg_color);
        let mut last_source = None;
        let mut lane = 0;
        for (edge_index, edge) in diagram.relationships.iter().enumerate() {
            lane = if last_source == Some(edge.from) {
                lane + 1
            } else {
                0
            };
            last_source = Some(edge.from);
            draw_edge(
                &mut child,
                &painter,
                canvas_id.with(edge_index),
                edge,
                (position(edge.from), position(edge.to)),
                self.zoom,
                lane,
            );
        }

        let mut inspect = None;
        for (index, table) in diagram.tables.iter().enumerate() {
            let rect = Rect::from_min_size(position(index), CARD * self.zoom);
            if !viewport.intersects(rect) {
                continue;
            }
            let label = if table.schema == self.schema {
                table.name.clone()
            } else {
                format!("{}.{}", table.schema, table.name)
            };
            let clicked = child
                .push_id(index, |ui| {
                    ui.put(
                        rect,
                        Button::new(
                            egui::RichText::new(&label).size((14.0 * self.zoom).clamp(1.0, 23.0)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(format!("{}.{}", table.schema, table.name))
                    .clicked()
                })
                .inner;
            if clicked {
                inspect = Some(table.clone());
            }
        }
        inspect
    }
}

fn draw_edge(
    ui: &mut Ui,
    painter: &egui::Painter,
    id: egui::Id,
    edge: &Relationship,
    (source, target): (Pos2, Pos2),
    zoom: f32,
    lane: usize,
) {
    let source = source + vec2(CARD.x * 0.5, CARD.y) * zoom;
    let target = target + vec2(CARD.x * 0.5, 0.0) * zoom;
    let lane = (lane % 7) as f32;
    let channel = source.x + (CARD.x * 0.5 + 13.0 + lane * 5.0) * zoom;
    let outgoing = source.y + (13.0 + lane * 3.0) * zoom;
    let incoming = target.y - (13.0 + lane * 3.0) * zoom;
    let points = vec![
        source,
        pos2(source.x, outgoing),
        pos2(channel, outgoing),
        pos2(channel, incoming),
        pos2(target.x, incoming),
        target,
    ];
    let color = ui.visuals().weak_text_color();
    let stroke = Stroke::new((1.3 * zoom).clamp(0.8, 2.0), color);
    painter.add(Shape::line(points, stroke));
    painter.arrow(
        target - vec2(0.0, 7.0 * zoom),
        vec2(0.0, 7.0 * zoom),
        stroke,
    );
    if zoom >= 0.42 {
        let label = painter.layout_no_wrap(
            edge.name.clone(),
            FontId::proportional((11.0 * zoom).clamp(8.0, 18.0)),
            ui.visuals().text_color(),
        );
        let anchor = pos2(source.x, outgoing);
        let bounds = Align2::LEFT_CENTER.anchor_size(anchor, label.size());
        if ui.clip_rect().intersects(bounds) {
            painter.rect_filled(bounds.expand(2.0), 2, ui.visuals().extreme_bg_color);
            painter.galley(bounds.min, label, color);
            ui.interact(bounds.expand(2.0), id, Sense::hover())
                .on_hover_ui(|ui| key_details(ui, edge));
        }
    }
}

fn key_details(ui: &mut Ui, edge: &Relationship) {
    ui.strong(&edge.name);
    for (column, reference) in &edge.pairs {
        let reference = if reference.is_empty() {
            "primary key"
        } else {
            reference
        };
        ui.label(format!("{column} → {reference}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_table_opens_the_corresponding_inspector_target() {
        let context = egui::Context::default();
        let table = Table {
            schema: "main".into(),
            name: "er_parent".into(),
        };
        let diagram = Diagram {
            schema: "main".into(),
            tables: vec![table.clone()],
            relationships: vec![Relationship {
                from: 0,
                to: 0,
                name: "parent_fk".into(),
                pairs: vec![("parent".into(), "id".into())],
            }],
            limited: false,
        };
        let mut view = View::new(Uuid::nil(), "main".into());
        let mut chosen = None;
        let mut frame = |events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default()
                        .show(ui, |ui| chosen = view.canvas(ui, &diagram, 1.0));
                },
            );
            output.textures_delta.clear();
            output
        };
        let output = frame(Vec::new());
        let position = output
            .shapes
            .iter()
            .find_map(|clipped| {
                if let Shape::Text(text) = &clipped.shape
                    && text.galley.text() == table.name
                {
                    return Some(text.pos + text.galley.size() * 0.5);
                }
                None
            })
            .expect("The table label should be drawn");
        for pressed in [true, false] {
            frame(vec![
                egui::Event::PointerMoved(position),
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        assert_eq!(chosen, Some(table));
    }
}
