use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use wslc_driver::{RunContainerOptions, SessionTarget};

use crate::error::CoreError;
use crate::paths::{AppPaths, atomic_write_str};

/// Saved container run preset persisted in `profiles.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRunProfile {
    pub name: String,
    #[serde(default)]
    pub session: SessionTarget,
    pub options: RunContainerOptions,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// Atomic JSON store for [`SavedRunProfile`] entries plus a `docker run` /
/// `wslc run` command-line importer.
#[derive(Debug, Clone)]
pub struct ProfileStore {
    path: PathBuf,
}

impl ProfileStore {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[must_use]
    pub fn from_paths(paths: &AppPaths) -> Self {
        Self::new(paths.profiles_file())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lists all saved run profiles. Returns an empty list when the file does
    /// not yet exist.
    pub fn list(&self) -> Result<Vec<SavedRunProfile>, CoreError> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(CoreError::Io(err)),
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str(&raw).map_err(|err| CoreError::Json(err.to_string()))
    }

    /// Inserts or replaces a profile matched by exact `name`.
    pub fn upsert(&self, mut profile: SavedRunProfile) -> Result<(), CoreError> {
        let name = profile.name.trim();
        if name.is_empty() {
            return Err(CoreError::Parse(
                "profile name must not be empty".to_owned(),
            ));
        }
        profile.name = name.to_owned();
        if profile.updated_at.is_none() {
            profile.updated_at = Some(Utc::now().to_rfc3339());
        }

        let mut profiles = self.list()?;
        if let Some(existing) = profiles.iter_mut().find(|item| item.name == profile.name) {
            *existing = profile;
        } else {
            profiles.push(profile);
        }

        self.write_all(&profiles)
    }

    /// Deletes the profile matching `name`, returning `true` if one was removed.
    pub fn delete(&self, name: &str) -> Result<bool, CoreError> {
        let mut profiles = self.list()?;
        let before = profiles.len();
        profiles.retain(|item| item.name != name);
        if profiles.len() == before {
            return Ok(false);
        }
        self.write_all(&profiles)?;
        Ok(true)
    }

    /// Parses a `docker run` / `wslc run` command string into
    /// [`RunContainerOptions`].
    pub fn parse_docker_run(cmd: &str) -> Result<RunContainerOptions, CoreError> {
        parse_docker_run(cmd)
    }

    fn write_all(&self, profiles: &[SavedRunProfile]) -> Result<(), CoreError> {
        let json = serde_json::to_string_pretty(profiles)
            .map_err(|err| CoreError::Json(err.to_string()))?;
        atomic_write_str(&self.path, &json)
    }
}

/// Parses a `docker [container] run` or `wslc [--session <name>] [container] run`
/// command string via `shlex::split` into typed [`RunContainerOptions`].
///
/// Bare `-e NAME` entries without `=` are represented as `(NAME, "")`.
/// Unrecognized flags before the image are preserved in `extra_args`.
pub fn parse_docker_run(cmd: &str) -> Result<RunContainerOptions, CoreError> {
    let tokens = shlex::split(cmd)
        .ok_or_else(|| CoreError::Parse("failed to tokenize command: unclosed quote".to_owned()))?;
    if tokens.is_empty() {
        return Err(CoreError::Parse("command is empty".to_owned()));
    }

    let mut idx = strip_run_prefix(&tokens)?;
    let mut opts = RunContainerOptions::default();

    while idx < tokens.len() {
        let token = &tokens[idx];

        if token == "--" {
            idx += 1;
            break;
        }

        if token.starts_with("--") {
            let (flag, inline_val) = match token.split_once('=') {
                Some((f, v)) => (f, Some(v)),
                None => (token.as_str(), None),
            };
            idx += 1;

            if apply_long_flag(&mut opts, flag, inline_val, &tokens, &mut idx)? {
                continue;
            }
            // Preserve unrecognized future flags verbatim.
            opts.extra_args.push(token.clone());
            continue;
        }

        if token.starts_with('-') && token.len() > 1 {
            idx += 1;
            parse_short_cluster(&mut opts, token, &tokens, &mut idx)?;
            continue;
        }

        // First positional argument is the image; everything after belongs to `command`.
        break;
    }

    if idx >= tokens.len() {
        return Err(CoreError::Parse(
            "missing container image in run command".to_owned(),
        ));
    }

    opts.image = tokens[idx].clone();
    if idx + 1 < tokens.len() {
        opts.command = tokens[idx + 1..].to_vec();
    }
    Ok(opts)
}

fn strip_run_prefix(tokens: &[String]) -> Result<usize, CoreError> {
    let exe = tokens[0].to_ascii_lowercase();
    let exe_base = exe
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(exe.as_str())
        .trim_end_matches(".exe");
    if exe_base != "docker" && exe_base != "wslc" {
        return Err(CoreError::Parse(format!(
            "expected `docker run` or `wslc run`, got `{}`",
            tokens[0]
        )));
    }

    let mut idx = 1;
    // Allow optional global `--session <name>` / `--session=<name>` on `wslc`.
    if exe_base == "wslc"
        && let Some(arg) = tokens.get(idx)
    {
        if arg == "--session" {
            if tokens.len() <= idx + 1 {
                return Err(CoreError::Parse("missing value for `--session`".to_owned()));
            }
            idx += 2;
        } else if arg.starts_with("--session=") {
            idx += 1;
        }
    }

    match (
        tokens.get(idx).map(String::as_str),
        tokens.get(idx + 1).map(String::as_str),
    ) {
        (Some("container"), Some("run")) => Ok(idx + 2),
        (Some("run"), _) => Ok(idx + 1),
        _ => Err(CoreError::Parse(
            "expected `run` or `container run` subcommand".to_owned(),
        )),
    }
}

fn take_value<'a>(
    flag: &str,
    inline_val: Option<&'a str>,
    tokens: &'a [String],
    idx: &mut usize,
) -> Result<&'a str, CoreError> {
    if let Some(val) = inline_val {
        return Ok(val);
    }
    let val = tokens
        .get(*idx)
        .ok_or_else(|| CoreError::Parse(format!("missing value for flag `{flag}`")))?;
    *idx += 1;
    Ok(val.as_str())
}

fn apply_long_flag(
    opts: &mut RunContainerOptions,
    flag: &str,
    inline_val: Option<&str>,
    tokens: &[String],
    idx: &mut usize,
) -> Result<bool, CoreError> {
    match flag {
        "--detach" => {
            opts.detach = true;
        }
        "--interactive" => {
            opts.interactive = true;
        }
        "--tty" => {
            opts.tty = true;
        }
        "--rm" => {
            opts.remove_on_exit = true;
        }
        "--publish-all" => {
            opts.publish_all = true;
        }
        "--no-healthcheck" => {
            opts.no_healthcheck = true;
        }
        "--name" => opts.name = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--publish" => opts
            .ports
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--env" => push_env(opts, take_value(flag, inline_val, tokens, idx)?),
        "--env-file" => opts
            .env_files
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--volume" => opts
            .volumes
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--mount" => opts
            .mounts
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--network" | "--net" => opts
            .networks
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--network-alias" => opts
            .network_aliases
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--ip" => opts.ip = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--dns" => opts
            .dns
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--dns-search" => opts
            .dns_search
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--dns-option" => opts
            .dns_options
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--restart" => opts.restart = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--cpus" => opts.cpus = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--memory" => opts.memory = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--shm-size" => {
            opts.shm_size = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--stop-signal" => {
            opts.stop_signal = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--stop-timeout" => {
            let raw = take_value(flag, inline_val, tokens, idx)?;
            let parsed = raw
                .parse::<i64>()
                .map_err(|_| CoreError::Parse(format!("invalid --stop-timeout value `{raw}`")))?;
            opts.stop_timeout = Some(parsed);
        }
        "--cap-add" => opts
            .cap_add
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--cap-drop" => opts
            .cap_drop
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--gpus" => opts.gpus = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--tmpfs" => opts
            .tmpfs
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--ulimit" => opts
            .ulimits
            .push(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--user" => opts.user = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--workdir" => opts.workdir = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--hostname" => {
            opts.hostname = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--domainname" => {
            opts.domainname = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--entrypoint" => {
            opts.entrypoint = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--label" => push_label(opts, take_value(flag, inline_val, tokens, idx)?),
        "--pull" => opts.pull = Some(take_value(flag, inline_val, tokens, idx)?.to_owned()),
        "--health-cmd" => {
            opts.health_cmd = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--health-interval" => {
            opts.health_interval = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--health-timeout" => {
            opts.health_timeout = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--health-retries" => {
            let raw = take_value(flag, inline_val, tokens, idx)?;
            let parsed = raw
                .parse::<u32>()
                .map_err(|_| CoreError::Parse(format!("invalid --health-retries value `{raw}`")))?;
            opts.health_retries = Some(parsed);
        }
        "--health-start-period" => {
            opts.health_start_period = Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        "--health-start-interval" => {
            opts.health_start_interval =
                Some(take_value(flag, inline_val, tokens, idx)?.to_owned());
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn parse_short_cluster(
    opts: &mut RunContainerOptions,
    token: &str,
    tokens: &[String],
    idx: &mut usize,
) -> Result<(), CoreError> {
    let chars = &token[1..];
    let mut pending_bools = (false, false, false, false);

    for (offset, ch) in chars.char_indices() {
        let next_pos = offset + ch.len_utf8();
        match ch {
            'd' => pending_bools.0 = true,
            'i' => pending_bools.1 = true,
            't' => pending_bools.2 = true,
            'P' => pending_bools.3 = true,
            'p' | 'e' | 'v' | 'm' | 'u' | 'w' | 'l' | 'h' => {
                apply_pending_bools(opts, pending_bools);
                let rest = &chars[next_pos..];
                let flag_name = format!("-{ch}");
                let val = if rest.is_empty() {
                    take_value(&flag_name, None, tokens, idx)?
                } else {
                    rest
                };
                match ch {
                    'p' => opts.ports.push(val.to_owned()),
                    'e' => push_env(opts, val),
                    'v' => opts.volumes.push(val.to_owned()),
                    'm' => opts.memory = Some(val.to_owned()),
                    'u' => opts.user = Some(val.to_owned()),
                    'w' => opts.workdir = Some(val.to_owned()),
                    'l' => push_label(opts, val),
                    'h' => opts.hostname = Some(val.to_owned()),
                    _ => unreachable!(),
                }
                return Ok(());
            }
            _ => {
                opts.extra_args.push(token.to_owned());
                return Ok(());
            }
        }
    }

    apply_pending_bools(opts, pending_bools);
    Ok(())
}

fn apply_pending_bools(opts: &mut RunContainerOptions, bools: (bool, bool, bool, bool)) {
    if bools.0 {
        opts.detach = true;
    }
    if bools.1 {
        opts.interactive = true;
    }
    if bools.2 {
        opts.tty = true;
    }
    if bools.3 {
        opts.publish_all = true;
    }
}

fn push_env(opts: &mut RunContainerOptions, raw: &str) {
    match raw.split_once('=') {
        Some((k, v)) => opts.env.push((k.to_owned(), v.to_owned())),
        None => opts.env.push((raw.to_owned(), String::new())),
    }
}

fn push_label(opts: &mut RunContainerOptions, raw: &str) {
    match raw.split_once('=') {
        Some((k, v)) => {
            opts.labels.insert(k.to_owned(), v.to_owned());
        }
        None => {
            opts.labels.insert(raw.to_owned(), String::new());
        }
    }
}
