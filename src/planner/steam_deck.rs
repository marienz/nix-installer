/** Testing the Steam Deck Install (Summary of https://blogs.igalia.com/berto/2022/07/05/running-the-steam-decks-os-in-a-virtual-machine-using-qemu/)

One time step:

1. Grab the SteamOS: Steam Deck Image from https://store.steampowered.com/steamos/download/?ver=steamdeck&snr=
2. Extract it (this can take a bit)
    ```sh
    bunzip2 steamdeck-recovery-4.img.bz2
    ```
2. Create a disk image
    ```sh
    qemu-img create -f qcow2 steamos.qcow2 64G
    ```
3. Start a VM to run the install onto the created disk

    *Note:*
    ```sh
    RECOVERY_IMAGE=steamdeck-recovery-4.img
    nix build "nixpkgs#legacyPackages.x86_64-linux.OVMF.fd" --out-link ovmf
    qemu-system-x86_64 -enable-kvm -smp cores=4 -m 8G \
        -device usb-ehci -device usb-tablet \
        -device intel-hda -device hda-duplex \
        -device VGA,xres=1280,yres=800 \
        -drive if=pflash,format=raw,readonly=on,file=ovmf-fd/FV/OVMF.fd \
        -drive if=virtio,file=$RECOVERY_IMAGE,driver=raw \
        -device nvme,drive=drive0,serial=badbeef \
        -drive if=none,id=drive0,file=steamos.qcow2
    ```
4. Pick "Reimage Steam Deck". **Important:** when it is done do not reboot the steam deck, hit "Cancel"
5. Run `sudo steamos-chroot --disk /dev/nvme0n1 --partset A` and inside run this
    ```sh
    steamos-readonly disable
    echo -e '[Autologin]\nSession=plasma.desktop' > /etc/sddm.conf.d/zz-steamos-autologin.conf
    passwd deck
    sudo systemctl enable sshd
    steamos-readonly enable
    exit
    ```
6. Run `sudo steamos-chroot --disk /dev/nvme0n1 --partset B` and inside run the same above commands
7. Safely turn off the VM!


Repeated step:
1. Create a snapshot of the base install to work on
    ```sh
    cp steamos.qcow2 steamos-hack.qcow2
2. Run the VM
    ```sh
    nix build "nixpkgs#legacyPackages.x86_64-linux.OVMF.fd" --out-link ovmf
    qemu-system-x86_64 -enable-kvm -smp cores=4 -m 8G \
        -device usb-ehci -device usb-tablet \
        -device intel-hda -device hda-duplex \
        -device VGA,xres=1280,yres=800 \
        -drive if=pflash,format=raw,readonly=on,file=ovmf-fd/FV/OVMF_CODE.fd \
        -drive if=pflash,format=raw,readonly=on,file=ovmf-fd/FV/OVMF_VARS.fd \
        -drive if=virtio,file=steamos-hack.qcow2 \
        -device virtio-net-pci,netdev=net0 \
        -netdev user,id=net0,hostfwd=tcp::2222-:22
    ```
3. **Do your testing!** You can `ssh deck@localhost -p 2222` in and use `rsync -e 'ssh -p 2222' result/bin/nix-installer deck@localhost:nix-installer` to send a `nix-installer build.
4. Delete `steamos-hack.qcow2`


To test a specific channel of the Steam Deck:
1. Use `steamos-select-branch -l` to list possible branches.
2. Run `steamos-select-branch $BRANCH` to choose a branch
3. Run `steamos-update`
4. Run `sudo steamos-chroot --disk /dev/vda --partset A` and inside run this
    ```sh
    steamos-readonly disable
    echo -e '[Autologin]\nSession=plasma.desktop' > /etc/sddm.conf.d/zz-steamos-autologin.conf
    passwd deck
    sudo systemctl enable sshd
    steamos-readonly enable
    exit
    ```
5. Run `sudo steamos-chroot --disk /dev/vda --partset B` and inside run the same above commands
6. Safely turn off the VM!


To test on a specific build id of the Steam Deck:
1. Determine the build id to be targeted. On a running system this is found in `/etc/os-release` under `BUILD_ID`.
2. Run `steamos-update-os now --update-version $BUILD_ID`
    + If you can't access a specific build ID you may need to change branches, see above.
    + Be patient, don't ctrl+C it, it breaks. Don't reboot yet!
4. Run `sudo steamos-chroot --disk /dev/vda --partset A` and inside run this
    ```sh
    steamos-readonly disable
    echo -e '[Autologin]\nSession=plasma.desktop' > /etc/sddm.conf.d/zz-steamos-autologin.conf
    passwd deck
    sudo systemctl enable sshd
    steamos-readonly enable
    exit
    ```
5. Run `sudo steamos-chroot --disk /dev/vda --partset B` and inside run the same above commands
6. Safely turn off the VM!

*/
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Output,
};

use std::process::Command;

use crate::{
    BuiltinPlanner,
    action::{
        Action, StatefulAction,
        base::{
            CreateDirectory, CreateFile, CreateOrInsertIntoFile, RemoveDirectory,
            create_or_insert_into_file,
        },
        common::{ConfigureNix, ConfigureUpstreamInitService, CreateUsersAndGroups, ProvisionNix},
        linux::{
            EnsureSteamosNixDirectory, RevertCleanSteamosNixOffload, StartSystemdUnit,
            SystemctlDaemonReload,
        },
    },
    planner::{Planner, PlannerError},
    settings::{CommonSettings, InitSystem, InstallSettingsError},
};

use super::ShellProfileLocations;

const STEAMOS_OFFLOAD_NIX_DIR: &str = "/home/.steamos/offload/nix";

fn nix_directory_unit() -> String {
    "\
        [Unit]\n\
        Description=Create a `/nix` directory to be used for bind mounting\n\
        ConditionPathIsDirectory=!/nix\n\
        PropagatesStopTo=nix-daemon.service\n\
        PropagatesStopTo=nix.mount\n\
        DefaultDependencies=no\n\
        After=local-fs-pre.target\n\
        After=grub-recordfail.service\n\
        After=steamos-finish-oobe-migration.service\n\
        \n\
        [Service]\n\
        Type=oneshot\n\
        ExecStart=steamos-readonly disable\n\
        ExecStart=mkdir -vp /nix\n\
        ExecStart=chmod -v 0755 /nix\n\
        ExecStart=chown -v root /nix\n\
        ExecStart=chgrp -v root /nix\n\
        ExecStart=steamos-readonly enable\n\
        RemainAfterExit=true\n\
    "
    .to_string()
}

fn nix_mount_unit(persistence: &Path) -> String {
    let persistence_parent = persistence
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("/"));

    format!(
        "\
        [Unit]\n\
        Description=Mount `{persistence}` on `/nix`\n\
        PropagatesStopTo=nix-daemon.service\n\
        After=nix-directory.service\n\
        Requires=nix-directory.service\n\
        RequiresMountsFor={persistence_parent}\n\
        ConditionPathIsDirectory=/nix\n\
        DefaultDependencies=no\n\
        \n\
        [Mount]\n\
        What={persistence}\n\
        Where=/nix\n\
        Type=none\n\
        DirectoryMode=0755\n\
        Options=bind\n\
        \n\
        [Install]\n\
        WantedBy=local-fs.target\n\
        RequiredBy=nix-daemon.service\n\
        RequiredBy=nix-daemon.socket\n\
    ",
        persistence = persistence.display(),
        persistence_parent = persistence_parent.display(),
    )
}

fn atomic_update_keep_list(requires_nix_bind_mount: bool, has_bashrc_d: bool) -> String {
    let mut entries = vec![
        "/etc/fish/conf.d/nix.fish",
        "/etc/nix/**",
        "/etc/profile.d/nix.sh",
        "/etc/systemd/system/ensure-symlinked-units-resolve.service",
        "/etc/systemd/system/nix-daemon.service",
        "/etc/systemd/system/nix-daemon.socket",
        "/etc/systemd/system/sockets.target.wants/nix-daemon.socket",
        "/etc/systemd/system/sysinit.target.wants/ensure-symlinked-units-resolve.service",
        "/etc/tmpfiles.d/nix-daemon.conf",
    ];

    if has_bashrc_d {
        entries.push("/etc/bashrc.d/nix.sh");
    }

    if requires_nix_bind_mount {
        entries.extend([
            "/etc/systemd/system/local-fs.target.wants/nix.mount",
            "/etc/systemd/system/nix-daemon.service.requires/nix.mount",
            "/etc/systemd/system/nix-daemon.socket.requires/nix.mount",
            "/etc/systemd/system/nix-directory.service",
            "/etc/systemd/system/nix.mount",
        ]);
    }

    entries.sort_unstable();
    let mut buf = entries.join("\n");
    buf.push('\n');
    buf
}

fn steamos_shell_profile_locations(has_bashrc_d: bool) -> ShellProfileLocations {
    // We need to remove this path since it's part of the read-only install.
    let mut shell_profile_locations = ShellProfileLocations::default();
    if let Some(index) = shell_profile_locations
        .fish
        .vendor_confd_prefixes
        .iter()
        .position(|v| v == Path::new("/usr/share/fish/"))
    {
        shell_profile_locations
            .fish
            .vendor_confd_prefixes
            .remove(index);
    }

    if has_bashrc_d {
        // Prefer a drop-in under /etc/bashrc.d/ over modifying /etc/bash.bashrc so
        // interactive non-login shells survive SteamOS atomic updates without
        // masking upstream changes to /etc/bash.bashrc.
        shell_profile_locations
            .bash
            .retain(|p| p != Path::new("/etc/bashrc") && p != Path::new("/etc/bash.bashrc"));
        shell_profile_locations
            .bash
            .push("/etc/bashrc.d/nix.sh".into());
    }

    shell_profile_locations
}

/// A planner for Valve SteamOS devices (Steam Deck, Steam Frame, etc.)
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::Parser))]
pub struct SteamDeck {
    /// Where `/nix` will be bind mounted to when SteamOS does not provide a built-in `nix.mount` unit.
    #[cfg_attr(
        feature = "cli",
        clap(
            long,
            env = "NIX_INSTALLER_STEAM_DECK_PERSISTENCE",
            default_value = STEAMOS_OFFLOAD_NIX_DIR
        )
    )]
    persistence: PathBuf,
    #[cfg_attr(feature = "cli", clap(flatten))]
    pub settings: CommonSettings,
}

#[typetag::serde(name = "steam-deck")]
impl Planner for SteamDeck {
    fn display_name(&self) -> &'static str {
        "steam-deck (SteamOS)"
    }

    fn try_default() -> Result<Self, PlannerError> {
        Ok(Self {
            persistence: PathBuf::from(STEAMOS_OFFLOAD_NIX_DIR),
            settings: CommonSettings::try_default()?,
        })
    }

    fn plan(&self) -> Result<Vec<StatefulAction<Box<dyn Action>>>, PlannerError> {
        // Starting in roughly build ID `20230522.1000`, the Steam Deck has a `/home/.steamos/offload/nix` directory and `nix.mount` unit we can use instead of creating a mountpoint.
        let requires_nix_bind_mount = detect_requires_bind_mount()?;
        let has_bashrc_d = Path::new("/etc/bashrc.d").is_dir();

        let mut actions = vec![
            // Primarily for uninstall
            SystemctlDaemonReload::plan()
                .map_err(PlannerError::Action)?
                .boxed(),
        ];

        if let Ok(nix_mount_status) = systemctl_status("nix.mount") {
            let nix_mount_status_stderr = String::from_utf8(nix_mount_status.stderr)?;
            if nix_mount_status_stderr.contains("Warning: The unit file, source configuration file or drop-ins of nix.mount changed on disk. Run 'systemctl daemon-reload' to reload units.") {
                return Err(PlannerError::Custom(Box::new(
                    SteamDeckError::NixMountSystemctlDaemonReloadRequired,
                )))
            }
        }

        if requires_nix_bind_mount {
            let persistence = &self.persistence;
            if !persistence.is_absolute() {
                return Err(PlannerError::Custom(Box::new(
                    SteamDeckError::AbsolutePathRequired(self.persistence.clone()),
                )));
            };
            actions.push(
                CreateDirectory::plan(persistence, None, None, 0o0755, true)
                    .map_err(PlannerError::Action)?
                    .boxed(),
            );

            let nix_directory_unit = CreateFile::plan(
                "/etc/systemd/system/nix-directory.service",
                None,
                None,
                0o0644,
                nix_directory_unit(),
                false,
            )
            .map_err(PlannerError::Action)?;
            actions.push(nix_directory_unit.boxed());

            let create_bind_mount_unit = CreateFile::plan(
                "/etc/systemd/system/nix.mount",
                None,
                None,
                0o0644,
                nix_mount_unit(persistence),
                false,
            )
            .map_err(PlannerError::Action)?;
            actions.push(create_bind_mount_unit.boxed());
        } else {
            let revert_clean_steamos_nix_offload =
                RevertCleanSteamosNixOffload::plan().map_err(PlannerError::Action)?;
            actions.push(revert_clean_steamos_nix_offload.boxed());

            let ensure_steamos_nix_directory =
                EnsureSteamosNixDirectory::plan().map_err(PlannerError::Action)?;
            actions.push(ensure_steamos_nix_directory.boxed());

            let start_nix_mount =
                StartSystemdUnit::plan("nix.mount", true).map_err(PlannerError::Action)?;
            actions.push(start_nix_mount.boxed());
        }

        if Path::new("/etc/atomic-update.conf.d").exists() {
            let create_atomic_update_unit = CreateFile::plan(
                "/etc/atomic-update.conf.d/nix-installer.conf",
                None,
                None,
                0o0644,
                atomic_update_keep_list(requires_nix_bind_mount, has_bashrc_d),
                false,
            )
            .map_err(PlannerError::Action)?;
            actions.push(create_atomic_update_unit.boxed());
        }

        let ensure_symlinked_units_resolve_buf = "\
            [Unit]\n\
            Description=Ensure Nix related units which are symlinked resolve\n\
            After=nix.mount\n\
            Requires=nix.mount\n\
            DefaultDependencies=no\n\
            \n\
            [Service]\n\
            Type=oneshot\n\
            RemainAfterExit=yes\n\
            ExecStart=/usr/bin/systemctl daemon-reload\n\
            ExecStart=/usr/bin/systemctl restart --no-block nix-daemon.socket\n\
            \n\
            [Install]\n\
            WantedBy=sysinit.target\n\
        "
        .to_string();
        let ensure_symlinked_units_resolve_unit = CreateFile::plan(
            "/etc/systemd/system/ensure-symlinked-units-resolve.service",
            None,
            None,
            0o0644,
            ensure_symlinked_units_resolve_buf,
            false,
        )
        .map_err(PlannerError::Action)?;
        actions.push(ensure_symlinked_units_resolve_unit.boxed());

        let shell_profile_locations = steamos_shell_profile_locations(has_bashrc_d);

        if requires_nix_bind_mount {
            actions.push(
                SystemctlDaemonReload::plan()
                    .map_err(PlannerError::Action)?
                    .boxed(),
            );
            actions.push(
                StartSystemdUnit::plan("nix.mount", true)
                    .map_err(PlannerError::Action)?
                    .boxed(),
            );
        }

        actions.extend([
            ProvisionNix::plan(&self.settings.clone())
                .map_err(PlannerError::Action)?
                .boxed(),
            CreateUsersAndGroups::plan(self.settings.clone())
                .map_err(PlannerError::Action)?
                .boxed(),
            ConfigureNix::plan(shell_profile_locations, &self.settings)
                .map_err(PlannerError::Action)?
                .boxed(),
        ]);

        if self.settings.modify_profile {
            // SteamOS is Arch-based, where /etc/bash.bashrc exits early for
            // non-interactive shells (`[[ $- != *i* ]] && return`). Setting
            // BASH_ENV in /etc/environment (which SteamOS preserves across
            // atomic updates) ensures non-interactive non-login shells such as
            // `ssh host 'nix ...'` also load the Nix profile.
            actions.push(
                CreateOrInsertIntoFile::plan(
                    "/etc/environment",
                    None,
                    None,
                    0o644,
                    "\n# Nix\nBASH_ENV=/nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh\n# End Nix\n".to_string(),
                    create_or_insert_into_file::Position::End,
                )
                .map_err(PlannerError::Action)?
                .boxed(),
            );
        }

        actions.extend([
            CreateDirectory::plan("/etc/tmpfiles.d", None, None, 0o0755, false)
                .map_err(PlannerError::Action)?
                .boxed(),
            // Init is required for the steam-deck archetype to make the `/nix` mount
            ConfigureUpstreamInitService::plan(InitSystem::Systemd, true)
                .map_err(PlannerError::Action)?
                .boxed(),
            StartSystemdUnit::plan("ensure-symlinked-units-resolve.service", true)
                .map_err(PlannerError::Action)?
                .boxed(),
            RemoveDirectory::plan(crate::settings::SCRATCH_DIR)
                .map_err(PlannerError::Action)?
                .boxed(),
            SystemctlDaemonReload::plan()
                .map_err(PlannerError::Action)?
                .boxed(),
        ]);
        Ok(actions)
    }

    fn settings(&self) -> Result<HashMap<String, serde_json::Value>, InstallSettingsError> {
        let Self {
            settings,
            persistence,
        } = self;
        let mut map = HashMap::default();

        map.extend(settings.settings()?);
        map.insert(
            "persistence".to_string(),
            serde_json::to_value(persistence)?,
        );

        Ok(map)
    }

    fn configured_settings(&self) -> Result<HashMap<String, serde_json::Value>, PlannerError> {
        let default = Self::try_default()?.settings()?;
        let configured = self.settings()?;

        let mut settings: HashMap<String, serde_json::Value> = HashMap::new();
        for (key, value) in configured.iter() {
            if default.get(key) != Some(value) {
                settings.insert(key.clone(), value.clone());
            }
        }

        Ok(settings)
    }

    fn platform_check(&self) -> Result<(), PlannerError> {
        use target_lexicon::OperatingSystem;
        match target_lexicon::OperatingSystem::host() {
            OperatingSystem::Linux => Ok(()),
            host_os => Err(PlannerError::IncompatibleOperatingSystem {
                planner: self.typetag_name(),
                host_os,
            }),
        }
    }

    fn pre_uninstall_check(&self) -> Result<(), PlannerError> {
        super::linux::check_not_wsl1()?;

        // Unlike the Linux planner, the steam deck planner requires systemd
        super::linux::check_systemd_active()?;

        Ok(())
    }

    fn pre_install_check(&self) -> Result<(), PlannerError> {
        super::linux::check_not_nixos()?;

        super::linux::check_nix_not_already_installed()?;

        super::linux::check_not_wsl1()?;

        // Unlike the Linux planner, the steam deck planner requires systemd
        super::linux::check_systemd_active()?;

        Ok(())
    }
}

impl From<SteamDeck> for BuiltinPlanner {
    fn from(val: SteamDeck) -> Self {
        BuiltinPlanner::SteamDeck(val)
    }
}

#[non_exhaustive]
#[derive(thiserror::Error, Debug)]
pub enum SteamDeckError {
    #[error(
        "`{0}` is not a path that can be canonicalized into an absolute path, bind mounts require an absolute path"
    )]
    AbsolutePathRequired(PathBuf),
    #[error(
        "A `/home/.steamos/offload/nix` exists, however `nix.mount` does not point at it. If Nix was previously installed, try uninstalling then rebooting first"
    )]
    OffloadExistsButUnitIncorrect,
    #[error(
        "Detected the SteamOS `nix.mount` unit exists, but `systemctl status nix.mount` did not return success. Try running `systemctl daemon-reload`."
    )]
    SteamosNixMountUnitNotExists,
    #[error(
        "Detected the SteamOS `nix.mount` unit exists, but `systemctl status nix.mount` returned a warning that `systemctl daemon-reload` should be run. Run `systemctl daemon-reload` then `systemctl start nix.mount`, then try again."
    )]
    NixMountSystemctlDaemonReloadRequired,
}

pub(crate) fn detect_requires_bind_mount() -> Result<bool, PlannerError> {
    let steamos_nix_mount_unit_path = "/usr/lib/systemd/system/nix.mount";
    let nix_mount_unit = std::fs::read_to_string(steamos_nix_mount_unit_path).ok();

    match nix_mount_unit {
        Some(nix_mount_unit) if nix_mount_unit.contains("What=/home/.steamos/offload/nix") => {
            Ok(false)
        },
        None | Some(_) => Ok(true),
    }
}

fn systemctl_status(unit: &str) -> Result<Output, PlannerError> {
    let mut command = Command::new("systemctl");
    command.arg("status");
    command.arg(unit);
    let output = command
        .output()
        .map_err(|e| PlannerError::Command(format!("{:?}", command), e))?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nix_directory_unit_guards_creation_and_has_no_exec_stop() {
        let unit = nix_directory_unit();
        assert!(unit.contains("ConditionPathIsDirectory=!/nix\n"));
        assert!(unit.contains("ExecStart=steamos-readonly disable\n"));
        assert!(unit.contains("ExecStart=steamos-readonly enable\n"));
        assert!(!unit.contains("ExecStop="));
        assert!(!unit.contains("rmdir /nix"));
    }

    #[test]
    fn nix_mount_unit_orders_after_persistence_mount_and_local_fs() {
        let unit = nix_mount_unit(Path::new("/home/.steamos/offload/nix"));
        assert!(unit.contains("RequiresMountsFor=/home/.steamos/offload\n"));
        assert!(unit.contains("What=/home/.steamos/offload/nix\n"));
        assert!(unit.contains("Where=/nix\n"));
        assert!(unit.contains("WantedBy=local-fs.target\n"));
        assert!(!unit.contains("PropagatesStopTo=nix-directory.service"));
    }

    #[test]
    fn atomic_update_keep_list_includes_bind_mount_and_bashrc_dropin() {
        let keep_list = atomic_update_keep_list(true, true);
        for expected in [
            "/etc/bashrc.d/nix.sh",
            "/etc/nix/**",
            "/etc/profile.d/nix.sh",
            "/etc/systemd/system/ensure-symlinked-units-resolve.service",
            "/etc/systemd/system/sysinit.target.wants/ensure-symlinked-units-resolve.service",
            "/etc/systemd/system/nix-daemon.service",
            "/etc/systemd/system/nix-daemon.socket",
            "/etc/systemd/system/sockets.target.wants/nix-daemon.socket",
            "/etc/systemd/system/nix-directory.service",
            "/etc/systemd/system/nix.mount",
            "/etc/systemd/system/local-fs.target.wants/nix.mount",
            "/etc/systemd/system/nix-daemon.service.requires/nix.mount",
            "/etc/systemd/system/nix-daemon.socket.requires/nix.mount",
            "/etc/tmpfiles.d/nix-daemon.conf",
        ] {
            assert!(
                keep_list.lines().any(|line| line == expected),
                "missing expected keep-list entry: {expected}"
            );
        }
    }

    #[test]
    fn atomic_update_keep_list_omits_bind_mount_and_bashrc_dropin_when_unused() {
        let keep_list = atomic_update_keep_list(false, false);
        assert!(!keep_list.lines().any(|line| line == "/etc/bashrc.d/nix.sh"));
        assert!(
            !keep_list
                .lines()
                .any(|line| line == "/etc/systemd/system/nix.mount")
        );
        assert!(
            !keep_list
                .lines()
                .any(|line| line == "/etc/systemd/system/nix-directory.service")
        );
        assert!(
            keep_list
                .lines()
                .any(|line| line == "/etc/systemd/system/nix-daemon.service")
        );
    }

    #[test]
    fn shell_profile_locations_use_bashrc_d_when_available() {
        let with_dropin = steamos_shell_profile_locations(true);
        assert!(
            with_dropin
                .bash
                .contains(&PathBuf::from("/etc/bashrc.d/nix.sh"))
        );
        assert!(
            with_dropin
                .bash
                .contains(&PathBuf::from("/etc/profile.d/nix.sh"))
        );
        assert!(
            !with_dropin
                .bash
                .contains(&PathBuf::from("/etc/bash.bashrc"))
        );
        assert!(!with_dropin.bash.contains(&PathBuf::from("/etc/bashrc")));
        assert!(
            !with_dropin
                .fish
                .vendor_confd_prefixes
                .contains(&PathBuf::from("/usr/share/fish/"))
        );

        let without_dropin = steamos_shell_profile_locations(false);
        assert!(
            without_dropin
                .bash
                .contains(&PathBuf::from("/etc/bash.bashrc"))
        );
        assert!(
            !without_dropin
                .bash
                .contains(&PathBuf::from("/etc/bashrc.d/nix.sh"))
        );
    }

    #[cfg(feature = "cli")]
    #[test]
    fn persistence_option_defaults_to_steamos_offload() {
        use clap::{CommandFactory, FromArgMatches};

        let mut command = SteamDeck::command().mut_arg("persistence", |arg| arg.env(None::<&str>));
        for (args, expected) in [
            (&["steam-deck"][..], PathBuf::from(STEAMOS_OFFLOAD_NIX_DIR)),
            (
                &["steam-deck", "--persistence", "/custom/nix"],
                PathBuf::from("/custom/nix"),
            ),
        ] {
            let matches = command.clone().get_matches_from(args);
            assert_eq!(
                SteamDeck::from_arg_matches(&matches).unwrap().persistence,
                expected
            );
        }

        let help = command.render_long_help().to_string();
        assert!(help.contains(&format!("[default: {STEAMOS_OFFLOAD_NIX_DIR}]")));
    }

    #[test]
    fn persistence_receipt_serde_compatibility() {
        let default_planner = SteamDeck::try_default().unwrap();
        assert_eq!(
            default_planner.persistence,
            PathBuf::from(STEAMOS_OFFLOAD_NIX_DIR)
        );
        assert!(default_planner.configured_settings().unwrap().is_empty());

        let mut json = serde_json::to_value(&default_planner).unwrap();
        assert_eq!(json["persistence"], STEAMOS_OFFLOAD_NIX_DIR);

        let roundtrip: SteamDeck = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(
            roundtrip.persistence,
            PathBuf::from(STEAMOS_OFFLOAD_NIX_DIR)
        );

        json["persistence"] = serde_json::Value::String("/home/nix".to_string());
        let legacy: SteamDeck = serde_json::from_value(json).unwrap();
        assert_eq!(legacy.persistence, PathBuf::from("/home/nix"));
    }

    #[test]
    fn steam_deck_display_name_preserves_typetag() {
        let planner = SteamDeck::try_default().unwrap();
        assert_eq!(planner.typetag_name(), "steam-deck");
        assert_eq!(planner.display_name(), "steam-deck (SteamOS)");
    }
}
