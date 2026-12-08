use crate::helpers::{pg_client, responses, row_to_value};
use axum::{extract::Query, http::StatusCode, response::IntoResponse};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
pub struct RunsParams {
	limit: Option<u16>,
}

/// Recent indexing runs, newest first. A run that never finished and is far
/// older than a run takes is reported as abandoned, since its process died.
pub async fn runs(query: Query<RunsParams>) -> impl IntoResponse {
	let limit = query.limit.unwrap_or(24);
	if !(1..=168).contains(&limit) {
		return responses::error(
			StatusCode::BAD_REQUEST,
			"Query parameter 'limit' must be between 1 and 168",
		);
	}

	let client = match pg_client().await {
		Ok(client) => client,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query database");
		}
	};

	let rows = match client
		.query(
			"
			SELECT
				id,
				version,
				started_at,
				finished_at,
				CASE
					WHEN status = 'running' AND started_at < now() - INTERVAL '2 hours' THEN 'abandoned'
					ELSE status
				END AS status,
				repositories_updated,
				repositories_unchanged,
				repositories_failed,
				packages_added,
				packages_updated,
				packages_removed
			FROM index_run
			ORDER BY started_at DESC
			LIMIT $1
			",
			&[&(limit as i64)],
		)
		.await
	{
		Ok(rows) => rows,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query database");
		}
	};

	let runs: Vec<Value> = rows.iter().map(row_to_value).collect();
	responses::data_with_count(StatusCode::OK, &runs, runs.len())
}
