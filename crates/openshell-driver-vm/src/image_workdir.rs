// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! The working directory a container image declares (`WORKDIR`).
//!
//! Not implemented yet; see the tests.

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt as _, symlink};
    use std::path::Path;
    use std::process::{Command, Output};

    #[test]
    fn a_workdir_is_normalized() {
        for (raw, expected) in [
            ("/app", Some("/app")),
            ("/app/", Some("/app")),
            ("//a/./b//", Some("/a/b")),
            ("", None),
            ("/", None),
            ("///", None),
        ] {
            assert_eq!(normalize_working_dir(raw).unwrap().as_deref(), expected, "{raw:?}");
        }
    }

    #[test]
    fn a_workdir_the_guest_could_not_use_is_refused() {
        for raw in [
            "app",
            "./app",
            "/a/../b",
            "/a\nb",
            "/a\rb",
            "/a\0b",
            "/proc",
            "/proc/self",
            "/sys/kernel",
            "/dev",
            "/opt/openshell",
            "/opt/openshell/bin",
            "/.openshell",
            "/.openshell-bootstrap/x",
        ] {
            assert!(normalize_working_dir(raw).is_err(), "{raw:?}");
        }
        // A reserved name is only reserved as a whole path component.
        assert_eq!(
            normalize_working_dir("/procs").unwrap().as_deref(),
            Some("/procs")
        );
    }

    #[test]
    fn the_operators_default_must_be_a_directory_below_root() {
        assert_eq!(validate_default_working_dir("/sandbox/").unwrap(), "/sandbox");
        assert!(validate_default_working_dir("/").is_err());
        assert!(validate_default_working_dir("").is_err());
        assert!(validate_default_working_dir("sandbox").is_err());
    }

    #[test]
    fn the_workdir_comes_from_an_oci_image_configuration() {
        let blob = br#"{"architecture":"amd64","config":{"Env":["A=b"],"WorkingDir":"/go/src/app/"}}"#;
        assert_eq!(
            oci_config_working_dir(blob).unwrap().as_deref(),
            Some("/go/src/app")
        );
    }

    #[test]
    fn an_image_that_declares_no_usable_workdir_declares_none() {
        for blob in [
            &b"{}"[..],
            br#"{"config":{}}"#,
            br#"{"config":{"WorkingDir":""}}"#,
            br#"{"config":{"WorkingDir":"/"}}"#,
            br#"{"config":{"WorkingDir":null}}"#,
            // The image is untrusted: a directory the guest cannot use is dropped,
            // not an error that stops the sandbox from starting.
            br#"{"config":{"WorkingDir":"relative"}}"#,
            br#"{"config":{"WorkingDir":"/proc/1"}}"#,
        ] {
            assert_eq!(oci_config_working_dir(blob).unwrap(), None);
        }
        assert!(oci_config_working_dir(b"not json").is_err());
    }

    #[test]
    fn the_image_workdir_wins_over_the_operators_default() {
        assert_eq!(
            effective_working_dir(Some("/app"), Some("/sandbox")).as_deref(),
            Some("/app")
        );
        assert_eq!(
            effective_working_dir(None, Some("/sandbox")).as_deref(),
            Some("/sandbox")
        );
        assert_eq!(effective_working_dir(None, None), None);
    }

    #[test]
    fn the_default_links_to_the_image_workdir_unless_one_contains_the_other() {
        assert_eq!(
            default_link(Some("/sandbox"), Some("/app")).as_deref(),
            Some("/sandbox")
        );
        assert_eq!(default_link(Some("/sandbox"), Some("/sandbox")), None);
        assert_eq!(default_link(Some("/sandbox"), Some("/sandbox/app")), None);
        assert_eq!(default_link(Some("/a/b"), Some("/a")), None);
        assert_eq!(default_link(None, Some("/app")), None);
        assert_eq!(default_link(Some("/sandbox"), None), None);
        // A shared prefix that is not a path component is no containment.
        assert_eq!(
            default_link(Some("/sandbox"), Some("/sandboxes")).as_deref(),
            Some("/sandbox")
        );
    }

    #[test]
    fn a_cache_entry_remembers_its_workdir() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_cached(dir.path()).unwrap(), None, "no record, no workdir");

        write_cached(dir.path(), Some("/go/src/app")).unwrap();
        assert_eq!(
            read_cached(dir.path()).unwrap().as_deref(),
            Some("/go/src/app")
        );

        write_cached(dir.path(), None).unwrap();
        assert_eq!(read_cached(dir.path()).unwrap(), None);
    }

    #[test]
    fn a_tampered_cache_record_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(IMAGE_WORKDIR_FILE), "/proc/1").unwrap();
        assert!(read_cached(dir.path()).is_err());
    }

    // The drop-in runs as the guest's init does: executed, with ROOT_PREFIX
    // naming the workload's root. Here that root is a temporary directory and
    // the sandbox account is the current user, so `chown` has nothing to refuse.
    fn guest_root() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("etc")).unwrap();
        let uid = rustix::process::geteuid().as_raw();
        let gid = rustix::process::getegid().as_raw();
        fs::write(
            root.path().join("etc/passwd"),
            format!(
                "root:x:0:0:root:/root:/bin/sh\n\
                 sandbox:x:{uid}:{gid}:OpenShell Sandbox:/sandbox:/bin/sh\n"
            ),
        )
        .unwrap();
        root
    }

    fn run_dropin(root: &Path, workdir: &str, link: Option<&str>) -> Output {
        let script = root.join("dropin.sh");
        fs::write(&script, guest_dropin(workdir, link)).unwrap();
        Command::new("sh")
            .arg(&script)
            .env("ROOT_PREFIX", root)
            .output()
            .unwrap()
    }

    fn passwd_home(root: &Path) -> String {
        fs::read_to_string(root.join("etc/passwd"))
            .unwrap()
            .lines()
            .find_map(|line| {
                let fields: Vec<_> = line.split(':').collect();
                (fields[0] == "sandbox").then(|| fields[5].to_string())
            })
            .unwrap()
    }

    #[test]
    fn the_dropin_creates_the_workdir_for_the_sandbox_account() {
        let root = guest_root();
        let output = run_dropin(root.path(), "/srv/app/work", None);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

        let created = root.path().join("srv/app/work");
        let meta = fs::metadata(&created).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.uid(), rustix::process::geteuid().as_raw());
        assert_eq!(meta.mode() & 0o700, 0o700);
        assert_eq!(passwd_home(root.path()), "/srv/app/work");
    }

    #[test]
    fn the_dropin_keeps_what_the_image_put_in_the_workdir() {
        let root = guest_root();
        fs::create_dir_all(root.path().join("app")).unwrap();
        fs::write(root.path().join("app/main.py"), "print(1)").unwrap();
        let output = run_dropin(root.path(), "/app", None);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(
            fs::read_to_string(root.path().join("app/main.py")).unwrap(),
            "print(1)"
        );
    }

    #[test]
    fn the_dropin_does_not_follow_a_symlink_on_the_path() {
        let root = guest_root();
        fs::create_dir_all(root.path().join("elsewhere")).unwrap();
        symlink("/elsewhere", root.path().join("app")).unwrap();
        let output = run_dropin(root.path(), "/app/work", None);
        assert!(!output.status.success());
        assert!(
            !root.path().join("elsewhere/work").exists(),
            "nothing is created through the link"
        );
    }

    #[test]
    fn the_dropin_refuses_a_workdir_that_is_a_file() {
        let root = guest_root();
        fs::write(root.path().join("app"), "x").unwrap();
        assert!(!run_dropin(root.path(), "/app", None).status.success());
    }

    #[test]
    fn the_dropin_leaves_an_images_own_sandbox_account_alone() {
        let root = guest_root();
        let uid = rustix::process::geteuid().as_raw();
        let gid = rustix::process::getegid().as_raw();
        fs::write(
            root.path().join("etc/passwd"),
            format!("sandbox:x:{uid}:{gid}:Image Owner:/home/sandbox:/bin/bash\n"),
        )
        .unwrap();
        let output = run_dropin(root.path(), "/app", None);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(passwd_home(root.path()), "/home/sandbox");
    }

    #[test]
    fn the_dropin_links_the_default_to_the_workdir() {
        let root = guest_root();
        // The guest's init leaves an empty /sandbox behind.
        fs::create_dir_all(root.path().join("sandbox")).unwrap();
        let output = run_dropin(root.path(), "/app", Some("/sandbox"));
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(
            fs::read_link(root.path().join("sandbox")).unwrap(),
            Path::new("/app")
        );
    }

    #[test]
    fn the_dropin_does_not_replace_a_default_the_image_filled() {
        let root = guest_root();
        fs::create_dir_all(root.path().join("sandbox")).unwrap();
        fs::write(root.path().join("sandbox/keep"), "x").unwrap();
        let output = run_dropin(root.path(), "/app", Some("/sandbox"));
        assert!(output.status.success(), "a refused link is only a warning");
        assert!(root.path().join("sandbox/keep").exists());
        assert!(!fs::symlink_metadata(root.path().join("sandbox")).unwrap().file_type().is_symlink());
    }

    #[test]
    fn a_path_with_quotes_cannot_break_out_of_the_script() {
        let root = guest_root();
        let marker = root.path().join("pwned");
        let hostile = format!("/a'; touch {}; echo '", marker.display());
        let output = run_dropin(root.path(), &hostile, None);
        assert!(!marker.exists(), "{}", String::from_utf8_lossy(&output.stderr));
    }
}
