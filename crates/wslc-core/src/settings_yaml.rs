use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use yaml_rust2::{Yaml, YamlLoader};

use crate::error::CoreError;
use crate::paths::{AppPaths, atomic_write_str};

const KEY_CREDENTIAL_STORE: &str = "credentialStore";
const KEY_SESSION: &str = "session";

const KEY_CPU_COUNT: &str = "cpuCount";
const KEY_MEMORY_SIZE: &str = "memorySize";
const KEY_MAX_STORAGE_SIZE: &str = "maxStorageSize";
const KEY_STORAGE_PATH: &str = "storagePath";
const KEY_DEFAULT_BINDING_ADDRESS: &str = "defaultBindingAddress";
const KEY_HOST_LOOPBACK: &str = "hostLoopback";
const KEY_IDLE_TIMEOUT: &str = "idleTimeout";

/// Known keys under `session:` in `%LOCALAPPDATA%\wslc\settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSettings {
    pub cpu_count: Option<String>,
    pub memory_size: Option<String>,
    pub max_storage_size: Option<String>,
    pub storage_path: Option<String>,
    pub default_binding_address: Option<String>,
    pub host_loopback: Option<bool>,
    pub idle_timeout: Option<String>,
}

/// Typed projection over `%LOCALAPPDATA%\wslc\settings.yaml`.
///
/// Unknown top-level and `session.*` keys are intentionally left untouched on
/// disk by [`SessionSettingsStore::write_preserving`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WslcSettingsFile {
    pub session: SessionSettings,
    pub credential_store: Option<String>,
}

/// Forward-compatible, comment- and unknown-key-preserving editor for `wslc`'s
/// `settings.yaml`.
#[derive(Debug, Clone)]
pub struct SessionSettingsStore {
    path: PathBuf,
}

impl SessionSettingsStore {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[must_use]
    pub fn from_paths(paths: &AppPaths) -> Self {
        Self::new(paths.wslc_settings_yaml())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Parses `settings.yaml` using `yaml-rust2`. Missing or empty files yield
    /// [`WslcSettingsFile::default`].
    pub fn read(&self) -> Result<WslcSettingsFile, CoreError> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(WslcSettingsFile::default());
            }
            Err(err) => return Err(CoreError::Io(err)),
        };

        parse_settings_yaml(&raw)
    }

    /// Updates known scalar keys in place while preserving existing comments,
    /// blank lines, indentation, line endings, and unknown future keys.
    pub fn write_preserving(&self, updated: &WslcSettingsFile) -> Result<(), CoreError> {
        let existing = match fs::read_to_string(&self.path) {
            Ok(raw) => {
                // Fail closed before touching disk if the existing file is malformed YAML.
                let _ = parse_settings_yaml(&raw)?;
                Some(raw)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(CoreError::Io(err)),
        };

        let rendered = match existing {
            Some(raw) => apply_surgical_updates(&raw, updated)?,
            None => apply_surgical_updates("", updated)?,
        };

        // Sanity-check that the produced YAML parses cleanly before replacing the file.
        let _ = parse_settings_yaml(&rendered)?;
        atomic_write_str(&self.path, &rendered)
    }
}

fn parse_settings_yaml(raw: &str) -> Result<WslcSettingsFile, CoreError> {
    let docs = YamlLoader::load_from_str(raw).map_err(|err| CoreError::Yaml(err.to_string()))?;
    let Some(root) = docs.first() else {
        return Ok(WslcSettingsFile::default());
    };
    if matches!(root, Yaml::Null) {
        return Ok(WslcSettingsFile::default());
    }
    let Some(root_map) = root.as_hash() else {
        return Err(CoreError::Yaml(
            "expected top-level YAML mapping in settings.yaml".to_owned(),
        ));
    };

    let credential_store = lookup_string(root_map, KEY_CREDENTIAL_STORE);
    let session = match lookup_value(root_map, KEY_SESSION) {
        None | Some(Yaml::Null) => SessionSettings::default(),
        Some(Yaml::Hash(map)) => SessionSettings {
            cpu_count: lookup_string(map, KEY_CPU_COUNT),
            memory_size: lookup_string(map, KEY_MEMORY_SIZE),
            max_storage_size: lookup_string(map, KEY_MAX_STORAGE_SIZE),
            storage_path: lookup_string(map, KEY_STORAGE_PATH),
            default_binding_address: lookup_string(map, KEY_DEFAULT_BINDING_ADDRESS),
            host_loopback: lookup_bool(map, KEY_HOST_LOOPBACK),
            idle_timeout: lookup_string(map, KEY_IDLE_TIMEOUT),
        },
        Some(_) => {
            return Err(CoreError::Yaml(
                "expected `session` to be a YAML mapping in settings.yaml".to_owned(),
            ));
        }
    };

    Ok(WslcSettingsFile {
        session,
        credential_store,
    })
}

fn lookup_value<'a>(map: &'a yaml_rust2::yaml::Hash, key: &str) -> Option<&'a Yaml> {
    map.get(&Yaml::String(key.to_owned()))
}

fn lookup_string(map: &yaml_rust2::yaml::Hash, key: &str) -> Option<String> {
    lookup_value(map, key).and_then(yaml_scalar_to_string)
}

fn lookup_bool(map: &yaml_rust2::yaml::Hash, key: &str) -> Option<bool> {
    match lookup_value(map, key) {
        Some(Yaml::Boolean(val)) => Some(*val),
        Some(Yaml::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn yaml_scalar_to_string(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Real(r) => Some(r.clone()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

#[derive(Clone)]
enum ScalarValue {
    String(String),
    Bool(bool),
}

impl ScalarValue {
    fn format_yaml(&self) -> String {
        match self {
            Self::String(s) => format_yaml_double_quoted(s),
            Self::Bool(b) => {
                if *b {
                    "true".to_owned()
                } else {
                    "false".to_owned()
                }
            }
        }
    }

    fn matches_raw_yaml(&self, raw_value: &str) -> bool {
        let trimmed = raw_value.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Ok(docs) = YamlLoader::load_from_str(trimmed) else {
            return false;
        };
        let Some(doc) = docs.first() else {
            return false;
        };
        match self {
            Self::String(expected) => yaml_scalar_to_string(doc).as_deref() == Some(expected),
            Self::Bool(expected) => match doc {
                Yaml::Boolean(actual) => actual == expected,
                Yaml::String(text) => {
                    text.trim()
                        .eq_ignore_ascii_case(if *expected { "true" } else { "false" })
                }
                _ => false,
            },
        }
    }
}

fn format_yaml_double_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

struct KeyUpdate {
    key: &'static str,
    value: Option<ScalarValue>,
    handled: bool,
}

fn session_updates(session: &SessionSettings) -> Vec<KeyUpdate> {
    vec![
        KeyUpdate {
            key: KEY_CPU_COUNT,
            value: session.cpu_count.clone().map(ScalarValue::String),
            handled: false,
        },
        KeyUpdate {
            key: KEY_MEMORY_SIZE,
            value: session.memory_size.clone().map(ScalarValue::String),
            handled: false,
        },
        KeyUpdate {
            key: KEY_MAX_STORAGE_SIZE,
            value: session.max_storage_size.clone().map(ScalarValue::String),
            handled: false,
        },
        KeyUpdate {
            key: KEY_STORAGE_PATH,
            value: session.storage_path.clone().map(ScalarValue::String),
            handled: false,
        },
        KeyUpdate {
            key: KEY_DEFAULT_BINDING_ADDRESS,
            value: session
                .default_binding_address
                .clone()
                .map(ScalarValue::String),
            handled: false,
        },
        KeyUpdate {
            key: KEY_HOST_LOOPBACK,
            value: session.host_loopback.map(ScalarValue::Bool),
            handled: false,
        },
        KeyUpdate {
            key: KEY_IDLE_TIMEOUT,
            value: session.idle_timeout.clone().map(ScalarValue::String),
            handled: false,
        },
    ]
}

struct ParsedLine<'a> {
    indent: usize,
    raw_key: &'a str,
    key: String,
    after_colon_ws: &'a str,
    value_raw: &'a str,
    comment_suffix: &'a str,
}

fn parse_mapping_line(line: &str) -> Option<ParsedLine<'_>> {
    let trimmed_start = line.trim_start_matches(' ');
    if trimmed_start.is_empty() || trimmed_start.starts_with('#') || trimmed_start.starts_with('\t')
    {
        return None;
    }
    let indent = line.len() - trimmed_start.len();

    let (raw_key, key, after_key) = parse_yaml_key(trimmed_start)?;
    let rest = after_key.strip_prefix(':')?;
    // A mapping colon must be followed by EOL, whitespace, or comment.
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }

    let ws_len = rest
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    let after_colon_ws = &rest[..ws_len];
    let body = &rest[ws_len..];
    let (value_raw, comment_suffix) = split_inline_comment(body);

    Some(ParsedLine {
        indent,
        raw_key,
        key,
        after_colon_ws,
        value_raw,
        comment_suffix,
    })
}

fn parse_yaml_key(input: &str) -> Option<(&str, String, &str)> {
    if let Some(rest) = input.strip_prefix('"') {
        let mut escaped = false;
        for (idx, ch) in rest.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                let raw_len = idx + 2;
                let key = rest[..idx].replace("\\\"", "\"").replace("\\\\", "\\");
                return Some((&input[..raw_len], key, &input[raw_len..]));
            }
        }
        return None;
    }

    if let Some(rest) = input.strip_prefix('\'') {
        let chars: Vec<(usize, char)> = rest.char_indices().collect();
        let mut i = 0;
        while i < chars.len() {
            let (idx, ch) = chars[i];
            if ch == '\'' {
                if chars.get(i + 1).is_some_and(|(_, next)| *next == '\'') {
                    i += 2;
                    continue;
                }
                let raw_len = idx + 2;
                let key = rest[..idx].replace("''", "'");
                return Some((&input[..raw_len], key, &input[raw_len..]));
            }
            i += 1;
        }
        return None;
    }

    let colon_idx = input.find(':')?;
    let raw = input[..colon_idx].trim_end();
    if raw.is_empty() || raw.contains(' ') {
        return None;
    }
    Some((&input[..colon_idx], raw.to_owned(), &input[colon_idx..]))
}

/// Splits a YAML value body into `(value_part, trailing_ws_and_comment)` while
/// respecting single- and double-quoted strings.
fn split_inline_comment(body: &str) -> (&str, &str) {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut prev_ws = true;
    let bytes = body.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            prev_ws = false;
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            prev_ws = false;
            i += 1;
            continue;
        }

        match b {
            b'"' => {
                in_double = true;
                prev_ws = false;
            }
            b'\'' => {
                in_single = true;
                prev_ws = false;
            }
            b'#' if prev_ws => {
                let value_end = body[..i].trim_end_matches([' ', '\t']).len();
                return (&body[..value_end], &body[value_end..]);
            }
            b' ' | b'\t' => prev_ws = true,
            _ => prev_ws = false,
        }
        i += 1;
    }

    let trimmed = body.trim_end_matches([' ', '\t']);
    let trailing = &body[trimmed.len()..];
    (trimmed, trailing)
}

fn rewrite_scalar_line(original: &str, parsed: &ParsedLine<'_>, new_value: &ScalarValue) -> String {
    if new_value.matches_raw_yaml(parsed.value_raw) {
        return original.to_owned();
    }
    let sep = if parsed.after_colon_ws.is_empty() {
        " "
    } else {
        parsed.after_colon_ws
    };
    let indent_str = " ".repeat(parsed.indent);
    format!(
        "{indent_str}{}:{sep}{}{}",
        parsed.raw_key,
        new_value.format_yaml(),
        parsed.comment_suffix
    )
}

fn apply_surgical_updates(raw: &str, updated: &WslcSettingsFile) -> Result<String, CoreError> {
    let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let had_trailing_newline = if raw.is_empty() {
        true
    } else {
        raw.ends_with('\n')
    };

    let mut lines: Vec<String> = if raw.is_empty() {
        Vec::new()
    } else {
        raw.split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
            .collect()
    };
    if raw.ends_with('\n') {
        lines.pop();
    }

    let mut cred_update = KeyUpdate {
        key: KEY_CREDENTIAL_STORE,
        value: updated.credential_store.clone().map(ScalarValue::String),
        handled: false,
    };
    let mut sess_updates = session_updates(&updated.session);
    let any_session_values = sess_updates.iter().any(|u| u.value.is_some());

    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 8);
    let mut in_session = false;
    let mut seen_session = false;
    let mut session_child_indent: Option<usize> = None;
    let mut session_insert_idx: Option<usize> = None;
    let mut doc_end_idx: Option<usize> = None;

    for line in &lines {
        let trimmed = line.trim();
        let is_blank_or_comment = trimmed.is_empty() || trimmed.starts_with('#');

        if !is_blank_or_comment && trimmed == "..." {
            if in_session {
                insert_pending_session_keys(
                    &mut out,
                    &mut sess_updates,
                    session_child_indent.unwrap_or(2),
                    session_insert_idx,
                );
                in_session = false;
            }
            doc_end_idx = Some(out.len());
            out.push(line.clone());
            continue;
        }

        if doc_end_idx.is_some() {
            out.push(line.clone());
            continue;
        }

        if is_blank_or_comment {
            out.push(line.clone());
            continue;
        }

        let leading_spaces = line.len() - line.trim_start_matches(' ').len();

        if in_session {
            if leading_spaces == 0 {
                insert_pending_session_keys(
                    &mut out,
                    &mut sess_updates,
                    session_child_indent.unwrap_or(2),
                    session_insert_idx,
                );
                in_session = false;
            } else {
                let child_indent = *session_child_indent.get_or_insert(leading_spaces);
                if leading_spaces == child_indent
                    && let Some(parsed) = parse_mapping_line(line)
                    && let Some(update) = sess_updates.iter_mut().find(|u| u.key == parsed.key)
                {
                    update.handled = true;
                    match &update.value {
                        Some(new_val) => {
                            out.push(rewrite_scalar_line(line, &parsed, new_val));
                            session_insert_idx = Some(out.len());
                        }
                        None => {
                            // Explicitly cleared known scalar key: omit this line only.
                        }
                    }
                    continue;
                }
                out.push(line.clone());
                session_insert_idx = Some(out.len());
                continue;
            }
        }

        if leading_spaces == 0
            && let Some(parsed) = parse_mapping_line(line)
        {
            if parsed.key == KEY_SESSION {
                seen_session = true;
                let val_trimmed = parsed.value_raw.trim();
                if val_trimmed.is_empty() || val_trimmed == "null" || val_trimmed == "~" {
                    in_session = true;
                    if !val_trimmed.is_empty() && any_session_values {
                        out.push(format!("{}:{}", parsed.raw_key, parsed.comment_suffix));
                    } else {
                        out.push(line.clone());
                    }
                    session_insert_idx = Some(out.len());
                    continue;
                }
                if val_trimmed == "{}" {
                    if any_session_values {
                        in_session = true;
                        out.push(format!("{}:{}", parsed.raw_key, parsed.comment_suffix));
                        session_insert_idx = Some(out.len());
                    } else {
                        out.push(line.clone());
                    }
                    continue;
                }
                if any_session_values {
                    return Err(CoreError::Yaml(
                        "cannot surgically edit non-empty flow mapping for `session`".to_owned(),
                    ));
                }
                out.push(line.clone());
                continue;
            }

            if parsed.key == KEY_CREDENTIAL_STORE {
                cred_update.handled = true;
                if let Some(new_val) = &cred_update.value {
                    out.push(rewrite_scalar_line(line, &parsed, new_val));
                }
                continue;
            }
        }

        out.push(line.clone());
    }

    if in_session {
        insert_pending_session_keys(
            &mut out,
            &mut sess_updates,
            session_child_indent.unwrap_or(2),
            session_insert_idx,
        );
    }

    let mut tail_additions = Vec::new();
    if !cred_update.handled
        && let Some(val) = &cred_update.value
    {
        tail_additions.push(format!("{KEY_CREDENTIAL_STORE}: {}", val.format_yaml()));
    }
    if !seen_session {
        let pending: Vec<String> = sess_updates
            .iter()
            .filter_map(|u| {
                u.value
                    .as_ref()
                    .map(|val| format!("  {}: {}", u.key, val.format_yaml()))
            })
            .collect();
        if !pending.is_empty() {
            tail_additions.push(format!("{KEY_SESSION}:"));
            tail_additions.extend(pending);
        }
    }

    if !tail_additions.is_empty() {
        let insert_at = doc_end_idx.unwrap_or(out.len());
        out.splice(insert_at..insert_at, tail_additions);
    }

    if out.is_empty() {
        return Ok(String::new());
    }

    let mut result = out.join(eol);
    if had_trailing_newline {
        result.push_str(eol);
    }
    Ok(result)
}

fn insert_pending_session_keys(
    out: &mut Vec<String>,
    updates: &mut [KeyUpdate],
    child_indent: usize,
    insert_idx: Option<usize>,
) {
    let indent = " ".repeat(child_indent);
    let mut additions = Vec::new();
    for update in updates {
        if !update.handled {
            update.handled = true;
            if let Some(val) = &update.value {
                additions.push(format!("{indent}{}: {}", update.key, val.format_yaml()));
            }
        }
    }
    if additions.is_empty() {
        return;
    }
    let idx = insert_idx.unwrap_or(out.len());
    out.splice(idx..idx, additions);
}
