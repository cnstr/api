use crate::helpers::{pg_client, responses, row_to_value};
use axum::{http::StatusCode, response::IntoResponse};
use serde_json::Value;

/// Repositories that have failed every run for at least three hours, so a
/// single timeout never lists anyone. Failures are categories, never raw
/// errors. failing_since is capped by how long results are kept (30 days).
pub async fn failures() -> impl IntoResponse {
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
			WITH latest AS (
				SELECT DISTINCT ON (repository_id) repository_id, outcome, failure
				FROM index_result
				ORDER BY repository_id, recorded_at DESC
			),
			last_success AS (
				SELECT repository_id, max(recorded_at) AS at
				FROM index_result
				WHERE outcome <> 'failed'
				GROUP BY repository_id
			),
			failing AS (
				SELECT result.repository_id, min(result.recorded_at) AS since
				FROM index_result AS result
				LEFT JOIN last_success USING (repository_id)
				WHERE
					result.outcome = 'failed'
					AND (last_success.at IS NULL OR result.recorded_at > last_success.at)
				GROUP BY result.repository_id
			)
			SELECT
				latest.repository_id AS slug,
				repository.name,
				latest.failure,
				failing.since AS failing_since,
				last_success.at AS last_success_at
			FROM latest
			JOIN failing USING (repository_id)
			LEFT JOIN last_success USING (repository_id)
			LEFT JOIN repository ON repository.id = latest.repository_id
			WHERE
				latest.outcome = 'failed'
				AND failing.since < now() - INTERVAL '3 hours'
			ORDER BY failing.since, latest.repository_id
			",
			&[],
		)
		.await
	{
		Ok(rows) => rows,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query database");
		}
	};

	let repositories: Vec<Value> = rows.iter().map(row_to_value).collect();
	responses::data_with_count(StatusCode::OK, &repositories, repositories.len())
}
