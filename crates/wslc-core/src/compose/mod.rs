//! Desktop-side Docker Compose orchestration layered strictly above `WslcDriver`.

pub mod executor;
pub mod parser;
pub mod planner;
pub mod review;

pub use executor::ComposeEngine;
pub use parser::{
    COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, ComposeBuildSpec, ComposeCommand,
    ComposeDependsOn, ComposeHealthcheck, ComposeMountType, ComposeNetworkSpec, ComposePortSpec,
    ComposeProjectRecord, ComposeProjectSpec, ComposeServiceNetwork, ComposeServiceSpec,
    ComposeVolumeMount, ComposeVolumeSpec, ComposeWarning, DependsOnCondition, is_builtin_network,
    parse_compose_file, parse_compose_str, parse_dotenv, parse_duration_secs,
};
pub use planner::{
    ReconcilePlan, ServiceAction, ServiceActionKind, plan_reconcile, service_fingerprint,
    topological_order,
};
pub use review::{CompatibilityReview, ReviewItem, ReviewSeverity, review_project};
