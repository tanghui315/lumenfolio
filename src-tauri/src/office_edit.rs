//! Native Office file operations & controlled editing (M1-1, M2-2, M3-2).
//!
//! Covers:
//! - M1-1: `open_document_in_default_app` with strict SQLite path lookup,
//!   virtual-scheme rejection, extension allowlist, and shell-free OS launch.
//! - M2-2: `.xlsx` paged window reading (`read_xlsx_sheet_window`), patch
//!   validation & preview (`preview_xlsx_patches`), lossless write-back via
//!   `umya-spreadsheet` with `fullCalcOnLoad="1"` & stale `calcChain.xml`
//!   cleanup, optimistic `expectedModified` concurrency checks, 5-slot undo
//!   backup ring (`list_office_backups` / `restore_office_backup` /
//!   `purge_office_backups`), atomic same-directory rename, and self-write
//!   watch suppression + reindex.
//! - M3-2: `.docx` `<w:p>` nesting-depth-aware extraction
//!   (`extract_docx_paragraphs_for_edit`), Strict Fail-Closed editability
//!   predicate, typography-tolerant unique matching via `crate::runtime::note_edit`,
//!   and streaming ZIP entry preservation (`validate_docx_patches` /
//!   `apply_docx_patches`).

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use quick_xml::{
    events::{BytesStart, Event},
    reader::Reader,
    XmlVersion,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::{Manager, State};
use umya_spreadsheet::{CellErrorType, HorizontalAlignmentValues, Workbook};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

use crate::{AppDatabase, PdfRegistry};

const MAX_UNDO_BACKUPS: usize = 5;
const MAX_XLSX_COL: u32 = 16_384; // XFD
const MAX_XLSX_ROW: u32 = 1_048_576;
const MAX_INSERT_ROWS: u32 = 10_000;
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static BACKUP_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// M1-1: Safe open in system default app
// ---------------------------------------------------------------------------

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn open_document_in_default_app(
    document_id: String,
    database: State<'_, AppDatabase>,
) -> Result<(), String> {
    let target = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        resolve_openable_document_path(&conn, &document_id)?
    };
    let mut cmd = build_default_app_command(&target)?;
    cmd.spawn()
        .map_err(|err| format!("Failed to open document in default app: {err}"))?;
    Ok(())
}

pub(crate) fn resolve_openable_document_path(
    conn: &Connection,
    document_id: &str,
) -> Result<PathBuf, String> {
    let doc_id = document_id.trim();
    if doc_id.is_empty() {
        return Err("No document selected".to_string());
    }
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT path, content_type FROM documents WHERE id = ?1 LIMIT 1",
            params![doc_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|err| format!("Failed to look up document: {err}"))?;
    let Some((raw_path, content_type)) = row else {
        return Err("Document no longer exists".to_string());
    };
    if is_virtual_scheme(&raw_path) {
        return Err("Authored notes and web clips cannot be opened as Office/PDF files.".to_string());
    }
    if !matches!(content_type.as_str(), "pdf" | "docx" | "xlsx" | "pptx") {
        return Err(format!(
            "Unsupported document type '{content_type}' for external app launch."
        ));
    }
    let target = PathBuf::from(&raw_path);
    let ext = target
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "pdf" | "docx" | "xlsx" | "pptx") {
        return Err(format!(
            "Unsupported file extension '.{ext}'; expected pdf, docx, xlsx, or pptx."
        ));
    }
    if !target.is_file() {
        return Err(format!("Document file not found on disk: {}", target.display()));
    }
    Ok(target)
}

fn is_virtual_scheme(path: &str) -> bool {
    ["note:", "markdown:", "text:", "web:"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

fn build_default_app_command(target: &Path) -> Result<Command, String> {
    build_default_app_command_for_os(target, std::env::consts::OS)
}

fn build_default_app_command_for_os(target: &Path, os: &str) -> Result<Command, String> {
    match os {
        "macos" => {
            let mut cmd = Command::new("open");
            cmd.arg(target);
            Ok(cmd)
        }
        // Windows: NEVER use `cmd /C start ""` (shell metacharacters like &, |, ^, %, (, )
        // break or inject commands). `explorer.exe <path>` launches directly via CreateProcess.
        "windows" => {
            let mut cmd = Command::new("explorer.exe");
            cmd.arg(target);
            Ok(cmd)
        }
        "linux" | "freebsd" | "openbsd" | "netbsd" => {
            let mut cmd = Command::new("xdg-open");
            cmd.arg(target);
            Ok(cmd)
        }
        other => Err(format!(
            "Opening documents in the system default app is not supported on '{other}'."
        )),
    }
}

// ---------------------------------------------------------------------------
// Shared document path + metadata + undo ring + atomic write helpers
// ---------------------------------------------------------------------------

fn resolve_office_doc_path_from_db(
    conn: &Connection,
    document_id: &str,
    expected_content_type: &str,
) -> Result<PathBuf, String> {
    let doc_id = document_id.trim();
    if doc_id.is_empty() {
        return Err("No document selected".to_string());
    }
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT path, content_type FROM documents WHERE id = ?1 LIMIT 1",
            params![doc_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|err| format!("Failed to look up document: {err}"))?;
    let Some((raw_path, content_type)) = row else {
        return Err("Document not found".to_string());
    };
    if is_virtual_scheme(&raw_path) || content_type != expected_content_type {
        return Err(format!(
            "Document '{doc_id}' is a '{content_type}' source, expected '{expected_content_type}'."
        ));
    }
    let path = PathBuf::from(raw_path);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != expected_content_type {
        return Err(format!(
            "Document path extension '.{ext}' does not match '{expected_content_type}'."
        ));
    }
    if !path.is_file() {
        return Err(format!("Document file not found on disk: {}", path.display()));
    }
    Ok(path)
}

fn resolve_xlsx_path_from_state(
    document_id: &str,
    registry: &State<'_, PdfRegistry>,
    database: &State<'_, AppDatabase>,
) -> Result<PathBuf, String> {
    let doc_id = document_id.trim();
    if doc_id.is_empty() {
        return Err("No document selected".to_string());
    }
    if let Ok(paths) = registry.paths.lock() {
        if let Some(path) = paths.get(doc_id) {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext != "xlsx" {
                return Err(format!("Document '{doc_id}' is not an xlsx spreadsheet."));
            }
            if !path.is_file() {
                return Err(format!("Spreadsheet file not found: {}", path.display()));
            }
            return Ok(path.clone());
        }
    }
    let conn = database
        .conn
        .lock()
        .map_err(|_| "SQLite lock was poisoned".to_string())?;
    resolve_office_doc_path_from_db(&conn, doc_id, "xlsx")
}

fn file_metadata_stats(path: &Path) -> Result<(u64, u64), String> {
    let meta = fs::metadata(path)
        .map_err(|err| format!("Failed to read file metadata {}: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("Path is not a file: {}", path.display()));
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Ok((modified, meta.len()))
}

fn sanitize_doc_id_component(document_id: &str) -> String {
    let cleaned: String = document_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

fn undo_dir_for_doc(app_data_dir: &Path, document_id: &str) -> PathBuf {
    app_data_dir
        .join("office_undo")
        .join(sanitize_doc_id_component(document_id))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OfficeBackupEntry {
    pub backup_id: String,
    pub document_id: String,
    pub created_at: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApplyOfficePatchesResult {
    pub document_id: String,
    pub modified: u64,
    pub file_size: u64,
    pub backup_id: String,
    pub backup_count: usize,
    pub applied_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RestoreOfficeBackupResult {
    pub document_id: String,
    pub backup_id: String,
    pub modified: u64,
    pub file_size: u64,
}

pub(crate) fn create_undo_backup_in_dir(
    app_data_dir: &Path,
    document_id: &str,
    source_path: &Path,
    ext: &str,
) -> Result<(String, usize), String> {
    let dir = undo_dir_for_doc(app_data_dir, document_id);
    fs::create_dir_all(&dir).map_err(|err| {
        format!(
            "Failed to create Office undo directory {}: {err}",
            dir.display()
        )
    })?;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed) % 1000;
    let backup_id = format!("{now_ms:013}-{seq:03}.{ext}");
    let dest = dir.join(&backup_id);
    fs::copy(source_path, &dest)
        .map_err(|err| format!("Failed to create Office undo backup: {err}"))?;

    let mut entries = list_undo_backups_in_dir(app_data_dir, document_id);
    while entries.len() > MAX_UNDO_BACKUPS {
        if let Some(oldest) = entries.pop() {
            let _ = fs::remove_file(dir.join(&oldest.backup_id));
        }
    }
    Ok((backup_id, entries.len()))
}

pub(crate) fn list_undo_backups_in_dir(
    app_data_dir: &Path,
    document_id: &str,
) -> Vec<OfficeBackupEntry> {
    let dir = undo_dir_for_doc(app_data_dir, document_id);
    let Ok(read_dir) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let created_at = name
            .split('-')
            .next()
            .and_then(|ms| ms.parse::<u64>().ok())
            .map(|ms| ms / 1000)
            .unwrap_or_else(|| {
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs())
            });
        out.push(OfficeBackupEntry {
            backup_id: name.to_string(),
            document_id: document_id.to_string(),
            created_at,
            size: meta.len(),
        });
    }
    // Newest first by backup_id (lexicographically sortable zero-padded ms-seq).
    out.sort_by(|a, b| b.backup_id.cmp(&a.backup_id));
    out
}

pub(crate) fn purge_office_backups_in_dir(app_data_dir: &Path, document_id: &str) {
    let dir = undo_dir_for_doc(app_data_dir, document_id);
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Remove all undo snapshots for a deleted document. Intended for `delete_document` in `lib.rs`.
#[allow(dead_code)]
pub(crate) fn purge_office_backups(app: &tauri::AppHandle, document_id: &str) {
    if let Ok(app_data_dir) = app.path().app_data_dir() {
        purge_office_backups_in_dir(&app_data_dir, document_id);
    }
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn list_office_backups(
    document_id: String,
    app: tauri::AppHandle,
) -> Result<Vec<OfficeBackupEntry>, String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("Failed to resolve app data dir: {err}"))?;
    Ok(list_undo_backups_in_dir(&app_data_dir, document_id.trim()))
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn restore_office_backup(
    document_id: String,
    backup_id: Option<String>,
    app: tauri::AppHandle,
    database: State<'_, AppDatabase>,
) -> Result<RestoreOfficeBackupResult, String> {
    let doc_id = document_id.trim().to_string();
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("Failed to resolve app data dir: {err}"))?;

    let (target_path, content_type) = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT path, content_type FROM documents WHERE id = ?1 LIMIT 1",
                params![doc_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| format!("Failed to look up document: {err}"))?;
        let Some((p, ct)) = row else {
            return Err("Document not found".to_string());
        };
        if is_virtual_scheme(&p) || !matches!(ct.as_str(), "docx" | "xlsx" | "pptx") {
            return Err(format!("Backups are only supported for Office documents (found '{ct}')."));
        }
        (PathBuf::from(p), ct)
    };

    let chosen = resolve_backup_file_path(
        &app_data_dir,
        &doc_id,
        backup_id.as_deref(),
        &content_type,
    )?;
    let bytes = fs::read(&chosen.1)
        .map_err(|err| format!("Failed to read backup file {}: {err}", chosen.0))?;

    crate::file_watch::suppress_document_watch(&app, &doc_id);
    atomic_write_bytes(&target_path, &bytes, &content_type)?;
    let (modified, file_size) = file_metadata_stats(&target_path)?;
    crate::file_watch::record_internal_write(&app, &doc_id, file_size, modified);

    {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        update_doc_metadata_and_stale(&conn, &doc_id, file_size, modified)?;
    }
    let _ = crate::document_index::enqueue_document_reindex(doc_id.clone(), app.clone());

    Ok(RestoreOfficeBackupResult {
        document_id: doc_id,
        backup_id: chosen.0,
        modified,
        file_size,
    })
}

fn resolve_backup_file_path(
    app_data_dir: &Path,
    document_id: &str,
    backup_id: Option<&str>,
    expected_ext: &str,
) -> Result<(String, PathBuf), String> {
    let dir = undo_dir_for_doc(app_data_dir, document_id);
    let id = match backup_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => {
            if explicit.contains('/') || explicit.contains('\\') || explicit.contains("..") {
                return Err("Invalid backup id".to_string());
            }
            explicit.to_string()
        }
        None => {
            let entries = list_undo_backups_in_dir(app_data_dir, document_id);
            entries
                .into_iter()
                .next()
                .map(|e| e.backup_id)
                .ok_or_else(|| "No undo backup is available for this document.".to_string())?
        }
    };
    let path = dir.join(&id);
    if !path.is_file() {
        return Err(format!("Backup snapshot '{id}' no longer exists."));
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != expected_ext {
        return Err(format!(
            "Backup snapshot '{id}' extension does not match '.{expected_ext}'."
        ));
    }
    Ok((id, path))
}

/// Write `bytes` to a same-directory `.lumenfolio-tmp-<pid>-<seq>.<ext>` file
/// created exclusively, sync, and atomically rename onto `target_path`.
pub(crate) fn atomic_write_bytes(
    target_path: &Path,
    bytes: &[u8],
    ext: &str,
) -> Result<(), String> {
    let parent = target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("Target path has no parent directory: {}", target_path.display()))?;
    let tmp_path = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(
            ".lumenfolio-tmp-{}-{seq}.{ext}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(mut file) => {
                if let Err(err) = file.write_all(bytes).and_then(|_| file.sync_all()) {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err(format!(
                        "Failed to write temporary file {}: {err}",
                        candidate.display()
                    ));
                }
                break candidate;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "Failed to create temporary file in {}: {err}",
                    parent.display()
                ));
            }
        }
    };

    if let Err(err) = fs::rename(&tmp_path, target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format_atomic_replace_error(target_path, &err));
    }
    Ok(())
}

fn format_atomic_replace_error(target_path: &Path, err: &std::io::Error) -> String {
    let raw_os = err.raw_os_error();
    let is_locked = matches!(raw_os, Some(32) | Some(33) | Some(5) | Some(16) | Some(26))
        || err.kind() == std::io::ErrorKind::PermissionDenied;
    if is_locked {
        format!(
            "Cannot save '{}': the file is locked or open in another application (such as Excel or Word). Close or save there first, then try again. ({err})",
            target_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("document")
        )
    } else {
        format!(
            "Failed to replace {}: {err}",
            target_path.display()
        )
    }
}

fn update_doc_metadata_and_stale(
    conn: &Connection,
    document_id: &str,
    file_size: u64,
    modified: u64,
) -> Result<(), String> {
    conn.execute(
        "UPDATE documents
         SET file_size = ?2,
             modified = ?3,
             updated_at = unixepoch(),
             index_status = 'stale'
         WHERE id = ?1",
        params![document_id, file_size, modified],
    )
    .map_err(|err| format!("Failed to update document metadata: {err}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// M2-2: XLSX Paged Window Read + Patch Validation + Lossless Write-back
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SheetWindowPayload {
    pub document_id: String,
    pub sheet_names: Vec<String>,
    pub active_sheet: String,
    pub total_rows: u32,
    pub total_cols: u32,
    pub row_start: u32,
    pub row_count: u32,
    pub col_start: u32,
    pub col_count: u32,
    pub cells: Vec<SheetWindowCell>,
    pub merges: Vec<SheetMergeRange>,
    pub column_widths: Vec<SheetColumnWidth>,
    pub modified: u64,
    pub file_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SheetWindowCell {
    pub row: u32,
    pub col: u32,
    pub address: String,
    pub raw_value: String,
    pub formula: Option<String>,
    pub display_value: String,
    pub data_type: String,
    pub bold: bool,
    pub italic: bool,
    pub align: Option<String>,
    pub num_fmt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SheetMergeRange {
    pub start_row: u32,
    pub start_col: u32,
    pub end_row: u32,
    pub end_col: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SheetColumnWidth {
    pub col: u32,
    pub width: f64,
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn read_xlsx_sheet_window(
    document_id: String,
    sheet_name: Option<String>,
    row_start: usize,
    row_count: usize,
    col_start: usize,
    col_count: usize,
    registry: State<'_, PdfRegistry>,
    database: State<'_, AppDatabase>,
) -> Result<SheetWindowPayload, String> {
    let path = resolve_xlsx_path_from_state(&document_id, &registry, &database)?;
    read_xlsx_sheet_window_from_path(
        document_id.trim(),
        &path,
        sheet_name.as_deref(),
        row_start,
        row_count,
        col_start,
        col_count,
    )
}

pub(crate) fn read_xlsx_sheet_window_from_path(
    document_id: &str,
    path: &Path,
    sheet_name: Option<&str>,
    row_start: usize,
    row_count: usize,
    col_start: usize,
    col_count: usize,
) -> Result<SheetWindowPayload, String> {
    let (modified, file_size) = file_metadata_stats(path)?;
    let row_start_u32 = u32::try_from(row_start.max(1)).unwrap_or(MAX_XLSX_ROW).min(MAX_XLSX_ROW);
    let col_start_u32 = u32::try_from(col_start.max(1)).unwrap_or(MAX_XLSX_COL).min(MAX_XLSX_COL);
    let row_count_u32 = u32::try_from(row_count.clamp(1, 1000)).unwrap_or(200);
    let col_count_u32 = u32::try_from(col_count.clamp(1, 256)).unwrap_or(60);
    let row_end = row_start_u32
        .saturating_add(row_count_u32.saturating_sub(1))
        .min(MAX_XLSX_ROW);
    let col_end = col_start_u32
        .saturating_add(col_count_u32.saturating_sub(1))
        .min(MAX_XLSX_COL);

    let mut book = umya_spreadsheet::reader::xlsx::lazy_read(path)
        .map_err(|err| format!("Failed to read spreadsheet {}: {err}", path.display()))?;
    let sheet_names: Vec<String> = book
        .sheet_collection_no_check()
        .iter()
        .map(|s| s.name().to_string())
        .collect();
    if sheet_names.is_empty() {
        return Err("Workbook contains no worksheets".to_string());
    }

    let wanted = sheet_name.map(str::trim).filter(|s| !s.is_empty());
    let target_index = match wanted {
        Some(target) => sheet_names
            .iter()
            .position(|name| name == target)
            .or_else(|| {
                sheet_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(target))
            })
            .ok_or_else(|| {
                format!(
                    "No sheet named '{target}'. Available sheets: {}.",
                    sheet_names.join(", ")
                )
            })?,
        None => 0,
    };

    book.read_sheet(target_index);
    let worksheet = book
        .sheet(target_index)
        .map_err(|err| format!("Failed to access sheet: {err}"))?;
    let active_sheet = worksheet.name().to_string();

    let (mut total_cols, mut total_rows) = worksheet.highest_column_and_row();
    let mut merges = Vec::new();
    for range in worksheet.merge_cells() {
        let s_col = range.coordinate_start_col().map(|c| c.num()).unwrap_or(0);
        let s_row = range.coordinate_start_row().map(|r| r.num()).unwrap_or(0);
        let e_col = range
            .coordinate_end_col()
            .map(|c| c.num())
            .unwrap_or(s_col);
        let e_row = range
            .coordinate_end_row()
            .map(|r| r.num())
            .unwrap_or(s_row);
        if s_col == 0 || s_row == 0 {
            continue;
        }
        total_cols = total_cols.max(e_col);
        total_rows = total_rows.max(e_row);
        if e_row >= row_start_u32
            && s_row <= row_end
            && e_col >= col_start_u32
            && s_col <= col_end
        {
            merges.push(SheetMergeRange {
                start_row: s_row,
                start_col: s_col,
                end_row: e_row,
                end_col: e_col,
            });
        }
    }

    let mut cells = Vec::new();
    for cell in worksheet.collection_to_hashmap().values() {
        let col = cell.coordinate().col_num();
        let row = cell.coordinate().row_num();
        if row < row_start_u32 || row > row_end || col < col_start_u32 || col > col_end {
            continue;
        }
        let cv = cell.cell_value();
        let style = cell.style();
        let bold = style.font().is_some_and(|f| f.font_bold().val());
        let italic = style.font().is_some_and(|f| f.font_italic().val());
        let align = style
            .alignment()
            .and_then(|a| match a.horizontal() {
                HorizontalAlignmentValues::Left => Some("left".to_string()),
                HorizontalAlignmentValues::Center | HorizontalAlignmentValues::CenterContinuous => {
                    Some("center".to_string())
                }
                HorizontalAlignmentValues::Right => Some("right".to_string()),
                _ => None,
            });
        let num_fmt = style
            .number_format()
            .map(|nf| nf.format_code().to_string())
            .filter(|code| !code.is_empty() && code != "General");

        if cv.is_empty() && !bold && !italic && align.is_none() && num_fmt.is_none() {
            continue;
        }

        let formula = if cv.is_formula() {
            let body = cv.formula().trim();
            if body.is_empty() {
                None
            } else if body.starts_with('=') {
                Some(body.to_string())
            } else {
                Some(format!("={body}"))
            }
        } else {
            None
        };

        let raw_value = cv.value().to_string();
        let display_value = cell.formatted_value();
        let data_type = match cv.data_type() {
            "str" => "s".to_string(),
            other => other.to_string(),
        };

        cells.push(SheetWindowCell {
            row,
            col,
            address: format!("{}{}", column_index_to_letter(col), row),
            raw_value,
            formula,
            display_value,
            data_type,
            bold,
            italic,
            align,
            num_fmt,
        });
    }
    cells.sort_by_key(|c| (c.row, c.col));

    let mut column_widths: Vec<SheetColumnWidth> = worksheet
        .column_dimensions()
        .iter()
        .filter(|col| col.col_num() >= col_start_u32 && col.col_num() <= col_end)
        .map(|col| SheetColumnWidth {
            col: col.col_num(),
            width: col.width(),
        })
        .collect();
    column_widths.sort_by_key(|c| c.col);

    Ok(SheetWindowPayload {
        document_id: document_id.to_string(),
        sheet_names,
        active_sheet,
        total_rows,
        total_cols,
        row_start: row_start_u32,
        row_count: row_count_u32,
        col_start: col_start_u32,
        col_count: col_count_u32,
        cells,
        merges,
        column_widths,
        modified,
        file_size,
    })
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum SheetPatchOp {
    SetCell {
        sheet: String,
        cell: String,
        value: String,
        #[serde(default, alias = "cachedValue")]
        cached_value: Option<String>,
    },
    AddSheet {
        name: String,
    },
    RenameSheet {
        from: String,
        to: String,
    },
    InsertRows {
        sheet: String,
        #[serde(alias = "beforeRow")]
        before_row: u32,
        count: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResolvedSheetPatchOp {
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_row: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_value: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct XlsxPatchPreviewResult {
    pub expected_modified: u64,
    pub resolved_ops: Vec<ResolvedSheetPatchOp>,
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn preview_xlsx_patches(
    document_id: String,
    ops: Vec<SheetPatchOp>,
    database: State<'_, AppDatabase>,
) -> Result<XlsxPatchPreviewResult, String> {
    let path = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        resolve_office_doc_path_from_db(&conn, &document_id, "xlsx")?
    };
    preview_xlsx_patches_at_path(&path, &ops)
}

pub(crate) fn preview_xlsx_patches_at_path(
    path: &Path,
    ops: &[SheetPatchOp],
) -> Result<XlsxPatchPreviewResult, String> {
    if ops.is_empty() {
        return Err("Patch ops cannot be empty.".to_string());
    }
    let (modified, _) = file_metadata_stats(path)?;
    let mut book = umya_spreadsheet::reader::xlsx::read(path)
        .map_err(|err| format!("Failed to read spreadsheet {}: {err}", path.display()))?;
    let resolved_ops = apply_sheet_ops_to_workbook(&mut book, ops)?;
    Ok(XlsxPatchPreviewResult {
        expected_modified: modified,
        resolved_ops,
    })
}

/// JSON-value adapter entrypoint matching `runtime::rag::OfficeToolAdapter::preview_xlsx_patches`.
#[allow(dead_code)]
pub(crate) fn preview_xlsx_patches_from_json_at_path(
    path: &Path,
    raw_ops: &[serde_json::Value],
) -> Result<XlsxPatchPreviewResult, String> {
    if raw_ops.is_empty() {
        return Err("Patch ops cannot be empty.".to_string());
    }
    let mut ops = Vec::with_capacity(raw_ops.len());
    for (idx, val) in raw_ops.iter().enumerate() {
        let parsed: SheetPatchOp = serde_json::from_value(val.clone())
            .map_err(|err| format!("Invalid sheet patch op #{}: {err}", idx + 1))?;
        ops.push(parsed);
    }
    preview_xlsx_patches_at_path(path, &ops)
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn apply_xlsx_patches(
    document_id: String,
    ops: Vec<SheetPatchOp>,
    expected_modified: Option<u64>,
    app: tauri::AppHandle,
    database: State<'_, AppDatabase>,
) -> Result<ApplyOfficePatchesResult, String> {
    let doc_id = document_id.trim().to_string();
    let path = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        resolve_office_doc_path_from_db(&conn, &doc_id, "xlsx")?
    };
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("Failed to resolve app data dir: {err}"))?;

    crate::file_watch::suppress_document_watch(&app, &doc_id);
    let outcome = apply_xlsx_patches_to_file(&path, &app_data_dir, &doc_id, &ops, expected_modified)?;
    crate::file_watch::record_internal_write(&app, &doc_id, outcome.file_size, outcome.modified);

    {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        update_doc_metadata_and_stale(&conn, &doc_id, outcome.file_size, outcome.modified)?;
    }
    let _ = crate::document_index::enqueue_document_reindex(doc_id, app);
    Ok(outcome)
}

pub(crate) fn apply_xlsx_patches_to_file(
    path: &Path,
    app_data_dir: &Path,
    document_id: &str,
    ops: &[SheetPatchOp],
    expected_modified: Option<u64>,
) -> Result<ApplyOfficePatchesResult, String> {
    if ops.is_empty() {
        return Err("Patch ops cannot be empty.".to_string());
    }
    let (disk_modified, _) = file_metadata_stats(path)?;
    if let Some(expected) = expected_modified {
        if expected != disk_modified {
            return Err(format!(
                "Spreadsheet was modified externally on disk (expected modified={expected}, actual={disk_modified}). Reload from disk before saving."
            ));
        }
    }

    let mut book = umya_spreadsheet::reader::xlsx::read(path)
        .map_err(|err| format!("Failed to read spreadsheet {}: {err}", path.display()))?;
    let resolved = apply_sheet_ops_to_workbook(&mut book, ops)?;

    let mut raw_buf = Cursor::new(Vec::new());
    umya_spreadsheet::writer::xlsx::write_writer(&book, &mut raw_buf)
        .map_err(|err| format!("Failed to serialize workbook: {err}"))?;

    let finalized_bytes = finalize_xlsx_recalc_and_calc_chain(&raw_buf.into_inner())?;
    let (backup_id, backup_count) =
        create_undo_backup_in_dir(app_data_dir, document_id, path, "xlsx")?;
    atomic_write_bytes(path, &finalized_bytes, "xlsx")?;
    let (modified, file_size) = file_metadata_stats(path)?;

    Ok(ApplyOfficePatchesResult {
        document_id: document_id.to_string(),
        modified,
        file_size,
        backup_id,
        backup_count,
        applied_count: resolved.len(),
    })
}

fn apply_sheet_ops_to_workbook(
    book: &mut Workbook,
    ops: &[SheetPatchOp],
) -> Result<Vec<ResolvedSheetPatchOp>, String> {
    let mut resolved = Vec::with_capacity(ops.len());
    for (idx, op) in ops.iter().enumerate() {
        let step = idx + 1;
        match op {
            SheetPatchOp::SetCell {
                sheet,
                cell,
                value,
                cached_value,
            } => {
                let actual_sheet = resolve_sheet_name_in_book(book, sheet)
                    .map_err(|err| format!("Op {step}: {err}"))?;
                let (col, row, canonical_cell) =
                    parse_a1_cell(cell).map_err(|err| format!("Op {step}: {err}"))?;
                let worksheet = book
                    .sheet_by_name_mut(&actual_sheet)
                    .map_err(|err| format!("Op {step}: failed to access sheet: {err}"))?;

                let before_value = worksheet
                    .cell((col, row))
                    .map(|c| {
                        let cv = c.cell_value();
                        if cv.is_formula() {
                            format!("={}", cv.formula())
                        } else {
                            cv.value().to_string()
                        }
                    })
                    .unwrap_or_default();

                let after_value;
                let trimmed_formula = value.trim();
                if let Some(formula_rest) = trimmed_formula.strip_prefix('=') {
                    let body = formula_rest.trim();
                    if body.is_empty() {
                        return Err(format!("Op {step}: formula cannot be empty ('=')."));
                    }
                    let cv = worksheet.cell_value_mut((col, row));
                    cv.set_formula(body);
                    apply_cached_formula_value(cv, cached_value.as_deref());
                    after_value = format!("={body}");
                } else if value.is_empty() {
                    if worksheet.cell((col, row)).is_some() {
                        worksheet.cell_value_mut((col, row)).set_blank();
                    }
                    after_value = String::new();
                } else {
                    worksheet.cell_value_mut((col, row)).set_value(value.clone());
                    after_value = value.clone();
                }

                let summary = if after_value.is_empty() {
                    format!("Clear {actual_sheet}!{canonical_cell} (was '{before_value}')")
                } else {
                    format!("Set {actual_sheet}!{canonical_cell}: '{before_value}' -> '{after_value}'")
                };

                resolved.push(ResolvedSheetPatchOp {
                    op: "set_cell".to_string(),
                    sheet: Some(actual_sheet),
                    cell: Some(canonical_cell),
                    value: Some(after_value.clone()),
                    cached_value: cached_value.clone(),
                    name: None,
                    from: None,
                    to: None,
                    before_row: None,
                    count: None,
                    before_value: Some(before_value),
                    after_value: Some(after_value),
                    summary,
                });
            }
            SheetPatchOp::AddSheet { name } => {
                let valid_name =
                    validate_sheet_name(name).map_err(|err| format!("Op {step}: {err}"))?;
                if book
                    .sheet_collection_no_check()
                    .iter()
                    .any(|s| s.name().eq_ignore_ascii_case(&valid_name))
                {
                    return Err(format!(
                        "Op {step}: a sheet named '{valid_name}' already exists."
                    ));
                }
                book.new_sheet(&valid_name)
                    .map_err(|err| format!("Op {step}: failed to add sheet: {err}"))?;
                resolved.push(ResolvedSheetPatchOp {
                    op: "add_sheet".to_string(),
                    sheet: Some(valid_name.clone()),
                    cell: None,
                    value: None,
                    cached_value: None,
                    name: Some(valid_name.clone()),
                    from: None,
                    to: None,
                    before_row: None,
                    count: None,
                    before_value: None,
                    after_value: Some(valid_name.clone()),
                    summary: format!("Add sheet '{valid_name}'"),
                });
            }
            SheetPatchOp::RenameSheet { from, to } => {
                let actual_from = resolve_sheet_name_in_book(book, from)
                    .map_err(|err| format!("Op {step}: {err}"))?;
                let valid_to =
                    validate_sheet_name(to).map_err(|err| format!("Op {step}: {err}"))?;
                if actual_from == valid_to {
                    return Err(format!(
                        "Op {step}: new sheet name '{valid_to}' matches existing name."
                    ));
                }
                let target_idx = book
                    .sheet_collection_no_check()
                    .iter()
                    .position(|s| s.name() == actual_from)
                    .ok_or_else(|| format!("Op {step}: sheet '{actual_from}' not found."))?;
                if book
                    .sheet_collection_no_check()
                    .iter()
                    .enumerate()
                    .any(|(i, s)| i != target_idx && s.name().eq_ignore_ascii_case(&valid_to))
                {
                    return Err(format!(
                        "Op {step}: cannot rename to '{valid_to}' because another sheet uses that name."
                    ));
                }
                book.sheet_mut(target_idx)
                    .map_err(|err| format!("Op {step}: failed to access sheet: {err}"))?
                    .set_name(valid_to.clone());

                resolved.push(ResolvedSheetPatchOp {
                    op: "rename_sheet".to_string(),
                    sheet: Some(valid_to.clone()),
                    cell: None,
                    value: None,
                    cached_value: None,
                    name: None,
                    from: Some(actual_from.clone()),
                    to: Some(valid_to.clone()),
                    before_row: None,
                    count: None,
                    before_value: Some(actual_from.clone()),
                    after_value: Some(valid_to.clone()),
                    summary: format!("Rename sheet '{actual_from}' -> '{valid_to}'"),
                });
            }
            SheetPatchOp::InsertRows {
                sheet,
                before_row,
                count,
            } => {
                let actual_sheet = resolve_sheet_name_in_book(book, sheet)
                    .map_err(|err| format!("Op {step}: {err}"))?;
                if *before_row == 0 || *before_row > MAX_XLSX_ROW {
                    return Err(format!(
                        "Op {step}: before_row ({before_row}) must be in 1..={MAX_XLSX_ROW}."
                    ));
                }
                if *count == 0 || *count > MAX_INSERT_ROWS {
                    return Err(format!(
                        "Op {step}: row insert count ({count}) must be in 1..={MAX_INSERT_ROWS}."
                    ));
                }
                if before_row.saturating_add(*count) > MAX_XLSX_ROW + 1 {
                    return Err(format!(
                        "Op {step}: inserting {count} row(s) at row {before_row} exceeds Excel row limit {MAX_XLSX_ROW}."
                    ));
                }
                book.insert_new_row(&actual_sheet, *before_row, *count);

                resolved.push(ResolvedSheetPatchOp {
                    op: "insert_rows".to_string(),
                    sheet: Some(actual_sheet.clone()),
                    cell: None,
                    value: None,
                    cached_value: None,
                    name: None,
                    from: None,
                    to: None,
                    before_row: Some(*before_row),
                    count: Some(*count),
                    before_value: None,
                    after_value: None,
                    summary: format!("Insert {count} row(s) before row {before_row} in {actual_sheet}"),
                });
            }
        }
    }
    Ok(resolved)
}

fn apply_cached_formula_value(cv: &mut umya_spreadsheet::CellValue, cached: Option<&str>) {
    let Some(raw) = cached.map(str::trim).filter(|s| !s.is_empty()) else {
        cv.set_formula_result_blank();
        return;
    };
    let upper = raw.to_ascii_uppercase();
    if upper == "TRUE" {
        cv.set_formula_result_bool(true);
    } else if upper == "FALSE" {
        cv.set_formula_result_bool(false);
    } else if let Ok(err) = CellErrorType::from_str(&upper) {
        cv.set_formula_result_error(err);
    } else if let Ok(num) = raw.parse::<f64>() {
        if num.is_finite() {
            cv.set_formula_result_number(num);
        } else {
            cv.set_formula_result_error(CellErrorType::Num);
        }
    } else {
        cv.set_formula_result_string(raw);
    }
}

fn resolve_sheet_name_in_book(book: &Workbook, raw_sheet: &str) -> Result<String, String> {
    let wanted = raw_sheet.trim();
    if wanted.is_empty() {
        return Err("Sheet name cannot be empty.".to_string());
    }
    let names: Vec<&str> = book
        .sheet_collection_no_check()
        .iter()
        .map(|s| s.name())
        .collect();
    if let Some(exact) = names.iter().find(|&&n| n == wanted) {
        return Ok((*exact).to_string());
    }
    if let Some(ci) = names.iter().find(|&&n| n.eq_ignore_ascii_case(wanted)) {
        return Ok((*ci).to_string());
    }
    Err(format!(
        "Sheet '{wanted}' not found. Available sheets: {}.",
        names.join(", ")
    ))
}

/// Validate and normalize an Excel A1 coordinate (column A..=XFD / 1..=16384,
/// row 1..=1048576). Rejects ranges, `$`, whitespace, and invalid bounds.
pub(crate) fn parse_a1_cell(raw: &str) -> Result<(u32, u32, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Cell address cannot be empty.".to_string());
    }
    let mut split = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_ascii_alphabetic() {
            split = idx + 1;
        } else {
            break;
        }
    }
    if split == 0 || split > 3 || split == trimmed.len() {
        return Err(format!(
            "Invalid A1 cell address '{raw}'. Expected column letters followed by row number (e.g. 'B7')."
        ));
    }
    let (col_part, row_part) = trimmed.split_at(split);
    if !col_part.bytes().all(|b| b.is_ascii_alphabetic())
        || !row_part.bytes().all(|b| b.is_ascii_digit())
        || row_part.starts_with('0')
    {
        return Err(format!(
            "Invalid A1 cell address '{raw}'. Expected column letters followed by 1-based row number."
        ));
    }
    let mut col: u32 = 0;
    for b in col_part.bytes() {
        let upper = b.to_ascii_uppercase();
        col = col * 26 + u32::from(upper - b'A' + 1);
    }
    if col == 0 || col > MAX_XLSX_COL {
        return Err(format!(
            "Cell column '{col_part}' in '{raw}' exceeds Excel maximum column XFD ({MAX_XLSX_COL})."
        ));
    }
    let row: u32 = row_part
        .parse::<u32>()
        .map_err(|_| format!("Cell row in '{raw}' is out of range."))?;
    if row == 0 || row > MAX_XLSX_ROW {
        return Err(format!(
            "Cell row {row} in '{raw}' exceeds Excel maximum row {MAX_XLSX_ROW}."
        ));
    }
    Ok((col, row, format!("{}{}", col_part.to_ascii_uppercase(), row)))
}

pub(crate) fn validate_sheet_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Sheet name cannot be empty.".to_string());
    }
    if trimmed.encode_utf16().count() > 31 {
        return Err(format!(
            "Sheet name '{trimmed}' exceeds Excel's 31-character limit."
        ));
    }
    if trimmed.starts_with('\'') || trimmed.ends_with('\'') {
        return Err(format!(
            "Sheet name '{trimmed}' cannot begin or end with an apostrophe (')."
        ));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ':' | '\\' | '/' | '?' | '*' | '[' | ']'))
    {
        return Err(format!(
            "Sheet name '{trimmed}' contains forbidden Excel characters (: \\ / ? * [ ])."
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn column_index_to_letter(mut col_1based: u32) -> String {
    if col_1based == 0 {
        return String::new();
    }
    let mut out = String::new();
    while col_1based > 0 {
        let rem = ((col_1based - 1) % 26) as u8;
        out.insert(0, (b'A' + rem) as char);
        col_1based = (col_1based - 1) / 26;
    }
    out
}

/// Rewrite `umya-spreadsheet`'s serialized `.xlsx` ZIP bytes to:
/// 1) Inject `fullCalcOnLoad="1"` on `<calcPr .../>` in `xl/workbook.xml`
///    (since `umya-spreadsheet 3.1.1` leaves `fullCalcOnLoad` commented out).
/// 2) Guarantee any `xl/calcChain.xml` entry is omitted so Excel never flags
///    stale calculation chains as corrupted XML.
pub(crate) fn finalize_xlsx_recalc_and_calc_chain(zip_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|err| format!("Failed to reopen serialized xlsx archive: {err}"))?;
    let mut out_cursor = Cursor::new(Vec::with_capacity(zip_bytes.len() + 256));
    {
        let mut writer = ZipWriter::new(&mut out_cursor);
        let opts = SimpleFileOptions::default();
        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|err| format!("Failed to read xlsx archive entry: {err}"))?;
            let name = entry.name().to_string();
            if name.eq_ignore_ascii_case("xl/calcChain.xml") {
                continue;
            }
            if name == "xl/workbook.xml" {
                let mut xml = String::new();
                entry
                    .read_to_string(&mut xml)
                    .map_err(|err| format!("Failed to read xl/workbook.xml: {err}"))?;
                let patched = ensure_full_calc_on_load_xml(&xml);
                writer
                    .start_file(&name, opts)
                    .map_err(|err| format!("Failed to write xl/workbook.xml: {err}"))?;
                writer
                    .write_all(patched.as_bytes())
                    .map_err(|err| format!("Failed to write xl/workbook.xml bytes: {err}"))?;
            } else {
                writer
                    .raw_copy_file(entry)
                    .map_err(|err| format!("Failed to copy xlsx entry {name}: {err}"))?;
            }
        }
        writer
            .finish()
            .map_err(|err| format!("Failed to finalize xlsx archive: {err}"))?;
    }
    Ok(out_cursor.into_inner())
}

fn ensure_full_calc_on_load_xml(xml: &str) -> String {
    if let Some(start) = xml.find("<calcPr") {
        if let Some(rel_end) = xml[start..].find('>') {
            let end = start + rel_end;
            let tag = &xml[start..=end];
            if tag.contains("fullCalcOnLoad=\"1\"") {
                return xml.to_string();
            }
            let updated_tag = if tag.contains("fullCalcOnLoad=\"0\"") {
                tag.replace("fullCalcOnLoad=\"0\"", "fullCalcOnLoad=\"1\"")
            } else if tag.contains("fullCalcOnLoad=\"false\"") {
                tag.replace("fullCalcOnLoad=\"false\"", "fullCalcOnLoad=\"1\"")
            } else if tag.ends_with("/>") {
                format!("{} fullCalcOnLoad=\"1\"/>", &tag[..tag.len() - 2])
            } else {
                format!("{} fullCalcOnLoad=\"1\">", &tag[..tag.len() - 1])
            };
            return format!("{}{}{}", &xml[..start], updated_tag, &xml[end + 1..]);
        }
    }
    if let Some(close_idx) = xml.rfind("</workbook>") {
        return format!(
            "{}<calcPr calcId=\"122211\" fullCalcOnLoad=\"1\"/>{}",
            &xml[..close_idx],
            &xml[close_idx..]
        );
    }
    xml.to_string()
}

// ---------------------------------------------------------------------------
// M3-2: DOCX Nesting-Aware Extraction + Strict Fail-Closed XML Patching
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DocxParagraphItem {
    pub index: usize,
    pub role: String,
    pub text: String,
    pub editable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DocxPatchRequest {
    #[serde(default, alias = "paragraph_index")]
    pub paragraph_index: Option<usize>,
    #[serde(alias = "old_text")]
    pub old_text: String,
    #[serde(alias = "new_text")]
    pub new_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ValidatedDocxPatch {
    pub paragraph_index: usize,
    pub role: String,
    pub old_text: String,
    pub new_text: String,
    pub before_text: String,
    pub after_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DocxPatchValidationResult {
    pub expected_modified: u64,
    pub patches: Vec<ValidatedDocxPatch>,
}

#[derive(Debug, Clone)]
struct ParsedDocxParagraph {
    index: usize,
    role: String,
    text: String,
    editable: bool,
    reason: Option<String>,
    byte_start: usize,
    byte_end: usize,
    open_tag: String,
    ppr_xml: Option<String>,
    single_rpr: Option<String>,
}

#[allow(dead_code)]
pub(crate) fn extract_docx_paragraphs_for_edit(path: &Path) -> Result<Vec<DocxParagraphItem>, String> {
    let xml = read_docx_document_xml(path)?;
    let parsed = parse_docx_paragraphs(&xml)?;
    Ok(parsed
        .into_iter()
        .map(|p| DocxParagraphItem {
            index: p.index,
            role: p.role,
            text: p.text,
            editable: p.editable,
            reason: p.reason,
        })
        .collect())
}

#[allow(dead_code)]
pub(crate) fn validate_docx_patches_at_path(
    path: &Path,
    patches: &[DocxPatchRequest],
) -> Result<DocxPatchValidationResult, String> {
    let (modified, _) = file_metadata_stats(path)?;
    let xml = read_docx_document_xml(path)?;
    let parsed = parse_docx_paragraphs(&xml)?;
    let validated = resolve_and_validate_docx_patches(&parsed, patches)?;
    Ok(DocxPatchValidationResult {
        expected_modified: modified,
        patches: validated,
    })
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn apply_docx_patches(
    document_id: String,
    patches: Vec<DocxPatchRequest>,
    expected_modified: Option<u64>,
    app: tauri::AppHandle,
    database: State<'_, AppDatabase>,
) -> Result<ApplyOfficePatchesResult, String> {
    let doc_id = document_id.trim().to_string();
    let path = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        resolve_office_doc_path_from_db(&conn, &doc_id, "docx")?
    };
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("Failed to resolve app data dir: {err}"))?;

    crate::file_watch::suppress_document_watch(&app, &doc_id);
    let outcome = apply_docx_patches_to_file(&path, &app_data_dir, &doc_id, &patches, expected_modified)?;
    crate::file_watch::record_internal_write(&app, &doc_id, outcome.file_size, outcome.modified);

    {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        update_doc_metadata_and_stale(&conn, &doc_id, outcome.file_size, outcome.modified)?;
    }
    let _ = crate::document_index::enqueue_document_reindex(doc_id, app);
    Ok(outcome)
}

pub(crate) fn apply_docx_patches_to_file(
    path: &Path,
    app_data_dir: &Path,
    document_id: &str,
    patches: &[DocxPatchRequest],
    expected_modified: Option<u64>,
) -> Result<ApplyOfficePatchesResult, String> {
    let (disk_modified, _) = file_metadata_stats(path)?;
    if let Some(expected) = expected_modified {
        if expected != disk_modified {
            return Err(format!(
                "Word document was modified externally on disk (expected modified={expected}, actual={disk_modified}). Reload before applying."
            ));
        }
    }

    let xml = read_docx_document_xml(path)?;
    let parsed = parse_docx_paragraphs(&xml)?;
    let validated = resolve_and_validate_docx_patches(&parsed, patches)?;

    // Group final text by paragraph index so multiple patches on one editable
    // paragraph apply cleanly in a single XML span replacement.
    let mut final_texts: std::collections::HashMap<usize, String> =
        std::collections::HashMap::new();
    for item in &validated {
        final_texts.insert(item.paragraph_index, item.after_text.clone());
    }

    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    for p in &parsed {
        if let Some(new_text) = final_texts.get(&p.index) {
            let rebuilt = build_patched_paragraph_xml(p, new_text);
            replacements.push((p.byte_start, p.byte_end, rebuilt));
        }
    }
    replacements.sort_by_key(|r| r.0);

    let mut new_xml = String::with_capacity(xml.len() + 256);
    let mut cursor = 0usize;
    for (start, end, replacement) in replacements {
        new_xml.push_str(&xml[cursor..start]);
        new_xml.push_str(&replacement);
        cursor = end;
    }
    new_xml.push_str(&xml[cursor..]);

    let patched_zip_bytes = rewrite_docx_document_xml_streaming(path, new_xml.as_bytes())?;
    let (backup_id, backup_count) =
        create_undo_backup_in_dir(app_data_dir, document_id, path, "docx")?;
    atomic_write_bytes(path, &patched_zip_bytes, "docx")?;
    let (modified, file_size) = file_metadata_stats(path)?;

    Ok(ApplyOfficePatchesResult {
        document_id: document_id.to_string(),
        modified,
        file_size,
        backup_id,
        backup_count,
        applied_count: validated.len(),
    })
}

fn read_docx_document_xml(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|err| format!("Failed to open docx: {err}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|err| format!("Not a valid docx (ZIP) file: {err}"))?;
    let mut entry = archive
        .by_name("word/document.xml")
        .map_err(|_| "docx is missing word/document.xml".to_string())?;
    let mut xml = String::new();
    entry
        .read_to_string(&mut xml)
        .map_err(|err| format!("Failed to read word/document.xml: {err}"))?;
    Ok(xml)
}

fn rewrite_docx_document_xml_streaming(
    source_path: &Path,
    new_document_xml: &[u8],
) -> Result<Vec<u8>, String> {
    let file = File::open(source_path).map_err(|err| format!("Failed to open docx: {err}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|err| format!("Not a valid docx (ZIP) file: {err}"))?;
    let mut out = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut out);
        let opts = SimpleFileOptions::default();
        for i in 0..archive.len() {
            let entry = archive
                .by_index(i)
                .map_err(|err| format!("Failed to read docx archive entry: {err}"))?;
            let name = entry.name().to_string();
            if name == "word/document.xml" {
                drop(entry);
                writer
                    .start_file(&name, opts)
                    .map_err(|err| format!("Failed to start word/document.xml: {err}"))?;
                writer
                    .write_all(new_document_xml)
                    .map_err(|err| format!("Failed to write word/document.xml: {err}"))?;
            } else {
                writer
                    .raw_copy_file(entry)
                    .map_err(|err| format!("Failed to copy docx entry {name}: {err}"))?;
            }
        }
        writer
            .finish()
            .map_err(|err| format!("Failed to finalize patched docx: {err}"))?;
    }
    Ok(out.into_inner())
}

fn build_patched_paragraph_xml(p: &ParsedDocxParagraph, new_text: &str) -> String {
    let mut out = String::new();
    out.push_str(&p.open_tag);
    if let Some(ppr) = &p.ppr_xml {
        out.push_str(ppr);
    }
    if !new_text.is_empty() {
        out.push_str("<w:r>");
        if let Some(rpr) = &p.single_rpr {
            out.push_str(rpr);
        }
        // Encode text segments split across tabs and line breaks so structure survives round-trip.
        let mut segment = String::new();
        for ch in new_text.chars() {
            match ch {
                '\t' => {
                    flush_wt_segment(&mut out, &segment);
                    segment.clear();
                    out.push_str("<w:tab/>");
                }
                '\n' => {
                    flush_wt_segment(&mut out, &segment);
                    segment.clear();
                    out.push_str("<w:br/>");
                }
                '\r' => {}
                other => segment.push(other),
            }
        }
        flush_wt_segment(&mut out, &segment);
        out.push_str("</w:r>");
    }
    out.push_str("</w:p>");
    out
}

fn flush_wt_segment(out: &mut String, segment: &str) {
    if segment.is_empty() {
        return;
    }
    let escaped = quick_xml::escape::escape(segment);
    out.push_str("<w:t xml:space=\"preserve\">");
    out.push_str(&escaped);
    out.push_str("</w:t>");
}

fn resolve_and_validate_docx_patches(
    parsed: &[ParsedDocxParagraph],
    patches: &[DocxPatchRequest],
) -> Result<Vec<ValidatedDocxPatch>, String> {
    if patches.is_empty() {
        return Err("patches cannot be empty".to_string());
    }
    let mut working_texts: Vec<String> = parsed.iter().map(|p| p.text.clone()).collect();
    let mut validated: Vec<ValidatedDocxPatch> = Vec::with_capacity(patches.len());

    for (idx, patch) in patches.iter().enumerate() {
        let step = idx + 1;
        if patch.old_text.is_empty() {
            return Err(format!(
                "Patch {step}: oldText cannot be empty. Provide the exact text to replace."
            ));
        }
        if patch.old_text == patch.new_text {
            return Err(format!(
                "Patch {step} does nothing: oldText and newText are identical."
            ));
        }
        if let Some(prior) = validated
            .iter()
            .position(|prev| !prev.new_text.is_empty() && prev.new_text.contains(&patch.old_text))
        {
            return Err(format!(
                "Patch {step} targets text inserted by patch {}. Describe each edit against the original document.",
                prior + 1
            ));
        }

        let target_pos = match patch.paragraph_index.filter(|&i| i > 0) {
            Some(p_idx) => {
                let pos = parsed
                    .iter()
                    .position(|p| p.index == p_idx)
                    .ok_or_else(|| format!("Patch {step}: paragraph P{p_idx} does not exist."))?;
                pos
            }
            None => {
                // Search across all paragraphs (including readonly ones) so we never
                // accidentally edit an ambiguous match or bypass a readonly paragraph.
                let mut matched_positions = Vec::new();
                for (pos, text) in working_texts.iter().enumerate() {
                    if crate::runtime::note_edit::resolve_edit_target(text, &patch.old_text).is_ok()
                    {
                        matched_positions.push(pos);
                    } else if text_contains_ambiguous(text, &patch.old_text) {
                        return Err(format!(
                            "Patch {step}: multiple matches found inside paragraph P{}. Include more context.",
                            parsed[pos].index
                        ));
                    }
                }
                match matched_positions.len() {
                    1 => matched_positions[0],
                    0 => {
                        return Err(format!(
                            "Patch {step}: could not find oldText in any paragraph. Call read_docx_paragraphs and copy the text verbatim.\noldText:\n{}",
                            patch.old_text
                        ));
                    }
                    n => {
                        return Err(format!(
                            "Patch {step}: found {n} matching paragraphs for oldText, so the target is ambiguous. Specify paragraphIndex or include more surrounding text."
                        ));
                    }
                }
            }
        };

        let para = &parsed[target_pos];
        if !para.editable {
            let why = para
                .reason
                .as_deref()
                .unwrap_or("complex Word formatting or embedded objects");
            return Err(format!(
                "Patch {step}: paragraph P{} is read-only ({why}) and cannot be safely edited in-place. Open in Word or generate a new copy instead.",
                para.index
            ));
        }

        let before_text = working_texts[target_pos].clone();
        let resolved_old =
            crate::runtime::note_edit::resolve_edit_target(&before_text, &patch.old_text)
                .map_err(|err| format!("Patch {step} (P{}): {err}", para.index))?;
        let start = before_text
            .find(&resolved_old)
            .ok_or_else(|| format!("Patch {step}: resolved target vanished"))?;
        let after_text = format!(
            "{}{}{}",
            &before_text[..start],
            patch.new_text,
            &before_text[start + resolved_old.len()..]
        );
        working_texts[target_pos] = after_text.clone();

        validated.push(ValidatedDocxPatch {
            paragraph_index: para.index,
            role: para.role.clone(),
            old_text: resolved_old,
            new_text: patch.new_text.clone(),
            before_text,
            after_text,
        });
    }

    Ok(validated)
}

fn text_contains_ambiguous(body: &str, needle: &str) -> bool {
    matches!(
        crate::runtime::note_edit::resolve_edit_target(body, needle),
        Err(msg) if msg.contains("ambiguous")
    )
}

fn parse_docx_paragraphs(xml: &str) -> Result<Vec<ParsedDocxParagraph>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut paragraphs = Vec::new();
    let mut p_depth: usize = 0;

    // Active outer paragraph state (only valid while p_depth >= 1).
    let mut p_start = 0usize;
    let mut p_open_tag_end = 0usize;
    let mut p_text = String::new();
    let mut nested_fallback_text = String::new();
    let mut role = "body".to_string();
    let mut ppr_xml: Option<String> = None;
    let mut forbidden_reasons: Vec<&'static str> = Vec::new();
    let mut run_rprs: HashSet<String> = HashSet::new();

    let mut in_ppr = false;
    let mut ppr_start = 0usize;
    let mut in_r = false;
    let mut in_rpr = false;
    let mut rpr_start = 0usize;
    let mut current_run_rpr = String::new();
    let mut current_run_has_content = false;
    let mut in_t = false;
    let mut del_depth: usize = 0;
    let mut mc_fallback_depth: usize = 0;
    let mut instr_depth: usize = 0;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let event = reader
            .read_event()
            .map_err(|err| format!("Failed to parse docx XML: {err}"))?;
        let ev_end = reader.buffer_position() as usize;

        match event {
            Event::Start(ref e) => {
                let name = e.name();
                let tag = name.as_ref();
                if tag == b"w:p" {
                    p_depth += 1;
                    if p_depth == 1 {
                        p_start = ev_start;
                        p_open_tag_end = ev_end;
                        p_text.clear();
                        nested_fallback_text.clear();
                        role = "body".to_string();
                        ppr_xml = None;
                        forbidden_reasons.clear();
                        run_rprs.clear();
                        in_ppr = false;
                        in_r = false;
                        in_rpr = false;
                        current_run_rpr.clear();
                        current_run_has_content = false;
                        in_t = false;
                        del_depth = 0;
                        mc_fallback_depth = 0;
                        instr_depth = 0;
                    } else {
                        push_unique_reason(&mut forbidden_reasons, "nested_paragraph");
                    }
                    continue;
                }

                if p_depth == 0 {
                    continue;
                }

                if let Some(reason) = forbidden_tag_reason(tag) {
                    push_unique_reason(&mut forbidden_reasons, reason);
                }
                if tag == b"w:del" {
                    del_depth += 1;
                } else if tag == b"mc:Fallback" {
                    mc_fallback_depth += 1;
                } else if tag == b"w:instrText" {
                    instr_depth += 1;
                }

                if p_depth == 1 {
                    if tag == b"w:pPr" && !in_r {
                        in_ppr = true;
                        ppr_start = ev_start;
                    } else if in_ppr && tag == b"w:pStyle" {
                        if let Some(style) = xml_attr_value(e, b"w:val") {
                            if style.starts_with("Heading") || style.starts_with("Title") {
                                role = "heading".to_string();
                            }
                        }
                    } else if tag == b"w:r" && !in_rpr && !in_ppr {
                        in_r = true;
                        current_run_rpr.clear();
                        current_run_has_content = false;
                    } else if in_r && tag == b"w:rPr" {
                        in_rpr = true;
                        rpr_start = ev_start;
                    } else if in_r
                        && !in_rpr
                        && del_depth == 0
                        && mc_fallback_depth == 0
                        && instr_depth == 0
                    {
                        match tag {
                            b"w:t" => {
                                in_t = true;
                                current_run_has_content = true;
                            }
                            b"w:tab" => {
                                p_text.push('\t');
                                current_run_has_content = true;
                            }
                            b"w:br" | b"w:cr" => {
                                p_text.push('\n');
                                current_run_has_content = true;
                            }
                            _ => {}
                        }
                    }
                } else if p_depth > 1
                    && tag == b"w:t"
                    && del_depth == 0
                    && mc_fallback_depth == 0
                    && instr_depth == 0
                {
                    in_t = true;
                }
            }
            Event::Empty(ref e) => {
                let name = e.name();
                let tag = name.as_ref();
                if p_depth == 0 {
                    continue;
                }
                if tag == b"w:p" {
                    push_unique_reason(&mut forbidden_reasons, "nested_paragraph");
                    continue;
                }
                if let Some(reason) = forbidden_tag_reason(tag) {
                    push_unique_reason(&mut forbidden_reasons, reason);
                }

                if p_depth == 1 {
                    if tag == b"w:pPr" && !in_r {
                        ppr_xml = Some(xml[ev_start..ev_end].to_string());
                    } else if in_ppr && tag == b"w:pStyle" {
                        if let Some(style) = xml_attr_value(e, b"w:val") {
                            if style.starts_with("Heading") || style.starts_with("Title") {
                                role = "heading".to_string();
                            }
                        }
                    } else if in_r && tag == b"w:rPr" {
                        current_run_rpr.clear(); // empty <w:rPr/> equals default/no rPr
                    } else if in_r
                        && !in_rpr
                        && del_depth == 0
                        && mc_fallback_depth == 0
                        && instr_depth == 0
                    {
                        match tag {
                            b"w:t" => {
                                current_run_has_content = true;
                            }
                            b"w:tab" => {
                                p_text.push('\t');
                                current_run_has_content = true;
                            }
                            b"w:br" | b"w:cr" => {
                                p_text.push('\n');
                                current_run_has_content = true;
                            }
                            _ => {}
                        }
                    }
                }
            }
            Event::Text(ref e) => {
                if in_t && del_depth == 0 && mc_fallback_depth == 0 && instr_depth == 0 {
                    if let Ok(text) = e.xml_content(XmlVersion::Implicit1_0) {
                        if p_depth == 1 {
                            p_text.push_str(&text);
                        } else if p_depth > 1 {
                            nested_fallback_text.push_str(&text);
                        }
                    }
                }
            }
            Event::GeneralRef(ref e) => {
                if in_t && del_depth == 0 && mc_fallback_depth == 0 && instr_depth == 0 {
                    if let Some(resolved) = resolve_xml_entity(e) {
                        if p_depth == 1 {
                            p_text.push_str(&resolved);
                        } else if p_depth > 1 {
                            nested_fallback_text.push_str(&resolved);
                        }
                    }
                }
            }
            Event::End(ref e) => {
                let name = e.name();
                let tag = name.as_ref();
                if p_depth == 0 {
                    continue;
                }

                if tag == b"w:p" {
                    if p_depth == 1 {
                        let effective_text = if !p_text.trim().is_empty() {
                            p_text.clone()
                        } else if !nested_fallback_text.trim().is_empty() {
                            nested_fallback_text.clone()
                        } else {
                            String::new()
                        };

                        if !effective_text.trim().is_empty() {
                            if run_rprs.len() > 1 {
                                push_unique_reason(
                                    &mut forbidden_reasons,
                                    "multiple_distinct_run_styles",
                                );
                            }
                            let editable = forbidden_reasons.is_empty();
                            let reason = if editable {
                                None
                            } else {
                                Some(forbidden_reasons.join(", "))
                            };
                            let single_rpr = run_rprs
                                .iter()
                                .find(|s| !s.is_empty())
                                .cloned();

                            paragraphs.push(ParsedDocxParagraph {
                                index: paragraphs.len() + 1,
                                role: role.clone(),
                                text: effective_text,
                                editable,
                                reason,
                                byte_start: p_start,
                                byte_end: ev_end,
                                open_tag: xml[p_start..p_open_tag_end].to_string(),
                                ppr_xml: ppr_xml.clone(),
                                single_rpr,
                            });
                        }
                    }
                    p_depth -= 1;
                    if p_depth == 1 {
                        // Resuming outer paragraph after nested <w:p> (e.g. textbox).
                        in_t = false;
                    }
                    continue;
                }

                if tag == b"w:del" {
                    del_depth = del_depth.saturating_sub(1);
                } else if tag == b"mc:Fallback" {
                    mc_fallback_depth = mc_fallback_depth.saturating_sub(1);
                } else if tag == b"w:instrText" {
                    instr_depth = instr_depth.saturating_sub(1);
                }

                if p_depth == 1 {
                    if tag == b"w:pPr" && in_ppr {
                        ppr_xml = Some(xml[ppr_start..ev_end].to_string());
                        in_ppr = false;
                    } else if tag == b"w:rPr" && in_rpr {
                        current_run_rpr = canonical_rpr_xml(&xml[rpr_start..ev_end]);
                        in_rpr = false;
                    } else if tag == b"w:t" {
                        in_t = false;
                    } else if tag == b"w:r" && in_r {
                        if current_run_has_content {
                            run_rprs.insert(current_run_rpr.clone());
                        }
                        in_r = false;
                    }
                } else if p_depth > 1 && tag == b"w:t" {
                    in_t = false;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(paragraphs)
}

fn forbidden_tag_reason(tag: &[u8]) -> Option<&'static str> {
    match tag {
        b"w:hyperlink" => Some("w:hyperlink"),
        b"w:drawing" => Some("w:drawing"),
        b"w:pict" => Some("w:pict"),
        b"v:shape" | b"v:textbox" | b"v:imagedata" => Some("v:shape"),
        b"w:ins" => Some("w:ins"),
        b"w:del" | b"w:delText" => Some("w:del"),
        b"w:commentRangeStart" | b"w:commentRangeEnd" | b"w:commentReference" => {
            Some("w:commentRange")
        }
        b"w:fldChar" => Some("w:fldChar"),
        b"w:instrText" | b"w:fldSimple" => Some("w:instrText"),
        b"m:oMath" | b"m:oMathPara" => Some("m:oMath"),
        b"w:txbxContent" => Some("w:txbxContent"),
        b"mc:AlternateContent" => Some("mc:AlternateContent"),
        b"w:sdt" => Some("w:sdt"),
        _ => None,
    }
}

fn push_unique_reason(list: &mut Vec<&'static str>, reason: &'static str) {
    if !list.contains(&reason) {
        list.push(reason);
    }
}

fn canonical_rpr_xml(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "<w:rPr/>" || trimmed == "<w:rPr />" || trimmed == "<w:rPr></w:rPr>" {
        String::new()
    } else {
        trimmed.to_string()
    }
}

fn xml_attr_value(e: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    e.attributes().flatten().find_map(|attr| {
        if attr.key.as_ref() == key {
            attr.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        } else {
            None
        }
    })
}

fn resolve_xml_entity(e: &quick_xml::events::BytesRef<'_>) -> Option<String> {
    if let Ok(Some(ch)) = e.resolve_char_ref() {
        return Some(ch.to_string());
    }
    match e.decode().ok()?.as_ref() {
        "amp" => Some("&".to_string()),
        "lt" => Some("<".to_string()),
        "gt" => Some(">".to_string()),
        "quot" => Some("\"".to_string()),
        "apos" => Some("'".to_string()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lumenfolio-office-edit-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn setup_docs_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE documents (
                id TEXT PRIMARY KEY,
                path TEXT NOT NULL,
                content_type TEXT NOT NULL,
                file_size INTEGER NOT NULL DEFAULT 0,
                modified INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0,
                index_status TEXT NOT NULL DEFAULT 'indexed'
            );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn default_app_validation_and_command_safety() {
        let dir = temp_test_dir("open-app");
        let special = dir.join("Q1 & Q2 (100%) ^ Budget | Final.xlsx");
        fs::write(&special, b"placeholder").unwrap();
        let txt = dir.join("readme.txt");
        fs::write(&txt, b"text").unwrap();

        let conn = setup_docs_conn();
        conn.execute(
            "INSERT INTO documents (id, path, content_type) VALUES
             ('doc-xlsx', ?1, 'xlsx'),
             ('doc-note', 'note:note-1', 'note'),
             ('doc-txt', ?2, 'text'),
             ('doc-missing', ?3, 'docx')",
            params![
                special.to_string_lossy().to_string(),
                txt.to_string_lossy().to_string(),
                dir.join("missing.docx").to_string_lossy().to_string()
            ],
        )
        .unwrap();

        let resolved = resolve_openable_document_path(&conn, "doc-xlsx").unwrap();
        assert_eq!(resolved, special);

        // Reject virtual note scheme, unsupported extension/type, and missing file.
        assert!(resolve_openable_document_path(&conn, "doc-note").is_err());
        assert!(resolve_openable_document_path(&conn, "doc-txt").is_err());
        assert!(resolve_openable_document_path(&conn, "doc-missing").is_err());

        // Windows command uses explorer.exe directly with single path arg (NEVER cmd /C start).
        let win_cmd = build_default_app_command_for_os(&special, "windows").unwrap();
        assert_eq!(win_cmd.get_program(), "explorer.exe");
        let args: Vec<_> = win_cmd.get_args().collect();
        assert_eq!(args.len(), 1);
        assert_eq!(args[0], special.as_os_str());

        let mac_cmd = build_default_app_command_for_os(&special, "macos").unwrap();
        assert_eq!(mac_cmd.get_program(), "open");

        let linux_cmd = build_default_app_command_for_os(&special, "linux").unwrap();
        assert_eq!(linux_cmd.get_program(), "xdg-open");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_and_sheet_name_validation_bounds() {
        assert_eq!(parse_a1_cell("a1").unwrap(), (1, 1, "A1".to_string()));
        assert_eq!(
            parse_a1_cell("XFD1048576").unwrap(),
            (16_384, 1_048_576, "XFD1048576".to_string())
        );
        assert!(parse_a1_cell("XFE1").is_err());
        assert!(parse_a1_cell("A1048577").is_err());
        assert!(parse_a1_cell("A0").is_err());
        assert!(parse_a1_cell("A1:B2").is_err());
        assert!(parse_a1_cell("$A$1").is_err());
        assert!(parse_a1_cell("").is_err());

        assert_eq!(validate_sheet_name("Summary 2026").unwrap(), "Summary 2026");
        assert!(validate_sheet_name("").is_err());
        assert!(validate_sheet_name("a".repeat(32).as_str()).is_err());
        assert!(validate_sheet_name("Bad:Name").is_err());
        assert!(validate_sheet_name("Bad/Name").is_err());
        assert!(validate_sheet_name("'Quoted").is_err());
    }

    fn build_rich_test_xlsx(path: &Path) {
        let mut book = umya_spreadsheet::new_file();
        {
            let sheet1 = book.sheet_by_name_mut("Sheet1").unwrap();
            sheet1.cell_value_mut("A1").set_value("Metric");
            sheet1.cell_value_mut("B1").set_value("Value");
            sheet1
                .style_mut("A1")
                .font_mut()
                .font_bold_mut()
                .set_val(true);
            sheet1
                .style_mut("B1")
                .alignment_mut()
                .set_horizontal(HorizontalAlignmentValues::Right);

            sheet1.cell_value_mut("A2").set_value("Revenue");
            sheet1.cell_value_mut("B2").set_value_number(100);
            sheet1.cell_value_mut("A3").set_value("Cost");
            sheet1.cell_value_mut("B3").set_value_number(40);
            sheet1.cell_value_mut("A4").set_value("Profit");
            sheet1
                .cell_value_mut("B4")
                .set_formula("B2-B3")
                .set_formula_result_number(60);
            sheet1
                .style_mut("B4")
                .number_format_mut()
                .set_format_code("#,##0.00");
            sheet1.add_merge_cells("A5:B5");
            sheet1.cell_value_mut("A5").set_value("Merged Footer");
        }
        book.new_sheet("Notes").unwrap();
        book.sheet_by_name_mut("Notes")
            .unwrap()
            .cell_value_mut("A1")
            .set_value("Keep me untouched");

        let mut raw_buf = Cursor::new(Vec::new());
        umya_spreadsheet::writer::xlsx::write_writer(&book, &mut raw_buf).unwrap();

        // Inject a synthetic stale xl/calcChain.xml to verify apply_xlsx_patches cleans it.
        let mut src_zip = ZipArchive::new(Cursor::new(raw_buf.into_inner())).unwrap();
        let file = File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        for i in 0..src_zip.len() {
            let entry = src_zip.by_index(i).unwrap();
            writer.raw_copy_file(entry).unwrap();
        }
        writer
            .start_file("xl/calcChain.xml", SimpleFileOptions::default())
            .unwrap();
        writer
            .write_all(b"<calcChain><c r=\"B4\" i=\"1\"/></calcChain>")
            .unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn xlsx_window_patch_calc_chain_and_undo_roundtrip() {
        let dir = temp_test_dir("xlsx");
        let app_data = dir.join("app_data");
        let xlsx_path = dir.join("model.xlsx");
        build_rich_test_xlsx(&xlsx_path);

        let initial_window =
            read_xlsx_sheet_window_from_path("doc-1", &xlsx_path, None, 1, 50, 1, 10).unwrap();
        assert_eq!(initial_window.sheet_names, vec!["Sheet1", "Notes"]);
        assert_eq!(initial_window.active_sheet, "Sheet1");
        assert_eq!(initial_window.merges.len(), 1);
        assert_eq!(
            initial_window.merges[0],
            SheetMergeRange {
                start_row: 5,
                start_col: 1,
                end_row: 5,
                end_col: 2
            }
        );
        let b4 = initial_window
            .cells
            .iter()
            .find(|c| c.address == "B4")
            .unwrap();
        assert_eq!(b4.formula.as_deref(), Some("=B2-B3"));
        assert_eq!(b4.raw_value, "60");
        assert_eq!(b4.num_fmt.as_deref(), Some("#,##0.00"));
        let a1 = initial_window
            .cells
            .iter()
            .find(|c| c.address == "A1")
            .unwrap();
        assert!(a1.bold);

        // Preview does NOT modify disk.
        let ops = vec![
            SheetPatchOp::SetCell {
                sheet: "Sheet1".to_string(),
                cell: "B2".to_string(),
                value: "150".to_string(),
                cached_value: None,
            },
            SheetPatchOp::SetCell {
                sheet: "Sheet1".to_string(),
                cell: "B4".to_string(),
                value: "=SUM(B2,-B3)".to_string(),
                cached_value: Some("110".to_string()),
            },
            SheetPatchOp::InsertRows {
                sheet: "Sheet1".to_string(),
                before_row: 3,
                count: 1,
            },
            SheetPatchOp::AddSheet {
                name: "Summary".to_string(),
            },
            SheetPatchOp::RenameSheet {
                from: "Notes".to_string(),
                to: "Appendix".to_string(),
            },
        ];
        let preview = preview_xlsx_patches_at_path(&xlsx_path, &ops).unwrap();
        assert_eq!(preview.resolved_ops.len(), 5);
        assert_eq!(
            preview.resolved_ops[0].before_value.as_deref(),
            Some("100")
        );
        assert_eq!(
            preview.resolved_ops[0].after_value.as_deref(),
            Some("150")
        );

        // Optimistic concurrency check rejects mismatched expected_modified.
        let conflict = apply_xlsx_patches_to_file(
            &xlsx_path,
            &app_data,
            "doc-1",
            &ops,
            Some(initial_window.modified + 999),
        );
        assert!(conflict.is_err());

        // Apply with matching expected_modified.
        let applied = apply_xlsx_patches_to_file(
            &xlsx_path,
            &app_data,
            "doc-1",
            &ops,
            Some(initial_window.modified),
        )
        .unwrap();
        assert_eq!(applied.applied_count, 5);
        assert_eq!(applied.backup_count, 1);

        // Verify xl/calcChain.xml is removed & fullCalcOnLoad="1" is set in xl/workbook.xml.
        {
            let mut archive = ZipArchive::new(File::open(&xlsx_path).unwrap()).unwrap();
            assert!(archive.by_name("xl/calcChain.xml").is_err());
            let mut wb_xml = String::new();
            archive
                .by_name("xl/workbook.xml")
                .unwrap()
                .read_to_string(&mut wb_xml)
                .unwrap();
            assert!(wb_xml.contains("fullCalcOnLoad=\"1\""), "{wb_xml}");
        }

        // Verify calamine & umya both read the updated sheet structure and shifted formula!
        let after =
            read_xlsx_sheet_window_from_path("doc-1", &xlsx_path, Some("Sheet1"), 1, 50, 1, 10)
                .unwrap();
        assert_eq!(after.sheet_names, vec!["Sheet1", "Appendix", "Summary"]);
        // Row 4 shifted to row 5 after inserting 1 row before row 3; bold/numFmt preserved.
        let b5 = after.cells.iter().find(|c| c.address == "B5").unwrap();
        assert_eq!(b5.raw_value, "110");
        assert!(b5.formula.is_some());
        let a1_after = after.cells.iter().find(|c| c.address == "A1").unwrap();
        assert!(a1_after.bold);
        // Untouched sheet content preserved under renamed sheet.
        let app_win =
            read_xlsx_sheet_window_from_path("doc-1", &xlsx_path, Some("Appendix"), 1, 10, 1, 5)
                .unwrap();
        assert_eq!(
            app_win.cells.iter().find(|c| c.address == "A1").unwrap().raw_value,
            "Keep me untouched"
        );

        // Verify 5-slot ring cap + backup restore.
        for n in 1..=6 {
            apply_xlsx_patches_to_file(
                &xlsx_path,
                &app_data,
                "doc-1",
                &[SheetPatchOp::SetCell {
                    sheet: "Summary".to_string(),
                    cell: "A1".to_string(),
                    value: format!("Rev {n}"),
                    cached_value: None,
                }],
                None,
            )
            .unwrap();
        }
        let backups = list_undo_backups_in_dir(&app_data, "doc-1");
        assert_eq!(backups.len(), 5);

        let latest = resolve_backup_file_path(&app_data, "doc-1", None, "xlsx").unwrap();
        let restored_bytes = fs::read(&latest.1).unwrap();
        atomic_write_bytes(&xlsx_path, &restored_bytes, "xlsx").unwrap();
        let restored_win =
            read_xlsx_sheet_window_from_path("doc-1", &xlsx_path, Some("Summary"), 1, 10, 1, 5)
                .unwrap();
        assert_eq!(
            restored_win
                .cells
                .iter()
                .find(|c| c.address == "A1")
                .unwrap()
                .raw_value,
            "Rev 5"
        );

        purge_office_backups_in_dir(&app_data, "doc-1");
        assert!(list_undo_backups_in_dir(&app_data, "doc-1").is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    fn write_test_docx(path: &Path, document_xml: &str) {
        let file = File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        writer.start_file("[Content_Types].xml", opts).unwrap();
        writer
            .write_all(b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>")
            .unwrap();
        writer.start_file("word/media/logo.png", opts).unwrap();
        writer.write_all(b"\x89PNG\r\n\x1a\nFAKEPNG").unwrap();
        writer.start_file("word/document.xml", opts).unwrap();
        writer.write_all(document_xml.as_bytes()).unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn docx_nested_depth_fail_closed_and_patch_preserves_media_and_styles() {
        let dir = temp_test_dir("docx");
        let app_data = dir.join("app_data");
        let docx_path = dir.join("contract.docx");

        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:v="urn:schemas-microsoft-com:vml">
  <w:body>
    <w:p w:rsidR="00AA">
      <w:pPr><w:pStyle w:val="Heading1"/></w:pPr>
      <w:r><w:rPr><w:b/></w:rPr><w:t>Master Agreement</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>Scope:</w:t><w:tab/><w:t>He said “alpha” — draft</w:t><w:br/><w:t>v1.</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:rPr><w:b/></w:rPr><w:t>Bold part </w:t></w:r>
      <w:r><w:t>normal part</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:t>Outer prefix </w:t></w:r>
      <w:r><mc:AlternateContent><mc:Choice><w:drawing><w:txbxContent><w:p><w:r><w:t>Nested Box</w:t></w:r></w:p></w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:pict><v:shape><v:textbox><w:txbxContent><w:p><w:r><w:t>Fallback</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback></mc:AlternateContent></w:r>
      <w:r><w:t>outer suffix</w:t></w:r>
    </w:p>
    <w:p>
      <w:hyperlink w:id="rId1"><w:r><w:t>Reference link</w:t></w:r></w:hyperlink>
    </w:p>
    <w:p>
      <w:commentRangeStart w:id="1"/><w:r><w:t>Reviewed clause</w:t></w:r><w:commentRangeEnd w:id="1"/>
    </w:p>
    <w:p>
      <w:ins w:id="2"><w:r><w:t>Tracked addition</w:t></w:r></w:ins>
    </w:p>
  </w:body>
</w:document>"#;
        write_test_docx(&docx_path, xml);

        let items = extract_docx_paragraphs_for_edit(&docx_path).unwrap();
        assert_eq!(items.len(), 7);
        assert_eq!(items[0].role, "heading");
        assert!(items[0].editable);
        assert!(items[1].editable);
        assert_eq!(items[1].text, "Scope:\tHe said “alpha” — draft\nv1.");
        // Mixed run formatting -> readonly.
        assert!(!items[2].editable);
        // Nested textbox/AlternateContent -> outer paragraph text is NOT cleared or corrupted, and marked readonly!
        assert!(!items[3].editable);
        assert_eq!(items[3].text, "Outer prefix outer suffix");
        // Hyperlink, comment, tracked change -> all readonly.
        assert!(!items[4].editable);
        assert!(!items[5].editable);
        assert!(!items[6].editable);

        // Fail-closed: touching any readonly paragraph errors and leaves disk untouched.
        let before_bytes = fs::read(&docx_path).unwrap();
        for bad_target in [
            "Bold part normal part",
            "Outer prefix outer suffix",
            "Reference link",
            "Reviewed clause",
            "Tracked addition",
        ] {
            let err = apply_docx_patches_to_file(
                &docx_path,
                &app_data,
                "doc-docx",
                &[DocxPatchRequest {
                    paragraph_index: None,
                    old_text: bad_target.to_string(),
                    new_text: "Hacked".to_string(),
                }],
                None,
            )
            .unwrap_err();
            assert!(err.contains("read-only"), "expected read-only error for {bad_target}: {err}");
        }
        assert_eq!(fs::read(&docx_path).unwrap(), before_bytes);

        // Valid typography-tolerant patch on P2 (ASCII quotes/dash -> curly quotes/em-dash) + heading P1.
        let applied = apply_docx_patches_to_file(
            &docx_path,
            &app_data,
            "doc-docx",
            &[
                DocxPatchRequest {
                    paragraph_index: Some(1),
                    old_text: "Master Agreement".to_string(),
                    new_text: "Master Services Agreement".to_string(),
                },
                DocxPatchRequest {
                    paragraph_index: None,
                    old_text: "He said \"alpha\" - draft\nv1.".to_string(),
                    new_text: "He said \"beta\" — final\nv2.".to_string(),
                },
            ],
            None,
        )
        .unwrap();
        assert_eq!(applied.applied_count, 2);
        assert_eq!(applied.backup_count, 1);

        let after_items = extract_docx_paragraphs_for_edit(&docx_path).unwrap();
        assert_eq!(after_items[0].text, "Master Services Agreement");
        assert_eq!(after_items[0].role, "heading");
        assert_eq!(after_items[1].text, "Scope:\tHe said \"beta\" — final\nv2.");

        // Untouched media ZIP entry + single rPr style preserved byte-for-byte.
        let mut archive = ZipArchive::new(File::open(&docx_path).unwrap()).unwrap();
        let mut media = Vec::new();
        archive
            .by_name("word/media/logo.png")
            .unwrap()
            .read_to_end(&mut media)
            .unwrap();
        assert_eq!(media, b"\x89PNG\r\n\x1a\nFAKEPNG");

        let mut patched_xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut patched_xml)
            .unwrap();
        assert!(patched_xml.contains("<w:rPr><w:b/></w:rPr>"));
        assert!(patched_xml.contains("<w:rPr><w:sz w:val=\"22\"/></w:rPr>"));
        assert!(patched_xml.contains("<w:pStyle w:val=\"Heading1\"/>"));
        assert!(patched_xml.contains("<w:tab/>"));
        assert!(patched_xml.contains("<w:br/>"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn docx_predicate_rejects_math_fields_drawings_and_allows_table_cells() {
        let dir = temp_test_dir("docx-predicate");
        let app_data = dir.join("app_data");
        let docx_path = dir.join("complex.docx");

        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:v="urn:schemas-microsoft-com:vml">
  <w:body>
    <w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText>PAGE</w:instrText></w:r><w:r><w:t>1</w:t></w:r></w:p>
    <w:p><m:oMathPara><m:oMath><m:r><m:t>E=mc2</m:t></m:r></m:oMath></m:oMathPara><w:r><w:t>Formula caption</w:t></w:r></w:p>
    <w:p><w:r><w:drawing><w:t>Figure</w:t></w:drawing></w:r><w:r><w:t>Figure caption</w:t></w:r></w:p>
    <w:p><w:r><w:pict><v:shape><v:imagedata/></v:shape></w:pict></w:r><w:r><w:t>VML caption</w:t></w:r></w:p>
    <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell Value Alpha</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
  </w:body>
</w:document>"#;
        write_test_docx(&docx_path, xml);

        let items = extract_docx_paragraphs_for_edit(&docx_path).unwrap();
        assert_eq!(items.len(), 5);
        assert!(!items[0].editable);
        assert!(!items[1].editable);
        assert!(!items[2].editable);
        assert!(!items[3].editable);
        assert!(items[4].editable);
        assert_eq!(items[4].text, "Cell Value Alpha");

        // validate_docx_patches_at_path succeeds on table cell paragraph without writing disk.
        let validated = validate_docx_patches_at_path(
            &docx_path,
            &[DocxPatchRequest {
                paragraph_index: Some(5),
                old_text: "Cell Value Alpha".to_string(),
                new_text: "Cell Value Beta".to_string(),
            }],
        )
        .unwrap();
        assert_eq!(validated.patches.len(), 1);
        assert_eq!(validated.patches[0].after_text, "Cell Value Beta");

        // Apply works and preserves table structure.
        apply_docx_patches_to_file(
            &docx_path,
            &app_data,
            "doc-tbl",
            &[DocxPatchRequest {
                paragraph_index: Some(5),
                old_text: "Cell Value Alpha".to_string(),
                new_text: "Cell Value Beta".to_string(),
            }],
            Some(validated.expected_modified),
        )
        .unwrap();
        let after = extract_docx_paragraphs_for_edit(&docx_path).unwrap();
        assert_eq!(after[4].text, "Cell Value Beta");

        // JSON adapter helper works end-to-end as well.
        let xlsx_path = dir.join("json-adapter.xlsx");
        build_rich_test_xlsx(&xlsx_path);
        let preview = preview_xlsx_patches_from_json_at_path(
            &xlsx_path,
            &[serde_json::json!({
                "op": "set_cell",
                "sheet": "Sheet1",
                "cell": "B2",
                "value": "250"
            })],
        )
        .unwrap();
        assert_eq!(preview.resolved_ops.len(), 1);
        assert_eq!(preview.resolved_ops[0].before_value.as_deref(), Some("100"));
        assert_eq!(preview.resolved_ops[0].after_value.as_deref(), Some("250"));

        let _ = fs::remove_dir_all(&dir);
    }
}
