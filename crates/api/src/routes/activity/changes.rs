use crate::{
	helpers::{find_repository, pg_client, responses, row_to_value},
	utility::api_endpoint,
};
use axum::{extract::Query, http::StatusCode, response::IntoResponse};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct ChangesParams {
	repository: Option<String>,
	kind: Option<String>,
	before: Option<i64>,
	limit: Option<u16>,
}

/// Packages added, updated, downgraded or removed, newest first. Pages backwards with
/// before, the id of the last change seen.
pub async fn changes(query: Query<ChangesParams>) -> impl IntoResponse {
	let limit = query.limit.unwrap_or(50);
	if !(1..=200).contains(&limit) {
		return responses::error(
			StatusCode::BAD_REQUEST,
			"Query parameter 'limit' must be between 1 and 200",
		);
	}

	if let Some(kind) = query.kind.as_deref() {
		if !matches!(kind, "added" | "updated" | "downgraded" | "removed") {
			return responses::error(
				StatusCode::BAD_REQUEST,
				"Query parameter 'kind' must be one of added, updated, downgraded, removed",
			);
		}
	}

	let client = match pg_client().await {
		Ok(client) => client,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query database");
		}
	};

	let repository: Option<String> = match query.repository.as_deref() {
		None => None,
		Some(slug) => match find_repository(&client, slug).await {
			Ok(Some(row)) => Some(row.get("id")),
			Ok(None) => return responses::error(StatusCode::NOT_FOUND, "Repository not found"),
			Err(e) => {
				eprintln!("[db] Failed to query database: {}", e);
				return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query database");
			}
		},
	};

	let rows = match client
		.query(
			"
			SELECT
				package_change.id,
				package_change.recorded_at,
				package_change.kind,
				package_change.package_id,
				package_change.name,
				package_change.old_version,
				package_change.new_version,
				package_change.repository_id,
				repository.name AS repository_name
			FROM package_change
			LEFT JOIN repository ON repository.id = package_change.repository_id
			WHERE
				($1::varchar IS NULL OR package_change.repository_id = $1)
				AND ($2::varchar IS NULL OR package_change.kind = $2)
				AND ($3::bigint IS NULL OR package_change.id < $3)
			ORDER BY package_change.id DESC
			LIMIT $4
			",
			&[&repository, &query.kind, &query.before, &(limit as i64)],
		)
		.await
	{
		Ok(rows) => rows,
		Err(e) => {
			eprintln!("[db] Failed to query database: {}", e);
			return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to query database");
		}
	};

	let changes: Vec<Value> = rows.iter().map(row_to_value).collect();
	let next = match rows.last() {
		Some(row) if rows.len() == limit as usize => {
			let last: i64 = row.get("id");
			let mut url = match url::Url::parse(&format!("{}/activity/changes", api_endpoint())) {
				Ok(url) => url,
				Err(_) => return responses::error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid API endpoint"),
			};

			{
				let mut pairs = url.query_pairs_mut();
				if let Some(repository) = &repository {
					pairs.append_pair("repository", repository);
				}

				if let Some(kind) = &query.kind {
					pairs.append_pair("kind", kind);
				}

				pairs
					.append_pair("before", &last.to_string())
					.append_pair("limit", &limit.to_string());
			}

			Some(url.to_string())
		}
		_ => None,
	};

	responses::data_with_count_and_refs(
		StatusCode::OK,
		&changes,
		changes.len(),
		json!({ "nextPage": next }),
	)
}
