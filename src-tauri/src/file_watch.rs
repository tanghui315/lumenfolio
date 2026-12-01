//! Active Office/file-backed document watcher (M1-2).
//!
//! Design boundaries:
//! - Watches ONLY currently active/explicitly watched file-backed documents
//!   (NOT unbounded `openTabs`), keeping ref-counted parent-directory
//!   `notify = "8.2"` watchers (`NonRecursive`) so atomic replace-by-rename from
//!   Excel/Word/WPS never loses the watch when the file's inode changes.
//! - Filters Office/editor lock & temp files (`~$*`, `*.tmp`, `*.part`,
//!   `.~lock.*`, `.lumenfolio-tmp-*`, `.DS_Store`).
//! - Debounces bursts for 700ms (trailing edge), performs up to 2x 150ms
//!   rename-gap retries, skips 0-byte mid-write placeholders, suppresses our
//!   own atomic saves via a 2.5s `suppress_until` window, and emits
//!   `lumenfolio://office-file-changed` + marks SQLite `stale` + enqueues
//!   `document_index::enqueue_document_reindex`.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, UNIX_EPOCH},
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use tauri::{Emitter, Manager, State};
use tokio::sync::mpsc;

use crate::AppDatabase;

pub(crate) const OFFICE_FILE_CHANGED_EVENT: &str = "lumenfolio://office-file-changed";
pub(crate) const WATCH_DEBOUNCE_MS: u64 = 700;
pub(crate) const RENAME_GAP_RETRY_COUNT: usize = 2;
pub(crate) const RENAME_GAP_RETRY_MS: u64 = 150;
pub(crate) const SELF_WRITE_SUPPRESS_DURATION: Duration = Duration::from_millis(2500);

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OfficeFileChangedEvent {
    pub document_id: String,
    pub kind: String, // "modified" | "missing"
    pub modified: u64,
    pub file_size: u64,
}

#[derive(Clone)]
pub(crate) struct OfficeWatchState {
    inner: Arc<WatchStateInner>,
}

impl Default for OfficeWatchState {
    fn default() -> Self {
        Self::new()
    }
}

struct WatchStateInner {
    data: Mutex<WatchData>,
}

#[derive(Default)]
struct WatchData {
    watched: HashMap<String, WatchedDocEntry>,
    dir_watchers: HashMap<String, DirWatchEntry>,
    event_tx: Option<mpsc::UnboundedSender<Event>>,
    sink: Option<Arc<dyn WatchSink>>,
}

struct WatchedDocEntry {
    document_id: String,
    raw_path: PathBuf,
    normalized_path: String,
    normalized_dir: String,
    baseline_size: u64,
    baseline_modified: u64,
    suppress_until: Option<Instant>,
    debounce_gen: u64,
}

struct DirWatchEntry {
    refcount: usize,
    _watcher: RecommendedWatcher,
}

pub(crate) trait WatchSink: Send + Sync {
    fn on_file_changed(&self, event: OfficeFileChangedEvent);
}

struct TauriWatchSink {
    app: tauri::AppHandle,
}

impl WatchSink for TauriWatchSink {
    fn on_file_changed(&self, event: OfficeFileChangedEvent) {
        if event.kind == "modified" {
            let database = self.app.state::<AppDatabase>();
            if let Ok(conn) = database.conn.lock() {
                if let Err(err) = conn.execute(
                    "UPDATE documents
                     SET file_size = ?2,
                         modified = ?3,
                         updated_at = unixepoch(),
                         index_status = 'stale'
                     WHERE id = ?1",
                    params![event.document_id, event.file_size, event.modified],
                ) {
                    log::warn!(
                        "Failed to update document metadata for {}: {err}",
                        event.document_id
                    );
                }
            }
            if let Err(err) = crate::document_index::enqueue_document_reindex(
                event.document_id.clone(),
                self.app.clone(),
            ) {
                log::warn!(
                    "Failed to enqueue reindex after external change for {}: {err}",
                    event.document_id
                );
            }
        }
        if let Err(err) = self.app.emit(OFFICE_FILE_CHANGED_EVENT, event) {
            log::warn!("Failed to emit {OFFICE_FILE_CHANGED_EVENT}: {err}");
        }
    }
}

impl OfficeWatchState {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(WatchStateInner {
                data: Mutex::new(WatchData::default()),
            }),
        }
    }

    #[cfg(test)]
    fn with_sink(sink: Arc<dyn WatchSink>) -> Self {
        let state = Self::new();
        if let Ok(mut guard) = state.inner.data.lock() {
            guard.sink = Some(sink);
        }
        state
    }

    #[allow(dead_code)]
    fn ensure_sink_and_dispatcher(&self, app: &tauri::AppHandle) -> mpsc::UnboundedSender<Event> {
        let mut guard = self
            .inner
            .data
            .lock()
            .expect("OfficeWatchState mutex poisoned");
        if guard.sink.is_none() {
            guard.sink = Some(Arc::new(TauriWatchSink { app: app.clone() }));
        }
        self.ensure_dispatcher_locked(&mut guard)
    }

    fn ensure_dispatcher_locked(&self, guard: &mut WatchData) -> mpsc::UnboundedSender<Event> {
        if let Some(tx) = &guard.event_tx {
            if !tx.is_closed() {
                return tx.clone();
            }
        }
        let (tx, rx) = mpsc::unbounded_channel();
        guard.event_tx = Some(tx.clone());
        let inner = Arc::clone(&self.inner);
        spawn_watch_task(async move {
            run_event_loop(inner, rx).await;
        });
        tx
    }

    /// Replace the active watched document set with `[document_id]` (or clear
    /// all active watches when `None`). Preserves any in-flight self-write
    /// suppression if the same document is already watched.
    pub(crate) fn set_active_document(
        &self,
        document_id: Option<&str>,
        path: Option<(&Path, u64, u64)>,
        app: Option<&tauri::AppHandle>,
    ) -> Result<(), String> {
        let target_id = document_id.map(str::trim).filter(|id| !id.is_empty());

        let mut guard = self
            .inner
            .data
            .lock()
            .map_err(|_| "OfficeWatchState lock was poisoned".to_string())?;

        if let Some(app) = app {
            if guard.sink.is_none() {
                guard.sink = Some(Arc::new(TauriWatchSink { app: app.clone() }));
            }
        }

        // Remove all watched docs that are not the new target.
        let to_remove: Vec<String> = guard
            .watched
            .keys()
            .filter(|id| Some(id.as_str()) != target_id)
            .cloned()
            .collect();
        for id in to_remove {
            remove_watched_locked(&mut guard, &id);
        }

        let Some(doc_id) = target_id else {
            return Ok(());
        };
        let Some((raw_path, db_size, db_modified)) = path else {
            remove_watched_locked(&mut guard, doc_id);
            return Ok(());
        };

        let tx = self.ensure_dispatcher_locked(&mut guard);
        watch_document_locked(&mut guard, &tx, doc_id, raw_path, db_size, db_modified)
    }

    pub(crate) fn unwatch(&self, document_id: &str) {
        let doc_id = document_id.trim();
        if doc_id.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.data.lock() {
            remove_watched_locked(&mut guard, doc_id);
        }
    }

    pub(crate) fn suppress_document(&self, document_id: &str, duration: Duration) {
        let doc_id = document_id.trim();
        if let Ok(mut guard) = self.inner.data.lock() {
            if let Some(entry) = guard.watched.get_mut(doc_id) {
                entry.suppress_until = Some(Instant::now() + duration);
            }
        }
    }

    pub(crate) fn clear_suppression(&self, document_id: &str) {
        let doc_id = document_id.trim();
        if let Ok(mut guard) = self.inner.data.lock() {
            if let Some(entry) = guard.watched.get_mut(doc_id) {
                entry.suppress_until = None;
            }
        }
    }

    pub(crate) fn update_baseline(
        &self,
        document_id: &str,
        file_size: u64,
        modified: u64,
        suppress_duration: Option<Duration>,
    ) {
        let doc_id = document_id.trim();
        if let Ok(mut guard) = self.inner.data.lock() {
            if let Some(entry) = guard.watched.get_mut(doc_id) {
                entry.baseline_size = file_size;
                entry.baseline_modified = modified;
                entry.suppress_until = suppress_duration.map(|d| Instant::now() + d);
            }
        }
    }

    pub(crate) fn find_doc_id_by_path(&self, path: &Path) -> Option<String> {
        let norm = normalize_path_for_compare(path);
        let guard = self.inner.data.lock().ok()?;
        guard
            .watched
            .values()
            .find(|entry| entry.normalized_path == norm)
            .map(|entry| entry.document_id.clone())
    }

    #[cfg(test)]
    fn dir_refcount(&self, dir: &Path) -> usize {
        let key = normalize_path_for_compare(dir);
        self.inner
            .data
            .lock()
            .ok()
            .and_then(|guard| guard.dir_watchers.get(&key).map(|d| d.refcount))
            .unwrap_or(0)
    }

    #[cfg(test)]
    fn watched_count(&self) -> usize {
        self.inner
            .data
            .lock()
            .map(|guard| guard.watched.len())
            .unwrap_or(0)
    }

    #[cfg(test)]
    fn watch_document_for_test(
        &self,
        document_id: &str,
        path: &Path,
        baseline_size: u64,
        baseline_modified: u64,
    ) -> Result<(), String> {
        let mut guard = self
            .inner
            .data
            .lock()
            .map_err(|_| "OfficeWatchState lock was poisoned".to_string())?;
        let tx = self.ensure_dispatcher_locked(&mut guard);
        watch_document_locked(&mut guard, &tx, document_id, path, baseline_size, baseline_modified)
    }
}

/// Suppress watch notifications for `document_id` during an internal Lumenfolio
/// write. Safe no-op when `OfficeWatchState` is not managed.
pub(crate) fn suppress_document_watch(app: &tauri::AppHandle, document_id: &str) {
    if let Some(watch) = app.try_state::<OfficeWatchState>() {
        watch.suppress_document(document_id, SELF_WRITE_SUPPRESS_DURATION);
    }
}

/// Clear an armed self-write suppression if an internal write aborted before
/// replacing the target file.
pub(crate) fn clear_document_watch_suppression(app: &tauri::AppHandle, document_id: &str) {
    if let Some(watch) = app.try_state::<OfficeWatchState>() {
        watch.clear_suppression(document_id);
    }
}

/// Update watched baseline and clear the temporary pre-write suppression after
/// an internal atomic write completes so subsequent rapid external edits are still
/// detected while delayed FSEvents for this write match the updated baseline.
pub(crate) fn record_internal_write(
    app: &tauri::AppHandle,
    document_id: &str,
    file_size: u64,
    modified: u64,
) {
    if let Some(watch) = app.try_state::<OfficeWatchState>() {
        watch.update_baseline(document_id, file_size, modified, None);
    }
}

pub(crate) fn find_watched_document_id_by_path(
    app: &tauri::AppHandle,
    path: &Path,
) -> Option<String> {
    app.try_state::<OfficeWatchState>()
        .and_then(|watch| watch.find_doc_id_by_path(path))
}

/// Unwatch helper intended for `delete_document` in `lib.rs`.
#[allow(dead_code)]
pub(crate) fn unwatch_document_by_id(app: &tauri::AppHandle, document_id: &str) {
    if let Some(watch) = app.try_state::<OfficeWatchState>() {
        watch.unwatch(document_id);
    }
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn set_watched_document(
    document_id: Option<String>,
    app: tauri::AppHandle,
    database: State<'_, AppDatabase>,
    watch: State<'_, OfficeWatchState>,
) -> Result<(), String> {
    let _ = watch.ensure_sink_and_dispatcher(&app);
    let trimmed = document_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);

    let Some(doc_id) = trimmed else {
        return watch.set_active_document(None, None, Some(&app));
    };

    let row: Option<(String, String, u64, u64)> = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        conn.query_row(
            "SELECT path, content_type, file_size, modified FROM documents WHERE id = ?1 LIMIT 1",
            params![doc_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(|err| format!("Failed to look up watched document: {err}"))?
    };

    let Some((path_str, content_type, db_size, db_modified)) = row else {
        return watch.set_active_document(None, None, Some(&app));
    };

    if is_virtual_path(&path_str) || !is_watchable_content_type(&content_type) {
        return watch.set_active_document(None, None, Some(&app));
    }

    let path = PathBuf::from(path_str);
    let (baseline_size, baseline_modified) = match fs::metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => {
            let disk_size = meta.len();
            let disk_modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            if disk_size != db_size || disk_modified != db_modified {
                if let Ok(conn) = database.conn.lock() {
                    let _ = conn.execute(
                        "UPDATE documents
                         SET file_size = ?2, modified = ?3, updated_at = unixepoch(), index_status = 'stale'
                         WHERE id = ?1",
                        params![doc_id, disk_size, disk_modified],
                    );
                }
                let _ = crate::document_index::enqueue_document_reindex(doc_id.clone(), app.clone());
            }
            (disk_size, disk_modified)
        }
        _ => (db_size, db_modified),
    };
    watch.set_active_document(
        Some(&doc_id),
        Some((&path, baseline_size, baseline_modified)),
        Some(&app),
    )
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn unwatch_open_document(
    document_id: String,
    watch: State<'_, OfficeWatchState>,
) -> Result<(), String> {
    watch.unwatch(&document_id);
    Ok(())
}

#[allow(dead_code)]
fn is_virtual_path(path: &str) -> bool {
    ["note:", "markdown:", "text:", "web:"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

#[allow(dead_code)]
fn is_watchable_content_type(content_type: &str) -> bool {
    matches!(content_type, "pdf" | "docx" | "xlsx" | "pptx")
}

fn watch_document_locked(
    guard: &mut WatchData,
    tx: &mpsc::UnboundedSender<Event>,
    document_id: &str,
    raw_path: &Path,
    baseline_size: u64,
    baseline_modified: u64,
) -> Result<(), String> {
    let parent_dir = raw_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("Watched file has no parent directory: {}", raw_path.display()))?
        .to_path_buf();

    let norm_path = normalize_path_for_compare(raw_path);
    let norm_dir = normalize_path_for_compare(&parent_dir);

    if let Some(existing) = guard.watched.get_mut(document_id) {
        if existing.normalized_path == norm_path && existing.normalized_dir == norm_dir {
            // Preserve existing suppress_until / debounce state; refresh baseline only
            // if it wasn't suppressed.
            if existing
                .suppress_until
                .is_none_or(|until| Instant::now() > until)
            {
                existing.baseline_size = baseline_size;
                existing.baseline_modified = baseline_modified;
            }
            return Ok(());
        }
        remove_watched_locked(guard, document_id);
    }

    if let Some(dir_entry) = guard.dir_watchers.get_mut(&norm_dir) {
        dir_entry.refcount += 1;
    } else {
        let tx_clone = tx.clone();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<Event>| match res {
                Ok(event) => {
                    let _ = tx_clone.send(event);
                }
                Err(err) => {
                    log::debug!("File watcher error: {err}");
                }
            })
            .map_err(|err| format!("Failed to create file watcher: {err}"))?;

        watcher
            .watch(&parent_dir, RecursiveMode::NonRecursive)
            .map_err(|err| {
                format!(
                    "Failed to watch parent directory {}: {err}",
                    parent_dir.display()
                )
            })?;

        guard.dir_watchers.insert(
            norm_dir.clone(),
            DirWatchEntry {
                refcount: 1,
                _watcher: watcher,
            },
        );
    }

    guard.watched.insert(
        document_id.to_string(),
        WatchedDocEntry {
            document_id: document_id.to_string(),
            raw_path: raw_path.to_path_buf(),
            normalized_path: norm_path,
            normalized_dir: norm_dir,
            baseline_size,
            baseline_modified,
            suppress_until: None,
            debounce_gen: 0,
        },
    );

    Ok(())
}

fn remove_watched_locked(guard: &mut WatchData, document_id: &str) {
    let Some(removed) = guard.watched.remove(document_id) else {
        return;
    };
    let should_drop_dir = match guard.dir_watchers.get_mut(&removed.normalized_dir) {
        Some(dir_entry) => {
            dir_entry.refcount = dir_entry.refcount.saturating_sub(1);
            dir_entry.refcount == 0
        }
        None => false,
    };
    if should_drop_dir {
        guard.dir_watchers.remove(&removed.normalized_dir);
    }
}

async fn run_event_loop(inner: Arc<WatchStateInner>, mut rx: mpsc::UnboundedReceiver<Event>) {
    while let Some(event) = rx.recv().await {
        if matches!(event.kind, EventKind::Access(_)) {
            continue;
        }
        // Pre-filter candidate paths by watched filename without holding the mutex
        // across blocking `fs::canonicalize()` calls.
        let watched_names: HashSet<String> = {
            let Ok(guard) = inner.data.lock() else {
                continue;
            };
            guard
                .watched
                .values()
                .filter_map(|entry| {
                    entry
                        .raw_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.to_ascii_lowercase())
                })
                .collect()
        };
        if watched_names.is_empty() {
            continue;
        }
        let candidate_norms: Vec<String> = event
            .paths
            .iter()
            .filter(|path| !is_ignored_watch_path(path))
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| watched_names.contains(&n.to_ascii_lowercase()))
            })
            .map(|path| normalize_path_for_compare(path))
            .collect();
        if candidate_norms.is_empty() {
            continue;
        }

        let matched_docs: Vec<(String, u64)> = {
            let Ok(mut guard) = inner.data.lock() else {
                continue;
            };
            let mut hits = Vec::new();
            for norm in &candidate_norms {
                for entry in guard.watched.values_mut() {
                    if &entry.normalized_path == norm {
                        entry.debounce_gen = entry.debounce_gen.wrapping_add(1);
                        hits.push((entry.document_id.clone(), entry.debounce_gen));
                    }
                }
            }
            hits
        };

        for (doc_id, gen) in matched_docs {
            let inner_clone = Arc::clone(&inner);
            spawn_watch_task(async move {
                handle_debounced_change(inner_clone, doc_id, gen).await;
            });
        }
    }
}

async fn handle_debounced_change(inner: Arc<WatchStateInner>, document_id: String, gen: u64) {
    tokio::time::sleep(Duration::from_millis(WATCH_DEBOUNCE_MS)).await;

    let raw_path = {
        let Ok(guard) = inner.data.lock() else {
            return;
        };
        let Some(entry) = guard.watched.get(&document_id) else {
            return;
        };
        if entry.debounce_gen != gen {
            return;
        }
        entry.raw_path.clone()
    };

    let probe = probe_file_with_retries(&raw_path).await;

    let event_to_emit = {
        let Ok(mut guard) = inner.data.lock() else {
            return;
        };
        let sink = guard.sink.clone();
        let Some(entry) = guard.watched.get_mut(&document_id) else {
            return;
        };
        if entry.debounce_gen != gen {
            return;
        }

        let suppressed = entry
            .suppress_until
            .is_some_and(|until| Instant::now() <= until);

        match probe {
            FileProbeResult::Present { size, modified } => {
                if suppressed {
                    entry.baseline_size = size;
                    entry.baseline_modified = modified;
                    None
                } else if entry.baseline_size == size && entry.baseline_modified == modified {
                    None
                } else {
                    entry.baseline_size = size;
                    entry.baseline_modified = modified;
                    sink.map(|s| {
                        (
                            s,
                            OfficeFileChangedEvent {
                                document_id: document_id.clone(),
                                kind: "modified".to_string(),
                                modified,
                                file_size: size,
                            },
                        )
                    })
                }
            }
            FileProbeResult::Missing => {
                if suppressed {
                    None
                } else if entry.baseline_size == 0 && entry.baseline_modified == 0 {
                    None
                } else {
                    entry.baseline_size = 0;
                    entry.baseline_modified = 0;
                    sink.map(|s| {
                        (
                            s,
                            OfficeFileChangedEvent {
                                document_id: document_id.clone(),
                                kind: "missing".to_string(),
                                modified: 0,
                                file_size: 0,
                            },
                        )
                    })
                }
            }
            FileProbeResult::SkipZeroOrError => None,
        }
    };

    if let Some((sink, event)) = event_to_emit {
        sink.on_file_changed(event);
    }
}

enum FileProbeResult {
    Present { size: u64, modified: u64 },
    Missing,
    SkipZeroOrError,
}

async fn probe_file_with_retries(path: &Path) -> FileProbeResult {
    for attempt in 0..=RENAME_GAP_RETRY_COUNT {
        match fs::metadata(path) {
            Ok(meta) => {
                if meta.is_file() {
                    let size = meta.len();
                    if size > 0 {
                        let modified = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map_or(0, |d| d.as_secs());
                        return FileProbeResult::Present { size, modified };
                    }
                }
                if attempt == RENAME_GAP_RETRY_COUNT {
                    return FileProbeResult::SkipZeroOrError;
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                if attempt == RENAME_GAP_RETRY_COUNT {
                    return FileProbeResult::Missing;
                }
            }
            Err(_) => {
                if attempt == RENAME_GAP_RETRY_COUNT {
                    return FileProbeResult::SkipZeroOrError;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(RENAME_GAP_RETRY_MS)).await;
    }
    FileProbeResult::SkipZeroOrError
}

fn spawn_watch_task<F>(fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        tauri::async_runtime::spawn(fut);
    }
}

/// Filter Office/OS temp & lock files so opening/saving in Excel/Word/LibreOffice
/// never triggers spurious change events.
pub(crate) fn is_ignored_watch_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    is_ignored_watch_filename(name)
}

pub(crate) fn is_ignored_watch_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".ds_store"
        || lower.starts_with("~$")
        || lower.starts_with(".~lock.")
        || lower.starts_with(".lumenfolio-tmp-")
        || lower.ends_with(".tmp")
        || lower.ends_with(".part")
}

/// Normalize a filesystem path for cross-platform event comparison:
/// - Canonicalizes existing paths (resolving macOS `/var` -> `/private/var` etc.)
///   or canonicalizes parent + file_name if the target is mid-rename.
/// - Strips Windows `\\?\` / `\\?\UNC\` verbatim prefixes.
/// - Normalizes lexical `.` / `..` components.
/// - Lowercases on Windows and macOS (case-insensitive filesystems by default).
pub(crate) fn normalize_path_for_compare(path: &Path) -> String {
    let resolved = resolve_existing_or_parent(path);
    let raw = resolved.to_string_lossy();
    normalize_path_str_for_compare(&raw, cfg!(any(target_os = "windows", target_os = "macos")))
}

fn resolve_existing_or_parent(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(canon_parent) = parent.canonicalize() {
            return canon_parent.join(name);
        }
    }
    clean_lexical_path(path)
}

fn clean_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(crate) fn normalize_path_str_for_compare(raw: &str, fold_case: bool) -> String {
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(win) = raw.strip_prefix(r"\\?\") {
        win.to_string()
    } else {
        raw.to_string()
    };
    let is_windows_shape = cfg!(target_os = "windows")
        || stripped.starts_with(r"\\")
        || (stripped.as_bytes().get(1) == Some(&b':')
            && stripped.as_bytes().first().is_some_and(u8::is_ascii_alphabetic));
    let normalized = if is_windows_shape || (stripped.contains('\\') && !stripped.contains('/')) {
        stripped.replace('\\', "/")
    } else {
        stripped
    };
    if fold_case {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct RecordingSink {
        events: StdMutex<Vec<OfficeFileChangedEvent>>,
    }

    impl WatchSink for RecordingSink {
        fn on_file_changed(&self, event: OfficeFileChangedEvent) {
            self.events.lock().unwrap().push(event);
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lumenfolio-watch-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn filters_lock_and_temp_filenames() {
        assert!(is_ignored_watch_filename("~$Report.docx"));
        assert!(is_ignored_watch_filename("~$Budget.xlsx"));
        assert!(is_ignored_watch_filename("save123.TMP"));
        assert!(is_ignored_watch_filename("download.part"));
        assert!(is_ignored_watch_filename(".~lock.Budget.xlsx#"));
        assert!(is_ignored_watch_filename(".lumenfolio-tmp-abc.xlsx"));
        assert!(is_ignored_watch_filename(".DS_Store"));

        assert!(!is_ignored_watch_filename("Budget.xlsx"));
        assert!(!is_ignored_watch_filename("report_final.docx"));
        assert!(!is_ignored_watch_filename("slides.pptx"));
    }

    #[test]
    fn normalizes_windows_verbatim_prefix_and_case() {
        let a = normalize_path_str_for_compare(r"\\?\C:\Users\Alice\Doc.XLSX", true);
        let b = normalize_path_str_for_compare(r"C:\users\alice\doc.xlsx", true);
        assert_eq!(a, b);
        assert_eq!(a, "c:/users/alice/doc.xlsx");

        let unc = normalize_path_str_for_compare(r"\\?\UNC\server\share\File.docx", true);
        assert_eq!(unc, "//server/share/file.docx");

        let mixed = normalize_path_str_for_compare(r"C:\Users/Alice\Doc.XLSX", true);
        assert_eq!(mixed, "c:/users/alice/doc.xlsx");
    }

    #[tokio::test]
    async fn ref_counted_dir_watchers_and_active_doc_replacement() {
        let dir = temp_dir("refcount");
        let file_a = dir.join("a.xlsx");
        let file_b = dir.join("b.xlsx");
        fs::write(&file_a, b"alpha").unwrap();
        fs::write(&file_b, b"beta").unwrap();

        let state = OfficeWatchState::new();
        state
            .watch_document_for_test("doc-a", &file_a, 5, 100)
            .unwrap();
        assert_eq!(state.watched_count(), 1);
        assert_eq!(state.dir_refcount(&dir), 1);

        // Watching a second doc in the same dir shares the dir watcher (refcount = 2).
        state
            .watch_document_for_test("doc-b", &file_b, 4, 100)
            .unwrap();
        assert_eq!(state.watched_count(), 2);
        assert_eq!(state.dir_refcount(&dir), 2);

        // Unwatching doc-a leaves doc-b watching the dir.
        state.unwatch("doc-a");
        assert_eq!(state.watched_count(), 1);
        assert_eq!(state.dir_refcount(&dir), 1);

        // set_active_document(None) clears remaining watch and drops dir watcher.
        state.set_active_document(None, None, None).unwrap();
        assert_eq!(state.watched_count(), 0);
        assert_eq!(state.dir_refcount(&dir), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn self_write_suppression_blocks_emit_but_updates_baseline() {
        let dir = temp_dir("suppress");
        let file = dir.join("sheet.xlsx");
        fs::write(&file, b"initial").unwrap();
        let meta0 = fs::metadata(&file).unwrap();
        let m0 = meta0
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let sink = Arc::new(RecordingSink::default());
        let state = OfficeWatchState::with_sink(sink.clone());
        state
            .watch_document_for_test("doc-1", &file, meta0.len(), m0)
            .unwrap();
        state.suppress_document("doc-1", Duration::from_secs(3));

        let tmp = dir.join(".lumenfolio-tmp-1.xlsx");
        fs::write(&tmp, b"updated-content-longer").unwrap();
        fs::rename(&tmp, &file).unwrap();

        // Trigger debounce handler directly to remain deterministic across OS FSEvents timing.
        {
            let mut guard = state.inner.data.lock().unwrap();
            guard.watched.get_mut("doc-1").unwrap().debounce_gen = 1;
        }
        handle_debounced_change(Arc::clone(&state.inner), "doc-1".to_string(), 1).await;

        assert!(
            sink.events.lock().unwrap().is_empty(),
            "suppressed internal write must not emit change event"
        );
        let guard = state.inner.data.lock().unwrap();
        let entry = guard.watched.get("doc-1").unwrap();
        assert_eq!(entry.baseline_size, b"updated-content-longer".len() as u64);
        drop(guard);

        // After update_baseline(..., None), rapid external modifications must NOT be swallowed.
        state.update_baseline(
            "doc-1",
            b"updated-content-longer".len() as u64,
            meta0.modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs(),
            None,
        );
        fs::write(&file, b"external-change-right-after-save").unwrap();
        {
            let mut guard = state.inner.data.lock().unwrap();
            guard.watched.get_mut("doc-1").unwrap().debounce_gen = 2;
        }
        handle_debounced_change(Arc::clone(&state.inner), "doc-1".to_string(), 2).await;
        assert_eq!(sink.events.lock().unwrap().len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn external_atomic_write_emits_event_and_skips_zero_byte() {
        let dir = temp_dir("external");
        let file = dir.join("report.docx");
        fs::write(&file, b"v1").unwrap();

        let sink = Arc::new(RecordingSink::default());
        let state = OfficeWatchState::with_sink(sink.clone());
        state
            .watch_document_for_test("doc-2", &file, 2, 0)
            .unwrap();

        // First: simulate a 0-byte transient file -> must be skipped after retries.
        fs::write(&file, b"").unwrap();
        {
            let mut guard = state.inner.data.lock().unwrap();
            guard.watched.get_mut("doc-2").unwrap().debounce_gen = 1;
        }
        handle_debounced_change(Arc::clone(&state.inner), "doc-2".to_string(), 1).await;
        assert!(sink.events.lock().unwrap().is_empty());

        // Second: external atomic rename write with real content -> must emit modified.
        let ext_tmp = dir.join("~$word.tmp");
        fs::write(&ext_tmp, b"external-v2-bytes").unwrap();
        fs::rename(&ext_tmp, &file).unwrap();
        {
            let mut guard = state.inner.data.lock().unwrap();
            guard.watched.get_mut("doc-2").unwrap().debounce_gen = 2;
        }
        handle_debounced_change(Arc::clone(&state.inner), "doc-2".to_string(), 2).await;

        let events = sink.events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].document_id, "doc-2");
        assert_eq!(events[0].kind, "modified");
        assert_eq!(events[0].file_size, b"external-v2-bytes".len() as u64);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn event_loop_debounces_atomic_rename_and_ignores_locks() {
        let dir = temp_dir("notify-live").canonicalize().unwrap();
        let file = dir.join("live.xlsx");
        fs::write(&file, b"v1").unwrap();

        let sink = Arc::new(RecordingSink::default());
        let state = OfficeWatchState::with_sink(sink.clone());
        state
            .watch_document_for_test("doc-live", &file, 2, 0)
            .unwrap();

        let tx = state
            .inner
            .data
            .lock()
            .unwrap()
            .event_tx
            .clone()
            .expect("dispatcher active");

        // Lock files and pure Access events must be ignored completely.
        let lock_file = dir.join("~$live.xlsx");
        tx.send(
            Event::new(notify::event::EventKind::Create(
                notify::event::CreateKind::File,
            ))
            .add_path(lock_file),
        )
        .unwrap();
        tx.send(
            Event::new(notify::event::EventKind::Access(
                notify::event::AccessKind::Read,
            ))
            .add_path(file.clone()),
        )
        .unwrap();

        // Simulate rapid burst of atomic-save rename events; 700ms trailing debounce
        // must coalesce them into a single emission after the file is replaced.
        let tmp = dir.join("save.tmp");
        fs::write(&tmp, b"v2-from-excel").unwrap();
        fs::rename(&tmp, &file).unwrap();

        tx.send(
            Event::new(notify::event::EventKind::Modify(
                notify::event::ModifyKind::Name(notify::event::RenameMode::To),
            ))
            .add_path(file.clone()),
        )
        .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.send(
            Event::new(notify::event::EventKind::Modify(
                notify::event::ModifyKind::Data(notify::event::DataChange::Content),
            ))
            .add_path(file.clone()),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_millis(2000);
        while Instant::now() < deadline {
            if !sink.events.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Wait an extra 850ms to verify the earlier superseded event did not fire twice.
        tokio::time::sleep(Duration::from_millis(850)).await;

        let events = sink.events.lock().unwrap();
        assert_eq!(events.len(), 1, "debounced burst should emit exactly once");
        assert_eq!(events[0].document_id, "doc-live");
        assert_eq!(events[0].kind, "modified");
        assert_eq!(events[0].file_size, b"v2-from-excel".len() as u64);
        drop(events);

        // Removing the file should emit `missing` after rename-gap retries.
        fs::remove_file(&file).unwrap();
        tx.send(
            Event::new(notify::event::EventKind::Remove(
                notify::event::RemoveKind::File,
            ))
            .add_path(file.clone()),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_millis(2000);
        while Instant::now() < deadline {
            if sink.events.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let events = sink.events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].kind, "missing");
        assert_eq!(events[1].file_size, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}
