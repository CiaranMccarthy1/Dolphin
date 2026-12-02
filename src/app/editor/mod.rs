pub(crate) mod edit;
pub(crate) mod sql;

pub(crate) use crate::storage::Draft;

use std::ops::Range;
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::{App, Command};

pub(crate) enum Run {
    Statement(usize),
    Selection(Range<usize>),
}

impl Run {
    pub(super) fn prepare(self, text: &str) -> (Vec<String>, String) {
        let (statements, source, delimiter) = match self {
            Self::Statement(at) => {
                let Some((statement, delimiter)) = sql::at_cursor(text, at) else {
                    return (Vec::new(), String::new());
                };
                (vec![statement.to_owned()], statement, delimiter)
            }
            Self::Selection(range) => {
                let (statements, delimiter) = sql::selected(text, range.clone());
                (statements, &text[range], delimiter)
            }
        };
        let source = if delimiter == ";" {
            source.to_owned()
        } else {
            format!("DELIMITER {delimiter}\n{source}")
        };
        (statements, source)
    }
}

impl App {
    pub fn new_tab(&mut self, profile: Option<Uuid>) {
        let schema = profile
            .and_then(|id| self.profiles.iter().find(|p| p.id == id))
            .map_or_else(String::new, |p| p.schema.clone());
        let index = (1..)
            .find(|n| {
                !self
                    .editor
                    .tabs
                    .iter()
                    .any(|tab| tab.title == format!("Query {n}"))
            })
            .unwrap_or(1);
        let tab = Draft {
            id: Uuid::new_v4(),
            title: format!("Query {index}"),
            text: String::new(),
            profile,
            schema,
        };
        self.editor.active = Some(tab.id);
        self.editor.tabs.push(tab);
        self.editor_changed();
    }

    pub(super) fn open_draft(
        &mut self,
        title: String,
        text: String,
        profile: Option<Uuid>,
        schema: String,
    ) {
        let id = Uuid::new_v4();
        self.editor.tabs.push(Draft {
            id,
            title,
            text,
            profile,
            schema,
        });
        self.select_tab(id);
    }

    pub fn select_tab(&mut self, id: Uuid) {
        if let Some(tab) = self.editor.tabs.iter().find(|tab| tab.id == id) {
            self.editor.active = Some(id);
            self.selected = tab
                .profile
                .filter(|id| self.sessions.iter().any(|s| s.profile.id == *id));
            self.editor_changed();
        }
    }

    pub fn close_tab(&mut self, id: Uuid) {
        if let Some(at) = self.editor.tabs.iter().position(|tab| tab.id == id) {
            let removed = self.editor.tabs.remove(at);
            self.editor.closed.push(removed);
            if self.editor.active == Some(id) {
                self.editor.active = self
                    .editor
                    .tabs
                    .get(at)
                    .or_else(|| self.editor.tabs.last())
                    .map(|tab| tab.id);
            }
            self.editor_changed();
        }
    }

    pub fn reopen_tab(&mut self) {
        if let Some(tab) = self.editor.closed.pop() {
            let id = tab.id;
            self.editor.tabs.push(tab);
            self.select_tab(id);
        }
    }

    pub fn draft_changed(&mut self, id: Uuid) {
        self.editor_changed();
        self.draft_changes.insert(id, self.editor_revision);
    }

    pub fn editor_changed(&mut self) {
        self.editor_revision += 1;
        self.editor_due = Some(Instant::now() + Duration::from_millis(450));
    }

    pub(super) fn persist_editor(&mut self) {
        if self.editor_due.take().is_some() && self.editor_loaded {
            let _ = self.commands.send(Command::SaveEditor(
                self.editor_revision,
                self.editor.clone(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_replays_only_the_selected_sql_with_its_delimiter() {
        let text = "SELECT 0;\nDELIMITER $$\nCREATE PROCEDURE example() BEGIN SELECT 1; SELECT 2; END$$\nCALL example()$$\nDELIMITER ;\nSELECT 3;";
        let first = text.find("CREATE PROCEDURE").unwrap();
        let second = text.find("CALL").unwrap();
        let (statements, captured) = Run::Statement(first).prepare(text);
        assert_eq!(statements.len(), 1);
        assert!(captured.starts_with("DELIMITER $$"));
        assert_eq!(
            Run::Selection(0..captured.len()).prepare(&captured).0,
            statements
        );

        let (statements, captured) = Run::Selection(first..second).prepare(text);
        assert_eq!(statements.len(), 1);
        assert!(!captured.contains("CALL"));
        assert_eq!(
            Run::Selection(0..captured.len()).prepare(&captured).0,
            statements
        );
    }
}
