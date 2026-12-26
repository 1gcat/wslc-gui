use serde::{Deserialize, Serialize};
use wslc_driver::EngineCapabilities;

use crate::compose::parser::{ComposeMountType, ComposeProjectRecord, is_builtin_network};
use crate::compose::planner::topological_order;

/// Severity classification produced by Compose Compatibility Review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewSeverity {
    Supported,
    Approximated,
    Ignored,
    Blocked,
}

/// Single Compatibility Review finding. Messages must never contain secret
/// values from `environment`, `env_file`, or `build.args`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItem {
    pub severity: ReviewSeverity,
    pub scope: String,
    pub key: String,
    pub message: String,
}

/// Aggregate result of evaluating a Compose project against `EngineCapabilities`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityReview {
    pub items: Vec<ReviewItem>,
    pub has_blockers: bool,
}

impl CompatibilityReview {
    fn push(
        &mut self,
        severity: ReviewSeverity,
        scope: impl Into<String>,
        key: impl Into<String>,
        message: impl Into<String>,
    ) {
        if severity == ReviewSeverity::Blocked {
            self.has_blockers = true;
        }
        self.items.push(ReviewItem {
            severity,
            scope: scope.into(),
            key: key.into(),
            message: message.into(),
        });
    }
}

/// Evaluates a parsed [`ComposeProjectRecord`] against the active engine's
/// runtime [`EngineCapabilities`] without exposing any raw secret values.
#[must_use]
pub fn review_project(
    project: &ComposeProjectRecord,
    caps: &EngineCapabilities,
) -> CompatibilityReview {
    let mut review = CompatibilityReview::default();
    let spec = &project.spec;

    if spec.services.is_empty() {
        review.push(
            ReviewSeverity::Blocked,
            "project",
            "services",
            "compose project defines no services",
        );
    }

    for key in &spec.unknown_keys {
        review.push(
            ReviewSeverity::Ignored,
            "project",
            key.clone(),
            format!("unknown top-level key `{key}` will be ignored"),
        );
    }

    for warning in &spec.warnings {
        review.push(
            ReviewSeverity::Ignored,
            warning.scope.clone(),
            warning.key.clone(),
            warning.message.clone(),
        );
    }

    // Check top-level networks.
    for (net_name, net) in &spec.networks {
        let scope = format!("networks.{net_name}");
        if net.enable_ipv6 {
            let (sev, msg) = if caps.supports_network_ipv6() {
                (
                    ReviewSeverity::Supported,
                    "network IPv6 flag (--ipv6) is supported by wslc",
                )
            } else {
                (
                    ReviewSeverity::Approximated,
                    "wslc does not advertise --ipv6 on network create; IPv6 setting will be skipped",
                )
            };
            review.push(sev, scope.clone(), "enable_ipv6", msg);
        }
        for unknown in &net.unknown_keys {
            review.push(
                ReviewSeverity::Ignored,
                scope.clone(),
                unknown.clone(),
                format!("unknown network key `{unknown}` will be ignored"),
            );
        }
    }

    // Check top-level volumes.
    for (vol_name, vol) in &spec.volumes {
        let scope = format!("volumes.{vol_name}");
        for unknown in &vol.unknown_keys {
            review.push(
                ReviewSeverity::Ignored,
                scope.clone(),
                unknown.clone(),
                format!("unknown volume key `{unknown}` will be ignored"),
            );
        }
    }

    // Check dependency ordering and cycles.
    for (svc_name, svc) in &spec.services {
        for dep in svc.depends_on.keys() {
            if !spec.services.contains_key(dep) {
                review.push(
                    ReviewSeverity::Blocked,
                    format!("services.{svc_name}"),
                    "depends_on",
                    format!("service `{svc_name}` depends on undefined service `{dep}`"),
                );
            }
        }
    }
    if let Err(err) = topological_order(spec) {
        let msg = err.to_string();
        if msg.to_ascii_lowercase().contains("cycle") {
            review.push(ReviewSeverity::Blocked, "project", "depends_on", msg);
        }
    }

    // Check each service.
    for (svc_name, svc) in &spec.services {
        let scope = format!("services.{svc_name}");

        if svc.image.is_none() && svc.build.is_none() {
            review.push(
                ReviewSeverity::Blocked,
                scope.clone(),
                "image",
                format!("service `{svc_name}` must specify either `image` or `build`"),
            );
        } else {
            if svc.image.is_some() {
                review.push(
                    ReviewSeverity::Supported,
                    scope.clone(),
                    "image",
                    "image reference configured",
                );
            }
            if let Some(build) = &svc.build {
                review.push(
                    ReviewSeverity::Supported,
                    scope.clone(),
                    "build",
                    format!(
                        "build context resolved ({} build arg(s) configured)",
                        build.args.len()
                    ),
                );
            }
        }

        if !svc.environment.is_empty() {
            review.push(
                ReviewSeverity::Supported,
                scope.clone(),
                "environment",
                format!(
                    "{} environment variable(s) configured (values redacted)",
                    svc.environment.len()
                ),
            );
        }

        if !svc.env_files.is_empty() {
            review.push(
                ReviewSeverity::Supported,
                scope.clone(),
                "env_file",
                format!(
                    "{} env_file path(s) configured (contents redacted)",
                    svc.env_files.len()
                ),
            );
        }

        // Validate referenced networks.
        for net_name in svc.networks.keys() {
            if !is_builtin_network(net_name) && !spec.networks.contains_key(net_name) {
                review.push(
                    ReviewSeverity::Blocked,
                    scope.clone(),
                    "networks",
                    format!("service `{svc_name}` references undefined network `{net_name}`"),
                );
            }
        }

        // Validate mounts and relative host binds.
        for mount in &svc.volumes {
            match mount.mount_type {
                ComposeMountType::Bind => match &mount.source {
                    None => review.push(
                        ReviewSeverity::Blocked,
                        scope.clone(),
                        "volumes",
                        format!("bind mount to `{}` is missing host source", mount.target),
                    ),
                    Some(src) if mount.relative_host_resolved => review.push(
                        ReviewSeverity::Supported,
                        scope.clone(),
                        "volumes",
                        format!("relative bind path resolved to host path `{src}`"),
                    ),
                    Some(_) => review.push(
                        ReviewSeverity::Supported,
                        scope.clone(),
                        "volumes",
                        format!("bind mount to `{}` configured", mount.target),
                    ),
                },
                ComposeMountType::Volume => {
                    if let Some(vol_name) = &mount.source
                        && !spec.volumes.contains_key(vol_name)
                    {
                        review.push(
                            ReviewSeverity::Blocked,
                            scope.clone(),
                            "volumes",
                            format!(
                                "service `{svc_name}` references undefined volume `{vol_name}`"
                            ),
                        );
                    } else if !caps.supports_flag("container create", "mount")
                        && !mount.ignored_options.is_empty()
                    {
                        review.push(
                            ReviewSeverity::Approximated,
                            scope.clone(),
                            "volumes",
                            format!(
                                "wslc does not advertise --mount; volume `{}` falls back to -v",
                                mount.target
                            ),
                        );
                    }
                }
                ComposeMountType::Tmpfs => {
                    let (sev, msg) = if caps.supports_flag("container create", "mount")
                        || caps.supports_flag("container create", "tmpfs")
                    {
                        (
                            ReviewSeverity::Supported,
                            format!("tmpfs mount `{}` is supported", mount.target),
                        )
                    } else {
                        (
                            ReviewSeverity::Approximated,
                            format!(
                                "wslc does not advertise --mount/--tmpfs for `{}`",
                                mount.target
                            ),
                        )
                    };
                    review.push(sev, scope.clone(), "volumes", msg);
                }
            }
        }

        // Capability-gated `wslc container create` flags (matches ComposeEngine::execute_plan).
        check_cap_flag(
            &mut review,
            &scope,
            "restart",
            svc.restart.is_some(),
            caps.supports_flag("container create", "restart"),
            "restart policy (--restart)",
        );
        check_cap_flag(
            &mut review,
            &scope,
            "stop_grace_period",
            svc.stop_grace_period.is_some(),
            caps.supports_flag("container create", "stop-timeout"),
            "stop grace period (--stop-timeout)",
        );
        check_cap_flag(
            &mut review,
            &scope,
            "cap_add",
            !svc.cap_add.is_empty(),
            caps.supports_flag("container create", "cap-add"),
            "Linux capabilities add (--cap-add)",
        );
        check_cap_flag(
            &mut review,
            &scope,
            "cap_drop",
            !svc.cap_drop.is_empty(),
            caps.supports_flag("container create", "cap-drop"),
            "Linux capabilities drop (--cap-drop)",
        );
        check_cap_flag(
            &mut review,
            &scope,
            "cpus",
            svc.cpus.is_some(),
            caps.supports_flag("container create", "cpus"),
            "CPU limit (--cpus)",
        );
        check_cap_flag(
            &mut review,
            &scope,
            "mem_limit",
            svc.mem_limit.is_some(),
            caps.supports_flag("container create", "memory"),
            "memory limit (--memory)",
        );
        check_cap_flag(
            &mut review,
            &scope,
            "shm_size",
            svc.shm_size.is_some(),
            caps.supports_flag("container create", "shm-size"),
            "shared memory size (--shm-size)",
        );
        check_cap_flag(
            &mut review,
            &scope,
            "ulimits",
            !svc.ulimits.is_empty(),
            caps.supports_flag("container create", "ulimit"),
            "ulimits (--ulimit)",
        );
        check_cap_flag(
            &mut review,
            &scope,
            "tmpfs",
            !svc.tmpfs.is_empty(),
            caps.supports_flag("container create", "tmpfs"),
            "tmpfs mounts (--tmpfs)",
        );
        if let Some(hc) = &svc.healthcheck {
            check_cap_flag(
                &mut review,
                &scope,
                "healthcheck.start_interval",
                hc.start_interval.is_some(),
                caps.supports_flag("container create", "health-start-interval"),
                "healthcheck start interval (--health-start-interval)",
            );
        }

        if !svc.profiles.is_empty() {
            review.push(
                ReviewSeverity::Ignored,
                scope.clone(),
                "profiles",
                format!(
                    "{} profile(s) declared; profile filtering is not yet enforced and this service will be deployed unconditionally",
                    svc.profiles.len()
                ),
            );
        }

        for unknown in &svc.unknown_keys {
            review.push(
                ReviewSeverity::Ignored,
                scope.clone(),
                unknown.clone(),
                format!("unknown service key `{unknown}` will be ignored"),
            );
        }
    }

    review
}

fn check_cap_flag(
    review: &mut CompatibilityReview,
    scope: &str,
    key: &str,
    present: bool,
    supported: bool,
    label: &str,
) {
    if !present {
        return;
    }
    if supported {
        review.push(
            ReviewSeverity::Supported,
            scope,
            key,
            format!("{label} is supported by current wslc"),
        );
    } else {
        review.push(
            ReviewSeverity::Approximated,
            scope,
            key,
            format!("{label} is not advertised by current wslc and will be skipped"),
        );
    }
}
