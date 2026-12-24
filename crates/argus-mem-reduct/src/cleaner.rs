//! Stateless execution pipeline for Windows memory reduction operations.

use std::collections::HashSet;
use std::time::Instant;

use bitflags::bitflags;
use serde::{Deserialize, Serialize};

use crate::ntapi::{
    MEMORY_EMPTY_WORKING_SETS, MEMORY_FLUSH_MODIFIED_LIST,
    MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST, MEMORY_PURGE_STANDBY_LIST, STATUS_ACCESS_DENIED,
    STATUS_PRIVILEGE_NOT_HELD, STATUS_SUCCESS, STATUS_UNSUCCESSFUL,
};

const WIN32_ERROR_ACCESS_DENIED: u32 = 5;
const WIN32_ERROR_PRIVILEGE_NOT_HELD: u32 = 1314;

bitflags! {
    /// Bitmask selecting which memory reduction steps to run.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct CleanMask: u32 {
        /// Empty working sets of user and system processes.
        const WORKING_SET            = 0x01;
        /// Flush the system file cache working set.
        const SYSTEM_FILE_CACHE      = 0x02;
        /// Purge priority-0 (low-priority) standby memory pages.
        const STANDBY_PRIORITY0_LIST = 0x04;
        /// Purge the entire standby memory page list.
        const STANDBY_LIST           = 0x08;
        /// Flush the modified page list to disk.
        const MODIFIED_LIST          = 0x10;
        /// Combine identical physical memory pages (Windows 10+).
        const COMBINE_MEMORY_LISTS   = 0x20;
        /// Reconcile/flush registry cache (Windows 8.1+).
        const REGISTRY_CACHE         = 0x40;
        /// Flush modified file cache buffers for caller-supplied fixed volumes.
        const MODIFIED_FILE_CACHE    = 0x80;
    }
}

impl CleanMask {
    /// Balanced default preset matching Mem Reduct's default non-freezing profile.
    pub const DEFAULT: Self = Self::WORKING_SET
        .union(Self::SYSTEM_FILE_CACHE)
        .union(Self::STANDBY_PRIORITY0_LIST)
        .union(Self::REGISTRY_CACHE)
        .union(Self::COMBINE_MEMORY_LISTS);
}

impl Default for CleanMask {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Caller-supplied platform context; this crate performs no host introspection.
#[derive(Debug, Clone)]
pub struct CleanContext<'a> {
    pub os_major: u32,
    pub os_minor: u32,
    pub os_build: u32,
    /// Fixed local volumes injected by the caller (for example `["C:", "D:"]` or `["C:\\"]`).
    pub fixed_volumes: &'a [String],
}

/// Outcome of a single requested cleanup step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepResult {
    pub item: CleanMask,
    /// NTSTATUS value (`0` indicates `STATUS_SUCCESS`).
    pub ntstatus: i32,
    pub win32_error: Option<u32>,
    /// `true` when skipped due to OS version gates, mutual exclusion, or empty volume list.
    pub skipped: bool,
    pub detail: Option<String>,
}

/// Aggregate result returned by [`execute_clean`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanExecutionResult {
    pub elapsed_ms: u64,
    pub privilege_errors: Vec<String>,
    pub steps: Vec<StepResult>,
}

/// Normalizes a caller-supplied volume path into the device form required for volume flushing.
///
/// Accepted forms:
/// - Drive letters: `"C"`, `"c:"`, `"C:\\"`, `"C:/"`, `"\\\\.\\C:"`, `"\\\\.\\C:\\"`,
///   `"\\\\?\\C:"`, `"\\\\?\\C:\\"` -> `"\\\\.\\C:"`.
/// - Volume GUID paths: `"\\\\?\\Volume{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}"`
///   (with or without trailing `\\` or `/`) -> trailing separator stripped.
///
/// Returns `None` for empty strings, non-root directories, or malformed paths.
#[must_use]
pub fn normalize_volume_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let without_sep = trimmed.trim_end_matches(['\\', '/']);
    if without_sep.is_empty() {
        return None;
    }

    if let Some(guid_body) = strip_volume_guid_prefix(without_sep)
        && let Some(guid) = guid_body.strip_suffix('}')
        && is_valid_guid(guid)
    {
        return Some(without_sep.to_owned());
    }

    let candidate = without_sep
        .strip_prefix(r"\\.\")
        .or_else(|| without_sep.strip_prefix(r"\\?\"))
        .unwrap_or(without_sep);

    let bytes = candidate.as_bytes();
    let drive_letter = match bytes {
        [ch] if ch.is_ascii_alphabetic() => *ch as char,
        [ch, b':'] if ch.is_ascii_alphabetic() => *ch as char,
        _ => return None,
    };

    Some(format!(r"\\.\{}:", drive_letter.to_ascii_uppercase()))
}

fn strip_volume_guid_prefix(path: &str) -> Option<&str> {
    const PREFIX: &str = r"\\?\volume{";
    if path.len() < PREFIX.len() {
        return None;
    }
    let (head, tail) = path.split_at(PREFIX.len());
    if head.eq_ignore_ascii_case(PREFIX) {
        Some(tail)
    } else {
        None
    }
}

fn is_valid_guid(guid: &str) -> bool {
    const GROUP_LENS: [usize; 5] = [8, 4, 4, 4, 12];
    let mut parts = guid.split('-');
    for expected_len in GROUP_LENS {
        let Some(part) = parts.next() else {
            return false;
        };
        if part.len() != expected_len || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
    }
    parts.next().is_none()
}

fn supports_registry_cache(ctx: &CleanContext<'_>) -> bool {
    (ctx.os_major, ctx.os_minor) >= (6, 3)
}

fn supports_combine_memory_lists(ctx: &CleanContext<'_>) -> bool {
    ctx.os_major >= 10
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) trait CleanBackend {
    fn enable_privileges(&self) -> Vec<String>;
    fn set_memory_list(&self, command: u32) -> i32;
    fn flush_system_file_cache(&self) -> i32;
    fn flush_volume(&self, volume_device_path: &str) -> Result<(), u32>;
    fn reconcile_registry_cache(&self) -> i32;
    fn combine_physical_memory(&self) -> i32;
}

#[cfg(windows)]
struct WindowsBackend;

#[cfg(windows)]
impl CleanBackend for WindowsBackend {
    fn enable_privileges(&self) -> Vec<String> {
        crate::privilege::enable_required_privileges()
    }

    fn set_memory_list(&self, command: u32) -> i32 {
        crate::ntapi::set_memory_list_command(command)
    }

    fn flush_system_file_cache(&self) -> i32 {
        crate::ntapi::flush_system_file_cache()
    }

    fn flush_volume(&self, volume_device_path: &str) -> Result<(), u32> {
        crate::ntapi::flush_volume(volume_device_path)
    }

    fn reconcile_registry_cache(&self) -> i32 {
        crate::ntapi::reconcile_registry_cache()
    }

    fn combine_physical_memory(&self) -> i32 {
        crate::ntapi::combine_physical_memory()
    }
}

fn ntstatus_step(item: CleanMask, ntstatus: i32) -> StepResult {
    let detail = if ntstatus == STATUS_SUCCESS {
        None
    } else {
        Some(format!("NTSTATUS 0x{:08X}", ntstatus as u32))
    };
    StepResult {
        item,
        ntstatus,
        win32_error: None,
        skipped: false,
        detail,
    }
}

fn skipped_step(item: CleanMask, reason: &str) -> StepResult {
    StepResult {
        item,
        ntstatus: STATUS_SUCCESS,
        win32_error: None,
        skipped: true,
        detail: Some(reason.to_owned()),
    }
}

fn map_win32_to_ntstatus(err: u32) -> i32 {
    match err {
        WIN32_ERROR_ACCESS_DENIED => STATUS_ACCESS_DENIED,
        WIN32_ERROR_PRIVILEGE_NOT_HELD => STATUS_PRIVILEGE_NOT_HELD,
        _ => STATUS_UNSUCCESSFUL,
    }
}

fn normalize_unique_volumes(volumes: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for raw in volumes {
        if let Some(path) = normalize_volume_path(raw)
            && seen.insert(path.to_ascii_uppercase())
        {
            normalized.push(path);
        }
    }
    normalized
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn execute_clean_with_backend(
    mask: CleanMask,
    ctx: &CleanContext<'_>,
    backend: &impl CleanBackend,
) -> CleanExecutionResult {
    let started = Instant::now();
    if mask.is_empty() {
        return CleanExecutionResult {
            elapsed_ms: started.elapsed().as_millis() as u64,
            privilege_errors: Vec::new(),
            steps: Vec::new(),
        };
    }

    let privilege_errors = backend.enable_privileges();
    let mut steps = Vec::new();

    if mask.contains(CleanMask::WORKING_SET) {
        steps.push(ntstatus_step(
            CleanMask::WORKING_SET,
            backend.set_memory_list(MEMORY_EMPTY_WORKING_SETS),
        ));
    }

    if mask.contains(CleanMask::SYSTEM_FILE_CACHE) {
        steps.push(ntstatus_step(
            CleanMask::SYSTEM_FILE_CACHE,
            backend.flush_system_file_cache(),
        ));
    }

    if mask.contains(CleanMask::MODIFIED_FILE_CACHE) {
        let volumes = normalize_unique_volumes(ctx.fixed_volumes);
        if volumes.is_empty() {
            steps.push(skipped_step(
                CleanMask::MODIFIED_FILE_CACHE,
                "no valid fixed volumes provided",
            ));
        } else {
            let mut failures = Vec::new();
            let mut first_win32_error = None;
            for vol in &volumes {
                if let Err(err) = backend.flush_volume(vol) {
                    if first_win32_error.is_none() {
                        first_win32_error = Some(err);
                    }
                    failures.push(format!("{vol} (win32 {err})"));
                }
            }
            if let Some(err) = first_win32_error {
                steps.push(StepResult {
                    item: CleanMask::MODIFIED_FILE_CACHE,
                    ntstatus: map_win32_to_ntstatus(err),
                    win32_error: Some(err),
                    skipped: false,
                    detail: Some(format!("failed volumes: {}", failures.join(", "))),
                });
            } else {
                steps.push(ntstatus_step(
                    CleanMask::MODIFIED_FILE_CACHE,
                    STATUS_SUCCESS,
                ));
            }
        }
    }

    if mask.contains(CleanMask::MODIFIED_LIST) {
        steps.push(ntstatus_step(
            CleanMask::MODIFIED_LIST,
            backend.set_memory_list(MEMORY_FLUSH_MODIFIED_LIST),
        ));
    }

    if mask.contains(CleanMask::STANDBY_LIST) {
        steps.push(ntstatus_step(
            CleanMask::STANDBY_LIST,
            backend.set_memory_list(MEMORY_PURGE_STANDBY_LIST),
        ));
    }

    if mask.contains(CleanMask::STANDBY_PRIORITY0_LIST) {
        if mask.contains(CleanMask::STANDBY_LIST) {
            steps.push(skipped_step(
                CleanMask::STANDBY_PRIORITY0_LIST,
                "covered by STANDBY_LIST",
            ));
        } else {
            steps.push(ntstatus_step(
                CleanMask::STANDBY_PRIORITY0_LIST,
                backend.set_memory_list(MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST),
            ));
        }
    }

    if mask.contains(CleanMask::REGISTRY_CACHE) {
        if supports_registry_cache(ctx) {
            steps.push(ntstatus_step(
                CleanMask::REGISTRY_CACHE,
                backend.reconcile_registry_cache(),
            ));
        } else {
            steps.push(skipped_step(
                CleanMask::REGISTRY_CACHE,
                "requires Windows 8.1+ (6.3+)",
            ));
        }
    }

    if mask.contains(CleanMask::COMBINE_MEMORY_LISTS) {
        if supports_combine_memory_lists(ctx) {
            steps.push(ntstatus_step(
                CleanMask::COMBINE_MEMORY_LISTS,
                backend.combine_physical_memory(),
            ));
        } else {
            steps.push(skipped_step(
                CleanMask::COMBINE_MEMORY_LISTS,
                "requires Windows 10+ (10.0+)",
            ));
        }
    }

    CleanExecutionResult {
        elapsed_ms: started.elapsed().as_millis() as u64,
        privilege_errors,
        steps,
    }
}

/// Executes the selected memory reduction steps using caller-injected context.
#[cfg(windows)]
pub fn execute_clean(mask: CleanMask, ctx: &CleanContext<'_>) -> CleanExecutionResult {
    execute_clean_with_backend(mask, ctx, &WindowsBackend)
}

/// Non-Windows stub returning skipped step entries without touching the host OS.
#[cfg(not(windows))]
pub fn execute_clean(mask: CleanMask, _ctx: &CleanContext<'_>) -> CleanExecutionResult {
    let started = Instant::now();
    let ordered = [
        CleanMask::WORKING_SET,
        CleanMask::SYSTEM_FILE_CACHE,
        CleanMask::MODIFIED_FILE_CACHE,
        CleanMask::MODIFIED_LIST,
        CleanMask::STANDBY_LIST,
        CleanMask::STANDBY_PRIORITY0_LIST,
        CleanMask::REGISTRY_CACHE,
        CleanMask::COMBINE_MEMORY_LISTS,
    ];
    let steps = ordered
        .into_iter()
        .filter(|bit| mask.contains(*bit))
        .map(|bit| skipped_step(bit, "unsupported platform (non-Windows)"))
        .collect();
    CleanExecutionResult {
        elapsed_ms: started.elapsed().as_millis() as u64,
        privilege_errors: Vec::new(),
        steps,
    }
}

/// Returns `true` if any executed step failed due to missing privilege or access denial.
#[must_use]
pub fn is_privilege_error(result: &CleanExecutionResult) -> bool {
    result.steps.iter().any(|step| {
        if step.skipped {
            return false;
        }
        matches!(step.ntstatus, STATUS_PRIVILEGE_NOT_HELD | STATUS_ACCESS_DENIED)
            || matches!(
                step.win32_error,
                Some(WIN32_ERROR_ACCESS_DENIED | WIN32_ERROR_PRIVILEGE_NOT_HELD)
            )
    })
}
