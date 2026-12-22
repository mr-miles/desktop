// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! Where sandbox images come from.
//!
//! Not implemented yet; see the tests.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_host_needs_a_dot_or_port_before_the_first_slash() {
        for name in [
            "192.168.1.239:5000/app:latest",
            "ghcr.io/org/app:1.0",
            "localhost:5000/app",
            "docker.io/library/ubuntu:24.04",
            "registry.example.com/app@sha256:abc",
        ] {
            assert!(image_ref_has_registry_host(name), "{name}");
        }
        for name in [
            "app",
            "app:latest",
            "app@sha256:abc",
            "myuser/app:latest",
            "localhost/my-image:latest",
            "openshell/sandbox-from:123",
        ] {
            assert!(!image_ref_has_registry_host(name), "{name}");
        }
    }

    #[test]
    fn docker_hub_name_adds_library_for_official_images() {
        assert_eq!(
            docker_hub_name("ubuntu:24.04"),
            "docker.io/library/ubuntu:24.04"
        );
        assert_eq!(docker_hub_name("myuser/app"), "docker.io/myuser/app");
    }

    #[test]
    fn parse_accepts_modes_and_socket_forms() {
        let config = LocalImageSourceConfig::parse(" Podman ", Some("unix:///tmp/p.sock")).unwrap();
        assert_eq!(config.mode, LocalImageSourceMode::Podman);
        assert_eq!(config.socket, Some(PathBuf::from("/tmp/p.sock")));

        let config = LocalImageSourceConfig::parse("docker", Some("/tmp/d.sock")).unwrap();
        assert_eq!(config.socket, Some(PathBuf::from("/tmp/d.sock")));

        let config = LocalImageSourceConfig::parse("off", Some("  ")).unwrap();
        assert_eq!(
            config,
            LocalImageSourceConfig {
                mode: LocalImageSourceMode::Off,
                socket: None,
            }
        );
    }

    #[test]
    fn parse_rejects_bad_values() {
        for (mode, socket, expected) in [
            ("dockr", None, "must be auto, docker, podman or off"),
            ("off", Some("/tmp/d.sock"), "unset one of them"),
            ("docker", Some("tcp://127.0.0.1:2375"), "unix:// URL"),
            ("docker", Some("ssh://host"), "unix:// URL"),
            ("podman", Some("podman.sock"), "absolute path"),
            ("podman", Some("unix://podman.sock"), "absolute path"),
        ] {
            let err = LocalImageSourceConfig::parse(mode, socket).unwrap_err();
            assert!(err.contains(expected), "{mode} {socket:?}: {err}");
        }
    }

    #[test]
    fn socket_candidates_follow_the_mode() {
        let xdg = Some(OsStr::new("/run/user/1000"));
        let candidates = |mode: &str, socket: Option<&str>, xdg: Option<&OsStr>| {
            LocalImageSourceConfig::parse(mode, socket)
                .unwrap()
                .socket_candidates_for(xdg, 1000)
        };
        let paths = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<Vec<_>>();

        assert_eq!(
            candidates("auto", None, xdg),
            paths(&["/var/run/docker.sock", "/run/user/1000/podman/podman.sock"])
        );
        assert_eq!(
            candidates("podman", None, Some(OsStr::new("/xdg"))),
            paths(&[
                "/xdg/podman/podman.sock",
                "/run/user/1000/podman/podman.sock"
            ])
        );
        assert_eq!(
            candidates("podman", None, None),
            paths(&["/run/user/1000/podman/podman.sock"])
        );
        assert_eq!(
            candidates("docker", None, xdg),
            paths(&["/var/run/docker.sock"])
        );
        assert_eq!(
            candidates("auto", Some("/tmp/x.sock"), xdg),
            paths(&["/tmp/x.sock"])
        );
        assert!(candidates("off", None, xdg).is_empty());
    }

    #[test]
    fn config_defaults_to_auto_when_absent_from_worker_json() {
        let config: LocalImageSourceConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(config, LocalImageSourceConfig::default());
        assert_eq!(config.mode, LocalImageSourceMode::Auto);
    }

    #[test]
    fn strict_is_off_unless_asked_for() {
        assert!(!LocalImageSourceConfig::default().strict);
        assert!(!LocalImageSourceConfig::parse("auto", None).unwrap().strict);
        let config: LocalImageSourceConfig = serde_json::from_str("{}").unwrap();
        assert!(!config.strict, "a worker request without the field is not strict");
        assert!(LocalImageSourceConfig::default().with_strict(true).strict);
    }

    #[test]
    fn a_name_is_routed_by_its_host_only_when_strict() {
        let strict = LocalImageSourceConfig::default().with_strict(true);
        let lenient = LocalImageSourceConfig::default();

        // Strict: a registry host means the registry, never the engine; no host
        // means the engine, never the registry.
        assert_eq!(strict.route("ghcr.io/org/app:1"), ImageRoute::RegistryOnly);
        assert_eq!(strict.route("app:latest"), ImageRoute::EngineOnly);
        assert_eq!(strict.route("localhost/app"), ImageRoute::EngineOnly);

        // Otherwise the engine is asked first and the registry is the fallback,
        // whatever the name.
        for name in ["ghcr.io/org/app:1", "app:latest", "localhost/app"] {
            assert_eq!(lenient.route(name), ImageRoute::EngineThenRegistry, "{name}");
        }
    }

    #[test]
    fn strict_with_local_images_off_leaves_hostless_names_unresolvable() {
        let config = LocalImageSourceConfig::parse("off", None)
            .unwrap()
            .with_strict(true);
        assert_eq!(config.route("app:latest"), ImageRoute::EngineOnly);
        assert!(config.socket_candidates().is_empty());
    }
}
