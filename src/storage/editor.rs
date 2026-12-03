use std::fs::{self, File};
use std::io::ErrorKind;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Preferences, Storage, write_atomic};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Draft {
    pub id: Uuid,
    pub title: String,
    pub text: String,
    pub profile: Option<Uuid>,
    pub schema: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Workspace {
    pub tabs: Vec<Draft>,
    pub closed: Vec<Draft>,
    pub active: Option<Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_safe_updates: bool,
    #[serde(default)]
    pub preferences: Preferences,
}

impl Storage {
    pub(crate) fn load_editor(&self) -> Result<Workspace> {
        match File::open(self.editor_directory.join("editor.json")) {
            Ok(file) => {
                let mut workspace: Workspace =
                    serde_json::from_reader(file).context("Could not decode editor.json")?;
                workspace.preferences.normalize();
                Ok(workspace)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Workspace::default()),
            Err(error) => Err(error).context("Could not open editor.json"),
        }
    }

    pub(crate) fn save_editor(&self, workspace: &Workspace) -> Result<()> {
        fs::create_dir_all(&self.editor_directory)
            .context("Could not create the Dolphin state directory")?;
        write_atomic(&self.editor_directory.join("editor.json"), |file| {
            serde_json::to_writer(file, workspace)?;
            Ok(())
        })
        .context("Could not save editor.json")?;
        File::open(&self.editor_directory)?.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn old_workspaces_default_to_safe_updates() {
        let restored: Workspace =
            serde_json::from_str(r#"{"tabs":[],"closed":[],"active":null}"#).unwrap();
        assert!(!restored.skip_safe_updates);
        assert!(restored.preferences == Preferences::default());
    }

    #[test]
    fn workspace_restores_active_and_closed_drafts() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage::open_at(directory.path().to_owned()).unwrap();
        let id = Uuid::new_v4();
        let tab = Draft {
            id,
            title: "Unicode query".into(),
            text: "SELECT '🐬';\n".repeat(75_000),
            profile: Some(Uuid::new_v4()),
            schema: "dolphin".into(),
        };
        let workspace = Workspace {
            tabs: vec![tab.clone()],
            closed: vec![Draft {
                id: Uuid::new_v4(),
                ..tab
            }],
            active: Some(id),
            skip_safe_updates: true,
            preferences: Preferences {
                theme: crate::storage::Theme::Light,
                font: crate::storage::EditorFont::Proportional,
                font_size: 19,
                row_limit: 500,
            },
        };
        storage.save_editor(&workspace).unwrap();
        drop(storage);
        let reopened = Storage::open_at(directory.path().to_owned()).unwrap();
        let restored = reopened.load_editor().unwrap();
        assert_eq!(restored.active, Some(id));
        assert!(restored.skip_safe_updates);
        assert!(restored.preferences == workspace.preferences);
        assert_eq!(restored.tabs[0].text, workspace.tabs[0].text);
        assert_eq!(restored.closed[0].profile, workspace.closed[0].profile);
        assert_eq!(
            fs::metadata(directory.path().join("state/editor.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
