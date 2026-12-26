use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serializer};
use serde_json::Value;

use crate::error::DriverError;
use crate::model::{ContainerPort, ContainerState, PortProtocol};

/// Strips leading UTF-8 BOM and localized banner lines prior to the first line
/// beginning with `[` or `{`.
#[must_use]
pub fn strip_banner(raw: &str) -> &str {
    let trimmed_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut offset = 0usize;
    for chunk in trimmed_bom.split_inclusive('\n') {
        let line = chunk.trim_start();
        if line.starts_with('[') || line.starts_with('{') {
            return &trimmed_bom[offset..];
        }
        offset += chunk.len();
    }
    let tail = trimmed_bom[offset..].trim_start();
    if tail.starts_with('[') || tail.starts_with('{') {
        &trimmed_bom[offset..]
    } else {
        ""
    }
}

/// Strips localized Microsoft copyright banners and parses either a JSON array
/// or NDJSON/concatenated JSON objects into a `Vec<T>`.
pub fn strip_banner_and_parse_list<T: DeserializeOwned>(raw: &str) -> Result<Vec<T>, DriverError> {
    let cleaned = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim();
    if cleaned.is_empty() || cleaned == "null" {
        return Ok(Vec::new());
    }

    let payload = strip_banner(cleaned).trim();
    if payload.is_empty() {
        tracing::warn!("wslc output contained no JSON payload");
        return Err(DriverError::ParseError);
    }

    if payload.starts_with('[') {
        return serde_json::from_str::<Vec<T>>(payload).map_err(|err| {
            tracing::warn!(error = %err, "failed to parse JSON array from wslc output");
            DriverError::ParseError
        });
    }

    let stream = serde_json::Deserializer::from_str(payload).into_iter::<T>();
    let mut items = Vec::new();
    for item in stream {
        match item {
            Ok(parsed) => items.push(parsed),
            Err(err) => {
                tracing::warn!(error = %err, "failed to parse NDJSON item from wslc output");
                return Err(DriverError::ParseError);
            }
        }
    }
    Ok(items)
}

/// Strips localized banners and parses a single JSON record, tolerating a
/// single-element array or an object emitted on its own line.
pub fn parse_single_or_line<T: DeserializeOwned>(raw: &str) -> Result<T, DriverError> {
    let payload = strip_banner(raw).trim();
    if payload.is_empty() {
        tracing::warn!("wslc output contained no JSON object");
        return Err(DriverError::ParseError);
    }

    if let Ok(value) = serde_json::from_str::<T>(payload) {
        return Ok(value);
    }

    if payload.starts_with('[')
        && let Ok(mut items) = serde_json::from_str::<Vec<T>>(payload)
        && items.len() == 1
        && let Some(only) = items.pop()
    {
        return Ok(only);
    }

    for line in payload.lines() {
        let candidate = line.trim();
        if candidate.starts_with('{')
            && let Ok(value) = serde_json::from_str::<T>(candidate)
        {
            return Ok(value);
        }
    }

    tracing::warn!("failed to parse single JSON record from wslc output");
    Err(DriverError::ParseError)
}

pub(crate) fn de_container_state<'de, D>(deserializer: D) -> Result<ContainerState, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(num) => num
            .as_i64()
            .map(container_state_from_code)
            .unwrap_or(ContainerState::Unknown),
        Value::String(text) => {
            let trimmed = text.trim();
            if let Ok(code) = trimmed.parse::<i64>() {
                container_state_from_code(code)
            } else {
                container_state_from_label(trimmed)
            }
        }
        _ => ContainerState::Unknown,
    })
}

const fn container_state_from_code(code: i64) -> ContainerState {
    match code {
        0 => ContainerState::Created,
        1 => ContainerState::Starting,
        2 => ContainerState::Running,
        3 => ContainerState::Stopping,
        4 => ContainerState::Exited,
        5 => ContainerState::Removing,
        _ => ContainerState::Unknown,
    }
}

fn container_state_from_label(label: &str) -> ContainerState {
    match label.to_ascii_lowercase().as_str() {
        "created" => ContainerState::Created,
        "starting" => ContainerState::Starting,
        "running" => ContainerState::Running,
        "restarting" => ContainerState::Restarting,
        "paused" => ContainerState::Paused,
        "stopping" => ContainerState::Stopping,
        "stopped" | "exited" => ContainerState::Exited,
        "removing" => ContainerState::Removing,
        "dead" => ContainerState::Dead,
        _ => ContainerState::Unknown,
    }
}

pub(crate) fn de_port_protocol<'de, D>(deserializer: D) -> Result<PortProtocol, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Null => PortProtocol::Tcp,
        Value::Number(num) => num
            .as_i64()
            .map(protocol_from_code)
            .unwrap_or_else(|| PortProtocol::Other(num.to_string())),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                PortProtocol::Tcp
            } else if let Ok(code) = trimmed.parse::<i64>() {
                protocol_from_code(code)
            } else {
                protocol_from_label(trimmed)
            }
        }
        Value::Object(map) => {
            if map.len() == 1
                && let Some(Value::String(other)) = map.get("other")
            {
                PortProtocol::Other(other.clone())
            } else {
                PortProtocol::Other(Value::Object(map).to_string())
            }
        }
        other => PortProtocol::Other(other.to_string()),
    })
}

fn protocol_from_code(code: i64) -> PortProtocol {
    match code {
        6 => PortProtocol::Tcp,
        17 => PortProtocol::Udp,
        132 => PortProtocol::Sctp,
        other => PortProtocol::Other(other.to_string()),
    }
}

fn protocol_from_label(label: &str) -> PortProtocol {
    match label.to_ascii_lowercase().as_str() {
        "tcp" => PortProtocol::Tcp,
        "udp" => PortProtocol::Udp,
        "sctp" => PortProtocol::Sctp,
        other => PortProtocol::Other(other.to_owned()),
    }
}

pub(crate) fn de_bool_lenient<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Bool(flag) => flag,
        Value::Number(num) => num.as_i64().is_some_and(|n| n != 0),
        Value::String(text) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        ),
        _ => false,
    })
}

pub(crate) fn de_opt_u16<'de, D>(deserializer: D) -> Result<Option<u16>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(num) => num.as_u64().and_then(|v| u16::try_from(v).ok()),
        Value::String(text) => text.trim().parse::<u16>().ok(),
        _ => None,
    })
}

pub(crate) fn de_opt_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(num) => num
            .as_u64()
            .or_else(|| num.as_f64().and_then(checked_f64_to_u64)),
        Value::String(text) => parse_size_bytes(&text),
        _ => None,
    })
}

pub(crate) fn de_opt_i64<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(num) => num.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    })
}

pub(crate) fn de_f64_lenient<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(num) => num.as_f64().unwrap_or(0.0),
        Value::String(text) => text
            .trim()
            .trim_end_matches('%')
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0),
        _ => 0.0,
    })
}

pub(crate) fn de_opt_datetime<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Null => None,
        Value::Number(num) => num.as_i64().and_then(datetime_from_unix),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else if let Ok(raw_int) = trimmed.parse::<i64>() {
                datetime_from_unix(raw_int)
            } else {
                parse_datetime_str(trimmed)
            }
        }
        _ => None,
    })
}

fn parse_datetime_str(trimmed: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }

    // Support Go's `time.Time.String()` format emitted by `wslc 3.x` JSON output, e.g.:
    // `2026-12-25 00:14:52.576493354 +0000 UTC` or `2026-12-25 08:14:52 +0800 CST m=+0.01`.
    let without_mono = trimmed.split(" m=").next().unwrap_or(trimmed).trim();
    let mut parts = without_mono.split_whitespace();
    let (Some(date), Some(time), Some(offset)) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let candidate = format!("{date} {time} {offset}");
    DateTime::parse_from_str(&candidate, "%Y-%m-%d %H:%M:%S%.f %z")
        .map(|dt| dt.with_timezone(&Utc))
        .ok()
}

pub(crate) fn ser_opt_datetime<S>(
    value: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(dt) => serializer.serialize_str(&dt.to_rfc3339()),
        None => serializer.serialize_none(),
    }
}

fn datetime_from_unix(value: i64) -> Option<DateTime<Utc>> {
    let abs = value.unsigned_abs();
    if abs >= 100_000_000_000_000_000 {
        Some(DateTime::from_timestamp_nanos(value))
    } else if abs >= 100_000_000_000_000 {
        DateTime::from_timestamp_micros(value)
    } else if abs >= 100_000_000_000 {
        DateTime::from_timestamp_millis(value)
    } else {
        DateTime::from_timestamp(value, 0)
    }
}

pub(crate) fn de_string_or_first_trimmed<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let raw = match value {
        Value::String(s) => s,
        Value::Array(items) => items
            .into_iter()
            .find_map(|item| match item {
                Value::String(s) => Some(s),
                _ => None,
            })
            .unwrap_or_default(),
        _ => String::new(),
    };
    Ok(raw.trim().trim_start_matches('/').to_owned())
}

pub(crate) fn de_string_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        Value::String(text) => text
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    })
}

pub(crate) fn de_labels<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let mut map = BTreeMap::new();
    match value {
        Value::Object(obj) => {
            for (k, v) in obj {
                let val_str = match v {
                    Value::String(s) => s,
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                map.insert(k, val_str);
            }
        }
        Value::String(text) => {
            for pair in text.split(',') {
                let pair = pair.trim();
                if pair.is_empty() {
                    continue;
                }
                if let Some((k, v)) = pair.split_once('=') {
                    map.insert(k.trim().to_owned(), v.trim().to_owned());
                } else {
                    map.insert(pair.to_owned(), String::new());
                }
            }
        }
        _ => {}
    }
    Ok(map)
}

pub(crate) fn de_container_ports<'de, D>(deserializer: D) -> Result<Vec<ContainerPort>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|item| match serde_json::from_value::<ContainerPort>(item) {
                Ok(port) => Some(port),
                Err(err) => {
                    tracing::debug!(error = %err, "skipping unrecognized container port entry");
                    None
                }
            })
            .collect(),
        Value::Object(map) => parse_port_map(map),
        Value::String(text) => parse_port_string_list(&text),
        _ => Vec::new(),
    })
}

fn parse_port_map(map: serde_json::Map<String, Value>) -> Vec<ContainerPort> {
    let mut ports = Vec::new();
    for (spec, bindings) in map {
        let (container_port, protocol) = parse_container_port_spec(&spec);
        match bindings {
            Value::Array(list) if !list.is_empty() => {
                for entry in list {
                    let host_ip = entry
                        .get("HostIp")
                        .or_else(|| entry.get("HostIP"))
                        .or_else(|| entry.get("host_ip"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let host_port = entry
                        .get("HostPort")
                        .or_else(|| entry.get("host_port"))
                        .and_then(|v| match v {
                            Value::String(s) => s.trim().parse::<u16>().ok(),
                            Value::Number(n) => n.as_u64().and_then(|u| u16::try_from(u).ok()),
                            _ => None,
                        });
                    ports.push(ContainerPort {
                        host_ip,
                        host_port,
                        container_port,
                        protocol: protocol.clone(),
                    });
                }
            }
            _ => ports.push(ContainerPort {
                host_ip: None,
                host_port: None,
                container_port,
                protocol,
            }),
        }
    }
    ports
}

fn parse_port_string_list(text: &str) -> Vec<ContainerPort> {
    let mut ports = Vec::new();
    for entry in text.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some((host_part, container_part)) = entry.split_once("->") {
            let (container_port, protocol) = parse_container_port_spec(container_part.trim());
            let (host_ip, host_port) = split_host_and_port(host_part.trim());
            ports.push(ContainerPort {
                host_ip,
                host_port,
                container_port,
                protocol,
            });
        } else {
            let (container_port, protocol) = parse_container_port_spec(entry);
            ports.push(ContainerPort {
                host_ip: None,
                host_port: None,
                container_port,
                protocol,
            });
        }
    }
    ports
}

fn parse_container_port_spec(spec: &str) -> (Option<u16>, PortProtocol) {
    if let Some((port_str, proto_str)) = spec.split_once('/') {
        let port = port_str.trim().parse::<u16>().ok();
        let proto = protocol_from_label(proto_str.trim());
        (port, proto)
    } else {
        (spec.trim().parse::<u16>().ok(), PortProtocol::Tcp)
    }
}

fn split_host_and_port(host_part: &str) -> (Option<String>, Option<u16>) {
    if let Some((ip, port_str)) = host_part.rsplit_once(':') {
        let cleaned_ip = ip.trim_start_matches('[').trim_end_matches(']');
        let host_ip = (!cleaned_ip.is_empty()).then(|| cleaned_ip.to_owned());
        let host_port = port_str.trim().parse::<u16>().ok();
        (host_ip, host_port)
    } else {
        (None, host_part.parse::<u16>().ok())
    }
}

fn parse_size_bytes(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(exact) = trimmed.parse::<u64>() {
        return Some(exact);
    }

    let split_idx = trimmed
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(trimmed.len());
    let num_part = trimmed[..split_idx].trim();
    let unit_part = trimmed[split_idx..].trim().to_ascii_lowercase();
    let value = num_part.parse::<f64>().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }

    let factor: f64 = match unit_part.as_str() {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" => 1_000.0,
        "ki" | "kib" => 1_024.0,
        "m" | "mb" => 1_000_000.0,
        "mi" | "mib" => 1_024.0 * 1_024.0,
        "g" | "gb" => 1_000_000_000.0,
        "gi" | "gib" => 1_024.0 * 1_024.0 * 1_024.0,
        "t" | "tb" => 1_000_000_000_000.0,
        "ti" | "tib" => 1_024.0_f64.powi(4),
        "p" | "pb" => 1_000_000_000_000_000.0,
        "pi" | "pib" => 1_024.0_f64.powi(5),
        _ => return None,
    };

    checked_f64_to_u64(value * factor)
}

fn checked_f64_to_u64(value: f64) -> Option<u64> {
    if !value.is_finite() || value < 0.0 || value > u64::MAX as f64 {
        return None;
    }
    Some(value.round() as u64)
}
