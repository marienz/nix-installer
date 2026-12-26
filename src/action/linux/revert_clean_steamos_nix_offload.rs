use std::path::Path;

use tracing::{Span, span};

use crate::action::{ActionError, ActionErrorKind, ActionTag};

use crate::action::{Action, ActionDescription, StatefulAction};
use crate::util::OnMissing;

const OFFLOAD_PATH: &str = "/home/.steamos/offload/nix";

/**
Clean out the `/home/.steamos/offload/nix`

In SteamOS build ID 20230522.1000 (and, presumably, later) a `/home/.steamos/offload/nix` directory
exists by default and needs to be cleaned out on uninstall, otherwise uninstall won't work.
*/
#[derive(Debug, serde::Deserialize, serde::Serialize, Clone)]
pub struct RevertCleanSteamosNixOffload;

impl RevertCleanSteamosNixOffload {
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn plan() -> Result<StatefulAction<Self>, ActionError> {
        Ok(Self::plan_for_path(Path::new(OFFLOAD_PATH)))
    }

    fn plan_for_path(path: &Path) -> StatefulAction<Self> {
        if path.exists() {
            StatefulAction::uncompleted(RevertCleanSteamosNixOffload)
        } else {
            StatefulAction::skipped(RevertCleanSteamosNixOffload)
        }
    }
}

#[typetag::serde(name = "revert_clean_steamos_nix_offload")]
impl Action for RevertCleanSteamosNixOffload {
    fn action_tag() -> ActionTag {
        ActionTag("revert_clean_steamos_nix_offload")
    }
    fn tracing_synopsis(&self) -> String {
        format!("Clean the `{OFFLOAD_PATH}` directory")
    }

    fn tracing_span(&self) -> Span {
        span!(tracing::Level::DEBUG, "revert_clean_steamos_nix_offload",)
    }

    fn execute_description(&self) -> Vec<ActionDescription> {
        vec![]
    }

    #[tracing::instrument(level = "debug", skip_all)]
    fn execute(&mut self) -> Result<(), ActionError> {
        // noop

        Ok(())
    }

    fn revert_description(&self) -> Vec<ActionDescription> {
        vec![ActionDescription::new(
            self.tracing_synopsis(),
            vec![format!(
                "On more recent versions of SteamOS, the `{OFFLOAD_PATH}` folder contains the Nix store, and needs to be cleaned on uninstall."
            )],
        )]
    }

    #[tracing::instrument(level = "debug", skip_all)]
    fn revert(&mut self) -> Result<(), ActionError> {
        let paths = glob::glob(OFFLOAD_PATH).map_err(Self::error)?;

        for path in paths {
            let path = path.map_err(Self::error)?;
            crate::util::remove_dir_all(&path, OnMissing::Error)
                .map_err(|e| Self::error(ActionErrorKind::Remove(path, e)))?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::action::ActionState;

    #[test]
    fn skips_when_offload_path_does_not_exist() -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let missing_path = temp_dir.path().join("offload/nix");

        let mut action = RevertCleanSteamosNixOffload::plan_for_path(&missing_path);

        assert_eq!(action.state, ActionState::Skipped);
        assert!(action.describe_execute().is_empty());
        assert!(action.describe_revert().is_empty());

        action.try_execute()?;

        assert_eq!(action.state, ActionState::Skipped);
        assert!(action.describe_revert().is_empty());

        Ok(())
    }

    #[test]
    fn uncompleted_until_execute_when_offload_path_exists() -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let existing_path = temp_dir.path().join("nix");
        std::fs::create_dir(&existing_path)?;

        let mut action = RevertCleanSteamosNixOffload::plan_for_path(&existing_path);

        assert_eq!(action.state, ActionState::Uncompleted);
        assert!(action.describe_execute().is_empty());
        assert!(action.describe_revert().is_empty());

        action.try_execute()?;

        assert_eq!(action.state, ActionState::Completed);
        assert!(!action.describe_revert().is_empty());

        Ok(())
    }
}
