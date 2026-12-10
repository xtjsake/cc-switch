//! Import the account-level CSV from Cursor Dashboard → Usage.

use std::{collections::HashMap, str::FromStr};

use chrono::DateTime;
use csv::{ReaderBuilder, StringRecord};
use rusqlite::params;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::{
    database::{lock_conn, Database},
    error::AppError,
    services::{sql_helpers::INPUT_TOKEN_SEMANTICS_FRESH, sync_protocol::sha256_hex},
};

pub(super) const DATA_SOURCE: &str = "cursor_csv";
pub(super) const MAX_CSV_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportResult {
    pub(crate) imported: usize,
    pub(crate) duplicates: usize,
}

struct UsageEvent {
    request_id: String,
    timestamp: i64,
    model: String,
    fresh_input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    cost_usd: Decimal,
    status: u16,
}

struct Columns {
    date: usize,
    model: usize,
    fresh_input: usize,
    output: usize,
    cache_read: Option<usize>,
    cache_write: Option<usize>,
    kind: Option<usize>,
    cost: Option<usize>,
    identity: [Option<usize>; 3],
}

impl Columns {
    fn new(headers: &StringRecord) -> Result<Self, AppError> {
        let find = |names: &[&str]| {
            headers
                .iter()
                .position(|header| names.iter().any(|name| header.eq_ignore_ascii_case(name)))
        };
        let required = |names: &[&str]| {
            find(names).ok_or_else(|| {
                csv_error(
                    format!("缺少「{}」列", names[0]),
                    format!("Missing \"{}\" column", names[0]),
                )
            })
        };
        Ok(Self {
            date: required(&["Date", "Date (UTC)"])?,
            model: required(&["Model"])?,
            fresh_input: required(&["Input (w/o Cache Write)", "Input Tokens"])?,
            output: required(&["Output Tokens", "Output"])?,
            cache_read: find(&["Cache Read", "Cache Read Tokens"]),
            cache_write: find(&["Input (w/ Cache Write)", "Cache Write Tokens"]),
            kind: find(&["Kind", "Usage Type"]),
            cost: find(&["Cost", "Cost (USD)"]),
            identity: [
                find(&["User"]),
                find(&["Cloud Agent ID"]),
                find(&["Automation ID"]),
            ],
        })
    }

    fn parse_row(
        &self,
        row: &StringRecord,
        occurrences: &mut HashMap<String, usize>,
    ) -> Result<UsageEvent, AppError> {
        let line = row.position().map_or(0, |position| position.line());
        let invalid = |field: &str| {
            csv_error(
                format!("第 {line} 行的「{field}」无效"),
                format!("Invalid \"{field}\" at line {line}"),
            )
        };
        let cell = |index: Option<usize>| index.and_then(|i| row.get(i)).unwrap_or("");
        let token = |index, name| {
            let value = cell(index);
            if value.is_empty() || value == "-" {
                return Ok(0);
            }
            value
                .parse::<i64>()
                .ok()
                .filter(|value| (0..=u32::MAX as i64).contains(value))
                .ok_or_else(|| invalid(name))
        };

        let timestamp =
            DateTime::parse_from_rfc3339(cell(Some(self.date))).map_err(|_| invalid("Date"))?;
        let model = match cell(Some(self.model)) {
            "" | "-" => "unknown",
            model if model.len() <= 512 => model,
            _ => return Err(invalid("Model")),
        };
        let fresh_input = token(Some(self.fresh_input), "Input (w/o Cache Write)")?;
        let output = token(Some(self.output), "Output Tokens")?;
        let cache_read = token(self.cache_read, "Cache Read")?;
        let cache_write = token(self.cache_write, "Input (w/ Cache Write)")?;
        let kind = cell(self.kind).to_ascii_lowercase();
        let status = if kind.starts_with("error") {
            500
        } else if kind.starts_with("abort") {
            499
        } else {
            200
        };
        let raw_cost = cell(self.cost);
        let cost_usd = match raw_cost.to_ascii_lowercase().as_str() {
            "" | "-" | "—" | "–" | "included" | "free" | "n/a" => Decimal::ZERO,
            _ => Decimal::from_str(raw_cost.trim_start_matches('$').trim())
                .map_err(|_| invalid("Cost"))?,
        };

        // Current exports have no event ID. The timestamp retains millisecond
        // precision, and the optional actor fields distinguish team events.
        // Keep identical rows in one export while deduplicating overlaps on re-import.
        let fingerprint = serde_json::to_vec(&(
            timestamp.timestamp_millis(),
            model,
            fresh_input,
            output,
            cache_read,
            cache_write,
            status,
            self.identity.map(cell),
        ))
        .map_err(|source| AppError::JsonSerialize { source })?;
        let fingerprint = sha256_hex(&fingerprint);
        let occurrence = occurrences.entry(fingerprint.clone()).or_default();
        let request_id = format!("cursor:{fingerprint}:{occurrence}");
        *occurrence += 1;

        Ok(UsageEvent {
            request_id,
            timestamp: timestamp.timestamp(),
            model: model.to_owned(),
            fresh_input,
            output,
            cache_read,
            cache_write,
            cost_usd,
            status,
        })
    }
}

fn csv_error(zh: impl Into<String>, en: impl Into<String>) -> AppError {
    AppError::localized("usage.cursor.invalid_csv", zh, en)
}

fn parse_csv(csv: &str) -> Result<Vec<UsageEvent>, AppError> {
    if csv.len() > MAX_CSV_BYTES {
        return Err(csv_error(
            "Cursor CSV 文件超过 8 MiB",
            "The Cursor CSV file exceeds 8 MiB.",
        ));
    }
    let malformed = |error: csv::Error| {
        let line = error.position().map_or(1, |position| position.line());
        csv_error(
            format!("第 {line} 行的 Cursor CSV 格式无效"),
            format!("Invalid Cursor CSV format at line {line}."),
        )
    };
    let mut reader = ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(csv.as_bytes());
    let columns = Columns::new(reader.headers().map_err(malformed)?)?;
    let mut occurrences = HashMap::new();
    reader
        .records()
        .map(|row| columns.parse_row(&row.map_err(malformed)?, &mut occurrences))
        .collect()
}

pub(crate) fn import_csv(db: &Database, csv: &str) -> Result<ImportResult, AppError> {
    let events = parse_csv(csv)?;
    let mut result = ImportResult::default();
    let mut conn = lock_conn!(db.conn);
    let tx = conn.transaction()?;
    {
        let mut receipt = tx.prepare(
            "INSERT INTO session_usage_dedup (data_source, request_id, semantic_id, has_entry_id)
             VALUES (?1, ?2, ?2, 1) ON CONFLICT(data_source, request_id) DO NOTHING",
        )?;
        let mut insert = tx.prepare(
            "INSERT INTO proxy_request_logs (
                request_id, provider_id, app_type, model, input_tokens, output_tokens,
                cache_read_tokens, cache_creation_tokens, total_cost_usd,
                latency_ms, status_code, created_at, data_source, input_token_semantics
             ) VALUES (?1, '_cursor_csv', 'cursor', ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10, ?11)",
        )?;
        for event in events {
            // Receipts survive the normal pruning of detailed usage logs.
            if receipt.execute(params![DATA_SOURCE, event.request_id])? == 0 {
                result.duplicates += 1;
                continue;
            }
            insert.execute(params![
                event.request_id,
                event.model,
                event.fresh_input,
                event.output,
                event.cache_read,
                event.cache_write,
                event.cost_usd.to_string(),
                event.status,
                event.timestamp,
                DATA_SOURCE,
                INPUT_TOKEN_SEMANTICS_FRESH,
            ])?;
            result.imported += 1;
        }
    }
    tx.commit()?;
    drop(conn);
    if result.imported > 0 {
        crate::usage_events::notify_log_recorded();
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::usage_stats::LogFilters;

    const HEADER: &str = "Date,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost";
    const INCLUDED: &str =
        r#"2020-06-02T08:30:12.123Z,Included,claude-sonnet-4-5,No,12,100,24,8,144,Included"#;
    const PAID: &str = r#"2020-06-02T08:31:10.456Z,On-Demand,composer-2,No,2,70,30,8,110,$0.25"#;
    const ERRORED: &str =
        r#"2020-06-02T08:31:10.789Z,"Errored, Not Charged",composer-2,No,0,9,0,0,9,-"#;

    #[test]
    fn imports_cursor_totals_and_keeps_dedup_receipts_after_rollup() -> Result<(), AppError> {
        let db = Database::memory()?;
        let csv = format!("\u{feff}{HEADER}\r\n{INCLUDED}\r\n{PAID}\r\n{ERRORED}\r\n");
        assert_eq!(import_csv(&db, &csv)?.imported, 3);

        let summary = db.get_usage_summary(None, None, Some("cursor"), Some("Cursor"), None)?;
        assert_eq!(summary.total_requests, 3);
        assert_eq!(summary.total_input_tokens, 179);
        assert_eq!(summary.total_output_tokens, 16);
        assert_eq!(summary.total_cache_read_tokens, 54);
        assert_eq!(summary.total_cache_creation_tokens, 14);
        assert_eq!(summary.real_total_tokens, 263);
        assert_eq!(summary.total_cost, "0.250000");

        let details = db.get_request_logs(
            &LogFilters {
                app_type: Some("cursor".into()),
                ..Default::default()
            },
            0,
            10,
        )?;
        let included = details
            .data
            .iter()
            .find(|row| row.model == "claude-sonnet-4-5")
            .unwrap();
        assert_eq!(included.total_cost_usd, "0");
        assert_eq!(included.fresh_input_tokens, 100);
        assert_eq!(db.backfill_missing_usage_costs()?, 0);

        assert_eq!(db.rollup_and_prune(30)?, 3);
        let another_export = format!("{HEADER}\n{PAID}\n{INCLUDED}\n");
        assert_eq!(
            import_csv(&db, &another_export)?,
            ImportResult {
                imported: 0,
                duplicates: 2
            }
        );
        let archived = db.get_usage_summary(None, None, Some("cursor"), None, None)?;
        assert_eq!(archived.total_requests, summary.total_requests);
        assert_eq!(archived.total_cost, summary.total_cost);
        Ok(())
    }

    #[test]
    fn imports_reordered_team_rows_and_keeps_distinct_events() -> Result<(), AppError> {
        let db = Database::memory()?;
        let csv = "User,Cost,Output Tokens,Input Tokens,Model,Date\nfirst@example.test,Free,6,9,auto,2026-06-01T10:21:00Z\nsecond@example.test,0,6,9,auto,2026-06-01T10:21:00Z\nsecond@example.test,0,6,9,auto,2026-06-01T10:21:00Z\n";
        assert_eq!(import_csv(&db, csv)?.imported, 3);
        assert_eq!(import_csv(&db, csv)?.duplicates, 3);
        let missing_model =
            "Date,Model,Input Tokens,Output Tokens,Kind\n2026-06-01T10:21:02Z,,0,0,Aborted\n";
        assert_eq!(import_csv(&db, missing_model)?.imported, 1);
        assert_eq!(
            db.get_usage_summary(None, None, Some("cursor"), None, Some("unknown"))?
                .total_requests,
            1
        );
        Ok(())
    }

    #[test]
    fn malformed_csv_reports_line_and_leaves_existing_usage_unchanged() -> Result<(), AppError> {
        let db = Database::memory()?;
        let bad = "2020-06-02T08:30:12.123Z,Included,model,No,0,broken,0,8,10,Included";
        let csv = format!("{HEADER}\n{INCLUDED}\n{bad}\n");
        assert!(import_csv(&db, &csv)
            .unwrap_err()
            .to_string()
            .contains("line 3"));
        assert_eq!(
            db.get_usage_summary(None, None, None, None, None)?
                .total_requests,
            0
        );
        assert_eq!(
            import_csv(&db, &format!("{HEADER}\n{INCLUDED}\n"))?.imported,
            1
        );
        Ok(())
    }
}
