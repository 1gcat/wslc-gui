use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use async_trait::async_trait;
use futures_util::future::join_all;
use parking_lot::RwLock;
use regex::Regex;
use semver::Version;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::error::DriverError;
use crate::exec::{CommandSpec, ProcessExecutor};
use crate::model::ExecResult;

const PROBE_CONCURRENCY: usize = 6;

/// Root help target plus the 19 subcommands probed concurrently on startup or
/// after a binary/version change.
pub const PROBE_TARGETS: &[(&str, &[&str])] = &[
    ("", &["--help"]),
    ("container", &["container", "--help"]),
    ("container run", &["container", "run", "--help"]),
    ("container create", &["container", "create", "--help"]),
    ("container list", &["container", "list", "--help"]),
    ("container stop", &["container", "stop", "--help"]),
    ("container restart", &["container", "restart", "--help"]),
    ("container logs", &["container", "logs", "--help"]),
    ("container cp", &["container", "cp", "--help"]),
    ("image list", &["image", "list", "--help"]),
    ("image pull", &["image", "pull", "--help"]),
    ("image push", &["image", "push", "--help"]),
    ("image build", &["image", "build", "--help"]),
    ("network create", &["network", "create", "--help"]),
    ("network connect", &["network", "connect", "--help"]),
    ("volume create", &["volume", "create", "--help"]),
    ("volume prune", &["volume", "prune", "--help"]),
    ("events", &["events", "--help"]),
    ("system info", &["system", "info", "--help"]),
    ("system session", &["system", "session", "--help"]),
];

/// Targets whose indented tables list subcommands rather than positional arguments.
const GROUP_TARGETS: &[&str] = &["", "container", "system session"];

/// Capabilities discovered dynamically from `wslc --version` and `--help` output.
///
/// `parsed_version` is strictly informational (e.g. for diagnostics and display).
/// Feature availability MUST be queried through the `supports_*` accessors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineCapabilities {
    pub raw_version: String,
    #[serde(
        default,
        serialize_with = "ser_opt_version",
        deserialize_with = "de_opt_version"
    )]
    pub parsed_version: Option<Version>,
    pub subcommands: BTreeMap<String, BTreeSet<String>>,
    pub flags: BTreeMap<String, BTreeSet<String>>,
}

impl EngineCapabilities {
    /// Returns `true` if `cmd` advertised `flag` (with or without leading `--`).
    #[must_use]
    pub fn supports_flag(&self, cmd: &str, flag: &str) -> bool {
        let cmd_key = cmd.trim();
        let trimmed_flag = flag.trim();
        let normalized = trimmed_flag.strip_prefix("--").unwrap_or(trimmed_flag);
        self.flags
            .get(cmd_key)
            .is_some_and(|set| set.contains(normalized))
    }

    /// Returns `true` if command group `parent` advertised subcommand `sub`.
    #[must_use]
    pub fn supports_subcommand(&self, parent: &str, sub: &str) -> bool {
        self.subcommands
            .get(parent.trim())
            .is_some_and(|set| set.contains(sub.trim()))
    }

    #[must_use]
    pub fn supports_run_restart(&self) -> bool {
        self.supports_flag("container run", "restart")
    }

    #[must_use]
    pub fn supports_run_mount(&self) -> bool {
        self.supports_flag("container run", "mount")
    }

    #[must_use]
    pub fn supports_run_stop_timeout(&self) -> bool {
        self.supports_flag("container run", "stop-timeout")
    }

    #[must_use]
    pub fn supports_run_health_start_interval(&self) -> bool {
        self.supports_flag("container run", "health-start-interval")
    }

    #[must_use]
    pub fn supports_list_size(&self) -> bool {
        self.supports_flag("container list", "size")
    }

    #[must_use]
    pub fn supports_image_digests(&self) -> bool {
        self.supports_flag("image list", "digests")
    }

    #[must_use]
    pub fn supports_image_all_tags(&self) -> bool {
        self.supports_flag("image pull", "all-tags")
    }

    #[must_use]
    pub fn supports_network_ipv6(&self) -> bool {
        self.supports_flag("network create", "ipv6")
    }

    #[must_use]
    pub fn supports_events_json(&self) -> bool {
        self.supports_flag("events", "format")
    }

    #[must_use]
    pub fn supports_cp_follow_link(&self) -> bool {
        self.supports_flag("container cp", "follow-link")
    }

    #[must_use]
    pub fn supports_container_diff(&self) -> bool {
        self.supports_subcommand("container", "diff")
    }
}

/// Injectable runner used by [`CapabilityProbe`] so probing is unit-testable
/// without spawning real `wslc.exe`.
#[async_trait]
pub trait HelpRunner: Send + Sync {
    async fn run(&self, exe: &Path, args: &[String]) -> Result<ExecResult, DriverError>;
}

#[async_trait]
impl HelpRunner for ProcessExecutor {
    async fn run(&self, exe: &Path, args: &[String]) -> Result<ExecResult, DriverError> {
        let spec = CommandSpec::new(exe.to_path_buf(), args.to_vec());
        self.run(spec).await
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    canonical_exe: PathBuf,
    file_len: u64,
    mtime: Option<SystemTime>,
    raw_version_line: String,
}

/// Locale-independent runtime capability prober with metadata + version caching.
#[derive(Clone)]
pub struct CapabilityProbe {
    runner: Arc<dyn HelpRunner>,
    cache: Arc<RwLock<HashMap<CacheKey, EngineCapabilities>>>,
}

impl CapabilityProbe {
    #[must_use]
    pub fn new(executor: ProcessExecutor) -> Self {
        Self::with_runner(Arc::new(executor))
    }

    #[must_use]
    pub fn with_runner(runner: Arc<dyn HelpRunner>) -> Self {
        Self {
            runner,
            cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Extracts canonical ASCII long flag names (without leading `--`) from any
    /// localized `--help` text.
    #[must_use]
    pub fn parse_help_flags(help: &str) -> BTreeSet<String> {
        static FLAG_RE: OnceLock<Regex> = OnceLock::new();
        let regex = FLAG_RE.get_or_init(|| {
            Regex::new(r"\B--([a-z0-9][a-z0-9-]*)\b").expect("help flag regex must compile")
        });
        regex
            .captures_iter(help)
            .filter_map(|cap| cap.get(1).map(|m| m.as_str().to_owned()))
            .collect()
    }

    /// Extracts canonical ASCII subcommand identifiers from indented help tables
    /// regardless of UI locale.
    #[must_use]
    pub fn parse_help_subcommands(help: &str) -> BTreeSet<String> {
        static SUBCMD_RE: OnceLock<Regex> = OnceLock::new();
        let regex = SUBCMD_RE.get_or_init(|| {
            Regex::new(r"(?m)^[ \t]{2,4}([a-z][a-z0-9-]*)[ \t]{2,}")
                .expect("subcommand regex must compile")
        });
        regex
            .captures_iter(help)
            .filter_map(|cap| cap.get(1).map(|m| m.as_str().to_owned()))
            .collect()
    }

    /// Probes `exe --version` and, on cache miss, probes root + all 19 subcommand
    /// `--help` targets concurrently (bounded to 6 in-flight invocations).
    pub async fn probe(&self, exe: &Path) -> Result<EngineCapabilities, DriverError> {
        let version_args = vec!["--version".to_owned()];
        let version_res = self.runner.run(exe, &version_args).await?;
        if !version_res.success() {
            return Err(DriverError::NonZeroExit {
                cmd: format!("{} --version", exe.display()),
                code: version_res.exit_code,
                stderr: version_res.stderr,
            });
        }

        let raw_version = extract_version_line(&version_res);
        let cache_key = compute_cache_key(exe, &raw_version);
        if let Some(cached) = self.cache.read().get(&cache_key).cloned() {
            return Ok(cached);
        }

        let semaphore = Arc::new(Semaphore::new(PROBE_CONCURRENCY));
        let futures = PROBE_TARGETS.iter().map(|&(key, args)| {
            let sem = Arc::clone(&semaphore);
            let runner = Arc::clone(&self.runner);
            let exe_buf = exe.to_path_buf();
            let args_vec: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            async move {
                let _permit = sem.acquire_owned().await.ok();
                let res = runner.run(&exe_buf, &args_vec).await;
                (key, res)
            }
        });

        let results = join_all(futures).await;

        let mut caps = EngineCapabilities {
            parsed_version: parse_informational_version(&raw_version),
            raw_version,
            subcommands: BTreeMap::new(),
            flags: BTreeMap::new(),
        };

        let mut had_transient_error = false;
        for (target_key, outcome) in results {
            match outcome {
                Ok(exec) if exec.success() => {
                    let text = if exec.stdout.trim().is_empty() {
                        &exec.stderr
                    } else {
                        &exec.stdout
                    };
                    caps.flags
                        .insert(target_key.to_owned(), Self::parse_help_flags(text));
                    if GROUP_TARGETS.contains(&target_key) {
                        caps.subcommands
                            .insert(target_key.to_owned(), Self::parse_help_subcommands(text));
                    }
                }
                Ok(exec) => {
                    tracing::debug!(
                        target = target_key,
                        exit_code = ?exec.exit_code,
                        "help probe exited non-zero; skipping target"
                    );
                }
                Err(err) => {
                    had_transient_error = true;
                    tracing::warn!(
                        target = target_key,
                        error = %err,
                        "help probe failed; skipping target"
                    );
                }
            }
        }

        if had_transient_error {
            tracing::warn!(
                exe = %exe.display(),
                "skipping capability cache insert due to transient probe error"
            );
        } else {
            self.cache.write().insert(cache_key, caps.clone());
        }
        Ok(caps)
    }
}

fn extract_version_line(res: &ExecResult) -> String {
    let source = if res.stdout.trim().is_empty() {
        &res.stderr
    } else {
        &res.stdout
    };
    source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn compute_cache_key(exe: &Path, raw_version_line: &str) -> CacheKey {
    let canonical_exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let (file_len, mtime) = std::fs::metadata(&canonical_exe)
        .map(|meta| (meta.len(), meta.modified().ok()))
        .unwrap_or((0, None));
    CacheKey {
        canonical_exe,
        file_len,
        mtime,
        raw_version_line: raw_version_line.to_owned(),
    }
}

fn parse_informational_version(raw: &str) -> Option<Version> {
    static VER_RE: OnceLock<Regex> = OnceLock::new();
    let regex = VER_RE.get_or_init(|| {
        Regex::new(r"(\d+)\.(\d+)\.(\d+)(?:\.\d+)?(-[0-9A-Za-z.-]+)?")
            .expect("version regex must compile")
    });
    let caps = regex.captures(raw)?;
    let mut normalized = format!("{}.{}.{}", &caps[1], &caps[2], &caps[3]);
    if let Some(pre) = caps.get(4) {
        normalized.push_str(pre.as_str());
    }
    Version::parse(&normalized).ok()
}

fn ser_opt_version<S>(value: &Option<Version>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match value {
        Some(ver) => serializer.serialize_str(&ver.to_string()),
        None => serializer.serialize_none(),
    }
}

fn de_opt_version<'de, D>(deserializer: D) -> Result<Option<Version>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.and_then(|s| Version::parse(&s).ok()))
}
