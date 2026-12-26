use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::time::{Instant, sleep};
use wslc_driver::{
    BuildImageOptions, ConnectNetworkOptions, ContainerSummary, CreateNetworkOptions,
    CreateVolumeOptions, EngineCapabilities, ListContainersOptions, ListImagesOptions,
    PullImageOptions, RunContainerOptions, SessionTarget, WslcDriver,
};

use crate::compose::parser::{
    COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, ComposeCommand, ComposeMountType,
    ComposeProjectRecord, ComposeProjectSpec, ComposeServiceSpec, DependsOnCondition,
    is_builtin_network, parse_compose_file, parse_duration_secs,
};
use crate::compose::planner::{
    ReconcilePlan, ServiceActionKind, plan_reconcile, service_fingerprint, topological_order,
};
use crate::compose::review::{CompatibilityReview, ReviewItem, ReviewSeverity, review_project};
use crate::error::CoreError;
use crate::mirror::RegistryMirror;
use crate::paths::{AppPaths, atomic_write_str};

const DEPENDENCY_POLL_INTERVAL: Duration = Duration::from_millis(250);
const DEPENDENCY_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Desktop-side Docker Compose orchestrator layered strictly over [`WslcDriver`].
///
/// Persists project records atomically in `compose-projects.json` and always
/// executes container creation directly against native `wslc.exe` (via `driver`).
#[derive(Clone)]
pub struct ComposeEngine {
    paths: AppPaths,
    driver: Arc<dyn WslcDriver>,
}

impl ComposeEngine {
    #[must_use]
    pub fn new(paths: AppPaths, driver: Arc<dyn WslcDriver>) -> Self {
        Self { paths, driver }
    }

    #[must_use]
    pub fn store_file(&self) -> PathBuf {
        self.paths.compose_file()
    }

    /// Parses a Compose file, persists its record in `compose-projects.json`
    /// keyed by `(session, name)`, and preserves `applied_fingerprints` when
    /// re-importing the same project into the same session so subsequent `up`
    /// performs selective reconciliation.
    pub fn import_file(
        &self,
        path: &Path,
        project_name: Option<&str>,
        session: SessionTarget,
    ) -> Result<ComposeProjectRecord, CoreError> {
        let (name, spec) = parse_compose_file(path, project_name)?;
        let mut projects = self.load_all()?;

        let applied_fingerprints = projects
            .iter()
            .find(|p| p.session == session && p.name == name)
            .map(|p| p.applied_fingerprints.clone())
            .unwrap_or_default();

        let record = ComposeProjectRecord {
            name: name.clone(),
            source_path: path.to_path_buf(),
            session: session.clone(),
            spec,
            applied_fingerprints,
        };

        if let Some(existing) = projects
            .iter_mut()
            .find(|p| p.session == session && p.name == name)
        {
            *existing = record.clone();
        } else {
            projects.push(record.clone());
        }
        self.save_all(&projects)?;
        Ok(record)
    }

    /// Lists all persisted Compose project records.
    pub fn list_projects(&self) -> Result<Vec<ComposeProjectRecord>, CoreError> {
        self.load_all()
    }

    /// Looks up a single Compose project record by `(session, name)`.
    pub fn get_project(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<Option<ComposeProjectRecord>, CoreError> {
        Ok(self
            .load_all()?
            .into_iter()
            .find(|p| &p.session == session && p.name == name))
    }

    /// Produces a secret-free Compatibility Review against `caps`, re-parsing
    /// `source_path` when present so live `.env`/YAML edits are always reflected.
    #[must_use]
    pub fn review(
        &self,
        project: &ComposeProjectRecord,
        caps: &EngineCapabilities,
    ) -> CompatibilityReview {
        if project.source_path.as_os_str().is_empty() {
            return review_project(project, caps);
        }
        match parse_compose_file(&project.source_path, Some(&project.name)) {
            Ok((_, live_spec)) => {
                let mut live = project.clone();
                live.spec = live_spec;
                review_project(&live, caps)
            }
            Err(err) => CompatibilityReview {
                items: vec![ReviewItem {
                    severity: ReviewSeverity::Blocked,
                    scope: "project".to_owned(),
                    key: "source_path".to_owned(),
                    message: err.to_string(),
                }],
                has_blockers: true,
            },
        }
    }

    /// Computes a reconciliation plan against currently live containers without
    /// mutating the engine, re-parsing `source_path` when present.
    pub async fn plan_up(
        &self,
        session: &SessionTarget,
        project_name: &str,
    ) -> Result<ReconcilePlan, CoreError> {
        let project = self.resolve_live_project(self.require_project(session, project_name)?)?;
        let live = self.list_containers(&project.session).await?;
        plan_reconcile(&project, &live)
    }

    /// Validates Compatibility Review (refusing blockers), ensures project
    /// networks/volumes exist, pulls/builds images (with optional client-side
    /// [`RegistryMirror`]), and selectively reconciles services in topological order.
    pub async fn up(
        &self,
        session: &SessionTarget,
        project_name: &str,
        mirror: Option<&str>,
    ) -> Result<ReconcilePlan, CoreError> {
        let mut project =
            self.resolve_live_project(self.require_project(session, project_name)?)?;
        let caps = self.driver.capabilities().await?;
        let review = review_project(&project, &caps);
        if review.has_blockers {
            let summary: Vec<String> = review
                .items
                .iter()
                .filter(|item| item.severity == ReviewSeverity::Blocked)
                .map(|item| format!("{}.{}: {}", item.scope, item.key, item.message))
                .collect();
            return Err(CoreError::Compose(format!(
                "compose project `{project_name}` has blocking compatibility issues: {}",
                summary.join("; ")
            )));
        }

        let live = self.list_containers(&project.session).await?;
        let plan = plan_reconcile(&project, &live)?;
        self.execute_plan(&mut project, &plan, &live, &caps, mirror, false)
            .await?;
        self.upsert_project(&project)?;
        Ok(plan)
    }

    /// Stops all live containers belonging to `(session, project_name)`
    /// (reverse topological order).
    pub async fn stop(&self, session: &SessionTarget, project_name: &str) -> Result<(), CoreError> {
        let project =
            self.resolve_live_project_or_stored(self.require_project(session, project_name)?);
        let live = self.list_containers(&project.session).await?;
        let owned = owned_containers(&live, &project.name);

        let order = topological_order(&project.spec).unwrap_or_default();
        let mut stopped = BTreeSet::new();

        for svc in order.iter().rev() {
            for c in owned
                .iter()
                .filter(|c| c.labels.get(COMPOSE_SERVICE_LABEL) == Some(svc))
            {
                self.driver
                    .container_stop(&project.session, &c.id, None)
                    .await?;
                stopped.insert(c.id.clone());
            }
        }
        for c in owned {
            if !stopped.contains(&c.id) {
                self.driver
                    .container_stop(&project.session, &c.id, None)
                    .await?;
            }
        }
        Ok(())
    }

    /// Restarts all live containers belonging to `(session, project_name)`.
    pub async fn restart(
        &self,
        session: &SessionTarget,
        project_name: &str,
    ) -> Result<(), CoreError> {
        let project = self.require_project(session, project_name)?;
        let live = self.list_containers(&project.session).await?;
        for c in owned_containers(&live, &project.name) {
            self.driver
                .container_restart(&project.session, &c.id, None)
                .await?;
        }
        Ok(())
    }

    /// Stops and removes project containers and non-external project networks
    /// while strictly preserving all volumes.
    pub async fn down(&self, session: &SessionTarget, project_name: &str) -> Result<(), CoreError> {
        let mut project =
            self.resolve_live_project_or_stored(self.require_project(session, project_name)?);
        let live = self.list_containers(&project.session).await?;
        for c in owned_containers(&live, &project.name) {
            let _ = self
                .driver
                .container_stop(&project.session, &c.id, None)
                .await;
            self.driver
                .container_remove(&project.session, &c.id, true, false)
                .await?;
        }

        let networks = self.driver.network_list(&project.session).await?;
        let external_nets: BTreeSet<String> = project
            .spec
            .networks
            .iter()
            .filter(|(_, n)| n.external)
            .map(|(k, n)| n.resolved_name(&project.name, k))
            .collect();
        for net in networks {
            if is_builtin_network(&net.name) || external_nets.contains(&net.name) {
                continue;
            }
            if net.labels.get(COMPOSE_PROJECT_LABEL) == Some(&project.name) {
                self.driver
                    .network_remove(&project.session, &net.name)
                    .await?;
            }
        }

        project.applied_fingerprints.clear();
        self.upsert_project(&project)?;
        Ok(())
    }

    /// Tears down the project, optionally removes non-external project volumes
    /// by delegating strictly through [`WslcDriver::volume_remove`] (so `wslcr_*`
    /// safety guards always fire), and deletes the project record.
    pub async fn remove(
        &self,
        session: &SessionTarget,
        project_name: &str,
        delete_volumes: bool,
    ) -> Result<(), CoreError> {
        let project =
            self.resolve_live_project_or_stored(self.require_project(session, project_name)?);
        self.down(session, project_name).await?;

        if delete_volumes {
            let volumes = self.driver.volume_list(&project.session).await?;
            let external_volumes: BTreeSet<String> = project
                .spec
                .volumes
                .iter()
                .filter(|(_, v)| v.external)
                .map(|(k, v)| v.resolved_name(&project.name, k))
                .collect();
            let declared_non_external: BTreeSet<String> = project
                .spec
                .volumes
                .iter()
                .filter(|(_, v)| !v.external)
                .map(|(k, v)| v.resolved_name(&project.name, k))
                .collect();

            let mut to_remove: Vec<String> = volumes
                .into_iter()
                .filter(|vol| {
                    if external_volumes.contains(&vol.name) {
                        return false;
                    }
                    let is_labeled = vol.labels.get(COMPOSE_PROJECT_LABEL) == Some(&project.name);
                    let is_declared = declared_non_external.contains(&vol.name);
                    is_labeled || is_declared
                })
                .map(|vol| vol.name)
                .collect();
            // Attempt `wslcr_*` NFS-share volumes first so a safety rejection fails fast
            // before removing normal project data volumes.
            to_remove.sort_by_key(|name| (!name.starts_with("wslcr_"), name.clone()));

            for vol_name in to_remove {
                // Always delegate through WslcDriver so wslcr_* safety guards hold.
                self.driver
                    .volume_remove(&project.session, &vol_name, false)
                    .await?;
            }
        }

        let mut projects = self.load_all()?;
        projects.retain(|p| !(p.session == *session && p.name == project_name));
        self.save_all(&projects)?;
        Ok(())
    }

    /// Forces rebuild of all services declaring `build`, invalidates their
    /// applied fingerprints, and runs reconciliation (`up`).
    pub async fn rebuild(
        &self,
        session: &SessionTarget,
        project_name: &str,
        mirror: Option<&str>,
    ) -> Result<ReconcilePlan, CoreError> {
        let mut project =
            self.resolve_live_project(self.require_project(session, project_name)?)?;
        let caps = self.driver.capabilities().await?;
        let review = review_project(&project, &caps);
        if review.has_blockers {
            return Err(CoreError::Compose(format!(
                "compose project `{project_name}` has blocking compatibility issues"
            )));
        }

        let build_services: Vec<String> = project
            .spec
            .services
            .iter()
            .filter(|(_, svc)| svc.build.is_some())
            .map(|(name, _)| name.clone())
            .collect();
        for name in build_services {
            project.applied_fingerprints.remove(&name);
        }
        self.upsert_project(&project)?;

        let live = self.list_containers(&project.session).await?;
        let plan = plan_reconcile(&project, &live)?;
        self.execute_plan(&mut project, &plan, &live, &caps, mirror, true)
            .await?;
        self.upsert_project(&project)?;
        Ok(plan)
    }

    /// Scans `session` for containers carrying Compose ownership labels and
    /// persists minimal records for any `(session, project)` not already tracked.
    pub async fn adopt_existing(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<ComposeProjectRecord>, CoreError> {
        let live = self.list_containers(session).await?;
        self.adopt_existing_from_containers(session, &live)
    }

    /// Adopts untracked Compose projects discovered in an already-fetched `live`
    /// container listing for `session`, avoiding redundant `container list` calls.
    pub fn adopt_existing_from_containers(
        &self,
        session: &SessionTarget,
        live: &[ContainerSummary],
    ) -> Result<Vec<ComposeProjectRecord>, CoreError> {
        let mut projects = self.load_all()?;
        let existing_names: BTreeSet<String> = projects
            .iter()
            .filter(|p| &p.session == session)
            .map(|p| p.name.clone())
            .collect();

        let mut grouped: BTreeMap<String, Vec<&ContainerSummary>> = BTreeMap::new();
        for c in live {
            if let Some(proj) = c.labels.get(COMPOSE_PROJECT_LABEL)
                && !existing_names.contains(proj)
            {
                grouped.entry(proj.clone()).or_default().push(c);
            }
        }

        let mut newly_adopted = Vec::new();
        for (proj_name, containers) in grouped {
            let mut spec = ComposeProjectSpec {
                name: Some(proj_name.clone()),
                ..ComposeProjectSpec::default()
            };
            let mut applied_fingerprints = BTreeMap::new();

            for c in containers {
                let svc_name = c
                    .labels
                    .get(COMPOSE_SERVICE_LABEL)
                    .cloned()
                    .unwrap_or_else(|| c.name.clone());
                let svc_spec = ComposeServiceSpec {
                    image: (!c.image.is_empty()).then(|| c.image.clone()),
                    container_name: (!c.name.is_empty()).then(|| c.name.clone()),
                    labels: c.labels.clone(),
                    ..ComposeServiceSpec::default()
                };
                if let Ok(fp) = service_fingerprint(&proj_name, &svc_name, &svc_spec) {
                    applied_fingerprints.insert(svc_name.clone(), fp);
                }
                spec.services.insert(svc_name, svc_spec);
            }

            let record = ComposeProjectRecord {
                name: proj_name,
                source_path: PathBuf::new(),
                session: session.clone(),
                spec,
                applied_fingerprints,
            };
            newly_adopted.push(record.clone());
            projects.push(record);
        }

        if !newly_adopted.is_empty() {
            self.save_all(&projects)?;
        }
        Ok(newly_adopted)
    }

    async fn execute_plan(
        &self,
        project: &mut ComposeProjectRecord,
        plan: &ReconcilePlan,
        live: &[ContainerSummary],
        caps: &EngineCapabilities,
        mirror: Option<&str>,
        force_build: bool,
    ) -> Result<(), CoreError> {
        self.ensure_networks(project, caps).await?;
        self.ensure_volumes(project).await?;

        let existing_images = self
            .driver
            .image_list(
                &project.session,
                &ListImagesOptions {
                    all: false,
                    digests: false,
                    filters: Vec::new(),
                },
            )
            .await
            .unwrap_or_default();

        let owned = owned_containers(live, &project.name);
        // Tracks containers created/started during this `up` invocation so
        // `service_started` succeeds even against non-mutating MockDrivers.
        let mut active_ids: BTreeMap<String, String> = BTreeMap::new();
        let mut started_this_run: BTreeSet<String> = BTreeSet::new();

        for c in &owned {
            if let Some(svc_name) = c.labels.get(COMPOSE_SERVICE_LABEL) {
                active_ids.insert(svc_name.clone(), c.id.clone());
            }
        }

        for action in &plan.actions {
            match action.kind {
                ServiceActionKind::Keep => {
                    if let Some(id) = &action.container_id {
                        active_ids.insert(action.service.clone(), id.clone());
                        started_this_run.insert(action.service.clone());
                    }
                }
                ServiceActionKind::Start => {
                    let svc = &project.spec.services[&action.service];
                    self.wait_for_dependencies(
                        &project.session,
                        svc,
                        &active_ids,
                        &started_this_run,
                    )
                    .await?;
                    let id = action.container_id.as_deref().ok_or_else(|| {
                        CoreError::Compose(format!(
                            "missing container ID to start service `{}`",
                            action.service
                        ))
                    })?;
                    self.driver.container_start(&project.session, id).await?;
                    active_ids.insert(action.service.clone(), id.to_owned());
                    started_this_run.insert(action.service.clone());
                }
                ServiceActionKind::Create | ServiceActionKind::Recreate => {
                    let svc = project.spec.services[&action.service].clone();
                    self.wait_for_dependencies(
                        &project.session,
                        &svc,
                        &active_ids,
                        &started_this_run,
                    )
                    .await?;

                    // Prepare (pull/build) the replacement image BEFORE stopping or
                    // removing the existing container on Recreate so a pull/build
                    // failure leaves the running container untouched.
                    let resolved_image = self
                        .prepare_service_image(
                            project,
                            &action.service,
                            &svc,
                            &existing_images,
                            mirror,
                            force_build,
                        )
                        .await?;

                    if action.kind == ServiceActionKind::Recreate {
                        for old in owned.iter().filter(|c| {
                            c.labels.get(COMPOSE_SERVICE_LABEL) == Some(&action.service)
                        }) {
                            let _ = self
                                .driver
                                .container_stop(&project.session, &old.id, None)
                                .await;
                            self.driver
                                .container_remove(&project.session, &old.id, true, false)
                                .await?;
                        }
                    }

                    let (run_opts, extra_networks) =
                        build_run_options(project, &action.service, &svc, &resolved_image, caps);
                    let created_id = self
                        .driver
                        .container_create(&project.session, &run_opts)
                        .await?;

                    for connect_opts in extra_networks {
                        let mut opts = connect_opts;
                        opts.container = created_id.clone();
                        self.driver.network_connect(&project.session, &opts).await?;
                    }

                    self.driver
                        .container_start(&project.session, &created_id)
                        .await?;
                    active_ids.insert(action.service.clone(), created_id);
                    started_this_run.insert(action.service.clone());
                    if let Some(fp) = &action.fingerprint {
                        project
                            .applied_fingerprints
                            .insert(action.service.clone(), fp.clone());
                        // Persist incrementally so partial failures do not discard
                        // fingerprints for services already applied.
                        self.upsert_project(project)?;
                    }
                }
                ServiceActionKind::Remove => {
                    if let Some(id) = &action.container_id {
                        let _ = self.driver.container_stop(&project.session, id, None).await;
                        self.driver
                            .container_remove(&project.session, id, true, false)
                            .await?;
                    }
                    project.applied_fingerprints.remove(&action.service);
                    self.upsert_project(project)?;
                }
            }
        }
        Ok(())
    }

    async fn ensure_networks(
        &self,
        project: &ComposeProjectRecord,
        caps: &EngineCapabilities,
    ) -> Result<(), CoreError> {
        if project.spec.networks.is_empty() {
            return Ok(());
        }
        let existing: BTreeSet<String> = self
            .driver
            .network_list(&project.session)
            .await?
            .into_iter()
            .map(|n| n.name)
            .collect();

        for (key, net) in &project.spec.networks {
            if net.external || is_builtin_network(key) {
                continue;
            }
            let name = net.resolved_name(&project.name, key);
            if existing.contains(&name) {
                continue;
            }
            let mut labels = net.labels.clone();
            labels.insert(COMPOSE_PROJECT_LABEL.to_owned(), project.name.clone());
            let opts = CreateNetworkOptions {
                name,
                driver: net.driver.clone(),
                subnet: net.subnet.clone(),
                gateway: net.gateway.clone(),
                ip_range: net.ip_range.clone(),
                internal: net.internal,
                ipv6: net.enable_ipv6 && caps.supports_network_ipv6(),
                driver_opts: net.driver_opts.clone(),
                labels,
            };
            self.driver.network_create(&project.session, &opts).await?;
        }
        Ok(())
    }

    async fn ensure_volumes(&self, project: &ComposeProjectRecord) -> Result<(), CoreError> {
        if project.spec.volumes.is_empty() {
            return Ok(());
        }
        let existing: BTreeSet<String> = self
            .driver
            .volume_list(&project.session)
            .await?
            .into_iter()
            .map(|v| v.name)
            .collect();

        for (key, vol) in &project.spec.volumes {
            if vol.external {
                continue;
            }
            let name = vol.resolved_name(&project.name, key);
            if existing.contains(&name) {
                continue;
            }
            let mut labels = vol.labels.clone();
            labels.insert(COMPOSE_PROJECT_LABEL.to_owned(), project.name.clone());
            let opts = CreateVolumeOptions {
                name: Some(name),
                driver: vol.driver.clone(),
                driver_opts: vol.driver_opts.clone(),
                labels,
            };
            self.driver.volume_create(&project.session, &opts).await?;
        }
        Ok(())
    }

    async fn prepare_service_image(
        &self,
        project: &ComposeProjectRecord,
        service_name: &str,
        svc: &ComposeServiceSpec,
        existing_images: &[wslc_driver::ImageSummary],
        mirror: Option<&str>,
        force_build: bool,
    ) -> Result<String, CoreError> {
        if let Some(build) = &svc.build {
            let tag = svc
                .image
                .clone()
                .unwrap_or_else(|| format!("{}-{service_name}:latest", project.name));
            if force_build || !image_exists(existing_images, &tag) {
                let build_opts = BuildImageOptions {
                    context_dir: build.context.clone(),
                    dockerfile: build.dockerfile.clone(),
                    tags: vec![tag.clone()],
                    build_args: build
                        .args
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    labels: build.labels.clone(),
                    target: build.target.clone(),
                    no_cache: build.no_cache || force_build,
                    pull: build.pull,
                    progress: None,
                };
                self.driver
                    .image_build(&project.session, &build_opts)
                    .await?;
            }
            return Ok(tag);
        }

        let raw_image = svc.image.as_deref().ok_or_else(|| {
            CoreError::Compose(format!(
                "service `{service_name}` has neither `image` nor `build`"
            ))
        })?;
        if image_exists(existing_images, raw_image) {
            return Ok(raw_image.to_owned());
        }
        let rewritten = RegistryMirror::rewrite_image_ref(raw_image, mirror);
        let pull_ref = rewritten.resolved;
        if image_exists(existing_images, &pull_ref) {
            return Ok(pull_ref);
        }
        self.driver
            .image_pull(
                &project.session,
                &PullImageOptions {
                    image: pull_ref.clone(),
                    all_tags: false,
                    quiet: false,
                },
            )
            .await?;
        Ok(pull_ref)
    }

    async fn wait_for_dependencies(
        &self,
        session: &SessionTarget,
        svc: &ComposeServiceSpec,
        active_ids: &BTreeMap<String, String>,
        started_this_run: &BTreeSet<String>,
    ) -> Result<(), CoreError> {
        for (dep_name, dep_cfg) in &svc.depends_on {
            let dep_id = active_ids.get(dep_name).ok_or_else(|| {
                CoreError::Compose(format!(
                    "dependency `{dep_name}` has no running or created container"
                ))
            })?;

            match dep_cfg.condition {
                DependsOnCondition::ServiceStarted => {
                    if !started_this_run.contains(dep_name) {
                        return Err(CoreError::Compose(format!(
                            "dependency `{dep_name}` is not started"
                        )));
                    }
                }
                DependsOnCondition::ServiceHealthy => {
                    self.wait_for_health(session, dep_name, dep_id).await?;
                }
                DependsOnCondition::ServiceCompletedSuccessfully => {
                    self.wait_for_completion(session, dep_name, dep_id).await?;
                }
            }
        }
        Ok(())
    }

    async fn wait_for_health(
        &self,
        session: &SessionTarget,
        dep_name: &str,
        dep_id: &str,
    ) -> Result<(), CoreError> {
        let deadline = Instant::now() + DEPENDENCY_WAIT_TIMEOUT;
        loop {
            let raw = self.driver.container_inspect(session, dep_id).await?;
            let json = parse_inspect_object(&raw)?;
            let health = json
                .pointer("/State/Health/Status")
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase);
            match health.as_deref() {
                Some("healthy") | None => return Ok(()),
                Some("unhealthy") => {
                    return Err(CoreError::Compose(format!(
                        "dependency `{dep_name}` reported unhealthy status"
                    )));
                }
                Some(_) => {
                    if Instant::now() >= deadline {
                        return Err(CoreError::Compose(format!(
                            "timed out waiting for dependency `{dep_name}` to become healthy"
                        )));
                    }
                    sleep(DEPENDENCY_POLL_INTERVAL).await;
                }
            }
        }
    }

    async fn wait_for_completion(
        &self,
        session: &SessionTarget,
        dep_name: &str,
        dep_id: &str,
    ) -> Result<(), CoreError> {
        let deadline = Instant::now() + DEPENDENCY_WAIT_TIMEOUT;
        loop {
            let raw = self.driver.container_inspect(session, dep_id).await?;
            let json = parse_inspect_object(&raw)?;
            let status = json
                .pointer("/State/Status")
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase);
            let exit_code = json.pointer("/State/ExitCode").and_then(Value::as_i64);
            match (status.as_deref(), exit_code) {
                (Some("exited"), Some(0)) => return Ok(()),
                (Some("exited"), Some(code)) => {
                    return Err(CoreError::Compose(format!(
                        "dependency `{dep_name}` exited with non-zero code {code}"
                    )));
                }
                _ => {
                    if Instant::now() >= deadline {
                        return Err(CoreError::Compose(format!(
                            "timed out waiting for dependency `{dep_name}` to complete"
                        )));
                    }
                    sleep(DEPENDENCY_POLL_INTERVAL).await;
                }
            }
        }
    }

    async fn list_containers(
        &self,
        session: &SessionTarget,
    ) -> Result<Vec<ContainerSummary>, CoreError> {
        Ok(self
            .driver
            .container_list(
                session,
                &ListContainersOptions {
                    all: true,
                    size: false,
                    filters: Vec::new(),
                },
            )
            .await?)
    }

    fn require_project(
        &self,
        session: &SessionTarget,
        name: &str,
    ) -> Result<ComposeProjectRecord, CoreError> {
        self.get_project(session, name)?.ok_or_else(|| {
            CoreError::Compose(format!(
                "compose project `{name}` not found in session `{session}`"
            ))
        })
    }

    fn resolve_live_project(
        &self,
        mut record: ComposeProjectRecord,
    ) -> Result<ComposeProjectRecord, CoreError> {
        if record.source_path.as_os_str().is_empty() {
            return Ok(record);
        }
        let (_, live_spec) = parse_compose_file(&record.source_path, Some(&record.name))?;
        record.spec = live_spec;
        Ok(record)
    }

    fn resolve_live_project_or_stored(
        &self,
        mut record: ComposeProjectRecord,
    ) -> ComposeProjectRecord {
        if !record.source_path.as_os_str().is_empty()
            && let Ok((_, live_spec)) = parse_compose_file(&record.source_path, Some(&record.name))
        {
            record.spec = live_spec;
        }
        record
    }

    fn upsert_project(&self, record: &ComposeProjectRecord) -> Result<(), CoreError> {
        let mut projects = self.load_all()?;
        if let Some(existing) = projects
            .iter_mut()
            .find(|p| p.session == record.session && p.name == record.name)
        {
            *existing = record.clone();
        } else {
            projects.push(record.clone());
        }
        self.save_all(&projects)
    }

    fn load_all(&self) -> Result<Vec<ComposeProjectRecord>, CoreError> {
        let path = self.paths.compose_file();
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(CoreError::Io(err)),
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str(&raw).map_err(|err| CoreError::Json(err.to_string()))
    }

    fn save_all(&self, projects: &[ComposeProjectRecord]) -> Result<(), CoreError> {
        let persisted: Vec<ComposeProjectRecord> =
            projects.iter().map(scrub_for_persistence).collect();
        let json = serde_json::to_string_pretty(&persisted)
            .map_err(|err| CoreError::Json(err.to_string()))?;
        atomic_write_str(&self.paths.compose_file(), &json)
    }
}

/// Scrubs resolved `environment` and `build.args` values before writing
/// `compose-projects.json` so plaintext secrets from `.env` or YAML are never
/// persisted on disk while preserving non-secret service structure and keys.
fn scrub_for_persistence(record: &ComposeProjectRecord) -> ComposeProjectRecord {
    if record.source_path.as_os_str().is_empty() {
        return record.clone();
    }
    let mut scrubbed = record.clone();
    for svc in scrubbed.spec.services.values_mut() {
        for value in svc.environment.values_mut() {
            value.clear();
        }
        if let Some(build) = &mut svc.build {
            for value in build.args.values_mut() {
                value.clear();
            }
        }
    }
    scrubbed
}

fn parse_inspect_object(raw: &str) -> Result<Value, CoreError> {
    let payload = wslc_driver::strip_banner(raw).trim();
    if payload.is_empty() {
        return Err(CoreError::Json(
            "container inspect returned empty JSON payload".to_owned(),
        ));
    }
    let parsed: Value =
        serde_json::from_str(payload).map_err(|err| CoreError::Json(err.to_string()))?;
    if let Some(arr) = parsed.as_array() {
        arr.first().cloned().ok_or_else(|| {
            CoreError::Json("container inspect returned an empty JSON array".to_owned())
        })
    } else {
        Ok(parsed)
    }
}

fn owned_containers<'a>(
    containers: &'a [ContainerSummary],
    project_name: &str,
) -> Vec<&'a ContainerSummary> {
    containers
        .iter()
        .filter(|c| c.labels.get(COMPOSE_PROJECT_LABEL).map(String::as_str) == Some(project_name))
        .collect()
}

fn image_exists(images: &[wslc_driver::ImageSummary], target: &str) -> bool {
    images.iter().any(|img| {
        if img.repo_tags.iter().any(|t| t == target) {
            return true;
        }
        if !img.repository.is_empty() && !img.tag.is_empty() {
            return format!("{}:{}", img.repository, img.tag) == target;
        }
        false
    })
}

fn build_run_options(
    project: &ComposeProjectRecord,
    service_name: &str,
    svc: &ComposeServiceSpec,
    resolved_image: &str,
    caps: &EngineCapabilities,
) -> (RunContainerOptions, Vec<ConnectNetworkOptions>) {
    let mut labels = svc.labels.clone();
    labels.insert(COMPOSE_PROJECT_LABEL.to_owned(), project.name.clone());
    labels.insert(COMPOSE_SERVICE_LABEL.to_owned(), service_name.to_owned());

    let name = svc
        .container_name
        .clone()
        .unwrap_or_else(|| format!("{}-{service_name}-1", project.name));

    let (entrypoint, mut command) = match &svc.entrypoint {
        Some(ComposeCommand::Shell(s)) => (Some(s.clone()), Vec::new()),
        Some(ComposeCommand::Exec(parts)) => match parts.split_first() {
            Some((exec, rest)) => (Some(exec.clone()), rest.to_vec()),
            None => (None, Vec::new()),
        },
        None => (None, Vec::new()),
    };
    match &svc.command {
        Some(ComposeCommand::Shell(s)) => {
            command.extend(["sh".to_owned(), "-c".to_owned(), s.clone()]);
        }
        Some(ComposeCommand::Exec(parts)) => command.extend(parts.iter().cloned()),
        None => {}
    }

    let mut volumes = Vec::new();
    let mut mounts = Vec::new();
    let supports_create_mount = caps.supports_flag("container create", "mount");
    let supports_create_tmpfs = caps.supports_flag("container create", "tmpfs");
    let mut tmpfs = if supports_create_tmpfs {
        svc.tmpfs.clone()
    } else {
        Vec::new()
    };
    for m in &svc.volumes {
        match m.mount_type {
            ComposeMountType::Bind => {
                if let Some(src) = &m.source {
                    if supports_create_mount {
                        let ro = if m.read_only { ",readonly" } else { "" };
                        mounts.push(format!("type=bind,source={src},target={}{ro}", m.target));
                    } else {
                        let ro = if m.read_only { ":ro" } else { "" };
                        volumes.push(format!("{src}:{}{ro}", m.target));
                    }
                }
            }
            ComposeMountType::Volume => {
                let resolved_src = m.source.as_ref().map(|src| {
                    project
                        .spec
                        .volumes
                        .get(src)
                        .map(|v| v.resolved_name(&project.name, src))
                        .unwrap_or_else(|| src.clone())
                });
                if supports_create_mount {
                    let src_part = resolved_src
                        .as_deref()
                        .map(|s| format!("source={s},"))
                        .unwrap_or_default();
                    let ro = if m.read_only { ",readonly" } else { "" };
                    mounts.push(format!("type=volume,{src_part}target={}{ro}", m.target));
                } else {
                    match resolved_src {
                        Some(s) => {
                            let ro = if m.read_only { ":ro" } else { "" };
                            volumes.push(format!("{s}:{}{ro}", m.target));
                        }
                        None => volumes.push(m.target.clone()),
                    }
                }
            }
            ComposeMountType::Tmpfs => {
                if supports_create_mount {
                    mounts.push(format!("type=tmpfs,target={}", m.target));
                } else if supports_create_tmpfs {
                    tmpfs.push(m.target.clone());
                }
            }
        }
    }

    let mut networks = Vec::new();
    let mut network_aliases = Vec::new();
    let mut ip = None;
    let mut extra_connects = Vec::new();
    for (idx, (net_key, net_cfg)) in svc.networks.iter().enumerate() {
        let resolved_net = project
            .spec
            .networks
            .get(net_key)
            .map(|n| n.resolved_name(&project.name, net_key))
            .unwrap_or_else(|| net_key.clone());
        if idx == 0 {
            networks.push(resolved_net);
            network_aliases.extend(net_cfg.aliases.clone());
            ip.clone_from(&net_cfg.ipv4_address);
        } else {
            extra_connects.push(ConnectNetworkOptions {
                network: resolved_net,
                container: String::new(),
                aliases: net_cfg.aliases.clone(),
                ipv4_address: net_cfg.ipv4_address.clone(),
                driver_opts: BTreeMap::new(),
            });
        }
    }

    let (
        health_cmd,
        health_interval,
        health_timeout,
        health_retries,
        health_start_period,
        health_start_interval,
        no_healthcheck,
    ) = match &svc.healthcheck {
        Some(hc) if hc.disable => (None, None, None, None, None, None, true),
        Some(hc) => {
            let (cmd, disabled) = format_healthcheck_test(hc.test.as_ref());
            if disabled {
                (None, None, None, None, None, None, true)
            } else {
                let si = if caps.supports_flag("container create", "health-start-interval") {
                    hc.start_interval.clone()
                } else {
                    None
                };
                (
                    cmd,
                    hc.interval.clone(),
                    hc.timeout.clone(),
                    hc.retries,
                    hc.start_period.clone(),
                    si,
                    false,
                )
            }
        }
        None => (None, None, None, None, None, None, false),
    };

    let opts = RunContainerOptions {
        image: resolved_image.to_owned(),
        name: Some(name),
        detach: true,
        hostname: svc.hostname.clone(),
        user: svc.user.clone(),
        workdir: svc.working_dir.clone(),
        entrypoint,
        command,
        env: svc
            .environment
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        env_files: svc
            .env_files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        labels,
        ports: svc.ports.iter().map(|p| p.to_cli_arg()).collect(),
        volumes,
        mounts,
        tmpfs,
        networks,
        network_aliases,
        ip,
        restart: caps
            .supports_flag("container create", "restart")
            .then(|| svc.restart.clone())
            .flatten(),
        cpus: caps
            .supports_flag("container create", "cpus")
            .then(|| svc.cpus.clone())
            .flatten(),
        memory: caps
            .supports_flag("container create", "memory")
            .then(|| svc.mem_limit.clone())
            .flatten(),
        shm_size: caps
            .supports_flag("container create", "shm-size")
            .then(|| svc.shm_size.clone())
            .flatten(),
        cap_add: if caps.supports_flag("container create", "cap-add") {
            svc.cap_add.clone()
        } else {
            Vec::new()
        },
        cap_drop: if caps.supports_flag("container create", "cap-drop") {
            svc.cap_drop.clone()
        } else {
            Vec::new()
        },
        ulimits: if caps.supports_flag("container create", "ulimit") {
            svc.ulimits.clone()
        } else {
            Vec::new()
        },
        stop_signal: svc.stop_signal.clone(),
        stop_timeout: if caps.supports_flag("container create", "stop-timeout") {
            svc.stop_grace_period
                .as_deref()
                .and_then(parse_duration_secs)
        } else {
            None
        },
        health_cmd,
        health_interval,
        health_timeout,
        health_retries,
        health_start_period,
        health_start_interval,
        no_healthcheck,
        ..RunContainerOptions::default()
    };

    (opts, extra_connects)
}

fn format_healthcheck_test(test: Option<&ComposeCommand>) -> (Option<String>, bool) {
    match test {
        None => (None, false),
        Some(ComposeCommand::Shell(s)) => (Some(s.clone()), false),
        Some(ComposeCommand::Exec(parts)) => match parts.first().map(String::as_str) {
            Some("NONE") => (None, true),
            Some("CMD-SHELL") => {
                let joined = parts[1..].join(" ");
                ((!joined.is_empty()).then_some(joined), false)
            }
            Some("CMD") => {
                let quoted = parts[1..]
                    .iter()
                    .map(|arg| wslc_driver::shell_quote(arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                ((!quoted.is_empty()).then_some(quoted), false)
            }
            Some(_) => {
                let quoted = parts
                    .iter()
                    .map(|arg| wslc_driver::shell_quote(arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                ((!quoted.is_empty()).then_some(quoted), false)
            }
            None => (None, false),
        },
    }
}

/// Ensures `ComposeEngine` and `ComposeProjectSpec` remain `Send + Sync`.
const _: fn() = || {
    fn check<T: Send + Sync>() {}
    check::<ComposeEngine>();
    check::<ComposeProjectSpec>();
};
