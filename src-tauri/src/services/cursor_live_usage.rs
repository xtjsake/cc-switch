//! Poll Cursor's account usage with the session from CC Switch's Cursor sign-in window.

use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::Duration,
};

use chrono::Utc;
use reqwest::{
    header::{HeaderValue, ACCEPT, COOKIE, ORIGIN, REFERER},
    redirect::Policy,
    Client, StatusCode,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::Notify;
use url::Url;

use crate::{config::write_json_file_private, database::Database, error::AppError};

use super::cursor_usage;

const WINDOW_LABEL: &str = "cursor-usage-sign-in";
const CURSOR_ORIGIN: &str = "https://cursor.com";
const CURSOR_USAGE_PAGE: &str = "https://cursor.com/dashboard/usage";
const CURSOR_USAGE_EXPORT: &str = "https://cursor.com/api/dashboard/export-usage-events-csv";
pub(crate) const UPDATE_EVENT: &str = "cursor-live-usage-updated";
const POLL_INTERVAL: Duration = Duration::from_secs(15 * 60);
const SIGN_IN_GRACE_SECONDS: i64 = 10 * 60;
const DAY_SECONDS: i64 = 24 * 60 * 60;
const AUTH_COOKIES: &[&str] = &[
    "WorkosCursorSessionToken",
    "__Secure-next-auth.session-token",
    "next-auth.session-token",
];

static SYNC: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static POLL_WAKE: Notify = Notify::const_new();
static SIGN_IN_UNTIL: AtomicI64 = AtomicI64::new(0);
static NEXT_AUTOMATIC_SYNC: AtomicI64 = AtomicI64::new(0);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);
static CLIENT: LazyLock<Result<Client, reqwest::Error>> = LazyLock::new(|| {
    Client::builder()
        // The account session must only reach the configured Cursor endpoint.
        .redirect(Policy::none())
        .timeout(Duration::from_secs(45))
        .build()
});

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    enabled: bool,
    last_sync_at: Option<i64>,
    last_event_count: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    enabled: bool,
    last_sync_at: Option<i64>,
    last_event_count: Option<usize>,
    error: Option<String>,
}

fn error(zh: impl Into<String>, en: impl Into<String>) -> AppError {
    AppError::localized("usage.cursor.live", zh, en)
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, AppError> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|error| AppError::Config(error.to_string()))?
        .join("cursor-usage-sync.json"))
}

fn settings(app: &AppHandle) -> Result<Settings, AppError> {
    let path = settings_path(app)?;
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| AppError::json(&path, error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(AppError::io(path, error)),
    }
}

pub(crate) fn status(app: &AppHandle) -> Result<Status, AppError> {
    let settings = settings(app)?;
    Ok(Status {
        enabled: settings.enabled,
        last_sync_at: settings.last_sync_at,
        last_event_count: settings.last_event_count,
        error: LAST_ERROR.lock()?.clone(),
    })
}

pub(crate) async fn connect(app: &AppHandle) -> Result<(), AppError> {
    let _guard = SYNC.lock().await;
    let mut settings = settings(app)?;
    let window = cursor_window(app, true)?;
    window
        .show()
        .and_then(|_| window.set_focus())
        .and_then(|_| window.navigate(Url::parse(CURSOR_USAGE_PAGE).expect("constant URL")))
        .map_err(|error| AppError::Message(error.to_string()))?;
    settings.enabled = true;
    // The sign-in window may be used to switch accounts. Revisit the initial window.
    settings.last_sync_at = None;
    settings.last_event_count = None;
    write_json_file_private(&settings_path(app)?, &settings)?;
    NEXT_AUTOMATIC_SYNC.store(0, Ordering::Relaxed);
    SIGN_IN_UNTIL.store(
        Utc::now().timestamp() + SIGN_IN_GRACE_SECONDS,
        Ordering::Relaxed,
    );
    *LAST_ERROR.lock()? = None;
    POLL_WAKE.notify_one();
    Ok(())
}

pub(crate) async fn disable(app: &AppHandle) -> Result<(), AppError> {
    let _guard = SYNC.lock().await;
    let mut settings = settings(app)?;
    settings.enabled = false;
    write_json_file_private(&settings_path(app)?, &settings)?;
    SIGN_IN_UNTIL.store(0, Ordering::Relaxed);
    *LAST_ERROR.lock()? = None;
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        let _ = window.close();
    }
    Ok(())
}

fn cursor_window(app: &AppHandle, visible: bool) -> Result<WebviewWindow, AppError> {
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        return Ok(window);
    }
    let blank = Url::parse("about:blank").expect("constant URL");
    let store = settings_path(app)?.with_file_name("cursor-sign-in");
    // Remote pages receive no Tauri capabilities. Only the main app and tray
    // are listed in capabilities/*.json.
    let window = WebviewWindowBuilder::new(app, WINDOW_LABEL, WebviewUrl::External(blank))
        .title("Cursor")
        .inner_size(1060.0, 750.0)
        .visible(visible)
        .data_directory(store)
        .on_navigation(|url| url.scheme() == "https" || url.as_str() == "about:blank");
    // WebKit supports per-webview persistent stores on macOS 14 and later.
    #[cfg(target_os = "macos")]
    let window = window.data_store_identifier(*b"CCSwitchCursor01");
    window
        .build()
        .map_err(|error| AppError::Message(error.to_string()))
}

pub(crate) async fn poll(app: AppHandle, db: Arc<Database>) {
    loop {
        match refresh(&app, db.clone(), false).await {
            Ok(true) => {
                let _ = app.emit(UPDATE_EVENT, ());
            }
            Ok(false) => {}
            Err(error) => {
                log::warn!("Cursor usage sync could not run: {error}");
            }
        }

        // Check for the session during sign-in regardless of the identity provider's
        // redirects or the route Cursor eventually shows in the window.
        let delay = if Utc::now().timestamp() < SIGN_IN_UNTIL.load(Ordering::Relaxed) {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(60)
        };
        tokio::select! {
            _ = POLL_WAKE.notified() => {},
            _ = tokio::time::sleep(delay) => {},
        }
    }
}

pub(crate) async fn refresh(
    app: &AppHandle,
    db: Arc<Database>,
    force: bool,
) -> Result<bool, AppError> {
    let _guard = SYNC.lock().await;
    let mut settings = settings(app)?;
    let now = Utc::now().timestamp();
    if !settings.enabled || (!force && now < NEXT_AUTOMATIC_SYNC.load(Ordering::Relaxed)) {
        return Ok(false);
    }

    match read_and_import(app, db, &settings, now).await {
        Ok(Some(result)) => {
            SIGN_IN_UNTIL.store(0, Ordering::Relaxed);
            settings.last_sync_at = Some(now);
            settings.last_event_count = Some(result.imported + result.duplicates);
            write_json_file_private(&settings_path(app)?, &settings)?;
            *LAST_ERROR.lock()? = None;
        }
        Ok(None) if !force && now < SIGN_IN_UNTIL.load(Ordering::Relaxed) => return Ok(false),
        Ok(None) => *LAST_ERROR.lock()? = Some(sign_in_required().to_string()),
        Err(error) => {
            SIGN_IN_UNTIL.store(0, Ordering::Relaxed);
            *LAST_ERROR.lock()? = Some(error.to_string());
        }
    }
    Ok(true)
}

async fn read_and_import(
    app: &AppHandle,
    db: Arc<Database>,
    settings: &Settings,
    now: i64,
) -> Result<Option<cursor_usage::ImportResult>, AppError> {
    let window = cursor_window(app, false)?;
    let export = Url::parse(CURSOR_USAGE_EXPORT).expect("constant URL");
    let cookie_url = export.clone();
    // WebView2's cookie callback must run off the UI thread.
    let cookies = tauri::async_runtime::spawn_blocking(move || window.cookies_for_url(cookie_url))
        .await
        .map_err(|error| AppError::Message(error.to_string()))?
        .map_err(|_| {
            error(
                "无法读取 Cursor 登录状态",
                "Could not read the Cursor sign-in session.",
            )
        })?;
    let Some((cookie, team)) =
        session_header(cookies.iter().map(|cookie| (cookie.name(), cookie.value())))?
    else {
        return Ok(None);
    };
    NEXT_AUTOMATIC_SYNC.store(now + POLL_INTERVAL.as_secs() as i64, Ordering::Relaxed);
    let url = export_url(export, settings.last_sync_at, now, team.as_deref());
    let client = CLIENT.as_ref().map_err(|_| {
        error(
            "无法建立 Cursor 用量连接",
            "Could not initialize the Cursor usage connection.",
        )
    })?;
    let csv = download_csv(client, url, cookie).await?;
    let result = tauri::async_runtime::spawn_blocking(move || cursor_usage::import_csv(&db, &csv))
        .await
        .map_err(|error| AppError::Message(error.to_string()))??;
    Ok(Some(result))
}

fn sign_in_required() -> AppError {
    error(
        "请在 CC Switch 打开的窗口中登录 Cursor，然后刷新用量。",
        "Sign in to Cursor in the CC Switch window, then refresh usage.",
    )
}

fn session_header<'a>(
    cookies: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<Option<(HeaderValue, Option<String>)>, AppError> {
    let mut session = Vec::new();
    let mut selected_team = None;
    let mut legacy_team = None;
    for (name, value) in cookies {
        if value.is_empty() || value.contains(';') {
            continue;
        }
        if AUTH_COOKIES.iter().any(|base| {
            name == *base
                || name
                    .strip_prefix(base)
                    .and_then(|suffix| suffix.strip_prefix('.'))
                    .is_some_and(|suffix| {
                        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
                    })
        }) {
            session.push(format!("{name}={value}"));
        } else if value.bytes().all(|byte| byte.is_ascii_digit()) {
            match name {
                "portal-selected-team-id" => selected_team = Some(value.to_owned()),
                "team_id" => legacy_team = Some(value.to_owned()),
                _ => {}
            }
        }
    }
    if session.is_empty() {
        return Ok(None);
    }
    let mut header = HeaderValue::from_str(&session.join("; ")).map_err(|_| {
        error(
            "Cursor 登录状态无效，请重新登录",
            "The Cursor session is invalid. Sign in again.",
        )
    })?;
    header.set_sensitive(true);
    Ok(Some((header, selected_team.or(legacy_team))))
}

fn export_url(mut url: Url, last_sync_at: Option<i64>, now: i64, team: Option<&str>) -> Url {
    let now = now.max(0);
    let oldest = now.saturating_sub(30 * DAY_SECONDS);
    let start = last_sync_at
        .map_or(oldest, |last| {
            last.saturating_sub(2 * DAY_SECONDS).max(oldest)
        })
        .clamp(0, now);
    let mut query = url.query_pairs_mut();
    query
        .append_pair("startDate", &start.saturating_mul(1000).to_string())
        .append_pair("endDate", &now.saturating_mul(1000).to_string())
        .append_pair("strategy", "tokens");
    if let Some(team) = team {
        query.append_pair("teamId", team);
    }
    drop(query);
    url
}

async fn download_csv(client: &Client, url: Url, cookie: HeaderValue) -> Result<String, AppError> {
    let transport_error = |_| {
        error(
            "无法读取 Cursor 网页用量",
            "Could not read usage from the Cursor dashboard.",
        )
    };
    let mut response = client
        .get(url)
        .header(COOKIE, cookie)
        .header(ACCEPT, "text/csv")
        .header(ORIGIN, CURSOR_ORIGIN)
        .header(REFERER, CURSOR_USAGE_PAGE)
        .send()
        .await
        .map_err(transport_error)?;
    let status = response.status();
    if status == StatusCode::UNAUTHORIZED || status.is_redirection() {
        return Err(sign_in_required());
    }
    if !status.is_success() {
        return Err(error(
            format!("Cursor 用量接口返回 HTTP {status}"),
            format!("The Cursor dashboard returned HTTP {status}."),
        ));
    }
    let too_large = || {
        error(
            "Cursor 返回的用量超过 8 MiB",
            "Cursor returned more than 8 MiB of usage data.",
        )
    };
    let limit = cursor_usage::MAX_CSV_BYTES;
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| {
        error(
            "Cursor 用量响应不是有效的 UTF-8 文件",
            "Cursor returned invalid UTF-8 usage data.",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Request, response::IntoResponse, Router};

    const FIXTURE: &str = "Date,Kind,Model,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Cost\n2026-11-15T12:31:03.816Z,Included,composer-2,2,6,40,4,Included\n";

    #[test]
    fn only_forwards_cursor_session_cookies_and_uses_the_selected_team() -> Result<(), AppError> {
        let session = session_header([
            ("analytics", "tracking"),
            ("team_id", "23"),
            ("portal-selected-team-id", "45"),
            ("WorkosCursorSessionToken", "test-token"),
            ("__Secure-next-auth.session-token.0", "test-chunk"),
            ("next-auth.session-token.other", "ignored"),
        ])?
        .unwrap();
        assert_eq!(
            session.0,
            "WorkosCursorSessionToken=test-token; __Secure-next-auth.session-token.0=test-chunk"
        );
        assert!(session.0.is_sensitive());
        assert_eq!(session.1.as_deref(), Some("45"));
        assert!(session_header([("team_id", "12")])?.is_none());
        assert!(session_header([("WorkosCursorSessionToken", "test\r\nblocked")]).is_err());
        Ok(())
    }

    #[test]
    fn initial_window_is_thirty_days_and_updates_overlap_recent_activity() {
        let now = 1_798_000_000;
        let endpoint = Url::parse(CURSOR_USAGE_EXPORT).unwrap();
        let initial = export_url(endpoint.clone(), None, now, None);
        let inc = export_url(endpoint, Some(now - 600), now, Some("45"));
        let pairs = |url: Url| {
            url.query_pairs()
                .into_owned()
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let initial = pairs(initial);
        let inc = pairs(inc);
        assert_eq!(
            initial["startDate"],
            ((now - 30 * DAY_SECONDS) * 1000).to_string()
        );
        assert!(!initial.contains_key("teamId"));
        assert_eq!(
            inc["startDate"],
            ((now - 2 * DAY_SECONDS - 600) * 1000).to_string()
        );
        assert_eq!(inc["endDate"], (now * 1000).to_string());
        assert_eq!(inc["strategy"], "tokens");
        assert_eq!(inc["teamId"], "45");
    }

    #[tokio::test]
    async fn dashboard_refresh_keeps_manual_history_deduplicated_and_stops_on_a_redirect(
    ) -> Result<(), AppError> {
        let mock = Router::new().fallback(|request: Request| async move {
            assert_eq!(request.headers()[ORIGIN], CURSOR_ORIGIN);
            assert_eq!(request.headers()[REFERER], CURSOR_USAGE_PAGE);
            assert_eq!(
                request.headers()[COOKIE],
                "WorkosCursorSessionToken=test-token"
            );
            match request.uri().path() {
                "/usage" => FIXTURE.into_response(),
                "/expired" => {
                    (StatusCode::FOUND, [("location", "/unexpected")], "").into_response()
                }
                _ => panic!("unexpected request"),
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .build()
            .unwrap();
        let (cookie, _) = session_header([("WorkosCursorSessionToken", "test-token")])?.unwrap();
        let db = Database::memory()?;
        cursor_usage::import_csv(&db, FIXTURE)?;
        let csv = download_csv(
            &client,
            Url::parse(&format!("{base}/usage")).unwrap(),
            cookie.clone(),
        )
        .await?;
        assert_eq!(
            serde_json::to_value(cursor_usage::import_csv(&db, &csv)?).unwrap(),
            serde_json::json!({"imported": 0, "duplicates": 1})
        );
        let failure = download_csv(
            &client,
            Url::parse(&format!("{base}/expired")).unwrap(),
            cookie,
        )
        .await
        .unwrap_err();
        assert!(failure.to_string().contains("Sign in to Cursor"));
        let totals = db.get_usage_summary(None, None, Some("cursor"), None, None)?;
        assert_eq!(totals.total_requests, 1);
        assert_eq!(totals.real_total_tokens, 52);
        server.abort();
        Ok(())
    }
}
