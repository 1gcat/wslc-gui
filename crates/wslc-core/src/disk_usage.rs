use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wslc_driver::{
    ContainerState, ExecResult, ListContainersOptions, ListImagesOptions, PruneOptions,
    ResourceKey, SessionTarget, WslcDriver, is_remote_volume,
};

use crate::error::CoreError;

const LARGEST_IMAGES_LIMIT: usize = 10;

/// Usage status of a volume derived from inspecting containers in the same session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeUsageStatus {
    InUse { containers: Vec<ResourceKey> },
    ConfirmedUnused,
    Unknown,
}

/// Usage status of an image across containers in the same session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageUsageStatus {
    InUse { containers: Vec<ResourceKey> },
    Dangling,
    Unused,
}

/// Disk-usage breakdown for a single volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeUsageEntry {
    pub key: ResourceKey,
    pub name: String,
    pub driver: String,
    pub size_bytes: Option<u64>,
    pub is_remote_nfs: bool,
    pub usage: VolumeUsageStatus,
}

/// Disk-usage breakdown for a single image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageUsageEntry {
    pub key: ResourceKey,
    pub id: String,
    pub repo_tags: Vec<String>,
    pub size_bytes: Option<u64>,
    pub is_dangling: bool,
    pub usage: ImageUsageStatus,
}

/// Writable-layer size entry for a single container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSizeEntry {
    pub key: ResourceKey,
    pub name: String,
    pub image: String,
    pub size_bytes: Option<u64>,
    pub state: ContainerState,
}

/// Per-session precision and totals summary for disk usage analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDiskReport {
    pub session: SessionTarget,
    pub inspect_failures: usize,
    pub container_sizes_exact: bool,
    pub volume_usage_exact: bool,
    pub image_usage_exact: bool,
    pub image_total_bytes: u64,
    pub image_sizes_exact: bool,
    pub container_writable_bytes: u64,
    pub volume_total_bytes: Option<u64>,
    pub volume_sizes_exact: bool,
}

/// Aggregated multi-session disk usage report distinguishing exact vs unknown data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUsageReport {
    pub sessions: Vec<SessionDiskReport>,
    pub images: Vec<ImageUsageEntry>,
    pub largest_images: Vec<ImageUsageEntry>,
    pub dangling_images: Vec<ImageUsageEntry>,
    pub containers: Vec<ContainerSizeEntry>,
    pub volumes: Vec<VolumeUsageEntry>,
    pub confirmed_unused_volumes: Vec<VolumeUsageEntry>,
    pub unknown_volumes: Vec<VolumeUsageEntry>,
    pub total_image_bytes: u64,
    pub image_sizes_exact: bool,
    pub total_container_writable_bytes: u64,
    pub container_sizes_exact: bool,
    pub total_volume_bytes: Option<u64>,
    pub volume_sizes_exact: bool,
    pub has_unknown_usage: bool,
}

/// Scope of cleanup executed by [`DiskUsageAnalyzer::reclaim`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReclaimCategory {
    Containers,
    Images {
        include_all: bool,
    },
    Volumes {
        include_all: bool,
    },
    Networks,
    All {
        include_all_images: bool,
        include_all_volumes: bool,
    },
}

/// Request describing a safe prune / reclaim operation on a single session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReclaimRequest {
    pub session: SessionTarget,
    pub category: ReclaimCategory,
    pub force: bool,
}

/// Outcome of a single prune category within [`ReclaimSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReclaimItemResult {
    pub category: String,
    pub ok: bool,
    pub output: String,
    pub error: Option<String>,
}

/// Aggregated result of [`DiskUsageAnalyzer::reclaim`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReclaimSummary {
    pub session: SessionTarget,
    pub results: Vec<ReclaimItemResult>,
    pub all_succeeded: bool,
}

/// Multi-session disk usage analyzer and safe cleanup coordinator.
///
/// If any `container_inspect` call fails for a session, unattached volumes are
/// explicitly labeled [`VolumeUsageStatus::Unknown`] instead of
/// [`VolumeUsageStatus::ConfirmedUnused`].
#[derive(Debug, Clone, Default)]
pub struct DiskUsageAnalyzer;

impl DiskUsageAnalyzer {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Scans all specified active sessions for image, container writable layer,
    /// and volume disk usage.
    pub async fn analyze(
        &self,
        driver: &dyn WslcDriver,
        sessions: &[SessionTarget],
    ) -> Result<DiskUsageReport, CoreError> {
        let mut report = DiskUsageReport {
            image_sizes_exact: true,
            container_sizes_exact: true,
            volume_sizes_exact: true,
            ..Default::default()
        };
        let mut any_volume_size_known = false;
        let mut all_volume_sizes_known = true;
        let mut volume_bytes_sum = 0_u64;

        for session in sessions {
            let images = driver
                .image_list(
                    session,
                    &ListImagesOptions {
                        all: false,
                        digests: false,
                        filters: Vec::new(),
                    },
                )
                .await?;
            let containers = driver
                .container_list(
                    session,
                    &ListContainersOptions {
                        all: true,
                        size: true,
                        filters: Vec::new(),
                    },
                )
                .await?;
            let volumes = driver.volume_list(session).await?;

            let mut inspect_failures = 0_usize;
            let mut volume_refs: BTreeMap<String, Vec<ResourceKey>> = BTreeMap::new();
            let mut image_refs: Vec<(ResourceKey, String, Option<String>)> = Vec::new();
            let mut container_sizes_exact = true;
            let mut container_writable_bytes = 0_u64;

            for container in &containers {
                let c_key = ResourceKey::new(session.clone(), container.id.clone());
                match container.size_bytes {
                    Some(bytes) => {
                        container_writable_bytes = container_writable_bytes.saturating_add(bytes);
                    }
                    None => {
                        container_sizes_exact = false;
                    }
                }
                report.containers.push(ContainerSizeEntry {
                    key: c_key.clone(),
                    name: container.name.clone(),
                    image: container.image.clone(),
                    size_bytes: container.size_bytes,
                    state: container.state,
                });

                let mut seen_vols = BTreeSet::new();
                let mut inspected_image_id = None;

                match driver.container_inspect(session, &container.id).await {
                    Ok(raw_json) => match parse_inspect_usage(&raw_json) {
                        Ok(parsed) => {
                            for vol_name in parsed.volumes {
                                seen_vols.insert(vol_name);
                            }
                            inspected_image_id = parsed.image_id;
                        }
                        Err(err) => {
                            inspect_failures += 1;
                            tracing::warn!(
                                session = %session,
                                container = %container.id,
                                error = %err,
                                "failed to parse container inspect JSON during disk usage analysis"
                            );
                        }
                    },
                    Err(err) => {
                        inspect_failures += 1;
                        tracing::warn!(
                            session = %session,
                            container = %container.id,
                            error = %err,
                            "container inspect failed during disk usage analysis; marking unseen volumes Unknown"
                        );
                    }
                }

                // Include any explicit volume names reported on ContainerSummary as positive evidence.
                for mount in &container.mounts {
                    if let Some(name) = extract_volume_from_bind_or_name(mount) {
                        seen_vols.insert(name);
                    }
                }

                for vol_name in seen_vols {
                    volume_refs.entry(vol_name).or_default().push(c_key.clone());
                }
                image_refs.push((c_key, container.image.clone(), inspected_image_id));
            }

            let mut image_total_bytes = 0_u64;
            let mut image_sizes_exact = true;
            for img in images {
                let img_key = ResourceKey::new(session.clone(), img.id.clone());
                match img.size_bytes {
                    Some(bytes) => image_total_bytes = image_total_bytes.saturating_add(bytes),
                    None => image_sizes_exact = false,
                }
                let is_dangling = is_dangling_image(&img.repository, &img.tag, &img.repo_tags);
                let matched_containers: Vec<ResourceKey> = image_refs
                    .iter()
                    .filter(|(_, ref_str, inspected_id)| {
                        image_matches(&img.id, &img.repo_tags, ref_str, inspected_id.as_deref())
                    })
                    .map(|(c_key, _, _)| c_key.clone())
                    .collect();

                let usage = if !matched_containers.is_empty() {
                    ImageUsageStatus::InUse {
                        containers: matched_containers,
                    }
                } else if is_dangling {
                    ImageUsageStatus::Dangling
                } else {
                    ImageUsageStatus::Unused
                };

                let entry = ImageUsageEntry {
                    key: img_key,
                    id: img.id,
                    repo_tags: img.repo_tags,
                    size_bytes: img.size_bytes,
                    is_dangling,
                    usage,
                };
                if entry.is_dangling {
                    report.dangling_images.push(entry.clone());
                }
                report.images.push(entry);
            }

            let mut session_vol_bytes = 0_u64;
            let mut session_any_vol_size = false;
            let mut session_all_vol_sizes = true;
            for vol in volumes {
                let vol_key = ResourceKey::new(session.clone(), vol.name.clone());
                match vol.size_bytes {
                    Some(bytes) => {
                        session_any_vol_size = true;
                        any_volume_size_known = true;
                        session_vol_bytes = session_vol_bytes.saturating_add(bytes);
                        volume_bytes_sum = volume_bytes_sum.saturating_add(bytes);
                    }
                    None => {
                        session_all_vol_sizes = false;
                        all_volume_sizes_known = false;
                    }
                }

                let usage = if let Some(attached) = volume_refs.remove(&vol.name) {
                    VolumeUsageStatus::InUse {
                        containers: attached,
                    }
                } else if inspect_failures == 0 {
                    VolumeUsageStatus::ConfirmedUnused
                } else {
                    VolumeUsageStatus::Unknown
                };

                let entry = VolumeUsageEntry {
                    key: vol_key,
                    is_remote_nfs: is_remote_volume(&vol.name),
                    name: vol.name,
                    driver: vol.driver,
                    size_bytes: vol.size_bytes,
                    usage,
                };
                match entry.usage {
                    VolumeUsageStatus::ConfirmedUnused => {
                        report.confirmed_unused_volumes.push(entry.clone());
                    }
                    VolumeUsageStatus::Unknown => {
                        report.unknown_volumes.push(entry.clone());
                    }
                    VolumeUsageStatus::InUse { .. } => {}
                }
                report.volumes.push(entry);
            }

            let volume_usage_exact = inspect_failures == 0;
            let image_usage_exact = inspect_failures == 0;
            if !volume_usage_exact || !container_sizes_exact || !image_sizes_exact {
                report.has_unknown_usage = true;
            }
            if !container_sizes_exact {
                report.container_sizes_exact = false;
            }
            if !image_sizes_exact {
                report.image_sizes_exact = false;
            }
            report.total_image_bytes = report.total_image_bytes.saturating_add(image_total_bytes);
            report.total_container_writable_bytes = report
                .total_container_writable_bytes
                .saturating_add(container_writable_bytes);

            let volume_total_bytes = if session_any_vol_size {
                Some(session_vol_bytes)
            } else if session_all_vol_sizes {
                Some(0)
            } else {
                None
            };

            report.sessions.push(SessionDiskReport {
                session: session.clone(),
                inspect_failures,
                container_sizes_exact,
                volume_usage_exact,
                image_usage_exact,
                image_total_bytes,
                image_sizes_exact,
                container_writable_bytes,
                volume_total_bytes,
                volume_sizes_exact: session_all_vol_sizes,
            });
        }

        report.volume_sizes_exact = all_volume_sizes_known;
        if any_volume_size_known || (report.volumes.is_empty() && all_volume_sizes_known) {
            report.total_volume_bytes = Some(volume_bytes_sum);
        }
        if !all_volume_sizes_known {
            report.has_unknown_usage = true;
        }

        let mut largest = report.images.clone();
        largest.sort_by_key(|a| std::cmp::Reverse(a.size_bytes.unwrap_or(0)));
        largest.truncate(LARGEST_IMAGES_LIMIT);
        report.largest_images = largest;

        Ok(report)
    }

    /// Runs safe per-category or Reclaim All cleanup, delegating volume prune
    /// through [`WslcDriver::volume_prune`] so `wslcr_*` protection is enforced.
    pub async fn reclaim(
        &self,
        driver: &dyn WslcDriver,
        req: ReclaimRequest,
    ) -> Result<ReclaimSummary, CoreError> {
        let mut results = Vec::new();
        match req.category {
            ReclaimCategory::Containers => {
                let res = driver
                    .container_prune(
                        &req.session,
                        &PruneOptions {
                            all: false,
                            filters: Vec::new(),
                            force: req.force,
                        },
                    )
                    .await?;
                results.push(ok_item("containers", res));
            }
            ReclaimCategory::Images { include_all } => {
                let res = driver
                    .image_prune(
                        &req.session,
                        &PruneOptions {
                            all: include_all,
                            filters: Vec::new(),
                            force: req.force,
                        },
                    )
                    .await?;
                results.push(ok_item("images", res));
            }
            ReclaimCategory::Volumes { include_all } => {
                let res = driver
                    .volume_prune(
                        &req.session,
                        &PruneOptions {
                            all: include_all,
                            filters: Vec::new(),
                            force: req.force,
                        },
                    )
                    .await?;
                results.push(ok_item("volumes", res));
            }
            ReclaimCategory::Networks => {
                let res = driver
                    .network_prune(
                        &req.session,
                        &PruneOptions {
                            all: false,
                            filters: Vec::new(),
                            force: req.force,
                        },
                    )
                    .await?;
                results.push(ok_item("networks", res));
            }
            ReclaimCategory::All {
                include_all_images,
                include_all_volumes,
            } => {
                results.push(
                    match driver
                        .container_prune(
                            &req.session,
                            &PruneOptions {
                                all: false,
                                filters: Vec::new(),
                                force: req.force,
                            },
                        )
                        .await
                    {
                        Ok(res) => ok_item("containers", res),
                        Err(err) => err_item("containers", err.to_string()),
                    },
                );

                results.push(
                    match driver
                        .image_prune(
                            &req.session,
                            &PruneOptions {
                                all: include_all_images,
                                filters: Vec::new(),
                                force: req.force,
                            },
                        )
                        .await
                    {
                        Ok(res) => ok_item("images", res),
                        Err(err) => err_item("images", err.to_string()),
                    },
                );

                results.push(
                    match driver
                        .network_prune(
                            &req.session,
                            &PruneOptions {
                                all: false,
                                filters: Vec::new(),
                                force: req.force,
                            },
                        )
                        .await
                    {
                        Ok(res) => ok_item("networks", res),
                        Err(err) => err_item("networks", err.to_string()),
                    },
                );

                results.push(
                    match driver
                        .volume_prune(
                            &req.session,
                            &PruneOptions {
                                all: include_all_volumes,
                                filters: Vec::new(),
                                force: req.force,
                            },
                        )
                        .await
                    {
                        Ok(res) => ok_item("volumes", res),
                        Err(err) => err_item("volumes", err.to_string()),
                    },
                );
            }
        }

        let all_succeeded = results.iter().all(|item| item.ok);
        Ok(ReclaimSummary {
            session: req.session,
            results,
            all_succeeded,
        })
    }
}

struct ParsedInspectUsage {
    volumes: Vec<String>,
    image_id: Option<String>,
}

fn parse_inspect_usage(raw_json: &str) -> Result<ParsedInspectUsage, CoreError> {
    let stripped = wslc_driver::strip_banner(raw_json).trim();
    let payload = if stripped.is_empty() {
        raw_json
    } else {
        stripped
    };
    let value: Value =
        serde_json::from_str(payload).map_err(|err| CoreError::Json(err.to_string()))?;
    let obj = match &value {
        Value::Array(items) => items
            .first()
            .and_then(Value::as_object)
            .ok_or_else(|| CoreError::Json("inspect JSON array was empty or non-object".into()))?,
        Value::Object(map) => map,
        _ => {
            return Err(CoreError::Json(
                "inspect JSON root must be an object or array".into(),
            ));
        }
    };

    let mut volumes = Vec::new();
    if let Some(mounts) = obj.get("Mounts").and_then(Value::as_array) {
        for mount in mounts {
            let Some(m) = mount.as_object() else {
                continue;
            };
            let mount_type = m
                .get("Type")
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase);
            let is_volume = matches!(mount_type.as_deref(), Some("volume") | None);
            if is_volume
                && let Some(name) = m.get("Name").and_then(Value::as_str)
                && !name.trim().is_empty()
            {
                volumes.push(name.trim().to_owned());
            }
        }
    }

    if let Some(binds) = obj
        .get("HostConfig")
        .and_then(Value::as_object)
        .and_then(|hc| hc.get("Binds"))
        .and_then(Value::as_array)
    {
        for bind in binds {
            if let Some(spec) = bind.as_str()
                && let Some(name) = extract_volume_from_bind_or_name(spec)
            {
                volumes.push(name);
            }
        }
    }

    let image_id = obj
        .get("Image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Ok(ParsedInspectUsage { volumes, image_id })
}

fn extract_volume_from_bind_or_name(spec: &str) -> Option<String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let src = trimmed.split(':').next().unwrap_or(trimmed).trim();
    if src.is_empty()
        || src.starts_with('/')
        || src.starts_with('\\')
        || src.starts_with('.')
        || (src.len() == 1 && src.as_bytes()[0].is_ascii_alphabetic())
    {
        return None;
    }
    Some(src.to_owned())
}

fn is_dangling_image(repository: &str, tag: &str, repo_tags: &[String]) -> bool {
    let repo_none = repository.is_empty() || repository == "<none>";
    let tag_none = tag.is_empty() || tag == "<none>";
    let tags_empty_or_none = repo_tags.is_empty()
        || repo_tags
            .iter()
            .all(|t| t.trim().is_empty() || t.trim() == "<none>:<none>");
    repo_none && tag_none && tags_empty_or_none
}

fn image_matches(
    img_id: &str,
    repo_tags: &[String],
    container_image_ref: &str,
    inspected_image_id: Option<&str>,
) -> bool {
    if !img_id.is_empty() {
        if let Some(inspected) = inspected_image_id
            && id_matches(img_id, inspected)
        {
            return true;
        }
        if id_matches(img_id, container_image_ref) {
            return true;
        }
    }
    repo_tags.iter().any(|tag| tag == container_image_ref)
}

fn id_matches(img_id: &str, reference: &str) -> bool {
    let clean_id = img_id.strip_prefix("sha256:").unwrap_or(img_id);
    let clean_ref = reference.strip_prefix("sha256:").unwrap_or(reference);
    if clean_id.is_empty() || clean_ref.is_empty() {
        return false;
    }
    clean_id == clean_ref
        || (clean_ref.len() >= 12 && clean_id.starts_with(clean_ref))
        || (clean_id.len() >= 12 && clean_ref.starts_with(clean_id))
}

fn ok_item(category: &str, res: ExecResult) -> ReclaimItemResult {
    let output = if res.stdout.trim().is_empty() {
        res.stderr
    } else {
        res.stdout
    };
    ReclaimItemResult {
        category: category.to_owned(),
        ok: true,
        output,
        error: None,
    }
}

fn err_item(category: &str, error: String) -> ReclaimItemResult {
    ReclaimItemResult {
        category: category.to_owned(),
        ok: false,
        output: String::new(),
        error: Some(error),
    }
}
