//! Single data-bridge module connecting `argus-mem-reduct` to Argus runtime state.
//!
//! This is the only file in `src-gpui` allowed to read Argus internal snapshot,
//! disk, OS version, elevation, config directory, and toast APIs for memory
//! reduction. It performs zero system introspection queries and spawns no
//! background polling threads.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use argus_mem_reduct::{CleanContext, CleanExecutionResult, CleanMask, StepResult, execute_clean};
use gpui_kit::{Bounds, Context, Pixels};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::widgets::ToastKind;
use super::{Desktop, theme};
use crate::native_runtime::{Host, HostEvent};

const CONFIG_FILE_NAME: &str = "mem-reduct.json";
const EXEC_FLAG: &str = "--mem-reduct-exec";
const MEM_REDUCT_HOTKEY_ID: i32 = 0xB001;
const MIN_THRESHOLD_PERCENT: u8 = 50;
const MAX_THRESHOLD_PERCENT: u8 = 95;
const MIN_INTERVAL_MINUTES: u32 = 1;
const MAX_INTERVAL_MINUTES: u32 = 1440;
const MIN_COOLDOWN_SECS: u64 = 5;
const MAX_COOLDOWN_SECS: u64 = 3600;
const ELEVATED_WAIT_TIMEOUT_MS: u32 = 60_000;
const WIN32_ERROR_CANCELLED: u32 = 1223;
const HOTKEY_PRESETS: [&str; 4] = ["Ctrl+Alt+F1", "Ctrl+Alt+F2", "Ctrl+Shift+F1", "Ctrl+Alt+M"];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerSource {
    Manual,
    Tray,
    Hotkey,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSignal {
    Trigger(TriggerSource),
    CleanFinished,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(in crate::frontend) struct MemReductConfig {
    pub mask: CleanMask,
    pub auto_threshold_enabled: bool,
    pub auto_threshold_percent: u8,
    pub auto_interval_enabled: bool,
    pub auto_interval_minutes: u32,
    pub cooldown_secs: u64,
    pub hotkey_enabled: bool,
    pub hotkey: String,
}

impl Default for MemReductConfig {
    fn default() -> Self {
        Self {
            mask: CleanMask::DEFAULT,
            auto_threshold_enabled: false,
            auto_threshold_percent: 80,
            auto_interval_enabled: false,
            auto_interval_minutes: 30,
            cooldown_secs: 30,
            hotkey_enabled: false,
            hotkey: HOTKEY_PRESETS[0].to_owned(),
        }
    }
}

impl MemReductConfig {
    fn normalized(mut self) -> Self {
        self.auto_threshold_percent = self
            .auto_threshold_percent
            .clamp(MIN_THRESHOLD_PERCENT, MAX_THRESHOLD_PERCENT);
        self.auto_interval_minutes = self
            .auto_interval_minutes
            .clamp(MIN_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES);
        self.cooldown_secs = self
            .cooldown_secs
            .clamp(MIN_COOLDOWN_SECS, MAX_COOLDOWN_SECS);
        if self.hotkey.trim().is_empty() {
            self.hotkey = HOTKEY_PRESETS[0].to_owned();
        }
        self
    }
}

#[derive(Clone, Debug)]
pub(in crate::frontend) struct LastCleanSummary {
    pub timestamp: String,
    pub freed_bytes: Option<u64>,
    pub before_load_percent: f64,
    pub after_load_percent: Option<f64>,
    pub elapsed_ms: u64,
    pub steps: Vec<StepResult>,
    pub privilege_errors: Vec<String>,
    pub error: Option<String>,
    pub cancelled: bool,
}

#[derive(Clone, Debug)]
pub(in crate::frontend) struct UiSnapshot {
    pub config: MemReductConfig,
    pub in_flight: bool,
    pub elevated: bool,
    pub popover_open: bool,
    pub details_expanded: bool,
    pub anchor_bounds: Option<Bounds<Pixels>>,
    pub hotkey_error: Option<String>,
    pub last: Option<LastCleanSummary>,
}

struct PendingCompletion {
    source: TriggerSource,
    before_avail_bytes: u64,
    before_load_percent: f64,
    execution: Result<CleanExecutionResult, ExecFailure>,
}

enum ExecFailure {
    Cancelled,
    Message(String),
}

struct BridgeState {
    config_path: Option<PathBuf>,
    config: MemReductConfig,
    in_flight: bool,
    elevated: bool,
    popover_open: bool,
    details_expanded: bool,
    anchor_bounds: Option<Bounds<Pixels>>,
    hotkey_hwnd: Option<isize>,
    hotkey_registered: bool,
    hotkey_error: Option<String>,
    last_clean_at: Option<Instant>,
    auto_interval_origin: Instant,
    pending: Option<PendingCompletion>,
    last: Option<LastCleanSummary>,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self {
            config_path: None,
            config: MemReductConfig::default(),
            in_flight: false,
            elevated: false,
            popover_open: false,
            details_expanded: false,
            anchor_bounds: None,
            hotkey_hwnd: None,
            hotkey_registered: false,
            hotkey_error: None,
            last_clean_at: None,
            auto_interval_origin: Instant::now(),
            pending: None,
            last: None,
        }
    }
}

static STATE: LazyLock<Mutex<BridgeState>> = LazyLock::new(|| Mutex::new(BridgeState::default()));

fn lock_state() -> std::sync::MutexGuard<'static, BridgeState> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn ensure_config_loaded(desktop: &Desktop) {
    let mut state = lock_state();
    if state.config_path.is_some() {
        return;
    }
    let Ok(dir) = desktop.host.path().app_config_dir() else {
        return;
    };
    let path = dir.join(CONFIG_FILE_NAME);
    if let Ok(raw) = std::fs::read_to_string(&path)
        && let Ok(parsed) = serde_json::from_str::<MemReductConfig>(&raw)
    {
        state.config = parsed.normalized();
    }
    state.config_path = Some(path);
    let hotkey_enabled = state.config.hotkey_enabled;
    let hotkey = state.config.hotkey.clone();
    let hwnd = state.hotkey_hwnd;
    drop(state);
    if hotkey_enabled && let Some(hwnd) = hwnd {
        apply_hotkey_registration(hwnd, true, &hotkey);
    }
}

fn save_config(path: Option<&Path>, config: &MemReductConfig) {
    let Some(path) = path else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string_pretty(config) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(path, json);
}

fn load_percent(mem_used: u64, mem_total: u64) -> f64 {
    if mem_total == 0 {
        0.0
    } else {
        (mem_used as f64 / mem_total as f64 * 100.0).clamp(0.0, 100.0)
    }
}

fn compute_freed_bytes(before_avail: u64, after_avail: u64) -> u64 {
    after_avail.saturating_sub(before_avail)
}

fn fixed_volumes_from_snapshot(snapshot: &argus_core::Snapshot) -> Vec<String> {
    snapshot
        .hardware
        .disks
        .iter()
        .filter(|disk| !disk.info.removable)
        .flat_map(|disk| disk.info.volumes.iter().cloned())
        .collect()
}

fn parse_os_version(version_text: Option<&str>) -> (u32, u32, u32) {
    let Some(text) = version_text else {
        return (10, 0, 0);
    };
    let build = text
        .split("build ")
        .nth(1)
        .or_else(|| text.split('(').nth(1))
        .map(|tail| {
            tail.chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>()
        })
        .and_then(|digits| digits.parse::<u32>().ok())
        .unwrap_or(0);
    (10, 0, build)
}

fn current_timestamp() -> String {
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    format!("{:02}:{:02}:{:02}", now.hour(), now.minute(), now.second())
}

fn format_summary_toast(summary: &LastCleanSummary) -> (ToastKind, String) {
    if summary.cancelled {
        return (ToastKind::Info, "已取消内存清理提权请求".to_owned());
    }
    if let Some(error) = summary.error.as_deref() {
        return (ToastKind::Error, format!("内存清理失败：{error}"));
    }
    let freed = summary
        .freed_bytes
        .map(|bytes| theme::memory(bytes as f64))
        .unwrap_or_else(|| "待刷新".to_owned());
    let load_delta = summary
        .after_load_percent
        .map(|after| format!("{:.1}% → {:.1}%", summary.before_load_percent, after))
        .unwrap_or_else(|| format!("{:.1}%", summary.before_load_percent));
    let failed = summary
        .steps
        .iter()
        .filter(|step| !step.skipped && step.ntstatus != 0)
        .count();
    let kind = if failed == 0 {
        ToastKind::Success
    } else if argus_mem_reduct::is_privilege_error(&CleanExecutionResult {
        elapsed_ms: summary.elapsed_ms,
        privilege_errors: summary.privilege_errors.clone(),
        steps: summary.steps.clone(),
    }) {
        ToastKind::Error
    } else {
        ToastKind::Info
    };
    let suffix = if failed > 0 {
        format!("（{failed} 项未完成）")
    } else {
        String::new()
    };
    (
        kind,
        format!("已释放 {freed}（{load_delta}，{} ms）{suffix}", summary.elapsed_ms),
    )
}

fn finalize_pending(
    desktop: &mut Desktop,
    pending: PendingCompletion,
    after_sample: Option<(u64, f64)>,
) {
    let summary = match pending.execution {
        Ok(result) => LastCleanSummary {
            timestamp: current_timestamp(),
            freed_bytes: after_sample
                .map(|(after_avail, _)| compute_freed_bytes(pending.before_avail_bytes, after_avail)),
            before_load_percent: pending.before_load_percent,
            after_load_percent: after_sample.map(|(_, load)| load),
            elapsed_ms: result.elapsed_ms,
            steps: result.steps,
            privilege_errors: result.privilege_errors,
            error: None,
            cancelled: false,
        },
        Err(ExecFailure::Cancelled) => LastCleanSummary {
            timestamp: current_timestamp(),
            freed_bytes: None,
            before_load_percent: pending.before_load_percent,
            after_load_percent: after_sample.map(|(_, load)| load),
            elapsed_ms: 0,
            steps: Vec::new(),
            privilege_errors: Vec::new(),
            error: None,
            cancelled: true,
        },
        Err(ExecFailure::Message(msg)) => LastCleanSummary {
            timestamp: current_timestamp(),
            freed_bytes: None,
            before_load_percent: pending.before_load_percent,
            after_load_percent: after_sample.map(|(_, load)| load),
            elapsed_ms: 0,
            steps: Vec::new(),
            privilege_errors: Vec::new(),
            error: Some(msg),
            cancelled: false,
        },
    };
    let (kind, text) = format_summary_toast(&summary);
    let show_toast = !matches!(pending.source, TriggerSource::Auto) || summary.error.is_none();
    {
        let mut state = lock_state();
        state.last_clean_at = Some(Instant::now());
        state.auto_interval_origin = Instant::now();
        state.last = Some(summary);
    }
    if show_toast {
        desktop.notify_toast(kind, text);
    }
}

pub(in crate::frontend) fn ui_state() -> UiSnapshot {
    let state = lock_state();
    UiSnapshot {
        config: state.config.clone(),
        in_flight: state.in_flight,
        elevated: state.elevated,
        popover_open: state.popover_open,
        details_expanded: state.details_expanded,
        anchor_bounds: state.anchor_bounds,
        hotkey_error: state.hotkey_error.clone(),
        last: state.last.clone(),
    }
}

pub(in crate::frontend) fn toggle_popover() {
    let mut state = lock_state();
    state.popover_open = !state.popover_open;
}

pub(in crate::frontend) fn set_popover_open(open: bool) {
    let mut state = lock_state();
    state.popover_open = open;
}

pub(in crate::frontend) fn toggle_details() {
    let mut state = lock_state();
    state.details_expanded = !state.details_expanded;
}

pub(in crate::frontend) fn set_anchor_bounds(bounds: Bounds<Pixels>) {
    let mut state = lock_state();
    state.anchor_bounds = Some(bounds);
}

fn update_config(mutate: impl FnOnce(&mut MemReductConfig)) -> (Option<PathBuf>, MemReductConfig) {
    let mut state = lock_state();
    mutate(&mut state.config);
    state.config = state.config.clone().normalized();
    (state.config_path.clone(), state.config.clone())
}

pub(in crate::frontend) fn toggle_mask_bit(bit: CleanMask) {
    let (path, config) = update_config(|cfg| cfg.mask.toggle(bit));
    save_config(path.as_deref(), &config);
}

pub(in crate::frontend) fn set_auto_threshold_enabled(enabled: bool) {
    let (path, config) = update_config(|cfg| cfg.auto_threshold_enabled = enabled);
    save_config(path.as_deref(), &config);
}

pub(in crate::frontend) fn step_auto_threshold(delta: i8) {
    let (path, config) = update_config(|cfg| {
        let next = i16::from(cfg.auto_threshold_percent) + i16::from(delta);
        cfg.auto_threshold_percent =
            next.clamp(i16::from(MIN_THRESHOLD_PERCENT), i16::from(MAX_THRESHOLD_PERCENT)) as u8;
    });
    save_config(path.as_deref(), &config);
}

pub(in crate::frontend) fn set_auto_interval_enabled(enabled: bool) {
    let (path, config) = update_config(|cfg| cfg.auto_interval_enabled = enabled);
    if enabled {
        lock_state().auto_interval_origin = Instant::now();
    }
    save_config(path.as_deref(), &config);
}

pub(in crate::frontend) fn step_auto_interval(delta: i32) {
    let (path, config) = update_config(|cfg| {
        let next = cfg.auto_interval_minutes as i32 + delta;
        cfg.auto_interval_minutes = next
            .clamp(MIN_INTERVAL_MINUTES as i32, MAX_INTERVAL_MINUTES as i32)
            as u32;
    });
    save_config(path.as_deref(), &config);
}

pub(in crate::frontend) fn set_hotkey_enabled(enabled: bool) {
    let (path, config) = update_config(|cfg| cfg.hotkey_enabled = enabled);
    save_config(path.as_deref(), &config);
    let hwnd = lock_state().hotkey_hwnd;
    if let Some(hwnd) = hwnd {
        apply_hotkey_registration(hwnd, config.hotkey_enabled, &config.hotkey);
    }
}

pub(in crate::frontend) fn cycle_hotkey_preset() {
    let (path, config) = update_config(|cfg| {
        let idx = HOTKEY_PRESETS
            .iter()
            .position(|preset| preset.eq_ignore_ascii_case(&cfg.hotkey))
            .unwrap_or(0);
        cfg.hotkey = HOTKEY_PRESETS[(idx + 1) % HOTKEY_PRESETS.len()].to_owned();
    });
    save_config(path.as_deref(), &config);
    let hwnd = lock_state().hotkey_hwnd;
    if let Some(hwnd) = hwnd && config.hotkey_enabled {
        apply_hotkey_registration(hwnd, true, &config.hotkey);
    }
}

/// Registers the configured memory-cleanup global hotkey on the main window.
pub(crate) fn init_hotkey(_app: &Host, hwnd: windows::Win32::Foundation::HWND) {
    let raw_hwnd = hwnd.0 as isize;
    let (enabled, shortcut) = {
        let mut state = lock_state();
        state.hotkey_hwnd = Some(raw_hwnd);
        (state.config.hotkey_enabled, state.config.hotkey.clone())
    };
    if enabled {
        apply_hotkey_registration(raw_hwnd, true, &shortcut);
    }
}

/// Dispatches `WM_HOTKEY` when it matches the memory-cleanup hotkey ID.
pub(crate) fn handle_hotkey(wparam: usize, app: &Host) -> bool {
    if wparam as i32 != MEM_REDUCT_HOTKEY_ID {
        return false;
    }
    app.emit(HostEvent::MemReduct(HostSignal::Trigger(
        TriggerSource::Hotkey,
    )));
    true
}

fn apply_hotkey_registration(raw_hwnd: isize, enabled: bool, shortcut: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
        };
        let hwnd = HWND(raw_hwnd as _);
        {
            let mut state = lock_state();
            if state.hotkey_registered {
                // SAFETY: `hwnd` is the main window handle where this ID was registered.
                let _ = unsafe { UnregisterHotKey(Some(hwnd), MEM_REDUCT_HOTKEY_ID) };
                state.hotkey_registered = false;
            }
            state.hotkey_error = None;
        }
        if !enabled {
            return;
        }
        let accel = match crate::hotkey::parse(shortcut) {
            Ok(a) => a,
            Err(issue) => {
                lock_state().hotkey_error = Some(format!("快捷键无效：{issue:?}"));
                return;
            }
        };
        let mods = HOT_KEY_MODIFIERS(accel.modifiers()) | MOD_NOREPEAT;
        // SAFETY: called on the main window thread with a valid HWND.
        match unsafe {
            RegisterHotKey(
                Some(hwnd),
                MEM_REDUCT_HOTKEY_ID,
                mods,
                u32::from(accel.virtual_key()),
            )
        } {
            Ok(()) => {
                let mut state = lock_state();
                state.hotkey_registered = true;
                state.hotkey_error = None;
            }
            Err(err) => {
                let code = (err.code().0 as u32) & 0xFFFF;
                lock_state().hotkey_error = Some(format!("热键注册失败（错误码 {code}）"));
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (raw_hwnd, enabled, shortcut);
    }
}

/// Starts a memory cleanup run using premise data sourced exclusively from Argus.
pub(in crate::frontend) fn trigger_clean(
    desktop: &mut Desktop,
    source: TriggerSource,
    cx: &mut Context<Desktop>,
) {
    ensure_config_loaded(desktop);
    let Some(snapshot) = desktop.snapshot.clone() else {
        if !matches!(source, TriggerSource::Auto) {
            desktop.notify_toast(ToastKind::Info, "等待系统内存数据就绪");
        }
        return;
    };
    let elevated = desktop.held.info.elevated || desktop.host.app().elevated;
    if matches!(source, TriggerSource::Auto) && !elevated {
        return;
    }
    let mask = {
        let mut state = lock_state();
        state.elevated = elevated;
        if state.in_flight {
            return;
        }
        if state.config.mask.is_empty() {
            drop(state);
            if !matches!(source, TriggerSource::Auto) {
                desktop.notify_toast(ToastKind::Info, "请先勾选至少一项清理内容");
            }
            return;
        }
        state.in_flight = true;
        state.config.mask
    };

    let sys = &snapshot.system;
    let before_avail_bytes = sys.mem_available;
    let before_load_percent = load_percent(sys.mem_used, sys.mem_total);
    let fixed_volumes = fixed_volumes_from_snapshot(&snapshot);
    let os_text = match desktop.held.info.windows.as_deref() {
        Some(text) => Some(text),
        None => crate::diagnostics::windows_version(),
    };
    let (os_major, os_minor, os_build) = parse_os_version(os_text);
    let host = desktop.host.clone();
    cx.notify();

    let spawn = std::thread::Builder::new()
        .name("argus-mem-reduct".to_owned())
        .spawn(move || {
            let execution = if elevated {
                let ctx = CleanContext {
                    os_major,
                    os_minor,
                    os_build,
                    fixed_volumes: &fixed_volumes,
                };
                Ok(execute_clean(mask, &ctx))
            } else {
                run_elevated_child(mask, os_major, os_minor, os_build, &fixed_volumes)
            };
            let mut state = lock_state();
            state.in_flight = false;
            state.pending = Some(PendingCompletion {
                source,
                before_avail_bytes,
                before_load_percent,
                execution,
            });
            drop(state);
            host.emit(HostEvent::MemReduct(HostSignal::CleanFinished));
        });

    if let Err(err) = spawn {
        let mut state = lock_state();
        state.in_flight = false;
        drop(state);
        if !matches!(source, TriggerSource::Auto) {
            desktop.notify_toast(ToastKind::Error, format!("无法启动清理线程：{err}"));
        }
    }
}

/// Hooked onto Argus's existing snapshot update callback (zero extra polling).
pub(in crate::frontend) fn on_memory_sample(desktop: &mut Desktop, cx: &mut Context<Desktop>) {
    ensure_config_loaded(desktop);
    let Some(snapshot) = desktop.snapshot.as_ref() else {
        return;
    };
    let elevated = desktop.held.info.elevated || desktop.host.app().elevated;
    let avail = snapshot.system.mem_available;
    let load = load_percent(snapshot.system.mem_used, snapshot.system.mem_total);

    let pending = {
        let mut state = lock_state();
        state.elevated = elevated;
        state.pending.take()
    };
    if let Some(pending) = pending {
        finalize_pending(desktop, pending, Some((avail, load)));
        cx.notify();
        return;
    }

    if !elevated {
        return;
    }
    let should_auto = {
        let state = lock_state();
        if state.in_flight || state.config.mask.is_empty() {
            false
        } else {
            let now = Instant::now();
            let cooled = state
                .last_clean_at
                .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(state.config.cooldown_secs));
            let hit_threshold = state.config.auto_threshold_enabled
                && load >= f64::from(state.config.auto_threshold_percent);
            let hit_interval = state.config.auto_interval_enabled
                && now.duration_since(state.auto_interval_origin)
                    >= Duration::from_secs(u64::from(state.config.auto_interval_minutes) * 60);
            cooled && (hit_threshold || hit_interval)
        }
    };
    if should_auto {
        trigger_clean(desktop, TriggerSource::Auto, cx);
    }
}

/// Handles `HostEvent::MemReduct` signals delivered on the UI thread.
pub(in crate::frontend) fn on_host_signal(
    desktop: &mut Desktop,
    signal: HostSignal,
    cx: &mut Context<Desktop>,
) {
    match signal {
        HostSignal::Trigger(source) => trigger_clean(desktop, source, cx),
        HostSignal::CleanFinished => {
            let immediate = {
                let mut state = lock_state();
                let should_finalize_now = desktop.paused
                    || state
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.execution.is_err());
                if should_finalize_now {
                    state.pending.take()
                } else {
                    None
                }
            };
            if let Some(pending) = immediate {
                finalize_pending(desktop, pending, None);
            }
            cx.notify();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ExecCliArgs {
    mask: CleanMask,
    os_major: u32,
    os_minor: u32,
    os_build: u32,
    volumes: Vec<String>,
    result_file: PathBuf,
}

fn parse_exec_args(args: &[String]) -> Option<Result<ExecCliArgs, String>> {
    if !args.iter().any(|arg| arg == EXEC_FLAG) {
        return None;
    }
    let mut mask = None;
    let mut os_major = None;
    let mut os_minor = None;
    let mut os_build = None;
    let mut volumes = Vec::new();
    let mut result_file = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            EXEC_FLAG => i += 1,
            "--mask" => {
                let Some(val) = args.get(i + 1) else {
                    return Some(Err("missing --mask value".to_owned()));
                };
                let bits = match val.parse::<u32>() {
                    Ok(v) => v,
                    Err(e) => return Some(Err(format!("invalid --mask: {e}"))),
                };
                mask = CleanMask::from_bits(bits);
                if mask.is_none() {
                    return Some(Err(format!("unknown mask bits: {bits}")));
                }
                i += 2;
            }
            "--os-major" => {
                let Some(val) = args.get(i + 1) else {
                    return Some(Err("missing --os-major value".to_owned()));
                };
                os_major = val.parse::<u32>().ok();
                i += 2;
            }
            "--os-minor" => {
                let Some(val) = args.get(i + 1) else {
                    return Some(Err("missing --os-minor value".to_owned()));
                };
                os_minor = val.parse::<u32>().ok();
                i += 2;
            }
            "--os-build" => {
                let Some(val) = args.get(i + 1) else {
                    return Some(Err("missing --os-build value".to_owned()));
                };
                os_build = val.parse::<u32>().ok();
                i += 2;
            }
            "--volumes" => {
                let Some(val) = args.get(i + 1) else {
                    return Some(Err("missing --volumes value".to_owned()));
                };
                volumes = val
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                i += 2;
            }
            "--result-file" => {
                let Some(val) = args.get(i + 1) else {
                    return Some(Err("missing --result-file value".to_owned()));
                };
                result_file = Some(PathBuf::from(val));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let parsed = (|| -> Result<ExecCliArgs, String> {
        Ok(ExecCliArgs {
            mask: mask.ok_or_else(|| "missing --mask".to_owned())?,
            os_major: os_major.ok_or_else(|| "missing --os-major".to_owned())?,
            os_minor: os_minor.ok_or_else(|| "missing --os-minor".to_owned())?,
            os_build: os_build.ok_or_else(|| "missing --os-build".to_owned())?,
            volumes,
            result_file: result_file.ok_or_else(|| "missing --result-file".to_owned())?,
        })
    })();
    Some(parsed)
}

/// Hidden elevated subprocess entry invoked before single-instance lock and GPUI init.
pub fn run_exec_mode() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = parse_exec_args(&args)?;
    let cli = match parsed {
        Ok(cli) => cli,
        Err(_) => return Some(2),
    };
    let ctx = CleanContext {
        os_major: cli.os_major,
        os_minor: cli.os_minor,
        os_build: cli.os_build,
        fixed_volumes: &cli.volumes,
    };
    let result = execute_clean(cli.mask, &ctx);
    let Ok(json) = serde_json::to_vec(&result) else {
        return Some(1);
    };
    if let Some(parent) = cli.result_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&cli.result_file, json).is_err() {
        return Some(1);
    }
    Some(0)
}

fn run_elevated_child(
    mask: CleanMask,
    os_major: u32,
    os_minor: u32,
    os_build: u32,
    fixed_volumes: &[String],
) -> Result<CleanExecutionResult, ExecFailure> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        use windows::core::{PCWSTR, w};

        let exe = std::env::current_exe()
            .map_err(|err| ExecFailure::Message(format!("无法定位程序路径：{err}")))?;
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let result_path = std::env::temp_dir()
            .join(format!("argus-mem-reduct-{}-{seq}.json", std::process::id()));

        let mut params = format!(
            "{EXEC_FLAG} --mask {} --os-major {os_major} --os-minor {os_minor} --os-build {os_build}",
            mask.bits()
        );
        if !fixed_volumes.is_empty() {
            params.push_str(" --volumes \"");
            params.push_str(&fixed_volumes.join(","));
            params.push('"');
        }
        params.push_str(" --result-file \"");
        params.push_str(&result_path.to_string_lossy());
        params.push('"');

        let exe_wide: Vec<u16> = exe
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let params_wide: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();

        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe_wide.as_ptr()),
            lpParameters: PCWSTR(params_wide.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };

        // SAFETY: `exe_wide` and `params_wide` remain live NUL-terminated UTF-16 buffers.
        if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
            let code = (err.code().0 as u32) & 0xFFFF;
            let last = unsafe { GetLastError().0 };
            if code == WIN32_ERROR_CANCELLED || last == WIN32_ERROR_CANCELLED {
                return Err(ExecFailure::Cancelled);
            }
            return Err(ExecFailure::Message(format!("提权启动失败（错误码 {code}）")));
        }

        let process = info.hProcess;
        let wait = unsafe { WaitForSingleObject(process, ELEVATED_WAIT_TIMEOUT_MS) };
        let mut exit_code = 1u32;
        if wait == WAIT_OBJECT_0 {
            let _ = unsafe { GetExitCodeProcess(process, &mut exit_code) };
        }
        unsafe {
            let _ = CloseHandle(HANDLE(process.0));
        }

        let raw = std::fs::read_to_string(&result_path);
        let _ = std::fs::remove_file(&result_path);
        if wait != WAIT_OBJECT_0 {
            return Err(ExecFailure::Message("提权子进程执行超时".to_owned()));
        }
        let body = raw.map_err(|err| {
            ExecFailure::Message(format!("读取清理结果失败（退出码 {exit_code}）：{err}"))
        })?;
        serde_json::from_str::<CleanExecutionResult>(&body)
            .map_err(|err| ExecFailure::Message(format!("解析清理结果失败：{err}")))
    }
    #[cfg(not(windows))]
    {
        let _ = (mask, os_major, os_minor, os_build, fixed_volumes);
        Err(ExecFailure::Message("仅支持 Windows 平台".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use argus_core::Snapshot;
    use argus_core::hardware::{DiskInfo, DiskStats};
    use argus_mem_reduct::CleanMask;

    use super::{
        ExecCliArgs, MemReductConfig, compute_freed_bytes, fixed_volumes_from_snapshot,
        load_percent, parse_exec_args, parse_os_version,
    };

    #[test]
    fn config_round_trip_and_clamping() {
        let cfg = MemReductConfig {
            mask: CleanMask::DEFAULT | CleanMask::MODIFIED_LIST,
            auto_threshold_enabled: true,
            auto_threshold_percent: 99,
            auto_interval_enabled: true,
            auto_interval_minutes: 0,
            cooldown_secs: 1,
            hotkey_enabled: true,
            hotkey: "Ctrl+Alt+F2".to_owned(),
        }
        .normalized();
        assert_eq!(cfg.auto_threshold_percent, 95);
        assert_eq!(cfg.auto_interval_minutes, 1);
        assert_eq!(cfg.cooldown_secs, 5);

        let json = serde_json::to_string(&cfg).expect("serialize");
        let parsed: MemReductConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn parse_exec_args_reads_cli_context_without_queries() {
        let args: Vec<String> = [
            "--mem-reduct-exec",
            "--mask",
            "103",
            "--os-major",
            "10",
            "--os-minor",
            "0",
            "--os-build",
            "26100",
            "--volumes",
            "C:,D:",
            "--result-file",
            r"C:\Temp\out.json",
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();

        let parsed = parse_exec_args(&args)
            .expect("flag present")
            .expect("valid args");
        assert_eq!(
            parsed,
            ExecCliArgs {
                mask: CleanMask::DEFAULT,
                os_major: 10,
                os_minor: 0,
                os_build: 26100,
                volumes: vec!["C:".to_owned(), "D:".to_owned()],
                result_file: PathBuf::from(r"C:\Temp\out.json"),
            }
        );
    }

    #[test]
    fn fixed_volumes_filters_out_removable_disks() {
        let mut snapshot = Snapshot::default();
        let mut fixed = DiskInfo::default();
        fixed.removable = false;
        fixed.volumes = vec!["C:".to_owned(), "D:".to_owned()];
        let mut removable = DiskInfo::default();
        removable.removable = true;
        removable.volumes = vec!["E:".to_owned()];
        snapshot.hardware.disks = vec![
            DiskStats {
                info: Arc::new(fixed),
                ..Default::default()
            },
            DiskStats {
                info: Arc::new(removable),
                ..Default::default()
            },
        ];
        assert_eq!(fixed_volumes_from_snapshot(&snapshot), vec!["C:", "D:"]);
    }

    #[test]
    fn computes_freed_bytes_and_os_version_safely() {
        assert_eq!(compute_freed_bytes(1000, 1600), 600);
        assert_eq!(compute_freed_bytes(1600, 1000), 0);
        assert_eq!(load_percent(400, 1000), 40.0);
        assert_eq!(load_percent(100, 0), 0.0);
        assert_eq!(
            parse_os_version(Some("Windows 11 24H2 (build 26100.4061)")),
            (10, 0, 26100)
        );
        assert_eq!(parse_os_version(None), (10, 0, 0));
    }
}
