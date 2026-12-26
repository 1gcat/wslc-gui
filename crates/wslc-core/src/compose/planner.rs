use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wslc_driver::ContainerSummary;

use crate::compose::parser::{
    COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, ComposeProjectRecord, ComposeProjectSpec,
    ComposeServiceSpec,
};
use crate::error::CoreError;

/// Reconciliation action assigned to a Compose service or orphaned container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceActionKind {
    Create,
    Recreate,
    Start,
    Keep,
    Remove,
}

/// Planned operation for a single Compose service or orphaned container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceAction {
    pub service: String,
    pub kind: ServiceActionKind,
    pub container_id: Option<String>,
    pub reason: String,
    pub fingerprint: Option<String>,
}

/// Deterministic reconciliation plan computed from a Compose spec and live containers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcilePlan {
    /// Topological startup order (dependencies before dependents).
    pub order: Vec<String>,
    pub actions: Vec<ServiceAction>,
}

/// Returns a deterministic topological ordering of services using Kahn's
/// algorithm with lexicographical tie-breaking. Detects undefined dependencies
/// and dependency cycles.
pub fn topological_order(spec: &ComposeProjectSpec) -> Result<Vec<String>, CoreError> {
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for name in spec.services.keys() {
        in_degree.insert(name.clone(), 0);
        dependents.entry(name.clone()).or_default();
    }

    for (svc_name, svc) in &spec.services {
        for dep in svc.depends_on.keys() {
            if !spec.services.contains_key(dep) {
                return Err(CoreError::Compose(format!(
                    "service `{svc_name}` depends on undefined service `{dep}`"
                )));
            }
            if dep == svc_name {
                return Err(CoreError::Compose(format!(
                    "depends_on cycle detected involving `{svc_name}`"
                )));
            }
            *in_degree.entry(svc_name.clone()).or_default() += 1;
            dependents
                .entry(dep.clone())
                .or_default()
                .push(svc_name.clone());
        }
    }

    let mut ready: BTreeSet<String> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(name, _)| name.clone())
        .collect();
    let mut order = Vec::with_capacity(spec.services.len());

    while let Some(current) = ready.pop_first() {
        order.push(current.clone());
        if let Some(children) = dependents.get(&current) {
            for child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }
    }

    if order.len() != spec.services.len() {
        let mut remaining: Vec<String> = in_degree
            .into_iter()
            .filter(|&(_, deg)| deg > 0)
            .map(|(name, _)| name)
            .collect();
        remaining.sort();
        return Err(CoreError::Compose(format!(
            "depends_on cycle detected involving: {}",
            remaining.join(", ")
        )));
    }

    Ok(order)
}

/// Computes a deterministic SHA-256 hex digest over the normalized service spec.
pub fn service_fingerprint(
    project_name: &str,
    service_name: &str,
    service: &ComposeServiceSpec,
) -> Result<String, CoreError> {
    #[derive(Serialize)]
    struct FingerprintPayload<'a> {
        project: &'a str,
        service: &'a str,
        spec: &'a ComposeServiceSpec,
    }

    let payload = FingerprintPayload {
        project: project_name,
        service: service_name,
        spec: service,
    };
    let canonical = serde_json::to_vec(&payload).map_err(|err| CoreError::Json(err.to_string()))?;
    let digest = Sha256::digest(&canonical);
    Ok(encode_hex_lower(&digest))
}

/// Compares desired Compose service specs and applied fingerprints against live
/// containers matched via Compose ownership labels.
pub fn plan_reconcile(
    project: &ComposeProjectRecord,
    live_containers: &[ContainerSummary],
) -> Result<ReconcilePlan, CoreError> {
    let order = topological_order(&project.spec)?;

    let mut owned: BTreeMap<String, Vec<&ContainerSummary>> = BTreeMap::new();
    for container in live_containers {
        if container.labels.get(COMPOSE_PROJECT_LABEL) == Some(&project.name)
            && let Some(service_label) = container.labels.get(COMPOSE_SERVICE_LABEL)
        {
            owned
                .entry(service_label.clone())
                .or_default()
                .push(container);
        }
    }

    let mut actions = Vec::new();

    for service_name in &order {
        let svc = &project.spec.services[service_name];
        let fp = service_fingerprint(&project.name, service_name, svc)?;
        let matches = owned.remove(service_name).unwrap_or_default();

        match matches.as_slice() {
            [] => {
                actions.push(ServiceAction {
                    service: service_name.clone(),
                    kind: ServiceActionKind::Create,
                    container_id: None,
                    reason: "container does not exist".to_owned(),
                    fingerprint: Some(fp),
                });
            }
            [existing] => {
                let applied = project.applied_fingerprints.get(service_name);
                if applied != Some(&fp) {
                    actions.push(ServiceAction {
                        service: service_name.clone(),
                        kind: ServiceActionKind::Recreate,
                        container_id: Some(existing.id.clone()),
                        reason: "service configuration changed".to_owned(),
                        fingerprint: Some(fp),
                    });
                } else if existing.state.is_running() {
                    actions.push(ServiceAction {
                        service: service_name.clone(),
                        kind: ServiceActionKind::Keep,
                        container_id: Some(existing.id.clone()),
                        reason: "up to date and running".to_owned(),
                        fingerprint: Some(fp),
                    });
                } else {
                    actions.push(ServiceAction {
                        service: service_name.clone(),
                        kind: ServiceActionKind::Start,
                        container_id: Some(existing.id.clone()),
                        reason: "up to date but not running".to_owned(),
                        fingerprint: Some(fp),
                    });
                }
            }
            multiple => {
                // Keep the first ID as primary target; executor cleans up duplicates.
                actions.push(ServiceAction {
                    service: service_name.clone(),
                    kind: ServiceActionKind::Recreate,
                    container_id: Some(multiple[0].id.clone()),
                    reason: "duplicate service containers detected".to_owned(),
                    fingerprint: Some(fp),
                });
            }
        }
    }

    // Any remaining owned containers belong to services removed from the Compose spec.
    for (orphan_service, containers) in owned {
        for container in containers {
            actions.push(ServiceAction {
                service: orphan_service.clone(),
                kind: ServiceActionKind::Remove,
                container_id: Some(container.id.clone()),
                reason: "service removed from compose specification".to_owned(),
                fingerprint: None,
            });
        }
    }

    Ok(ReconcilePlan { order, actions })
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
