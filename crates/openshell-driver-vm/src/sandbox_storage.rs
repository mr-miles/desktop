// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! Per-sandbox storage requests carried in a sandbox's `driver_config`.
//!
//! Not implemented yet; see the tests.

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_root(root: &Path) -> SandboxStorageConfig {
        SandboxStorageConfig {
            files_root: Some(root.to_path_buf()),
            ..SandboxStorageConfig::default()
        }
    }

    fn request(source: &str, target: &str) -> FileRequest {
        FileRequest {
            source: source.to_string(),
            target: target.to_string(),
            mode: None,
            owner: FileOwner::Sandbox,
            refresh: false,
        }
    }

    #[test]
    fn config_rejects_a_max_below_the_default_and_a_relative_root() {
        let config = SandboxStorageConfig::default();
        assert!(config.validate(4096).is_ok());
        assert!(config.validate(DEFAULT_MAX_OVERLAY_DISK_MIB + 1).is_err());
        let relative = SandboxStorageConfig {
            files_root: Some(PathBuf::from("relative/root")),
            ..SandboxStorageConfig::default()
        };
        assert!(relative.validate(4096).unwrap_err().contains("absolute"));
        let no_bytes = SandboxStorageConfig {
            max_files_bytes: 0,
            ..SandboxStorageConfig::default()
        };
        assert!(no_bytes.validate(4096).is_err());
    }

    #[test]
    fn overlay_size_must_be_within_the_operator_range() {
        let config = SandboxStorageConfig {
            max_overlay_disk_mib: 8192,
            ..SandboxStorageConfig::default()
        };
        assert!(validate_overlay_disk_mib(None, &config).is_ok());
        assert!(validate_overlay_disk_mib(Some(MIN_OVERLAY_DISK_MIB), &config).is_ok());
        assert!(validate_overlay_disk_mib(Some(8192), &config).is_ok());
        assert!(validate_overlay_disk_mib(Some(MIN_OVERLAY_DISK_MIB - 1), &config).is_err());
        let error = validate_overlay_disk_mib(Some(8193), &config).unwrap_err();
        assert!(error.contains("8192"), "{error}");
    }

    #[derive(serde::Deserialize)]
    struct Mib {
        #[serde(default, deserialize_with = "deserialize_optional_mib")]
        size: Option<u64>,
    }

    #[test]
    fn overlay_size_accepts_struct_numbers() {
        // protobuf Struct numbers reach the driver as f64.
        let parse = |json: &str| serde_json::from_str::<Mib>(json).map(|mib| mib.size);
        assert_eq!(parse(r#"{"size": 16384.0}"#).unwrap(), Some(16384));
        assert_eq!(parse(r#"{"size": 16384}"#).unwrap(), Some(16384));
        assert_eq!(parse("{}").unwrap(), None);
        assert!(parse(r#"{"size": 1.5}"#).is_err());
        assert!(parse(r#"{"size": -1}"#).is_err());
        assert!(parse(r#"{"size": "16384"}"#).is_err());
    }

    #[test]
    fn file_requests_parse_with_defaults_and_reject_unknown_keys() {
        let parsed: FileRequest =
            serde_json::from_str(r#"{"source": "a.txt", "target": "/etc/a.txt"}"#).unwrap();
        assert_eq!(parsed, request("a.txt", "/etc/a.txt"));
        let parsed: FileRequest = serde_json::from_str(
            r#"{"source": "a", "target": "/a", "mode": "0600", "owner": "root", "refresh": true}"#,
        )
        .unwrap();
        assert_eq!(parsed.owner, FileOwner::Root);
        assert!(parsed.refresh);
        assert!(
            serde_json::from_str::<FileRequest>(r#"{"source": "a", "target": "/a", "uid": 0}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<FileRequest>(
                r#"{"source": "a", "target": "/a", "owner": "bob"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn files_need_an_operator_root() {
        let error = validate_file_requests(&[request("a", "/a")], &SandboxStorageConfig::default())
            .unwrap_err();
        assert!(error.contains("OPENSHELL_VM_FILES_ROOT"), "{error}");
        assert!(validate_file_requests(&[], &SandboxStorageConfig::default()).is_ok());
    }

    #[test]
    fn sources_must_stay_relative_to_the_root() {
        let config = config_with_root(Path::new("/srv/files"));
        for source in ["", "/etc/passwd", "../outside", "a/../../b", ".", "a\nb"] {
            assert!(
                validate_file_requests(&[request(source, "/a")], &config).is_err(),
                "{source:?}"
            );
        }
        for source in ["a", "dir/a.txt", "./dir"] {
            assert!(
                validate_file_requests(&[request(source, "/a")], &config).is_ok(),
                "{source:?}"
            );
        }
    }

    #[test]
    fn targets_are_normalized_and_reserved_paths_refused() {
        assert_eq!(normalize_target("/etc//app/").unwrap(), "/etc/app");
        for target in [
            "relative",
            "/",
            "//",
            "/etc/../root",
            "/a/./b",
            "/proc/1",
            "/dev",
            "/opt/openshell/init.d/x",
            "/.openshell/state/x",
            "/.openshell-provision",
            "/overlay/config/init.d/x",
            "/a\tb",
        ] {
            assert!(normalize_target(target).is_err(), "{target:?}");
        }
        assert!(normalize_target("/opt/openshellish").is_ok());
        assert!(normalize_target("/srv/data").is_ok());
    }

    #[test]
    fn duplicate_targets_and_too_many_entries_are_rejected() {
        let config = config_with_root(Path::new("/srv/files"));
        let error = validate_file_requests(&[request("a", "/x/"), request("b", "/x")], &config)
            .unwrap_err();
        assert!(error.contains("twice"), "{error}");
        let many = vec![request("a", "/x"); MAX_FILE_ENTRIES + 1];
        assert!(validate_file_requests(&many, &config).is_err());
    }

    #[test]
    fn modes_are_octal_without_setid_bits() {
        assert_eq!(parse_mode("0644").unwrap(), 0o644);
        assert_eq!(parse_mode("755").unwrap(), 0o755);
        assert_eq!(parse_mode("0o600").unwrap(), 0o600);
        assert_eq!(parse_mode("1777").unwrap(), 0o1777);
        for mode in ["", "0899", "64a", "04755", "2755", "07777", "00644"] {
            assert!(parse_mode(mode).is_err(), "{mode:?}");
        }
    }

    #[test]
    fn resolution_stays_inside_the_root() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("root");
        fs::create_dir_all(root.join("conf/nested")).unwrap();
        fs::write(root.join("app.toml"), "x = 1\n").unwrap();
        fs::write(root.join("conf/a.txt"), "aaaa").unwrap();
        fs::write(root.join("conf/nested/b.txt"), "bb").unwrap();
        fs::write(base.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(base.path().join("secret"), root.join("escape")).unwrap();
        let config = config_with_root(&root);

        let mut file = request("app.toml", "/etc/app/app.toml");
        file.mode = Some("0600".to_string());
        let resolved = resolve_files(&[file, request("conf", "/sandbox/conf")], &config).unwrap();
        assert_eq!(resolved[0].kind, FileKind::File);
        assert_eq!(resolved[0].mode, 0o600);
        assert_eq!(resolved[1].kind, FileKind::Directory);
        let relatives: Vec<_> = resolved[1]
            .tree
            .iter()
            .map(|entry| (entry.relative.as_str(), entry.host_file.is_some()))
            .collect();
        assert_eq!(
            relatives,
            [("a.txt", true), ("nested", false), ("nested/b.txt", true)]
        );

        let error = resolve_files(&[request("escape", "/x")], &config).unwrap_err();
        assert!(error.contains("symbolic link"), "{error}");
        assert!(resolve_files(&[request("missing", "/x")], &config).is_err());

        std::os::unix::fs::symlink(base.path().join("secret"), root.join("conf/link")).unwrap();
        let error = resolve_files(&[request("conf", "/x")], &config).unwrap_err();
        assert!(error.contains("symbolic link"), "{error}");
    }

    #[test]
    fn resolution_enforces_the_byte_limit_and_directory_rules() {
        let base = tempfile::tempdir().unwrap();
        fs::create_dir_all(base.path().join("dir")).unwrap();
        fs::write(base.path().join("big"), vec![0_u8; 2048]).unwrap();
        let config = SandboxStorageConfig {
            max_files_bytes: 1024,
            ..config_with_root(base.path())
        };
        let error = resolve_files(&[request("big", "/big")], &config).unwrap_err();
        assert!(error.contains("1024"), "{error}");

        let config = config_with_root(base.path());
        let mut with_mode = request("dir", "/data");
        with_mode.mode = Some("0700".to_string());
        assert!(
            resolve_files(&[with_mode], &config)
                .unwrap_err()
                .contains("mode")
        );
        // A directory merged into /opt could overwrite the guest init's files.
        let error = resolve_files(&[request("dir", "/opt")], &config).unwrap_err();
        assert!(error.contains("reserved"), "{error}");
    }

    fn resolved(target: &str, kind: FileKind, refresh: bool) -> ResolvedFile {
        ResolvedFile {
            target: target.to_string(),
            kind,
            host_path: PathBuf::from(format!("/host{target}")),
            tree: Vec::new(),
            owner: FileOwner::Sandbox,
            mode: 0o644,
            refresh,
        }
    }

    #[test]
    fn only_refresh_entries_are_due_after_the_first_launch() {
        let files = [
            resolved("/once", FileKind::File, false),
            resolved("/always", FileKind::File, true),
        ];
        assert_eq!(due_files(&files, true, false).len(), 2);
        let later = due_files(&files, false, false);
        assert_eq!(later.len(), 1);
        assert_eq!(later[0].target, "/always");
        // A stage the guest never copied is redone in full.
        assert_eq!(due_files(&files, false, true).len(), 2);
    }

    #[test]
    fn staging_entries_put_each_source_under_its_index() {
        let mut dir = resolved("/data", FileKind::Directory, false);
        dir.tree = vec![
            TreeEntry {
                relative: "sub".to_string(),
                host_file: None,
                mode: 0o755,
            },
            TreeEntry {
                relative: "sub/f".to_string(),
                host_file: Some(PathBuf::from("/host/data/sub/f")),
                mode: 0o600,
            },
        ];
        let file = resolved("/etc/a", FileKind::File, false);
        let entries = staging_entries(&[&file, &dir]);
        assert_eq!(
            entries,
            [
                ("0".to_string(), Some(PathBuf::from("/host/etc/a"))),
                ("1".to_string(), None),
                ("1/sub".to_string(), None),
                (
                    "1/sub/f".to_string(),
                    Some(PathBuf::from("/host/data/sub/f"))
                ),
            ]
        );
    }

    #[test]
    fn the_dropin_quotes_paths_and_sets_owner_and_mode_per_entry() {
        let mut file = resolved("/etc/it's.conf", FileKind::File, false);
        file.mode = 0o640;
        file.owner = FileOwner::Root;
        let mut dir = resolved("/sandbox/data", FileKind::Directory, false);
        dir.mode = 0o750;
        dir.tree = vec![
            TreeEntry {
                relative: "sub".to_string(),
                host_file: None,
                mode: 0o700,
            },
            TreeEntry {
                relative: "sub/f".to_string(),
                host_file: Some(PathBuf::from("/host/sub/f")),
                mode: 0o600,
            },
        ];
        let script = render_dropin("abc123", &[&file, &dir], 1000, 1001);
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("set -euf\n"));
        assert!(script.contains("stage=\"$stage_root/\"'abc123'\n"));
        assert!(script.contains("make_parents '/etc/it'\\''s.conf' 0:0\n"));
        assert!(script.contains("provision_file '0' '/etc/it'\\''s.conf' 0:0 0640\n"));
        assert!(script.contains("make_parents '/sandbox/data' 1000:1001\n"));
        assert!(script.contains("provision_dir '/sandbox/data' 1000:1001 0750\n"));
        assert!(script.contains("provision_dir '/sandbox/data/sub' 1000:1001 0700\n"));
        assert!(script.contains("provision_file '1/sub/f' '/sandbox/data/sub/f' 1000:1001 0600\n"));
        assert!(script.ends_with("rm -rf \"$stage_root\"\n"));
    }

    /// Run the generated drop-in against a scratch guest root, as the current
    /// user (so owners are this user's ids), the way guest init does.
    #[test]
    fn the_dropin_copies_into_place_creating_parents_and_keeping_existing_dirs() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let guest = tempfile::tempdir().unwrap();
        let root = guest.path();
        let stage = root.join(".openshell-provision/gen1");
        fs::create_dir_all(stage.join("1/sub")).unwrap();
        fs::write(stage.join("0"), "config\n").unwrap();
        fs::write(stage.join("1/sub/f"), "data\n").unwrap();
        // An existing directory the merge must not re-own or re-mode.
        fs::create_dir_all(root.join("srv")).unwrap();
        fs::set_permissions(root.join("srv"), fs::Permissions::from_mode(0o711)).unwrap();
        // An existing file the copy replaces.
        fs::create_dir_all(root.join("etc/app")).unwrap();
        fs::write(root.join("etc/app/app.toml"), "old\n").unwrap();

        let me = fs::metadata(root).unwrap();
        let (uid, gid) = (me.uid(), me.gid());
        let mut file = resolved("/etc/app/app.toml", FileKind::File, false);
        file.mode = 0o600;
        let mut dir = resolved("/srv", FileKind::Directory, false);
        dir.tree = vec![
            TreeEntry {
                relative: "sub".to_string(),
                host_file: None,
                mode: 0o750,
            },
            TreeEntry {
                relative: "sub/f".to_string(),
                host_file: Some(PathBuf::from("/unused")),
                mode: 0o640,
            },
        ];
        let mut nested = resolved("/new/deep/file.txt", FileKind::File, false);
        nested.mode = 0o644;
        // Stage index 2 is the nested file; stage it too.
        fs::write(stage.join("2"), "nested\n").unwrap();
        let script = render_dropin("gen1", &[&file, &dir, &nested], uid, gid);
        let script_path = guest.path().join("dropin.sh");
        fs::write(&script_path, script).unwrap();

        let output = std::process::Command::new("sh")
            .arg(&script_path)
            .env("ROOT_PREFIX", root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let mode =
            |path: &str| fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o7777;
        assert_eq!(
            fs::read_to_string(root.join("etc/app/app.toml")).unwrap(),
            "config\n"
        );
        assert_eq!(mode("etc/app/app.toml"), 0o600);
        assert_eq!(mode("srv"), 0o711, "an existing directory keeps its mode");
        assert_eq!(mode("srv/sub"), 0o750);
        assert_eq!(
            fs::read_to_string(root.join("srv/sub/f")).unwrap(),
            "data\n"
        );
        assert_eq!(mode("srv/sub/f"), 0o640);
        assert_eq!(mode("new"), 0o755, "missing parents are created");
        assert_eq!(mode("new/deep"), 0o755);
        assert_eq!(
            fs::read_to_string(root.join("new/deep/file.txt")).unwrap(),
            "nested\n"
        );
        let owner = fs::metadata(root.join("new/deep")).unwrap();
        assert_eq!((owner.uid(), owner.gid()), (uid, gid));
        assert!(
            !root.join(".openshell-provision").exists(),
            "the stage is removed"
        );
    }

    #[test]
    fn stage_files_writes_due_entries_into_the_overlay() {
        if openshell_core::e2fsprogs::resolve(&["debugfs"]).is_err()
            || openshell_core::e2fsprogs::resolve(&["mke2fs", "mkfs.ext4"]).is_err()
        {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("files");
        fs::create_dir_all(root.join("seed/sub")).unwrap();
        fs::write(root.join("app.toml"), "x = 1\n").unwrap();
        fs::write(root.join("seed/sub/data.txt"), "data\n").unwrap();
        let source = base.path().join("overlay-source");
        fs::create_dir_all(source.join("upper")).unwrap();
        fs::create_dir_all(source.join("work")).unwrap();
        let overlay = base.path().join("overlay.ext4");
        crate::rootfs::create_ext4_image_from_dir_with_size(&source, &overlay, 64 * 1024 * 1024)
            .unwrap();
        let config = config_with_root(&root);
        let mut refreshed = request("app.toml", "/etc/app/app.toml");
        refreshed.refresh = true;
        let files = [refreshed, request("seed", "/sandbox/seed")];

        let dropin = stage_files(&overlay, &files, &config, true, "gen1", 1000, 1000)
            .unwrap()
            .expect("the first launch stages every entry");
        assert_eq!(dropin.name, FILES_DROPIN_NAME);
        let script = String::from_utf8(dropin.contents).unwrap();
        assert!(script.contains("provision_file '1/sub/data.txt' '/sandbox/seed/sub/data.txt'"));
        assert!(
            ext4_image_has_directory(&overlay, "/upper/.openshell-provision/gen1/1/sub").unwrap()
        );

        // The guest has not copied gen1 yet, so a restart stages everything
        // again, beside it.
        let dropin = stage_files(&overlay, &files, &config, false, "gen2", 1000, 1000)
            .unwrap()
            .expect("a pending stage is redone");
        let script = String::from_utf8(dropin.contents).unwrap();
        assert!(script.contains("/sandbox/seed"), "{script}");
        assert!(ext4_image_has_directory(&overlay, "/upper/.openshell-provision/gen2").unwrap());

        // Nothing is staged for a sandbox without files.
        assert!(
            stage_files(&overlay, &[], &config, true, "gen3", 1000, 1000)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn the_dropin_refuses_to_replace_a_directory_with_a_file() {
        let guest = tempfile::tempdir().unwrap();
        let root = guest.path();
        fs::create_dir_all(root.join(".openshell-provision/g")).unwrap();
        fs::write(root.join(".openshell-provision/g/0"), "x").unwrap();
        fs::create_dir_all(root.join("etc/conf")).unwrap();
        let file = resolved("/etc/conf", FileKind::File, false);
        let script = render_dropin("g", &[&file], 0, 0);
        let script_path = guest.path().join("dropin.sh");
        fs::write(&script_path, script).unwrap();
        let output = std::process::Command::new("sh")
            .arg(&script_path)
            .env("ROOT_PREFIX", root)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("is a directory"));
        assert!(root.join("etc/conf").is_dir());
    }
}
