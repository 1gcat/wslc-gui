use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use wslc_driver::SessionTarget;
use yaml_rust2::yaml::Hash as YamlHash;
use yaml_rust2::{Yaml, YamlLoader};

use crate::error::CoreError;

/// Container/network/volume ownership label recording the Compose project name.
pub const COMPOSE_PROJECT_LABEL: &str = "com.wslc-gui.compose.project";
/// Container ownership label recording the Compose service name.
pub const COMPOSE_SERVICE_LABEL: &str = "com.wslc-gui.compose.service";

const MAX_YAML_DEPTH: usize = 32;
const BUILTIN_NETWORKS: &[&str] = &["bridge", "host", "none"];

const KNOWN_SERVICE_KEYS: &[&str] = &[
    "image",
    "build",
    "container_name",
    "command",
    "entrypoint",
    "user",
    "working_dir",
    "hostname",
    "labels",
    "ports",
    "volumes",
    "environment",
    "env_file",
    "networks",
    "depends_on",
    "healthcheck",
    "restart",
    "deploy",
    "cpus",
    "mem_limit",
    "shm_size",
    "tmpfs",
    "ulimits",
    "stop_signal",
    "stop_grace_period",
    "cap_add",
    "cap_drop",
    "profiles",
];

const KNOWN_NETWORK_KEYS: &[&str] = &[
    "name",
    "driver",
    "external",
    "internal",
    "enable_ipv6",
    "driver_opts",
    "labels",
    "ipam",
];

const KNOWN_VOLUME_KEYS: &[&str] = &["name", "driver", "external", "driver_opts", "labels"];

/// Persisted metadata and parsed specification for an imported Compose project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeProjectRecord {
    pub name: String,
    pub source_path: PathBuf,
    #[serde(default)]
    pub session: SessionTarget,
    pub spec: ComposeProjectSpec,
    #[serde(default)]
    pub applied_fingerprints: BTreeMap<String, String>,
}

/// Normalized Compose project specification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeProjectSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub services: BTreeMap<String, ComposeServiceSpec>,
    #[serde(default)]
    pub networks: BTreeMap<String, ComposeNetworkSpec>,
    #[serde(default)]
    pub volumes: BTreeMap<String, ComposeVolumeSpec>,
    /// Unknown top-level key names (never values) surfaced in Compatibility Review.
    #[serde(default)]
    pub unknown_keys: Vec<String>,
    /// Structured non-fatal parser diagnostics (never containing secret values).
    #[serde(default)]
    pub warnings: Vec<ComposeWarning>,
}

/// Non-fatal diagnostic recorded during Compose parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeWarning {
    pub scope: String,
    pub key: String,
    pub message: String,
}

/// Shell or exec-form command specification used by `command`, `entrypoint`,
/// and `healthcheck.test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum ComposeCommand {
    Shell(String),
    Exec(Vec<String>),
}

/// Build configuration for a Compose service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeBuildSpec {
    pub context: String,
    #[serde(default)]
    pub dockerfile: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub args: BTreeMap<String, String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub no_cache: bool,
    #[serde(default)]
    pub pull: bool,
}

/// Published/exposed port entry parsed from short or long Compose syntax.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposePortSpec {
    #[serde(default)]
    pub host_ip: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
    pub target: u16,
    pub protocol: String,
}

impl ComposePortSpec {
    /// Formats this mapping as a `wslc container run -p` argument.
    #[must_use]
    pub fn to_cli_arg(&self) -> String {
        let mut out = String::new();
        if let Some(ip) = &self.host_ip {
            out.push_str(ip);
            out.push(':');
        }
        if let Some(published) = &self.published {
            out.push_str(published);
            out.push(':');
        }
        out.push_str(&self.target.to_string());
        if !self.protocol.is_empty() && self.protocol != "tcp" {
            out.push('/');
            out.push_str(&self.protocol);
        }
        out
    }
}

/// Mount type for a Compose service volume entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComposeMountType {
    Bind,
    #[default]
    Volume,
    Tmpfs,
}

/// Normalized volume/bind/tmpfs mount entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeVolumeMount {
    pub mount_type: ComposeMountType,
    #[serde(default)]
    pub source: Option<String>,
    pub target: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub relative_host_resolved: bool,
    #[serde(default)]
    pub ignored_options: Vec<String>,
}

/// Per-service network attachment configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeServiceNetwork {
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub ipv4_address: Option<String>,
}

/// Supported `depends_on` readiness conditions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependsOnCondition {
    #[default]
    ServiceStarted,
    ServiceHealthy,
    ServiceCompletedSuccessfully,
}

/// Dependency edge attached to a Compose service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeDependsOn {
    #[serde(default)]
    pub condition: DependsOnCondition,
    #[serde(default)]
    pub restart: bool,
}

/// Healthcheck definition for a Compose service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeHealthcheck {
    #[serde(default)]
    pub test: Option<ComposeCommand>,
    #[serde(default)]
    pub interval: Option<String>,
    #[serde(default)]
    pub timeout: Option<String>,
    #[serde(default)]
    pub retries: Option<u32>,
    #[serde(default)]
    pub start_period: Option<String>,
    #[serde(default)]
    pub start_interval: Option<String>,
    #[serde(default)]
    pub disable: bool,
}

/// Normalized service definition supporting the Spec §7.2 Compose subset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeServiceSpec {
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub build: Option<ComposeBuildSpec>,
    #[serde(default)]
    pub container_name: Option<String>,
    #[serde(default)]
    pub command: Option<ComposeCommand>,
    #[serde(default)]
    pub entrypoint: Option<ComposeCommand>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub ports: Vec<ComposePortSpec>,
    #[serde(default)]
    pub volumes: Vec<ComposeVolumeMount>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub env_files: Vec<PathBuf>,
    #[serde(default)]
    pub networks: BTreeMap<String, ComposeServiceNetwork>,
    #[serde(default)]
    pub depends_on: BTreeMap<String, ComposeDependsOn>,
    #[serde(default)]
    pub healthcheck: Option<ComposeHealthcheck>,
    #[serde(default)]
    pub restart: Option<String>,
    #[serde(default)]
    pub cpus: Option<String>,
    #[serde(default)]
    pub mem_limit: Option<String>,
    #[serde(default)]
    pub shm_size: Option<String>,
    #[serde(default)]
    pub tmpfs: Vec<String>,
    #[serde(default)]
    pub ulimits: Vec<String>,
    #[serde(default)]
    pub stop_signal: Option<String>,
    #[serde(default)]
    pub stop_grace_period: Option<String>,
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub cap_drop: Vec<String>,
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Unknown service key names (never values).
    #[serde(default)]
    pub unknown_keys: Vec<String>,
}

/// Top-level network specification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeNetworkSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub external: bool,
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub enable_ipv6: bool,
    #[serde(default)]
    pub driver_opts: BTreeMap<String, String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub subnet: Option<String>,
    #[serde(default)]
    pub gateway: Option<String>,
    #[serde(default)]
    pub ip_range: Option<String>,
    #[serde(default)]
    pub unknown_keys: Vec<String>,
}

impl ComposeNetworkSpec {
    #[must_use]
    pub fn resolved_name(&self, project: &str, key: &str) -> String {
        if let Some(explicit) = &self.name {
            return explicit.clone();
        }
        if self.external || is_builtin_network(key) {
            return key.to_owned();
        }
        format!("{project}_{key}")
    }
}

/// Top-level volume specification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeVolumeSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub external: bool,
    #[serde(default)]
    pub driver_opts: BTreeMap<String, String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub unknown_keys: Vec<String>,
}

impl ComposeVolumeSpec {
    #[must_use]
    pub fn resolved_name(&self, project: &str, key: &str) -> String {
        if let Some(explicit) = &self.name {
            return explicit.clone();
        }
        if self.external {
            return key.to_owned();
        }
        format!("{project}_{key}")
    }
}

#[must_use]
pub fn is_builtin_network(name: &str) -> bool {
    BUILTIN_NETWORKS.contains(&name)
}

/// Parses a `.env` file payload into a key/value map without touching process state.
pub fn parse_dotenv(contents: &str) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for raw_line in contents.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(stripped) = line.strip_prefix("export ") {
            line = stripped.trim_start();
        }
        let Some((key, val_part)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = parse_dotenv_value(val_part.trim());
        vars.insert(key.to_owned(), value);
    }
    vars
}

fn parse_dotenv_value(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            if ch == '"' {
                break;
            }
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => break,
                }
            } else {
                out.push(ch);
            }
        }
        return out;
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        if let Some(end) = rest.find('\'') {
            return rest[..end].to_owned();
        }
        return rest.to_owned();
    }
    // Strip unquoted inline comment preceded by whitespace.
    let mut end = raw.len();
    for (idx, ch) in raw.char_indices() {
        if ch == '#' && idx > 0 && raw[..idx].ends_with(char::is_whitespace) {
            end = idx;
            break;
        }
    }
    raw[..end].trim_end().to_owned()
}

/// Parses a Compose YAML file from disk, loading an optional sibling `.env`
/// merged beneath the current process environment.
pub fn parse_compose_file(
    path: &Path,
    project_name_override: Option<&str>,
) -> Result<(String, ComposeProjectSpec), CoreError> {
    let raw = fs::read_to_string(path)?;
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut env_vars = BTreeMap::new();
    let dotenv_path = base_dir.join(".env");
    if dotenv_path.is_file() {
        let dotenv_raw = fs::read_to_string(&dotenv_path)?;
        env_vars = parse_dotenv(&dotenv_raw);
    }
    // Process environment overrides sibling .env (standard Compose precedence).
    for (k, v) in std::env::vars() {
        env_vars.insert(k, v);
    }

    let spec = parse_compose_str(&raw, base_dir, &env_vars)?;
    let derived_name = project_name_override
        .map(str::to_owned)
        .or_else(|| spec.name.clone())
        .or_else(|| {
            base_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .or_else(|| path.file_stem().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "compose".to_owned());

    let normalized = normalize_project_name(&derived_name);
    if normalized.is_empty() {
        return Err(CoreError::Compose(
            "compose project name must not be empty".to_owned(),
        ));
    }

    Ok((normalized, spec))
}

/// Parses Compose YAML text against `base_dir` and an explicit environment map.
pub fn parse_compose_str(
    yaml: &str,
    base_dir: &Path,
    env: &BTreeMap<String, String>,
) -> Result<ComposeProjectSpec, CoreError> {
    let docs = YamlLoader::load_from_str(yaml).map_err(|err| CoreError::Yaml(err.to_string()))?;
    let Some(doc) = docs.first() else {
        return Err(CoreError::Compose("compose file is empty".to_owned()));
    };
    let resolved = resolve_yaml_node(doc, 0)?;
    let interpolated = interpolate_yaml_node(&resolved, env, "root", 0)?;

    let Some(root_map) = interpolated.as_hash() else {
        return Err(CoreError::Yaml(
            "expected top-level YAML mapping in compose file".to_owned(),
        ));
    };

    let mut spec = ComposeProjectSpec::default();

    for (k, v) in root_map {
        let Some(key) = k.as_str() else {
            return Err(CoreError::Yaml(
                "expected string key at compose top level".to_owned(),
            ));
        };
        if key.starts_with("x-") {
            // Compose extension fields are intentionally allowed for anchors/reuse.
            continue;
        }
        match key {
            "version" => {}
            "name" => spec.name = yaml_to_opt_string(v, "name")?,
            "services" => {
                if matches!(v, Yaml::Null) {
                    continue;
                }
                let map = v
                    .as_hash()
                    .ok_or_else(|| CoreError::Yaml("`services` must be a mapping".to_owned()))?;
                for (sk, sv) in map {
                    let sname = sk.as_str().ok_or_else(|| {
                        CoreError::Yaml("service name must be a string".to_owned())
                    })?;
                    let svc = parse_service(sname, sv, base_dir, &mut spec.warnings)?;
                    spec.services.insert(sname.to_owned(), svc);
                }
            }
            "networks" => {
                if matches!(v, Yaml::Null) {
                    continue;
                }
                let map = v
                    .as_hash()
                    .ok_or_else(|| CoreError::Yaml("`networks` must be a mapping".to_owned()))?;
                for (nk, nv) in map {
                    let nname = nk.as_str().ok_or_else(|| {
                        CoreError::Yaml("network name must be a string".to_owned())
                    })?;
                    let net = parse_network(nname, nv)?;
                    spec.networks.insert(nname.to_owned(), net);
                }
            }
            "volumes" => {
                if matches!(v, Yaml::Null) {
                    continue;
                }
                let map = v
                    .as_hash()
                    .ok_or_else(|| CoreError::Yaml("`volumes` must be a mapping".to_owned()))?;
                for (vk, vv) in map {
                    let vname = vk.as_str().ok_or_else(|| {
                        CoreError::Yaml("volume name must be a string".to_owned())
                    })?;
                    let vol = parse_volume(vname, vv)?;
                    spec.volumes.insert(vname.to_owned(), vol);
                }
            }
            other => {
                spec.unknown_keys.push(other.to_owned());
            }
        }
    }

    spec.unknown_keys.sort();
    spec.unknown_keys.dedup();
    Ok(spec)
}

/// Parses a Compose duration string such as `15s`, `1m30s`, `2h`, or `500ms`
/// into whole seconds (rounding sub-second positive durations up to `1`).
#[must_use]
pub fn parse_duration_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(plain) = s.parse::<i64>() {
        return (plain >= 0).then_some(plain);
    }

    let mut total_ms: i64 = 0;
    let mut num_buf = String::new();
    let mut unit_buf = String::new();
    let chars = s.chars().peekable();

    let flush = |num_s: &mut String, unit_s: &mut String, total: &mut i64| -> Option<()> {
        if num_s.is_empty() {
            return Some(());
        }
        let val = num_s.parse::<i64>().ok()?;
        let mult = match unit_s.as_str() {
            "h" => 3_600_000_i64,
            "m" => 60_000,
            "s" | "" => 1_000,
            "ms" => 1,
            _ => return None,
        };
        *total = total.checked_add(val.checked_mul(mult)?)?;
        num_s.clear();
        unit_s.clear();
        Some(())
    };

    for ch in chars {
        if ch.is_ascii_digit() {
            if !unit_buf.is_empty() {
                flush(&mut num_buf, &mut unit_buf, &mut total_ms)?;
            }
            num_buf.push(ch);
        } else if ch.is_ascii_alphabetic() {
            if num_buf.is_empty() {
                return None;
            }
            unit_buf.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() {
            continue;
        } else {
            return None;
        }
    }
    flush(&mut num_buf, &mut unit_buf, &mut total_ms)?;

    if total_ms == 0 {
        Some(0)
    } else {
        Some((total_ms + 999) / 1_000)
    }
}

fn normalize_project_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '_' || ch == '-' {
            out.push(ch);
            prev_dash = ch == '-';
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches(|c| c == '-' || c == '_').to_owned()
}

/// Recursively expands YAML `<<` merge keys and rejects unresolved/recursive aliases.
fn resolve_yaml_node(node: &Yaml, depth: usize) -> Result<Yaml, CoreError> {
    if depth > MAX_YAML_DEPTH {
        return Err(CoreError::Yaml(
            "YAML nesting or merge depth exceeded maximum limit".to_owned(),
        ));
    }

    match node {
        Yaml::Alias(_) => Err(CoreError::Yaml(
            "unresolved or recursive YAML alias".to_owned(),
        )),
        Yaml::BadValue => Err(CoreError::Yaml("invalid YAML value".to_owned())),
        Yaml::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolve_yaml_node(item, depth + 1)?);
            }
            Ok(Yaml::Array(out))
        }
        Yaml::Hash(map) => {
            let mut explicit = YamlHash::new();
            let mut merge_value: Option<&Yaml> = None;

            for (k, v) in map {
                if k.as_str() == Some("<<") {
                    merge_value = Some(v);
                } else {
                    explicit.insert(k.clone(), resolve_yaml_node(v, depth + 1)?);
                }
            }

            let mut merged = YamlHash::new();
            if let Some(mv) = merge_value {
                let resolved_mv = resolve_yaml_node(mv, depth + 1)?;
                match resolved_mv {
                    Yaml::Hash(base_map) => {
                        for (k, v) in base_map {
                            if !explicit.contains_key(&k) {
                                merged.insert(k, v);
                            }
                        }
                    }
                    Yaml::Array(seq) => {
                        // Earlier entries in `<<: [*a, *b]` take precedence over later entries.
                        for entry in seq {
                            let Yaml::Hash(base_map) = entry else {
                                return Err(CoreError::Yaml(
                                    "merge key `<<` sequence elements must be mappings".to_owned(),
                                ));
                            };
                            for (k, v) in base_map {
                                if !explicit.contains_key(&k) && !merged.contains_key(&k) {
                                    merged.insert(k, v);
                                }
                            }
                        }
                    }
                    _ => {
                        return Err(CoreError::Yaml(
                            "merge key `<<` expects a mapping or sequence of mappings".to_owned(),
                        ));
                    }
                }
            }

            // Explicit keys always override merged keys.
            for (k, v) in explicit {
                merged.insert(k, v);
            }
            Ok(Yaml::Hash(merged))
        }
        other => Ok(other.clone()),
    }
}

fn interpolate_yaml_node(
    node: &Yaml,
    env: &BTreeMap<String, String>,
    breadcrumb: &str,
    depth: usize,
) -> Result<Yaml, CoreError> {
    if depth > MAX_YAML_DEPTH {
        return Err(CoreError::Yaml(format!(
            "YAML nesting exceeded maximum depth at `{breadcrumb}`"
        )));
    }
    match node {
        Yaml::String(s) => Ok(Yaml::String(interpolate_str(s, env, breadcrumb)?)),
        Yaml::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let child = format!("{breadcrumb}[{idx}]");
                out.push(interpolate_yaml_node(item, env, &child, depth + 1)?);
            }
            Ok(Yaml::Array(out))
        }
        Yaml::Hash(map) => {
            let mut out = YamlHash::new();
            for (k, v) in map {
                let key_label = k.as_str().unwrap_or("<key>");
                let child = if breadcrumb == "root" {
                    key_label.to_owned()
                } else {
                    format!("{breadcrumb}.{key_label}")
                };
                out.insert(k.clone(), interpolate_yaml_node(v, env, &child, depth + 1)?);
            }
            Ok(Yaml::Hash(out))
        }
        other => Ok(other.clone()),
    }
}

/// Interpolates `$$`, `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR-default}`,
/// `${VAR:?err}`, `${VAR?err}`, `${VAR:+alt}`, and `${VAR+alt}`.
///
/// Errors cite only the variable name and source breadcrumb — never other
/// environment values or raw secret strings.
fn interpolate_str(
    input: &str,
    env: &BTreeMap<String, String>,
    breadcrumb: &str,
) -> Result<String, CoreError> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'$' {
            let ch = input[i..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        if i + 1 >= bytes.len() {
            out.push('$');
            break;
        }

        let next = bytes[i + 1];
        if next == b'$' {
            out.push('$');
            i += 2;
            continue;
        }

        if next == b'{' {
            let start = i + 2;
            let end = find_closing_brace(input, start).ok_or_else(|| {
                CoreError::Compose(format!("unclosed variable interpolation at `{breadcrumb}`"))
            })?;
            let expr = &input[start..end];
            let expanded = eval_braced_expr(expr, env, breadcrumb)?;
            out.push_str(&expanded);
            i = end + 1;
            continue;
        }

        if is_var_start(next) {
            let start = i + 1;
            let mut end = start + 1;
            while end < bytes.len() && is_var_continue(bytes[end]) {
                end += 1;
            }
            let var = &input[start..end];
            if let Some(val) = env.get(var) {
                out.push_str(val);
            }
            i = end;
            continue;
        }

        out.push('$');
        i += 1;
    }

    Ok(out)
}

fn find_closing_brace(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 1_usize;
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'$' {
            i += 2;
            continue;
        }
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            depth += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn eval_braced_expr(
    expr: &str,
    env: &BTreeMap<String, String>,
    breadcrumb: &str,
) -> Result<String, CoreError> {
    let bytes = expr.as_bytes();
    if bytes.is_empty() || !is_var_start(bytes[0]) {
        return Err(CoreError::Compose(format!(
            "invalid variable interpolation syntax at `{breadcrumb}`"
        )));
    }

    let mut name_end = 1;
    while name_end < bytes.len() && is_var_continue(bytes[name_end]) {
        name_end += 1;
    }
    let var = &expr[..name_end];
    let rest = &expr[name_end..];
    let raw_val = env.get(var).map(String::as_str);

    if rest.is_empty() {
        return Ok(raw_val.unwrap_or("").to_owned());
    }

    let (op, operand) = if let Some(r) = rest.strip_prefix(":-") {
        (":-", r)
    } else if let Some(r) = rest.strip_prefix('-') {
        ("-", r)
    } else if let Some(r) = rest.strip_prefix(":?") {
        (":?", r)
    } else if let Some(r) = rest.strip_prefix('?') {
        ("?", r)
    } else if let Some(r) = rest.strip_prefix(":+") {
        (":+", r)
    } else if let Some(r) = rest.strip_prefix('+') {
        ("+", r)
    } else {
        return Err(CoreError::Compose(format!(
            "unsupported interpolation operator for variable `{var}` at `{breadcrumb}`"
        )));
    };

    match op {
        ":-" => match raw_val {
            Some(v) if !v.is_empty() => Ok(v.to_owned()),
            _ => interpolate_str(operand, env, breadcrumb),
        },
        "-" => match raw_val {
            Some(v) => Ok(v.to_owned()),
            None => interpolate_str(operand, env, breadcrumb),
        },
        ":?" => match raw_val {
            Some(v) if !v.is_empty() => Ok(v.to_owned()),
            _ => {
                let reason = if operand.trim().is_empty() {
                    "variable is not set or empty"
                } else {
                    operand.trim()
                };
                Err(CoreError::Compose(format!(
                    "missing required variable `{var}` at `{breadcrumb}`: {reason}"
                )))
            }
        },
        "?" => match raw_val {
            Some(v) => Ok(v.to_owned()),
            None => {
                let reason = if operand.trim().is_empty() {
                    "variable is not set"
                } else {
                    operand.trim()
                };
                Err(CoreError::Compose(format!(
                    "missing required variable `{var}` at `{breadcrumb}`: {reason}"
                )))
            }
        },
        ":+" => match raw_val {
            Some(v) if !v.is_empty() => interpolate_str(operand, env, breadcrumb),
            _ => Ok(String::new()),
        },
        "+" => match raw_val {
            Some(_) => interpolate_str(operand, env, breadcrumb),
            None => Ok(String::new()),
        },
        _ => unreachable!(),
    }
}

fn is_var_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_var_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn parse_service(
    name: &str,
    node: &Yaml,
    base_dir: &Path,
    warnings: &mut Vec<ComposeWarning>,
) -> Result<ComposeServiceSpec, CoreError> {
    let scope = format!("services.{name}");
    let map = node
        .as_hash()
        .ok_or_else(|| CoreError::Yaml(format!("`{scope}` must be a mapping")))?;

    let mut svc = ComposeServiceSpec::default();
    let known: BTreeSet<&str> = KNOWN_SERVICE_KEYS.iter().copied().collect();

    for (k, v) in map {
        let key = k
            .as_str()
            .ok_or_else(|| CoreError::Yaml(format!("non-string key in `{scope}`")))?;
        match key {
            "image" => svc.image = yaml_to_opt_string(v, &format!("{scope}.image"))?,
            "build" => svc.build = parse_build(v, base_dir, &format!("{scope}.build"))?,
            "container_name" => {
                svc.container_name = yaml_to_opt_string(v, &format!("{scope}.container_name"))?;
            }
            "command" => svc.command = parse_command(v, &format!("{scope}.command"))?,
            "entrypoint" => svc.entrypoint = parse_command(v, &format!("{scope}.entrypoint"))?,
            "user" => svc.user = yaml_to_opt_string(v, &format!("{scope}.user"))?,
            "working_dir" => {
                svc.working_dir = yaml_to_opt_string(v, &format!("{scope}.working_dir"))?;
            }
            "hostname" => svc.hostname = yaml_to_opt_string(v, &format!("{scope}.hostname"))?,
            "labels" => svc.labels = parse_kv_map(v, &format!("{scope}.labels"))?,
            "ports" => svc.ports = parse_ports(v, &format!("{scope}.ports"))?,
            "volumes" => {
                svc.volumes = parse_volumes(v, base_dir, &scope, warnings)?;
            }
            "environment" => svc.environment = parse_kv_map(v, &format!("{scope}.environment"))?,
            "env_file" => {
                svc.env_files = parse_env_files(v, base_dir, &format!("{scope}.env_file"))?
            }
            "networks" => {
                svc.networks = parse_service_networks(v, &format!("{scope}.networks"))?;
            }
            "depends_on" => {
                svc.depends_on = parse_depends_on(v, &format!("{scope}.depends_on"))?;
            }
            "healthcheck" => {
                svc.healthcheck = parse_healthcheck(v, &format!("{scope}.healthcheck"))?;
            }
            "restart" => svc.restart = yaml_to_opt_string(v, &format!("{scope}.restart"))?,
            "deploy" => parse_deploy_limits(v, &mut svc, &format!("{scope}.deploy"))?,
            "cpus" => svc.cpus = yaml_to_opt_string(v, &format!("{scope}.cpus"))?,
            "mem_limit" => svc.mem_limit = yaml_to_opt_string(v, &format!("{scope}.mem_limit"))?,
            "shm_size" => svc.shm_size = yaml_to_opt_string(v, &format!("{scope}.shm_size"))?,
            "tmpfs" => svc.tmpfs = parse_string_or_list(v, &format!("{scope}.tmpfs"))?,
            "ulimits" => svc.ulimits = parse_ulimits(v, &format!("{scope}.ulimits"))?,
            "stop_signal" => {
                svc.stop_signal = yaml_to_opt_string(v, &format!("{scope}.stop_signal"))?;
            }
            "stop_grace_period" => {
                svc.stop_grace_period =
                    yaml_to_opt_string(v, &format!("{scope}.stop_grace_period"))?;
            }
            "cap_add" => svc.cap_add = parse_string_or_list(v, &format!("{scope}.cap_add"))?,
            "cap_drop" => svc.cap_drop = parse_string_or_list(v, &format!("{scope}.cap_drop"))?,
            "profiles" => svc.profiles = parse_string_or_list(v, &format!("{scope}.profiles"))?,
            other => {
                if !other.starts_with("x-") && !known.contains(other) {
                    svc.unknown_keys.push(other.to_owned());
                }
            }
        }
    }

    svc.unknown_keys.sort();
    svc.unknown_keys.dedup();
    Ok(svc)
}

fn parse_network(name: &str, node: &Yaml) -> Result<ComposeNetworkSpec, CoreError> {
    let scope = format!("networks.{name}");
    if matches!(node, Yaml::Null) {
        return Ok(ComposeNetworkSpec::default());
    }
    let map = node
        .as_hash()
        .ok_or_else(|| CoreError::Yaml(format!("`{scope}` must be a mapping or null")))?;
    let mut spec = ComposeNetworkSpec::default();
    let known: BTreeSet<&str> = KNOWN_NETWORK_KEYS.iter().copied().collect();

    for (k, v) in map {
        let key = k
            .as_str()
            .ok_or_else(|| CoreError::Yaml(format!("non-string key in `{scope}`")))?;
        match key {
            "name" => spec.name = yaml_to_opt_string(v, &format!("{scope}.name"))?,
            "driver" => spec.driver = yaml_to_opt_string(v, &format!("{scope}.driver"))?,
            "external" => spec.external = parse_boolish(v, &format!("{scope}.external"))?,
            "internal" => spec.internal = parse_boolish(v, &format!("{scope}.internal"))?,
            "enable_ipv6" => {
                spec.enable_ipv6 = parse_boolish(v, &format!("{scope}.enable_ipv6"))?;
            }
            "driver_opts" => spec.driver_opts = parse_kv_map(v, &format!("{scope}.driver_opts"))?,
            "labels" => spec.labels = parse_kv_map(v, &format!("{scope}.labels"))?,
            "ipam" => {
                if let Some(ipam) = v.as_hash()
                    && let Some(Yaml::Array(configs)) = lookup_key(ipam, "config")
                    && let Some(first) = configs.first().and_then(Yaml::as_hash)
                {
                    if let Some(subnet) = lookup_key(first, "subnet") {
                        spec.subnet = yaml_to_opt_string(subnet, &format!("{scope}.ipam.subnet"))?;
                    }
                    if let Some(gateway) = lookup_key(first, "gateway") {
                        spec.gateway =
                            yaml_to_opt_string(gateway, &format!("{scope}.ipam.gateway"))?;
                    }
                    if let Some(ip_range) = lookup_key(first, "ip_range") {
                        spec.ip_range =
                            yaml_to_opt_string(ip_range, &format!("{scope}.ipam.ip_range"))?;
                    }
                }
            }
            other => {
                if !other.starts_with("x-") && !known.contains(other) {
                    spec.unknown_keys.push(other.to_owned());
                }
            }
        }
    }
    spec.unknown_keys.sort();
    spec.unknown_keys.dedup();
    Ok(spec)
}

fn parse_volume(name: &str, node: &Yaml) -> Result<ComposeVolumeSpec, CoreError> {
    let scope = format!("volumes.{name}");
    if matches!(node, Yaml::Null) {
        return Ok(ComposeVolumeSpec::default());
    }
    let map = node
        .as_hash()
        .ok_or_else(|| CoreError::Yaml(format!("`{scope}` must be a mapping or null")))?;
    let mut spec = ComposeVolumeSpec::default();
    let known: BTreeSet<&str> = KNOWN_VOLUME_KEYS.iter().copied().collect();

    for (k, v) in map {
        let key = k
            .as_str()
            .ok_or_else(|| CoreError::Yaml(format!("non-string key in `{scope}`")))?;
        match key {
            "name" => spec.name = yaml_to_opt_string(v, &format!("{scope}.name"))?,
            "driver" => spec.driver = yaml_to_opt_string(v, &format!("{scope}.driver"))?,
            "external" => spec.external = parse_boolish(v, &format!("{scope}.external"))?,
            "driver_opts" => spec.driver_opts = parse_kv_map(v, &format!("{scope}.driver_opts"))?,
            "labels" => spec.labels = parse_kv_map(v, &format!("{scope}.labels"))?,
            other => {
                if !other.starts_with("x-") && !known.contains(other) {
                    spec.unknown_keys.push(other.to_owned());
                }
            }
        }
    }
    spec.unknown_keys.sort();
    spec.unknown_keys.dedup();
    Ok(spec)
}

fn parse_build(
    node: &Yaml,
    base_dir: &Path,
    scope: &str,
) -> Result<Option<ComposeBuildSpec>, CoreError> {
    match node {
        Yaml::Null => Ok(None),
        Yaml::String(ctx) => Ok(Some(ComposeBuildSpec {
            context: resolve_host_path(ctx, base_dir)
                .to_string_lossy()
                .into_owned(),
            ..ComposeBuildSpec::default()
        })),
        Yaml::Hash(map) => {
            let ctx_raw = lookup_key(map, "context")
                .map(|v| yaml_to_opt_string(v, &format!("{scope}.context")))
                .transpose()?
                .flatten()
                .unwrap_or_else(|| ".".to_owned());
            let mut build = ComposeBuildSpec {
                context: resolve_host_path(&ctx_raw, base_dir)
                    .to_string_lossy()
                    .into_owned(),
                ..ComposeBuildSpec::default()
            };
            if let Some(df) = lookup_key(map, "dockerfile") {
                build.dockerfile = yaml_to_opt_string(df, &format!("{scope}.dockerfile"))?;
            }
            if let Some(target) = lookup_key(map, "target") {
                build.target = yaml_to_opt_string(target, &format!("{scope}.target"))?;
            }
            if let Some(args) = lookup_key(map, "args") {
                build.args = parse_kv_map(args, &format!("{scope}.args"))?;
            }
            if let Some(labels) = lookup_key(map, "labels") {
                build.labels = parse_kv_map(labels, &format!("{scope}.labels"))?;
            }
            if let Some(no_cache) = lookup_key(map, "no_cache") {
                build.no_cache = parse_boolish(no_cache, &format!("{scope}.no_cache"))?;
            }
            if let Some(pull) = lookup_key(map, "pull") {
                build.pull = parse_boolish(pull, &format!("{scope}.pull"))?;
            }
            Ok(Some(build))
        }
        _ => Err(CoreError::Yaml(format!(
            "`{scope}` must be a string or mapping"
        ))),
    }
}

fn parse_command(node: &Yaml, scope: &str) -> Result<Option<ComposeCommand>, CoreError> {
    match node {
        Yaml::Null => Ok(None),
        Yaml::String(s) => Ok(Some(ComposeCommand::Shell(s.clone()))),
        Yaml::Array(items) => {
            let mut args = Vec::with_capacity(items.len());
            for item in items {
                args.push(yaml_scalar_to_string(item, scope)?);
            }
            Ok(Some(ComposeCommand::Exec(args)))
        }
        _ => Err(CoreError::Yaml(format!(
            "`{scope}` must be a string or sequence"
        ))),
    }
}

fn parse_kv_map(node: &Yaml, scope: &str) -> Result<BTreeMap<String, String>, CoreError> {
    let mut out = BTreeMap::new();
    match node {
        Yaml::Null => Ok(out),
        Yaml::Hash(map) => {
            for (k, v) in map {
                let key = k
                    .as_str()
                    .ok_or_else(|| CoreError::Yaml(format!("non-string key in `{scope}`")))?;
                let val = match v {
                    Yaml::Null => String::new(),
                    other => yaml_scalar_to_string(other, scope)?,
                };
                out.insert(key.to_owned(), val);
            }
            Ok(out)
        }
        Yaml::Array(items) => {
            for item in items {
                let entry = yaml_scalar_to_string(item, scope)?;
                if let Some((k, v)) = entry.split_once('=') {
                    out.insert(k.trim().to_owned(), v.to_owned());
                } else {
                    out.insert(entry.trim().to_owned(), String::new());
                }
            }
            Ok(out)
        }
        _ => Err(CoreError::Yaml(format!(
            "`{scope}` must be a mapping or sequence"
        ))),
    }
}

fn parse_env_files(node: &Yaml, base_dir: &Path, scope: &str) -> Result<Vec<PathBuf>, CoreError> {
    let mut out = Vec::new();
    match node {
        Yaml::Null => Ok(out),
        Yaml::String(s) => {
            out.push(resolve_host_path(s, base_dir));
            Ok(out)
        }
        Yaml::Array(items) => {
            for item in items {
                match item {
                    Yaml::String(s) => out.push(resolve_host_path(s, base_dir)),
                    Yaml::Hash(map) => {
                        if let Some(p) = lookup_key(map, "path").and_then(Yaml::as_str) {
                            out.push(resolve_host_path(p, base_dir));
                        }
                    }
                    _ => {
                        return Err(CoreError::Yaml(format!("invalid entry in `{scope}`")));
                    }
                }
            }
            Ok(out)
        }
        _ => Err(CoreError::Yaml(format!(
            "`{scope}` must be a string or sequence"
        ))),
    }
}

fn parse_ports(node: &Yaml, scope: &str) -> Result<Vec<ComposePortSpec>, CoreError> {
    let Some(items) = node.as_vec() else {
        if matches!(node, Yaml::Null) {
            return Ok(Vec::new());
        }
        return Err(CoreError::Yaml(format!("`{scope}` must be a sequence")));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Yaml::Integer(port) => {
                let target = u16::try_from(*port)
                    .map_err(|_| CoreError::Compose(format!("invalid port number in `{scope}`")))?;
                out.push(ComposePortSpec {
                    host_ip: None,
                    published: None,
                    target,
                    protocol: "tcp".to_owned(),
                });
            }
            Yaml::String(raw) => out.push(parse_short_port(raw, scope)?),
            Yaml::Hash(map) => {
                let target = lookup_key(map, "target")
                    .and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    })
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or_else(|| {
                        CoreError::Compose(format!(
                            "long-form port in `{scope}` missing valid `target`"
                        ))
                    })?;
                let published = lookup_key(map, "published")
                    .map(|v| yaml_to_opt_string(v, &format!("{scope}.published")))
                    .transpose()?
                    .flatten();
                let host_ip = lookup_key(map, "host_ip")
                    .map(|v| yaml_to_opt_string(v, &format!("{scope}.host_ip")))
                    .transpose()?
                    .flatten();
                let protocol = lookup_key(map, "protocol")
                    .and_then(Yaml::as_str)
                    .unwrap_or("tcp")
                    .to_ascii_lowercase();
                out.push(ComposePortSpec {
                    host_ip,
                    published,
                    target,
                    protocol,
                });
            }
            _ => {
                return Err(CoreError::Yaml(format!("invalid port entry in `{scope}`")));
            }
        }
    }
    Ok(out)
}

fn parse_short_port(raw: &str, scope: &str) -> Result<ComposePortSpec, CoreError> {
    let trimmed = raw.trim();
    let (addr_part, protocol) = match trimmed.split_once('/') {
        Some((left, proto)) => (left, proto.to_ascii_lowercase()),
        None => (trimmed, "tcp".to_owned()),
    };
    let parts: Vec<&str> = addr_part.split(':').collect();
    match parts.as_slice() {
        [container] => {
            let target = container
                .parse::<u16>()
                .map_err(|_| CoreError::Compose(format!("invalid container port in `{scope}`")))?;
            Ok(ComposePortSpec {
                host_ip: None,
                published: None,
                target,
                protocol,
            })
        }
        [published, container] => {
            let target = container
                .parse::<u16>()
                .map_err(|_| CoreError::Compose(format!("invalid container port in `{scope}`")))?;
            Ok(ComposePortSpec {
                host_ip: None,
                published: Some((*published).to_owned()),
                target,
                protocol,
            })
        }
        [host_ip, published, container] => {
            let target = container
                .parse::<u16>()
                .map_err(|_| CoreError::Compose(format!("invalid container port in `{scope}`")))?;
            Ok(ComposePortSpec {
                host_ip: Some((*host_ip).to_owned()),
                published: Some((*published).to_owned()),
                target,
                protocol,
            })
        }
        _ => Err(CoreError::Compose(format!(
            "unsupported short port syntax in `{scope}`"
        ))),
    }
}

fn parse_volumes(
    node: &Yaml,
    base_dir: &Path,
    service_scope: &str,
    warnings: &mut Vec<ComposeWarning>,
) -> Result<Vec<ComposeVolumeMount>, CoreError> {
    let scope = format!("{service_scope}.volumes");
    let Some(items) = node.as_vec() else {
        if matches!(node, Yaml::Null) {
            return Ok(Vec::new());
        }
        return Err(CoreError::Yaml(format!("`{scope}` must be a sequence")));
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Yaml::String(raw) => out.push(parse_short_volume(raw, base_dir, &scope)?),
            Yaml::Hash(map) => {
                let mount_type = match lookup_key(map, "type")
                    .and_then(Yaml::as_str)
                    .unwrap_or("volume")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "bind" => ComposeMountType::Bind,
                    "volume" => ComposeMountType::Volume,
                    "tmpfs" => ComposeMountType::Tmpfs,
                    other => {
                        return Err(CoreError::Compose(format!(
                            "unsupported volume mount type `{other}` in `{scope}`"
                        )));
                    }
                };
                let target = lookup_key(map, "target")
                    .and_then(Yaml::as_str)
                    .ok_or_else(|| {
                        CoreError::Compose(format!(
                            "long-form volume in `{scope}` missing `target`"
                        ))
                    })?
                    .to_owned();
                let raw_source = lookup_key(map, "source")
                    .map(|v| yaml_to_opt_string(v, &format!("{scope}.source")))
                    .transpose()?
                    .flatten();
                let (source, relative_host_resolved) = match (mount_type, raw_source) {
                    (ComposeMountType::Bind, Some(src)) => {
                        let is_rel = is_relative_host_path(&src);
                        let resolved = if is_rel {
                            resolve_host_path(&src, base_dir)
                                .to_string_lossy()
                                .into_owned()
                        } else {
                            src
                        };
                        (Some(resolved), is_rel)
                    }
                    (_, other) => (other, false),
                };
                let read_only = lookup_key(map, "read_only")
                    .map(|v| parse_boolish(v, &format!("{scope}.read_only")))
                    .transpose()?
                    .unwrap_or(false);

                let mut ignored_options = Vec::new();
                if let Some(bind_map) = lookup_key(map, "bind").and_then(Yaml::as_hash) {
                    for (bk, _) in bind_map {
                        if let Some(bkey) = bk.as_str() {
                            ignored_options.push(format!("bind.{bkey}"));
                        }
                    }
                }
                if let Some(vol_map) = lookup_key(map, "volume").and_then(Yaml::as_hash) {
                    for (vk, _) in vol_map {
                        if let Some(vkey) = vk.as_str() {
                            ignored_options.push(format!("volume.{vkey}"));
                        }
                    }
                }
                if lookup_key(map, "consistency").is_some() {
                    ignored_options.push("consistency".to_owned());
                }
                if let Some(tmpfs_map) = lookup_key(map, "tmpfs").and_then(Yaml::as_hash) {
                    for (tk, _) in tmpfs_map {
                        if let Some(tkey) = tk.as_str() {
                            ignored_options.push(format!("tmpfs.{tkey}"));
                        }
                    }
                }
                ignored_options.sort();
                ignored_options.dedup();
                for opt in &ignored_options {
                    warnings.push(ComposeWarning {
                        scope: service_scope.to_owned(),
                        key: "volumes".to_owned(),
                        message: format!("volume sub-option `{opt}` is ignored by wslc"),
                    });
                }

                out.push(ComposeVolumeMount {
                    mount_type,
                    source,
                    target,
                    read_only,
                    relative_host_resolved,
                    ignored_options,
                });
            }
            _ => {
                return Err(CoreError::Yaml(format!(
                    "invalid volume entry in `{scope}`"
                )));
            }
        }
    }
    Ok(out)
}

fn parse_short_volume(
    raw: &str,
    base_dir: &Path,
    scope: &str,
) -> Result<ComposeVolumeMount, CoreError> {
    let parts = split_volume_spec(raw);
    match parts.as_slice() {
        [target] => Ok(ComposeVolumeMount {
            mount_type: ComposeMountType::Volume,
            source: None,
            target: (*target).to_owned(),
            read_only: false,
            relative_host_resolved: false,
            ignored_options: Vec::new(),
        }),
        [src, target] => build_short_mount(src, target, None, base_dir),
        [src, target, mode] => build_short_mount(src, target, Some(*mode), base_dir),
        _ => Err(CoreError::Compose(format!(
            "unsupported short volume syntax in `{scope}`"
        ))),
    }
}

fn build_short_mount(
    src: &str,
    target: &str,
    mode: Option<&str>,
    base_dir: &Path,
) -> Result<ComposeVolumeMount, CoreError> {
    let read_only = mode.is_some_and(|m| m.split(',').any(|tok| tok.eq_ignore_ascii_case("ro")));
    let is_bind = looks_like_host_path(src);
    if is_bind {
        let is_rel = is_relative_host_path(src);
        let resolved = if is_rel {
            resolve_host_path(src, base_dir)
                .to_string_lossy()
                .into_owned()
        } else {
            src.to_owned()
        };
        Ok(ComposeVolumeMount {
            mount_type: ComposeMountType::Bind,
            source: Some(resolved),
            target: target.to_owned(),
            read_only,
            relative_host_resolved: is_rel,
            ignored_options: Vec::new(),
        })
    } else {
        Ok(ComposeVolumeMount {
            mount_type: ComposeMountType::Volume,
            source: Some(src.to_owned()),
            target: target.to_owned(),
            read_only,
            relative_host_resolved: false,
            ignored_options: Vec::new(),
        })
    }
}

fn split_volume_spec(spec: &str) -> Vec<&str> {
    let bytes = spec.as_bytes();
    let skip_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let mut parts = Vec::new();
    let mut start = 0_usize;
    let search_from = if skip_drive { 3 } else { 0 };
    for (idx, ch) in spec[search_from..].char_indices() {
        let abs = search_from + idx;
        if ch == ':' {
            parts.push(&spec[start..abs]);
            start = abs + 1;
        }
    }
    parts.push(&spec[start..]);
    parts
}

fn looks_like_host_path(src: &str) -> bool {
    let b = src.as_bytes();
    let is_drive = b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/');
    src.starts_with('.')
        || src.starts_with('/')
        || src.starts_with('\\')
        || src.starts_with('~')
        || src.contains('/')
        || src.contains('\\')
        || is_drive
}

fn is_relative_host_path(src: &str) -> bool {
    let b = src.as_bytes();
    let is_drive = b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/');
    !(src.starts_with('/') || src.starts_with('\\') || is_drive)
}

pub(crate) fn resolve_host_path(raw: &str, base_dir: &Path) -> PathBuf {
    let p = Path::new(raw);
    let joined = if p.is_absolute() || !is_relative_host_path(raw) {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    };
    normalize_path(&joined)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn parse_service_networks(
    node: &Yaml,
    scope: &str,
) -> Result<BTreeMap<String, ComposeServiceNetwork>, CoreError> {
    let mut out = BTreeMap::new();
    match node {
        Yaml::Null => Ok(out),
        Yaml::Array(items) => {
            for item in items {
                let net_name = yaml_scalar_to_string(item, scope)?;
                out.insert(net_name, ComposeServiceNetwork::default());
            }
            Ok(out)
        }
        Yaml::Hash(map) => {
            for (k, v) in map {
                let net_name = k
                    .as_str()
                    .ok_or_else(|| CoreError::Yaml(format!("non-string key in `{scope}`")))?;
                let mut cfg = ComposeServiceNetwork::default();
                if let Some(sub) = v.as_hash() {
                    if let Some(aliases) = lookup_key(sub, "aliases") {
                        cfg.aliases =
                            parse_string_or_list(aliases, &format!("{scope}.{net_name}.aliases"))?;
                    }
                    if let Some(ip) = lookup_key(sub, "ipv4_address") {
                        cfg.ipv4_address =
                            yaml_to_opt_string(ip, &format!("{scope}.{net_name}.ipv4_address"))?;
                    }
                }
                out.insert(net_name.to_owned(), cfg);
            }
            Ok(out)
        }
        _ => Err(CoreError::Yaml(format!(
            "`{scope}` must be a sequence or mapping"
        ))),
    }
}

fn parse_depends_on(
    node: &Yaml,
    scope: &str,
) -> Result<BTreeMap<String, ComposeDependsOn>, CoreError> {
    let mut out = BTreeMap::new();
    match node {
        Yaml::Null => Ok(out),
        Yaml::Array(items) => {
            for item in items {
                let dep = yaml_scalar_to_string(item, scope)?;
                out.insert(dep, ComposeDependsOn::default());
            }
            Ok(out)
        }
        Yaml::Hash(map) => {
            for (k, v) in map {
                let dep = k
                    .as_str()
                    .ok_or_else(|| CoreError::Yaml(format!("non-string key in `{scope}`")))?;
                let mut cfg = ComposeDependsOn::default();
                if let Some(sub) = v.as_hash() {
                    if let Some(cond) = lookup_key(sub, "condition").and_then(Yaml::as_str) {
                        cfg.condition = match cond {
                            "service_started" => DependsOnCondition::ServiceStarted,
                            "service_healthy" => DependsOnCondition::ServiceHealthy,
                            "service_completed_successfully" => {
                                DependsOnCondition::ServiceCompletedSuccessfully
                            }
                            other => {
                                return Err(CoreError::Compose(format!(
                                    "unsupported depends_on condition `{other}` at `{scope}.{dep}`"
                                )));
                            }
                        };
                    }
                    if let Some(restart) = lookup_key(sub, "restart") {
                        cfg.restart = parse_boolish(restart, &format!("{scope}.{dep}.restart"))?;
                    }
                }
                out.insert(dep.to_owned(), cfg);
            }
            Ok(out)
        }
        _ => Err(CoreError::Yaml(format!(
            "`{scope}` must be a sequence or mapping"
        ))),
    }
}

fn parse_healthcheck(node: &Yaml, scope: &str) -> Result<Option<ComposeHealthcheck>, CoreError> {
    if matches!(node, Yaml::Null) {
        return Ok(None);
    }
    let map = node
        .as_hash()
        .ok_or_else(|| CoreError::Yaml(format!("`{scope}` must be a mapping")))?;
    let mut hc = ComposeHealthcheck::default();
    if let Some(test) = lookup_key(map, "test") {
        hc.test = parse_command(test, &format!("{scope}.test"))?;
    }
    if let Some(interval) = lookup_key(map, "interval") {
        hc.interval = yaml_to_opt_string(interval, &format!("{scope}.interval"))?;
    }
    if let Some(timeout) = lookup_key(map, "timeout") {
        hc.timeout = yaml_to_opt_string(timeout, &format!("{scope}.timeout"))?;
    }
    if let Some(retries) = lookup_key(map, "retries") {
        let parsed = retries
            .as_i64()
            .or_else(|| retries.as_str().and_then(|s| s.parse().ok()))
            .and_then(|n| u32::try_from(n).ok());
        hc.retries = parsed;
    }
    if let Some(sp) = lookup_key(map, "start_period") {
        hc.start_period = yaml_to_opt_string(sp, &format!("{scope}.start_period"))?;
    }
    if let Some(si) = lookup_key(map, "start_interval") {
        hc.start_interval = yaml_to_opt_string(si, &format!("{scope}.start_interval"))?;
    }
    if let Some(disable) = lookup_key(map, "disable") {
        hc.disable = parse_boolish(disable, &format!("{scope}.disable"))?;
    }
    Ok(Some(hc))
}

fn parse_deploy_limits(
    node: &Yaml,
    svc: &mut ComposeServiceSpec,
    scope: &str,
) -> Result<(), CoreError> {
    let Some(deploy) = node.as_hash() else {
        return Ok(());
    };
    let Some(resources) = lookup_key(deploy, "resources").and_then(Yaml::as_hash) else {
        return Ok(());
    };
    let Some(limits) = lookup_key(resources, "limits").and_then(Yaml::as_hash) else {
        return Ok(());
    };
    if svc.cpus.is_none()
        && let Some(cpus) = lookup_key(limits, "cpus")
    {
        svc.cpus = yaml_to_opt_string(cpus, &format!("{scope}.resources.limits.cpus"))?;
    }
    if svc.mem_limit.is_none()
        && let Some(mem) = lookup_key(limits, "memory")
    {
        svc.mem_limit = yaml_to_opt_string(mem, &format!("{scope}.resources.limits.memory"))?;
    }
    Ok(())
}

fn parse_ulimits(node: &Yaml, scope: &str) -> Result<Vec<String>, CoreError> {
    let mut out = Vec::new();
    match node {
        Yaml::Null => Ok(out),
        Yaml::Hash(map) => {
            for (k, v) in map {
                let name = k
                    .as_str()
                    .ok_or_else(|| CoreError::Yaml(format!("non-string key in `{scope}`")))?;
                match v {
                    Yaml::Integer(n) => out.push(format!("{name}={n}")),
                    Yaml::String(s) => out.push(format!("{name}={s}")),
                    Yaml::Hash(sub) => {
                        let soft = lookup_key(sub, "soft")
                            .map(|val| yaml_scalar_to_string(val, scope))
                            .transpose()?;
                        let hard = lookup_key(sub, "hard")
                            .map(|val| yaml_scalar_to_string(val, scope))
                            .transpose()?;
                        match (soft, hard) {
                            (Some(s), Some(h)) => out.push(format!("{name}={s}:{h}")),
                            (Some(s), None) => out.push(format!("{name}={s}")),
                            (None, Some(h)) => out.push(format!("{name}={h}")),
                            (None, None) => {}
                        }
                    }
                    _ => {
                        return Err(CoreError::Yaml(format!(
                            "invalid ulimit entry for `{name}` in `{scope}`"
                        )));
                    }
                }
            }
            out.sort();
            Ok(out)
        }
        _ => Err(CoreError::Yaml(format!("`{scope}` must be a mapping"))),
    }
}

fn parse_string_or_list(node: &Yaml, scope: &str) -> Result<Vec<String>, CoreError> {
    match node {
        Yaml::Null => Ok(Vec::new()),
        Yaml::Array(items) => items
            .iter()
            .map(|item| yaml_scalar_to_string(item, scope))
            .collect(),
        other => Ok(vec![yaml_scalar_to_string(other, scope)?]),
    }
}

fn parse_boolish(node: &Yaml, scope: &str) -> Result<bool, CoreError> {
    match node {
        Yaml::Boolean(b) => Ok(*b),
        Yaml::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Ok(true),
            "false" | "no" | "0" => Ok(false),
            _ => Err(CoreError::Yaml(format!("invalid boolean at `{scope}`"))),
        },
        Yaml::Hash(_) => Ok(true),
        Yaml::Null => Ok(false),
        _ => Err(CoreError::Yaml(format!("invalid boolean at `{scope}`"))),
    }
}

fn yaml_to_opt_string(node: &Yaml, scope: &str) -> Result<Option<String>, CoreError> {
    if matches!(node, Yaml::Null) {
        return Ok(None);
    }
    Ok(Some(yaml_scalar_to_string(node, scope)?))
}

fn yaml_scalar_to_string(node: &Yaml, scope: &str) -> Result<String, CoreError> {
    match node {
        Yaml::String(s) => Ok(s.clone()),
        Yaml::Integer(i) => Ok(i.to_string()),
        Yaml::Real(r) => Ok(r.clone()),
        Yaml::Boolean(b) => Ok(b.to_string()),
        _ => Err(CoreError::Yaml(format!(
            "expected scalar value at `{scope}`"
        ))),
    }
}

fn lookup_key<'a>(map: &'a YamlHash, key: &str) -> Option<&'a Yaml> {
    map.get(&Yaml::String(key.to_owned()))
}
