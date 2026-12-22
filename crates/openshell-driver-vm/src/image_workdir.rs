// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! The working directory a container image declares (`WORKDIR`).
//!
//! A container runtime starts the workload in the image's `WorkingDir`. The VM
//! driver unpacks the image into a disk and starts every workload in a fixed
//! `/sandbox`. This module reads the setting from the OCI image configuration,
//! keeps it beside the prepared disk, and builds the guest init drop-in that
//! prepares the directory.
//!
//! The image is untrusted input: a working directory the guest could not use is
//! dropped, and the directory is created without following symlinks.

use std::io;
use std::path::Path;

/// File beside a prepared image disk that holds its working directory. An
/// image that declares none has no file.
pub const IMAGE_WORKDIR_FILE: &str = "image-workdir";

/// Name of the guest init drop-in that prepares the working directory. The
/// `05-` prefix runs it before drop-ins that might use the directory.
pub const GUEST_DROPIN_NAME: &str = "05-image-workdir.sh";

/// Directories the guest owns or mounts over. An image cannot make these the
/// workload's working directory.
const RESERVED_WORKDIRS: &[&str] = &[
    "/proc",
    "/sys",
    "/dev",
    "/opt/openshell",
    "/.openshell",
    "/.openshell-bootstrap",
];

/// Validate and normalize a working directory.
///
/// Returns `Ok(None)` for an empty value or `/`: the workload then starts in
/// `/` without that directory being made writable.
pub fn normalize_working_dir(raw: &str) -> Result<Option<String>, String> {
    let raw = raw.trim_end_matches('/');
    if raw.is_empty() {
        return Ok(None);
    }
    if !raw.starts_with('/') {
        return Err(format!("WORKDIR is not absolute: {raw:?}"));
    }
    if raw.contains(['\0', '\n', '\r']) {
        return Err("WORKDIR contains a control character".to_string());
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("WORKDIR contains '..': {raw:?}")),
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let normalized = format!("/{}", parts.join("/"));
    for reserved in RESERVED_WORKDIRS {
        if normalized == *reserved || normalized.starts_with(&format!("{reserved}/")) {
            return Err(format!("WORKDIR {normalized} is reserved by the guest"));
        }
    }
    Ok(Some(normalized))
}

/// Validate the operator's default working directory and return it normalized.
/// Unlike an image's, a bad one is an error, and `/` is not a usable default.
pub fn validate_default_working_dir(raw: &str) -> Result<String, String> {
    normalize_working_dir(raw)?
        .ok_or_else(|| format!("default workdir must be a directory below /, got {raw:?}"))
}

/// The working directory an OCI image configuration blob declares. A value the
/// guest could not use counts as none; a blob that is not JSON is an error.
pub fn oci_config_working_dir(blob: &[u8]) -> Result<Option<String>, String> {
    #[derive(serde::Deserialize)]
    struct Document {
        #[serde(default)]
        config: Option<Section>,
    }
    #[derive(serde::Deserialize)]
    struct Section {
        #[serde(rename = "WorkingDir", default)]
        working_dir: Option<String>,
    }
    let document: Document = serde_json::from_slice(blob)
        .map_err(|error| format!("parse OCI image configuration: {error}"))?;
    Ok(document
        .config
        .and_then(|config| config.working_dir)
        .and_then(|raw| normalize_working_dir(&raw).ok().flatten()))
}

/// The directory the workload starts in: the image's, else the operator's default.
pub fn effective_working_dir(image: Option<&str>, default: Option<&str>) -> Option<String> {
    image.or(default).map(ToString::to_string)
}

/// The path the guest should make a symlink to the working directory: the
/// operator's default, when the image chose a different one. None when either
/// contains the other, as the link would then hide the working directory or
/// point into itself. Both paths are already normalized.
pub fn default_link(default: Option<&str>, workdir: Option<&str>) -> Option<String> {
    let (link, workdir) = (default?, workdir?);
    let contains =
        |outer: &str, inner: &str| inner == outer || inner.starts_with(&format!("{outer}/"));
    (!contains(link, workdir) && !contains(workdir, link)).then(|| link.to_string())
}

/// Record an image's working directory in its cache directory (`None` removes
/// the record). Call it before the disk is published: a published disk is what
/// makes the entry a cache hit.
pub fn write_cached(cache_dir: &Path, workdir: Option<&str>) -> io::Result<()> {
    let path = cache_dir.join(IMAGE_WORKDIR_FILE);
    let Some(workdir) = workdir else {
        return match std::fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    };
    let staged = cache_dir.join(format!("{IMAGE_WORKDIR_FILE}.tmp-{}", std::process::id()));
    std::fs::write(&staged, workdir)?;
    std::fs::rename(&staged, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })
}

/// The working directory recorded in a cache directory. No record, as for a
/// rootfs archive or an image that declares none, means none. The value is
/// validated again: the cache is on disk, not trusted.
pub fn read_cached(cache_dir: &Path) -> Result<Option<String>, String> {
    let path = cache_dir.join(IMAGE_WORKDIR_FILE);
    match std::fs::read_to_string(&path) {
        Ok(contents) => normalize_working_dir(contents.trim_end_matches('\n')),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

/// Quote `value` as one shell word.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// The guest init drop-in that prepares `workdir` and, when `link` is set,
/// makes `link` a symlink to it.
///
/// The guest's init executes drop-ins from the driver's own config directory,
/// after the sandbox account exists and before the supervisor starts, with
/// `ROOT_PREFIX` naming the workload's root.
pub fn guest_dropin(workdir: &str, link: Option<&str>) -> String {
    let workdir = shell_quote(workdir);
    let link = shell_quote(link.unwrap_or(""));
    format!(
        r#"#!/bin/sh
# Written by the VM driver: prepare the image's WORKDIR for the sandbox account.
set -eu

root="${{ROOT_PREFIX:-}}"
workdir={workdir}
link={link}

fail() {{
    echo "openshell-vm-init: $*" >&2
    exit 1
}}
warn() {{
    echo "openshell-vm-init: WARN: $*" >&2
}}

# The sandbox account's uid:gid, as the guest init settled it.
owner="$(awk -F: '$1 == "sandbox" {{ print $3 ":" $4; exit }}' "$root/etc/passwd" 2>/dev/null || true)"
[ -n "$owner" ] || owner=1000:1000

# Walk the path one component at a time without following symlinks, so an
# image cannot redirect the directory onto another guest path.
path="$root"
old_ifs="$IFS"
IFS=/
set -f
set -- ${{workdir#/}}
set +f
IFS="$old_ifs"
for component in "$@"; do
    [ -n "$component" ] || continue
    path="$path/$component"
    if [ -L "$path" ]; then
        fail "image WORKDIR $workdir traverses symlink ${{path#"$root"}}"
    fi
    if [ ! -e "$path" ]; then
        mkdir "$path" && chown "$owner" "$path" || fail "failed to create image WORKDIR $workdir"
    elif [ ! -d "$path" ]; then
        fail "image WORKDIR $workdir is not a directory"
    fi
done

current="$(stat -c '%u:%g' "$path" 2>/dev/null || true)"
if [ "$current" != "$owner" ]; then
    chown -R "$owner" "$path" || fail "failed to hand image WORKDIR $workdir to $owner"
fi
chmod u+rwx "$path"

# Point the sandbox account's home at the workdir, matching the HOME the
# supervisor gives the workload. Only the account OpenShell created is changed;
# an image's own sandbox account keeps its home.
passwd="$root/etc/passwd"
if [ -f "$passwd" ]; then
    awk -F: -v OFS=: -v home="$workdir" \
        '$1 == "sandbox" && $5 == "OpenShell Sandbox" {{ $6 = home }} {{ print }}' \
        "$passwd" >"$passwd.openshell" || {{ rm -f "$passwd.openshell"; fail "failed to set the sandbox account's home"; }}
    mv "$passwd.openshell" "$passwd"
fi

# Make the operator's default directory a symlink to the workdir, so tools that
# expect the default find the workload's files. Best effort: an empty directory
# (the image's, or one the init left) is replaced; anything else belongs to the
# image and is left alone.
if [ -n "$link" ]; then
    lpath="$root"
    parent="${{link%/*}}"
    if [ -n "$parent" ]; then
        old_ifs="$IFS"
        IFS=/
        set -f
        set -- ${{parent#/}}
        set +f
        IFS="$old_ifs"
        for component in "$@"; do
            [ -n "$component" ] || continue
            lpath="$lpath/$component"
            if [ -L "$lpath" ] || {{ [ -e "$lpath" ] && [ ! -d "$lpath" ]; }}; then
                warn "not linking $link to $workdir: ${{lpath#"$root"}} is not a plain directory"
                exit 0
            fi
            [ -d "$lpath" ] || mkdir "$lpath"
        done
    fi
    lpath="$lpath/${{link##*/}}"
    if [ -L "$lpath" ]; then
        [ "$(readlink "$lpath")" = "$workdir" ] || warn "not linking $link to $workdir: it already links to $(readlink "$lpath")"
        exit 0
    fi
    if [ -d "$lpath" ] && ! rmdir "$lpath" 2>/dev/null; then
        warn "not linking $link to $workdir: the image's $link is not empty"
        exit 0
    fi
    if [ -e "$lpath" ]; then
        warn "not linking $link to $workdir: $link is not a directory"
        exit 0
    fi
    ln -s "$workdir" "$lpath" || warn "failed to link $link to $workdir"
fi
"#
    )
}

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
            assert_eq!(
                normalize_working_dir(raw).unwrap().as_deref(),
                expected,
                "{raw:?}"
            );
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
        assert_eq!(
            validate_default_working_dir("/sandbox/").unwrap(),
            "/sandbox"
        );
        assert!(validate_default_working_dir("/").is_err());
        assert!(validate_default_working_dir("").is_err());
        assert!(validate_default_working_dir("sandbox").is_err());
    }

    #[test]
    fn the_workdir_comes_from_an_oci_image_configuration() {
        let blob =
            br#"{"architecture":"amd64","config":{"Env":["A=b"],"WorkingDir":"/go/src/app/"}}"#;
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
        assert_eq!(
            read_cached(dir.path()).unwrap(),
            None,
            "no record, no workdir"
        );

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
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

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
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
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
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(passwd_home(root.path()), "/home/sandbox");
    }

    #[test]
    fn the_dropin_links_the_default_to_the_workdir() {
        let root = guest_root();
        // The guest's init leaves an empty /sandbox behind.
        fs::create_dir_all(root.path().join("sandbox")).unwrap();
        let output = run_dropin(root.path(), "/app", Some("/sandbox"));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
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
        assert!(
            !fs::symlink_metadata(root.path().join("sandbox"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn a_path_with_quotes_cannot_break_out_of_the_script() {
        let root = guest_root();
        let marker = root.path().join("pwned");
        let hostile = format!("/a'; touch {}; echo '", marker.display());
        let output = run_dropin(root.path(), &hostile, None);
        assert!(
            !marker.exists(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
