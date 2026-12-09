//! Optional WebDAV exchange of per-device daily usage. Raw logs and the live database stay local.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use chrono::{NaiveDate, Utc};
use futures::{stream, StreamExt};
use percent_encoding::percent_decode_str;
use quick_xml::{events::Event, Reader};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::{
    config::{get_home_dir, write_json_file_private},
    database::{lock_conn, Database},
    error::AppError,
    settings::{get_webdav_sync_settings, WebDavSyncSettings},
};

use super::{
    sql_helpers::{fresh_input_sql, real_total_tokens_sql},
    sync_protocol::{
        decrypt_artifact_from_download, detect_system_device_name, encrypt_artifact_for_upload,
        normalize_device_name, sha256_hex,
    },
    usage_stats::{effective_model_sql, effective_usage_log_filter_for_range, folded_app_type_sql},
    webdav::{self, WebDavAuth},
};

const DIRECTORY: &str = "device-usage-v1";
const VERSION: u8 = 1;
const MAX_DEVICES: usize = 32;
const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;
const MAX_LIST_BYTES: usize = 512 * 1024;
const MAX_ROWS: usize = 30_000;

static SYNC: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static CACHE: Mutex<Option<CachedUsage>> = Mutex::new(None);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceSettings {
    id: String,
    name: String,
    enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DailyUsage {
    date: NaiveDate,
    app: String,
    model: String,
    requests: u64,
    tokens: u64,
    cost_usd: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    version: u8,
    device_id: String,
    device_name: String,
    uploaded_at: i64,
    rows: Vec<DailyUsage>,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncResult {
    last_sync_at: Option<i64>,
    devices: BTreeMap<String, Snapshot>,
    unavailable_devices: Vec<String>,
    error: Option<String>,
}

struct CachedUsage {
    key: String,
    result: SyncResult,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct State {
    webdav_configured: bool,
    enabled: bool,
    device_id: Option<String>,
    device_name: Option<String>,
    #[serde(flatten)]
    result: SyncResult,
}

fn settings_path() -> PathBuf {
    get_home_dir()
        .join(".cc-switch")
        .join("usage-device-sync.json")
}

fn load_device_settings() -> Result<Option<DeviceSettings>, AppError> {
    let path = settings_path();
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| AppError::json(&path, error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::io(&path, error)),
    }
}

fn configured_webdav() -> Option<WebDavSyncSettings> {
    get_webdav_sync_settings().filter(|settings| settings.enabled && settings.validate().is_ok())
}

fn cache_key(device: &DeviceSettings, webdav: &WebDavSyncSettings) -> String {
    let fields = [
        device.id.as_str(),
        &webdav.base_url,
        &webdav.username,
        &webdav.remote_root,
        &webdav.profile,
        &webdav.encryption_key,
    ];
    // Serialize the tuple to keep individual fields unambiguous. Never return the key to the UI.
    sha256_hex(
        serde_json::to_string(&fields)
            .expect("strings are serializable")
            .as_bytes(),
    )
}

fn cached_result(key: &str) -> Result<SyncResult, AppError> {
    Ok(CACHE
        .lock()?
        .as_ref()
        .filter(|cache| cache.key == key)
        .map(|cache| cache.result.clone())
        .unwrap_or_default())
}

pub(crate) fn state() -> Result<State, AppError> {
    let device = load_device_settings()?;
    let webdav = configured_webdav();
    let result = match (&device, &webdav) {
        (Some(device), Some(webdav)) if device.enabled => {
            cached_result(&cache_key(device, webdav))?
        }
        _ => SyncResult::default(),
    };
    Ok(State {
        webdav_configured: webdav.is_some(),
        enabled: device.as_ref().is_some_and(|settings| settings.enabled),
        device_id: device.as_ref().map(|settings| settings.id.clone()),
        device_name: device.map(|settings| settings.name),
        result,
    })
}

pub(crate) async fn configure(enabled: bool, name: &str) -> Result<(), AppError> {
    let _guard = SYNC.lock().await;
    if enabled && configured_webdav().is_none() {
        return Err(AppError::localized(
            "usage.device_sync.webdav_required",
            "请先在「设置 → 数据 → 云同步」启用 WebDAV",
            "Enable WebDAV in Settings → Data → Cloud Sync first.",
        ));
    }
    let mut device = match load_device_settings()? {
        Some(device) => device,
        None if !enabled => return Ok(()),
        None => {
            let id = Uuid::new_v4().to_string();
            DeviceSettings {
                name: detect_system_device_name().unwrap_or_else(|| id[..8].to_owned()),
                id,
                enabled: false,
            }
        }
    };
    if let Some(name) = normalize_device_name(name) {
        device.name = name;
    }
    device.enabled = enabled;
    write_json_file_private(&settings_path(), &device)?;
    if !enabled {
        *CACHE.lock()? = None;
    }
    Ok(())
}

/// Returns whether there is an updated status to publish, including a failed attempt.
pub(crate) async fn sync(db: Arc<Database>) -> Result<bool, AppError> {
    let _guard = SYNC.lock().await;
    let (Some(device), Some(webdav)) = (load_device_settings()?, configured_webdav()) else {
        return Ok(false);
    };
    if !device.enabled {
        return Ok(false);
    }
    let key = cache_key(&device, &webdav);
    let mut result = cached_result(&key)?;
    match exchange(db, &device, &webdav, &result.devices).await {
        Ok((devices, unavailable_devices)) => {
            result = SyncResult {
                last_sync_at: Some(Utc::now().timestamp()),
                devices,
                unavailable_devices,
                error: None,
            };
        }
        Err(error) => {
            result.error = Some(error.to_string());
        }
    }
    *CACHE.lock()? = Some(CachedUsage { key, result });
    Ok(true)
}

type DeviceSnapshots = BTreeMap<String, Snapshot>;

async fn exchange(
    db: Arc<Database>,
    device: &DeviceSettings,
    settings: &WebDavSyncSettings,
    previous: &DeviceSnapshots,
) -> Result<(DeviceSnapshots, Vec<String>), AppError> {
    let mut segments: Vec<String> = webdav::path_segments(&settings.remote_root)
        .map(str::to_owned)
        .collect();
    segments.push(DIRECTORY.to_owned());
    segments.extend(webdav::path_segments(&settings.profile).map(str::to_owned));
    let auth = webdav::auth_from_credentials(&settings.username, &settings.password);
    webdav::ensure_remote_directories(&settings.base_url, &segments, &auth).await?;

    segments.push(String::new());
    let collection = webdav::build_remote_url(&settings.base_url, &segments)?;
    let collection = webdav::parse_base_url(&collection)?;
    let listing = webdav::propfind_children(collection.as_str(), &auth, MAX_LIST_BYTES).await?;
    let mut ids = snapshot_ids(&collection, &listing)?;
    ids.insert(device.id.clone());
    if ids.len() > MAX_DEVICES {
        return Err(AppError::localized(
            "usage.device_sync.too_many_devices",
            format!("用量同步目录中的设备超过 {MAX_DEVICES} 台"),
            format!("The usage sync folder contains more than {MAX_DEVICES} devices."),
        ));
    }

    let rows = tauri::async_runtime::spawn_blocking(move || read_daily_usage(&db))
        .await
        .map_err(|error| AppError::Message(error.to_string()))??;
    let local = Snapshot {
        version: VERSION,
        device_id: device.id.clone(),
        device_name: device.name.clone(),
        uploaded_at: Utc::now().timestamp(),
        rows,
    };
    let key = &settings.encryption_key;
    let local = publish_snapshot(&collection, &auth, local, key).await?;
    ids.remove(&device.id);
    let mut devices = BTreeMap::from([(device.id.clone(), local)]);
    let mut unavailable = Vec::new();
    let mut downloads = stream::iter(ids)
        .map(|id| async {
            let result = load_snapshot(&collection, &auth, &id, key).await;
            (id, result)
        })
        .buffer_unordered(4);
    while let Some((id, result)) = downloads.next().await {
        match result {
            Ok(Some((snapshot, _))) => {
                devices.insert(id, snapshot);
            }
            Ok(None) => {}
            Err(error) => {
                log::warn!("WebDAV usage snapshot {id}: {error}");
                if let Some(snapshot) = previous.get(&id) {
                    devices.insert(id.clone(), snapshot.clone());
                }
                unavailable.push(id);
            }
        }
    }
    unavailable.sort_unstable();
    Ok((devices, unavailable))
}

async fn publish_snapshot(
    collection: &Url,
    auth: &WebDavAuth,
    snapshot: Snapshot,
    key: &str,
) -> Result<Snapshot, AppError> {
    // Read before replacing so losing or mistyping the encryption key cannot overwrite data.
    if let Some((existing, encrypted)) =
        load_snapshot(collection, auth, &snapshot.device_id, key).await?
    {
        if existing.device_name == snapshot.device_name
            && existing.rows == snapshot.rows
            && (encrypted || key.trim().is_empty())
        {
            return Ok(existing);
        }
    }
    let bytes =
        serde_json::to_vec(&snapshot).map_err(|source| AppError::JsonSerialize { source })?;
    let (bytes, mime) = encrypt_artifact_for_upload(bytes, "application/octet-stream", key)?;
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(snapshot_too_large());
    }
    let url = snapshot_url(collection, &snapshot.device_id)?;
    webdav::put_bytes(url.as_str(), auth, bytes, mime).await?;
    Ok(snapshot)
}

async fn load_snapshot(
    collection: &Url,
    auth: &WebDavAuth,
    id: &str,
    key: &str,
) -> Result<Option<(Snapshot, bool)>, AppError> {
    let url = snapshot_url(collection, id)?;
    let Some((bytes, _)) = webdav::get_bytes(url.as_str(), auth, MAX_SNAPSHOT_BYTES).await? else {
        return Ok(None);
    };
    let encrypted = super::sync_crypto::is_encrypted(&bytes);
    let bytes = decrypt_artifact_from_download(bytes, key, "device usage")?;
    let snapshot: Snapshot = serde_json::from_slice(&bytes)
        .map_err(|error| AppError::Config(format!("Invalid device usage snapshot: {error}")))?;
    validate_snapshot(&snapshot, id)?;
    Ok(Some((snapshot, encrypted)))
}

fn validate_snapshot(snapshot: &Snapshot, id: &str) -> Result<(), AppError> {
    if snapshot.version != VERSION
        || snapshot.device_id != id
        || normalize_device_name(&snapshot.device_name).as_deref() != Some(&snapshot.device_name)
        || snapshot.rows.len() > MAX_ROWS
        || snapshot.rows.iter().any(|row| {
            row.requests > u64::from(u32::MAX)
                || row.tokens > 1_000_000_000_000_000
                || !row.cost_usd.is_finite()
                || row.cost_usd.abs() > 1_000_000_000.0
                || row.app.len() > 100
                || row.model.len() > 512
        })
    {
        return Err(AppError::Config("Invalid device usage snapshot".to_owned()));
    }
    Ok(())
}

fn snapshot_url(collection: &Url, id: &str) -> Result<Url, AppError> {
    if Uuid::parse_str(id).is_err() {
        return Err(AppError::Config("Invalid usage device ID".to_owned()));
    }
    collection
        .join(&format!("{id}.json"))
        .map_err(|error| AppError::Config(error.to_string()))
}

fn invalid_listing(error: impl std::fmt::Display) -> AppError {
    AppError::Config(format!("Invalid WebDAV usage listing: {error}"))
}

fn snapshot_ids(collection: &Url, listing: &[u8]) -> Result<BTreeSet<String>, AppError> {
    let mut reader = Reader::from_str(std::str::from_utf8(listing).map_err(invalid_listing)?);
    let root_path = percent_decode_str(collection.path()).decode_utf8_lossy();
    let mut in_multistatus = false;
    let mut complete = false;
    let mut ids = BTreeSet::new();
    loop {
        match reader.read_event().map_err(invalid_listing)? {
            Event::Start(tag) if tag.local_name().as_ref() == b"multistatus" => {
                in_multistatus = true;
            }
            Event::Start(tag) if in_multistatus && tag.local_name().as_ref() == b"href" => {
                let text = reader.read_text(tag.name()).map_err(invalid_listing)?;
                let href = quick_xml::escape::unescape(text.trim()).map_err(invalid_listing)?;
                let Ok(url) = collection.join(&href) else {
                    continue;
                };
                if url.origin() != collection.origin() {
                    continue;
                }
                let path = percent_decode_str(url.path()).decode_utf8_lossy();
                if let Some(id) = path
                    .strip_prefix(root_path.as_ref())
                    .and_then(|path| path.strip_suffix(".json"))
                    .and_then(|file| {
                        Uuid::parse_str(file)
                            .ok()
                            .filter(|id| id.to_string() == file)
                    })
                {
                    ids.insert(id.to_string());
                }
            }
            Event::End(tag) if tag.local_name().as_ref() == b"multistatus" => {
                complete = in_multistatus;
                in_multistatus = false;
            }
            Event::Empty(tag) if tag.local_name().as_ref() == b"multistatus" => complete = true,
            Event::DocType(_) => return Err(invalid_listing("unexpected document type")),
            Event::Eof if complete && !in_multistatus => return Ok(ids),
            Event::Eof => return Err(invalid_listing("missing multistatus element")),
            _ => {}
        }
    }
}

fn snapshot_too_large() -> AppError {
    AppError::localized(
        "usage.device_sync.snapshot_too_large",
        "此设备的用量汇总超过 WebDAV 同步大小上限",
        "This device's usage summary exceeds the WebDAV sync size limit.",
    )
}

fn read_daily_usage(db: &Database) -> Result<Vec<DailyUsage>, AppError> {
    let conn = lock_conn!(db.conn);
    let effective = effective_usage_log_filter_for_range(&conn, "l", None, None)?;
    let detail_app = folded_app_type_sql("l.app_type");
    let archive_app = folded_app_type_sql("r.app_type");
    let detail_model = effective_model_sql("l");
    let archive_model = effective_model_sql("r");
    let detail_tokens = real_total_tokens_sql("l");
    let archive_input = fresh_input_sql("r");
    let sql = format!(
        "WITH usage AS (
           SELECT date(l.created_at, 'unixepoch', 'localtime') AS day,
                  {detail_app} AS app, {detail_model} AS model, COUNT(*) AS requests,
                  SUM({detail_tokens}) AS tokens, SUM(CAST(l.total_cost_usd AS REAL)) AS cost
           FROM proxy_request_logs l WHERE {effective} GROUP BY 1, 2, 3
           UNION ALL
           SELECT r.date, {archive_app}, {archive_model}, r.request_count,
                  {archive_input} + r.output_tokens + r.cache_read_tokens + r.cache_creation_tokens,
                  CAST(r.total_cost_usd AS REAL)
           FROM usage_daily_rollups r
         )
         SELECT day, app, model, SUM(requests), SUM(tokens), SUM(cost)
         FROM usage WHERE day IS NOT NULL GROUP BY day, app, model ORDER BY day, app, model
         LIMIT {}",
        MAX_ROWS + 1
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement
        .query_map([], |row| {
            let day: String = row.get(0)?;
            let date = NaiveDate::parse_from_str(&day, "%Y-%m-%d").map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            Ok(DailyUsage {
                date,
                app: row.get(1)?,
                model: row.get(2)?,
                requests: row.get(3)?,
                tokens: row.get(4)?,
                cost_usd: row.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.len() > MAX_ROWS {
        return Err(snapshot_too_large());
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Bytes},
        extract::{Request, State as AxumState},
        http::{header, StatusCode},
        response::{IntoResponse, Response},
        Router,
    };

    type Files = Arc<Mutex<BTreeMap<String, Bytes>>>;

    async fn webdav_server(AxumState(files): AxumState<Files>, request: Request) -> Response {
        if request.headers().get(header::AUTHORIZATION)
            != Some(&header::HeaderValue::from_static("Basic dXNlcjpwYXNz"))
        {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let path = request.uri().path().to_owned();
        match request.method().as_str() {
            "MKCOL" => StatusCode::CREATED.into_response(),
            "PROPFIND" => {
                if request.headers().get("Depth") != Some(&header::HeaderValue::from_static("1")) {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                let mut listing = String::from(r#"<d:multistatus xmlns:d="DAV:">"#);
                for file in files
                    .lock()
                    .unwrap()
                    .keys()
                    .filter(|file| file.starts_with(&path))
                {
                    listing.push_str(&format!(
                        "<d:response><d:href>{}</d:href></d:response>",
                        quick_xml::escape::escape(file)
                    ));
                }
                listing.push_str("</d:multistatus>");
                (StatusCode::MULTI_STATUS, listing).into_response()
            }
            "PUT" => {
                let body = to_bytes(request.into_body(), MAX_SNAPSHOT_BYTES)
                    .await
                    .unwrap();
                files.lock().unwrap().insert(path, body);
                StatusCode::CREATED.into_response()
            }
            "GET" => match files.lock().unwrap().get(&path).cloned() {
                Some(bytes) => (StatusCode::OK, bytes).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            },
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }

    fn device(name: &str) -> DeviceSettings {
        DeviceSettings {
            id: Uuid::new_v4().to_string(),
            name: name.to_owned(),
            enabled: true,
        }
    }

    fn db_with_usage(output_tokens: u64) -> Result<Arc<Database>, AppError> {
        let db = Database::memory()?;
        lock_conn!(db.conn).execute(
            "INSERT INTO proxy_request_logs
                 (request_id, provider_id, app_type, model, pricing_model, input_tokens,
                  output_tokens, cache_read_tokens, cache_creation_tokens, total_cost_usd,
                  latency_ms, status_code, created_at, input_token_semantics)
                 VALUES ('same-local-id', 'private-provider', 'claude-desktop', 'response-model',
                         'billing-model', 100, ?1, 25, 5, '0.25', 0, 200, unixepoch(), 1)",
            [output_tokens],
        )?;
        Ok(Arc::new(db))
    }

    #[test]
    fn report_matches_local_summary_including_archived_usage() -> Result<(), AppError> {
        let db = db_with_usage(20)?;
        lock_conn!(db.conn)
            .execute_batch(
                "INSERT INTO usage_daily_rollups
                 (date, app_type, provider_id, model, request_count, input_tokens, output_tokens,
                  cache_creation_tokens, cache_read_tokens, total_cost_usd)
                 VALUES ('2020-07-10', 'codex', 'provider', 'gpt', 2, 300, 30, 20, 10, '0.5');",
            )
            .unwrap();
        let detailed = read_daily_usage(&db)?;
        let summary = db.get_usage_summary(None, None, None, None, None)?;
        assert_eq!(detailed.len(), 2);
        assert_eq!(detailed[0].date.to_string(), "2020-07-10");
        assert_eq!(detailed[1].app, "claude");
        assert_eq!(detailed[1].model, "billing-model");
        assert_eq!(
            detailed.iter().map(|row| row.requests).sum::<u64>(),
            summary.total_requests
        );
        assert_eq!(
            detailed.iter().map(|row| row.tokens).sum::<u64>(),
            summary.real_total_tokens
        );
        assert_eq!(
            detailed.iter().map(|row| row.cost_usd).sum::<f64>(),
            summary.total_cost.parse::<f64>().unwrap()
        );
        Ok(())
    }

    #[test]
    fn webdav_listing_accepts_relative_and_encoded_paths_and_checks_collection() {
        let id = Uuid::new_v4().to_string();
        let other_id = Uuid::new_v4().to_string();
        let collection = Url::parse("https://nas.example/dav/R&D/profile/").unwrap();
        let listing = format!(
            r#"<D:multistatus xmlns:D="DAV:">
            <D:response><D:href>{id}.json</D:href></D:response>
            <D:response><D:href>/dav/R&amp;D/profile/{id}.json</D:href></D:response>
            <D:response><D:href>/dav/R%26D/profile/{id}.json</D:href></D:response>
            <D:response><D:href>/dav/R%26D/profile/sub/{other_id}.json</D:href></D:response>
            <D:response><D:href>https://other.invalid/dav/R%26D/profile/{other_id}.json</D:href></D:response>
            </D:multistatus>"#,
        );
        assert_eq!(
            snapshot_ids(&collection, listing.as_bytes()).unwrap(),
            BTreeSet::from([id])
        );
        assert!(snapshot_ids(&collection, b"<multistatus>").is_err());
    }

    #[tokio::test]
    async fn devices_exchange_encrypted_usage_and_retain_last_good_snapshot() -> Result<(), AppError>
    {
        let files = Files::default();
        let webdav = Router::new()
            .fallback(webdav_server)
            .with_state(files.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, webdav).await.unwrap() });

        let settings = WebDavSyncSettings {
            base_url: format!("http://{address}/"),
            username: "user".to_owned(),
            password: "pass".to_owned(),
            remote_root: "R&D".to_owned(),
            encryption_key: "test shared key".to_owned(),
            ..Default::default()
        };
        let laptop = device("Laptop");
        let desktop = device("Desktop");
        let laptop_db = db_with_usage(20)?;
        let desktop_db = db_with_usage(40)?;
        super::super::cursor_usage::import_csv(
            &desktop_db,
            "Date,Model,Input Tokens,Output Tokens,Cost\n2026-01-02T12:15:00Z,composer-2,30,10,Included\n",
        )?;
        let (first, failed) =
            exchange(laptop_db.clone(), &laptop, &settings, &BTreeMap::new()).await?;
        assert_eq!(first.len(), 1);
        assert!(failed.is_empty());

        let (second, failed) = exchange(desktop_db, &desktop, &settings, &BTreeMap::new()).await?;
        assert_eq!(second.len(), 2);
        assert!(failed.is_empty());
        assert_ne!(second[&laptop.id].rows, second[&desktop.id].rows);

        let stored = files.lock().unwrap().clone();
        assert_eq!(stored.len(), 2);
        assert!(stored
            .values()
            .all(|bytes| super::super::sync_crypto::is_encrypted(bytes)));
        let wrong_key = WebDavSyncSettings {
            encryption_key: "wrong key".to_owned(),
            ..settings.clone()
        };
        assert!(exchange(laptop_db.clone(), &laptop, &wrong_key, &first)
            .await
            .is_err());
        assert_eq!(*files.lock().unwrap(), stored);

        let (fresh, failed) = exchange(laptop_db.clone(), &laptop, &settings, &first).await?;
        assert_eq!(fresh.len(), 2);
        let cursor = fresh[&desktop.id]
            .rows
            .iter()
            .find(|row| row.app == "cursor")
            .unwrap();
        assert_eq!(
            (cursor.model.as_str(), cursor.requests, cursor.tokens),
            ("composer-2", 1, 40)
        );
        assert!(failed.is_empty());
        assert_eq!(
            *files.lock().unwrap(),
            stored,
            "repeated sync should not rewrite unchanged snapshots"
        );
        let desktop_path = stored
            .keys()
            .find(|path| path.ends_with(&format!("{}.json", desktop.id)))
            .unwrap();
        files
            .lock()
            .unwrap()
            .insert(desktop_path.clone(), Bytes::from_static(b"invalid"));
        let (cached, failed) = exchange(laptop_db.clone(), &laptop, &settings, &fresh).await?;
        assert_eq!(cached[&desktop.id].rows, fresh[&desktop.id].rows);
        assert_eq!(failed, vec![desktop.id.clone()]);
        assert_eq!(
            laptop_db
                .get_usage_summary(None, None, None, None, None)?
                .total_requests,
            1
        );

        server.abort();
        Ok(())
    }
}
