use crate::helpers::{pg_client, responses, row_to_value};
use axum::{http::StatusCode, response::IntoResponse};
use serde_json::Value;

/// Every visible repository slug, for sitemaps. updated_at is when any of the
/// repository's packages last changed.
pub async fn slugs() -> impl IntoResponse {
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
			SELECT repository.id AS slug, max(package.updated_at) AS updated_at
			FROM repository
			LEFT JOIN package ON
				package.repository_id = repository.id
				AND package.visible
				AND package.latest_version
			WHERE repository.visible
			GROUP BY repository.id
			ORDER BY repository.id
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
