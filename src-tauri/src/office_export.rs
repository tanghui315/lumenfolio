//! Office deliverable generation, Markdown-to-DOCX note export, atomic
//! file creation, and Knowledge Base registration (M4-1, M4-2).

use std::{
    fs::{self, OpenOptions},
    io::{Cursor, Write},
    path::{Component, Path, PathBuf},
};

use docx_rs::{
    Docx, LineSpacing, Paragraph, Run, RunFonts, Shading, SpecialIndentType, Style, StyleType,
    Table, TableCell, TableRow, WidthType,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::State;
use umya_spreadsheet::HorizontalAlignmentValues;

use crate::{AppDatabase, PdfDocument, PdfRegistry};

pub(crate) const DELIVERABLES_DIR_SETTING: &str = "deliverables_dir";
const MAX_GENERATED_OFFICE_BYTES: usize = 50 * 1024 * 1024; // 50 MB
const ZIP_MAGIC: &[u8; 4] = b"PK\x03\x04";

// ---------------------------------------------------------------------------
// Deliverables directory & async save picker
// ---------------------------------------------------------------------------

pub(crate) fn default_deliverables_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    let documents = home.join("Documents");
    let base = if documents.is_dir() { documents } else { home };
    Some(base.join("Lumenfolio").join("Deliverables"))
}

pub(crate) fn resolve_deliverables_dir(conn: &Connection) -> Result<PathBuf, String> {
    let configured = crate::load_app_setting(conn, DELIVERABLES_DIR_SETTING)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match configured {
        Some(path) => Ok(PathBuf::from(path)),
        None => default_deliverables_dir()
            .ok_or_else(|| "Could not determine default Deliverables directory.".to_string()),
    }
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn get_deliverables_dir(database: State<'_, AppDatabase>) -> Result<String, String> {
    let conn = database
        .conn
        .lock()
        .map_err(|_| "SQLite lock was poisoned".to_string())?;
    Ok(resolve_deliverables_dir(&conn)?.to_string_lossy().to_string())
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn set_deliverables_dir(
    dir: String,
    database: State<'_, AppDatabase>,
) -> Result<String, String> {
    let trimmed = dir.trim().to_string();
    if !trimmed.is_empty() {
        let candidate = Path::new(&trimmed);
        if !candidate.is_absolute() {
            return Err("Deliverables directory path must be absolute.".to_string());
        }
        if candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err("Deliverables directory path must not contain '..'.".to_string());
        }
        if candidate.is_file() {
            return Err(format!(
                "Cannot use '{}' as deliverables folder because it is a file.",
                candidate.display()
            ));
        }
    }
    let conn = database
        .conn
        .lock()
        .map_err(|_| "SQLite lock was poisoned".to_string())?;
    crate::save_app_setting(&conn, DELIVERABLES_DIR_SETTING, &trimmed)?;
    Ok(resolve_deliverables_dir(&conn)?.to_string_lossy().to_string())
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) async fn choose_deliverables_dir() -> Result<Option<String>, String> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("Choose default deliverables folder")
        .pick_folder()
        .await;
    Ok(picked.map(|handle| handle.path().to_string_lossy().to_string()))
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) async fn pick_deliverables_save_path(
    suggested_name: String,
    format: String,
    database: State<'_, AppDatabase>,
) -> Result<Option<String>, String> {
    let fmt = normalize_office_format(&format)?;
    let start_dir = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        resolve_deliverables_dir(&conn)?
    };
    if !start_dir.exists() {
        let _ = fs::create_dir_all(&start_dir);
    }
    let stem = crate::vault::file_stem_for_title(&suggested_name, "Deliverable");
    let default_filename = format!("{stem}.{fmt}");
    let filter_label = match fmt {
        "xlsx" => "Excel Workbook",
        "docx" => "Word Document",
        "pptx" => "PowerPoint Presentation",
        _ => "Office File",
    };

    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title("Save Office Deliverable")
        .set_file_name(&default_filename)
        .add_filter(filter_label, &[fmt]);
    if start_dir.is_dir() {
        dialog = dialog.set_directory(&start_dir);
    }
    let handle = dialog.save_file().await;
    Ok(handle.map(|h| h.path().to_string_lossy().to_string()))
}

// ---------------------------------------------------------------------------
// Deliverable specs & builders
// ---------------------------------------------------------------------------

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct XlsxDeliverableSpec {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub sheets: Vec<XlsxDeliverableSheet>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct XlsxDeliverableSheet {
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub columns: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub rows: Vec<Vec<serde_json::Value>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DocxDeliverableSpec {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub sections: Vec<DocxDeliverableSection>,
    #[serde(default, alias = "sources", deserialize_with = "deserialize_null_default")]
    pub references: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DocxDeliverableSection {
    #[serde(default)]
    pub heading: Option<String>,
    #[serde(default)]
    pub level: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub paragraphs: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub bullets: Vec<String>,
    #[serde(default)]
    pub table: Option<DocxDeliverableTable>,
    #[serde(default)]
    pub quote: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DocxDeliverableTable {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub columns: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub rows: Vec<Vec<serde_json::Value>>,
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn create_xlsx_deliverable(
    title: String,
    spec: XlsxDeliverableSpec,
    collection_id: Option<String>,
    target_path: Option<String>,
    app: tauri::AppHandle,
    registry: State<'_, PdfRegistry>,
    database: State<'_, AppDatabase>,
) -> Result<PdfDocument, String> {
    let bytes = build_xlsx_deliverable_bytes(&spec)?;
    persist_and_register_office_file(
        &title,
        "xlsx",
        &bytes,
        collection_id.as_deref(),
        target_path.as_deref(),
        app,
        registry,
        database,
    )
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn create_docx_deliverable(
    title: String,
    spec: DocxDeliverableSpec,
    collection_id: Option<String>,
    target_path: Option<String>,
    app: tauri::AppHandle,
    registry: State<'_, PdfRegistry>,
    database: State<'_, AppDatabase>,
) -> Result<PdfDocument, String> {
    let bytes = build_docx_deliverable_bytes(&title, &spec)?;
    persist_and_register_office_file(
        &title,
        "docx",
        &bytes,
        collection_id.as_deref(),
        target_path.as_deref(),
        app,
        registry,
        database,
    )
}

#[tauri::command]
#[allow(dead_code)]
pub(crate) fn save_generated_office_file(
    title: String,
    format: String,
    bytes: Vec<u8>,
    collection_id: Option<String>,
    target_path: Option<String>,
    app: tauri::AppHandle,
    registry: State<'_, PdfRegistry>,
    database: State<'_, AppDatabase>,
) -> Result<PdfDocument, String> {
    persist_and_register_office_file(
        &title,
        &format,
        &bytes,
        collection_id.as_deref(),
        target_path.as_deref(),
        app,
        registry,
        database,
    )
}

pub(crate) fn build_xlsx_deliverable_bytes(spec: &XlsxDeliverableSpec) -> Result<Vec<u8>, String> {
    if spec.sheets.is_empty() {
        return Err("XLSX deliverable spec requires at least one sheet.".to_string());
    }
    let mut validated_names = Vec::with_capacity(spec.sheets.len());
    for sheet in &spec.sheets {
        let name = crate::office_edit::validate_sheet_name(&sheet.name)?;
        if validated_names
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&name))
        {
            return Err(format!("Duplicate sheet name '{name}' in deliverable spec."));
        }
        validated_names.push(name);
    }

    let mut book = umya_spreadsheet::new_file();
    book.sheet_mut(0)
        .map_err(|err| format!("Failed to initialize workbook: {err}"))?
        .set_name(validated_names[0].clone());
    for name in &validated_names[1..] {
        book.new_sheet(name)
            .map_err(|err| format!("Failed to create sheet '{name}': {err}"))?;
    }

    for (idx, sheet_spec) in spec.sheets.iter().enumerate() {
        let worksheet = book
            .sheet_mut(idx)
            .map_err(|err| format!("Failed to access sheet {}: {err}", idx + 1))?;
        populate_xlsx_sheet(worksheet, &sheet_spec.columns, &sheet_spec.rows);
    }

    let has_sources_sheet = validated_names
        .iter()
        .any(|name| name.eq_ignore_ascii_case("Sources"));
    if !spec.sources.is_empty() && !has_sources_sheet {
        let ws = book
            .new_sheet("Sources")
            .map_err(|err| format!("Failed to add Sources sheet: {err}"))?;
        let cols = vec!["#".to_string(), "Source".to_string()];
        let rows: Vec<Vec<serde_json::Value>> = spec
            .sources
            .iter()
            .enumerate()
            .map(|(i, s)| vec![serde_json::json!(i + 1), serde_json::json!(s)])
            .collect();
        populate_xlsx_sheet(ws, &cols, &rows);
    }

    let mut buf = Cursor::new(Vec::new());
    umya_spreadsheet::writer::xlsx::write_writer(&book, &mut buf)
        .map_err(|err| format!("Failed to serialize xlsx deliverable: {err}"))?;
    crate::office_edit::finalize_xlsx_recalc_and_calc_chain(&buf.into_inner())
}

fn populate_xlsx_sheet(
    worksheet: &mut umya_spreadsheet::Worksheet,
    columns: &[String],
    rows: &[Vec<serde_json::Value>],
) {
    let mut max_widths: Vec<f64> = columns
        .iter()
        .map(|c| (c.chars().count() as f64 + 4.0).clamp(12.0, 48.0))
        .collect();

    let mut data_start_row = 1u32;
    if !columns.is_empty() {
        for (col_idx, header) in columns.iter().enumerate() {
            let col_1 = (col_idx + 1) as u32;
            worksheet
                .cell_value_mut((col_1, 1))
                .set_value(header.as_str());
            let style = worksheet.style_mut((col_1, 1));
            style.font_mut().font_bold_mut().set_val(true);
            style
                .fill_mut()
                .pattern_fill_mut()
                .set_pattern_type(umya_spreadsheet::PatternValues::Solid);
            style
                .fill_mut()
                .pattern_fill_mut()
                .foreground_color_mut()
                .set_argb_str("FFEFF3F8");
            style
                .alignment_mut()
                .set_horizontal(HorizontalAlignmentValues::Left);
        }
        data_start_row = 2;
    }

    for (row_offset, row_vals) in rows.iter().enumerate() {
        let row_1 = data_start_row + row_offset as u32;
        for (col_idx, val) in row_vals.iter().enumerate() {
            let col_1 = (col_idx + 1) as u32;
            if max_widths.len() <= col_idx {
                max_widths.resize(col_idx + 1, 12.0);
            }
            let approx_len = write_json_cell(worksheet.cell_value_mut((col_1, row_1)), val);
            let target_w = (approx_len as f64 + 3.0).clamp(12.0, 48.0);
            if target_w > max_widths[col_idx] {
                max_widths[col_idx] = target_w;
            }
        }
    }

    for (col_idx, width) in max_widths.into_iter().enumerate() {
        let col_letter = crate::office_edit::column_index_to_letter((col_idx + 1) as u32);
        worksheet.column_dimension_mut(&col_letter).set_width(width);
    }
}

fn write_json_cell(cv: &mut umya_spreadsheet::CellValue, val: &serde_json::Value) -> usize {
    match val {
        serde_json::Value::Null => 0,
        serde_json::Value::Bool(b) => {
            cv.set_value_bool(*b);
            5
        }
        serde_json::Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                cv.set_value_number(f);
            } else {
                cv.set_value(n.to_string());
            }
            n.to_string().chars().count()
        }
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if let Some(formula) = trimmed.strip_prefix('=') {
                let body = formula.trim();
                if !body.is_empty() {
                    cv.set_formula(body);
                    return s.chars().count();
                }
            }
            cv.set_value(s.as_str());
            s.chars().count()
        }
        other => {
            let s = other.to_string();
            cv.set_value(s.as_str());
            s.chars().count()
        }
    }
}

pub(crate) fn build_docx_deliverable_bytes(
    fallback_title: &str,
    spec: &DocxDeliverableSpec,
) -> Result<Vec<u8>, String> {
    let mut docx = new_styled_docx();

    let title = spec
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let t = fallback_title.trim();
            if t.is_empty() {
                "Deliverable"
            } else {
                t
            }
        });

    docx = docx.add_paragraph(styled_heading_paragraph(title, 0));
    if let Some(sub) = spec.subtitle.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        docx = docx.add_paragraph(
            Paragraph::new()
                .line_spacing(LineSpacing::new().after(180))
                .add_run(
                    Run::new()
                        .add_text(strip_wikilinks(sub))
                        .size(22)
                        .color("5C6672")
                        .italic(),
                ),
        );
    }

    for section in &spec.sections {
        if let Some(heading) = section
            .heading
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let level = section.level.unwrap_or(2).clamp(1, 4) as usize;
            docx = docx.add_paragraph(styled_heading_paragraph(&strip_wikilinks(heading), level));
        }

        for para_text in &section.paragraphs {
            let trimmed = para_text.trim();
            if !trimmed.is_empty() {
                docx = docx.add_paragraph(markdown_inline_paragraph(trimmed));
            }
        }

        for bullet in &section.bullets {
            let trimmed = bullet.trim();
            if !trimmed.is_empty() {
                docx = docx.add_paragraph(bullet_paragraph(trimmed, 0));
            }
        }

        if let Some(quote) = section
            .quote
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            docx = docx.add_paragraph(quote_paragraph(quote));
        }

        if let Some(table_spec) = &section.table {
            if !table_spec.columns.is_empty() || !table_spec.rows.is_empty() {
                let rows_str: Vec<Vec<String>> = table_spec
                    .rows
                    .iter()
                    .map(|row| row.iter().map(json_value_to_cell_text).collect())
                    .collect();
                docx = docx.add_table(build_docx_table(&table_spec.columns, &rows_str));
                docx = docx.add_paragraph(Paragraph::new());
            }
        }
    }

    if !spec.references.is_empty() {
        docx = docx.add_paragraph(styled_heading_paragraph("References", 2));
        for (idx, item) in spec.references.iter().enumerate() {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                docx = docx.add_paragraph(ordered_list_paragraph(idx + 1, trimmed, 0));
            }
        }
    }

    pack_docx_bytes(docx)
}

fn json_value_to_cell_text(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::Null => String::new(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// M4-2: Markdown Note -> DOCX export
// ---------------------------------------------------------------------------

#[tauri::command]
#[allow(dead_code)]
pub(crate) async fn export_note_to_docx(
    document_id: String,
    title: Option<String>,
    content: Option<String>,
    target_path: Option<String>,
    database: State<'_, AppDatabase>,
) -> Result<Option<String>, String> {
    let doc_id = document_id.trim().to_string();
    let (resolved_title, resolved_content, default_dir) = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        let dir = resolve_deliverables_dir(&conn)?;
        let db_row: Option<(String, String)> = if !doc_id.is_empty() {
            conn.query_row(
                "SELECT title, COALESCE(body_md, '') FROM documents WHERE id = ?1 LIMIT 1",
                params![doc_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| format!("Failed to load note source: {err}"))?
        } else {
            None
        };

        let final_title = title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| db_row.as_ref().map(|r| r.0.clone()))
            .unwrap_or_else(|| "Untitled Note".to_string());
        let final_content = match content {
            Some(c) => c,
            None => db_row
                .map(|r| r.1)
                .ok_or_else(|| "Note not found and no content provided.".to_string())?,
        };
        (final_title, final_content, dir)
    };

    let dest_path = match target_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => validate_explicit_save_path(explicit, "docx")?,
        None => {
            if !default_dir.exists() {
                let _ = fs::create_dir_all(&default_dir);
            }
            let stem = crate::vault::file_stem_for_title(
                &resolved_title,
                if doc_id.is_empty() { "note" } else { &doc_id },
            );
            let mut dialog = rfd::AsyncFileDialog::new()
                .set_title("Export Note to Word (.docx)")
                .set_file_name(format!("{stem}.docx"))
                .add_filter("Word Document", &["docx"]);
            if default_dir.is_dir() {
                dialog = dialog.set_directory(&default_dir);
            }
            let Some(handle) = dialog.save_file().await else {
                return Ok(None);
            };
            validate_explicit_save_path(&handle.path().to_string_lossy(), "docx")?
        }
    };

    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            format!("Failed to create destination folder {}: {err}", parent.display())
        })?;
    }
    let docx_bytes = markdown_to_docx_bytes(&resolved_title, &resolved_content)?;
    crate::office_edit::atomic_write_bytes(&dest_path, &docx_bytes, "docx")?;
    Ok(Some(dest_path.to_string_lossy().to_string()))
}

pub(crate) fn markdown_to_docx_bytes(title: &str, markdown: &str) -> Result<Vec<u8>, String> {
    let mut docx = new_styled_docx();
    let lines: Vec<&str> = markdown.lines().collect();

    let trimmed_title = title.trim();
    let starts_with_same_h1 = lines
        .iter()
        .find(|line| !line.trim().is_empty())
        .and_then(|line| line.trim().strip_prefix("# "))
        .is_some_and(|h1| h1.trim().eq_ignore_ascii_case(trimmed_title));
    if !trimmed_title.is_empty() && !starts_with_same_h1 {
        docx = docx.add_paragraph(styled_heading_paragraph(&strip_wikilinks(trimmed_title), 0));
    }

    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block ```
        if trimmed.starts_with("```") {
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            docx = docx.add_paragraph(code_block_paragraph(&code_lines.join("\n")));
            continue;
        }

        // Heading #..######
        if let Some((level, heading_text)) = parse_markdown_heading(trimmed) {
            docx = docx.add_paragraph(styled_heading_paragraph(
                &strip_wikilinks(heading_text),
                level.min(4),
            ));
            i += 1;
            continue;
        }

        // Horizontal rule
        if is_horizontal_rule(trimmed) {
            docx = docx.add_paragraph(
                Paragraph::new()
                    .line_spacing(LineSpacing::new().before(80).after(80))
                    .add_run(Run::new().add_text("──────────").color("B0B8C2")),
            );
            i += 1;
            continue;
        }

        // GFM table
        if trimmed.starts_with('|')
            && i + 1 < lines.len()
            && is_markdown_table_separator(lines[i + 1].trim())
        {
            let headers = split_markdown_table_row(trimmed);
            i += 2;
            let mut body_rows = Vec::new();
            while i < lines.len() {
                let row_trimmed = lines[i].trim();
                if row_trimmed.is_empty() || !row_trimmed.starts_with('|') {
                    break;
                }
                body_rows.push(split_markdown_table_row(row_trimmed));
                i += 1;
            }
            docx = docx.add_table(build_docx_table(&headers, &body_rows));
            docx = docx.add_paragraph(Paragraph::new());
            continue;
        }

        // Blockquote > ...
        if let Some(first_q) = trimmed.strip_prefix('>') {
            let mut quote_parts = vec![first_q.trim()];
            i += 1;
            while i < lines.len() {
                let next_t = lines[i].trim();
                if let Some(q) = next_t.strip_prefix('>') {
                    quote_parts.push(q.trim());
                    i += 1;
                } else {
                    break;
                }
            }
            docx = docx.add_paragraph(quote_paragraph(&quote_parts.join(" ")));
            continue;
        }

        // Unordered / task list
        if let Some((indent_level, item_text)) = parse_unordered_list_item(line) {
            docx = docx.add_paragraph(bullet_paragraph(item_text, indent_level));
            i += 1;
            continue;
        }

        // Ordered list
        if let Some((indent_level, num, item_text)) = parse_ordered_list_item(line) {
            docx = docx.add_paragraph(ordered_list_paragraph(num, item_text, indent_level));
            i += 1;
            continue;
        }

        // Plain paragraph (collect consecutive non-block lines).
        let mut para_lines = vec![trimmed];
        i += 1;
        while i < lines.len() {
            let next_line = lines[i];
            let next_t = next_line.trim();
            if next_t.is_empty()
                || next_t.starts_with("```")
                || parse_markdown_heading(next_t).is_some()
                || is_horizontal_rule(next_t)
                || next_t.starts_with('>')
                || next_t.starts_with('|')
                || parse_unordered_list_item(next_line).is_some()
                || parse_ordered_list_item(next_line).is_some()
            {
                break;
            }
            para_lines.push(next_t);
            i += 1;
        }
        docx = docx.add_paragraph(markdown_inline_paragraph(&para_lines.join(" ")));
    }

    pack_docx_bytes(docx)
}

fn new_styled_docx() -> Docx {
    let body_fonts = RunFonts::new().ascii("Calibri").east_asia("PingFang SC");
    let h1 = Style::new("Heading1", StyleType::Paragraph)
        .name("heading 1")
        .size(34)
        .bold()
        .color("1A2433")
        .outline_lvl(0);
    let h2 = Style::new("Heading2", StyleType::Paragraph)
        .name("heading 2")
        .size(28)
        .bold()
        .color("223044")
        .outline_lvl(1);
    let h3 = Style::new("Heading3", StyleType::Paragraph)
        .name("heading 3")
        .size(24)
        .bold()
        .color("2E3D52")
        .outline_lvl(2);
    let h4 = Style::new("Heading4", StyleType::Paragraph)
        .name("heading 4")
        .size(22)
        .bold()
        .color("3B4C63")
        .outline_lvl(3);
    let title_style = Style::new("Title", StyleType::Paragraph)
        .name("Title")
        .size(44)
        .bold()
        .color("101828");

    Docx::new()
        .add_style(title_style)
        .add_style(h1)
        .add_style(h2)
        .add_style(h3)
        .add_style(h4)
        .default_fonts(body_fonts)
}

fn pack_docx_bytes(docx: Docx) -> Result<Vec<u8>, String> {
    let mut cursor = Cursor::new(Vec::new());
    docx.build()
        .pack(&mut cursor)
        .map_err(|err| format!("Failed to package docx: {err}"))?;
    Ok(cursor.into_inner())
}

fn styled_heading_paragraph(text: &str, level: usize) -> Paragraph {
    let (style_id, size_half_pt, before, after) = match level {
        0 => ("Title", 44, 0, 140),
        1 => ("Heading1", 34, 240, 120),
        2 => ("Heading2", 28, 200, 100),
        3 => ("Heading3", 24, 160, 80),
        _ => ("Heading4", 22, 120, 60),
    };
    Paragraph::new()
        .style(style_id)
        .keep_next(true)
        .line_spacing(LineSpacing::new().before(before).after(after))
        .add_run(
            Run::new()
                .add_text(text)
                .size(size_half_pt)
                .bold()
                .color("1A2433"),
        )
}

fn markdown_inline_paragraph(text: &str) -> Paragraph {
    let mut p = Paragraph::new().line_spacing(LineSpacing::new().after(120).line(276));
    p = append_inline_markdown_runs(p, text, false, "1F2937");
    p
}

fn bullet_paragraph(text: &str, indent_level: usize) -> Paragraph {
    let left = 360 + (indent_level as i32) * 320;
    let mut p = Paragraph::new()
        .indent(Some(left), Some(SpecialIndentType::Hanging(220)), None, None)
        .line_spacing(LineSpacing::new().after(80).line(276))
        .add_run(Run::new().add_text("• ").size(21).color("4B5563"));
    p = append_inline_markdown_runs(p, text, false, "1F2937");
    p
}

fn ordered_list_paragraph(num: usize, text: &str, indent_level: usize) -> Paragraph {
    let left = 360 + (indent_level as i32) * 320;
    let mut p = Paragraph::new()
        .indent(Some(left), Some(SpecialIndentType::Hanging(260)), None, None)
        .line_spacing(LineSpacing::new().after(80).line(276))
        .add_run(Run::new().add_text(format!("{num}. ")).size(21).color("4B5563"));
    p = append_inline_markdown_runs(p, text, false, "1F2937");
    p
}

fn quote_paragraph(text: &str) -> Paragraph {
    let mut p = Paragraph::new()
        .indent(Some(420), None, Some(240), None)
        .line_spacing(LineSpacing::new().before(80).after(120).line(276));
    p.property = p
        .property
        .shading(Shading::new().fill("F3F6FA"));
    p = append_inline_markdown_runs(p, text, true, "475569");
    p
}

fn code_block_paragraph(code: &str) -> Paragraph {
    let code_fonts = RunFonts::new().ascii("Courier New").east_asia("Courier New");
    let mut p = Paragraph::new()
        .indent(Some(240), None, Some(240), None)
        .line_spacing(LineSpacing::new().before(100).after(140).line(260));
    p.property = p
        .property
        .shading(Shading::new().fill("F5F7FA"));
    let lines: Vec<&str> = code.split('\n').collect();
    for (idx, line) in lines.iter().enumerate() {
        let mut run = Run::new()
            .add_text(*line)
            .fonts(code_fonts.clone())
            .size(19)
            .color("1E293B");
        if idx + 1 < lines.len() {
            run = run.add_break(docx_rs::BreakType::TextWrapping);
        }
        p = p.add_run(run);
    }
    p
}

fn build_docx_table(columns: &[String], rows: &[Vec<String>]) -> Table {
    let col_count = columns
        .len()
        .max(rows.iter().map(|r| r.len()).max().unwrap_or(0))
        .max(1);
    let cell_width = 9000usize / col_count;

    let mut table_rows = Vec::new();
    if !columns.is_empty() {
        let mut cells = Vec::with_capacity(col_count);
        for c_idx in 0..col_count {
            let text = columns.get(c_idx).map(String::as_str).unwrap_or("");
            let mut p = Paragraph::new().line_spacing(LineSpacing::new().before(40).after(40));
            p = p.add_run(
                Run::new()
                    .add_text(strip_wikilinks(text))
                    .bold()
                    .size(20)
                    .color("1E293B"),
            );
            cells.push(
                TableCell::new()
                    .width(cell_width, WidthType::Dxa)
                    .shading(Shading::new().fill("EEF2F7"))
                    .add_paragraph(p),
            );
        }
        table_rows.push(TableRow::new(cells));
    }

    for row in rows {
        let mut cells = Vec::with_capacity(col_count);
        for c_idx in 0..col_count {
            let text = row.get(c_idx).map(String::as_str).unwrap_or("");
            let mut p = Paragraph::new().line_spacing(LineSpacing::new().before(40).after(40));
            p = append_inline_markdown_runs(p, text, false, "1F2937");
            cells.push(
                TableCell::new()
                    .width(cell_width, WidthType::Dxa)
                    .add_paragraph(p),
            );
        }
        table_rows.push(TableRow::new(cells));
    }

    Table::new(table_rows).width(9000, WidthType::Dxa)
}

fn find_balanced_paren_end(after_open: &str) -> Option<usize> {
    let bytes = after_open.as_bytes();
    let mut depth = 1usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_closing_bracket(after_open: &str) -> Option<usize> {
    let bytes = after_open.as_bytes();
    let mut depth = 1usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match bytes[i] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Convert `[[Target|alias]]` -> `alias`, `[[Target]]` -> `Target`,
/// `![alt](url)` -> `alt`, and `[label](url)` -> `label`, while keeping
/// inline `` `code` `` spans untouched.
pub(crate) fn strip_wikilinks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            if let Some(rel_end) = input[i + 1..].find('`') {
                let end = i + 1 + rel_end + 1;
                out.push_str(&input[i..end]);
                i = end;
                continue;
            }
        }
        if input[i..].starts_with("[[") {
            if let Some(rel_close) = input[i + 2..].find("]]") {
                let inner = &input[i + 2..i + 2 + rel_close];
                let display = inner
                    .split_once('|')
                    .map(|(_, alias)| alias.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| inner.trim());
                out.push_str(display);
                i = i + 2 + rel_close + 2;
                continue;
            }
        }
        if input[i..].starts_with("![") {
            let label_start = i + 2;
            if let Some(rel_close) = find_closing_bracket(&input[label_start..]) {
                let close_idx = label_start + rel_close;
                if input[close_idx + 1..].starts_with('(') {
                    let url_start = close_idx + 2;
                    if let Some(rel_paren_end) = find_balanced_paren_end(&input[url_start..]) {
                        let alt = &input[label_start..close_idx];
                        out.push_str(&strip_wikilinks(alt));
                        i = url_start + rel_paren_end + 1;
                        continue;
                    }
                }
            }
        }
        if bytes[i] == b'[' && !input[i..].starts_with("[[") {
            let label_start = i + 1;
            if let Some(rel_close) = find_closing_bracket(&input[label_start..]) {
                let close_idx = label_start + rel_close;
                if input[close_idx + 1..].starts_with('(') {
                    let url_start = close_idx + 2;
                    if let Some(rel_paren_end) = find_balanced_paren_end(&input[url_start..]) {
                        let label = &input[label_start..close_idx];
                        out.push_str(&strip_wikilinks(label));
                        i = url_start + rel_paren_end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_single_star(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'*' {
            let prev_star = i > 0 && bytes[i - 1] == b'*';
            let next_star = i + 1 < bytes.len() && bytes[i + 1] == b'*';
            if !prev_star && !next_star {
                return Some(i);
            }
        }
    }
    None
}

fn append_inline_markdown_runs(
    p: Paragraph,
    raw: &str,
    base_italic: bool,
    color_hex: &str,
) -> Paragraph {
    append_inline_markdown_runs_styled(p, raw, false, base_italic, color_hex)
}

fn append_inline_markdown_runs_styled(
    mut p: Paragraph,
    raw: &str,
    base_bold: bool,
    base_italic: bool,
    color_hex: &str,
) -> Paragraph {
    let code_fonts = RunFonts::new().ascii("Courier New").east_asia("Courier New");
    let mut rest = raw;

    while !rest.is_empty() {
        let next_bold = rest.find("**");
        let next_code = rest.find('`');
        let next_italic = find_single_star(rest);
        let next_wiki = rest.find("[[");
        let next_img = rest.find("![");
        let next_link = rest
            .char_indices()
            .find(|&(pos, ch)| ch == '[' && !rest[pos..].starts_with("[["))
            .map(|(pos, _)| pos);

        let earliest = [
            next_code.map(|i| (i, 0usize)),
            next_wiki.map(|i| (i, 1usize)),
            next_img.map(|i| (i, 2usize)),
            next_link.map(|i| (i, 3usize)),
            next_bold.map(|i| (i, 4usize)),
            next_italic.map(|i| (i, 5usize)),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|&(pos, kind)| (pos, kind));

        let Some((idx, kind)) = earliest else {
            p = p.add_run(make_styled_run(rest, base_bold, base_italic, color_hex));
            break;
        };

        if idx > 0 {
            p = p.add_run(make_styled_run(
                &rest[..idx],
                base_bold,
                base_italic,
                color_hex,
            ));
        }

        match kind {
            0 => {
                // Inline code span: preserve verbatim content without stripping links/wikilinks.
                let after = &rest[idx + 1..];
                if let Some(end) = after.find('`') {
                    if end > 0 {
                        p = p.add_run(
                            Run::new()
                                .add_text(&after[..end])
                                .fonts(code_fonts.clone())
                                .size(20)
                                .color("0F172A"),
                        );
                        rest = &after[end + 1..];
                        continue;
                    }
                }
                p = p.add_run(make_styled_run("`", base_bold, base_italic, color_hex));
                rest = after;
            }
            1 => {
                let after = &rest[idx + 2..];
                if let Some(close) = after.find("]]") {
                    let inner = &after[..close];
                    let display = inner
                        .split_once('|')
                        .map(|(_, alias)| alias.trim())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| inner.trim());
                    p = p.add_run(make_styled_run(display, base_bold, base_italic, color_hex));
                    rest = &after[close + 2..];
                    continue;
                }
                p = p.add_run(make_styled_run("[[", base_bold, base_italic, color_hex));
                rest = after;
            }
            2 => {
                let after_open = &rest[idx + 2..];
                if let Some(rel_close) = find_closing_bracket(after_open) {
                    let after_bracket = &after_open[rel_close + 1..];
                    if let Some(after_paren) = after_bracket.strip_prefix('(') {
                        if let Some(rel_paren_end) = find_balanced_paren_end(after_paren) {
                            let alt = &after_open[..rel_close];
                            if !alt.is_empty() {
                                p = append_inline_markdown_runs_styled(
                                    p,
                                    alt,
                                    base_bold,
                                    base_italic,
                                    color_hex,
                                );
                            }
                            rest = &after_paren[rel_paren_end + 1..];
                            continue;
                        }
                    }
                }
                p = p.add_run(make_styled_run("![", base_bold, base_italic, color_hex));
                rest = after_open;
            }
            3 => {
                let after_open = &rest[idx + 1..];
                if let Some(rel_close) = find_closing_bracket(after_open) {
                    let after_bracket = &after_open[rel_close + 1..];
                    if let Some(after_paren) = after_bracket.strip_prefix('(') {
                        if let Some(rel_paren_end) = find_balanced_paren_end(after_paren) {
                            let label = &after_open[..rel_close];
                            p = append_inline_markdown_runs_styled(
                                p,
                                label,
                                base_bold,
                                base_italic,
                                color_hex,
                            );
                            rest = &after_paren[rel_paren_end + 1..];
                            continue;
                        }
                    }
                }
                p = p.add_run(make_styled_run("[", base_bold, base_italic, color_hex));
                rest = after_open;
            }
            4 => {
                let after = &rest[idx + 2..];
                if let Some(end) = after.find("**") {
                    if end > 0 {
                        p = append_inline_markdown_runs_styled(
                            p,
                            &after[..end],
                            true,
                            base_italic,
                            color_hex,
                        );
                        rest = &after[end + 2..];
                        continue;
                    }
                }
                p = p.add_run(make_styled_run("**", base_bold, base_italic, color_hex));
                rest = after;
            }
            _ => {
                let after = &rest[idx + 1..];
                if let Some(end) = find_single_star(after) {
                    if end > 0 {
                        p = append_inline_markdown_runs_styled(
                            p,
                            &after[..end],
                            base_bold,
                            true,
                            color_hex,
                        );
                        rest = &after[end + 1..];
                        continue;
                    }
                }
                p = p.add_run(make_styled_run("*", base_bold, base_italic, color_hex));
                rest = after;
            }
        }
    }
    p
}

fn make_styled_run(text: &str, bold: bool, italic: bool, color_hex: &str) -> Run {
    let mut r = Run::new().add_text(text).size(21).color(color_hex);
    if bold {
        r = r.bold();
    }
    if italic {
        r = r.italic();
    }
    r
}

fn parse_markdown_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    let text = rest.strip_prefix(' ')?;
    let title = text.trim();
    if title.is_empty() {
        None
    } else {
        Some((hashes, title))
    }
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '_'))
}

fn is_markdown_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('|') {
        return false;
    }
    let cols = split_markdown_table_row(trimmed);
    !cols.is_empty()
        && cols.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.chars().all(|ch| matches!(ch, '-' | ':'))
        })
}

fn split_markdown_table_row(trimmed: &str) -> Vec<String> {
    let bytes = trimmed.as_bytes();
    let mut cells: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut i = 0usize;
    let mut in_code = false;
    let mut wikilink_depth: usize = 0;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'|' {
            current.push('|');
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            in_code = !in_code;
            current.push('`');
            i += 1;
            continue;
        }
        if !in_code {
            if trimmed[i..].starts_with("[[") {
                wikilink_depth += 1;
                current.push_str("[[");
                i += 2;
                continue;
            }
            if wikilink_depth > 0 && trimmed[i..].starts_with("]]") {
                wikilink_depth -= 1;
                current.push_str("]]");
                i += 2;
                continue;
            }
            if wikilink_depth == 0 && bytes[i] == b'|' {
                cells.push(current.trim().to_string());
                current.clear();
                i += 1;
                continue;
            }
        }
        let ch = trimmed[i..].chars().next().unwrap();
        current.push(ch);
        i += ch.len_utf8();
    }
    cells.push(current.trim().to_string());

    if trimmed.starts_with('|') && cells.first().is_some_and(|c| c.is_empty()) {
        cells.remove(0);
    }
    let trailing_unescaped_pipe = if let Some(prefix) = trimmed.strip_suffix('|') {
        let backslashes = prefix.bytes().rev().take_while(|&b| b == b'\\').count();
        backslashes % 2 == 0
    } else {
        false
    };
    if trailing_unescaped_pipe && cells.last().is_some_and(|c| c.is_empty()) {
        cells.pop();
    }
    cells
}

fn leading_indent_columns(line: &str) -> (usize, &str) {
    let mut cols = 0usize;
    let mut byte_idx = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => {
                cols += 1;
                byte_idx += 1;
            }
            '\t' => {
                cols += 2;
                byte_idx += 1;
            }
            _ => break,
        }
    }
    (cols, &line[byte_idx..])
}

fn parse_unordered_list_item(line: &str) -> Option<(usize, &str)> {
    let (leading_cols, trimmed) = leading_indent_columns(line);
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    let clean = rest
        .strip_prefix("[ ] ")
        .or_else(|| rest.strip_prefix("[x] "))
        .or_else(|| rest.strip_prefix("[X] "))
        .unwrap_or(rest);
    Some((leading_cols / 2, clean.trim()))
}

fn parse_ordered_list_item(line: &str) -> Option<(usize, usize, &str)> {
    let (leading_cols, trimmed) = leading_indent_columns(line);
    let digits_end = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_end == 0 {
        return None;
    }
    let after_digits = &trimmed[digits_end..];
    let text = after_digits.strip_prefix(". ")?;
    let num = trimmed[..digits_end].parse::<usize>().ok()?;
    Some((leading_cols / 2, num, text.trim()))
}

// ---------------------------------------------------------------------------
// Atomic Office file creation + exact Knowledge Base DB registration
// ---------------------------------------------------------------------------

fn normalize_office_format(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "docx" => Ok("docx"),
        "xlsx" => Ok("xlsx"),
        "pptx" => Ok("pptx"),
        other => Err(format!(
            "Unsupported office format '{other}'; expected docx, xlsx, or pptx."
        )),
    }
}

fn validate_generated_office_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Generated Office file payload is empty.".to_string());
    }
    if bytes.len() > MAX_GENERATED_OFFICE_BYTES {
        return Err(format!(
            "Generated Office file exceeds maximum allowed size of {} MB.",
            MAX_GENERATED_OFFICE_BYTES / (1024 * 1024)
        ));
    }
    if bytes.len() < 4 || &bytes[..4] != ZIP_MAGIC {
        return Err("Generated Office file payload is not a valid OOXML ZIP archive.".to_string());
    }
    Ok(())
}

fn validate_explicit_save_path(raw: &str, expected_ext: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Target file path cannot be empty.".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("Target file path must be absolute.".to_string());
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("Target file path cannot contain '..' traversal segments.".to_string());
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some(actual) if actual == expected_ext => Ok(path),
        Some(actual) => Err(format!(
            "Target path extension '.{actual}' does not match format '.{expected_ext}'."
        )),
        None => Ok(path.with_extension(expected_ext)),
    }
}

/// Atomically create a new unique file `<dir>/<stem>.<ext>` or `<dir>/<stem> (N).<ext>`
/// using `OpenOptions::create_new(true)` to eliminate TOCTOU race overwrites.
pub(crate) fn create_unique_office_file_atomic(
    dir: &Path,
    title: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|err| {
        format!(
            "Failed to create deliverables directory {}: {err}",
            dir.display()
        )
    })?;
    let stem = crate::vault::file_stem_for_title(title, "deliverable");
    const MAX_UNIQUE_ATTEMPTS: u32 = 10_000;
    for counter in 0u32..MAX_UNIQUE_ATTEMPTS {
        let candidate_name = if counter == 0 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem} ({counter}).{ext}")
        };
        let candidate = dir.join(&candidate_name);
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(mut file) => {
                if let Err(err) = file.write_all(bytes).and_then(|_| file.sync_all()) {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err(format!(
                        "Failed to write generated Office file {}: {err}",
                        candidate.display()
                    ));
                }
                return Ok(candidate);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "Failed to create generated Office file {}: {err}",
                    candidate.display()
                ));
            }
        }
    }
    Err(format!(
        "Failed to allocate unique filename in {} after {MAX_UNIQUE_ATTEMPTS} attempts.",
        dir.display()
    ))
}

#[allow(clippy::too_many_arguments)]
fn persist_and_register_office_file(
    title: &str,
    format: &str,
    bytes: &[u8],
    collection_id: Option<&str>,
    target_path: Option<&str>,
    app: tauri::AppHandle,
    registry: State<'_, PdfRegistry>,
    database: State<'_, AppDatabase>,
) -> Result<PdfDocument, String> {
    let fmt = normalize_office_format(format)?;
    validate_generated_office_bytes(bytes)?;

    let dest_path = match target_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => {
            let validated = validate_explicit_save_path(explicit, fmt)?;
            if let Some(parent) = validated.parent() {
                fs::create_dir_all(parent).map_err(|err| {
                    format!(
                        "Failed to create destination folder {}: {err}",
                        parent.display()
                    )
                })?;
            }
            let watched_doc_id = crate::file_watch::find_watched_document_id_by_path(&app, &validated);
            if let Some(ref wid) = watched_doc_id {
                crate::file_watch::suppress_document_watch(&app, wid);
            }
            if let Err(err) = crate::office_edit::atomic_write_bytes(&validated, bytes, fmt) {
                if let Some(ref wid) = watched_doc_id {
                    crate::file_watch::clear_document_watch_suppression(&app, wid);
                }
                return Err(err);
            }
            if let Some(ref wid) = watched_doc_id {
                if let Ok((modified, file_size)) = crate::office_edit::file_metadata_stats(&validated)
                {
                    crate::file_watch::record_internal_write(&app, wid, file_size, modified);
                } else {
                    crate::file_watch::clear_document_watch_suppression(&app, wid);
                }
            }
            validated
        }
        None => {
            let dir = {
                let conn = database
                    .conn
                    .lock()
                    .map_err(|_| "SQLite lock was poisoned".to_string())?;
                resolve_deliverables_dir(&conn)?
            };
            create_unique_office_file_atomic(&dir, title, fmt, bytes)?
        }
    };

    let doc = crate::documents::build_document_for_path(
        &dest_path,
        crate::documents::KNOWLEDGE_ROOT_ID,
    )?
    .ok_or_else(|| {
        format!(
            "Failed to build document metadata for {}",
            dest_path.display()
        )
    })?;

    let existed_before: bool = {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        conn.query_row(
            "SELECT 1 FROM documents WHERE id = ?1 LIMIT 1",
            params![&doc.id],
            |_| Ok(true),
        )
        .optional()
        .map_err(|err| format!("Failed to check existing document: {err}"))?
        .unwrap_or(false)
    };

    let knowledge_root = PathBuf::from(crate::documents::KNOWLEDGE_ROOT_PATH);
    crate::documents::additive_upsert_documents(
        &database,
        crate::documents::KNOWLEDGE_ROOT_ID,
        &knowledge_root,
        &[doc.clone()],
    )?;

    let normalized_collection = collection_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let valid_collection = if let Some(cid) = &normalized_collection {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM collections WHERE id = ?1",
                params![cid],
                |row| row.get(0),
            )
            .unwrap_or(0);
        if exists > 0 {
            Some(cid.clone())
        } else {
            None
        }
    } else {
        None
    };

    if let Some(cid) = valid_collection.as_deref() {
        crate::documents::assign_collection(&database, &[doc.id.clone()], Some(cid))?;
    } else if !existed_before {
        let conn = database
            .conn
            .lock()
            .map_err(|_| "SQLite lock was poisoned".to_string())?;
        let pos = crate::documents::next_document_position(&conn, None)?;
        conn.execute(
            "UPDATE documents
             SET collection_id = NULL, position = ?2, updated_at = unixepoch()
             WHERE id = ?1",
            params![doc.id, pos],
        )
        .map_err(|err| format!("Failed to position unfiled deliverable: {err}"))?;
    }

    let registered_doc = crate::documents::load_document_by_id(&database, &doc.id)?.unwrap_or(doc);

    crate::documents::upsert_registry_paths(&registry, std::slice::from_ref(&registered_doc))?;
    let _ = crate::document_index::enqueue_document_reindex(registered_doc.id.clone(), app);

    Ok(registered_doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lumenfolio-export-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn xlsx_deliverable_roundtrips_through_office_extractor() {
        let dir = temp_dir("xlsx");
        let spec = XlsxDeliverableSpec {
            sheets: vec![XlsxDeliverableSheet {
                name: "Summary".to_string(),
                columns: vec!["Quarter".to_string(), "Revenue".to_string()],
                rows: vec![
                    vec![serde_json::json!("Q1"), serde_json::json!(120)],
                    vec![serde_json::json!("Q2"), serde_json::json!(180)],
                    vec![serde_json::json!("Total"), serde_json::json!("=SUM(B2:B3)")],
                ],
            }],
            sources: vec!["Annual Report 2025.pdf · p.4".to_string()],
        };

        let bytes = build_xlsx_deliverable_bytes(&spec).unwrap();
        validate_generated_office_bytes(&bytes).unwrap();
        let path = create_unique_office_file_atomic(&dir, "Q1-Q2 Summary", "xlsx", &bytes).unwrap();
        assert!(path.is_file());

        let blocks = crate::office::extract_office_blocks(&path, "xlsx").unwrap();
        let joined = blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Sheet: Summary"), "{joined}");
        assert!(joined.contains("Revenue: 120"), "{joined}");
        assert!(joined.contains("=SUM(B2:B3)"), "{joined}");
        assert!(joined.contains("Sheet: Sources"), "{joined}");
        assert!(joined.contains("Annual Report 2025.pdf"), "{joined}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn docx_deliverable_and_markdown_export_roundtrip() {
        let dir = temp_dir("docx");
        let spec = DocxDeliverableSpec {
            title: Some("Research Memo".to_string()),
            subtitle: Some("Prepared from [[Paper Alpha|Alpha (2025)]]".to_string()),
            sections: vec![DocxDeliverableSection {
                heading: Some("Key Findings".to_string()),
                level: Some(1),
                paragraphs: vec!["Throughput improved by **42%** across benchmarks.".to_string()],
                bullets: vec!["Zero regressions in `latency`".to_string()],
                table: Some(DocxDeliverableTable {
                    columns: vec!["Model".to_string(), "Score".to_string()],
                    rows: vec![vec![serde_json::json!("v2"), serde_json::json!(98.5)]],
                }),
                quote: Some("Evidence grounded in local index.".to_string()),
            }],
            references: vec!["Alpha (2025) §3".to_string()],
        };
        let bytes = build_docx_deliverable_bytes("Fallback", &spec).unwrap();
        let docx_path = create_unique_office_file_atomic(&dir, "Memo", "docx", &bytes).unwrap();
        let blocks = crate::office::extract_office_blocks(&docx_path, "docx").unwrap();
        let text: String = blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Research Memo"), "{text}");
        assert!(text.contains("Alpha (2025)"), "{text}");
        assert!(!text.contains("[["), "{text}");
        assert!(text.contains("42%"), "{text}");
        assert!(text.contains("98.5"), "{text}");
        assert!(text.contains("Evidence grounded"), "{text}");

        // Markdown note export with headings, tables, code block, quotes, and [[wikilinks]].
        let md = r#"# Weekly Sync

See [[Project Roadmap|the roadmap]] and [Spec](https://example.com) for **details** and `inline_code`.

> Blockquote line from [[Design Doc]].

- First bullet
  - Nested bullet
- [x] Completed task

1. Step one
2. Step two

| Col A | Col B |
|---|---|
| 10 | 20 |

```rust
fn main() {}
```
"#;
        let note_bytes = markdown_to_docx_bytes("Weekly Sync", md).unwrap();
        let note_path = create_unique_office_file_atomic(&dir, "Weekly Sync", "docx", &note_bytes).unwrap();
        let note_blocks = crate::office::extract_office_blocks(&note_path, "docx").unwrap();
        let note_text: String = note_blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(note_text.contains("the roadmap"), "{note_text}");
        assert!(note_text.contains("Design Doc"), "{note_text}");
        assert!(!note_text.contains("[["), "{note_text}");
        assert!(note_text.contains("fn main() {}"), "{note_text}");
        assert!(note_text.contains("Col A"), "{note_text}");
        assert!(note_text.contains("20"), "{note_text}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_create_increments_on_collision_and_blocks_traversal() {
        let dir = temp_dir("collision");
        let p1 = create_unique_office_file_atomic(&dir, "Report: Q1/Q2", "docx", b"PK\x03\x04a")
            .unwrap();
        let p2 = create_unique_office_file_atomic(&dir, "Report: Q1/Q2", "docx", b"PK\x03\x04b")
            .unwrap();
        let p3 = create_unique_office_file_atomic(&dir, "Report: Q1/Q2", "docx", b"PK\x03\x04c")
            .unwrap();
        assert_eq!(p1.file_name().unwrap().to_str().unwrap(), "Report- Q1-Q2.docx");
        assert_eq!(
            p2.file_name().unwrap().to_str().unwrap(),
            "Report- Q1-Q2 (1).docx"
        );
        assert_eq!(
            p3.file_name().unwrap().to_str().unwrap(),
            "Report- Q1-Q2 (2).docx"
        );
        assert_eq!(fs::read(&p1).unwrap(), b"PK\x03\x04a");
        assert_eq!(fs::read(&p2).unwrap(), b"PK\x03\x04b");

        assert!(validate_explicit_save_path("relative/out.docx", "docx").is_err());
        assert!(validate_explicit_save_path("/tmp/../etc/out.docx", "docx").is_err());
        assert!(validate_explicit_save_path("/tmp/out.exe", "docx").is_err());
        assert!(validate_generated_office_bytes(b"not-a-zip").is_err());
        assert!(normalize_office_format("exe").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deliverables_dir_setting_and_knowledge_root_position_contract() {
        let dir = temp_dir("db-contract");
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE workspace_roots (id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, name TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, last_opened_at INTEGER NOT NULL);
             CREATE TABLE documents (id TEXT PRIMARY KEY, workspace_root_id TEXT NOT NULL, path TEXT NOT NULL UNIQUE, title TEXT NOT NULL, short_title TEXT NOT NULL, file_size INTEGER NOT NULL, modified INTEGER NOT NULL, page_count INTEGER NOT NULL DEFAULT 0, last_page INTEGER NOT NULL DEFAULT 1, content_type TEXT NOT NULL DEFAULT 'pdf', collection_id TEXT, position INTEGER NOT NULL DEFAULT 0, index_status TEXT NOT NULL DEFAULT 'pending', index_version INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, last_opened_at INTEGER NOT NULL);",
        )
        .unwrap();

        // Default deliverables dir resolves under ~/Documents/Lumenfolio/Deliverables or ~/Lumenfolio/Deliverables.
        let default_dir = resolve_deliverables_dir(&conn).unwrap();
        assert!(default_dir.ends_with(Path::new("Lumenfolio").join("Deliverables")));

        // Custom deliverables dir overrides default.
        crate::save_app_setting(&conn, DELIVERABLES_DIR_SETTING, &dir.to_string_lossy()).unwrap();
        assert_eq!(resolve_deliverables_dir(&conn).unwrap(), dir);

        // Knowledge root stays lumenfolio://knowledge while unfiled deliverables append at next_document_position.
        conn.execute(
            "INSERT INTO workspace_roots (id, path, name, created_at, updated_at, last_opened_at)
             VALUES (?1, ?2, 'Knowledge Base', 0, 0, 0)",
            params![
                crate::documents::KNOWLEDGE_ROOT_ID,
                crate::documents::KNOWLEDGE_ROOT_PATH
            ],
        )
        .unwrap();
        let p1 = create_unique_office_file_atomic(&dir, "First", "xlsx", b"PK\x03\x04one").unwrap();
        let d1 = crate::documents::build_document_for_path(&p1, crate::documents::KNOWLEDGE_ROOT_ID)
            .unwrap()
            .unwrap();
        assert_eq!(d1.content_type, "xlsx");
        conn.execute(
            "INSERT INTO documents (id, workspace_root_id, path, title, short_title, file_size, modified, content_type, collection_id, position, created_at, updated_at, last_opened_at)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, NULL, 4, 0, 0, 0)",
            params![d1.id, d1.workspace_root_id, d1.path, d1.title, d1.size, d1.modified, d1.content_type],
        )
        .unwrap();

        let next_pos = crate::documents::next_document_position(&conn, None).unwrap();
        assert_eq!(next_pos, 5);

        let root_path: String = conn
            .query_row(
                "SELECT path FROM workspace_roots WHERE id = ?1",
                params![crate::documents::KNOWLEDGE_ROOT_ID],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(root_path, crate::documents::KNOWLEDGE_ROOT_PATH);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deliverable_specs_tolerate_null_arrays_and_sources_alias() {
        let xlsx: XlsxDeliverableSpec = serde_json::from_str(
            r#"{"sheets":[{"name":"Summary","columns":null,"rows":null}],"sources":null}"#,
        )
        .unwrap();
        assert_eq!(xlsx.sheets.len(), 1);
        assert!(xlsx.sheets[0].columns.is_empty());
        assert!(xlsx.sources.is_empty());

        let docx: DocxDeliverableSpec = serde_json::from_str(
            r#"{"title":"Brief","sections":[{"heading":"H1","paragraphs":null,"bullets":null,"table":{"columns":null,"rows":null}}],"sources":["a.pdf"]}"#,
        )
        .unwrap();
        assert_eq!(docx.references, vec!["a.pdf"]);
        assert!(docx.sections[0].paragraphs.is_empty());
        assert!(docx.sections[0].bullets.is_empty());
        assert!(docx.sections[0].table.as_ref().unwrap().rows.is_empty());
    }

    #[test]
    fn markdown_helpers_handle_pipes_wikilinks_images_parens_code_and_tabs() {
        assert_eq!(
            split_markdown_table_row("| [[Paper|Alias]] | a\\|b | `x|y` |"),
            vec!["[[Paper|Alias]]", "a|b", "`x|y`"]
        );

        assert_eq!(
            strip_wikilinks(
                "`[[Raw|Keep]]` & [Wiki](https://en.wikipedia.org/wiki/Rust_(lang)) & ![pic](https://x/img_(1).png)"
            ),
            "`[[Raw|Keep]]` & Wiki & pic"
        );

        assert_eq!(parse_unordered_list_item("\t- Nested item"), Some((1, "Nested item")));
        assert_eq!(parse_ordered_list_item("\t\t2. Sub step"), Some((2, 2, "Sub step")));

        let docx = markdown_to_docx_bytes(
            "Title",
            "See `[[literal|keep]]` and ![alt](https://x.com/a_(1).png) and *italic **stay** here*.\n\n\t- Tab item\n\n| Col | Expr |\n| --- | --- |\n| [[Note|Shown]] | `a|b` \\| ok |\n",
        )
        .unwrap();
        assert!(docx.starts_with(ZIP_MAGIC));
    }
}
