use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::Instant;

use chrono::Local;
use cpui::{Align, IconName, Side, Sizing, Ui};
use regex::Regex;
use wslc_driver::{PullImageOptions, SessionTarget, StreamChannel};

use crate::state::AppCommand;
use crate::theme::SemanticColors;
use crate::views::format_bytes;
use crate::widgets::{badge_pill, empty_state};

/// Sheet identifier for the right-side live Background Tasks & Logs drawer.
pub const TASK_DRAWER_SHEET_ID: &str = "background-tasks-sheet";

const MAX_TASK_HISTORY: usize = 30;
const MAX_TASK_LOG_LINES: usize = 2_000;

cpui::actions! {
    /// Action bound to pull-started toast buttons so clicking "View Progress" from any page
    /// opens the live Background Tasks & Logs drawer immediately.
    pub enum TaskDrawerAction {
        OpenLatest = "task-drawer-open-latest",
    }
}

/// High-level category of a tracked streaming background operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    PullImage,
}

/// Current lifecycle status of a [`BackgroundTask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// Selection scope for clearing tasks from the Task Queue panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskClearScope {
    /// Clear every task in the queue (cancelling any currently running tasks).
    All,
    /// Clear all non-running tasks (Succeeded, Failed, Cancelled).
    AllInactive,
    /// Clear only tasks currently in a specific status.
    ByStatus(TaskStatus),
}

/// Terminal outcome reported by the background worker when a task ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutcome {
    Succeeded,
    Failed(String),
    Cancelled,
}

/// Parsed phase for an OCI image layer during pull/push/build.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerStage {
    Waiting,
    Downloading,
    DownloadComplete,
    Verifying,
    Extracting,
    Complete,
    Exists,
    #[default]
    Other,
}

impl LayerStage {
    #[must_use]
    const fn label_key(self) -> &'static str {
        match self {
            Self::Waiting => "task-layer-waiting",
            Self::Downloading => "task-layer-downloading",
            Self::DownloadComplete => "task-layer-downloaded",
            Self::Verifying => "task-layer-verifying",
            Self::Extracting => "task-layer-extracting",
            Self::Complete => "task-layer-complete",
            Self::Exists => "task-layer-exists",
            Self::Other => "task-layer-working",
        }
    }

    #[must_use]
    const fn is_terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Exists)
    }
}

/// Live progress snapshot for a single image layer.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerProgress {
    pub id: String,
    pub stage: LayerStage,
    pub current_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub percent: Option<f64>,
    pub status_text: String,
}

const DOWNLOAD_PHASE_WEIGHT: f64 = 0.90;
const EXTRACT_PHASE_WEIGHT: f64 = 0.09;
const TINY_INSTANT_LAYER_BYTES: f64 = 64_000.0;

impl LayerProgress {
    /// Returns normalized two-phase per-layer progress in `0.0..=1.0`, mapping:
    /// - `Waiting` → `0.0`
    /// - `Downloading` → `0.00..=0.90` (exact `current / total` when known, smooth ramp otherwise)
    /// - `DownloadComplete` / `Verifying` → `0.90`
    /// - `Extracting` → `0.90..=0.99` (exact `current / total` when known, smooth ramp otherwise)
    /// - `Complete` / `Exists` → `1.00`
    ///
    /// Keeping Downloading and Extracting in distinct monotonic sub-ranges guarantees that
    /// switching from `Downloading 29.93MB/29.93MB` to `Extracting 327.7kB/29.93MB` NEVER
    /// causes layer or overall progress to jump backwards.
    #[must_use]
    pub fn fraction(&self) -> Option<f64> {
        let ratio = match (self.current_bytes, self.total_bytes) {
            (Some(cur), Some(tot)) if tot > 0 => Some((cur as f64 / tot as f64).clamp(0.0, 1.0)),
            _ => self.percent.map(|p| p.clamp(0.0, 1.0)),
        };

        match self.stage {
            LayerStage::Complete | LayerStage::Exists => Some(1.0),
            LayerStage::Waiting => Some(0.0),
            LayerStage::Downloading => {
                if let Some(r) = ratio {
                    Some(DOWNLOAD_PHASE_WEIGHT * r)
                } else if let Some(cur) = self.current_bytes
                    && cur > 0
                {
                    let mb = cur as f64 / 1_000_000.0;
                    Some(0.12 + 0.68 * (1.0 - 1.0 / (1.0 + mb / 4.0)))
                } else {
                    Some(0.05)
                }
            }
            LayerStage::DownloadComplete | LayerStage::Verifying => Some(DOWNLOAD_PHASE_WEIGHT),
            LayerStage::Extracting => {
                if let Some(r) = ratio {
                    Some(DOWNLOAD_PHASE_WEIGHT + EXTRACT_PHASE_WEIGHT * r)
                } else if let Some(cur) = self.current_bytes
                    && cur > 0
                {
                    let mb = cur as f64 / 1_000_000.0;
                    Some(DOWNLOAD_PHASE_WEIGHT + 0.08 * (1.0 - 1.0 / (1.0 + mb / 4.0)))
                } else {
                    Some(DOWNLOAD_PHASE_WEIGHT + 0.04)
                }
            }
            LayerStage::Other => ratio,
        }
    }

    /// True when this layer jumped past `Downloading` without ever streaming a byte counter
    /// or total size — typical of tiny metadata/config layers (32 B..100 kB).
    #[must_use]
    fn is_tiny_instant_layer(&self) -> bool {
        self.total_bytes.is_none()
            && self.downloaded_bytes == 0
            && matches!(
                self.stage,
                LayerStage::DownloadComplete | LayerStage::Verifying | LayerStage::Complete
            )
    }
}

/// Single captured log entry inside a [`BackgroundTask`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskLogEntry {
    pub timestamp: String,
    pub is_stderr: bool,
    pub text: String,
    pub layer_key: Option<String>,
    pub stage: LayerStage,
    pub from_cr: bool,
}

/// Saved pull parameters allowing one-click Retry from the task panel or banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRetryPull {
    pub session: SessionTarget,
    pub options: PullImageOptions,
    pub bypass_mirror: bool,
}

/// Full live state for one background streaming task (e.g. `wslc image pull`).
#[derive(Debug, Clone)]
pub struct BackgroundTask {
    pub id: u64,
    pub kind: TaskKind,
    pub session: SessionTarget,
    pub image_ref: String,
    pub resolved_ref: Option<String>,
    pub mirror_used: bool,
    pub status: TaskStatus,
    pub started_at: Instant,
    pub started_clock: String,
    pub finished_elapsed_secs: Option<u64>,
    pub latest_status: String,
    pub progress: Option<f64>,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub finalizing: bool,
    pub layers: Vec<LayerProgress>,
    pub logs: Vec<TaskLogEntry>,
    pub error_summary: Option<String>,
    pub banner_dismissed: bool,
    pub retry_pull: Option<TaskRetryPull>,
}

impl BackgroundTask {
    /// Elapsed wall-clock seconds since the task started (frozen once finished).
    #[must_use]
    pub fn elapsed_secs(&self) -> u64 {
        self.finished_elapsed_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs())
    }

    /// Formats the task's elapsed duration compactly (e.g. `12s` or `1m 05s`).
    #[must_use]
    pub fn elapsed_label(&self) -> String {
        let secs = self.elapsed_secs();
        if secs >= 60 {
            format!("{}m {:02}s", secs / 60, secs % 60)
        } else {
            format!("{secs}s")
        }
    }

    /// Combines all captured log lines into a copyable plain-text transcript.
    #[must_use]
    pub fn logs_as_text(&self) -> String {
        self.logs
            .iter()
            .map(|entry| format!("[{}] {}", entry.timestamp, entry.text))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn recompute_progress(&mut self, new_layer_discovered: bool) {
        if self.layers.is_empty() {
            return;
        }

        let mut known_total_sum: u64 = 0;
        let mut known_total_count: u64 = 0;
        let mut downloaded_with_total: u64 = 0;
        let mut downloaded_any: u64 = 0;

        for layer in &self.layers {
            downloaded_any = downloaded_any.saturating_add(layer.downloaded_bytes);
            if let Some(tot) = layer.total_bytes
                && tot > 0
            {
                known_total_sum = known_total_sum.saturating_add(tot);
                known_total_count += 1;
                // Once a layer has passed Downloading (DownloadComplete / Verifying /
                // Extracting / Complete / Exists), all `tot` bytes have been downloaded.
                let cur = match layer.stage {
                    LayerStage::DownloadComplete
                    | LayerStage::Verifying
                    | LayerStage::Extracting
                    | LayerStage::Complete
                    | LayerStage::Exists => tot,
                    LayerStage::Downloading => layer
                        .downloaded_bytes
                        .max(layer.current_bytes.unwrap_or(0))
                        .min(tot),
                    _ => layer.downloaded_bytes.min(tot),
                };
                downloaded_with_total = downloaded_with_total.saturating_add(cur);
            }
        }

        self.total_bytes = known_total_sum;
        self.downloaded_bytes = if known_total_sum > 0 {
            downloaded_with_total.max(self.downloaded_bytes)
        } else {
            downloaded_any.max(self.downloaded_bytes)
        };

        let avg_known = if known_total_count > 0 {
            (known_total_sum as f64 / known_total_count as f64).max(TINY_INSTANT_LAYER_BYTES)
        } else {
            1.0
        };
        let any_active_or_waiting = self
            .layers
            .iter()
            .any(|l| matches!(l.stage, LayerStage::Waiting | LayerStage::Downloading));

        let mut weighted_done = 0.0_f64;
        let mut weighted_total = 0.0_f64;
        let mut any_signal = false;

        for layer in &self.layers {
            let weight = if let Some(tot) = layer.total_bytes.filter(|&t| t > 0) {
                tot as f64
            } else if known_total_count > 0 {
                if layer.is_tiny_instant_layer() {
                    TINY_INSTANT_LAYER_BYTES.min(avg_known * 0.02)
                } else if layer.downloaded_bytes > 0 {
                    (layer.downloaded_bytes as f64 * 1.5).max(avg_known)
                } else {
                    // `Waiting` layers (potentially large unstarted layers) and cached `Exists` layers
                    // carry an average-layer estimate until their exact byte size arrives.
                    avg_known
                }
            } else if layer.is_tiny_instant_layer() && any_active_or_waiting {
                // Before any large layer reports its byte total, keep instant zero-byte layers
                // calibrated to ~0.2% each (matching ~64 kB vs ~30 MB layers) so transitioning
                // to exact byte ratios advances seamlessly without dips.
                0.002
            } else {
                1.0
            };

            weighted_total += weight;
            if let Some(frac) = layer.fraction() {
                weighted_done += weight * frac;
                if frac > 0.0 || layer.total_bytes.is_some() || layer.stage.is_terminal() {
                    any_signal = true;
                }
            }
        }

        let all_layers_done = self.layers.iter().all(|l| l.stage.is_terminal());
        self.finalizing = self.status == TaskStatus::Running && all_layers_done;

        let now_has_byte_totals = known_total_count > 0;

        if any_signal && weighted_total > 0.0 {
            let raw = (weighted_done / weighted_total).clamp(0.0, 1.0);
            let effective = if self.status == TaskStatus::Running {
                if all_layers_done {
                    raw.min(0.97)
                } else if now_has_byte_totals {
                    raw.min(0.99)
                } else {
                    (raw * 0.95).min(0.95)
                }
            } else {
                raw
            };
            let next = if self.status == TaskStatus::Running && !new_layer_discovered {
                self.progress.map_or(effective, |prev| effective.max(prev))
            } else {
                effective
            };
            self.progress = Some(next);
        }
    }
}

/// Session-scoped state managing active and recent streaming background tasks.
#[derive(Debug, Clone)]
pub struct TaskManagerState {
    next_id: u64,
    pub tasks: VecDeque<BackgroundTask>,
    pub selected_id: Option<u64>,
    pub log_wrap: bool,
    pub layers_expanded: bool,
    pending_scroll_to_end: bool,
    show_jump_to_bottom: bool,
}

impl Default for TaskManagerState {
    fn default() -> Self {
        Self {
            next_id: 1,
            tasks: VecDeque::new(),
            selected_id: None,
            log_wrap: true,
            layers_expanded: true,
            pending_scroll_to_end: false,
            show_jump_to_bottom: false,
        }
    }
}

impl TaskManagerState {
    /// Registers a new image pull task immediately on dispatch and returns its unique `task_id`.
    pub fn start_pull_task(
        &mut self,
        session: SessionTarget,
        options: PullImageOptions,
        resolved_ref: Option<String>,
        mirror_used: bool,
        bypass_mirror: bool,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let image_ref = options.image.clone();

        let task = BackgroundTask {
            id,
            kind: TaskKind::PullImage,
            session: session.clone(),
            image_ref,
            resolved_ref,
            mirror_used,
            status: TaskStatus::Running,
            started_at: Instant::now(),
            started_clock: Local::now().format("%H:%M:%S").to_string(),
            finished_elapsed_secs: None,
            latest_status: String::new(),
            progress: None,
            downloaded_bytes: 0,
            total_bytes: 0,
            finalizing: false,
            layers: Vec::new(),
            logs: Vec::new(),
            error_summary: None,
            banner_dismissed: false,
            retry_pull: Some(TaskRetryPull {
                session,
                options,
                bypass_mirror,
            }),
        };

        self.tasks.push_front(task);
        self.trim_history();
        self.selected_id = Some(id);
        id
    }

    /// Processes one streamed stdout/stderr/ConPTY chunk for `task_id`, stripping VT/ANSI codes,
    /// filtering CLI banners, updating parsed layer/overall progress, and coalescing same-phase updates.
    pub fn apply_output(
        &mut self,
        task_id: u64,
        channel: StreamChannel,
        raw_text: &str,
        carriage_return: bool,
    ) {
        let cleaned = strip_ansi_sequences(raw_text);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() || is_cli_banner_line(trimmed) {
            return;
        }

        let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) else {
            return;
        };

        let parsed = parse_progress_line(trimmed);
        let now_clock = Local::now().format("%H:%M:%S").to_string();
        let is_stderr = channel == StreamChannel::Stderr;
        let layer_key = parsed.layer_id.clone();

        if let Some(ref lid) = parsed.layer_id {
            let mut new_layer_discovered = false;
            if let Some(existing) = task.layers.iter_mut().find(|l| &l.id == lid) {
                let stage_changed = parsed.stage != existing.stage;
                if parsed.stage != LayerStage::Other || existing.stage == LayerStage::Other {
                    existing.stage = parsed.stage;
                }
                if stage_changed && parsed.total_bytes.is_none() {
                    // Switching from Downloading -> Extracting resets the per-phase single byte counter
                    // while preserving cumulative `downloaded_bytes`.
                    existing.current_bytes = parsed.current_bytes;
                } else if let Some(cur) = parsed.current_bytes {
                    existing.current_bytes = Some(cur);
                }
                if let Some(tot) = parsed.total_bytes {
                    existing.total_bytes = Some(tot);
                }
                if existing.stage == LayerStage::Downloading
                    && let Some(cur) = parsed.current_bytes
                {
                    existing.downloaded_bytes = existing.downloaded_bytes.max(cur);
                }
                if let Some(pct) = parsed.percent {
                    existing.percent = Some(pct);
                }
                if existing.stage.is_terminal()
                    && let Some(tot) = existing.total_bytes
                {
                    existing.current_bytes = Some(tot);
                    existing.downloaded_bytes = existing.downloaded_bytes.max(tot);
                }
                existing.status_text = parsed.status_text.clone();
            } else {
                new_layer_discovered = true;
                let dl_bytes = if parsed.stage == LayerStage::Downloading {
                    parsed.current_bytes.unwrap_or(0)
                } else if parsed.stage.is_terminal() {
                    parsed.total_bytes.unwrap_or(0)
                } else {
                    0
                };
                task.layers.push(LayerProgress {
                    id: lid.clone(),
                    stage: parsed.stage,
                    current_bytes: parsed.current_bytes,
                    total_bytes: parsed.total_bytes,
                    downloaded_bytes: dl_bytes,
                    percent: parsed.percent,
                    status_text: parsed.status_text.clone(),
                });
            }
            task.recompute_progress(new_layer_discovered);
        } else if let (Some(cur), Some(tot)) = (parsed.current_bytes, parsed.total_bytes)
            && tot > 0
        {
            task.downloaded_bytes = cur;
            task.total_bytes = tot;
            task.progress = Some((cur as f64 / tot as f64).clamp(0.0, 0.98));
        } else if let Some(pct) = parsed.percent {
            task.progress = Some(pct.clamp(0.0, 0.98));
        }

        if trimmed.starts_with("Digest:") || trimmed.starts_with("Status:") {
            task.finalizing = false;
        }
        task.latest_status = trimmed.to_owned();

        // Coalesce repeated CR/VT updates ONLY within the same `(layer, stage)` so byte ticks
        // update live in place while every phase transition remains visible in the scrolling log.
        let coalesced = if carriage_return {
            if let Some(ref lid) = layer_key
                && let Some(prev) = task.logs.iter_mut().rev().take(64).find(|entry| {
                    entry.layer_key.as_deref() == Some(lid.as_str())
                        && entry.stage == parsed.stage
                        && entry.from_cr
                })
            {
                prev.timestamp = now_clock.clone();
                prev.text = trimmed.to_owned();
                prev.is_stderr = is_stderr;
                true
            } else if layer_key.is_none()
                && let Some(last) = task.logs.last_mut()
                && last.from_cr
                && last.layer_key.is_none()
            {
                last.timestamp = now_clock.clone();
                last.text = trimmed.to_owned();
                last.is_stderr = is_stderr;
                true
            } else {
                false
            }
        } else {
            false
        };

        if !coalesced {
            if task.logs.len() >= MAX_TASK_LOG_LINES {
                let overflow = task.logs.len() - MAX_TASK_LOG_LINES + 1;
                task.logs.drain(..overflow);
            }
            task.logs.push(TaskLogEntry {
                timestamp: now_clock,
                is_stderr,
                text: trimmed.to_owned(),
                layer_key,
                stage: parsed.stage,
                from_cr: carriage_return,
            });
        }
    }

    /// Marks `task_id` as finished with `outcome`, freezing its elapsed time.
    pub fn finish_task(&mut self, task_id: u64, outcome: TaskOutcome) {
        let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) else {
            return;
        };
        task.finished_elapsed_secs = Some(task.started_at.elapsed().as_secs());
        task.finalizing = false;
        match outcome {
            TaskOutcome::Succeeded => {
                task.status = TaskStatus::Succeeded;
                task.progress = Some(1.0);
                for layer in &mut task.layers {
                    if !layer.stage.is_terminal() {
                        layer.stage = LayerStage::Complete;
                    }
                    if let Some(tot) = layer.total_bytes {
                        layer.current_bytes = Some(tot);
                    }
                }
            }
            TaskOutcome::Failed(msg) => {
                task.status = TaskStatus::Failed;
                let summary = msg.trim().to_owned();
                if !summary.is_empty() {
                    task.error_summary = Some(summary.clone());
                    task.latest_status = summary;
                }
            }
            TaskOutcome::Cancelled => {
                task.status = TaskStatus::Cancelled;
            }
        }
    }

    /// Counts tasks currently in `status`.
    #[must_use]
    pub fn count_by_status(&self, status: TaskStatus) -> usize {
        self.tasks.iter().filter(|t| t.status == status).count()
    }

    /// Number of currently running background tasks.
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.count_by_status(TaskStatus::Running)
    }

    /// Average determinate progress across active tasks when available.
    #[must_use]
    pub fn active_overall_progress(&self) -> Option<f64> {
        let mut sum = 0.0_f64;
        let mut count = 0_usize;
        for task in &self.tasks {
            if task.status == TaskStatus::Running
                && let Some(p) = task.progress
            {
                sum += p;
                count += 1;
            }
        }
        (count > 0).then(|| (sum / count as f64).clamp(0.0, 1.0))
    }

    /// Closes all active pull-started toasts when the user opens the Task Center drawer so
    /// bottom-right notifications never obscure the drawer's Close button.
    pub fn close_pull_toasts(&self, ui: &mut Ui<'_>) {
        for task in &self.tasks {
            ui.close_toast(format!("op-pull-{}", task.image_ref));
        }
    }

    /// Selects a specific task in the live log drawer.
    pub fn select(&mut self, task_id: u64) {
        if self.tasks.iter().any(|t| t.id == task_id) {
            self.selected_id = Some(task_id);
        }
    }

    /// Selects the newest running task, or the most recent task overall.
    pub fn select_latest(&mut self) -> bool {
        if let Some(running) = self.tasks.iter().find(|t| t.status == TaskStatus::Running) {
            self.selected_id = Some(running.id);
            return true;
        }
        if let Some(latest) = self.tasks.front() {
            self.selected_id = Some(latest.id);
            return true;
        }
        false
    }

    /// Returns the currently selected task, falling back to the most recent task.
    #[must_use]
    pub fn selected(&self) -> Option<&BackgroundTask> {
        if let Some(id) = self.selected_id
            && let Some(found) = self.tasks.iter().find(|t| t.id == id)
        {
            return Some(found);
        }
        self.tasks.front()
    }

    /// Hides a completed/failed/cancelled task from the inline Images banner.
    pub fn dismiss_banner(&mut self, task_id: u64) {
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id)
            && task.status != TaskStatus::Running
        {
            task.banner_dismissed = true;
        }
    }

    /// Removes a single task from the queue, returning `true` if it was `Running`
    /// (so the caller should emit `AppCommand::CancelTask`).
    pub fn remove_task(&mut self, task_id: u64) -> bool {
        let was_running = self
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .is_some_and(|t| t.status == TaskStatus::Running);
        self.tasks.retain(|t| t.id != task_id);
        self.reconcile_selection();
        was_running
    }

    /// Clears tasks matching `scope` and returns any running task IDs that were removed
    /// (so the caller immediately cancels their underlying worker processes).
    pub fn clear_tasks(&mut self, scope: TaskClearScope) -> Vec<u64> {
        let should_remove = |status: TaskStatus| match scope {
            TaskClearScope::All => true,
            TaskClearScope::AllInactive => status != TaskStatus::Running,
            TaskClearScope::ByStatus(target) => status == target,
        };

        let cancelled_running: Vec<u64> = self
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Running && should_remove(t.status))
            .map(|t| t.id)
            .collect();

        self.tasks.retain(|t| !should_remove(t.status));
        self.reconcile_selection();
        cancelled_running
    }

    fn reconcile_selection(&mut self) {
        if let Some(sel) = self.selected_id
            && !self.tasks.iter().any(|t| t.id == sel)
        {
            self.selected_id = self.tasks.front().map(|t| t.id);
        }
    }

    fn trim_history(&mut self) {
        while self.tasks.len() > MAX_TASK_HISTORY {
            if let Some(idx) = self
                .tasks
                .iter()
                .rposition(|t| t.status != TaskStatus::Running)
            {
                self.tasks.remove(idx);
            } else {
                break;
            }
        }
    }
}

/// Strips ANSI CSI/OSC escape sequences (including ConPTY window titles & cursor updates)
/// from CLI terminal output.
#[must_use]
pub fn strip_ansi_sequences(input: &str) -> String {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    let re = ANSI_RE.get_or_init(|| {
        Regex::new(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?|[@-Z\\-_])")
            .expect("ANSI regex must compile")
    });
    let stripped = re.replace_all(input, "");
    stripped
        .chars()
        .filter(|&ch| ch == '\t' || !ch.is_control())
        .collect()
}

/// Returns `true` when `line` is Microsoft's localized `wslc.exe` copyright/privacy banner.
#[must_use]
pub fn is_cli_banner_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("microsoft corporation")
        || lower.contains("aka.ms/privacy")
        || line.contains("保留所有权利")
        || lower.contains("all rights reserved")
}

/// Parses human-readable byte sizes such as `512 B`, `10kB`, `12.5MB`, `1.5 MiB`, `2 GiB`.
#[must_use]
pub fn parse_human_bytes(text: &str) -> Option<u64> {
    static SIZE_RE: OnceLock<Regex> = OnceLock::new();
    let re = SIZE_RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*([0-9]+(?:\.[0-9]+)?)\s*(TiB|GiB|MiB|KiB|TB|GB|MB|kB|KB|B)\s*$")
            .expect("size regex must compile")
    });
    let caps = re.captures(text)?;
    let num: f64 = caps.get(1)?.as_str().parse().ok()?;
    if !num.is_finite() || num < 0.0 {
        return None;
    }
    let unit = caps.get(2)?.as_str();
    let mult: f64 = match unit {
        "B" | "b" => 1.0,
        "KiB" | "kib" => 1024.0,
        "MiB" | "mib" => 1024.0 * 1024.0,
        "GiB" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "TiB" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "kB" | "KB" | "kb" => 1_000.0,
        "MB" | "mb" => 1_000_000.0,
        "GB" | "gb" => 1_000_000_000.0,
        "TB" | "tb" => 1_000_000_000_000.0,
        _ => return None,
    };
    Some((num * mult).round() as u64)
}

#[derive(Debug, Default)]
struct ParsedProgressLine {
    layer_id: Option<String>,
    stage: LayerStage,
    current_bytes: Option<u64>,
    total_bytes: Option<u64>,
    percent: Option<f64>,
    status_text: String,
}

fn parse_progress_line(line: &str) -> ParsedProgressLine {
    static DOCKER_LAYER_RE: OnceLock<Regex> = OnceLock::new();
    static SHA_LAYER_RE: OnceLock<Regex> = OnceLock::new();
    static RATIO_RE: OnceLock<Regex> = OnceLock::new();
    static SINGLE_SIZE_RE: OnceLock<Regex> = OnceLock::new();
    static PCT_RE: OnceLock<Regex> = OnceLock::new();

    let docker_layer_re = DOCKER_LAYER_RE.get_or_init(|| {
        Regex::new(r"^([0-9a-fA-F]{8,16}):\s*(.+)$").expect("docker layer regex must compile")
    });
    let sha_layer_re = SHA_LAYER_RE.get_or_init(|| {
        Regex::new(r"^(?:sha256:)?([0-9a-fA-F]{12,64})\s+(.+)$")
            .expect("sha layer regex must compile")
    });
    let ratio_re = RATIO_RE.get_or_init(|| {
        Regex::new(
            r"(?i)([0-9]+(?:\.[0-9]+)?\s*(?:TiB|GiB|MiB|KiB|TB|GB|MB|kB|KB|B))\s*/\s*([0-9]+(?:\.[0-9]+)?\s*(?:TiB|GiB|MiB|KiB|TB|GB|MB|kB|KB|B))",
        )
        .expect("byte ratio regex must compile")
    });
    let single_size_re = SINGLE_SIZE_RE.get_or_init(|| {
        Regex::new(r"(?i)\b([0-9]+(?:\.[0-9]+)?\s*(?:TiB|GiB|MiB|KiB|TB|GB|MB|kB|KB|B))\b")
            .expect("single byte size regex must compile")
    });
    let pct_re = PCT_RE
        .get_or_init(|| Regex::new(r"([0-9]+(?:\.[0-9]+)?)%").expect("percent regex must compile"));

    let mut out = ParsedProgressLine {
        status_text: line.to_owned(),
        ..ParsedProgressLine::default()
    };

    if let Some(caps) = docker_layer_re.captures(line) {
        let id = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let rest = caps.get(2).map(|m| m.as_str().trim()).unwrap_or_default();
        out.layer_id = Some(id.chars().take(12).collect());
        out.status_text = rest.to_owned();
    } else if let Some(caps) = sha_layer_re.captures(line) {
        let id = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let rest = caps.get(2).map(|m| m.as_str().trim()).unwrap_or_default();
        if !rest.is_empty() {
            out.layer_id = Some(id.chars().take(12).collect());
            out.status_text = rest.to_owned();
        }
    }

    let lower = out.status_text.to_ascii_lowercase();
    out.stage = if lower.contains("already exists") || out.status_text.contains("已存在") {
        LayerStage::Exists
    } else if lower.contains("pull complete")
        || lower.contains("completed")
        || lower == "done"
        || out.status_text.contains("拉取完成")
    {
        LayerStage::Complete
    } else if lower.contains("download complete") || out.status_text.contains("下载完成") {
        LayerStage::DownloadComplete
    } else if lower.contains("extract") || out.status_text.contains("解压") {
        LayerStage::Extracting
    } else if lower.contains("verify") || out.status_text.contains("校验") {
        LayerStage::Verifying
    } else if lower.contains("pulling fs layer")
        || lower.contains("waiting")
        || out.status_text.contains("等待")
    {
        LayerStage::Waiting
    } else if lower.contains("download") || out.status_text.contains("下载") {
        LayerStage::Downloading
    } else {
        LayerStage::Other
    };

    if let Some(caps) = ratio_re.captures(&out.status_text)
        && let (Some(cur), Some(tot)) = (
            caps.get(1).and_then(|m| parse_human_bytes(m.as_str())),
            caps.get(2).and_then(|m| parse_human_bytes(m.as_str())),
        )
    {
        out.current_bytes = Some(cur);
        out.total_bytes = Some(tot);
    } else if let Some(caps) = single_size_re.captures(&out.status_text)
        && let Some(cur) = caps.get(1).and_then(|m| parse_human_bytes(m.as_str()))
    {
        out.current_bytes = Some(cur);
    }

    if let Some(caps) = pct_re.captures(&out.status_text)
        && let Some(val) = caps.get(1).and_then(|m| m.as_str().parse::<f64>().ok())
        && val.is_finite()
    {
        out.percent = Some((val / 100.0).clamp(0.0, 1.0));
    }

    out
}

/// Renders active and un-dismissed recent image pulls right on the Images page so the user
/// sees live progress, latest output, cancel, and one-click access to the Task Center drawer.
pub fn render_active_pulls_banner(
    ui: &mut Ui<'_>,
    tasks: &mut TaskManagerState,
    pending_cmds: &mut Vec<AppCommand>,
) {
    let visible: Vec<BackgroundTask> = tasks
        .tasks
        .iter()
        .filter(|t| {
            t.kind == TaskKind::PullImage
                && (!t.banner_dismissed || t.status == TaskStatus::Running)
        })
        .take(2)
        .cloned()
        .collect();
    if visible.is_empty() {
        return;
    }

    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let mut open_task_id: Option<u64> = None;
    let mut dismiss_ids: Vec<u64> = Vec::new();
    let total_tasks = tasks.tasks.len();

    ui.column().w_fill().gap(8).children(|ui| {
        for task in &visible {
            let (accent, status_label) = status_style(task.status, semantic);

            ui.key(("pull-banner", task.id), |ui| {
                let surface = ui.theme().surface;
                ui.column()
                    .w_fill()
                    .p(12)
                    .gap(8)
                    .rounded_md()
                    .bg(surface)
                    .border(1, accent.alpha(0.45))
                    .children(|ui| {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            render_status_indicator(ui, task.status, accent);
                            ui.text(cpui::t!(
                                "task-pull-heading",
                                image = task.image_ref.as_str()
                            ))
                            .font_semibold()
                            .text_sm()
                            .truncate()
                            .w(Sizing::FILL);
                            badge_pill(
                                ui,
                                status_label,
                                SemanticColors::pill_bg(accent, is_dark),
                                SemanticColors::pill_fg(accent, is_dark),
                            );
                            ui.text(task.elapsed_label())
                                .mono()
                                .text_sm()
                                .muted()
                                .tabular_nums(true);
                            if ui
                                .button(cpui::t!("task-view-logs"))
                                .outline()
                                .small()
                                .icon(IconName::Terminal)
                                .clicked()
                            {
                                open_task_id = Some(task.id);
                            }
                            if task.status == TaskStatus::Running {
                                if ui
                                    .button(cpui::t!("action-cancel"))
                                    .danger()
                                    .small()
                                    .clicked()
                                {
                                    pending_cmds.push(AppCommand::CancelTask { task_id: task.id });
                                }
                            } else {
                                let dismiss_lbl = cpui::t!("action-dismiss").to_string();
                                if ui
                                    .button("")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Close)
                                    .icon_only()
                                    .aria_label(&dismiss_lbl)
                                    .tooltip(&dismiss_lbl)
                                    .clicked()
                                {
                                    dismiss_ids.push(task.id);
                                }
                            }
                        });

                        if task.status == TaskStatus::Running || task.progress.is_some() {
                            ui.progress(task.progress).w_fill();
                        }

                        ui.row().w_fill().gap(10).items_center().children(|ui| {
                            ui.text(live_status_caption(task))
                                .mono()
                                .text_sm()
                                .muted()
                                .truncate()
                                .w(Sizing::FILL);

                            if let Some(summary) = format_progress_summary(task) {
                                ui.text(summary)
                                    .mono()
                                    .text_sm()
                                    .text_color(accent)
                                    .tabular_nums(true);
                            }
                        });
                    });
            });
        }

        if total_tasks > visible.len() {
            ui.row().w_fill().items_center().children(|ui| {
                ui.spacer();
                if ui
                    .button(cpui::t!("task-view-all-count", count = total_tasks))
                    .ghost()
                    .small()
                    .icon(IconName::History)
                    .clicked()
                    && let Some(first) = visible.first()
                {
                    open_task_id = Some(first.id);
                }
            });
        }
    });

    for id in dismiss_ids {
        tasks.dismiss_banner(id);
    }
    if let Some(id) = open_task_id {
        tasks.select(id);
        tasks.close_pull_toasts(ui);
        ui.open_dialog(TASK_DRAWER_SHEET_ID);
    }
}

/// Renders the right-side Master-Detail Background Tasks & Live Logs drawer (`ui.sheet`).
///
/// Layout hierarchy:
/// 1. **Task Queue Panel (top)** with inline `Clear ▾` status-selective / clear-all menu
///    and interactive task rows (select, cancel, retry, remove).
/// 2. **Selected Task Telemetry** (overall progress, mirror ref, live per-layer breakdown).
/// 3. **Live Output Console** with log-scoped toolbar (line count, jump-to-bottom, wrap, copy).
/// 4. **Minimal Footer** (background-running reassurance + Close).
pub fn render_task_drawer_sheet(
    ui: &mut Ui<'_>,
    tasks: &mut TaskManagerState,
    pending_cmds: &mut Vec<AppCommand>,
) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();

    let mut close_sheet = false;
    let mut clear_scope: Option<TaskClearScope> = None;
    let mut remove_task_id: Option<u64> = None;
    let mut next_selected: Option<u64> = None;

    let running_count = tasks.running_count();
    let succeeded_count = tasks.count_by_status(TaskStatus::Succeeded);
    let failed_count = tasks.count_by_status(TaskStatus::Failed);
    let cancelled_count = tasks.count_by_status(TaskStatus::Cancelled);
    let inactive_count = succeeded_count + failed_count + cancelled_count;
    let total_count = tasks.tasks.len();

    let sheet_title = cpui::t!("task-sheet-title").to_string();
    let sheet_desc = if running_count > 0 {
        cpui::t!(
            "task-sheet-desc-active",
            running = running_count,
            total = total_count
        )
        .to_string()
    } else if total_count > 0 {
        cpui::t!("task-sheet-desc-total", total = total_count).to_string()
    } else {
        cpui::t!("task-sheet-desc-empty").to_string()
    };

    let task_list: Vec<BackgroundTask> = tasks.tasks.iter().cloned().collect();
    let selected_task = tasks.selected().cloned();

    ui.sheet(TASK_DRAWER_SHEET_ID)
        .title(sheet_title)
        .description(sheet_desc)
        .side(Side::Right)
        .size(640)
        .children(|ui| {
            // Single adaptive scrollable workspace between the sheet header and the pinned footer.
            // Because `ui.sheet` has fixed viewport height and `overflow_hidden()`, keeping all
            // dynamic sections (queue, telemetry, per-layer matrix, live output) inside this
            // `Sizing::FILL` scroll container guarantees that dynamic layout growth NEVER pushes
            // logs or the footer off-screen at any window height (560px..4K).
            ui.scroll()
                .w_fill()
                .h(Sizing::FILL)
                .scrollbar_gutter()
                .children(|ui| {
                    ui.column().w_fill().gap(10).children(|ui| {
                        // =========================================================================
                        // ZONE 1: Task Queue Panel + Contextual Clear Menu (grouped together!)
                        // =========================================================================
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text(cpui::t!("task-queue-title"))
                                .text_sm()
                                .font_semibold();
                            badge_pill(
                                ui,
                                total_count.to_string(),
                                ui.theme().muted,
                                ui.theme().muted_foreground,
                            );
                            if running_count > 0 {
                                badge_pill(
                                    ui,
                                    cpui::t!("task-chip-running", count = running_count),
                                    SemanticColors::pill_bg(semantic.cyan, is_dark),
                                    SemanticColors::pill_fg(semantic.cyan, is_dark),
                                );
                            }
                            if failed_count > 0 {
                                badge_pill(
                                    ui,
                                    cpui::t!("task-chip-failed", count = failed_count),
                                    SemanticColors::pill_bg(semantic.rose, is_dark),
                                    SemanticColors::pill_fg(semantic.rose, is_dark),
                                );
                            }
                            ui.spacer();

                            let clear_trigger = ui
                                .button(cpui::t!("action-clear"))
                                .outline()
                                .small()
                                .icon(IconName::Trash)
                                .disabled(total_count == 0)
                                .response();

                            ui.popover(&clear_trigger)
                                .side(Side::Bottom)
                                .align(Align::End)
                                .children(|ui| {
                                    ui.column().min_w(210).gap(2).p(4).children(|ui| {
                                        if ui
                                            .menu_item(cpui::t!(
                                                "task-clear-succeeded",
                                                count = succeeded_count
                                            ))
                                            .icon(IconName::Success)
                                            .disabled(succeeded_count == 0)
                                            .clicked()
                                        {
                                            clear_scope = Some(TaskClearScope::ByStatus(
                                                TaskStatus::Succeeded,
                                            ));
                                            ui.close_popover();
                                        }
                                        if ui
                                            .menu_item(cpui::t!(
                                                "task-clear-failed",
                                                count = failed_count
                                            ))
                                            .icon(IconName::Error)
                                            .disabled(failed_count == 0)
                                            .clicked()
                                        {
                                            clear_scope =
                                                Some(TaskClearScope::ByStatus(TaskStatus::Failed));
                                            ui.close_popover();
                                        }
                                        if ui
                                            .menu_item(cpui::t!(
                                                "task-clear-cancelled",
                                                count = cancelled_count
                                            ))
                                            .icon(IconName::Warning)
                                            .disabled(cancelled_count == 0)
                                            .clicked()
                                        {
                                            clear_scope = Some(TaskClearScope::ByStatus(
                                                TaskStatus::Cancelled,
                                            ));
                                            ui.close_popover();
                                        }
                                        ui.menu_separator();
                                        if ui
                                            .menu_item(cpui::t!(
                                                "task-clear-inactive",
                                                count = inactive_count
                                            ))
                                            .icon(IconName::History)
                                            .disabled(inactive_count == 0)
                                            .clicked()
                                        {
                                            clear_scope = Some(TaskClearScope::AllInactive);
                                            ui.close_popover();
                                        }
                                        if ui
                                            .menu_item(cpui::t!("task-clear-all"))
                                            .icon(IconName::Trash)
                                            .danger()
                                            .disabled(total_count == 0)
                                            .clicked()
                                        {
                                            clear_scope = Some(TaskClearScope::All);
                                            ui.close_popover();
                                        }
                                    });
                                });
                        });

                        if task_list.is_empty() {
                            ui.column().w_fill().py(48).justify_center().children(|ui| {
                                empty_state(
                                    ui,
                                    IconName::Download,
                                    cpui::t!("task-empty-title"),
                                    cpui::t!("task-empty-sub"),
                                );
                            });
                        } else {
                            let selected_id = selected_task.as_ref().map(|t| t.id);
                            let queue_bg = ui.theme().muted;
                            let border_col = ui.theme().border;
                            ui.scroll()
                                .w_fill()
                                .max_h(118)
                                .scrollbar_gutter()
                                .p(6)
                                .gap(4)
                                .rounded_sm()
                                .bg(queue_bg)
                                .bordered()
                                .children(|ui| {
                                    for item in &task_list {
                                        let is_selected = selected_id == Some(item.id);
                                        let (accent, status_lbl) =
                                            status_style(item.status, semantic);
                                        let row_bg = if is_selected {
                                            SemanticColors::pill_bg(semantic.cyan, is_dark)
                                        } else {
                                            ui.theme().surface
                                        };
                                        let row_border = if is_selected {
                                            semantic.cyan.alpha(0.6)
                                        } else {
                                            border_col
                                        };
                                        let compact_label =
                                            compact_image_label(&item.image_ref, 30);
                                        let is_shortened = compact_label != item.image_ref;

                                        ui.key(("queue-row", item.id), |ui| {
                                            ui.row()
                                                .w_fill()
                                                .px(8)
                                                .py(4)
                                                .gap(6)
                                                .items_center()
                                                .rounded_sm()
                                                .bg(row_bg)
                                                .border(1, row_border)
                                                .children(|ui| {
                                                    render_status_indicator(
                                                        ui,
                                                        item.status,
                                                        accent,
                                                    );
                                                    ui.row()
                                                        .w(Sizing::FILL)
                                                        .overflow_hidden()
                                                        .items_center()
                                                        .children(|ui| {
                                                            let mut btn = ui
                                                                .button(&compact_label)
                                                                .ghost()
                                                                .small()
                                                                .aria_label(&item.image_ref);
                                                            if is_shortened {
                                                                btn = btn.tooltip(&item.image_ref);
                                                            }
                                                            if btn.clicked() {
                                                                next_selected = Some(item.id);
                                                            }
                                                        });
                                                    if let Some(metric) =
                                                        format_compact_metric(item)
                                                    {
                                                        ui.text(metric)
                                                            .mono()
                                                            .text_sm()
                                                            .text_color(accent)
                                                            .tabular_nums(true);
                                                    } else {
                                                        badge_pill(
                                                            ui,
                                                            status_lbl,
                                                            SemanticColors::pill_bg(
                                                                accent, is_dark,
                                                            ),
                                                            SemanticColors::pill_fg(
                                                                accent, is_dark,
                                                            ),
                                                        );
                                                    }
                                                    ui.text(item.elapsed_label())
                                                        .mono()
                                                        .text_sm()
                                                        .muted()
                                                        .tabular_nums(true);

                                                    if item.status == TaskStatus::Running {
                                                        let cancel_lbl =
                                                            cpui::t!("action-cancel").to_string();
                                                        if ui
                                                            .button("")
                                                            .ghost()
                                                            .small()
                                                            .icon(IconName::Ban)
                                                            .icon_only()
                                                            .aria_label(format!(
                                                                "{cancel_lbl} {}",
                                                                item.image_ref
                                                            ))
                                                            .tooltip(&cancel_lbl)
                                                            .clicked()
                                                        {
                                                            pending_cmds.push(
                                                                AppCommand::CancelTask {
                                                                    task_id: item.id,
                                                                },
                                                            );
                                                        }
                                                    } else {
                                                        if matches!(
                                                            item.status,
                                                            TaskStatus::Failed
                                                                | TaskStatus::Cancelled
                                                        ) && let Some(retry) = &item.retry_pull
                                                        {
                                                            let retry_lbl =
                                                                cpui::t!("action-retry")
                                                                    .to_string();
                                                            if ui
                                                                .button("")
                                                                .ghost()
                                                                .small()
                                                                .icon(IconName::Refresh)
                                                                .icon_only()
                                                                .aria_label(format!(
                                                                    "{retry_lbl} {}",
                                                                    item.image_ref
                                                                ))
                                                                .tooltip(&retry_lbl)
                                                                .clicked()
                                                            {
                                                                pending_cmds.push(
                                                                    AppCommand::PullImage {
                                                                        task_id: None,
                                                                        session: retry
                                                                            .session
                                                                            .clone(),
                                                                        options: retry
                                                                            .options
                                                                            .clone(),
                                                                        bypass_mirror: retry
                                                                            .bypass_mirror,
                                                                    },
                                                                );
                                                            }
                                                        }
                                                        let rm_lbl = cpui::t!("task-remove-item")
                                                            .to_string();
                                                        if ui
                                                            .button("")
                                                            .ghost()
                                                            .small()
                                                            .icon(IconName::Close)
                                                            .icon_only()
                                                            .aria_label(format!(
                                                                "{rm_lbl} {}",
                                                                item.image_ref
                                                            ))
                                                            .tooltip(&rm_lbl)
                                                            .clicked()
                                                        {
                                                            remove_task_id = Some(item.id);
                                                        }
                                                    }
                                                });
                                        });
                                    }
                                });
                        }

                        // =========================================================================
                        // ZONE 2: Selected Task Progress & Collapsible Per-Layer Telemetry
                        // =========================================================================
                        if let Some(task) = selected_task {
                            let (accent, status_label) = status_style(task.status, semantic);
                            let card_bg = ui.theme().surface;

                            ui.column()
                                .w_fill()
                                .p(10)
                                .gap(6)
                                .rounded_sm()
                                .bg(card_bg)
                                .border(1, accent.alpha(0.4))
                                .children(|ui| {
                                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                                        render_status_indicator(ui, task.status, accent);
                                        ui.text(&task.image_ref)
                                            .mono()
                                            .font_semibold()
                                            .text_sm()
                                            .truncate()
                                            .w(Sizing::FILL)
                                            .selectable();
                                        badge_pill(
                                            ui,
                                            task.session.display_name(),
                                            ui.theme().muted,
                                            ui.theme().muted_foreground,
                                        );
                                        badge_pill(
                                            ui,
                                            status_label,
                                            SemanticColors::pill_bg(accent, is_dark),
                                            SemanticColors::pill_fg(accent, is_dark),
                                        );
                                        ui.text(task.elapsed_label())
                                            .mono()
                                            .text_sm()
                                            .muted()
                                            .tabular_nums(true);
                                    });

                                    if let Some(resolved) = &task.resolved_ref
                                        && task.mirror_used
                                        && resolved != &task.image_ref
                                    {
                                        ui.row().w_fill().gap(6).items_start().children(|ui| {
                                            ui.text(cpui::t!("mirror-resolved-preview"))
                                                .text_sm()
                                                .muted();
                                            ui.text(resolved)
                                                .mono()
                                                .text_sm()
                                                .text_color(semantic.cyan)
                                                .truncate()
                                                .w(Sizing::FILL)
                                                .selectable();
                                        });
                                    }

                                    ui.progress(task.progress).w_fill();

                                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                                        ui.text(live_status_caption(&task))
                                            .mono()
                                            .text_sm()
                                            .muted()
                                            .w(Sizing::FILL)
                                            .truncate();

                                        if let Some(summary) = format_progress_summary(&task) {
                                            ui.text(summary)
                                                .mono()
                                                .text_sm()
                                                .text_color(accent)
                                                .tabular_nums(true);
                                        }

                                        if task.status == TaskStatus::Running {
                                            if ui
                                                .button(cpui::t!("task-cancel-pull"))
                                                .danger()
                                                .small()
                                                .icon(IconName::Ban)
                                                .clicked()
                                            {
                                                pending_cmds.push(AppCommand::CancelTask {
                                                    task_id: task.id,
                                                });
                                            }
                                        } else if matches!(
                                            task.status,
                                            TaskStatus::Failed | TaskStatus::Cancelled
                                        ) && let Some(retry) = &task.retry_pull
                                            && ui
                                                .button(cpui::t!("action-retry"))
                                                .outline()
                                                .small()
                                                .icon(IconName::Refresh)
                                                .clicked()
                                        {
                                            pending_cmds.push(AppCommand::PullImage {
                                                task_id: None,
                                                session: retry.session.clone(),
                                                options: retry.options.clone(),
                                                bypass_mirror: retry.bypass_mirror,
                                            });
                                        }
                                    });
                                });

                            // Per-layer breakdown (collapsible so users can expand logs anytime).
                            let has_layers = !task.layers.is_empty();
                            if has_layers {
                                let completed =
                                    task.layers.iter().filter(|l| l.stage.is_terminal()).count();
                                let chevron = if tasks.layers_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                };
                                ui.row().w_fill().gap(6).items_center().children(|ui| {
                                    if ui
                                        .button(cpui::t!(
                                            "task-layers-title",
                                            done = completed,
                                            total = task.layers.len()
                                        ))
                                        .ghost()
                                        .small()
                                        .icon(chevron)
                                        .clicked()
                                    {
                                        tasks.layers_expanded = !tasks.layers_expanded;
                                    }
                                });

                                if tasks.layers_expanded {
                                    let muted_bg = ui.theme().muted;
                                    ui.scroll()
                                        .w_fill()
                                        .max_h(128)
                                        .scrollbar_gutter()
                                        .p(8)
                                        .gap(5)
                                        .rounded_sm()
                                        .bg(muted_bg)
                                        .bordered()
                                        .children(|ui| {
                                            for layer in &task.layers {
                                                let layer_color = match layer.stage {
                                                    LayerStage::Complete | LayerStage::Exists => {
                                                        semantic.emerald
                                                    }
                                                    LayerStage::Downloading
                                                    | LayerStage::DownloadComplete
                                                    | LayerStage::Extracting => semantic.cyan,
                                                    LayerStage::Verifying => semantic.indigo,
                                                    _ => semantic.slate_muted,
                                                };
                                                ui.row().w_fill().gap(8).items_center().children(
                                                    |ui| {
                                                        ui.text(&layer.id)
                                                            .mono()
                                                            .text_sm()
                                                            .muted()
                                                            .w(88);
                                                        ui.row().w(94).items_center().children(
                                                            |ui| {
                                                                badge_pill(
                                                                    ui,
                                                                    cpui::t!(
                                                                        layer.stage.label_key()
                                                                    ),
                                                                    SemanticColors::pill_bg(
                                                                        layer_color,
                                                                        is_dark,
                                                                    ),
                                                                    SemanticColors::pill_fg(
                                                                        layer_color,
                                                                        is_dark,
                                                                    ),
                                                                );
                                                            },
                                                        );
                                                        ui.progress(layer.fraction())
                                                            .w(Sizing::FILL);
                                                        let metric = match (
                                                            layer.current_bytes,
                                                            layer.total_bytes,
                                                        ) {
                                                            (Some(cur), Some(tot)) if tot > 0 => {
                                                                format!(
                                                                    "{} / {}",
                                                                    format_bytes(cur),
                                                                    format_bytes(tot)
                                                                )
                                                            }
                                                            (Some(cur), None) if cur > 0 => {
                                                                format_bytes(cur)
                                                            }
                                                            _ => layer
                                                                .fraction()
                                                                .map(|f| {
                                                                    format!(
                                                                        "{}%",
                                                                        (f * 100.0).round() as u64
                                                                    )
                                                                })
                                                                .unwrap_or_else(|| "—".to_owned()),
                                                        };
                                                        ui.text(metric)
                                                            .mono()
                                                            .text_sm()
                                                            .muted()
                                                            .tabular_nums(true)
                                                            .w(142)
                                                            .truncate();
                                                    },
                                                );
                                            }
                                        });
                                }
                            }

                            // =========================================================================
                            // ZONE 3: Live Output Console (all log controls grouped in one toolbar!)
                            // =========================================================================
                            let muted = ui.theme().muted_foreground;
                            let mut jump_to_bottom = false;
                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                ui.icon(IconName::Code).size(14).text_color(muted);
                                ui.text(cpui::t!("task-sheet-logs-label"))
                                    .text_sm()
                                    .font_medium();
                                badge_pill(
                                    ui,
                                    task.logs.len().to_string(),
                                    ui.theme().muted,
                                    ui.theme().muted_foreground,
                                );
                                ui.spacer();
                                if tasks.show_jump_to_bottom
                                    && !task.logs.is_empty()
                                    && ui
                                        .button(cpui::t!("task-scroll-latest"))
                                        .outline()
                                        .small()
                                        .icon(IconName::ChevronDown)
                                        .clicked()
                                {
                                    jump_to_bottom = true;
                                }
                                ui.switch(&mut tasks.log_wrap, cpui::t!("logs-wrap"));
                                if ui
                                    .button(cpui::t!("task-copy-logs"))
                                    .outline()
                                    .small()
                                    .icon(IconName::Copy)
                                    .disabled(task.logs.is_empty())
                                    .clicked()
                                {
                                    ui.copy_text(task.logs_as_text());
                                    ui.toast(cpui::t!("toast-copied")).success();
                                }
                            });

                            let muted_bg = ui.theme().muted;
                            let log_height = if has_layers && tasks.layers_expanded {
                                184
                            } else {
                                280
                            };
                            let mut scroll = ui
                                .scroll()
                                .w_fill()
                                .h(log_height)
                                .scrollbar_gutter()
                                .p(10)
                                .rounded_sm()
                                .bg(muted_bg)
                                .bordered();
                            if !tasks.log_wrap {
                                scroll = scroll.both_axes();
                            }
                            if task.status == TaskStatus::Running {
                                scroll = scroll.stick_to_end();
                            }
                            let (_, log_resp) = scroll.children_with_response(|ui| {
                                if task.logs.is_empty() {
                                    let empty_msg = if task.status == TaskStatus::Running {
                                        cpui::t!("task-logs-awaiting")
                                    } else {
                                        cpui::t!("task-no-output")
                                    };
                                    ui.text(empty_msg).mono().text_sm().muted();
                                } else {
                                    let fg = ui.theme().foreground;
                                    for (idx, entry) in task.logs.iter().enumerate() {
                                        let lower = entry.text.to_ascii_lowercase();
                                        let color = if lower.contains("error")
                                            || lower.contains("failed")
                                            || lower.contains("denied")
                                            || entry.text.contains("错误")
                                            || entry.text.contains("失败")
                                        {
                                            semantic.rose
                                        } else if lower.contains("warn")
                                            || entry.text.contains("警告")
                                        {
                                            semantic.amber
                                        } else if lower.contains("pull complete")
                                            || lower.contains("already exists")
                                            || lower.starts_with("status:")
                                        {
                                            semantic.emerald
                                        } else {
                                            fg
                                        };
                                        ui.key(idx, |ui| {
                                            ui.row().w_fill().gap(8).items_start().children(|ui| {
                                                ui.text(&entry.timestamp).mono().text_sm().muted();
                                                ui.text(&entry.text)
                                                    .mono()
                                                    .text_sm()
                                                    .text_color(color)
                                                    .w(Sizing::FILL)
                                                    .selectable();
                                            });
                                        });
                                    }
                                }
                            });

                            if std::mem::take(&mut tasks.pending_scroll_to_end) || jump_to_bottom {
                                ui.scroll_to_end(&log_resp);
                                tasks.show_jump_to_bottom = false;
                            } else {
                                tasks.show_jump_to_bottom =
                                    !task.logs.is_empty() && !ui.is_scrolled_to_end(&log_resp);
                            }
                        }
                    });
                });

            // =========================================================================
            // PINNED FOOTER: Always visible at sheet bottom regardless of content growth!
            // =========================================================================
            ui.column().w_fill().gap(8).children(|ui| {
                ui.separator();
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if running_count > 0 {
                        ui.text(cpui::t!("task-background-hint"))
                            .text_sm()
                            .muted()
                            .truncate()
                            .w(Sizing::FILL);
                    } else {
                        ui.spacer();
                    }
                    if ui
                        .button(cpui::t!("action-close"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        close_sheet = true;
                    }
                });
            });
        });

    if let Some(id) = next_selected {
        tasks.select(id);
    }
    if let Some(id) = remove_task_id {
        if let Some(img) = tasks
            .tasks
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.image_ref.clone())
        {
            ui.close_toast(format!("op-pull-{img}"));
        }
        if tasks.remove_task(id) {
            pending_cmds.push(AppCommand::CancelTask { task_id: id });
        }
    }
    if let Some(scope) = clear_scope {
        let to_cancel = tasks.clear_tasks(scope);
        for task_id in to_cancel {
            pending_cmds.push(AppCommand::CancelTask { task_id });
        }
    }
    if close_sheet {
        ui.close_dialog(TASK_DRAWER_SHEET_ID);
    }
}

fn status_style(status: TaskStatus, semantic: SemanticColors) -> (cpui::Color, String) {
    match status {
        TaskStatus::Running => (semantic.cyan, cpui::t!("task-status-running").to_string()),
        TaskStatus::Succeeded => (
            semantic.emerald,
            cpui::t!("task-status-succeeded").to_string(),
        ),
        TaskStatus::Failed => (semantic.rose, cpui::t!("task-status-failed").to_string()),
        TaskStatus::Cancelled => (
            semantic.amber,
            cpui::t!("task-status-cancelled").to_string(),
        ),
    }
}

fn render_status_indicator(ui: &mut Ui<'_>, status: TaskStatus, accent: cpui::Color) {
    if status == TaskStatus::Running {
        ui.spinner();
    } else {
        let icon = match status {
            TaskStatus::Succeeded => IconName::Success,
            TaskStatus::Failed => IconName::Error,
            TaskStatus::Cancelled => IconName::Warning,
            TaskStatus::Running => IconName::Download,
        };
        ui.icon(icon).size(15).text_color(accent);
    }
}

fn live_status_caption(task: &BackgroundTask) -> String {
    if task.status == TaskStatus::Running && task.finalizing {
        return cpui::t!("task-finalizing-image").to_string();
    }
    if !task.latest_status.is_empty() {
        return task.latest_status.clone();
    }
    if task.status == TaskStatus::Running {
        cpui::t!("task-waiting-output").to_string()
    } else {
        cpui::t!("task-no-output").to_string()
    }
}

fn format_pct(p: f64, running: bool) -> String {
    let pct = (p * 100.0).clamp(0.0, 100.0);
    if running && pct > 0.0 && pct < 99.95 {
        format!("{pct:.1}%")
    } else {
        format!("{}%", pct.round() as u64)
    }
}

fn format_progress_summary(task: &BackgroundTask) -> Option<String> {
    let running = task.status == TaskStatus::Running;
    if task.total_bytes > 0 {
        let pct = task
            .progress
            .map(|p| format!(" · {}", format_pct(p, running)))
            .unwrap_or_default();
        return Some(format!(
            "{} / {}{}",
            format_bytes(task.downloaded_bytes),
            format_bytes(task.total_bytes),
            pct
        ));
    }
    if task.downloaded_bytes > 0 {
        let pct = task
            .progress
            .map(|p| format!(" · {}", format_pct(p, running)))
            .unwrap_or_default();
        return Some(format!("{}{}", format_bytes(task.downloaded_bytes), pct));
    }
    if let Some(p) = task.progress {
        return Some(format_pct(p, running));
    }
    None
}

fn format_compact_metric(task: &BackgroundTask) -> Option<String> {
    if task.status != TaskStatus::Running {
        return None;
    }
    if let Some(p) = task.progress {
        let pct = format_pct(p, true);
        if task.downloaded_bytes > 0 {
            return Some(format!("{} · {pct}", format_bytes(task.downloaded_bytes)));
        }
        return Some(pct);
    }
    None
}

/// Shortens long registry-qualified image refs from the middle/prefix while keeping the
/// meaningful `repository:tag` tail readable and preventing horizontal button overflow.
fn compact_image_label(image_ref: &str, max_chars: usize) -> String {
    let chars: Vec<char> = image_ref.chars().collect();
    if chars.len() <= max_chars || max_chars < 8 {
        return image_ref.to_owned();
    }
    if let Some(slash_idx) = image_ref.rfind('/') {
        let tail = &image_ref[slash_idx..];
        let tail_len = tail.chars().count();
        if tail_len < max_chars {
            let prefix_budget = max_chars.saturating_sub(tail_len + 1);
            if prefix_budget >= 4 {
                let prefix: String = chars.iter().take(prefix_budget).collect();
                return format!("{prefix}…{tail}");
            }
            return format!("…{tail}");
        }
    }
    let keep_tail = max_chars - 1;
    let suffix: String = chars[chars.len() - keep_tail..].iter().collect();
    format!("…{suffix}")
}
