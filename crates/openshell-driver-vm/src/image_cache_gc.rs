// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! Removal of unused disks from the image cache.
//!
//! Not implemented yet; see the tests.

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const HOUR: Duration = Duration::from_hours(1);
    const CURRENT_BOOT: &str = "sandbox-bootstrap-rootfs-ext4-v6-openshell-0.2.0-guest-aa-";
    const CURRENT_PREP: &str =
        "sandbox-prepared-rootfs-ext4-umoci-v6-openshell-0.2.0-image-account-";

    struct Fixture {
        root: PathBuf,
        prefixes: Vec<String>,
    }

    impl Fixture {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "image-cache-gc-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(root.join("images")).unwrap();
            fs::create_dir_all(root.join("sandboxes")).unwrap();
            Self {
                root,
                prefixes: vec![CURRENT_BOOT.to_string(), CURRENT_PREP.to_string()],
            }
        }

        fn cache(&self) -> PathBuf {
            self.root.join("images")
        }

        fn image(&self, name: &str) -> PathBuf {
            let directory = self.cache().join(name);
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join(ROOTFS_IMAGE), vec![0_u8; 4096]).unwrap();
            fs::write(directory.join("image-config.json"), b"{}").unwrap();
            directory
        }

        fn sandbox(&self, id: &str, identity: &str) {
            let directory = self.root.join("sandboxes").join(id);
            fs::create_dir_all(&directory).unwrap();
            fs::write(
                directory.join(SANDBOX_IMAGE_IDENTITY_FILE),
                format!("{identity}\n"),
            )
            .unwrap();
        }

        /// Run a pass `elapsed` after now (file times are "now").
        fn collect_after(&self, elapsed: Duration) -> Report {
            collect(&Policy {
                cache_root: &self.cache(),
                sandboxes_root: &self.root.join("sandboxes"),
                current_prefixes: &self.prefixes,
                max_idle: 48 * HOUR,
                now: SystemTime::now() + elapsed,
            })
            .unwrap()
        }

        fn exists(&self, name: &str) -> bool {
            self.cache().join(name).exists()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn removed_names(report: &Report) -> Vec<&str> {
        let mut names: Vec<&str> = report.removed.iter().map(|r| r.name.as_str()).collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn other_builds_go_at_once_unless_referenced() {
        let f = Fixture::new();
        let old_boot = "sandbox-bootstrap-rootfs-ext4-v6-openshell-0.1.0-guest-bb-1";
        let old_prep = "sandbox-prepared-rootfs-ext4-umoci-v5-openshell-0.1.0-image-account-1";
        let old_used = "sandbox-prepared-rootfs-ext4-umoci-v5-openshell-0.1.0-image-account-2";
        f.image(old_boot);
        f.image(old_prep);
        f.image(old_used);
        f.sandbox(
            "stopped",
            "sandbox-prepared-rootfs-ext4-umoci-v5:openshell-0.1.0:image-account:2",
        );
        let report = f.collect_after(Duration::ZERO);
        assert_eq!(removed_names(&report), vec![old_boot, old_prep]);
        assert!(
            report
                .removed
                .iter()
                .all(|r| r.other_build && r.bytes >= 4096)
        );
        assert!(f.exists(old_used));
    }

    #[test]
    fn a_version_that_extends_the_current_one_is_another_build() {
        let f = Fixture::new();
        let dev = "sandbox-prepared-rootfs-ext4-umoci-v6-openshell-0.2.0-dev.1-g1-image-account-1";
        f.image(dev);
        assert_eq!(removed_names(&f.collect_after(Duration::ZERO)), vec![dev]);
    }

    #[test]
    fn current_build_entries_go_after_max_idle() {
        let f = Fixture::new();
        let image = format!("{CURRENT_PREP}1");
        f.image(&image);
        assert!(f.collect_after(47 * HOUR).removed.is_empty());
        assert!(f.exists(&image));
        assert_eq!(
            removed_names(&f.collect_after(48 * HOUR)),
            vec![image.as_str()]
        );
        assert!(!f.exists(&image));
    }

    #[test]
    fn last_used_marker_restarts_the_clock() {
        let f = Fixture::new();
        let past = SystemTime::now() - 100 * HOUR;
        let built_long_ago = |name: &str| {
            let directory = f.image(name);
            fs::File::options()
                .write(true)
                .open(directory.join(ROOTFS_IMAGE))
                .unwrap()
                .set_modified(past)
                .unwrap();
        };
        let unmarked = format!("{CURRENT_PREP}1");
        let marked = format!("{CURRENT_PREP}2");
        built_long_ago(&unmarked);
        built_long_ago(&marked);
        mark_used(&f.cache(), &marked, SystemTime::now()).unwrap();

        let report = f.collect_after(Duration::ZERO);
        assert_eq!(removed_names(&report), vec![unmarked.as_str()]);
        assert!(!report.removed[0].other_build);
        assert!(f.exists(&marked));
    }

    #[test]
    fn referenced_and_current_bootstrap_never_expire() {
        let f = Fixture::new();
        let used = format!("{CURRENT_PREP}1");
        let boot = format!("{CURRENT_BOOT}1");
        let old_boot = format!("{CURRENT_BOOT}2");
        f.image(&used);
        f.image(&boot);
        f.image(&old_boot);
        f.sandbox("a", &used);
        record_current_bootstrap(&f.cache(), &boot).unwrap();
        let report = f.collect_after(1000 * HOUR);
        assert_eq!(removed_names(&report), vec![old_boot.as_str()]);
        assert_eq!(report.kept, 2);
    }

    #[test]
    fn non_entries_are_left_alone() {
        let f = Fixture::new();
        for name in ["preparations", "overlay-templates", "x.staging-1-2"] {
            f.image(name);
        }
        fs::create_dir_all(f.cache().join("no-rootfs")).unwrap();
        fs::write(f.cache().join("preparation.lock"), b"").unwrap();
        let report = f.collect_after(1000 * HOUR);
        assert!(report.removed.is_empty(), "{report:?}");
        for name in [
            "preparations",
            "overlay-templates",
            "x.staging-1-2",
            "no-rootfs",
        ] {
            assert!(f.exists(name), "{name}");
        }
    }

    #[test]
    fn interrupted_removals_are_finished() {
        let f = Fixture::new();
        f.image(".gc-leftover");
        f.collect_after(Duration::ZERO);
        assert!(!f.exists(".gc-leftover"));
    }

    #[test]
    fn unreadable_references_abort_the_pass() {
        let f = Fixture::new();
        let image = "sandbox-bootstrap-rootfs-ext4-v6-openshell-0.1.0-guest-bb-1";
        f.image(image);
        let state = f.root.join("sandboxes").join("broken");
        fs::create_dir_all(state.join(SANDBOX_IMAGE_IDENTITY_FILE)).unwrap();
        assert!(
            collect(&Policy {
                cache_root: &f.cache(),
                sandboxes_root: &f.root.join("sandboxes"),
                current_prefixes: &f.prefixes,
                max_idle: HOUR,
                now: SystemTime::now(),
            })
            .is_err()
        );
        assert!(f.exists(image));
    }

    #[test]
    fn markers_ignore_unsafe_names() {
        let f = Fixture::new();
        mark_used(&f.cache(), "../sandboxes", SystemTime::now()).unwrap();
        assert!(!f.root.join("sandboxes").join(LAST_USED_FILE).exists());
        fs::write(f.cache().join(CURRENT_BOOTSTRAP_FILE), "../x\n").unwrap();
        assert_eq!(read_current_bootstrap(&f.cache()).unwrap(), None);
    }

    #[test]
    fn sanitize_matches_the_cache_layout() {
        assert_eq!(
            sanitize_identity("sha256:abc/def@ghi"),
            "sha256-abc-def-ghi"
        );
    }
}
