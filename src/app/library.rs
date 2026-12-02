use std::sync::Arc;

use uuid::Uuid;

pub(crate) use crate::storage::{HistoryEntry, HistorySnapshot, MAX_HISTORY, Outcome, Snippet};

use super::{App, Command};

pub(crate) enum SnippetChange {
    Save(Snippet),
    Delete(Uuid),
}

impl App {
    pub fn open_history(&mut self, entry: &Arc<HistoryEntry>) {
        if self.editor_loaded
            && let Some(sql) = &entry.sql
        {
            self.open_draft(
                "History query".into(),
                sql.clone(),
                Some(entry.profile),
                entry.schema.clone(),
            );
        }
    }

    pub fn open_snippet(&mut self, snippet: &Snippet) {
        if self.editor_loaded {
            let active = self
                .editor
                .tabs
                .iter()
                .find(|tab| Some(tab.id) == self.editor.active);
            let profile = active.and_then(|tab| tab.profile);
            let schema = active.map_or_else(String::new, |tab| tab.schema.clone());
            self.open_draft(snippet.name.clone(), snippet.sql.clone(), profile, schema);
        }
    }

    pub fn change_snippet(&mut self, change: SnippetChange) {
        if !self.snippet_pending {
            self.snippet_pending = true;
            self.snippet_notice = None;
            self.dispatch(Command::ChangeSnippet(change));
        }
    }
}
