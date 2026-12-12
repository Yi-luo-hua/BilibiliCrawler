//! Atomic on-disk run persistence (`analysis-runs/<run_id>/`) with Windows Defender
//! rename retries, streaming JSON writes, secret scrubbing, and pure-Rust PNG validation.

use crate::comment_codec::{deserialize_comments_for_encoding, serialize_comments_for_encoding};
use crate::credentials::{scrub, scrub_json_value};
use crate::exporter::{
    CommentExportProfile, CsvExporter, COMMENT_COLUMN_MAPPING, DEFAULT_COMMENT_COLUMNS,
};
use crate::models::{Comment, ErrorCode, RunStatus, ServiceError, TaskKind};
use crate::paths::{agent_runs_root, random_hex};
use crate::platform::{CommentEncoding, Platform};
use base64::Engine;
use chrono::{Local, NaiveDateTime};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::thread;
use std::time::Duration;

pub const MANIFEST_NAME: &str = "manifest.json";
pub const COMMENTS_JSON: &str = "comments.json";
pub const COMMENTS_CSV: &str = "comments.csv";
pub const ANALYSIS_JSON: &str = "analysis.json";
pub const REPORT_MD: &str = "report.md";
pub const ASSETS_DIR: &str = "assets";
pub const ARCHIVE_DIR: &str = "archive";
pub const ATTEMPTS_DIR: &str = "analysis-attempts";

pub const ANALYSIS_KEYS: &[&str] = &["analysis_json", "report_markdown", "word_cloud_image"];

#[cfg(windows)]
pub const WINDOWS_DIRECTORY_RENAME_DELAYS_MS: &[u64] = &[50, 100, 200, 400, 800];
#[cfg(not(windows))]
pub const WINDOWS_DIRECTORY_RENAME_DELAYS_MS: &[u64] = &[];

const SECRET_KEYS: &[&str] = &[
    "api_key",
    "apikey",
    "key",
    "token",
    "secret",
    "password",
    "llm_config",
    "credentials",
];

// Matches Pillow's default decompression bomb ceiling (~179M pixels).
const MAX_PNG_PIXELS: u64 = 178_956_970;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

static RUN_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{8}-[0-9]{6}-[0-9a-f]{8}$").unwrap());
static ATTEMPT_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:task|legacy)-[0-9]{8}-[0-9]{6}-[0-9a-f]{8}$").unwrap());
static DEAD_WORD_CLOUD_LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[[^\]]*\]\(assets/word_cloud\.(?:png|svg)\)\r?\n?").unwrap());

/// Generate a fresh sortable run identifier (`YYYYMMDD-HHMMSS-<8 hex>`).
pub fn new_run_id() -> String {
    format!("{}-{}", Local::now().format("%Y%m%d-%H%M%S"), random_hex(4))
}

/// Drop anything credential-shaped before it can reach `manifest.json`.
pub fn sanitize_params(params: &Value) -> Value {
    match params {
        Value::Object(map) => {
            let mut clean = Map::new();
            for (key, value) in map {
                let lowered = key.trim().to_ascii_lowercase();
                if SECRET_KEYS.contains(&lowered.as_str()) {
                    continue;
                }
                let next_val = if value.is_object() {
                    sanitize_params(value)
                } else {
                    value.clone()
                };
                clean.insert(key.clone(), next_val);
            }
            Value::Object(clean)
        }
        _ => Value::Object(Map::new()),
    }
}

/// Pure-Rust IEEE CRC-32 calculation for PNG chunk verification (zero external deps).
fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Pure-Rust PNG magic signature, IHDR header, chunk framing, decompression-bomb, and CRC-32 validator.
pub fn validate_png_bytes(raw: &[u8]) -> bool {
    if raw.len() < 8 + 25 + 12 {
        return false;
    }
    if raw[..8] != PNG_SIGNATURE {
        return false;
    }

    let mut offset = 8usize;
    let mut seen_ihdr = false;
    let mut seen_idat = false;
    let mut seen_iend = false;

    while offset + 12 <= raw.len() {
        let len = u32::from_be_bytes([
            raw[offset],
            raw[offset + 1],
            raw[offset + 2],
            raw[offset + 3],
        ]) as usize;
        let chunk_type = &raw[offset + 4..offset + 8];
        let data_start = offset + 8;
        let Some(data_end) = data_start.checked_add(len) else {
            return false;
        };
        let Some(crc_end) = data_end.checked_add(4) else {
            return false;
        };
        if crc_end > raw.len() {
            return false;
        }

        let stored_crc = u32::from_be_bytes([
            raw[data_end],
            raw[data_end + 1],
            raw[data_end + 2],
            raw[data_end + 3],
        ]);
        let computed_crc = crc32_ieee(&raw[offset + 4..data_end]);
        if stored_crc != computed_crc {
            return false;
        }

        let data = &raw[data_start..data_end];
        if !seen_ihdr {
            if chunk_type != b"IHDR" || len != 13 {
                return false;
            }
            let width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
            let height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
            let bit_depth = data[8];
            let color_type = data[9];
            let compression = data[10];
            let filter = data[11];
            let interlace = data[12];
            if width == 0 || height == 0 {
                return false;
            }
            if (width as u64).saturating_mul(height as u64) > MAX_PNG_PIXELS {
                return false;
            }
            let valid_bit_depth = matches!(bit_depth, 1 | 2 | 4 | 8 | 16);
            let valid_color_type = matches!(color_type, 0 | 2 | 3 | 4 | 6);
            if !valid_bit_depth || !valid_color_type || compression != 0 || filter != 0 || interlace > 1 {
                return false;
            }
            seen_ihdr = true;
        } else if chunk_type == b"IDAT" {
            seen_idat = true;
        } else if chunk_type == b"IEND" {
            if len != 0 {
                return false;
            }
            seen_iend = true;
            break;
        }

        offset = crc_end;
    }

    seen_ihdr && seen_idat && seen_iend
}

fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(stripped) = text.strip_prefix(r"\\?\") {
            if !stripped.starts_with("UNC\\") {
                return PathBuf::from(stripped);
            }
        }
    }
    path
}

fn is_retryable_windows_sharing_error(err: &io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(err.raw_os_error(), Some(5) | Some(32))
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

/// Atomically publish a staged directory, tolerating transient Windows Defender sharing locks.
pub fn publish_directory(source: &Path, destination: &Path) -> io::Result<()> {
    let mut delays = WINDOWS_DIRECTORY_RENAME_DELAYS_MS.iter().copied();
    loop {
        match fs::rename(source, destination) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = is_retryable_windows_sharing_error(&err)
                    && source.is_dir()
                    && !destination.exists();
                if retryable {
                    if let Some(delay_ms) = delays.next() {
                        thread::sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                }
                return Err(err);
            }
        }
    }
}

fn atomic_replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    let mut delays = WINDOWS_DIRECTORY_RENAME_DELAYS_MS.iter().copied();
    loop {
        match fs::rename(source, destination) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = is_retryable_windows_sharing_error(&err) && source.is_file();
                if retryable {
                    if let Some(delay_ms) = delays.next() {
                        thread::sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                }
                return Err(err);
            }
        }
    }
}

fn create_sibling_temp_file(path: &Path) -> io::Result<(File, PathBuf)> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    for _ in 0..32 {
        let candidate = parent.join(format!(".{name}.{}.tmp", random_hex(6)));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((file, candidate)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique temp file",
    ))
}

fn create_temp_subdir(parent: &Path, prefix: &str) -> io::Result<PathBuf> {
    for _ in 0..32 {
        let candidate = parent.join(format!("{prefix}{}", random_hex(6)));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique staging directory",
    ))
}

/// Write bytes atomically via sibling temp file + fsync + rename.
pub fn atomic_write_bytes(path: &Path, payload: &[u8]) -> io::Result<()> {
    let (mut file, temp_path) = create_sibling_temp_file(path)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(payload)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    if let Err(err) = atomic_replace_file(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    Ok(())
}

/// Write UTF-8 text atomically via sibling temp file + fsync + rename.
pub fn atomic_write_text(path: &Path, text: &str) -> io::Result<()> {
    atomic_write_bytes(path, text.as_bytes())
}

/// Stream-serialize any [`Serialize`] value directly to a sibling temp file without deepcopy or
/// giant intermediate JSON strings, then fsync and atomically rename.
pub fn atomic_dump_json_stream<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<()> {
    let (file, temp_path) = create_sibling_temp_file(path)?;
    let write_res = (|| -> io::Result<()> {
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, value)
            .map_err(|err| io::Error::other(err.to_string()))?;
        writer.flush()?;
        let file = writer
            .into_inner()
            .map_err(|err| io::Error::other(err.to_string()))?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    if let Err(err) = atomic_replace_file(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    Ok(())
}

/// Stream-serialize a JSON [`Value`], optionally scrubbing secrets first.
pub fn atomic_dump_json_value(
    path: &Path,
    value: &Value,
    scrub_secrets: bool,
) -> io::Result<()> {
    if scrub_secrets {
        let cleaned = scrub_json_value(value);
        atomic_dump_json_stream(path, &cleaned)
    } else {
        atomic_dump_json_stream(path, value)
    }
}

fn io_err_to_service(err: io::Error, context: &str) -> ServiceError {
    ServiceError::new(
        ErrorCode::InvalidInput,
        format!("{context}: {}", scrub(&err.to_string())),
    )
}

/// On-disk run persistence manager (`analysis-runs/<run_id>/`).
#[derive(Debug, Clone)]
pub struct RunStore {
    root: PathBuf,
}

impl RunStore {
    /// Open or initialize a `RunStore` at `root` (defaults to [`agent_runs_root()`]).
    pub fn new(root: Option<PathBuf>) -> Result<Self, ServiceError> {
        let raw_root = root.unwrap_or_else(agent_runs_root);
        fs::create_dir_all(&raw_root)
            .map_err(|err| io_err_to_service(err, "无法创建运行目录根路径"))?;
        let canonical = fs::canonicalize(&raw_root).unwrap_or(raw_root);
        let clean_root = strip_windows_verbatim_prefix(canonical);
        Ok(Self { root: clean_root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    // -- path safety -------------------------------------------------------

    /// Resolve a run directory with dual containment checks (regex + parent containment).
    pub fn run_dir(&self, run_id: &str, create: bool) -> Result<PathBuf, ServiceError> {
        let candidate_id = run_id.trim();
        if !RUN_ID_RE.is_match(candidate_id) {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("run_id 格式不合法: {candidate_id:?}"),
            ));
        }
        let path = self.root.join(candidate_id);
        if path.parent() != Some(self.root.as_path()) {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("run_id 越界: {candidate_id:?}"),
            ));
        }
        if create {
            fs::create_dir_all(&path)
                .map_err(|err| io_err_to_service(err, "创建 run 目录失败"))?;
        } else if !path.is_dir() {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("找不到 run: {candidate_id}"),
            ));
        }
        if let (Ok(canon_root), Ok(canon_path)) =
            (fs::canonicalize(&self.root), fs::canonicalize(&path))
        {
            if !canon_path.starts_with(&canon_root) || canon_path == canon_root {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    format!("run_id 越界: {candidate_id:?}"),
                ));
            }
        }
        Ok(path)
    }

    // -- manifest ----------------------------------------------------------

    /// Initialize a new run directory and write its initial `manifest.json`.
    pub fn create_run(
        &self,
        run_id: &str,
        kind: TaskKind,
        params: &Value,
    ) -> Result<PathBuf, ServiceError> {
        let path = self.run_dir(run_id, true)?;
        let now = Local::now().format("%Y-%m-%d %H:%M:%S%.6f").to_string();
        let manifest = json!({
            "run_id": run_id,
            "kind": kind.as_str(),
            "status": RunStatus::QUEUED,
            "stage": "",
            "created_at": now,
            "params": sanitize_params(params),
            "counts": {},
            "artifacts": {},
            "warnings": [],
            "error": Value::Null,
            "error_code": Value::Null,
        });
        self.write_manifest(run_id, &manifest)?;
        Ok(path)
    }

    /// Atomically write `manifest.json` with secret scrubbing, param sanitization, and relative artifact paths.
    pub fn write_manifest(&self, run_id: &str, manifest: &Value) -> Result<(), ServiceError> {
        let dir = self.run_dir(run_id, true)?;
        let path = dir.join(MANIFEST_NAME);
        let mut payload = manifest
            .as_object()
            .cloned()
            .unwrap_or_default();
        payload.insert(
            "updated_at".to_string(),
            Value::String(Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
        );
        let raw_params = payload
            .get("params")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        payload.insert("params".to_string(), sanitize_params(&raw_params));

        let raw_artifacts = payload
            .get("artifacts")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        payload.insert(
            "artifacts".to_string(),
            self.relative_artifacts_value(&dir, &raw_artifacts),
        );

        if let Some(Value::Object(current)) = payload.get_mut("current_analysis") {
            let cur_arts = current
                .get("artifacts")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            current.insert(
                "artifacts".to_string(),
                self.relative_artifacts_value(&dir, &cur_arts),
            );
        }

        if let Some(Value::Array(attempts)) = payload.get_mut("analysis_attempts") {
            for record in attempts.iter_mut() {
                if let Some(obj) = record.as_object_mut() {
                    let rec_arts = obj
                        .get("artifacts")
                        .cloned()
                        .unwrap_or_else(|| Value::Object(Map::new()));
                    obj.insert(
                        "artifacts".to_string(),
                        self.relative_artifacts_value(&dir, &rec_arts),
                    );
                }
            }
        }

        let scrubbed = scrub_json_value(&Value::Object(payload));
        let rendered = serde_json::to_string_pretty(&scrubbed)
            .map_err(|err| ServiceError::new(ErrorCode::InvalidInput, err.to_string()))?;
        atomic_write_text(&path, &rendered)
            .map_err(|err| io_err_to_service(err, "写入 manifest 失败"))?;
        Ok(())
    }

    fn relative_artifacts_value(&self, base: &Path, artifacts: &Value) -> Value {
        let Some(map) = artifacts.as_object() else {
            return Value::Object(Map::new());
        };
        let mut relative = Map::with_capacity(map.len());
        for (key, value) in map {
            let text = match value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let candidate = Path::new(&text);
            let stored = if candidate.is_absolute() {
                match candidate.strip_prefix(base) {
                    Ok(rel) => rel.to_string_lossy().to_string(),
                    Err(_) => text,
                }
            } else {
                text
            };
            relative.insert(key.clone(), Value::String(stored));
        }
        Value::Object(relative)
    }

    /// Read and parse `manifest.json` for `run_id`.
    pub fn read_manifest(&self, run_id: &str) -> Result<Value, ServiceError> {
        let path = self.run_dir(run_id, false)?.join(MANIFEST_NAME);
        if !path.is_file() {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run 缺少 manifest: {run_id}"),
            ));
        }
        let raw = fs::read_to_string(&path).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run manifest 无法读取: {run_id}"))
        })?;
        let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run manifest 无法读取: {run_id}"))
        })?;
        if !parsed.is_object() {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run manifest 无法读取: {run_id}"),
            ));
        }
        Ok(parsed)
    }

    /// Merge `changes` into `manifest.json` and persist atomically.
    pub fn update_manifest(
        &self,
        run_id: &str,
        changes: Map<String, Value>,
    ) -> Result<Value, ServiceError> {
        let mut manifest = self.read_manifest(run_id)?;
        if let Some(obj) = manifest.as_object_mut() {
            for (k, v) in changes {
                obj.insert(k, v);
            }
        }
        self.write_manifest(run_id, &manifest)?;
        Ok(manifest)
    }

    // -- comments ----------------------------------------------------------

    fn export_comments_csv_atomic(
        &self,
        dir: &Path,
        comments: &[Comment],
        profile: CommentExportProfile,
        artifacts: &mut BTreeMap<String, String>,
    ) -> Result<(), ServiceError> {
        let csv_path = dir.join(COMMENTS_CSV);
        let (tmp_file, temp_path) = create_sibling_temp_file(&csv_path)
            .map_err(|err| io_err_to_service(err, "创建临时 CSV 文件失败"))?;
        drop(tmp_file);
        let export_res = CsvExporter::export_comments_with_profile(comments, &temp_path, profile, false);
        match export_res {
            Ok(true) => {
                if let Err(err) = atomic_replace_file(&temp_path, &csv_path) {
                    let _ = fs::remove_file(&temp_path);
                    return Err(io_err_to_service(err, "提交 comments.csv 失败"));
                }
                artifacts.insert(
                    "comments_csv".to_string(),
                    csv_path.to_string_lossy().to_string(),
                );
            }
            _ => {
                let _ = fs::remove_file(&temp_path);
            }
        }
        Ok(())
    }

    /// Stream-write `comments.json` (no full-list deepcopy) and atomically export `comments.csv`.
    pub fn save_comments(
        &self,
        run_id: &str,
        comments: &[Comment],
    ) -> Result<BTreeMap<String, String>, ServiceError> {
        let dir = self.run_dir(run_id, true)?;
        let json_path = dir.join(COMMENTS_JSON);
        atomic_dump_json_stream(&json_path, comments)
            .map_err(|err| io_err_to_service(err, "写入 comments.json 失败"))?;

        let mut artifacts = BTreeMap::new();
        artifacts.insert(
            "comments_json".to_string(),
            json_path.to_string_lossy().to_string(),
        );
        self.export_comments_csv_atomic(
            &dir,
            comments,
            CommentExportProfile::BilibiliLegacy,
            &mut artifacts,
        )?;
        Ok(artifacts)
    }

    /// Persist comments using the specified [`CommentEncoding`] and platform CSV profile.
    ///
    /// Keeps existing `schema_version == 2` untouched while recording `comment_encoding`/`platform`
    /// metadata in `manifest.json` when using [`CommentEncoding::DouyinV1`].
    pub fn save_platform_comments(
        &self,
        run_id: &str,
        encoding: CommentEncoding,
        comments: &[Comment],
    ) -> Result<BTreeMap<String, String>, ServiceError> {
        match encoding {
            CommentEncoding::BilibiliV1 => {
                let artifacts = self.save_comments(run_id, comments)?;
                let dir = self.run_dir(run_id, false)?;
                if dir.join(MANIFEST_NAME).is_file() {
                    let manifest = self.read_manifest(run_id)?;
                    if detect_comment_encoding(&manifest) == CommentEncoding::DouyinV1 {
                        let mut changes = Map::new();
                        changes.insert(
                            "platform".to_string(),
                            Value::String(Platform::Bilibili.as_str().to_string()),
                        );
                        changes.insert(
                            "comment_encoding".to_string(),
                            Value::String(CommentEncoding::BilibiliV1.as_str().to_string()),
                        );
                        self.update_manifest(run_id, changes)?;
                    }
                }
                Ok(artifacts)
            }
            CommentEncoding::DouyinV1 => {
                let dir = self.run_dir(run_id, true)?;
                let encoded = serialize_comments_for_encoding(encoding, comments)?;
                let json_path = dir.join(COMMENTS_JSON);
                atomic_dump_json_stream(&json_path, &encoded)
                    .map_err(|err| io_err_to_service(err, "写入 comments.json 失败"))?;

                let mut artifacts = BTreeMap::new();
                artifacts.insert(
                    "comments_json".to_string(),
                    json_path.to_string_lossy().to_string(),
                );
                self.export_comments_csv_atomic(
                    &dir,
                    comments,
                    CommentExportProfile::Douyin,
                    &mut artifacts,
                )?;

                if dir.join(MANIFEST_NAME).is_file() {
                    let mut changes = Map::new();
                    changes.insert(
                        "platform".to_string(),
                        Value::String(Platform::Douyin.as_str().to_string()),
                    );
                    changes.insert(
                        "comment_encoding".to_string(),
                        Value::String(CommentEncoding::DouyinV1.as_str().to_string()),
                    );
                    self.update_manifest(run_id, changes)?;
                } else {
                    let manifest = json!({
                        "run_id": run_id,
                        "platform": Platform::Douyin.as_str(),
                        "comment_encoding": CommentEncoding::DouyinV1.as_str(),
                        "counts": {},
                        "artifacts": {},
                        "warnings": [],
                    });
                    self.write_manifest(run_id, &manifest)?;
                }

                Ok(artifacts)
            }
        }
    }

    /// Stream-write arbitrary JSON comment rows to `comments.json` and `comments.csv`.
    pub fn save_comments_raw(
        &self,
        run_id: &str,
        comments: &[Value],
    ) -> Result<BTreeMap<String, String>, ServiceError> {
        let dir = self.run_dir(run_id, true)?;
        let json_path = dir.join(COMMENTS_JSON);
        atomic_dump_json_stream(&json_path, comments)
            .map_err(|err| io_err_to_service(err, "写入 comments.json 失败"))?;

        let mut artifacts = BTreeMap::new();
        artifacts.insert(
            "comments_json".to_string(),
            json_path.to_string_lossy().to_string(),
        );

        let csv_path = dir.join(COMMENTS_CSV);
        let (tmp_file, temp_path) = create_sibling_temp_file(&csv_path)
            .map_err(|err| io_err_to_service(err, "创建临时 CSV 文件失败"))?;
        drop(tmp_file);
        let export_res = CsvExporter::export_json_rows(
            comments,
            &temp_path,
            Some(DEFAULT_COMMENT_COLUMNS),
            COMMENT_COLUMN_MAPPING,
            false,
        );
        match export_res {
            Ok(true) => {
                if let Err(err) = atomic_replace_file(&temp_path, &csv_path) {
                    let _ = fs::remove_file(&temp_path);
                    return Err(io_err_to_service(err, "提交 comments.csv 失败"));
                }
                artifacts.insert(
                    "comments_csv".to_string(),
                    csv_path.to_string_lossy().to_string(),
                );
            }
            _ => {
                let _ = fs::remove_file(&temp_path);
            }
        }
        Ok(artifacts)
    }

    /// Load typed [`Comment`] records from `comments.json`.
    pub fn load_comments(&self, run_id: &str) -> Result<Vec<Comment>, ServiceError> {
        let json_path = self.run_dir(run_id, false)?.join(COMMENTS_JSON);
        if !json_path.is_file() {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 尚无评论数据，请先完成爬取"),
            ));
        }
        let raw = fs::read_to_string(&json_path).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run {run_id} 的评论数据损坏"))
        })?;
        let data: Value = serde_json::from_str(&raw).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run {run_id} 的评论数据损坏"))
        })?;
        if !data.is_array() {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 的评论数据格式异常"),
            ));
        }
        serde_json::from_value(data).map_err(|_| {
            ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 的评论数据格式异常"),
            )
        })
    }

    /// Load typed [`Comment`] records using the run's manifest `comment_encoding`/`platform`
    /// metadata (defaulting to [`CommentEncoding::BilibiliV1`]).
    pub fn load_platform_comments(&self, run_id: &str) -> Result<Vec<Comment>, ServiceError> {
        let dir = self.run_dir(run_id, false)?;
        let encoding = if dir.join(MANIFEST_NAME).is_file() {
            let manifest = self.read_manifest(run_id)?;
            detect_comment_encoding(&manifest)
        } else {
            CommentEncoding::BilibiliV1
        };

        let json_path = dir.join(COMMENTS_JSON);
        if !json_path.is_file() {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 尚无评论数据，请先完成爬取"),
            ));
        }
        let raw = fs::read_to_string(&json_path).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run {run_id} 的评论数据损坏"))
        })?;
        let data: Value = serde_json::from_str(&raw).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run {run_id} 的评论数据损坏"))
        })?;
        deserialize_comments_for_encoding(encoding, &data)
    }

    /// Load raw JSON comment array from `comments.json`.
    pub fn load_comments_raw(&self, run_id: &str) -> Result<Vec<Value>, ServiceError> {
        let json_path = self.run_dir(run_id, false)?.join(COMMENTS_JSON);
        if !json_path.is_file() {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 尚无评论数据，请先完成爬取"),
            ));
        }
        let raw = fs::read_to_string(&json_path).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run {run_id} 的评论数据损坏"))
        })?;
        let data: Value = serde_json::from_str(&raw).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run {run_id} 的评论数据损坏"))
        })?;
        match data {
            Value::Array(items) => Ok(items),
            _ => Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 的评论数据格式异常"),
            )),
        }
    }

    // -- analysis ----------------------------------------------------------

    fn attempt_dir(&self, run_id: &str, attempt_id: &str) -> Result<PathBuf, ServiceError> {
        if !ATTEMPT_ID_RE.is_match(attempt_id) {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                "analysis attempt_id 格式不合法",
            ));
        }
        let root = self.run_dir(run_id, false)?;
        let path = root.join(ATTEMPTS_DIR).join(attempt_id);
        if !path.starts_with(&root) {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                "analysis attempt_id 越界",
            ));
        }
        Ok(path)
    }

    /// Persist analysis artifacts (`analysis.json`, `report.md`, optional `assets/word_cloud.png`).
    ///
    /// Supports both direct legacy writes and schema v2 versioned `analysis-attempts/<attempt_id>/`.
    pub fn save_analysis(
        &self,
        run_id: &str,
        result: &Value,
        mut warnings: Option<&mut Vec<String>>,
        attempt_id: Option<&str>,
    ) -> Result<BTreeMap<String, String>, ServiceError> {
        let dir = self.run_dir(run_id, true)?;
        if attempt_id.is_none() && dir.join(MANIFEST_NAME).is_file() {
            let manifest = self.read_manifest(run_id)?;
            if manifest.get("schema_version").and_then(Value::as_i64) == Some(2) {
                let started = Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string();
                let generated_id = format!("task-{}", new_run_id());
                let mut local_warnings: Vec<String> = warnings
                    .as_ref()
                    .map(|w| (*w).clone())
                    .unwrap_or_default();
                let artifacts = self.save_analysis_inner(
                    run_id,
                    result,
                    Some(&mut local_warnings),
                    Some(&generated_id),
                )?;
                let attempt = json!({
                    "attempt_id": generated_id,
                    "started_at": started,
                    "finished_at": Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string(),
                    "status": RunStatus::COMPLETED,
                    "stage": "分析完成",
                    "artifacts": artifacts,
                    "counts": manifest.get("counts").cloned().unwrap_or_else(|| json!({})),
                    "summary": scrub(result.get("summary").and_then(Value::as_str).unwrap_or_default()),
                    "warnings": local_warnings,
                    "error": Value::Null,
                    "error_code": Value::Null,
                });
                self.update_analysis_attempt(run_id, &attempt, None)?;
                let alias_warnings =
                    self.refresh_analysis_aliases(run_id, &generated_id, &artifacts);
                if let Some(ref mut out_w) = warnings {
                    out_w.clear();
                    out_w.extend(local_warnings);
                    out_w.extend(alias_warnings);
                }
                return Ok(artifacts);
            }
        }
        self.save_analysis_inner(run_id, result, warnings, attempt_id)
    }

    fn save_analysis_inner(
        &self,
        run_id: &str,
        result: &Value,
        warnings: Option<&mut Vec<String>>,
        attempt_id: Option<&str>,
    ) -> Result<BTreeMap<String, String>, ServiceError> {
        let dir = self.run_dir(run_id, true)?;
        let destination = match attempt_id {
            Some(aid) => self.attempt_dir(run_id, aid)?,
            None => dir.clone(),
        };
        let stage = create_temp_subdir(&dir, ".analysis-stage-")
            .map_err(|err| io_err_to_service(err, "创建分析暂存目录失败"))?;

        let outcome = (|| -> Result<BTreeMap<String, String>, ServiceError> {
            let mut payload = result.as_object().cloned().unwrap_or_default();
            let mut artifacts = BTreeMap::new();

            let (staged_image, image_filename, decode_failed) =
                extract_word_cloud(&stage, &mut payload)?;
            if !staged_image.is_empty() {
                let final_image = destination.join(ASSETS_DIR).join(image_filename);
                let final_str = final_image.to_string_lossy().to_string();
                payload.insert(
                    "word_cloud_image".to_string(),
                    Value::String(final_str.clone()),
                );
                artifacts.insert("word_cloud_image".to_string(), final_str);
            } else if decode_failed {
                if let Some(w) = warnings {
                    w.push(format!("词云图片解析失败，未写入 assets/{image_filename}。"));
                }
            }

            let mut report = payload
                .remove("report_markdown")
                .and_then(|v| match v {
                    Value::String(s) => Some(s),
                    Value::Null => None,
                    other => Some(other.to_string()),
                })
                .unwrap_or_default();

            if decode_failed {
                report = DEAD_WORD_CLOUD_LINK_RE.replace_all(&report, "").into_owned();
            }

            if !report.is_empty() {
                atomic_write_text(&stage.join(REPORT_MD), &scrub(&report))
                    .map_err(|err| io_err_to_service(err, "写入 report.md 失败"))?;
                artifacts.insert(
                    "report_markdown".to_string(),
                    destination.join(REPORT_MD).to_string_lossy().to_string(),
                );
            }

            atomic_dump_json_value(&stage.join(ANALYSIS_JSON), &Value::Object(payload), true)
                .map_err(|err| io_err_to_service(err, "写入 analysis.json 失败"))?;
            artifacts.insert(
                "analysis_json".to_string(),
                destination
                    .join(ANALYSIS_JSON)
                    .to_string_lossy()
                    .to_string(),
            );

            if attempt_id.is_some() {
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|err| io_err_to_service(err, "创建 attempts 目录失败"))?;
                }
                if destination.exists() {
                    return Err(ServiceError::new(
                        ErrorCode::InvalidInput,
                        "analysis attempt 已保存，不允许覆盖",
                    ));
                }
                publish_directory(&stage, &destination)
                    .map_err(|err| io_err_to_service(err, "发布 analysis attempt 失败"))?;
            } else {
                commit_staged_analysis(&dir, &stage)
                    .map_err(|err| io_err_to_service(err, "提交分析产物失败"))?;
            }
            Ok(artifacts)
        })();

        if stage.exists() {
            let _ = fs::remove_dir_all(&stage);
        }
        outcome
    }

    fn resolve_analysis_artifacts(
        &self,
        run_id: &str,
        artifacts: &Map<String, Value>,
    ) -> Result<BTreeMap<String, String>, ServiceError> {
        let root = self.run_dir(run_id, false)?;
        let canon_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        let norm_root = normalize_lexical(&root).unwrap_or_else(|| root.clone());
        let mut resolved = BTreeMap::new();
        for &key in ANALYSIS_KEYS {
            let Some(raw) = artifacts.get(key) else {
                continue;
            };
            let raw_str = match raw {
                Value::String(s) => s.as_str(),
                _ => continue,
            };
            let raw_path = strip_windows_verbatim_prefix(PathBuf::from(raw_str));
            let joined = root.join(&raw_path);
            let Some(norm_target) = normalize_lexical(&joined) else {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    "analysis artifact 路径越界",
                ));
            };
            if !norm_target.starts_with(&norm_root) || norm_target == norm_root {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    "analysis artifact 路径越界",
                ));
            }
            if !joined.is_file() {
                return Err(ServiceError::new(
                    ErrorCode::NotFound,
                    "analysis artifact 缺失，不能读取完整版本",
                ));
            }
            let canon_target = fs::canonicalize(&joined).map_err(|_| {
                ServiceError::new(ErrorCode::NotFound, "analysis artifact 缺失，不能读取完整版本")
            })?;
            if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    "analysis artifact 路径越界",
                ));
            }
            resolved.insert(
                key.to_string(),
                strip_windows_verbatim_prefix(canon_target)
                    .to_string_lossy()
                    .to_string(),
            );
        }
        Ok(resolved)
    }

    fn legacy_analysis(&self, run_id: &str, manifest: &Value) -> Option<Value> {
        let dir = self.run_dir(run_id, false).ok()?;
        if manifest.get("schema_version").and_then(Value::as_i64) == Some(2)
            || manifest.get("status").and_then(Value::as_str) != Some(RunStatus::COMPLETED)
            || !dir.join(ANALYSIS_JSON).is_file()
        {
            return None;
        }
        let raw_json = fs::read_to_string(dir.join(ANALYSIS_JSON)).ok()?;
        let mut result = match serde_json::from_str::<Value>(&raw_json).ok()? {
            Value::Object(map) => map,
            _ => return None,
        };
        if dir.join(REPORT_MD).is_file() {
            let report = fs::read_to_string(dir.join(REPORT_MD)).ok()?;
            result.insert("report_markdown".to_string(), Value::String(report));
        }
        let wc_png = dir.join(ASSETS_DIR).join("word_cloud.png");
        let wc_svg = dir.join(ASSETS_DIR).join("word_cloud.svg");
        if wc_png.is_file() {
            let bytes = fs::read(&wc_png).ok()?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            result.insert(
                "word_cloud_image".to_string(),
                Value::String(format!("data:image/png;base64,{encoded}")),
            );
        } else if wc_svg.is_file() {
            let bytes = fs::read(&wc_svg).ok()?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            result.insert(
                "word_cloud_image".to_string(),
                Value::String(format!("data:image/svg+xml;base64,{encoded}")),
            );
        }

        let attempt_id = format!("legacy-{}", new_run_id());
        let summary = scrub(
            result
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        let artifacts = self
            .save_analysis_inner(run_id, &Value::Object(result), None, Some(&attempt_id))
            .ok()?;

        Some(json!({
            "attempt_id": attempt_id,
            "artifacts": artifacts,
            "counts": manifest.get("counts").cloned().unwrap_or_else(|| json!({})),
            "summary": summary,
            "finished_at": manifest.get("updated_at").and_then(Value::as_str).unwrap_or_default(),
            "warnings": manifest.get("warnings").cloned().unwrap_or_else(|| json!([])),
        }))
    }

    /// Atomically record an analysis attempt and promote `current_analysis` when completed.
    /// Returns `true` if the attempt is the effective `current_analysis` (or no current exists).
    pub fn update_analysis_attempt(
        &self,
        run_id: &str,
        attempt: &Value,
        extra_changes: Option<Map<String, Value>>,
    ) -> Result<bool, ServiceError> {
        let manifest = self.read_manifest(run_id)?;
        let mut current = manifest
            .get("current_analysis")
            .filter(|v| v.is_object())
            .cloned()
            .or_else(|| self.legacy_analysis(run_id, &manifest));

        let mut attempts: Vec<Value> = manifest
            .get("analysis_attempts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let attempt_id = attempt
            .get("attempt_id")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if let Some(existing) = attempts
            .iter_mut()
            .find(|prev| prev.get("attempt_id").and_then(Value::as_str) == Some(attempt_id))
        {
            *existing = attempt.clone();
        } else {
            attempts.push(attempt.clone());
        }

        let attempt_completed = attempt.get("status").and_then(Value::as_str)
            == Some(RunStatus::COMPLETED);
        let attempt_has_artifacts = attempt
            .get("artifacts")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty());

        if attempt_completed && attempt_has_artifacts {
            let mut promoted = Map::new();
            for key in [
                "attempt_id",
                "artifacts",
                "counts",
                "summary",
                "finished_at",
                "warnings",
            ] {
                if let Some(val) = attempt.get(key) {
                    promoted.insert(key.to_string(), val.clone());
                }
            }
            current = Some(Value::Object(promoted));
        }

        let mut changes = extra_changes.unwrap_or_default();
        if let Some(ref cur) = current {
            let mut merged_artifacts = Map::new();
            if let Some(existing_arts) = manifest.get("artifacts").and_then(Value::as_object) {
                for (k, v) in existing_arts {
                    if !ANALYSIS_KEYS.contains(&k.as_str()) {
                        merged_artifacts.insert(k.clone(), v.clone());
                    }
                }
            }
            if let Some(cur_arts) = cur.get("artifacts").and_then(Value::as_object) {
                for (k, v) in cur_arts {
                    merged_artifacts.insert(k.clone(), v.clone());
                }
            }
            changes.insert(
                "status".to_string(),
                Value::String(RunStatus::COMPLETED.to_string()),
            );
            changes.insert("stage".to_string(), Value::String("分析完成".to_string()));
            changes.insert(
                "counts".to_string(),
                cur.get("counts").cloned().unwrap_or_else(|| json!({})),
            );
            changes.insert("artifacts".to_string(), Value::Object(merged_artifacts));
            changes.insert("error".to_string(), Value::Null);
            changes.insert("error_code".to_string(), Value::Null);
            changes.insert(
                "warnings".to_string(),
                cur.get("warnings").cloned().unwrap_or_else(|| json!([])),
            );
        }

        changes.insert("schema_version".to_string(), Value::from(2));
        changes.insert(
            "current_analysis".to_string(),
            current.clone().unwrap_or(Value::Null),
        );
        changes.insert("analysis_attempts".to_string(), Value::Array(attempts));
        self.update_manifest(run_id, changes)?;

        let is_effective = match current {
            None => true,
            Some(cur) => cur.get("attempt_id").and_then(Value::as_str) == Some(attempt_id),
        };
        Ok(is_effective)
    }

    /// Best-effort refresh of root-level compatibility aliases (`analysis.json`, `report.md`, `assets/word_cloud.png`).
    pub fn refresh_analysis_aliases(
        &self,
        run_id: &str,
        attempt_id: &str,
        artifacts: &BTreeMap<String, String>,
    ) -> Vec<String> {
        if self.sync_analysis_aliases(run_id, artifacts).is_ok() {
            return Vec::new();
        }
        let warning = "根目录兼容副本刷新失败；请使用 artifacts 指向的完整分析版本。".to_string();
        let mut warnings = vec![warning.clone()];

        if let Ok(mut manifest) = self.read_manifest(run_id) {
            let mut updated = false;
            if let Some(obj) = manifest.as_object_mut() {
                if let Some(Value::Array(attempts)) = obj.get_mut("analysis_attempts") {
                    for rec in attempts.iter_mut() {
                        if rec.get("attempt_id").and_then(Value::as_str) == Some(attempt_id) {
                            append_unique_warning(rec, &warning);
                            updated = true;
                        }
                    }
                }
                let current_matches = obj
                    .get("current_analysis")
                    .and_then(|c| c.get("attempt_id"))
                    .and_then(Value::as_str)
                    == Some(attempt_id);
                if current_matches {
                    if let Some(cur) = obj.get_mut("current_analysis") {
                        append_unique_warning(cur, &warning);
                        updated = true;
                    }
                    append_unique_warning_map(obj, &warning);
                } else {
                    let no_current = obj
                        .get("current_analysis")
                        .map(|v| v.is_null() || v.as_object().is_some_and(|m| m.is_empty()))
                        .unwrap_or(true);
                    let last_matches = obj
                        .get("analysis_attempts")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.last())
                        .and_then(|r| r.get("attempt_id"))
                        .and_then(Value::as_str)
                        == Some(attempt_id);
                    if no_current && last_matches {
                        append_unique_warning_map(obj, &warning);
                        updated = true;
                    }
                }
            }
            if updated && self.write_manifest(run_id, &manifest).is_err() {
                warnings.push("兼容副本警告未能写入运行记录。".to_string());
            }
        } else {
            warnings.push("兼容副本警告未能写入运行记录。".to_string());
        }

        warnings
    }

    /// Copy versioned attempt artifacts to root compatibility paths via staging + rollback.
    pub fn sync_analysis_aliases(
        &self,
        run_id: &str,
        artifacts: &BTreeMap<String, String>,
    ) -> Result<(), ServiceError> {
        let dir = self.run_dir(run_id, false)?;
        let stage = create_temp_subdir(&dir, ".analysis-alias-")
            .map_err(|err| io_err_to_service(err, "创建兼容副本暂存目录失败"))?;

        let art_map: Map<String, Value> = artifacts
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();

        let outcome = (|| -> Result<(), ServiceError> {
            let resolved = self.resolve_analysis_artifacts(run_id, &art_map)?;
            for (key, source) in resolved {
                let rel = match key.as_str() {
                    "analysis_json" => PathBuf::from(ANALYSIS_JSON),
                    "report_markdown" => PathBuf::from(REPORT_MD),
                    "word_cloud_image" => {
                        let name = if source.ends_with(".svg") {
                            "word_cloud.svg"
                        } else {
                            "word_cloud.png"
                        };
                        PathBuf::from(ASSETS_DIR).join(name)
                    }
                    _ => continue,
                };
                let target = stage.join(rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|err| io_err_to_service(err, "创建兼容副本子目录失败"))?;
                }
                fs::copy(&source, &target)
                    .map_err(|err| io_err_to_service(err, "复制兼容副本失败"))?;
            }
            commit_staged_analysis(&dir, &stage)
                .map_err(|err| io_err_to_service(err, "提交兼容副本失败"))?;
            Ok(())
        })();

        if stage.exists() {
            let _ = fs::remove_dir_all(&stage);
        }
        outcome
    }

    /// Load the effective `analysis.json` for `run_id`, updating `word_cloud_image` path if present.
    pub fn load_analysis(&self, run_id: &str) -> Result<Value, ServiceError> {
        let artifacts = self.artifacts(run_id, None)?;
        let Some(saved_path) = artifacts.get("analysis_json") else {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 尚无分析结果"),
            ));
        };
        let path = Path::new(saved_path);
        if !path.is_file() {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 尚无分析结果"),
            ));
        }
        let raw = fs::read_to_string(path).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run {run_id} 的分析结果损坏"))
        })?;
        let mut parsed: Value = serde_json::from_str(&raw).map_err(|_| {
            ServiceError::new(ErrorCode::NotFound, format!("run {run_id} 的分析结果损坏"))
        })?;
        let Some(obj) = parsed.as_object_mut() else {
            return Err(ServiceError::new(
                ErrorCode::NotFound,
                format!("run {run_id} 的分析结果格式异常"),
            ));
        };
        if let Some(wc_path) = artifacts.get("word_cloud_image") {
            obj.insert(
                "word_cloud_image".to_string(),
                Value::String(wc_path.clone()),
            );
        }
        Ok(parsed)
    }

    // -- listing / pruning / artifacts -------------------------------------

    /// Return resolved absolute artifact paths for `run_id` (supporting both legacy and v2 manifests).
    pub fn artifacts(
        &self,
        run_id: &str,
        manifest: Option<&Value>,
    ) -> Result<BTreeMap<String, String>, ServiceError> {
        let dir = self.run_dir(run_id, false)?;
        let wc_asset = if dir.join(ASSETS_DIR).join("word_cloud.png").is_file() {
            dir.join(ASSETS_DIR).join("word_cloud.png")
        } else {
            dir.join(ASSETS_DIR).join("word_cloud.svg")
        };
        let known = [
            ("comments_json", dir.join(COMMENTS_JSON)),
            ("comments_csv", dir.join(COMMENTS_CSV)),
            ("analysis_json", dir.join(ANALYSIS_JSON)),
            ("report_markdown", dir.join(REPORT_MD)),
            ("word_cloud_image", wc_asset),
        ];
        let mut found = BTreeMap::new();
        for (key, path) in known {
            if path.is_file() {
                found.insert(key.to_string(), path.to_string_lossy().to_string());
            }
        }

        let owned_manifest: Value;
        let effective_manifest = match manifest {
            Some(m) => m,
            None => {
                if !dir.join(MANIFEST_NAME).is_file() {
                    return Ok(found);
                }
                owned_manifest = self.read_manifest(run_id)?;
                &owned_manifest
            }
        };

        if effective_manifest
            .get("schema_version")
            .and_then(Value::as_i64)
            == Some(2)
        {
            let reference = effective_manifest
                .get("current_analysis")
                .and_then(Value::as_object)
                .and_then(|c| c.get("artifacts"))
                .and_then(Value::as_object)
                .or_else(|| {
                    effective_manifest
                        .get("artifacts")
                        .and_then(Value::as_object)
                });
            for key in ANALYSIS_KEYS {
                found.remove(*key);
            }
            if let Some(ref_map) = reference {
                found.extend(self.resolve_analysis_artifacts(run_id, ref_map)?);
            }
        }

        Ok(found)
    }

    fn run_created_at(&self, run_id: &str) -> NaiveDateTime {
        if let Ok(manifest) = self.read_manifest(run_id) {
            if let Some(raw) = manifest.get("created_at").and_then(Value::as_str) {
                for fmt in [
                    "%Y-%m-%d %H:%M:%S%.f",
                    "%Y-%m-%dT%H:%M:%S%.f",
                    "%Y-%m-%d %H:%M:%S",
                    "%Y-%m-%dT%H:%M:%S",
                ] {
                    if let Ok(dt) = NaiveDateTime::parse_from_str(raw, fmt) {
                        return dt;
                    }
                }
            }
        }
        if run_id.len() >= 15 {
            if let Ok(dt) = NaiveDateTime::parse_from_str(&run_id[..15], "%Y%m%d-%H%M%S") {
                return dt;
            }
        }
        NaiveDateTime::MIN
    }

    /// List run IDs sorted newest-first by `(created_at, run_id)`.
    pub fn list_runs(&self, limit: usize) -> Vec<String> {
        let mut keyed: Vec<(NaiveDateTime, String)> = match fs::read_dir(&self.root) {
            Ok(rd) => rd
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    if !path.is_dir() {
                        return None;
                    }
                    let name = entry.file_name().to_string_lossy().to_string();
                    if RUN_ID_RE.is_match(&name) {
                        let created = self.run_created_at(&name);
                        Some((created, name))
                    } else {
                        None
                    }
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        keyed.sort_by(|a, b| b.cmp(a));
        keyed.truncate(limit);
        keyed.into_iter().map(|(_, name)| name).collect()
    }

    /// Delete a run directory completely after dual path validation.
    pub fn delete_run(&self, run_id: &str) -> Result<(), ServiceError> {
        let path = self.run_dir(run_id, false)?;
        fs::remove_dir_all(&path)
            .map_err(|err| io_err_to_service(err, "删除 run 目录失败"))?;
        Ok(())
    }

    /// Delete all but the newest `keep` runs (protecting `skip_run_ids` and exact cutoff ties).
    pub fn prune_runs(&self, keep: usize, skip_run_ids: &HashSet<String>) -> Vec<String> {
        let candidates = self.list_runs(usize::MAX);
        let mut retained: HashSet<String> = candidates.iter().take(keep).cloned().collect();
        retained.extend(skip_run_ids.iter().cloned());

        if keep > 0 && candidates.len() >= keep {
            let cutoff = self.run_created_at(&candidates[keep - 1]);
            for run_id in &candidates[keep..] {
                if self.run_created_at(run_id) == cutoff {
                    retained.insert(run_id.clone());
                }
            }
        }

        let mut removed = Vec::new();
        for run_id in candidates {
            if retained.contains(&run_id) {
                continue;
            }
            if self.delete_run(&run_id).is_ok() {
                removed.push(run_id);
            } else {
                log::warn!("could not prune run {run_id}");
            }
        }
        removed
    }
}

fn detect_comment_encoding(manifest: &Value) -> CommentEncoding {
    if let Some(raw) = manifest.get("comment_encoding").and_then(Value::as_str) {
        if let Ok(enc) = raw.parse::<CommentEncoding>() {
            return enc;
        }
    }
    if let Some(raw) = manifest
        .get("platform")
        .and_then(Value::as_str)
        .or_else(|| {
            manifest
                .get("target")
                .and_then(|t| t.get("platform"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            manifest
                .get("params")
                .and_then(|p| p.get("platform"))
                .and_then(Value::as_str)
        })
    {
        if let Ok(platform) = raw.parse::<Platform>() {
            return CommentEncoding::for_platform(platform);
        }
    }
    CommentEncoding::BilibiliV1
}

fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                _ => return None,
            },
            other => stack.push(other),
        }
    }
    let mut out = PathBuf::new();
    for comp in stack {
        out.push(comp.as_os_str());
    }
    Some(out)
}

fn append_unique_warning(target: &mut Value, warning: &str) {
    if let Some(obj) = target.as_object_mut() {
        append_unique_warning_map(obj, warning);
    }
}

fn append_unique_warning_map(obj: &mut Map<String, Value>, warning: &str) {
    let mut existing: Vec<Value> = obj
        .get("warnings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !existing
        .iter()
        .any(|v| v.as_str() == Some(warning))
    {
        existing.push(Value::String(warning.to_string()));
    }
    obj.insert("warnings".to_string(), Value::Array(existing));
}

fn validate_svg_bytes(raw: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let trimmed = text.trim();
    let starts_valid = trimmed.starts_with("<svg")
        || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"));
    starts_valid && trimmed.contains("</svg>")
}

fn extract_word_cloud(
    stage_path: &Path,
    payload: &mut Map<String, Value>,
) -> Result<(String, &'static str, bool), ServiceError> {
    let data_url = payload
        .get("word_cloud_image")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !data_url.starts_with("data:image/") {
        return Ok((String::new(), "word_cloud.png", false));
    }
    let Some((header, b64_part)) = data_url.split_once(',') else {
        payload.remove("word_cloud_image");
        return Ok((String::new(), "word_cloud.png", true));
    };
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64_part.trim()) else {
        payload.remove("word_cloud_image");
        return Ok((String::new(), "word_cloud.png", true));
    };

    let filename = if header.starts_with("data:image/svg+xml") {
        if !validate_svg_bytes(&raw) {
            payload.remove("word_cloud_image");
            return Ok((String::new(), "word_cloud.svg", true));
        }
        "word_cloud.svg"
    } else {
        if !validate_png_bytes(&raw) {
            payload.remove("word_cloud_image");
            return Ok((String::new(), "word_cloud.png", true));
        }
        "word_cloud.png"
    };

    let assets = stage_path.join(ASSETS_DIR);
    fs::create_dir_all(&assets)
        .map_err(|err| io_err_to_service(err, "创建 assets 目录失败"))?;
    let image_path = assets.join(filename);
    atomic_write_bytes(&image_path, &raw)
        .map_err(|err| io_err_to_service(err, "写入 word_cloud 失败"))?;
    let image_str = image_path.to_string_lossy().to_string();
    payload.insert(
        "word_cloud_image".to_string(),
        Value::String(image_str.clone()),
    );
    Ok((image_str, filename, false))
}

fn commit_staged_analysis(run_path: &Path, stage: &Path) -> io::Result<()> {
    let stale = [
        run_path.join(ANALYSIS_JSON),
        run_path.join(REPORT_MD),
        run_path.join(ASSETS_DIR).join("word_cloud.png"),
        run_path.join(ASSETS_DIR).join("word_cloud.svg"),
    ];

    let mut archive: Option<PathBuf> = None;
    let mut moved_old: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut installed: Vec<PathBuf> = Vec::new();

    let res = (|| -> io::Result<()> {
        if stale.iter().any(|p| p.is_file()) {
            let stamp = Local::now().format("%Y%m%d-%H%M%S-%6f").to_string();
            let archive_dir = run_path.join(ARCHIVE_DIR).join(stamp);
            fs::create_dir_all(&archive_dir)?;
            archive = Some(archive_dir.clone());
            for item in &stale {
                if item.is_file() {
                    let is_asset = item
                        .parent()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        == Some(ASSETS_DIR);
                    let file_name = item.file_name().unwrap_or_default();
                    let relative = if is_asset {
                        PathBuf::from(ASSETS_DIR).join(file_name)
                    } else {
                        PathBuf::from(file_name)
                    };
                    let target = archive_dir.join(relative);
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    atomic_replace_file(item, &target)?;
                    moved_old.push((target.clone(), item.clone()));
                    if matches!(
                        target.file_name().and_then(|n| n.to_str()),
                        Some(ANALYSIS_JSON) | Some(REPORT_MD)
                    ) {
                        let text = fs::read_to_string(&target)?;
                        atomic_write_text(&target, &scrub(&text))?;
                    }
                }
            }
        }

        let ordered_rel = [
            PathBuf::from(REPORT_MD),
            PathBuf::from(ASSETS_DIR).join("word_cloud.png"),
            PathBuf::from(ASSETS_DIR).join("word_cloud.svg"),
            PathBuf::from(ANALYSIS_JSON),
        ];
        for relative in ordered_rel {
            let source = stage.join(&relative);
            if source.is_file() {
                let target = run_path.join(&relative);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                atomic_replace_file(&source, &target)?;
                installed.push(target);
            }
        }
        Ok(())
    })();

    if let Err(err) = res {
        for target in installed.into_iter().rev() {
            let _ = fs::remove_file(target);
        }
        for (archived, original) in moved_old.into_iter().rev() {
            if let Some(parent) = original.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = atomic_replace_file(&archived, &original);
        }
        if let Some(archive_dir) = archive {
            let assets = archive_dir.join(ASSETS_DIR);
            if assets.is_dir() && fs::read_dir(&assets).is_ok_and(|mut r| r.next().is_none()) {
                let _ = fs::remove_dir(&assets);
            }
            if archive_dir.is_dir()
                && fs::read_dir(&archive_dir).is_ok_and(|mut r| r.next().is_none())
            {
                let _ = fs::remove_dir(&archive_dir);
            }
        }
        return Err(err);
    }

    let assets = run_path.join(ASSETS_DIR);
    if assets.is_dir() && fs::read_dir(&assets).is_ok_and(|mut r| r.next().is_none()) {
        let _ = fs::remove_dir(&assets);
    }
    Ok(())
}
