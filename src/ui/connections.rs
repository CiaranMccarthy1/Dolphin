use std::time::Duration;

use eframe::egui;
use zeroize::Zeroizing;

use crate::app::{Activity, App, Command, Notice, PasswordInput, PasswordStore, Profile, SslMode};

use crate::storage::{Engine, SshTunnel};

pub(super) enum Dialog {
    Edit {
        title: &'static str,
        profile: Profile,
        input: PasswordInput,
    },
    Delete(Profile),
    Unlock(Profile, Zeroizing<String>),
}

pub(super) enum Action {
    Manage(Dialog),
    Connect(Profile),
}

impl Dialog {
    pub fn edit(title: &'static str, profile: Profile) -> Self {
        let store = profile
            .credential
            .map(|credential| credential.store)
            .unwrap_or_default();
        Self::Edit {
            title,
            profile,
            input: PasswordInput {
                store,
                ..PasswordInput::default()
            },
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let busy = app.activity.is_some();
        let response = egui::Modal::new(egui::Id::unique("connection_dialog")).show(ctx, |ui| {
            ui.set_width(380.0);
            let mut close = false;
            match self {
                Self::Edit {
                    title,
                    profile,
                    input,
                } => {
                    ui.heading(*title);
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical()
                        .max_height((ctx.content_rect().height() - 150.0).max(80.0))
                        .show(ui, |ui| {
                            ui.add_enabled_ui(!busy, |ui| fields(ui, profile, input));
                        });
                    status(ui, app);
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("Save").clicked() {
                                app.dispatch(Command::Save(profile.clone(), input.clone()));
                            }
                            if ui.button("Test connection").clicked() {
                                app.test(profile.clone(), input.clone());
                            }
                            close = ui.button("Cancel").clicked();
                        });
                    });
                }
                Self::Delete(profile) => {
                    ui.heading("Delete connection?");
                    ui.label(format!("Remove {} from saved connections?", profile.name));
                    status(ui, app);
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("Delete").clicked() {
                                app.dispatch(Command::Delete(profile.id));
                            }
                            close = ui.button("Cancel").clicked();
                        });
                    });
                }
                Self::Unlock(profile, passphrase) => {
                    ui.heading(format!("Unlock {}", profile.name));
                    ui.add(
                        egui::TextEdit::singleline(&mut **passphrase)
                            .password(true)
                            .hint_text("File passphrase"),
                    );
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!passphrase.is_empty(), egui::Button::new("Connect"))
                            .clicked()
                        {
                            app.open(profile.clone(), std::mem::take(passphrase));
                            close = true;
                        }
                        close |= ui.button("Cancel").clicked();
                    });
                }
            }
            close
        });
        !busy && (response.inner || response.should_close())
    }
}

pub(super) fn list(ui: &mut egui::Ui, profiles: &[Profile]) -> Option<Action> {
    egui::ScrollArea::vertical()
        .show(ui, |ui| {
            let mut dialog = None;
            for profile in profiles {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.colored_label(
                        egui::Color32::from_rgb(
                            profile.color[0],
                            profile.color[1],
                            profile.color[2],
                        ),
                        "●",
                    );
                    if ui
                        .add(
                            egui::Label::new(egui::RichText::new(&profile.name).strong())
                                .sense(egui::Sense::click()),
                        )
                        .on_hover_text("Double-click to connect")
                        .double_clicked()
                    {
                        dialog = Some(Action::Connect(profile.clone()));
                    }
                });
                ui.label(match profile.engine {
                    Engine::Sqlite => format!("SQLite · {}", profile.database),
                    engine => format!(
                        "{} · {}@{}:{}",
                        engine.label(),
                        profile.user,
                        profile.host,
                        profile.port
                    ),
                });
                ui.horizontal(|ui| {
                    if ui.button("Connect").clicked() {
                        dialog = Some(Action::Connect(profile.clone()));
                    }
                    if ui.button("Edit").clicked() {
                        dialog = Some(Action::Manage(Dialog::edit(
                            "Edit connection",
                            profile.clone(),
                        )));
                    }
                    if ui.button("Duplicate").clicked() {
                        dialog = Some(Action::Manage(Dialog::edit(
                            "Duplicate connection",
                            profile.duplicate(),
                        )));
                    }
                    if ui.button("Delete").clicked() {
                        dialog = Some(Action::Manage(Dialog::Delete(profile.clone())));
                    }
                });
            }
            dialog
        })
        .inner
}

fn fields(ui: &mut egui::Ui, profile: &mut Profile, input: &mut PasswordInput) {
    egui::Grid::new("connection_fields")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut profile.name);
            ui.end_row();

            ui.label("Engine");
            let previous = profile.engine;
            egui::ComboBox::from_id_salt("engine")
                .selected_text(profile.engine.label())
                .show_ui(ui, |ui| {
                    for engine in Engine::ALL {
                        ui.selectable_value(&mut profile.engine, engine, engine.label());
                    }
                });
            ui.end_row();

            if profile.engine != previous {
                profile.port = if profile.engine == Engine::PostgreSql {
                    5432
                } else {
                    3306
                };
                profile.database.clear();
                profile.schema.clear();
                profile.ssl_mode = SslMode::Preferred;
                if profile.engine == Engine::Sqlite {
                    profile.ssh = None;
                }
            }

            if profile.engine == Engine::Sqlite {
                ui.label("Database file");
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut profile.database);
                    if ui.button("Browse…").clicked()
                        && let Some(path) = rfd::FileDialog::new().pick_file()
                        && let Some(path) = path.to_str()
                    {
                        profile.database = path.to_owned();
                    }
                });
                ui.end_row();
            } else {
                ui.label("Host");
                ui.text_edit_singleline(&mut profile.host);
                ui.end_row();

                ui.label("Port");
                ui.add(egui::DragValue::new(&mut profile.port).range(1..=u16::MAX));
                ui.end_row();

                ui.label("User");
                ui.text_edit_singleline(&mut profile.user);
                ui.end_row();

                if profile.engine == Engine::PostgreSql {
                    ui.label("Database");
                    ui.text_edit_singleline(&mut profile.database);
                    ui.end_row();
                }

                ui.label("Default schema");
                ui.text_edit_singleline(&mut profile.schema);
                ui.end_row();

                ui.label("SSL mode");
                egui::ComboBox::from_id_salt("ssl_mode")
                    .selected_text(profile.ssl_mode.as_str())
                    .show_ui(ui, |ui| {
                        for mode in SslMode::ALL {
                            if profile.engine == Engine::MySql
                                || !matches!(mode, SslMode::Required | SslMode::VerifyCa)
                            {
                                ui.selectable_value(&mut profile.ssl_mode, mode, mode.as_str());
                            }
                        }
                    });
                ui.end_row();
                ui.label("SSH tunnel");
                let mut enabled = profile.ssh.is_some();
                if ui
                    .checkbox(&mut enabled, "Connect through a jump host")
                    .changed()
                {
                    profile.ssh = enabled.then(SshTunnel::default);
                }
                ui.end_row();

                if let Some(ssh) = &mut profile.ssh {
                    ui.label("SSH host");
                    ui.text_edit_singleline(&mut ssh.host);
                    ui.end_row();

                    ui.label("SSH port");
                    ui.add(egui::DragValue::new(&mut ssh.port).range(1..=u16::MAX));
                    ui.end_row();

                    ui.label("SSH user");
                    ui.text_edit_singleline(&mut ssh.user);
                    ui.end_row();

                    ui.label("SSH identity file");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut ssh.identity_file)
                                .hint_text("Agent or default keys"),
                        );
                        if ui.button("Browse…").clicked()
                            && let Some(path) = rfd::FileDialog::new().pick_file()
                            && let Some(path) = path.to_str()
                        {
                            ssh.identity_file = path.to_owned();
                        }
                    });
                    ui.end_row();
                }
            }

            ui.label("Timeout (seconds)");
            ui.add(egui::DragValue::new(&mut profile.timeout_seconds).range(1..=u32::MAX));
            ui.end_row();

            ui.label("Color tag");
            ui.horizontal(|ui| {
                ui.color_edit_button_srgb(&mut profile.color);
                if ui.small_button("Production red").clicked() {
                    profile.color = [222, 69, 72];
                }
            });
            ui.end_row();

            if profile.engine == Engine::Sqlite {
                return;
            }

            let saved = profile.credential.map(|credential| credential.store);
            ui.label("Password");
            ui.add(
                egui::TextEdit::singleline(&mut *input.password)
                    .password(true)
                    .hint_text(if saved.is_some() && !input.clear {
                        "Keep saved password"
                    } else {
                        "Optional"
                    }),
            );
            ui.end_row();

            let store = if input.password.is_empty() {
                if saved.is_some() {
                    ui.label("");
                    ui.checkbox(&mut input.clear, "Forget saved password");
                    ui.end_row();
                }
                saved.filter(|_| !input.clear)
            } else {
                ui.label("Password storage");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut input.store, PasswordStore::Keyring, "Secret Service");
                    ui.radio_value(
                        &mut input.store,
                        PasswordStore::EncryptedFile,
                        "Encrypted file",
                    );
                });
                ui.end_row();
                Some(input.store)
            };

            if store == Some(PasswordStore::EncryptedFile) {
                ui.label("File passphrase");
                ui.add(egui::TextEdit::singleline(&mut *input.passphrase).password(true));
                ui.end_row();
                if !input.password.is_empty() {
                    ui.label("Confirm passphrase");
                    ui.add(egui::TextEdit::singleline(&mut *input.confirmation).password(true));
                    ui.end_row();
                }
            }
        });
}

fn status(ui: &mut egui::Ui, app: &mut App) {
    match app.activity {
        Some(Activity::Testing(started)) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Testing connection ({:.1} s)",
                    started.elapsed().as_secs_f32()
                ));
                if ui.button("Cancel test").clicked() {
                    app.cancel_test();
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        Some(Activity::Saving) => {
            ui.label("Saving connection…");
        }
        Some(Activity::Deleting) => {
            ui.label("Deleting connection…");
        }
        _ => show_notice(ui, app.notice.as_ref()),
    }
}

pub(super) fn show_notice(ui: &mut egui::Ui, notice: Option<&Notice>) {
    if let Some(notice) = notice {
        let color = if notice.error {
            ui.visuals().error_fg_color
        } else {
            ui.visuals().text_color()
        };
        ui.colored_label(color, &notice.text);
    }
}
