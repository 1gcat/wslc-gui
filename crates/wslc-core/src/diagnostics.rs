use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use wslc_driver::{EngineCapabilities, RemoteStatus};

/// Maximum tail size included from recent logs in exported diagnostic reports.
pub const MAX_DIAGNOSTIC_LOG_BYTES: usize = 64 * 1024;

/// Structured inputs assembled into a redacted diagnostic report.
pub struct DiagnosticsInput<'a> {
    pub app_version: &'a str,
    pub install_kind: &'a str,
    pub os_info: &'a str,
    pub wslc_version: &'a str,
    pub capabilities: Option<&'a EngineCapabilities>,
    pub remote_status: &'a RemoteStatus,
    pub recent_logs: &'a str,
}

/// Builds secret-scrubbed plain-text diagnostic reports suitable for bug reports.
pub struct DiagnosticsExporter;

impl DiagnosticsExporter {
    /// Builds a structured plain-text diagnostic report and scrubs credentials,
    /// tokens, passwords, PEM private keys, and URL userinfo before returning.
    #[must_use]
    pub fn build_redacted_report(input: &DiagnosticsInput<'_>) -> String {
        let mut report = String::new();
        let _ = writeln!(report, "wslc-gui diagnostic report");
        let _ = writeln!(report, "==========================");
        let _ = writeln!(report, "app_version: {}", input.app_version);
        let _ = writeln!(report, "install_kind: {}", input.install_kind);
        let _ = writeln!(report, "os_info: {}", input.os_info);
        let _ = writeln!(report, "wslc_version: {}", input.wslc_version);
        let _ = writeln!(report, "remote_status: {:?}", input.remote_status);

        let _ = writeln!(report);
        let _ = writeln!(report, "[capabilities]");
        if let Some(caps) = input.capabilities {
            let _ = writeln!(report, "raw_version: {}", caps.raw_version);
            let _ = writeln!(report, "parsed_version: {:?}", caps.parsed_version);
            for (group, subs) in &caps.subcommands {
                let list: Vec<&str> = subs.iter().map(String::as_str).collect();
                let label = if group.is_empty() { "<root>" } else { group };
                let _ = writeln!(report, "subcommands[{label}]: {}", list.join(", "));
            }
            for (cmd, flags) in &caps.flags {
                let list: Vec<&str> = flags.iter().map(String::as_str).collect();
                let label = if cmd.is_empty() { "<root>" } else { cmd };
                let _ = writeln!(report, "flags[{label}]: {}", list.join(", "));
            }
        } else {
            let _ = writeln!(report, "unavailable");
        }

        let _ = writeln!(report);
        let _ = writeln!(report, "[recent_logs]");
        let log_tail = tail_utf8(input.recent_logs, MAX_DIAGNOSTIC_LOG_BYTES);
        if log_tail.trim().is_empty() {
            let _ = writeln!(report, "(no recent log entries)");
        } else {
            report.push_str(log_tail);
            if !log_tail.ends_with('\n') {
                report.push('\n');
            }
        }

        Self::scrub_secrets(&report)
    }

    /// Reads the tail of the most recently modified log file in `logs_dir`.
    #[must_use]
    pub fn read_recent_logs(logs_dir: &Path, max_bytes: usize) -> String {
        let entries = match fs::read_dir(logs_dir) {
            Ok(entries) => entries,
            Err(_) => return String::new(),
        };

        let mut latest: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            match &latest {
                Some((prev_time, _)) if modified <= *prev_time => {}
                _ => latest = Some((modified, path)),
            }
        }

        let Some((_, latest_path)) = latest else {
            return String::new();
        };
        let Ok(content) = fs::read_to_string(latest_path) else {
            return String::new();
        };
        tail_utf8(&content, max_bytes).to_owned()
    }

    /// Redacts PEM private keys, URL credentials, `Authorization` headers,
    /// `Bearer`/`Basic` credentials, and secret/token/password/api_key assignments.
    #[must_use]
    pub fn scrub_secrets(text: &str) -> String {
        static PEM_RE: OnceLock<Regex> = OnceLock::new();
        static URL_CRED_RE: OnceLock<Regex> = OnceLock::new();
        static AUTH_SCHEME_RE: OnceLock<Regex> = OnceLock::new();
        static AUTH_HEADER_RE: OnceLock<Regex> = OnceLock::new();
        static BEARER_RE: OnceLock<Regex> = OnceLock::new();
        static KV_SECRET_RE: OnceLock<Regex> = OnceLock::new();

        let pem_re = PEM_RE.get_or_init(|| {
            Regex::new(
                r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            )
            .expect("PEM redaction regex must compile")
        });
        let url_cred_re = URL_CRED_RE.get_or_init(|| {
            Regex::new(r"([a-zA-Z][a-zA-Z0-9+.-]*://)[^/\s:@]+(?::[^/\s@]*)?@")
                .expect("URL credential regex must compile")
        });
        let auth_scheme_re = AUTH_SCHEME_RE.get_or_init(|| {
            Regex::new(r#"(?i)(authorization["']?\s*[:=]\s*)(bearer|basic)\s+[^\s"',;]+"#)
                .expect("Authorization scheme regex must compile")
        });
        let auth_header_re = AUTH_HEADER_RE.get_or_init(|| {
            Regex::new(r#"(?i)(authorization["']?\s*[:=]\s*)[^\r\n]+"#)
                .expect("Authorization header regex must compile")
        });
        let bearer_re = BEARER_RE.get_or_init(|| {
            Regex::new(r#"(?i)\b(bearer)\s+[^\s"',;]+"#).expect("Bearer token regex must compile")
        });
        let kv_secret_re = KV_SECRET_RE.get_or_init(|| {
            Regex::new(
                r#"(?i)(\b[a-z0-9_-]*(?:password|passwd|secret|token|api[_-]?key)[a-z0-9_-]*\b["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;&"']+)"#,
            )
            .expect("key-value secret regex must compile")
        });

        let step1 = pem_re.replace_all(text, "***");
        let step2 = url_cred_re.replace_all(&step1, "${1}***@");
        let step3 = auth_scheme_re.replace_all(&step2, "${1}${2} ***");
        let step4 = auth_header_re.replace_all(&step3, "${1}***");
        let step5 = bearer_re.replace_all(&step4, "${1} ***");
        kv_secret_re.replace_all(&step5, "${1}***").into_owned()
    }
}

fn tail_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}
