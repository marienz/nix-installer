use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nix::unistd::{Group, User, chown};

use std::process::Command;
use target_lexicon::OperatingSystem;
use tracing::{Span, span};

use crate::action::{Action, ActionDescription, ActionErrorKind, ActionState};
use crate::action::{ActionError, StatefulAction};
use crate::execute_command;
use crate::util::OnMissing;

/** Create a directory at the given location, optionally with an owning user, group, and mode.

If `force_prune_on_revert` is set, the folder will always be deleted on
[`revert`](CreateDirectory::revert).
*/
#[derive(Debug, serde::Deserialize, serde::Serialize, Clone)]
#[serde(tag = "action_name", rename = "create_directory")]
pub struct CreateDirectory {
    pub(crate) path: PathBuf,
    pub(crate) user: Option<String>,
    pub(crate) group: Option<String>,
    pub(crate) mode: Option<u32>,
    pub(crate) is_mountpoint: bool,
    pub(crate) force_prune_on_revert: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) existed_before_install: bool,
}

impl CreateDirectory {
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn plan(
        path: impl AsRef<Path>,
        user: impl Into<Option<String>>,
        group: impl Into<Option<String>>,
        mode: impl Into<Option<u32>>,
        force_prune_on_revert: bool,
    ) -> Result<StatefulAction<Self>, ActionError> {
        let path = path.as_ref().to_path_buf();
        let user = user.into();
        let group = group.into();
        let mode = mode.into();
        let mut is_mountpoint = false;
        let existed_before_install = path.exists();

        let action_state = if existed_before_install {
            let metadata = std::fs::metadata(&path)
                .map_err(|e| ActionErrorKind::GettingMetadata(path.clone(), e))
                .map_err(Self::error)?;
            if !metadata.is_dir() {
                return Err(Self::error(ActionErrorKind::PathWasNotDirectory(
                    path.to_owned(),
                )));
            }

            // Does it have the right user/group?
            if let Some(user) = &user {
                // If the file exists, the user must also exist to be correct.
                let expected_uid = User::from_name(user.as_str())
                    .map_err(|e| ActionErrorKind::GettingUserId(user.clone(), e))
                    .map_err(Self::error)?
                    .ok_or_else(|| ActionErrorKind::NoUser(user.clone()))
                    .map_err(Self::error)?
                    .uid;
                let found_uid = metadata.uid();
                if found_uid != expected_uid.as_raw() {
                    return Err(Self::error(ActionErrorKind::PathUserMismatch(
                        path.clone(),
                        found_uid,
                        expected_uid.as_raw(),
                    )));
                }
            }
            if let Some(group) = &group {
                // If the file exists, the group must also exist to be correct.
                let expected_gid = Group::from_name(group.as_str())
                    .map_err(|e| ActionErrorKind::GettingGroupId(group.clone(), e))
                    .map_err(Self::error)?
                    .ok_or_else(|| ActionErrorKind::NoUser(group.clone()))
                    .map_err(Self::error)?
                    .gid;
                let found_gid = metadata.gid();
                if found_gid != expected_gid.as_raw() {
                    return Err(Self::error(ActionErrorKind::PathGroupMismatch(
                        path.clone(),
                        found_gid,
                        expected_gid.as_raw(),
                    )));
                }
            }

            // Is it a mountpoint?
            is_mountpoint = path_is_mountpoint(&path).map_err(Self::error)?;
            if force_prune_on_revert {
                tracing::debug!(
                    is_mountpoint,
                    "Directory `{}` already exists; deferring completion until execute so revert only prunes if install reaches this step",
                    path.display(),
                );
                ActionState::Uncompleted
            } else {
                tracing::debug!(
                    is_mountpoint,
                    "Creating directory `{}` already complete, skipping",
                    path.display(),
                );
                ActionState::Skipped
            }
        } else {
            ActionState::Uncompleted
        };

        Ok(StatefulAction {
            action: Self {
                path: path.to_path_buf(),
                user,
                group,
                mode,
                is_mountpoint,
                force_prune_on_revert,
                existed_before_install,
            },
            state: action_state,
        })
    }
}

#[typetag::serde(name = "create_directory")]
impl Action for CreateDirectory {
    fn action_tag() -> crate::action::ActionTag {
        crate::action::ActionTag("create_directory")
    }
    fn tracing_synopsis(&self) -> String {
        format!("Create directory `{}`", self.path.display())
    }

    fn tracing_span(&self) -> Span {
        span!(
            tracing::Level::DEBUG,
            "create_directory",
            path = tracing::field::display(self.path.display()),
            user = self.user,
            group = self.group,
            mode = self
                .mode
                .map(|v| tracing::field::display(format!("{:#o}", v))),
        )
    }

    fn execute_description(&self) -> Vec<ActionDescription> {
        if self.existed_before_install {
            vec![]
        } else {
            vec![ActionDescription::new(self.tracing_synopsis(), vec![])]
        }
    }

    #[tracing::instrument(level = "debug", skip_all)]
    fn execute(&mut self) -> Result<(), ActionError> {
        let Self {
            path,
            user,
            group,
            mode,
            is_mountpoint,
            force_prune_on_revert: _,
            existed_before_install,
        } = self;

        if *is_mountpoint || (*existed_before_install && path.exists()) {
            // The directory or mountpoint already exists; nothing to create.
            return Ok(());
        }

        let gid = if let Some(group) = group {
            Some(
                Group::from_name(group.as_str())
                    .map_err(|e| ActionErrorKind::GettingGroupId(group.clone(), e))
                    .map_err(Self::error)?
                    .ok_or(ActionErrorKind::NoGroup(group.clone()))
                    .map_err(Self::error)?
                    .gid,
            )
        } else {
            None
        };
        let uid = if let Some(user) = user {
            Some(
                User::from_name(user.as_str())
                    .map_err(|e| ActionErrorKind::GettingUserId(user.clone(), e))
                    .map_err(Self::error)?
                    .ok_or(ActionErrorKind::NoUser(user.clone()))
                    .map_err(Self::error)?
                    .uid,
            )
        } else {
            None
        };

        std::fs::create_dir_all(&path)
            .map_err(|e| ActionErrorKind::CreateDirectory(path.clone(), e))
            .map_err(Self::error)?;
        chown(path, uid, gid)
            .map_err(|e| ActionErrorKind::Chown(path.clone(), e))
            .map_err(Self::error)?;

        if let Some(mode) = mode {
            std::fs::set_permissions(&path, PermissionsExt::from_mode(*mode))
                .map_err(|e| ActionErrorKind::SetPermissions(*mode, path.to_owned(), e))
                .map_err(Self::error)?;
        }

        Ok(())
    }

    fn revert_description(&self) -> Vec<ActionDescription> {
        let Self {
            path,
            user: _,
            group: _,
            mode: _,
            is_mountpoint,
            force_prune_on_revert,
            existed_before_install: _,
        } = &self;
        match (is_mountpoint, force_prune_on_revert) {
            (true, true) => vec![ActionDescription::new(
                format!("Clean contents of mountpoint `{}`", path.display(),),
                vec![],
            )],
            (true, false) => vec![],
            (false, _) => vec![ActionDescription::new(
                format!(
                    "Remove the directory `{}`{}",
                    path.display(),
                    if *force_prune_on_revert {
                        ""
                    } else {
                        " if no other contents exists"
                    }
                ),
                vec![],
            )],
        }
    }

    #[tracing::instrument(level = "debug", skip_all)]
    fn revert(&mut self) -> Result<(), ActionError> {
        let Self {
            path,
            user: _,
            group: _,
            mode: _,
            is_mountpoint,
            force_prune_on_revert,
            existed_before_install: _,
        } = self;

        let contents = path
            .read_dir()
            .map_err(|e| ActionErrorKind::Read(path.clone(), e))
            .map_err(Self::error)?
            .collect::<Vec<_>>();
        let is_empty = contents.is_empty();

        match (is_mountpoint, is_empty, force_prune_on_revert) {
            (true, _, true) => {
                tracing::debug!("Cleaning mountpoint `{}`", path.display());
                for child_path in contents {
                    let child_path = child_path
                        .map_err(|e| ActionErrorKind::ReadDir(path.clone(), e))
                        .map_err(Self::error)?;
                    let child_path_path = child_path.path();
                    let child_path_type = child_path
                        .file_type()
                        .map_err(|e| ActionErrorKind::GettingMetadata(child_path_path.clone(), e))
                        .map_err(Self::error)?;
                    if child_path_type.is_dir() {
                        crate::util::remove_dir_all(&child_path_path, OnMissing::Error)
                            .map_err(|e| ActionErrorKind::Remove(path.clone(), e))
                            .map_err(Self::error)?
                    } else {
                        crate::util::remove_file(&child_path_path, OnMissing::Error)
                            .map_err(|e| ActionErrorKind::Remove(path.clone(), e))
                            .map_err(Self::error)?
                    }
                }
            },
            (true, _, false) => {
                tracing::debug!("Not cleaning mountpoint `{}`", path.display());
            },
            (false, true, _) | (false, false, true) => {
                crate::util::remove_dir_all(path, OnMissing::Error)
                    .map_err(|e| ActionErrorKind::Remove(path.clone(), e))
                    .map_err(Self::error)?
            },
            (false, false, false) => {
                tracing::debug!("Not removing `{}`, the folder is not empty", path.display());
            },
        };

        Ok(())
    }
}

// There are cleaner ways of doing this (eg `systemctl status $PATH`) however we need a widely supported way.
fn path_is_mountpoint(path: &Path) -> Result<bool, ActionErrorKind> {
    let path_str = match path.to_str() {
        Some(path_str) => path_str,
        None => return Err(ActionErrorKind::PathNoneString(path.to_path_buf())),
    };

    let mut mount_command = match OperatingSystem::host() {
        OperatingSystem::MacOSX(_) | OperatingSystem::Darwin(_) => {
            let mut cmd = Command::new("/sbin/mount");
            cmd.arg("-d"); // `-d` means `--dry-run`
            cmd
        },
        _ => {
            let mut cmd = Command::new("mount");
            cmd.arg("-f"); // `-f` means `--fake` not `--force`
            cmd
        },
    };

    let output = execute_command(&mut mount_command)?;
    let output_string = String::from_utf8(output.stdout).map_err(ActionErrorKind::FromUtf8)?;

    for line in output_string.lines() {
        let mut line_splitter = line.split(" on ");
        match line_splitter.next() {
            Some(_device) => (),
            None => continue,
        }
        let destination_and_options = match line_splitter.next() {
            Some(destination_and_options) => destination_and_options,
            None => continue,
        };

        let split_token = match OperatingSystem::host() {
            // Each line on MacOS looks like `/dev/disk3s6 on /System/Volumes/VM (apfs, local, noexec, journaled, noatime, nobrowse)`
            OperatingSystem::MacOSX(_) | OperatingSystem::Darwin(_) => "(",
            // Each line on Linux looks like `portal on /run/user/1000/doc type fuse.portal (rw,nosuid,nodev,relatime,user_id=1000,group_id=100)`
            _ => "type",
        };

        if let Some(mount_path) = destination_and_options.rsplit(split_token).last() {
            let trimmed = mount_path.trim();
            if trimmed == path_str {
                tracing::trace!("Found mountpoint for `{mount_path}`");
                return Ok(true);
            }
        }
    }

    Ok(false)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn creates_and_deletes_empty_directory() -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let test_dir = temp_dir.path().join("creates_and_deletes_empty_directory");
        let mut action = CreateDirectory::plan(test_dir.clone(), None, None, None, false)?;

        action.try_execute()?;

        action.try_revert()?;

        assert!(!test_dir.exists(), "Folder should have been deleted");

        Ok(())
    }

    #[test]
    fn creates_and_deletes_populated_directory_if_prune_true() -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let test_dir = temp_dir
            .path()
            .join("creates_and_deletes_populated_directory_if_prune_true");
        let mut action = CreateDirectory::plan(test_dir.clone(), None, None, None, true)?;

        action.try_execute()?;

        let stub_file = test_dir.as_path().join("stub");
        std::fs::write(stub_file, "More content")?;

        action.try_revert()?;

        assert!(!test_dir.exists(), "Folder should have been deleted");

        Ok(())
    }

    #[test]
    fn creates_and_leaves_populated_directory_if_prune_false() -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let test_dir = temp_dir
            .path()
            .join("creates_and_leaves_populated_directory_if_prune_false");
        let mut action = CreateDirectory::plan(test_dir.clone(), None, None, None, false)?;

        action.try_execute()?;

        let stub_file = test_dir.as_path().join("stub");
        std::fs::write(&stub_file, "More content")?;

        action.try_revert()?;

        assert!(test_dir.exists(), "Folder should not have been deleted");
        assert!(stub_file.exists(), "Folder should not have been deleted");

        Ok(())
    }

    #[test]
    fn preexisting_empty_directory_not_deleted_on_revert_without_execute() -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let test_dir = temp_dir
            .path()
            .join("preexisting_empty_directory_not_deleted_on_revert_without_execute");
        std::fs::create_dir(&test_dir)?;

        let mut action = CreateDirectory::plan(test_dir.clone(), None, None, None, false)?;

        assert_eq!(action.state, ActionState::Skipped);
        assert!(action.describe_execute().is_empty());
        assert!(action.describe_revert().is_empty());

        action.try_revert()?;

        assert!(
            test_dir.exists(),
            "Pre-existing empty directory should not be deleted on revert without execute"
        );

        Ok(())
    }

    #[test]
    fn preexisting_empty_directory_not_deleted_on_execute_then_revert() -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let test_dir = temp_dir
            .path()
            .join("preexisting_empty_directory_not_deleted_on_execute_then_revert");
        std::fs::create_dir(&test_dir)?;

        let mut action = CreateDirectory::plan(test_dir.clone(), None, None, None, false)?;

        let boxed = action.clone().boxed();
        assert!(boxed.describe_execute().is_empty());
        assert!(boxed.describe_revert().is_empty());

        action.try_execute()?;

        assert_eq!(action.state, ActionState::Skipped);
        assert!(action.describe_revert().is_empty());

        action.try_revert()?;

        assert!(
            test_dir.exists(),
            "Pre-existing empty directory should not be deleted on execute then revert"
        );

        Ok(())
    }

    #[test]
    fn preexisting_directory_with_force_prune_only_reverts_after_execute() -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let test_dir = temp_dir
            .path()
            .join("preexisting_directory_with_force_prune_only_reverts_after_execute");
        std::fs::create_dir(&test_dir)?;
        let stub_file = test_dir.join("stub");
        std::fs::write(&stub_file, "More content")?;

        let mut action = CreateDirectory::plan(test_dir.clone(), None, None, None, true)?;

        assert_eq!(action.state, ActionState::Uncompleted);
        assert!(action.describe_execute().is_empty());
        assert!(action.describe_revert().is_empty());

        action.try_revert()?;
        assert!(
            test_dir.exists(),
            "Pre-existing directory should not be deleted before execute"
        );
        assert!(
            stub_file.exists(),
            "Contents should not be deleted before execute"
        );

        action.try_execute()?;
        assert_eq!(action.state, ActionState::Completed);
        assert!(test_dir.exists());
        assert!(stub_file.exists());
        assert!(!action.describe_revert().is_empty());

        action.try_revert()?;
        assert!(
            !test_dir.exists(),
            "Pre-existing directory with force_prune_on_revert should be deleted after execute + revert"
        );

        Ok(())
    }

    #[test]
    fn preexisting_mountpoint_with_force_prune_cleans_contents_only_after_execute()
    -> eyre::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let test_dir = temp_dir
            .path()
            .join("preexisting_mountpoint_with_force_prune_cleans_contents_only_after_execute");
        std::fs::create_dir(&test_dir)?;
        let stub_file = test_dir.join("stub");
        std::fs::write(&stub_file, "More content")?;
        let nested_dir = test_dir.join("nested");
        std::fs::create_dir(&nested_dir)?;
        let nested_file = nested_dir.join("file");
        std::fs::write(&nested_file, "Nested content")?;

        let mut action = StatefulAction::uncompleted(CreateDirectory {
            path: test_dir.clone(),
            user: None,
            group: None,
            mode: None,
            is_mountpoint: true,
            force_prune_on_revert: true,
            existed_before_install: true,
        });

        assert!(action.describe_execute().is_empty());
        assert!(action.describe_revert().is_empty());

        action.try_revert()?;
        assert!(stub_file.exists());
        assert!(nested_dir.exists());
        assert!(nested_file.exists());

        action.try_execute()?;
        assert_eq!(action.state, ActionState::Completed);
        assert!(stub_file.exists());
        assert!(nested_dir.exists());
        assert!(nested_file.exists());
        assert!(!action.describe_revert().is_empty());

        action.try_revert()?;
        assert!(
            test_dir.exists(),
            "Mountpoint directory itself should be preserved"
        );
        assert!(
            !stub_file.exists(),
            "Mountpoint file contents should be cleaned"
        );
        assert!(
            !nested_dir.exists(),
            "Mountpoint nested directory contents should be cleaned"
        );

        Ok(())
    }

    #[test]
    fn deserializes_legacy_receipt_without_existed_before_install() -> eyre::Result<()> {
        let json = r#"{
            "action": {
                "action_name": "create_directory",
                "path": "/etc/tmpfiles.d",
                "user": null,
                "group": null,
                "mode": 493,
                "is_mountpoint": false,
                "force_prune_on_revert": false
            },
            "state": "Completed"
        }"#;

        let action: StatefulAction<CreateDirectory> = serde_json::from_str(json)?;
        assert!(!action.inner().existed_before_install);

        Ok(())
    }
}
